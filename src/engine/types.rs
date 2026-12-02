//! Request and outcome types exchanged between the MCP layer and the PDF
//! engine worker.
//!
//! The engine returns structured data; turning it into text is the renderer's
//! job. That split keeps the PDF code testable without string comparisons.

use std::path::PathBuf;

/// Upper bound on pages returned by one `read_pdf` call.
pub const MAX_PAGES_PER_READ: usize = 500;

/// Upper bound on `search_pdf.max_matches`.
pub const MAX_SEARCH_MATCHES: usize = 200;

/// Upper bound on `search_pdf.context_chars`.
pub const MAX_CONTEXT_CHARS: usize = 4_000;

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
    /// Security handler details such as `128-bit AES (security handler revision 4)`.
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
