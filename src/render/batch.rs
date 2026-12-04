//! Rendering of multi-file tool results.
//!
//! A multi-file response starts with a one-line summary, lists each file under
//! a numbered heading carrying its full path (so a follow-up call can target
//! it), and ends with notes on files that were not processed and entries that
//! matched nothing. Files that were skipped appear only in the notes, with the
//! exact `file_path` list to continue with.

use std::path::Path;

use crate::batch::{Batch, FileMatches, ReadBatch, Skip, Status};
use crate::engine::types::{
    ImageOutcome, ImageStop, InfoOutcome, MAX_PAGES_PER_READ, MAX_SEARCH_MATCHES, ReadOutcome,
    StopReason, Truncation,
};
use crate::error::display_path;
use crate::text;

use super::{
    image_caption_in, metadata_value, outline_line, read_pages, saved_line, skipped_summary,
};

/// Metadata shown per file in a multi-file `get_pdf_info` listing.
const COMPACT_METADATA: [&str; 5] = ["Title", "Author", "Subject", "Keywords", "Creation Date"];

/// Longest metadata value shown in the compact listing, in characters.
const COMPACT_VALUE_CHARS: usize = 200;

/// File names listed in a summary line before "and N more".
const LISTED_NAMES: usize = 30;

/// `[3/12] G:\papers\a.pdf`
fn heading(index: usize, total: usize, path: &Path) -> String {
    format!("[{}/{total}] {}", index + 1, display_path(path))
}

/// `["G:\papers\a.pdf", "G:\papers\b.pdf"]`, for continuation hints.
fn path_list(paths: &[&Path]) -> String {
    let quoted: Vec<String> = paths
        .iter()
        .map(|path| format!("\"{}\"", display_path(path)))
        .collect();
    format!("[{}]", quoted.join(", "))
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| display_path(path))
}

/// Comma-separated file names, shortened after [`LISTED_NAMES`].
fn names(paths: &[&Path]) -> String {
    let mut listed: Vec<String> = paths
        .iter()
        .take(LISTED_NAMES)
        .map(|path| file_name(path))
        .collect();
    if paths.len() > LISTED_NAMES {
        listed.push(format!("and {} more", paths.len() - LISTED_NAMES));
    }
    listed.join(", ")
}

/// Notes every multi-file response shares: selection problems, the file cap
/// and the time limit.
fn common_notes<T>(batch: &Batch<T>, notes: &mut Vec<String>) {
    notes.extend(batch.notes.iter().cloned());
    if batch.omitted > 0 {
        notes.push(format!(
            "{} more matching file(s) were not processed: one call covers at most {} files \
             (max_files_per_call). Narrow file_path or list the remaining files explicitly.",
            batch.omitted, batch.limits.max_files
        ));
    }
    let late = batch.skipped(Skip::TimeLimit);
    if !late.is_empty() {
        let seconds = batch.limits.time_limit.map_or(0, |limit| limit.as_secs());
        notes.push(format!(
            "The {seconds} s time limit for one call (batch_time_limit_secs) passed before {} \
             file(s) were processed. Continue with file_path={}.",
            late.len(),
            path_list(&late)
        ));
    }
}

fn push_notes(out: &mut String, notes: &[String]) {
    if notes.is_empty() {
        return;
    }
    out.push_str("\n\nNotes:");
    for note in notes {
        out.push_str("\n- ");
        out.push_str(note);
    }
}

