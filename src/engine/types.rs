//! Request and outcome types exchanged between the MCP layer and the PDF
//! engine worker.
//!
//! The engine returns structured data; turning it into text is the renderer's
//! job. That split keeps the PDF code testable without string comparisons.

use std::collections::HashSet;
use std::path::PathBuf;

use crate::imaging::{Encoded, OutputFormat};

/// Upper bound on pages returned by one `read_pdf` call.
pub const MAX_PAGES_PER_READ: usize = 500;

/// Upper bound on `search_pdf.max_matches`.
pub const MAX_SEARCH_MATCHES: usize = 200;

/// Upper bound on `search_pdf.context_chars`.
pub const MAX_CONTEXT_CHARS: usize = 4_000;

/// Images smaller than this on either side are treated as decoration by default
/// (rules, bullets, spacer pixels) and are not counted in `read_pdf` headers.
pub const DEFAULT_MIN_IMAGE_SIDE: u32 = 24;

/// Images with more pixels than this are skipped to keep memory bounded
/// (64 M pixels is roughly a 256 MB RGBA buffer).
pub const MAX_IMAGE_PIXELS: u64 = 64_000_000;

/// Where the text of a page came from during assembly.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageTextSource {
    /// The page text was already in the bounded cache.
    Cache,
    /// The page text was extracted during this call.
    Extracted,
}

/// One page included in a `read_pdf` response.
#[derive(Debug, Clone)]
pub struct PageBlock {
    /// 1-indexed page number.
    pub page_number: usize,
    /// Total pages in the document.
    pub total_pages: usize,
    /// Full character count of the page before truncation.
    pub full_chars: usize,
    /// Text returned to the caller (possibly truncated).
    pub shown: String,
    /// Images on the page (see [`DEFAULT_MIN_IMAGE_SIDE`]).
    pub images: usize,
    /// Origin of the text, used to report cache efficiency in the log.
    pub source: PageTextSource,
}

/// How a `read_pdf` response ran out of budget.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Truncation {
    /// The response stops part-way through this page.
    MidPage {
        /// 1-indexed page number.
        page_number: usize,
        /// Characters of the page that were returned.
        shown: usize,
        /// Full character count of the page.
        full_chars: usize,
    },
    /// The response stops before this page, which was not included at all.
    BeforePage {
        /// 1-indexed page number.
        page_number: usize,
    },
}

/// Why a `read_pdf` response stopped early.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopReason {
    /// The character budget was exhausted.
    CharBudget,
    /// The per-call page limit was reached.
    PageLimit,
}

/// Result of a `read_pdf` call.
#[derive(Debug, Clone)]
pub struct ReadOutcome {
    /// Total pages in the document.
    pub total_pages: usize,
    /// Character budget that was applied.
    pub budget: usize,
    /// Characters of the budget used by page headers and text.
    pub used_chars: usize,
    /// Pages included, in request order.
    pub blocks: Vec<PageBlock>,
    /// Set when the response stops early.
    pub truncation: Option<Truncation>,
    /// Why the response stopped early.
    pub stop_reason: Option<StopReason>,
    /// Total selected pages, including those not returned.
    pub selected_pages: usize,
}

/// Result of a `search_pdf` call.
#[derive(Debug, Clone)]
pub struct SearchOutcome {
    /// File name without directory.
    pub file_name: String,
    /// Total pages in the document.
    pub total_pages: usize,
    /// Number of pages actually scanned.
    pub scanned_pages: usize,
    /// Characters of text extracted while scanning.
    pub scanned_chars: usize,
    /// Matches in document order.
    pub hits: Vec<SearchHit>,
    /// Maximum matches allowed.
    pub limit: usize,
    /// True when the search stopped because `limit` was reached.
    pub limit_reached: bool,
}

/// A single match returned by `search_pdf`.
#[derive(Debug, Clone)]
pub struct SearchHit {
    /// 1-indexed page number.
    pub page_number: usize,
    /// Flattened context around the match.
    pub snippet: String,
}

/// One bookmark entry returned by `get_pdf_info`.
#[derive(Debug, Clone)]
pub struct OutlineEntry {
    /// Nesting depth, 0 for top-level bookmarks.
    pub depth: usize,
    /// Bookmark title as stored in the document.
    pub title: String,
    /// 1-indexed destination page, when the bookmark points at a page.
    pub page_number: Option<usize>,
}

/// Result of a `get_pdf_info` call.
#[derive(Debug, Clone)]
pub struct InfoOutcome {
    /// File name without directory.
    pub file_name: String,
    /// Absolute path as resolved by the server.
    pub path: String,
    /// Size on disk.
    pub size_bytes: u64,
    /// Page count, absent when the document could not be opened.
    pub pages: Option<usize>,
    /// PDF version such as `1.7`.
    pub pdf_version: Option<String>,
    /// True when the document is encrypted.
    pub encrypted: bool,
    /// Security handler revision when reported by PDFium.
    pub encryption_detail: Option<String>,
    /// Metadata tags in a stable order.
    pub metadata: Vec<(String, String)>,
    /// Flattened outline entries.
    pub outline: Vec<OutlineEntry>,
    /// True when the outline list was cut off by `max_entries`.
    pub outline_truncated: bool,
    /// Extra explanation for degraded results (encrypted or unreadable files).
    pub note: Option<String>,
}

