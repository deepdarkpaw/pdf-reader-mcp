//! End-to-end tests of the PDF engine against a generated fixture document.

mod support;

use std::path::{Path, PathBuf};

use pdf_reader_mcp::engine::types::{
    DocRequest, InfoRequest, ReadRequest, SearchRequest, StopReason, Truncation,
};
use pdf_reader_mcp::render;

fn temp_fixture(name: &str) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = support::write_fixture(dir.path(), name);
    (dir, path)
}

fn read_request(path: &Path, pages: Option<&str>, max_chars: Option<usize>) -> ReadRequest {
    ReadRequest {
        doc: DocRequest {
            path: path.to_path_buf(),
            password: None,
        },
        pages: pages.map(str::to_string),
        max_chars,
    }
}

#[test]
fn fixture_opens_with_metadata_outline_and_four_pages() {
    let Some(mut core) = support::core() else {
        return;
    };
    let (_dir, path) = temp_fixture("fixture.pdf");

    let info = core
        .info(InfoRequest {
            doc: DocRequest {
                path,
                password: None,
            },
            include_outline: true,
            max_outline_entries: None,
        })
        .expect("info should succeed");

    assert_eq!(info.pages, Some(4));
    assert!(!info.encrypted);
    assert_eq!(info.pdf_version.as_deref(), Some("1.7"));
    assert!(
        info.metadata
            .contains(&("Title".into(), "Fixture Report".into()))
    );
    assert!(
        info.metadata
            .contains(&("Author".into(), "Nek Tests".into()))
    );

    assert_eq!(info.outline.len(), 3);
    assert_eq!(info.outline[0].title, "Chapter One");
    assert_eq!(info.outline[0].page_number, Some(1));
    assert_eq!(info.outline[1].title, "Section 1.1");
    assert_eq!(info.outline[1].depth, 1);
    assert_eq!(info.outline[1].page_number, Some(2));
    assert_eq!(info.outline[2].title, "Chapter Two");
    assert_eq!(info.outline[2].page_number, Some(3));

    let rendered = render::info(&info);
    assert!(rendered.contains("Pages: 4"));
    assert!(rendered.contains("  - Chapter One (Page 1)"));
}

#[test]
fn reading_a_range_returns_only_those_pages() {
    let Some(mut core) = support::core() else {
        return;
    };
    let (_dir, path) = temp_fixture("range.pdf");

    let outcome = core
        .read(read_request(&path, Some("2-3"), None))
        .expect("read should succeed");

    assert_eq!(outcome.blocks.len(), 2);
    assert_eq!(outcome.blocks[0].page_number, 2);
    assert_eq!(outcome.blocks[1].page_number, 3);
    assert!(outcome.blocks[0].shown.contains("PAGE-TWO"));
    assert!(outcome.blocks[1].shown.contains("PAGE-THREE"));
    assert!(outcome.truncation.is_none());

    let rendered = render::read(&outcome);
    assert!(rendered.starts_with("--- Page 2/4"));
    assert!(!rendered.contains("PAGE-ONE"));
}

#[test]
fn reading_without_a_page_argument_starts_at_page_one() {
    let Some(mut core) = support::core() else {
        return;
    };
    let (_dir, path) = temp_fixture("all.pdf");

    let outcome = core
        .read(read_request(&path, None, Some(50_000)))
        .expect("read should succeed");

    assert_eq!(
        outcome.blocks.first().map(|block| block.page_number),
        Some(1)
    );
    assert_eq!(outcome.selected_pages, 4);
}

#[test]
fn the_character_budget_truncates_inside_the_first_oversized_page() {
    let Some(mut core) = support::core() else {
        return;
    };
    let (_dir, path) = temp_fixture("budget.pdf");

    let outcome = core
        .read(read_request(&path, Some("1-4"), Some(1_000)))
        .expect("read should succeed");

    assert_eq!(outcome.blocks.len(), 1);
    assert_eq!(outcome.stop_reason, Some(StopReason::CharBudget));
    match outcome.truncation {
        Some(Truncation::MidPage {
            page_number,
            shown,
            full_chars,
        }) => {
            assert_eq!(page_number, 1);
            assert!(shown < full_chars);
            assert!(shown > 500, "the budget should be used, got {shown}");
        }
        other => panic!("expected a mid-page truncation, got {other:?}"),
    }

    let rendered = render::read(&outcome);
    assert!(rendered.contains("was reached inside page 1"));
    assert!(rendered.contains("pages=\"2-4\""));
}

#[test]
fn a_tiny_budget_stops_before_the_first_page() {
    let Some(mut core) = support::core() else {
        return;
    };
    let (_dir, path) = temp_fixture("tiny.pdf");

    let outcome = core
        .read(read_request(&path, Some("2-4"), Some(10)))
        .expect("read should succeed");

    assert!(outcome.blocks.is_empty());
    assert_eq!(
        outcome.truncation,
        Some(Truncation::BeforePage { page_number: 2 })
    );
    assert_eq!(outcome.stop_reason, Some(StopReason::CharBudget));
}

#[test]
fn page_headers_report_full_character_counts() {
    let Some(mut core) = support::core() else {
        return;
    };
    let (_dir, path) = temp_fixture("counts.pdf");

    let outcome = core
        .read(read_request(&path, Some("2"), None))
        .expect("read should succeed");

    let block = &outcome.blocks[0];
    assert!(block.full_chars > 40);
    assert_eq!(block.shown.chars().count(), block.full_chars);
}

