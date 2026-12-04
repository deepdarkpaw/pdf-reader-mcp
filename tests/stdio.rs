//! Black-box test of the MCP stdio contract.
//!
//! Spawns the real executable, performs the JSON-RPC handshake, and calls each
//! tool. This is the test that proves stdout carries nothing but protocol
//! frames and that the tool schemas stay stable.

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde_json::{Value, json};

mod support;

/// Timeout for a single protocol round trip.
const TIMEOUT: Duration = Duration::from_secs(30);

struct Server {
    child: Child,
    stdin: std::process::ChildStdin,
    lines: Receiver<String>,
}

impl Server {
    fn start() -> Self {
        let exe = env!("CARGO_BIN_EXE_pdf-reader");
        let mut child = Command::new(exe)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("the binary should start");

        let stdout = child.stdout.take().expect("stdout");
        let stderr = child.stderr.take().expect("stderr");
        let stdin = child.stdin.take().expect("stdin");
        let (sender, lines) = mpsc::channel();

        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                match line {
                    Ok(line) if !line.trim().is_empty() => {
                        if sender.send(line).is_err() {
                            return;
                        }
                    }
                    Ok(_) => {}
                    Err(_) => return,
                }
            }
        });
        // Drain stderr so a chatty log cannot block the child on a full pipe.
        std::thread::spawn(move || for _ in BufReader::new(stderr).lines() {});

        Self {
            child,
            stdin,
            lines,
        }
    }

    fn send(&mut self, message: Value) {
        writeln!(self.stdin, "{message}").expect("stdin should accept writes");
        self.stdin.flush().expect("flush");
    }

    fn next_message(&self) -> Value {
        let line = self
            .lines
            .recv_timeout(TIMEOUT)
            .expect("the server should answer in time");
        serde_json::from_str(&line)
            .unwrap_or_else(|err| panic!("stdout must be JSON ({err}): {line}"))
    }

    fn request(&mut self, id: u64, method: &str, params: Value) -> Value {
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        loop {
            let message = self.next_message();
            if message.get("id") == Some(&json!(id)) {
                return message;
            }
        }
    }

    fn notify(&mut self, method: &str, params: Value) {
        self.send(json!({"jsonrpc": "2.0", "method": method, "params": params}));
    }

    fn initialize(&mut self) -> Value {
        let response = self.request(
            1,
            "initialize",
            json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": {"name": "stdio-test", "version": "0"}
            }),
        );
        self.notify("notifications/initialized", json!({}));
        response
    }

    fn call_tool(&mut self, id: u64, name: &str, arguments: Value) -> Value {
        self.request(
            id,
            "tools/call",
            json!({"name": name, "arguments": arguments}),
        )
    }

    fn close(mut self) {
        drop(self.stdin);
        let status = self.child.wait().expect("child should exit");
        assert!(status.success(), "server exited with {status}");
    }
}

fn text_of(response: &Value) -> String {
    response["result"]["content"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter(|item| item["type"] == "text")
                .filter_map(|item| item["text"].as_str())
                .collect::<Vec<_>>()
                .join("")
        })
        .unwrap_or_default()
}

