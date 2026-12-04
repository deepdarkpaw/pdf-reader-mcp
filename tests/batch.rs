//! Multi-file behaviour of every tool, exercised through the MCP tool layer
//! against a real PDFium engine.
//!
//! The library used by most tests:
//!
//! ```text
//! alpha.pdf          fixture
//! beta.pdf           fixture with a differently tinted image
//! broken.pdf         not a PDF
//! notes.txt          ignored by directory and pattern expansion
//! nested/gamma.pdf   fixture (its image duplicates alpha's)
//! ```

mod support;

use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use pdf_reader_mcp::config::Config;
use pdf_reader_mcp::engine::{Engine, binding};
use pdf_reader_mcp::tools::PdfReaderServer;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::CallToolResult;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

/// pdfium-render binds PDFium once per process, so every server in this test
/// binary shares one engine thread.
fn engine() -> Engine {
    static ENGINE: OnceLock<Engine> = OnceLock::new();
    ENGINE
        .get_or_init(|| {
            let exe_dir = Path::new(env!("CARGO_BIN_EXE_pdf-reader"))
                .parent()
                .unwrap();
            let config = Arc::new(Config::default());
            let bound =
                binding::load(&config, exe_dir).expect("PDFium required for integration tests");
            Engine::spawn(config, bound.pdfium).expect("engine thread starts")
        })
        .clone()
}

fn server() -> PdfReaderServer {
    server_with(|_| {})
}

fn server_with(edit: impl FnOnce(&mut Config)) -> PdfReaderServer {
    let mut config = Config::default();
    edit(&mut config);
    PdfReaderServer::new(engine(), Arc::new(config))
}

fn args<T: DeserializeOwned>(value: Value) -> Parameters<T> {
    Parameters(serde_json::from_value(value).expect("arguments match the tool schema"))
}

fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn library() -> (tempfile::TempDir, PathBuf) {
    let dir = support::scratch_dir();
    let root = dunce::canonicalize(dir.path()).unwrap();
    support::write_fixture(&root, "alpha.pdf");
    support::write_fixture_with_blue(&root, "beta.pdf", 230);
    std::fs::write(root.join("broken.pdf"), b"this is not a PDF").unwrap();
    std::fs::write(root.join("notes.txt"), b"ignore me").unwrap();
    std::fs::create_dir_all(root.join("nested")).unwrap();
    support::write_fixture(&root.join("nested"), "gamma.pdf");
    (dir, root)
}

fn texts(result: &CallToolResult) -> Vec<String> {
    result
        .content
        .iter()
        .filter_map(|block| block.as_text().map(|text| text.text.clone()))
        .collect()
}

#[tokio::test]
async fn search_over_a_directory_groups_matches_by_file() {
    let (_dir, root) = library();
    let out = server()
        .search_pdf(args(json!({
            "file_path": text(&root),
            "query": "unstable resonator"
        })))
        .await
        .expect("some files are searchable");

    assert!(
        out.starts_with("Found 4 match(es) in 2 of 3 file(s); showing 4."),
        "{out}"
    );
    let alpha = format!(
        "=== [1/3] {}: 2 match(es), 4 pages ===",
        text(&root.join("alpha.pdf"))
    );
    assert!(out.contains(&alpha), "{out}");
    assert!(out.contains("[Page 2]: PAGE-TWO orientation"), "{out}");
    assert!(out.contains(&format!("Failed [3/3] {}", text(&root.join("broken.pdf")))));
    assert!(out.contains("Could not parse"), "{out}");
    assert!(
        !out.contains("gamma.pdf"),
        "directories are not searched recursively"
    );
    assert!(!out.contains("notes.txt"));
}

#[tokio::test]
async fn search_spreads_snippets_across_files() {
    let (_dir, root) = library();
    let out = server()
        .search_pdf(args(json!({
            "file_path": text(&root.join("**").join("*.pdf")),
            "query": "unstable resonator",
            "max_matches": 2
        })))
        .await
        .expect("search succeeds");

    assert!(out.contains("in 3 of 4 file(s); showing 2."), "{out}");
    let alpha = out.find("alpha.pdf: 2+ match(es)").expect("alpha section");
    let beta = out.find("beta.pdf: 2+ match(es)").expect("beta section");
    let gamma = out.find("gamma.pdf: 2+ match(es)").expect("gamma section");
    assert!(
        alpha < beta && beta < gamma,
        "files keep their order: {out}"
    );
    // One snippet each for the first two files, none left for the third.
    assert_eq!(out.matches("[Page 2]").count(), 2, "{out}");
    assert!(out[gamma..].contains("(2+ more in this file)"), "{out}");
    assert!(
        out.contains("Showing 2 of 6+ matches, spread across files"),
        "{out}"
    );
}

