//! MCP tool definitions.
//!
//! The tool names and arguments stay compatible with the original Python
//! server (`read_pdf`, `get_pdf_info`, `search_pdf`) so existing prompts keep
//! working. Behavioural upgrades:
//!
//! - failures are reported as MCP tool errors instead of `"Error: ..."` text,
//! - `password` is accepted by every tool,
//! - `search_pdf` can be restricted to a page range and made case-sensitive,
//! - `read_pdf` reports exactly where a truncated response stopped and how
//!   many images each page holds,
//! - `extract_pdf_images` returns embedded images for the model to look at,
//!   `save_pdf_images` writes them to disk at full resolution.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{CallToolResult, ContentBlock};
use rmcp::schemars::JsonSchema;
use rmcp::serde::Deserialize;
use rmcp::{tool, tool_handler, tool_router};

use crate::engine::Engine;
use crate::engine::types::{
    DEFAULT_MIN_IMAGE_SIDE, DocRequest, ImagePayload, ImageRequest, ImageTarget, InfoRequest,
    ReadRequest, SearchRequest,
};
use crate::error::{ToolError, tool_error_message};
use crate::imaging::OutputFormat;
use crate::path_util;
use crate::render;

/// Default and maximum images returned inline by `extract_pdf_images`.
const DEFAULT_INLINE_IMAGES: usize = 8;
const MAX_INLINE_IMAGES: usize = 50;
/// Default and maximum images written by `save_pdf_images`.
const DEFAULT_SAVED_IMAGES: usize = 100;
const MAX_SAVED_IMAGES: usize = 500;
/// Default longest side for inline images; matches what vision models consume.
const DEFAULT_MAX_DIMENSION: u32 = 1568;

/// Default number of match snippets returned by `search_pdf`.
const DEFAULT_MAX_MATCHES: usize = 15;
/// Default context characters on each side of a search match.
const DEFAULT_CONTEXT_CHARS: usize = 150;

/// MCP server state shared by every tool handler.
#[derive(Clone)]
pub struct PdfReaderServer {
    engine: Engine,
    inline_budget_bytes: usize,
}