/// Renders a multi-file `get_pdf_info` response: a compact block per file.
pub fn info(batch: &Batch<InfoOutcome>) -> String {
    let total = batch.items.len();
    let (mut opened, mut locked, mut failed) = (0usize, 0usize, 0usize);
    let (mut pages, mut bytes) = (0usize, 0u64);
    for item in &batch.items {
        match &item.status {
            Status::Done(outcome) => {
                bytes += outcome.size_bytes;
                match outcome.pages {
                    Some(count) => {
                        opened += 1;
                        pages += count;
                    }
                    None => locked += 1,
                }
            }
            Status::Failed(_) => failed += 1,
            Status::Skipped(_) => {}
        }
    }

    let mut summary = format!("PDF info for {total} file(s): {opened} opened");
    if locked > 0 {
        summary.push_str(&format!(", {locked} need a password"));
    }
    if failed > 0 {
        summary.push_str(&format!(", {failed} failed"));
    }
    summary.push_str(&format!(
        "; {} pages and {} in total.",
        text::grouped(pages as u64),
        text::human_size(bytes)
    ));

    let mut lines = vec![summary];
    for (index, item) in batch.items.iter().enumerate() {
        match &item.status {
            Status::Done(outcome) => {
                lines.push(String::new());
                lines.push(heading(index, total, &item.path));
                compact_info(outcome, &mut lines);
            }
            Status::Failed(err) => {
                lines.push(String::new());
                lines.push(heading(index, total, &item.path));
                lines.push(format!("  Error: {err}"));
            }
            Status::Skipped(_) => {}
        }
    }

    let mut out = lines.join("\n");
    let mut notes = Vec::new();
    common_notes(batch, &mut notes);
    push_notes(&mut out, &notes);
    out
}

fn compact_info(outcome: &InfoOutcome, lines: &mut Vec<String>) {
    let pages = match outcome.pages {
        Some(count) => format!("{count} pages"),
        None => "pages unknown".to_string(),
    };
    let version = outcome
        .pdf_version
        .as_deref()
        .map_or_else(|| "PDF version unknown".to_string(), |v| format!("PDF {v}"));
    let encryption = match (&outcome.encryption_detail, outcome.encrypted) {
        (Some(detail), _) => format!("encrypted ({detail})"),
        (None, true) => "encrypted".to_string(),
        (None, false) => "not encrypted".to_string(),
    };
    lines.push(format!(
        "  {pages} | {} | {version} | {encryption}",
        text::human_size(outcome.size_bytes)
    ));
    if let Some(note) = &outcome.note {
        lines.push(format!("  Note: {note}"));
    }
    for (label, value) in &outcome.metadata {
        if COMPACT_METADATA.contains(&label.as_str()) {
            let value = text::flatten(&metadata_value(label, value));
            lines.push(format!(
                "  {label}: {}",
                text::clip(&value, COMPACT_VALUE_CHARS)
            ));
        }
    }
    if !outcome.outline.is_empty() {
        let suffix = if outcome.outline_truncated {
            "; truncated, raise max_outline_entries or call get_pdf_info on this file alone"
        } else {
            ""
        };
        lines.push(format!(
            "  Outline ({} entries{suffix}):",
            outcome.outline.len()
        ));
        for entry in &outcome.outline {
            lines.push(outline_line(entry, 2));
        }
    }
}

/// Renders a multi-file `read_pdf` response.
pub fn read(result: &ReadBatch) -> String {
    let batch = &result.batch;
    let total = batch.items.len();
    let mut out = format!(
        "Read {total} file(s). max_chars ({}) is shared: each file gets an equal share and \
         passes unused characters on to the next.",
        text::grouped(result.budget as u64)
    );
    for (index, item) in batch.items.iter().enumerate() {
        match &item.status {
            Status::Done(outcome) => {
                out.push_str(&format!(
                    "\n\n===== {} ({} pages) =====\n",
                    heading(index, total, &item.path),
                    outcome.total_pages
                ));
                let mut body = read_pages(outcome);
                if let (Some(truncation), Some(reason)) = (outcome.truncation, outcome.stop_reason)
                {
                    if !body.is_empty() {
                        body.push_str("\n\n");
                    }
                    body.push_str(&truncation_note(
                        outcome,
                        truncation,
                        reason,
                        &display_path(&item.path),
                    ));
                }
                out.push_str(&body);
            }
            Status::Failed(err) => out.push_str(&format!(
                "\n\n===== {} =====\nError: {err}",
                heading(index, total, &item.path)
            )),
            Status::Skipped(_) => {}
        }
    }

    let mut notes = Vec::new();
    let unread = batch.skipped(Skip::Budget);
    if !unread.is_empty() {
        notes.push(format!(
            "max_chars was used up before {} file(s). Continue with file_path={} and the same \
             pages, or raise max_chars (up to max_output_chars).",
            unread.len(),
            path_list(&unread)
        ));
    }
    common_notes(batch, &mut notes);
    push_notes(&mut out, &notes);
    out
}