#[tokio::test]
async fn info_over_a_pattern_gives_a_compact_overview() {
    let (_dir, root) = library();
    let pattern = text(&root.join("*.pdf"));
    let out = server()
        .get_pdf_info(args(json!({ "file_path": pattern })))
        .await
        .expect("info succeeds");

    assert!(
        out.starts_with("PDF info for 3 file(s): 2 opened, 1 failed; 8 pages and "),
        "{out}"
    );
    assert!(out.contains(&format!(
        "[1/3] {}\n  4 pages | ",
        text(&root.join("alpha.pdf"))
    )));
    assert!(
        out.contains("| PDF 1.7 | not encrypted\n  Title: Fixture Report\n  Author: Nek Tests")
    );
    assert!(
        !out.contains("Outline ("),
        "outlines are opt-in for several files"
    );
    assert!(out.contains("Error: Could not parse"), "{out}");

    let with_outline = server()
        .get_pdf_info(args(
            json!({ "file_path": pattern, "include_outline": true }),
        ))
        .await
        .expect("info succeeds");
    assert!(
        with_outline.contains(
            "  Outline (3 entries):\n    - Chapter One (Page 1)\n      - Section 1.1 (Page 2)"
        ),
        "{with_outline}"
    );
}

#[tokio::test]
async fn read_shares_the_budget_and_says_how_to_continue() {
    let (_dir, root) = library();
    let alpha = root.join("alpha.pdf");
    let beta = root.join("beta.pdf");
    let out = server()
        .read_pdf(args(json!({
            "file_path": [text(&alpha), text(&beta)],
            "pages": "1",
            "max_chars": 2000
        })))
        .await
        .expect("read succeeds");

    assert!(
        out.starts_with("Read 2 file(s). max_chars (2,000) is shared"),
        "{out}"
    );
    for (index, path) in [(1, &alpha), (2, &beta)] {
        let section = format!(
            "===== [{index}/2] {} (4 pages) =====\n--- Page 1/4 (",
            text(path)
        );
        assert!(out.contains(&section), "{out}");
        let resume = format!(
            "file_path=\"{}\" pages=\"1-4\", or pages=\"2-4\"",
            text(path)
        );
        assert!(out.contains(&resume), "{out}");
    }
    assert_eq!(
        out.matches("this file's 1,000-char share of max_chars ran out inside page 1")
            .count(),
        2,
        "{out}"
    );
    let lorem = out.matches("lorem").count();
    assert!(
        lorem > 40 && lorem < 80,
        "about 2000 chars of filler: {lorem}"
    );
}

#[tokio::test]
async fn read_lists_the_files_the_budget_did_not_reach() {
    let (_dir, root) = library();
    let out = server()
        .read_pdf(args(json!({
            "file_path": text(&root.join("**").join("*.pdf")),
            "pages": "1",
            "max_chars": 800
        })))
        .await
        .expect("read succeeds");

    assert!(out.contains("===== [1/4] "), "{out}");
    assert!(out.contains("===== [2/4] "), "{out}");
    assert!(!out.contains("===== [3/4] "), "{out}");
    let list = format!(
        "max_chars was used up before 2 file(s). Continue with file_path=[\"{}\", \"{}\"]",
        text(&root.join("broken.pdf")),
        text(&root.join("nested").join("gamma.pdf"))
    );
    assert!(out.contains(&list), "{out}");
}

