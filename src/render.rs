//! Rendering of engine outcomes into the compact text an MCP caller reads.
//!
//! The page headers and match lines keep the shape of the original Python
//! server, so existing prompts keep working; the truncation note now states
//! exactly where the response stopped instead of guessing the next page.

use crate::engine::types::{
    InfoOutcome, MAX_PAGES_PER_READ, ReadOutcome, SearchOutcome, StopReason, Truncation,
};
use crate::text;

/// Appended when the selected pages carry no extractable text.
const SCAN_HINT: &str = "[No extractable text on these pages. The document is probably a scan or uses outlined glyphs; OCR is required to read it.]";

/// Renders a `read_pdf` response.
pub fn read(outcome: &ReadOutcome) -> String {
    let mut body = String::new();
    for block in &outcome.blocks {
        body.push_str(&format!(
            "--- Page {}/{} ({} chars) ---\n{}\n\n",
            block.page_number, block.total_pages, block.full_chars, block.shown
        ));
    }
    let mut out = body.trim_end().to_string();

    if !outcome.blocks.is_empty() && outcome.blocks.iter().all(|block| block.full_chars == 0) {
        if !out.is_empty() {
            out.push_str(
                "

",
            );
        }
        out.push_str(SCAN_HINT);
    }

    if let (Some(truncation), Some(reason)) = (outcome.truncation, outcome.stop_reason) {
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        out.push_str(&truncation_note(outcome, truncation, reason));
    }
    out
}

fn truncation_note(outcome: &ReadOutcome, truncation: Truncation, reason: StopReason) -> String {
    let total = outcome.total_pages;
    match (truncation, reason) {
        (
            Truncation::MidPage {
                page_number,
                shown,
                full_chars,
            },
            StopReason::CharBudget,
        ) => {
            let next = (page_number + 1).min(total);
            let skip_hint = if page_number < total {
                format!(
                    "Use pages=\"{page_number}-{total}\" to continue from the start of page {page_number}, \
                     or pages=\"{next}-{total}\" to skip the remaining {} chars of it.",
                    full_chars.saturating_sub(shown)
                )
            } else {
                format!(
                    "Use pages=\"{page_number}-{total}\" with a larger max_chars to read the rest of page {page_number}."
                )
            };
            format!(
                "[Truncated: the {} char output budget was reached inside page {page_number} \
                 (returned its first {shown} of {full_chars} chars). {skip_hint} \
                 The configured cap is max_output_chars.]",
                text::grouped(outcome.budget as u64)
            )
        }
        (Truncation::BeforePage { page_number }, StopReason::CharBudget) => format!(
            "[Truncated: the {} char output budget was reached before page {page_number} \
             ({} of {} selected pages returned). Continue with pages=\"{page_number}-{total}\", \
             or raise max_chars up to max_output_chars.]",
            text::grouped(outcome.budget as u64),
            outcome.blocks.len(),
            outcome.selected_pages
        ),
        (Truncation::BeforePage { page_number }, StopReason::PageLimit) => format!(
            "[Truncated: at most {MAX_PAGES_PER_READ} page(s) are returned per call, so the response \
             stops at page {page_number} ({} of {} selected pages returned). \
             Continue with pages=\"{page_number}-{total}\".]",
            outcome.blocks.len(),
            outcome.selected_pages
        ),
        (Truncation::MidPage { page_number, .. }, StopReason::PageLimit) => format!(
            "[Truncated: at most {MAX_PAGES_PER_READ} page(s) are returned per call, so page \
             {page_number} is partial. Continue with pages=\"{page_number}-{total}\".]"
        ),
    }
}

/// Renders a `search_pdf` response.
pub fn search(outcome: &SearchOutcome) -> String {
    if outcome.hits.is_empty() {
        let mut message = format!(
            "No matches found in {} (scanned {} of {} pages).",
            outcome.file_name, outcome.scanned_pages, outcome.total_pages
        );
        if outcome.scanned_chars == 0 {
            message.push_str("\n");
            message.push_str(SCAN_HINT);
        }
        return message;
    }

    let mut lines = Vec::with_capacity(outcome.hits.len() + 2);
    lines.push(format!(
        "Found {} match(es) in {} (scanned {} of {} pages).",
        outcome.hits.len(),
        outcome.file_name,
        outcome.scanned_pages,
        outcome.total_pages
    ));
    for hit in &outcome.hits {
        lines.push(format!("[Page {}]: {}", hit.page_number, hit.snippet));
    }
    if outcome.limit_reached {
        lines.push(format!(
            "[Stopped at the {}-match limit; more matches may exist. Raise max_matches (up to 200) \
             or narrow `pages`.]",
            outcome.limit
        ));
    }
    lines.join("\n")
}

