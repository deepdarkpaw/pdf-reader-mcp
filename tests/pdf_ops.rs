//! End-to-end tests of the PDF engine against a generated fixture document.

mod support;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use pdf_reader_mcp::engine::types::{
    DocRequest, ImageOutcome, ImagePayload, ImageRequest, ImageStop, ImageTarget, InfoRequest,
    ReadRequest, SearchRequest, StopReason, Truncation,
};
use pdf_reader_mcp::imaging::OutputFormat;
use pdf_reader_mcp::render;
use pdf_reader_mcp::{
    config::Config,
    engine::{binding, ops::Core},
};

// pdfium-render initializes a process-wide binding only once. Serialize calls so
// every test exercises the engine instead of treating later binding failures as skips.
fn core() -> MutexGuard<'static, Core> {
    static ENGINE: OnceLock<Mutex<Core>> = OnceLock::new();
    ENGINE
        .get_or_init(|| {
            let exe_dir = Path::new(env!("CARGO_BIN_EXE_pdf-reader"))
                .parent()
                .unwrap();
            let config = Arc::new(Config::default());
            let bound =
                binding::load(&config, exe_dir).expect("PDFium required for integration tests");
            Mutex::new(Core::new(config, bound.pdfium))
        })
        .lock()
        .unwrap_or_else(|err| err.into_inner())
}

fn temp_fixture(name: &str) -> (tempfile::TempDir, PathBuf) {
    let dir = support::scratch_dir();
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
    let mut core = core();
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
    let mut core = core();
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
    let mut core = core();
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
    let mut core = core();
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
    let mut core = core();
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
    let mut core = core();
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
    let mut core = core();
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
    let mut core = core();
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
    let mut core = core();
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
    let mut core = core();
    let (_dir, path) = temp_fixture("cache.pdf");

    let (pages_before, _, hits_before, misses_before) = core.cache_stats();
    let first = core
        .read(read_request(&path, Some("2"), None))
        .expect("read should succeed");
    let second = core
        .read(read_request(&path, Some("2"), None))
        .expect("read should succeed");

    assert_eq!(first.blocks[0].shown, second.blocks[0].shown);

    let (pages, _, hits, misses) = core.cache_stats();
    assert_eq!(pages, pages_before + 1);
    assert_eq!(misses, misses_before + 1);
    assert_eq!(
        hits,
        hits_before + 1,
        "the second read should hit the cache"
    );
}

#[test]
fn non_ascii_paths_are_supported() {
    let mut core = core();
    let (_dir, path) = temp_fixture("中文 文档.pdf");

    let outcome = core
        .read(read_request(&path, Some("2"), None))
        .expect("a CJK path should open");

    assert!(outcome.blocks[0].shown.contains("PAGE-TWO"));
}

#[test]
fn missing_files_report_a_not_found_error() {
    let mut core = core();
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
    let mut core = core();
    let dir = support::scratch_dir();
    let attempt = core.read(read_request(dir.path(), None, None));
    let message = attempt.unwrap_err().to_string();
    assert!(message.contains("not a regular file"), "got: {message}");
}