/// Truncation note naming the file, for a file inside a multi-file read.
fn truncation_note(
    outcome: &ReadOutcome,
    truncation: Truncation,
    reason: StopReason,
    path: &str,
) -> String {
    let total = outcome.total_pages;
    let share = text::grouped(outcome.budget as u64);
    match (truncation, reason) {
        (
            Truncation::MidPage {
                page_number,
                shown,
                full_chars,
            },
            StopReason::CharBudget,
        ) => {
            let skip = if page_number < total {
                format!(
                    ", or pages=\"{}-{total}\" to skip the rest of it",
                    page_number + 1
                )
            } else {
                String::new()
            };
            format!(
                "[Truncated: this file's {share}-char share of max_chars ran out inside page \
                 {page_number} (returned {shown} of {full_chars} chars). Continue with \
                 file_path=\"{path}\" pages=\"{page_number}-{total}\"{skip}.]"
            )
        }
        (Truncation::BeforePage { page_number }, StopReason::CharBudget) => format!(
            "[Truncated: this file's {share}-char share of max_chars ran out before page \
             {page_number} ({} of {} selected pages returned). Continue with \
             file_path=\"{path}\" pages=\"{page_number}-{total}\".]",
            outcome.blocks.len(),
            outcome.selected_pages
        ),
        (
            Truncation::BeforePage { page_number } | Truncation::MidPage { page_number, .. },
            StopReason::PageLimit,
        ) => format!(
            "[Truncated: at most {MAX_PAGES_PER_READ} pages are returned per file. Continue \
             with file_path=\"{path}\" pages=\"{page_number}-{total}\".]"
        ),
    }
}

/// Renders a multi-file `search_pdf` response.
pub fn search(batch: &Batch<FileMatches>) -> String {
    let total = batch.items.len();
    let (mut found, mut shown, mut matching, mut searched) = (0usize, 0usize, 0usize, 0usize);
    let mut capped = false;
    let mut silent: Vec<&Path> = Vec::new();
    let mut textless: Vec<&Path> = Vec::new();
    for item in &batch.items {
        if let Status::Done(matches) = &item.status {
            searched += 1;
            found += matches.found;
            shown += matches.outcome.hits.len();
            capped |= matches.outcome.limit_reached;
            if matches.found > 0 {
                matching += 1;
            } else if matches.outcome.scanned_chars == 0 {
                textless.push(&item.path);
            } else {
                silent.push(&item.path);
            }
        }
    }
    let plus = if capped { "+" } else { "" };

    let mut out = if found == 0 {
        format!("No matches in the {searched} searched file(s) (of {total}).")
    } else {
        format!("Found {found}{plus} match(es) in {matching} of {total} file(s); showing {shown}.")
    };

    for (index, item) in batch.items.iter().enumerate() {
        let Status::Done(matches) = &item.status else {
            continue;
        };
        if matches.found == 0 {
            continue;
        }
        let file_plus = if matches.outcome.limit_reached {
            "+"
        } else {
            ""
        };
        out.push_str(&format!(
            "\n\n=== {}: {}{file_plus} match(es), {} pages ===",
            heading(index, total, &item.path),
            matches.found,
            matches.outcome.total_pages
        ));
        for hit in &matches.outcome.hits {
            out.push_str(&format!("\n[Page {}]: {}", hit.page_number, hit.snippet));
        }
        let hidden = matches.found - matches.outcome.hits.len();
        if hidden > 0 {
            out.push_str(&format!("\n({hidden}{file_plus} more in this file)"));
        }
    }

    let mut lines = Vec::new();
    if !silent.is_empty() {
        lines.push(format!(
            "No matches in {} file(s): {}.",
            silent.len(),
            names(&silent)
        ));
    }
    if !textless.is_empty() {
        lines.push(format!(
            "No extractable text in {} file(s), probably scans; extract_pdf_images can show \
             their pages: {}.",
            textless.len(),
            names(&textless)
        ));
    }
    for (index, item) in batch.items.iter().enumerate() {
        if let Status::Failed(err) = &item.status {
            lines.push(format!(
                "Failed {}: {err}",
                heading(index, total, &item.path)
            ));
        }
    }
    if !lines.is_empty() {
        out.push_str("\n\n");
        out.push_str(&lines.join("\n"));
    }

    let mut notes = Vec::new();
    if shown < found || capped {
        notes.push(format!(
            "Showing {shown} of {found}{plus} matches, spread across files. Raise max_matches \
             (up to {MAX_SEARCH_MATCHES}), narrow pages, or search one file to list all of its \
             matches."
        ));
    }
    common_notes(batch, &mut notes);
    push_notes(&mut out, &notes);
    out
}

