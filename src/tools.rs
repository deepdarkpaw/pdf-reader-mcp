//! MCP tool definitions.
//!
//! The tool names and arguments stay compatible with the original Python
//! server (`read_pdf`, `get_pdf_info`, `search_pdf`) so existing prompts keep
//! working. Behavioural upgrades:
//!
//! - failures are reported as MCP tool errors instead of `"Error: ..."` text,
//! - `password` is accepted by every tool,
//! - `search_pdf` can be restricted to a page range and made case-sensitive,
//! - `read_pdf` reports exactly where a truncated response stopped.

use rmcp::handler::server::wrapper::Parameters;
use rmcp::schemars::JsonSchema;
use rmcp::serde::Deserialize;
use rmcp::{tool, tool_handler, tool_router};

use crate::engine::Engine;
use crate::engine::types::{DocRequest, InfoRequest, ReadRequest, SearchRequest};
use crate::error::{ToolError, tool_error_message};
use crate::path_util;
use crate::render;

/// Default number of match snippets returned by `search_pdf`.
const DEFAULT_MAX_MATCHES: usize = 15;
/// Default context characters on each side of a search match.
const DEFAULT_CONTEXT_CHARS: usize = 150;

/// MCP server state shared by every tool handler.
#[derive(Clone)]
pub struct PdfReaderServer {
    engine: Engine,
}

impl PdfReaderServer {
    /// Creates a server backed by an already-started engine.
    pub fn new(engine: Engine) -> Self {
        Self { engine }
    }
}

/// Arguments for `read_pdf`.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct ReadPdfArgs {
    /// Absolute or relative path to the PDF file. Quotes and a leading `~` are
    /// accepted.
    pub file_path: String,
    /// Pages to read, 1-indexed. Forms: "3", "1-5", "2,7,10-12", "-5" (start
    /// to 5), "10-" (10 to the end), or "all". Omit to read from page 1.
    #[serde(default)]
    pub pages: Option<String>,
    /// Maximum characters to return (characters, not bytes). Defaults to the
    /// configured `default_max_chars` (20000) and is capped by
    /// `max_output_chars`.
    #[serde(default)]
    pub max_chars: Option<usize>,
    /// Password for an encrypted PDF.
    #[serde(default)]
    pub password: Option<String>,
}

/// Arguments for `get_pdf_info`.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct InfoArgs {
    /// Absolute or relative path to the PDF file.
    pub file_path: String,
    /// Include the outline/bookmark tree. Defaults to true.
    #[serde(default)]
    pub include_outline: Option<bool>,
    /// Maximum outline entries to print. Defaults to the configured
    /// `max_outline_entries` (200).
    #[serde(default)]
    pub max_outline_entries: Option<usize>,
    /// Password for an encrypted PDF.
    #[serde(default)]
    pub password: Option<String>,
}

/// Arguments for `search_pdf`.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct SearchArgs {
    /// Absolute or relative path to the PDF file.
    pub file_path: String,
    /// Text to look for. Matched literally (not as a regular expression).
    pub query: String,
    /// Maximum number of match snippets to return. Defaults to 15, maximum 200.
    #[serde(default = "default_max_matches")]
    pub max_matches: usize,
    /// Context characters before and after each match. Defaults to 150.
    #[serde(default = "default_context_chars")]
    pub context_chars: usize,
    /// Pages to search, 1-indexed, same syntax as `read_pdf`. Defaults to all.
    #[serde(default)]
    pub pages: Option<String>,
    /// Match case exactly. Defaults to false (case-insensitive).
    #[serde(default)]
    pub case_sensitive: bool,
    /// Password for an encrypted PDF.
    #[serde(default)]
    pub password: Option<String>,
}

fn default_max_matches() -> usize {
    DEFAULT_MAX_MATCHES
}

fn default_context_chars() -> usize {
    DEFAULT_CONTEXT_CHARS
}