/// Arguments for loading a document.
#[derive(Debug, Clone, Default)]
pub struct DocRequest {
    /// Resolved absolute path.
    pub path: PathBuf,
    /// Optional password for encrypted documents.
    pub password: Option<String>,
}

/// Arguments for `read_pdf`.
#[derive(Debug, Clone)]
pub struct ReadRequest {
    /// Base document request.
    pub doc: DocRequest,
    /// Raw `pages` argument.
    pub pages: Option<String>,
    /// Requested output budget in characters.
    pub max_chars: Option<usize>,
}

/// Arguments for `search_pdf`.
#[derive(Debug, Clone)]
pub struct SearchRequest {
    /// Base document request.
    pub doc: DocRequest,
    /// Text to look for.
    pub query: String,
    /// Raw `pages` argument restricting the scan.
    pub pages: Option<String>,
    /// Maximum number of snippets.
    pub max_matches: usize,
    /// Context characters on each side of a match.
    pub context_chars: usize,
    /// When true, matching is case-sensitive.
    pub case_sensitive: bool,
}

/// Arguments for `get_pdf_info`.
#[derive(Debug, Clone)]
pub struct InfoRequest {
    /// Base document request.
    pub doc: DocRequest,
    /// Include the outline/bookmark tree.
    pub include_outline: bool,
    /// Maximum outline entries to return.
    pub max_outline_entries: Option<usize>,
}

/// Where extracted images go.
#[derive(Debug, Clone)]
pub enum ImageTarget {
    /// Down-scaled encodings returned in the MCP response.
    Inline {
        /// Longest side of each returned image, in pixels.
        max_dimension: u32,
        /// Total encoded bytes allowed in one response.
        budget_bytes: usize,
    },
    /// Full-resolution files written into a directory.
    Directory {
        /// Destination directory (created when missing).
        dir: PathBuf,
        /// Replace files that already exist.
        overwrite: bool,
    },
}

/// Arguments for `extract_pdf_images` / `save_pdf_images`.
#[derive(Debug, Clone)]
pub struct ImageRequest {
    /// Base document request.
    pub doc: DocRequest,
    /// Raw `pages` argument.
    pub pages: Option<String>,
    /// Maximum images to return or save.
    pub max_images: usize,
    /// Skip images smaller than this on either side.
    pub min_side: u32,
    /// Output encoding.
    pub format: OutputFormat,
    /// Inline response or directory.
    pub target: ImageTarget,
    /// File-name prefix for saved images; defaults to the PDF's own name.
    pub file_stem: Option<String>,
    /// Fingerprints of images already returned earlier in the same tool call
    /// (multi-file calls); matching images count as duplicates.
    pub known_images: HashSet<u64>,
}

/// What happened to one extracted image.
#[derive(Debug, Clone)]
pub enum ImagePayload {
    /// Encoded for the response.
    Inline(Encoded),
    /// Written to disk.
    Saved {
        /// Destination path.
        path: String,
        /// Encoded width and height.
        width: u32,
        /// Encoded height.
        height: u32,
        /// Bytes written.
        bytes: u64,
        /// File format label, `PNG` or `JPEG`.
        format: &'static str,
    },
    /// The destination already existed and `overwrite` was false.
    AlreadyExists {
        /// Existing path.
        path: String,
    },
}

/// One image found on a page.
#[derive(Debug, Clone)]
pub struct ExtractedImage {
    /// 1-indexed page number.
    pub page_number: usize,
    /// 1-based position among all image objects on the page, in content order.
    pub index_on_page: usize,
    /// Native pixel width.
    pub source_width: u32,
    /// Native pixel height.
    pub source_height: u32,
    /// Result for this image.
    pub payload: ImagePayload,
}

/// Why image extraction stopped before the end of the selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageStop {
    /// `max_images` was reached and more images exist.
    Limit,
    /// The next image would exceed the inline byte budget.
    Budget,
}

/// Result of an image extraction call.
#[derive(Debug, Clone, Default)]
pub struct ImageOutcome {
    /// File name without directory.
    pub file_name: String,
    /// Total pages in the document.
    pub total_pages: usize,
    /// Pages whose objects were visited.
    pub scanned_pages: usize,
    /// Images returned or saved, in document order.
    pub images: Vec<ExtractedImage>,
    /// Images below `min_side`.
    pub skipped_small: usize,
    /// Images identical to one already returned in this call.
    pub skipped_duplicate: usize,
    /// Images above [`MAX_IMAGE_PIXELS`].
    pub skipped_oversized: usize,
    /// Images that could not be decoded, encoded or written.
    pub failures: Vec<String>,
    /// Set when extraction stopped early: reason, 1-indexed page, image index on that page.
    pub stop: Option<(ImageStop, usize, usize)>,
    /// Destination directory for `save_pdf_images`.
    pub output_dir: Option<String>,
    /// Inline byte budget that applied, if any.
    pub budget_bytes: Option<usize>,
    /// Fingerprints of every image seen, including the request's
    /// `known_images`; passed on to the next file of a multi-file call.
    pub known_images: HashSet<u64>,
}
