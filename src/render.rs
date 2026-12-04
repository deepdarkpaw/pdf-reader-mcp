//! Rendering of engine outcomes into the compact text an MCP caller reads.
//!
//! The page headers and match lines keep the shape of the original Python
//! server, so existing prompts keep working; the truncation note now states
//! exactly where the response stopped instead of guessing the next page.
//! Multi-file responses are assembled in [`batch`] from the same pieces.

pub mod batch;

use crate::engine::types::{
    ExtractedImage, ImageOutcome, ImagePayload, ImageStop, InfoOutcome, MAX_PAGES_PER_READ,
    OutlineEntry, ReadOutcome, SearchOutcome, StopReason, Truncation,
};
use crate::text;

/// Appended when the selected pages carry no extractable text.
const SCAN_HINT: &str = "[No extractable text on these pages. If they are scans or figures, call \
extract_pdf_images with the same pages to view them as images.]";

/// Header line printed before each page body (includes the trailing newline).
///
/// Shared with the engine so the character budget accounts for it exactly.
pub fn page_header(page_number: usize, total_pages: usize, chars: usize, images: usize) -> String {
    match images {
        0 => format!("--- Page {page_number}/{total_pages} ({chars} chars) ---\n"),
        1 => format!("--- Page {page_number}/{total_pages} ({chars} chars, 1 image) ---\n"),
        n => format!("--- Page {page_number}/{total_pages} ({chars} chars, {n} images) ---\n"),
    }
}

/// Renders a `read_pdf` response.
pub fn read(outcome: &ReadOutcome) -> String {
    let mut out = read_pages(outcome);
    if let (Some(truncation), Some(reason)) = (outcome.truncation, outcome.stop_reason) {
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        out.push_str(&truncation_note(outcome, truncation, reason));
    }
    out
}

/// Page blocks of a `read_pdf` outcome plus the scan hint, without the
/// truncation note.
pub(crate) fn read_pages(outcome: &ReadOutcome) -> String {
    let mut body = String::new();
    for block in &outcome.blocks {
        body.push_str(&page_header(
            block.page_number,
            block.total_pages,
            block.full_chars,
            block.images,
        ));
        body.push_str(&block.shown);
        body.push_str("\n\n");
    }
    let mut out = body.trim_end().to_string();

    if !outcome.blocks.is_empty() && outcome.blocks.iter().all(|block| block.full_chars == 0) {
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        out.push_str(SCAN_HINT);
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
            message.push('\n');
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
            lines.push(format!("  {label}: {}", metadata_value(label, value)));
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
            lines.push(outline_line(entry, 1));
        }
    }

    lines.join("\n")
}

/// A metadata value for display: dates in `YYYY-MM-DD HH:MM:SS` form, other
/// values unchanged. Unparseable dates are shown as stored.
pub(crate) fn metadata_value(label: &str, value: &str) -> String {
    if matches!(label, "Creation Date" | "Modification Date")
        && let Some(date) = text::pdf_date(value)
    {
        return date;
    }
    value.to_string()
}

/// One outline entry, indented by nesting depth plus `indent` levels.
pub(crate) fn outline_line(entry: &OutlineEntry, indent: usize) -> String {
    let indent = "  ".repeat(entry.depth + indent);
    match entry.page_number {
        Some(page) => format!("{indent}- {} (Page {page})", entry.title),
        None => format!("{indent}- {}", entry.title),
    }
}