/// Summary of a multi-file image call. `inline` carries `max_images` and the
/// byte budget for `extract_pdf_images`; `None` means `save_pdf_images`.
pub fn images_summary(batch: &Batch<ImageOutcome>, inline: Option<(usize, usize)>) -> String {
    let total = batch.items.len();
    let found: usize = batch
        .items
        .iter()
        .filter_map(|item| match &item.status {
            Status::Done(outcome) => Some(outcome.images.len()),
            _ => None,
        })
        .sum();

    let mut out = match inline {
        Some((max_images, budget)) => format!(
            "Extracted {found} image(s) from {total} file(s); max_images ({max_images}) and the \
             {} inline budget are shared across files.",
            text::human_size(budget as u64)
        ),
        None => {
            let directory = batch.items.iter().find_map(|item| match &item.status {
                Status::Done(outcome) => outcome.output_dir.clone(),
                _ => None,
            });
            let destination = directory
                .map(|dir| format!(" to {dir}"))
                .unwrap_or_default();
            format!("Saved {found} image(s) from {total} file(s){destination}.")
        }
    };

    for (index, item) in batch.items.iter().enumerate() {
        let path = display_path(&item.path);
        match &item.status {
            Status::Done(outcome) => {
                out.push_str(&format!(
                    "\n{}: {} image(s), scanned {} of {} pages",
                    heading(index, total, &item.path),
                    outcome.images.len(),
                    outcome.scanned_pages,
                    outcome.total_pages
                ));
                if let Some(skipped) = skipped_summary(outcome) {
                    out.push_str(&format!("; skipped {skipped}"));
                }
                if inline.is_none() {
                    for image in &outcome.images {
                        out.push_str("\n  ");
                        out.push_str(&saved_line(image));
                    }
                }
                for failure in &outcome.failures {
                    out.push_str(&format!("\n  Failed: {failure}"));
                }
                if let Some((reason, page, image)) = outcome.stop {
                    out.push_str("\n  ");
                    out.push_str(&stop_note(
                        reason,
                        page,
                        image,
                        outcome.total_pages,
                        &path,
                        inline.is_some(),
                    ));
                }
            }
            Status::Failed(err) => out.push_str(&format!(
                "\n{}: error: {err}",
                heading(index, total, &item.path)
            )),
            Status::Skipped(_) => {}
        }
    }

    let mut notes = Vec::new();
    let unscanned = batch.skipped(Skip::Budget);
    if !unscanned.is_empty() {
        let reason = if inline.is_some() {
            "max_images or the inline budget was used up"
        } else {
            "max_images was reached"
        };
        notes.push(format!(
            "{reason} before {} file(s). Continue with file_path={}.",
            unscanned.len(),
            path_list(&unscanned)
        ));
    }
    common_notes(batch, &mut notes);
    push_notes(&mut out, &notes);
    out
}