#[test]
fn mcp_stdio_contract() {
    let directory = support::scratch_dir();
    let pdf = support::write_fixture(directory.path(), "stdio fixture.pdf");
    let pdf_path = pdf.to_string_lossy().to_string();

    let mut server = Server::start();
    let init = server.initialize();
    assert_eq!(init["result"]["serverInfo"]["name"], "pdf-reader");
    // `#[tool_handler(version = ...)]` only accepts a literal; keep it in step with Cargo.toml.
    assert_eq!(
        init["result"]["serverInfo"]["version"],
        env!("CARGO_PKG_VERSION")
    );

    let tools = server.request(2, "tools/list", json!({}));
    let tools = tools["result"]["tools"].as_array().expect("tool list");
    let mut names: Vec<&str> = tools
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .collect();
    names.sort();
    assert_eq!(
        names,
        vec![
            "extract_pdf_images",
            "get_pdf_info",
            "read_pdf",
            "save_pdf_images",
            "search_pdf"
        ]
    );

    for tool in tools {
        let name = tool["name"].as_str().unwrap_or_default();
        assert!(
            !tool["description"].as_str().unwrap_or("").is_empty(),
            "{name} needs a description"
        );
        assert_eq!(tool["inputSchema"]["type"], "object");
        let required: Vec<&str> = tool["inputSchema"]["required"]
            .as_array()
            .expect("required list")
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert!(required.contains(&"file_path"), "{name}: {required:?}");
        // file_path takes one path or a list, inline (no $ref) for simple clients.
        let file_path = &tool["inputSchema"]["properties"]["file_path"];
        let kinds: Vec<&str> = file_path["anyOf"]
            .as_array()
            .unwrap_or_else(|| panic!("{name}: file_path should be string or list: {file_path}"))
            .iter()
            .filter_map(|variant| variant["type"].as_str())
            .collect();
        assert_eq!(kinds, ["string", "array"], "{name}");
        assert!(
            file_path["description"]
                .as_str()
                .unwrap_or_default()
                .contains("glob pattern"),
            "{name}: {file_path}"
        );
        // Only save_pdf_images writes to disk.
        let read_only = name != "save_pdf_images";
        assert_eq!(tool["annotations"]["readOnlyHint"], read_only, "{name}");
    }

    let read = server.call_tool(
        3,
        "read_pdf",
        json!({"file_path": pdf_path, "pages": "2-3"}),
    );
    let text = text_of(&read);
    assert!(text.contains("--- Page 2/4"), "unexpected body: {text}");
    assert!(
        text.contains("chars, 1 image) ---"),
        "unexpected body: {text}"
    );
    assert!(text.contains("PAGE-TWO"));
    assert!(text.contains("PAGE-THREE"));

    let info = server.call_tool(4, "get_pdf_info", json!({"file_path": pdf_path}));
    let text = text_of(&info);
    assert!(text.contains("Pages: 4"), "unexpected info: {text}");
    assert!(text.contains("Chapter One (Page 1)"));

    let search = server.call_tool(
        5,
        "search_pdf",
        json!({"file_path": pdf_path, "query": "unstable resonator"}),
    );
    let text = text_of(&search);
    assert!(
        text.contains("Found 2 match(es)"),
        "unexpected body: {text}"
    );
    assert!(text.contains("[Page 3]"));

    let missing = server.call_tool(6, "read_pdf", json!({"file_path": "missing.pdf"}));
    assert_eq!(missing["result"]["isError"], true);
    assert!(text_of(&missing).contains("PDF file not found"));

    let bad_pages = server.call_tool(7, "read_pdf", json!({"file_path": pdf_path, "pages": "0-"}));
    assert_eq!(bad_pages["result"]["isError"], false);
    assert!(text_of(&bad_pages).contains("--- Page 1/4"));

    let images = server.call_tool(
        8,
        "extract_pdf_images",
        json!({"file_path": pdf_path, "pages": "2-3"}),
    );
    assert_eq!(images["result"]["isError"], false, "{images}");
    let blocks = images["result"]["content"].as_array().expect("content");
    let summary = blocks[0]["text"].as_str().unwrap_or_default();
    assert!(summary.contains("Extracted 1 image(s)"), "{summary}");
    assert!(summary.contains("1 duplicate(s)"), "{summary}");
    let caption = blocks[1]["text"].as_str().unwrap_or_default();
    assert!(
        caption.starts_with("[Image 1/1] page 2, image #1: 32x32 px"),
        "{caption}"
    );
    assert_eq!(blocks[2]["type"], "image");
    assert_eq!(blocks[2]["mimeType"], "image/png");
    let png = BASE64
        .decode(blocks[2]["data"].as_str().expect("base64 data"))
        .expect("valid base64");
    let decoded = image::load_from_memory(&png).expect("valid PNG");
    assert_eq!((decoded.width(), decoded.height()), (32, 32));

    let output_dir = directory.path().join("saved");
    let saved = server.call_tool(
        9,
        "save_pdf_images",
        json!({"file_path": pdf_path, "output_dir": output_dir.to_string_lossy()}),
    );
    assert_eq!(saved["result"]["isError"], false, "{saved}");
    assert!(text_of(&saved).contains("Saved 1 image(s)"));
    assert!(output_dir.join("stdio fixture-p0002-01.png").is_file());

    let second = support::write_fixture(directory.path(), "second fixture.pdf");
    let multi = server.call_tool(
        10,
        "search_pdf",
        json!({
            "file_path": [pdf_path, second.to_string_lossy()],
            "query": "unstable resonator"
        }),
    );
    assert_eq!(multi["result"]["isError"], false, "{multi}");
    let text = text_of(&multi);
    assert!(
        text.starts_with("Found 4 match(es) in 2 of 2 file(s); showing 4."),
        "{text}"
    );
    assert!(text.contains("second fixture.pdf: 2 match(es), 4 pages ==="));

    server.close();
}