/// Summary line(s) for an image extraction call.
pub fn images_summary(outcome: &ImageOutcome) -> String {
    let mut lines = Vec::new();
    let found = outcome.images.len();
    if found == 0 {
        lines.push(format!(
            "No images extracted from {} (scanned {} of {} pages).",
            outcome.file_name, outcome.scanned_pages, outcome.total_pages
        ));
    } else {
        let (verb, destination) = match outcome.output_dir.as_deref() {
            Some(dir) => ("Saved", format!(" to {dir}")),
            None => ("Extracted", String::new()),
        };
        lines.push(format!(
            "{verb} {found} image(s) from {}{destination} (scanned {} of {} pages).",
            outcome.file_name, outcome.scanned_pages, outcome.total_pages
        ));
    }

    if let Some(skipped) = skipped_summary(outcome) {
        lines.push(format!("Skipped: {skipped}."));
    }

    if outcome.output_dir.is_some() {
        for image in &outcome.images {
            lines.push(saved_line(image));
        }
    }

    for failure in &outcome.failures {
        lines.push(format!("Failed: {failure}"));
    }

    if let Some((reason, page, index)) = outcome.stop {
        let total = outcome.total_pages;
        lines.push(match reason {
            ImageStop::Limit => format!(
                "[Stopped at page {page} image #{index}: max_images ({found}) reached and more \
                 images exist. Continue with pages=\"{page}-{total}\" or raise max_images.]"
            ),
            ImageStop::Budget => format!(
                "[Stopped at page {page} image #{index}: the next image would exceed the inline \
                 budget of {}. Continue with pages=\"{page}-{total}\", lower max_dimension, use \
                 format=\"jpeg\", or call save_pdf_images to write full-resolution files.]",
                text::human_size(outcome.budget_bytes.unwrap_or(0) as u64)
            ),
        });
    }
    lines.join("\n")
}

/// Images left out of an extraction, e.g. `3 below min_side, 1 duplicate(s)`.
pub(crate) fn skipped_summary(outcome: &ImageOutcome) -> Option<String> {
    let mut skipped = Vec::new();
    if outcome.skipped_small > 0 {
        skipped.push(format!("{} below min_side", outcome.skipped_small));
    }
    if outcome.skipped_duplicate > 0 {
        skipped.push(format!("{} duplicate(s)", outcome.skipped_duplicate));
    }
    if outcome.skipped_oversized > 0 {
        skipped.push(format!(
            "{} larger than 64 megapixels",
            outcome.skipped_oversized
        ));
    }
    (!skipped.is_empty()).then(|| skipped.join(", "))
}

/// Caption placed before each inline image.
pub fn image_caption(position: usize, total: usize, image: &ExtractedImage) -> String {
    image_caption_in(position, total, image, None)
}

/// Caption placed before each inline image; `file` names the source PDF in
/// multi-file responses.
pub(crate) fn image_caption_in(
    position: usize,
    total: usize,
    image: &ExtractedImage,
    file: Option<&str>,
) -> String {
    let source = file.map(|name| format!("{name}, ")).unwrap_or_default();
    match &image.payload {
        ImagePayload::Inline(encoded) => {
            let label = if encoded.mime == "image/png" {
                "PNG"
            } else {
                "JPEG"
            };
            let scaled =
                if (encoded.width, encoded.height) == (image.source_width, image.source_height) {
                    String::new()
                } else {
                    format!(", shown at {}x{}", encoded.width, encoded.height)
                };
            format!(
                "[Image {position}/{total}] {source}page {}, image #{}: {}x{} px{scaled} ({label}, {})",
                image.page_number,
                image.index_on_page,
                image.source_width,
                image.source_height,
                text::human_size(encoded.bytes.len() as u64)
            )
        }
        _ => saved_line(image),
    }
}