#[test]
fn search_finds_matches_across_pages_and_respects_the_limit() {
    let Some(mut core) = support::core() else {
        return;
    };
    let (_dir, path) = temp_fixture("search.pdf");

    let outcome = core
        .search(SearchRequest {
            doc: DocRequest {
                path: path.to_path_buf(),
                password: None,
            },
            query: "unstable resonator".into(),
            pages: None,
            max_matches: 15,
            context_chars: 40,
            case_sensitive: false,
        })
        .expect("search should succeed");

    assert_eq!(outcome.scanned_pages, 4);
    assert_eq!(outcome.hits.len(), 2);
    assert_eq!(outcome.hits[0].page_number, 2);
    assert_eq!(outcome.hits[1].page_number, 3);
    assert!(outcome.hits[0].snippet.contains("unstable resonator"));

    let rendered = render::search(&outcome);
    assert!(rendered.contains("Found 2 match(es) in search.pdf"));
    assert!(rendered.contains("[Page 3]:"));
}

#[test]
fn search_can_be_restricted_to_a_page_range() {
    let Some(mut core) = support::core() else {
        return;
    };
    let (_dir, path) = temp_fixture("search-range.pdf");

    let outcome = core
        .search(SearchRequest {
            doc: DocRequest {
                path,
                password: None,
            },
            query: "unstable resonator".into(),
            pages: Some("3".into()),
            max_matches: 15,
            context_chars: 40,
            case_sensitive: false,
        })
        .expect("search should succeed");

    assert_eq!(outcome.scanned_pages, 1);
    assert_eq!(outcome.hits.len(), 1);
    assert_eq!(outcome.hits[0].page_number, 3);
}

#[test]
fn search_is_case_insensitive_by_default() {
    let Some(mut core) = support::core() else {
        return;
    };
    let (_dir, path) = temp_fixture("case.pdf");

    let insensitive = core
        .search(SearchRequest {
            doc: DocRequest {
                path: path.to_path_buf(),
                password: None,
            },
            query: "page-two".into(),
            pages: None,
            max_matches: 5,
            context_chars: 20,
            case_sensitive: false,
        })
        .expect("search should succeed");
    assert_eq!(insensitive.hits.len(), 1);

    let sensitive = core
        .search(SearchRequest {
            doc: DocRequest {
                path,
                password: None,
            },
            query: "page-two".into(),
            pages: None,
            max_matches: 5,
            context_chars: 20,
            case_sensitive: true,
        })
        .expect("search should succeed");
    assert!(sensitive.hits.is_empty());
}

#[test]
fn a_second_read_serves_pages_from_the_cache() {
    let Some(mut core) = support::core() else {
        return;
    };
    let (_dir, path) = temp_fixture("cache.pdf");

    let first = core
        .read(read_request(&path, Some("2"), None))
        .expect("read should succeed");
    let second = core
        .read(read_request(&path, Some("2"), None))
        .expect("read should succeed");

    assert_eq!(first.blocks[0].shown, second.blocks[0].shown);

    let (pages, _, hits, _) = core.cache_stats();
    assert_eq!(pages, 1);
    assert!(hits >= 1, "the second read should hit the cache");
}

#[test]
fn non_ascii_paths_are_supported() {
    let Some(mut core) = support::core() else {
        return;
    };
    let (_dir, path) = temp_fixture("中文 文档.pdf");

    let outcome = core
        .read(read_request(&path, Some("2"), None))
        .expect("a CJK path should open");

    assert!(outcome.blocks[0].shown.contains("PAGE-TWO"));
}

#[test]
fn missing_files_report_a_not_found_error() {
    let Some(mut core) = support::core() else {
        return;
    };
    let attempt = core.read(read_request(
        &PathBuf::from("does-not-exist.pdf"),
        None,
        None,
    ));
    let message = attempt.unwrap_err().to_string();
    assert!(message.contains("PDF file not found"));
}

#[test]
fn directories_are_rejected() {
    let Some(mut core) = support::core() else {
        return;
    };
    let dir = tempfile::tempdir().expect("temp dir");
    let attempt = core.read(read_request(dir.path(), None, None));
    let message = attempt.unwrap_err().to_string();
    assert!(message.contains("not a regular file"), "got: {message}");
}

#[test]
fn non_pdf_content_reports_a_parse_error() {
    let Some(mut core) = support::core() else {
        return;
    };
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("notes.txt");
    std::fs::write(&path, b"this is not a pdf").unwrap();

    let message = core
        .read(read_request(&path, None, None))
        .unwrap_err()
        .to_string();
    assert!(message.contains("not a valid PDF"), "got: {message}");
}

#[test]
fn invalid_page_selections_are_reported() {
    let Some(mut core) = support::core() else {
        return;
    };
    let (_dir, path) = temp_fixture("bad-pages.pdf");

    let message = core
        .read(read_request(&path, Some("abc"), None))
        .unwrap_err()
        .to_string();
    assert!(message.contains("Page selection 'abc' is invalid"));

    let message = core
        .read(read_request(&path, Some("9-20"), None))
        .unwrap_err()
        .to_string();
    assert!(message.contains("matched no page"));

    let message = core
        .read(read_request(&path, Some("3-1"), None))
        .unwrap_err()
        .to_string();
    assert!(message.contains("after range end"));
}

#[test]
fn empty_search_queries_are_rejected() {
    let Some(mut core) = support::core() else {
        return;
    };
    let (_dir, path) = temp_fixture("empty-query.pdf");

    let message = core
        .search(SearchRequest {
            doc: DocRequest {
                path,
                password: None,
            },
            query: "   ".into(),
            pages: None,
            max_matches: 5,
            context_chars: 10,
            case_sensitive: false,
        })
        .unwrap_err()
        .to_string();
    assert!(message.contains("query is empty"));
}