/// Renders a `get_pdf_info` response.
pub fn info(outcome: &InfoOutcome) -> String {
    let mut lines = Vec::new();
    lines.push(format!("File: {}", outcome.file_name));
    lines.push(format!("Absolute Path: {}", outcome.path));
    lines.push(format!(
        "File Size: {} ({} bytes)",
        text::human_size(outcome.size_bytes),
        text::grouped(outcome.size_bytes)
    ));
    lines.push(match outcome.pages {
        Some(pages) => format!("Pages: {pages}"),
        None => "Pages: unknown (document could not be opened)".to_string(),
    });
    lines.push(format!(
        "PDF Version: {}",
        outcome.pdf_version.as_deref().unwrap_or("unknown")
    ));
    match (&outcome.encryption_detail, outcome.encrypted) {
        (Some(detail), _) => lines.push(format!("Encrypted: true - {detail}")),
        (None, true) => lines.push("Encrypted: true".to_string()),
        (None, false) => lines.push("Encrypted: false".to_string()),
    }

    if let Some(note) = &outcome.note {
        lines.push(format!("Note: {note}"));
    }

    lines.push(String::new());
    if outcome.metadata.is_empty() {
        lines.push("Metadata: (none)".to_string());
    } else {
        lines.push("Metadata:".to_string());
        for (label, value) in &outcome.metadata {
            lines.push(format!("  {label}: {value}"));
        }
    }

    lines.push(String::new());
    if outcome.outline.is_empty() {
        lines.push("Table of Contents / Outline: (none)".to_string());
    } else {
        let suffix = if outcome.outline_truncated {
            " (truncated; raise max_outline_entries for more)"
        } else {
            ""
        };
        lines.push(format!(
            "Table of Contents / Outline ({} entries){suffix}:",
            outcome.outline.len()
        ));
        for entry in &outcome.outline {
            let indent = "  ".repeat(entry.depth + 1);
            match entry.page_number {
                Some(page) => lines.push(format!("{indent}- {} (Page {page})", entry.title)),
                None => lines.push(format!("{indent}- {}", entry.title)),
            }
        }
    }

    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::types::{OutlineEntry, PageBlock, PageTextSource, SearchHit};

    fn block(page: usize, total: usize, text: &str) -> PageBlock {
        PageBlock {
            page_number: page,
            total_pages: total,
            full_chars: text::char_count(text),
            shown: text.to_string(),
            source: PageTextSource::Extracted,
        }
    }

    #[test]
    fn read_prints_one_header_per_page() {
        let outcome = ReadOutcome {
            total_pages: 2,
            budget: 20_000,
            blocks: vec![block(1, 2, "hello"), block(2, 2, "world")],
            truncation: None,
            stop_reason: None,
            selected_pages: 2,
        };
        let rendered = read(&outcome);
        assert!(rendered.starts_with("--- Page 1/2 (5 chars) ---\nhello"));
        assert!(rendered.contains("--- Page 2/2 (5 chars) ---\nworld"));
    }

    #[test]
    fn mid_page_truncation_names_the_page_and_resume_options() {
        let outcome = ReadOutcome {
            total_pages: 10,
            budget: 20_000,
            blocks: vec![block(3, 10, "partial")],
            truncation: Some(Truncation::MidPage {
                page_number: 3,
                shown: 7,
                full_chars: 900,
            }),
            stop_reason: Some(StopReason::CharBudget),
            selected_pages: 8,
        };
        let rendered = read(&outcome);
        assert!(rendered.contains("inside page 3"));
        assert!(rendered.contains("first 7 of 900 chars"));
        assert!(rendered.contains("pages=\"3-10\""));
        assert!(rendered.contains("pages=\"4-10\""));
    }

    #[test]
    fn before_page_truncation_counts_returned_pages() {
        let outcome = ReadOutcome {
            total_pages: 10,
            budget: 2_000,
            blocks: vec![block(1, 10, "text")],
            truncation: Some(Truncation::BeforePage { page_number: 2 }),
            stop_reason: Some(StopReason::CharBudget),
            selected_pages: 10,
        };
        let rendered = read(&outcome);
        assert!(rendered.contains("before page 2"));
        assert!(rendered.contains("1 of 10 selected pages"));
    }

    #[test]
    fn page_limit_truncation_is_distinguishable() {
        let outcome = ReadOutcome {
            total_pages: 900,
            budget: 20_000,
            blocks: vec![block(1, 900, "text")],
            truncation: Some(Truncation::BeforePage { page_number: 2 }),
            stop_reason: Some(StopReason::PageLimit),
            selected_pages: 900,
        };
        let rendered = read(&outcome);
        assert!(rendered.contains("at most 500 page(s)"));
    }

    #[test]
    fn empty_page_text_is_flagged_as_a_probable_scan() {
        let outcome = ReadOutcome {
            total_pages: 3,
            budget: 20_000,
            blocks: vec![block(1, 3, "")],
            truncation: None,
            stop_reason: None,
            selected_pages: 1,
        };
        let rendered = read(&outcome);
        assert!(rendered.contains("No extractable text"));
        assert!(rendered.contains("OCR"));
    }

    #[test]
    fn search_over_empty_pages_mentions_ocr() {
        let outcome = SearchOutcome {
            file_name: "scan.pdf".into(),
            total_pages: 10,
            scanned_pages: 10,
            scanned_chars: 0,
            hits: Vec::new(),
            limit: 15,
            limit_reached: false,
        };
        assert!(search(&outcome).contains("No extractable text"));
    }

    #[test]
    fn search_lists_pages_and_limits() {
        let outcome = SearchOutcome {
            file_name: "a.pdf".into(),
            total_pages: 12,
            scanned_pages: 12,
            scanned_chars: 5_000,
            hits: vec![SearchHit {
                page_number: 4,
                snippet: "laser amplifier".into(),
            }],
            limit: 15,
            limit_reached: true,
        };
        let rendered = search(&outcome);
        assert!(rendered.contains("Found 1 match(es)"));
        assert!(rendered.contains("[Page 4]: laser amplifier"));
        assert!(rendered.contains("15-match limit"));
    }

    #[test]
    fn search_reports_scanned_pages_when_empty() {
        let outcome = SearchOutcome {
            file_name: "a.pdf".into(),
            total_pages: 12,
            scanned_pages: 3,
            scanned_chars: 1_200,
            hits: Vec::new(),
            limit: 15,
            limit_reached: false,
        };
        assert_eq!(
            search(&outcome),
            "No matches found in a.pdf (scanned 3 of 12 pages)."
        );
    }

    #[test]
    fn info_renders_metadata_and_outline() {
        let outcome = InfoOutcome {
            file_name: "a.pdf".into(),
            path: "/tmp/a.pdf".into(),
            size_bytes: 2_048,
            pages: Some(3),
            pdf_version: Some("1.7".into()),
            encrypted: false,
            encryption_detail: None,
            metadata: vec![("Title".into(), "Report".into())],
            outline: vec![
                OutlineEntry {
                    depth: 0,
                    title: "Intro".into(),
                    page_number: Some(1),
                },
                OutlineEntry {
                    depth: 1,
                    title: "Details".into(),
                    page_number: None,
                },
            ],
            outline_truncated: false,
            note: None,
        };
        let rendered = info(&outcome);
        assert!(rendered.contains("File Size: 2.0 KB (2,048 bytes)"));
        assert!(rendered.contains("  Title: Report"));
        assert!(rendered.contains("  - Intro (Page 1)"));
        assert!(rendered.contains("    - Details"));
    }

    #[test]
    fn info_marks_encrypted_documents() {
        let outcome = InfoOutcome {
            file_name: "a.pdf".into(),
            path: "/tmp/a.pdf".into(),
            size_bytes: 1,
            pages: None,
            pdf_version: None,
            encrypted: true,
            encryption_detail: None,
            metadata: Vec::new(),
            outline: Vec::new(),
            outline_truncated: false,
            note: Some("password required".into()),
        };
        let rendered = info(&outcome);
        assert!(rendered.contains("Encrypted: true"));
        assert!(rendered.contains("Pages: unknown"));
        assert!(rendered.contains("Note: password required"));
        assert!(rendered.contains("Metadata: (none)"));
        assert!(rendered.contains("Outline: (none)"));
    }
}