pub(crate) fn saved_line(image: &ExtractedImage) -> String {
    match &image.payload {
        ImagePayload::Saved {
            path,
            width,
            height,
            bytes,
            format,
        } => format!(
            "- page {}, image #{}: {path} ({width}x{height} {format}, {})",
            image.page_number,
            image.index_on_page,
            text::human_size(*bytes)
        ),
        ImagePayload::AlreadyExists { path } => format!(
            "- page {}, image #{}: {path} already exists; pass overwrite=true to replace it",
            image.page_number, image.index_on_page
        ),
        ImagePayload::Inline(_) => format!(
            "- page {}, image #{} (inline)",
            image.page_number, image.index_on_page
        ),
    }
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
            images: 0,
            source: PageTextSource::Extracted,
        }
    }

    #[test]
    fn read_prints_one_header_per_page() {
        let outcome = ReadOutcome {
            total_pages: 2,
            budget: 20_000,
            used_chars: 0,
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
            used_chars: 0,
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
            used_chars: 0,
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
            used_chars: 0,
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
            used_chars: 0,
            blocks: vec![block(1, 3, "")],
            truncation: None,
            stop_reason: None,
            selected_pages: 1,
        };
        let rendered = read(&outcome);
        assert!(rendered.contains("No extractable text"));
        assert!(rendered.contains("extract_pdf_images"));
    }

    #[test]
    fn search_over_empty_pages_points_to_image_extraction() {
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

    #[test]
    fn page_headers_mention_images_only_when_present() {
        assert_eq!(page_header(2, 9, 40, 0), "--- Page 2/9 (40 chars) ---\n");
        assert_eq!(
            page_header(2, 9, 40, 1),
            "--- Page 2/9 (40 chars, 1 image) ---\n"
        );
        assert_eq!(
            page_header(2, 9, 40, 3),
            "--- Page 2/9 (40 chars, 3 images) ---\n"
        );
    }

    fn inline_image(page: usize, source: (u32, u32), shown: (u32, u32)) -> ExtractedImage {
        ExtractedImage {
            page_number: page,
            index_on_page: 1,
            source_width: source.0,
            source_height: source.1,
            payload: ImagePayload::Inline(crate::imaging::Encoded {
                mime: "image/png",
                extension: "png",
                width: shown.0,
                height: shown.1,
                bytes: vec![0; 2048],
            }),
        }
    }

    #[test]
    fn image_captions_report_native_and_shown_sizes() {
        let caption = image_caption(1, 2, &inline_image(3, (3000, 2000), (1568, 1045)));
        assert_eq!(
            caption,
            "[Image 1/2] page 3, image #1: 3000x2000 px, shown at 1568x1045 (PNG, 2.0 KB)"
        );
        let caption = image_caption(2, 2, &inline_image(4, (64, 64), (64, 64)));
        assert!(caption.ends_with("64x64 px (PNG, 2.0 KB)"));
    }

    #[test]
    fn image_summary_explains_skips_and_budget_stops() {
        let outcome = ImageOutcome {
            file_name: "a.pdf".into(),
            total_pages: 10,
            scanned_pages: 4,
            images: vec![inline_image(2, (100, 100), (100, 100))],
            skipped_small: 3,
            skipped_duplicate: 1,
            stop: Some((ImageStop::Budget, 4, 2)),
            budget_bytes: Some(4 * 1024 * 1024),
            ..Default::default()
        };
        let summary = images_summary(&outcome);
        assert!(summary.starts_with("Extracted 1 image(s) from a.pdf (scanned 4 of 10 pages)."));
        assert!(summary.contains("Skipped: 3 below min_side, 1 duplicate(s)."));
        assert!(summary.contains("inline budget of 4.0 MB"));
        assert!(summary.contains("pages=\"4-10\""));
    }

    #[test]
    fn saved_images_are_listed_with_paths() {
        let outcome = ImageOutcome {
            file_name: "a.pdf".into(),
            total_pages: 2,
            scanned_pages: 2,
            output_dir: Some("/out".into()),
            images: vec![
                ExtractedImage {
                    page_number: 1,
                    index_on_page: 2,
                    source_width: 10,
                    source_height: 10,
                    payload: ImagePayload::Saved {
                        path: "/out/a-p0001-02.png".into(),
                        width: 10,
                        height: 10,
                        bytes: 300,
                        format: "PNG",
                    },
                },
                ExtractedImage {
                    page_number: 2,
                    index_on_page: 1,
                    source_width: 10,
                    source_height: 10,
                    payload: ImagePayload::AlreadyExists {
                        path: "/out/a-p0002-01.png".into(),
                    },
                },
            ],
            ..Default::default()
        };
        let summary = images_summary(&outcome);
        assert!(summary.starts_with("Saved 2 image(s) from a.pdf to /out"));
        assert!(summary.contains("- page 1, image #2: /out/a-p0001-02.png (10x10 PNG, 300 B)"));
        assert!(summary.contains("a-p0002-01.png already exists"));
    }
}