#[tool_router]
impl PdfReaderServer {
    /// Read text from a local PDF file.
    ///
    /// Returns the text of the selected pages, each preceded by a
    /// `--- Page N/M (chars) ---` header. Long results are cut at `max_chars`;
    /// the trailing note states which page was cut and how to continue.
    /// Use `get_pdf_info` first to learn the page count and outline, and
    /// `search_pdf` to locate a topic before reading.
    #[tool(annotations(title = "Read PDF", read_only_hint = true))]
    async fn read_pdf(&self, Parameters(args): Parameters<ReadPdfArgs>) -> Result<String, String> {
        let request = ReadRequest {
            doc: DocRequest {
                path: path_util::resolve(&args.file_path),
                password: clean_password(args.password),
            },
            pages: args.pages,
            max_chars: args.max_chars,
        };
        tracing::info!(
            path = %args.file_path,
            pages = ?request.pages,
            max_chars = ?request.max_chars,
            "read_pdf"
        );
        self.engine
            .read(request)
            .await
            .map(|outcome| render::read(&outcome))
            .map_err(|err| report(&err))
    }

    /// Inspect a PDF: page count, PDF version, encryption, metadata and the
    /// outline/bookmark tree.
    ///
    /// Call this before reading an unfamiliar document: it is cheaper than
    /// paging through the file and reveals whether a password is required.
    #[tool(annotations(title = "PDF info", read_only_hint = true))]
    async fn get_pdf_info(&self, Parameters(args): Parameters<InfoArgs>) -> Result<String, String> {
        let request = InfoRequest {
            doc: DocRequest {
                path: path_util::resolve(&args.file_path),
                password: clean_password(args.password),
            },
            include_outline: args.include_outline.unwrap_or(true),
            max_outline_entries: args.max_outline_entries,
        };
        tracing::info!(path = %args.file_path, "get_pdf_info");
        self.engine
            .info(request)
            .await
            .map(|outcome| render::info(&outcome))
            .map_err(|err| report(&err))
    }

    /// Search a PDF for text or keywords.
    ///
    /// Matching is literal and case-insensitive by default; each hit reports
    /// the page number and up to `context_chars` characters of surrounding
    /// text. Search a topic first, then read only the pages that matched.
    #[tool(annotations(title = "Search PDF", read_only_hint = true))]
    async fn search_pdf(&self, Parameters(args): Parameters<SearchArgs>) -> Result<String, String> {
        let request = SearchRequest {
            doc: DocRequest {
                path: path_util::resolve(&args.file_path),
                password: clean_password(args.password),
            },
            query: args.query,
            pages: args.pages,
            max_matches: args.max_matches,
            context_chars: args.context_chars,
            case_sensitive: args.case_sensitive,
        };
        tracing::info!(
            path = %args.file_path,
            query = %request.query,
            pages = ?request.pages,
            "search_pdf"
        );
        self.engine
            .search(request)
            .await
            .map(|outcome| render::search(&outcome))
            .map_err(|err| report(&err))
    }
}

// Keep `version` in sync with Cargo.toml; the macro accepts literals only.
#[tool_handler(
    name = "pdf-reader",
    version = "0.1.0",
    instructions = "Read, inspect and search local PDF files. Start with get_pdf_info for the page count, \
outline and metadata, use search_pdf to find a topic, then read_pdf with a pages range. \
Scanned PDFs contain no extractable text; those calls return little or no text."
)]
impl rmcp::ServerHandler for PdfReaderServer {}

/// Drops blank passwords so PDFium treats the document as unencrypted.
fn clean_password(password: Option<String>) -> Option<String> {
    password
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

/// Logs a failure and converts it to the message returned to the MCP client.
fn report(err: &ToolError) -> String {
    match err {
        ToolError::NotFound(_)
        | ToolError::NotAFile(_)
        | ToolError::TooLarge { .. }
        | ToolError::BadPageSelection { .. }
        | ToolError::EmptyPageSelection { .. }
        | ToolError::EmptyQuery => tracing::warn!(error = %err, "tool call rejected"),
        other => tracing::error!(error = %other, "tool call failed"),
    }
    tool_error_message(err)
}