#[test]
fn non_pdf_content_reports_a_parse_error() {
    let mut core = core();
    let dir = support::scratch_dir();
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
    let mut core = core();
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
    let mut core = core();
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

fn inline_images(
    path: &Path,
    pages: Option<&str>,
    min_side: u32,
    max_images: usize,
) -> ImageOutcome {
    core()
        .extract_images(ImageRequest {
            doc: DocRequest {
                path: path.to_path_buf(),
                password: None,
            },
            pages: pages.map(str::to_string),
            max_images,
            min_side,
            format: OutputFormat::Png,
            target: ImageTarget::Inline {
                max_dimension: 1568,
                budget_bytes: 4 * 1024 * 1024,
            },
            file_stem: None,
            known_images: Default::default(),
        })
        .expect("image extraction should succeed")
}

#[test]
fn read_headers_count_images_above_the_decoration_threshold() {
    let (_dir, path) = temp_fixture("image-count.pdf");
    let outcome = core()
        .read(read_request(&path, Some("1-4"), Some(50_000)))
        .expect("read should succeed");
    let counts: Vec<usize> = outcome.blocks.iter().map(|block| block.images).collect();
    // Page 2 also holds a 4x4 decoration, which is below the 24 px threshold.
    assert_eq!(counts, vec![0, 1, 1, 0]);
    let rendered = render::read(&outcome);
    assert!(rendered.contains("--- Page 2/4 ("), "{rendered}");
    assert!(rendered.contains(" chars, 1 image) ---"));
}

#[test]
fn extracts_the_embedded_image_with_its_pixels_intact() {
    let (_dir, path) = temp_fixture("extract.pdf");
    let outcome = inline_images(&path, Some("2"), 24, 8);

    assert_eq!(outcome.scanned_pages, 1);
    assert_eq!(outcome.images.len(), 1);
    assert_eq!(outcome.skipped_small, 1, "the 4x4 decoration is skipped");
    assert!(outcome.failures.is_empty(), "{:?}", outcome.failures);

    let image = &outcome.images[0];
    assert_eq!((image.page_number, image.index_on_page), (2, 1));
    assert_eq!(
        (image.source_width, image.source_height),
        (support::GRADIENT_SIDE, support::GRADIENT_SIDE)
    );
    let ImagePayload::Inline(encoded) = &image.payload else {
        panic!("expected an inline image");
    };
    assert_eq!(encoded.mime, "image/png");

    let decoded = image::load_from_memory(&encoded.bytes)
        .expect("valid PNG")
        .to_rgb8();
    assert_eq!(
        decoded.dimensions(),
        (support::GRADIENT_SIDE, support::GRADIENT_SIDE)
    );
    for (x, y) in [(0, 0), (31, 0), (0, 31), (17, 9)] {
        let actual = decoded.get_pixel(x, y).0;
        let expected = support::gradient_pixel(x, y);
        for channel in 0..3 {
            assert!(
                actual[channel].abs_diff(expected[channel]) <= 2,
                "pixel ({x},{y}) is {actual:?}, expected {expected:?}"
            );
        }
    }
}

#[test]
fn identical_images_on_later_pages_are_deduplicated() {
    let (_dir, path) = temp_fixture("dedupe.pdf");
    let outcome = inline_images(&path, None, 24, 8);
    assert_eq!(outcome.scanned_pages, 4);
    assert_eq!(outcome.images.len(), 1);
    assert_eq!(outcome.skipped_duplicate, 1);
}

#[test]
fn min_side_controls_which_images_are_returned() {
    let (_dir, path) = temp_fixture("min-side.pdf");
    let all = inline_images(&path, Some("2"), 1, 8);
    assert_eq!(all.images.len(), 2);
    assert_eq!(all.images[1].index_on_page, 2);
    assert_eq!(all.images[1].source_width, support::DECORATION_SIDE);

    let none = inline_images(&path, Some("2"), 64, 8);
    assert!(none.images.is_empty());
    assert_eq!(none.skipped_small, 2);
}

#[test]
fn max_images_stops_with_a_resume_point() {
    let (_dir, path) = temp_fixture("limit.pdf");
    let outcome = inline_images(&path, Some("2"), 1, 1);
    assert_eq!(outcome.images.len(), 1);
    assert_eq!(outcome.stop, Some((ImageStop::Limit, 2, 2)));
    assert!(render::images_summary(&outcome).contains("pages=\"2-4\""));
}

#[test]
fn the_inline_budget_is_never_exceeded() {
    let (_dir, path) = temp_fixture("budget-images.pdf");
    let outcome = core()
        .extract_images(ImageRequest {
            doc: DocRequest {
                path: path.clone(),
                password: None,
            },
            pages: Some("2".into()),
            max_images: 8,
            min_side: 24,
            format: OutputFormat::Png,
            target: ImageTarget::Inline {
                max_dimension: 1568,
                budget_bytes: 16,
            },
            file_stem: None,
            known_images: Default::default(),
        })
        .expect("image extraction should succeed");
    assert!(outcome.images.is_empty());
    assert_eq!(outcome.stop, Some((ImageStop::Budget, 2, 1)));
}

#[test]
fn saving_writes_files_and_keeps_existing_ones() {
    let (dir, path) = temp_fixture("save.pdf");
    let output = dir.path().join("images out");
    let request = |overwrite: bool| ImageRequest {
        doc: DocRequest {
            path: path.clone(),
            password: None,
        },
        pages: None,
        max_images: 100,
        min_side: 24,
        format: OutputFormat::Auto,
        target: ImageTarget::Directory {
            dir: output.clone(),
            overwrite,
        },
        file_stem: None,
        known_images: Default::default(),
    };

    let first = core()
        .extract_images(request(false))
        .expect("save should succeed");
    assert_eq!(first.images.len(), 1);
    let ImagePayload::Saved { path: saved, .. } = &first.images[0].payload else {
        panic!("expected a saved image, got {:?}", first.images[0].payload);
    };
    assert!(saved.ends_with("save-p0002-01.png"), "{saved}");
    let written = image::open(saved).expect("saved PNG opens");
    assert_eq!(written.width(), support::GRADIENT_SIDE);

    let second = core()
        .extract_images(request(false))
        .expect("save should succeed");
    assert!(matches!(
        second.images[0].payload,
        ImagePayload::AlreadyExists { .. }
    ));

    let third = core()
        .extract_images(request(true))
        .expect("save should succeed");
    assert!(matches!(
        third.images[0].payload,
        ImagePayload::Saved { .. }
    ));
}

#[test]
fn saving_into_a_file_path_is_rejected() {
    let (_dir, path) = temp_fixture("not-a-dir.pdf");
    let message = core()
        .extract_images(ImageRequest {
            doc: DocRequest {
                path: path.clone(),
                password: None,
            },
            pages: None,
            max_images: 10,
            min_side: 24,
            format: OutputFormat::Png,
            target: ImageTarget::Directory {
                dir: path.clone(),
                overwrite: false,
            },
            file_stem: None,
            known_images: Default::default(),
        })
        .unwrap_err()
        .to_string();
    assert!(message.contains("not a directory"), "{message}");
}