#[tokio::test]
async fn images_are_deduplicated_across_files_and_captioned_with_their_file() {
    let (_dir, root) = library();
    let result = server()
        .extract_pdf_images(args(json!({
            "file_path": [
                text(&root.join("alpha.pdf")),
                text(&root.join("nested").join("gamma.pdf")),
                text(&root.join("beta.pdf"))
            ]
        })))
        .await;
    assert_eq!(result.is_error, Some(false), "{result:?}");
    let blocks = texts(&result);
    let summary = &blocks[0];
    assert!(
        summary.starts_with("Extracted 2 image(s) from 3 file(s); max_images (8) and the 4.0 MB"),
        "{summary}"
    );
    assert!(
        summary.contains(
            "gamma.pdf: 0 image(s), scanned 4 of 4 pages; skipped 1 below min_side, 2 duplicate(s)"
        ),
        "{summary}"
    );
    // Captions without the encoded size, which depends on the PNG encoder.
    let captions: Vec<&str> = blocks[1..]
        .iter()
        .map(|caption| caption.split(" (PNG").next().unwrap_or_default())
        .collect();
    assert_eq!(
        captions,
        [
            "[Image 1/2] alpha.pdf, page 2, image #1: 32x32 px",
            "[Image 2/2] beta.pdf, page 2, image #1: 32x32 px"
        ]
    );
    assert_eq!(
        result.content.len(),
        5,
        "summary + two captions + two images"
    );
}

#[tokio::test]
async fn saving_keeps_names_unique_across_folders() {
    let dir = support::scratch_dir();
    let root = dunce::canonicalize(dir.path()).unwrap();
    std::fs::create_dir_all(root.join("second")).unwrap();
    let first = support::write_fixture(&root, "paper.pdf");
    let second = support::write_fixture_with_blue(&root.join("second"), "paper.pdf", 40);
    let output = root.join("images");

    let out = server()
        .save_pdf_images(args(json!({
            "file_path": [text(&first), text(&second)],
            "output_dir": text(&output)
        })))
        .await
        .expect("save succeeds");

    assert!(
        out.starts_with("Saved 2 image(s) from 2 file(s) to "),
        "{out}"
    );
    assert!(output.join("paper-p0002-01.png").is_file(), "{out}");
    assert!(output.join("paper-2-p0002-01.png").is_file(), "{out}");
}

#[tokio::test]
async fn a_call_fails_only_when_every_file_fails() {
    let (_dir, root) = library();
    let err = server()
        .search_pdf(args(json!({
            "file_path": [text(&root.join("broken.pdf")), text(&root.join("missing.pdf"))],
            "query": "anything"
        })))
        .await
        .expect_err("no file can be searched");
    assert!(err.contains("Failed [1/2]"), "{err}");
    assert!(err.contains("Failed [2/2]"), "{err}");
    assert!(err.contains("PDF file not found"), "{err}");
}

#[tokio::test]
async fn unmatched_entries_are_errors_alone_and_notes_otherwise() {
    let (_dir, root) = library();
    let nothing = text(&root.join("zz*.pdf"));
    let err = server()
        .get_pdf_info(args(json!({ "file_path": nothing })))
        .await
        .expect_err("nothing matched");
    assert!(err.contains("No PDF files to work on"), "{err}");
    assert!(err.contains("matched no PDF files"), "{err}");

    let out = server()
        .get_pdf_info(args(
            json!({ "file_path": [text(&root.join("alpha.pdf")), nothing] }),
        ))
        .await
        .expect("one file matched");
    assert!(out.contains("\n\nNotes:\n- '"), "{out}");
    assert!(out.contains("zz*.pdf' matched no PDF files."), "{out}");
}

#[tokio::test]
async fn the_file_cap_reports_what_was_left_out() {
    let (_dir, root) = library();
    let out = server_with(|config| config.max_files_per_call = 2)
        .get_pdf_info(args(
            json!({ "file_path": text(&root.join("**").join("*.pdf")) }),
        ))
        .await
        .expect("info succeeds");
    assert!(out.starts_with("PDF info for 2 file(s)"), "{out}");
    assert!(
        out.contains("2 more matching file(s) were not processed: one call covers at most 2 files"),
        "{out}"
    );
}

#[tokio::test]
async fn one_path_in_a_list_keeps_single_file_output() {
    let (_dir, root) = library();
    let out = server()
        .read_pdf(args(json!({
            "file_path": [text(&root.join("alpha.pdf"))],
            "pages": "2"
        })))
        .await
        .expect("read succeeds");
    assert!(out.starts_with("--- Page 2/4 ("), "{out}");
}

#[tokio::test]
async fn a_malformed_page_selection_is_reported_once() {
    let (_dir, root) = library();
    let err = server()
        .search_pdf(args(json!({
            "file_path": text(&root),
            "query": "resonator",
            "pages": "abc"
        })))
        .await
        .expect_err("invalid pages");
    assert_eq!(err.matches("invalid").count(), 1, "{err}");
    assert!(err.contains("Page selection 'abc' is invalid"), "{err}");
}