fn stop_note(
    reason: ImageStop,
    page: usize,
    image: usize,
    total_pages: usize,
    path: &str,
    inline: bool,
) -> String {
    let resume = format!("file_path=\"{path}\" pages=\"{page}-{total_pages}\"");
    match reason {
        ImageStop::Limit => format!(
            "[Stopped at page {page} image #{image}: {} reached. Continue with {resume}.]",
            if inline {
                "this file's share of max_images"
            } else {
                "max_images"
            }
        ),
        ImageStop::Budget => format!(
            "[Stopped at page {page} image #{image}: the inline budget is used up. Continue with \
             {resume}, lower max_dimension, use format=\"jpeg\", or call save_pdf_images.]"
        ),
    }
}

/// Caption for one inline image of a multi-file call, naming its PDF.
pub fn image_caption(
    position: usize,
    total: usize,
    path: &Path,
    image: &crate::engine::types::ExtractedImage,
) -> String {
    image_caption_in(position, total, image, Some(&file_name(path)))
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::Duration;

    use super::*;
    use crate::batch::{Item, Limits};
    use crate::engine::types::{OutlineEntry, PageBlock, PageTextSource, SearchHit, SearchOutcome};
    use crate::error::ToolError;

    fn limits() -> Limits {
        Limits {
            max_files: 100,
            time_limit: Some(Duration::from_secs(50)),
        }
    }

    fn batch<T>(items: Vec<(&str, Status<T>)>) -> Batch<T> {
        Batch {
            items: items
                .into_iter()
                .map(|(path, status)| Item {
                    path: PathBuf::from(path),
                    status,
                })
                .collect(),
            notes: Vec::new(),
            omitted: 0,
            limits: limits(),
        }
    }

    fn search_outcome(
        name: &str,
        hits: &[(usize, &str)],
        scanned_chars: usize,
        capped: bool,
    ) -> FileMatches {
        FileMatches {
            found: hits.len(),
            outcome: SearchOutcome {
                file_name: name.into(),
                total_pages: 10,
                scanned_pages: 10,
                scanned_chars,
                hits: hits
                    .iter()
                    .map(|(page, snippet)| SearchHit {
                        page_number: *page,
                        snippet: (*snippet).into(),
                    })
                    .collect(),
                limit: 15,
                limit_reached: capped,
            },
        }
    }

    #[test]
    fn search_groups_matches_by_file_and_summarises_the_rest() {
        let mut matches = search_outcome("a.pdf", &[(2, "alpha"), (5, "beta")], 900, true);
        matches.outcome.hits.truncate(1);
        let rendered = search(&batch(vec![
            ("/docs/a.pdf", Status::Done(matches)),
            (
                "/docs/b.pdf",
                Status::Done(search_outcome("b.pdf", &[], 900, false)),
            ),
            (
                "/docs/scan.pdf",
                Status::Done(search_outcome("scan.pdf", &[], 0, false)),
            ),
            ("/docs/c.pdf", Status::Failed(ToolError::PasswordRequired)),
            ("/docs/d.pdf", Status::Skipped(Skip::TimeLimit)),
        ]));
        assert!(
            rendered.starts_with("Found 2+ match(es) in 1 of 5 file(s); showing 1."),
            "{rendered}"
        );
        assert!(rendered.contains("=== [1/5] "), "{rendered}");
        assert!(rendered.contains(
            "a.pdf: 2+ match(es), 10 pages ===\n[Page 2]: alpha\n(1+ more in this file)"
        ));
        assert!(rendered.contains("No matches in 1 file(s): b.pdf."));
        assert!(rendered.contains("No extractable text in 1 file(s), probably scans"));
        assert!(rendered.contains("Failed [4/5] "));
        assert!(rendered.contains("requires a password"));
        assert!(rendered.contains("Showing 1 of 2+ matches"));
        assert!(rendered.contains("time limit for one call (batch_time_limit_secs)"));
        assert!(rendered.contains("d.pdf\"]"));
    }

    fn page_block(page: usize, total: usize, text: &str) -> PageBlock {
        PageBlock {
            page_number: page,
            total_pages: total,
            full_chars: text::char_count(text),
            shown: text.into(),
            images: 0,
            source: PageTextSource::Extracted,
        }
    }

    #[test]
    fn read_sections_name_each_file_and_how_to_continue() {
        let truncated = ReadOutcome {
            total_pages: 9,
            budget: 500,
            used_chars: 500,
            blocks: vec![page_block(1, 9, "first page")],
            truncation: Some(Truncation::MidPage {
                page_number: 1,
                shown: 10,
                full_chars: 3_000,
            }),
            stop_reason: Some(StopReason::CharBudget),
            selected_pages: 9,
        };
        let result = ReadBatch {
            batch: batch(vec![
                ("/docs/a.pdf", Status::Done(truncated)),
                (
                    "/docs/b.pdf",
                    Status::Failed(ToolError::NotFound("/docs/b.pdf".into())),
                ),
                ("/docs/c.pdf", Status::Skipped(Skip::Budget)),
            ]),
            budget: 1_000,
        };
        let rendered = read(&result);
        assert!(rendered.starts_with("Read 3 file(s). max_chars (1,000) is shared"));
        assert!(rendered.contains("===== [1/3] "));
        assert!(
            rendered.contains("a.pdf (9 pages) =====\n--- Page 1/9 (10 chars) ---\nfirst page")
        );
        assert!(rendered.contains("this file's 500-char share of max_chars ran out inside page 1"));
        assert!(rendered.contains("pages=\"1-9\", or pages=\"2-9\" to skip the rest of it"));
        assert!(rendered.contains("b.pdf =====\nError: PDF file not found"));
        assert!(rendered.contains("max_chars was used up before 1 file(s)"));
        assert!(rendered.contains("c.pdf\"]"));
    }

    #[test]
    fn info_lists_a_compact_block_per_file() {
        let outcome = InfoOutcome {
            file_name: "a.pdf".into(),
            path: "/docs/a.pdf".into(),
            size_bytes: 2_048,
            pages: Some(12),
            pdf_version: Some("1.7".into()),
            encrypted: false,
            encryption_detail: None,
            metadata: vec![
                ("Title".into(), "Report".into()),
                ("Producer".into(), "pdfTeX".into()),
                ("Creation Date".into(), "D:20240115093000+08'00'".into()),
            ],
            outline: vec![OutlineEntry {
                depth: 0,
                title: "Intro".into(),
                page_number: Some(1),
            }],
            outline_truncated: true,
            note: None,
        };
        let locked = InfoOutcome {
            pages: None,
            encrypted: true,
            metadata: Vec::new(),
            outline: Vec::new(),
            outline_truncated: false,
            note: Some("password required".into()),
            ..outcome.clone()
        };
        let mut result = batch(vec![
            ("/docs/a.pdf", Status::Done(outcome)),
            ("/docs/locked.pdf", Status::Done(locked)),
            (
                "/docs/bad.pdf",
                Status::Failed(ToolError::NoPages("/docs/bad.pdf".into())),
            ),
        ]);
        result
            .notes
            .push("'/docs/old/*.pdf' matched no PDF files.".into());
        result.omitted = 4;
        let rendered = info(&result);
        assert!(rendered.starts_with(
            "PDF info for 3 file(s): 1 opened, 1 need a password, 1 failed; 12 pages and 4.0 KB in total."
        ), "{rendered}");
        assert!(
            rendered.contains("  12 pages | 2.0 KB | PDF 1.7 | not encrypted\n  Title: Report")
        );
        assert!(
            !rendered.contains("pdfTeX"),
            "compact listing omits Producer"
        );
        assert!(rendered.contains("  Creation Date: 2024-01-15 09:30:00 +08:00"));
        assert!(rendered.contains("  Outline (1 entries; truncated"));
        assert!(rendered.contains("    - Intro (Page 1)"));
        assert!(
            rendered.contains(
                "pages unknown | 2.0 KB | PDF 1.7 | encrypted\n  Note: password required"
            )
        );
        assert!(rendered.contains("  Error: PDF has no pages"));
        assert!(rendered.contains("- '/docs/old/*.pdf' matched no PDF files."));
        assert!(rendered.contains("4 more matching file(s) were not processed"));
    }
}