impl PdfReaderServer {
    /// Creates a server backed by an already-started engine.
    pub fn new(engine: Engine, inline_budget_bytes: usize) -> Self {
        Self {
            engine,
            inline_budget_bytes,
        }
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

/// Arguments for `extract_pdf_images`.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct ExtractImagesArgs {
    /// Absolute or relative path to the PDF file.
    pub file_path: String,
    /// Pages to scan, 1-indexed, same syntax as `read_pdf`. Defaults to all pages.
    #[serde(default)]
    pub pages: Option<String>,
    /// Maximum images to return. Defaults to 8, maximum 50.
    #[serde(default)]
    pub max_images: Option<usize>,
    /// Longest side of each returned image in pixels (64-4096). Defaults to 1568.
    /// Larger images are scaled down; the native size is reported in the caption.
    #[serde(default)]
    pub max_dimension: Option<u32>,
    /// Skip images smaller than this many pixels on either side (icons, rules).
    /// Defaults to 24.
    #[serde(default)]
    pub min_side: Option<u32>,
    /// Encoding: "auto" (PNG, or JPEG for large opaque images), "png" or "jpeg".
    #[serde(default)]
    pub format: Option<OutputFormat>,
    /// Password for an encrypted PDF.
    #[serde(default)]
    pub password: Option<String>,
}

/// Arguments for `save_pdf_images`.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct SaveImagesArgs {
    /// Absolute or relative path to the PDF file.
    pub file_path: String,
    /// Directory to write images into; created when missing. Files are named
    /// `<pdf name>-p<page>-<index>.<png|jpg>`.
    pub output_dir: String,
    /// Pages to scan, 1-indexed, same syntax as `read_pdf`. Defaults to all pages.
    #[serde(default)]
    pub pages: Option<String>,
    /// Maximum images to save. Defaults to 100, maximum 500.
    #[serde(default)]
    pub max_images: Option<usize>,
    /// Skip images smaller than this many pixels on either side. Defaults to 24.
    #[serde(default)]
    pub min_side: Option<u32>,
    /// Encoding: "auto" (PNG, or JPEG for large opaque images), "png" or "jpeg".
    #[serde(default)]
    pub format: Option<OutputFormat>,
    /// Replace files that already exist. Defaults to false (existing files are kept).
    #[serde(default)]
    pub overwrite: bool,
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
                password: args.password,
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
                password: args.password,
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
                password: args.password,
            },
            query: args.query,
            pages: args.pages,
            max_matches: args.max_matches,
            context_chars: args.context_chars,
            case_sensitive: args.case_sensitive,
        };
        tracing::info!(
            path = %args.file_path,
            case_sensitive = request.case_sensitive,
            pages = ?request.pages,
            "search_pdf"
        );
        self.engine
            .search(request)
            .await
            .map(|outcome| render::search(&outcome))
            .map_err(|err| report(&err))
    }

    /// Extract the images embedded in a PDF and return them so you can look at them.
    ///
    /// Returns a summary, then for each image a caption (page, position on the
    /// page, native size) followed by the image itself. Use it for figures,
    /// photos and scanned pages (a scan is one image per page). Images are
    /// de-duplicated and scaled to `max_dimension`. Vector drawings are not
    /// images and are not returned.
    #[tool(annotations(title = "Extract PDF images", read_only_hint = true))]
    async fn extract_pdf_images(
        &self,
        Parameters(args): Parameters<ExtractImagesArgs>,
    ) -> CallToolResult {
        let request = ImageRequest {
            doc: DocRequest {
                path: path_util::resolve(&args.file_path),
                password: args.password,
            },
            pages: args.pages,
            max_images: args
                .max_images
                .unwrap_or(DEFAULT_INLINE_IMAGES)
                .clamp(1, MAX_INLINE_IMAGES),
            min_side: args.min_side.unwrap_or(DEFAULT_MIN_IMAGE_SIDE).max(1),
            format: args.format.unwrap_or_default(),
            target: ImageTarget::Inline {
                max_dimension: args
                    .max_dimension
                    .unwrap_or(DEFAULT_MAX_DIMENSION)
                    .clamp(64, 4096),
                budget_bytes: self.inline_budget_bytes,
            },
        };
        tracing::info!(
            path = %args.file_path,
            pages = ?request.pages,
            max_images = request.max_images,
            "extract_pdf_images"
        );
        match self.engine.images(request).await {
            Ok(outcome) => {
                let total = outcome.images.len();
                let mut content = Vec::with_capacity(1 + total * 2);
                content.push(ContentBlock::text(render::images_summary(&outcome)));
                for (position, image) in outcome.images.iter().enumerate() {
                    if let ImagePayload::Inline(encoded) = &image.payload {
                        content.push(ContentBlock::text(render::image_caption(
                            position + 1,
                            total,
                            image,
                        )));
                        content.push(ContentBlock::image(
                            BASE64.encode(&encoded.bytes),
                            encoded.mime,
                        ));
                    }
                }
                CallToolResult::success(content)
            }
            Err(err) => CallToolResult::error(vec![ContentBlock::text(report(&err))]),
        }
    }

    /// Save the images embedded in a PDF to a directory at full resolution.
    ///
    /// Writes one file per image and returns the list of paths. Existing files
    /// are kept unless `overwrite` is true. Use `extract_pdf_images` instead
    /// when you only need to look at the images.
    #[tool(annotations(
        title = "Save PDF images",
        read_only_hint = false,
        destructive_hint = false,
        idempotent_hint = true
    ))]
    async fn save_pdf_images(
        &self,
        Parameters(args): Parameters<SaveImagesArgs>,
    ) -> Result<String, String> {
        if args.output_dir.trim().is_empty() {
            return Err(report(&ToolError::EmptyOutputDir));
        }
        let request = ImageRequest {
            doc: DocRequest {
                path: path_util::resolve(&args.file_path),
                password: args.password,
            },
            pages: args.pages,
            max_images: args
                .max_images
                .unwrap_or(DEFAULT_SAVED_IMAGES)
                .clamp(1, MAX_SAVED_IMAGES),
            min_side: args.min_side.unwrap_or(DEFAULT_MIN_IMAGE_SIDE).max(1),
            format: args.format.unwrap_or_default(),
            target: ImageTarget::Directory {
                dir: path_util::resolve(&args.output_dir),
                overwrite: args.overwrite,
            },
        };
        tracing::info!(
            path = %args.file_path,
            output_dir = %args.output_dir,
            pages = ?request.pages,
            "save_pdf_images"
        );
        self.engine
            .images(request)
            .await
            .map(|outcome| render::images_summary(&outcome))
            .map_err(|err| report(&err))
    }
}

// Keep `version` in sync with Cargo.toml; the macro accepts literals only.
#[tool_handler(
    name = "pdf-reader",
    version = "0.1.0",
    instructions = "Read, inspect and search local PDF files. Start with get_pdf_info for the page count, \
outline and metadata, use search_pdf to find a topic, then read_pdf with a pages range. \
read_pdf page headers show how many images a page holds; call extract_pdf_images on \
those pages to look at figures, photos or scanned pages, or save_pdf_images to write \
them to a directory."
)]
impl rmcp::ServerHandler for PdfReaderServer {}

/// Logs a failure and converts it to the message returned to the MCP client.
fn report(err: &ToolError) -> String {
    match err {
        ToolError::NotFound(_)
        | ToolError::NotAFile(_)
        | ToolError::TooLarge { .. }
        | ToolError::BadPageSelection { .. }
        | ToolError::EmptyPageSelection { .. }
        | ToolError::EmptyQuery
        | ToolError::EmptyOutputDir
        | ToolError::NotADirectory(_)
        | ToolError::InvalidPassword
        | ToolError::Busy => tracing::warn!(error = %err, "tool call rejected"),
        other => tracing::error!(error = %other, "tool call failed"),
    }
    tool_error_message(err)
}
