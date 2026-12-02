//! Black-box test of the MCP stdio contract.
//!
//! Spawns the real executable, performs the JSON-RPC handshake, and calls each
//! tool. This is the test that proves stdout carries nothing but protocol
//! frames and that the tool schemas stay stable.

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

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

fn engine_available() -> bool {
    let exe = env!("CARGO_BIN_EXE_pdf-reader");
    Command::new(exe)
        .arg("--check")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

#[test]
fn mcp_stdio_contract() {
    if !engine_available() {
        eprintln!("SKIP: PDFium unavailable, cannot run the stdio contract test");
        return;
    }

    let directory = tempfile::tempdir().expect("temp dir");
    let pdf = support::write_fixture(directory.path(), "stdio fixture.pdf");
    let pdf_path = pdf.to_string_lossy().to_string();

    let mut server = Server::start();
    let init = server.initialize();
    assert_eq!(init["result"]["serverInfo"]["name"], "pdf-reader");

    let tools = server.request(2, "tools/list", json!({}));
    let tools = tools["result"]["tools"].as_array().expect("tool list");
    let mut names: Vec<&str> = tools
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .collect();
    names.sort();
    assert_eq!(names, vec!["get_pdf_info", "read_pdf", "search_pdf"]);

    for tool in tools {
        assert!(
            !tool["description"].as_str().unwrap_or("").is_empty(),
            "{} needs a description",
            tool["name"]
        );
        assert_eq!(tool["inputSchema"]["type"], "object");
        assert_eq!(tool["inputSchema"]["required"][0], "file_path");
        assert_eq!(tool["annotations"]["readOnlyHint"], true);
    }

    let read = server.call_tool(
        3,
        "read_pdf",
        json!({"file_path": pdf_path, "pages": "2-3"}),
    );
    let text = text_of(&read);
    assert!(text.contains("--- Page 2/4"), "unexpected body: {text}");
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

    server.close();
}
