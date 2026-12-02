#![allow(dead_code)]

//! Shared helpers for the integration tests: a hand-built fixture PDF and a
//! PDFium bootstrapper that skips the test when the library is missing.

use std::path::{Path, PathBuf};

use pdf_reader_mcp::config::Config;
use pdf_reader_mcp::engine::binding::{self, BoundPdfium};
use pdf_reader_mcp::engine::ops::Core;

/// Repetitions of filler text on the long first page.
pub const LONG_PAGE_REPEATS: usize = 400;

/// Texts of the four fixture pages. Page 1 is deliberately long so the
/// character budget can be exercised; pages 2-4 carry unique search markers.
pub fn fixture_pages() -> [String; 4] {
    let mut page_one = String::from("PAGE-ONE long page\n");
    for _ in 0..LONG_PAGE_REPEATS {
        page_one.push_str("lorem ipsum dolor sit amet ");
    }
    page_one.push('\n');
    [
        page_one,
        "PAGE-TWO orientation: laser amplifier with unstable resonator\n".to_string(),
        "PAGE-THREE keyword: unstable resonator alignment notes\n".to_string(),
        "PAGE-FOUR summary and conclusion\n".to_string(),
    ]
}

/// Builds a deterministic four-page PDF with metadata and a three-entry outline.
pub fn fixture_pdf() -> Vec<u8> {
    let pages = fixture_pages();
    let mut objects: Vec<String> = Vec::new();

    // 1: catalog
    objects
        .push("<< /Type /Catalog /Pages 2 0 R /Outlines 12 0 R /PageMode /UseOutlines >>".into());
    // 2: page tree
    objects.push("<< /Type /Pages /Kids [3 0 R 4 0 R 5 0 R 6 0 R] /Count 4 >>".into());
    // 3-6: pages
    for (index, _) in pages.iter().enumerate() {
        objects.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents {} 0 R \
             /Resources << /Font << /F1 11 0 R >> >> >>",
            7 + index
        ));
    }
    // 7-10: content streams
    for text in &pages {
        objects.push(content_stream_object(text));
    }
    // 11: font
    objects.push("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into());
    // 12: outline root
    objects.push("<< /Type /Outlines /First 13 0 R /Last 15 0 R /Count 3 >>".into());
    // 13: chapter one (with a child), 14: section, 15: chapter two
    objects.push(
        "<< /Title (Chapter One) /Parent 12 0 R /Next 15 0 R /First 14 0 R /Last 14 0 R \
         /Count 1 /Dest [3 0 R /Fit] >>"
            .into(),
    );
    objects.push("<< /Title (Section 1.1) /Parent 13 0 R /Dest [4 0 R /Fit] >>".into());
    objects
        .push("<< /Title (Chapter Two) /Parent 12 0 R /Prev 13 0 R /Dest [5 0 R /Fit] >>".into());
    // 16: info dictionary
    objects.push(
        "<< /Title (Fixture Report) /Author (Nek Tests) /Subject (PDF reader fixtures) \
         /Creator (fixture-gen) /Producer (fixture-gen) >>"
            .into(),
    );

    let mut out = String::from("%PDF-1.7\n");
    let mut offsets: Vec<usize> = Vec::with_capacity(objects.len());
    for (index, body) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.push_str(&format!("{} 0 obj\n{}\nendobj\n", index + 1, body));
    }

    let xref_offset = out.len();
    out.push_str(&format!("xref\n0 {}\n", objects.len() + 1));
    out.push_str("0000000000 65535 f \n");
    for offset in &offsets {
        out.push_str(&format!("{offset:010} 00000 n \n"));
    }
    out.push_str(&format!(
        "trailer\n<< /Size {} /Root 1 0 R /Info 16 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n",
        objects.len() + 1
    ));
    out.into_bytes()
}

/// Wraps page text into fixed-width lines inside the page box.
///
/// PDFium only reports glyphs that fall inside the page area, so a single very
/// long line would be clipped at the right margin.
fn content_stream_object(text: &str) -> String {
    let mut stream = String::from("BT /F1 8 Tf 40 780 Td 13 TL\n");
    let mut line = String::new();
    for ch in text.chars().filter(|ch| *ch != '\n') {
        line.push(ch);
        if line.chars().count() >= 80 {
            push_text_line(&mut stream, &line);
            line.clear();
        }
    }
    if !line.is_empty() {
        push_text_line(&mut stream, &line);
    }
    stream.push_str("ET");
    format!(
        "<< /Length {} >>\nstream\n{stream}\nendstream",
        stream.len()
    )
}

fn push_text_line(stream: &mut String, line: &str) {
    let escaped = line
        .replace('\\', r"\\")
        .replace('(', r"\(")
        .replace(')', r"\)");
    stream.push_str(&format!("({escaped}) Tj T*\n"));
}

/// Writes the fixture PDF into `directory` and returns its path.
pub fn write_fixture(directory: &Path, name: &str) -> PathBuf {
    let path = directory.join(name);
    std::fs::write(&path, fixture_pdf()).expect("fixture should be writable");
    path
}

/// Loads PDFium, or returns `None` when the shared library is unavailable.
///
/// Tests then skip instead of failing on a machine without PDFium.
pub fn pdfium() -> Option<BoundPdfium> {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."));
    match binding::load(&Config::default(), &exe_dir) {
        Ok(bound) => Some(bound),
        Err(err) => {
            eprintln!("SKIP: PDFium unavailable ({err})");
            None
        }
    }
}

/// Builds a `Core` for the tests, or `None` when PDFium is unavailable.
pub fn core() -> Option<Core> {
    pdfium().map(|bound| Core::new(std::sync::Arc::new(Config::default()), bound.pdfium))
}
