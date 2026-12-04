//! MCP tool definitions.
//!
//! The tool names and arguments stay compatible with the original Python
//! server (`read_pdf`, `get_pdf_info`, `search_pdf`) so existing prompts keep
//! working. Behavioural upgrades:
//!
//! - failures are reported as MCP tool errors instead of `"Error: ..."` text,
//! - `password` is accepted by every tool,
//! - `file_path` also takes a list, a directory or a glob pattern; every tool
//!   then works across those files with a shared output budget ([`batch`]),
//! - `search_pdf` can be restricted to a page range and made case-sensitive,
//! - `read_pdf` reports exactly where a truncated response stopped and how
//!   many images each page holds,
//! - `extract_pdf_images` returns embedded images for the model to look at,
//!   `save_pdf_images` writes them to disk at full resolution.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{CallToolResult, ContentBlock};
use rmcp::schemars::JsonSchema;
use rmcp::serde::Deserialize;
use rmcp::{tool, tool_handler, tool_router};

use crate::batch::{self, Batch, Limits, Status};
use crate::config::Config;
use crate::engine::Engine;
use crate::engine::types::{
    DEFAULT_MIN_IMAGE_SIDE, DocRequest, ImagePayload, ImageRequest, ImageTarget, InfoRequest,
    ReadRequest, SearchRequest,
};
use crate::error::{ToolError, display_path, tool_error_message};
use crate::imaging::OutputFormat;
use crate::pages;
use crate::path_util;
use crate::render;
use crate::sources::{self, FilePaths, Selection};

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

/// Smallest default per-file outline in a multi-file `get_pdf_info`.
const MIN_OUTLINE_SHARE: usize = 10;

/// MCP server state shared by every tool handler.
#[derive(Clone)]
pub struct PdfReaderServer {
    engine: Engine,
    config: Arc<Config>,
}

impl PdfReaderServer {
    /// Creates a server backed by an already-started engine.
    pub fn new(engine: Engine, config: Arc<Config>) -> Self {
        Self { engine, config }
    }

    fn limits(&self) -> Limits {
        Limits {
            max_files: self.config.max_files_per_call,
            time_limit: self.config.batch_time_limit(),
        }
    }

    /// Expands `file_path` on a blocking thread: it may walk directories.
    async fn select(&self, input: &FilePaths) -> Result<Selection, ToolError> {
        let input = input.clone();
        let max_files = self.config.max_files_per_call;
        tokio::task::spawn_blocking(move || sources::select(&input, max_files))
            .await
            .map_err(|err| ToolError::Internal(format!("file selection stopped: {err}")))?
    }
}

/// Arguments for `read_pdf`.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct ReadPdfArgs {
    /// PDF file to read. For several PDFs in one call, pass a list of paths, a
    /// directory (its PDF files) or a glob pattern such as "papers/**/*.pdf"
    /// (`*`, `?`, `[ab]`; `**` spans folders). Absolute or relative; quotes and
    /// a leading `~` are accepted.
    pub file_path: FilePaths,
    /// Pages to read, 1-indexed. Forms: "3", "1-5", "2,7,10-12", "-5" (start
    /// to 5), "10-" (10 to the end), or "all". Omit to read from page 1. With
    /// several files, applies to each file.
    #[serde(default)]
    pub pages: Option<String>,
    /// Maximum characters to return (characters, not bytes). Defaults to the
    /// configured `default_max_chars` (20000) and is capped by
    /// `max_output_chars`. With several files the budget is shared: each file
    /// gets an equal share and passes unused characters on.
    #[serde(default)]
    pub max_chars: Option<usize>,
    /// Password for an encrypted PDF (used for every file of the call).
    #[serde(default)]
    pub password: Option<String>,
}

/// Arguments for `get_pdf_info`.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct InfoArgs {
    /// PDF file to inspect. For several PDFs in one call, pass a list of paths,
    /// a directory (its PDF files) or a glob pattern such as "papers/**/*.pdf".
    pub file_path: FilePaths,
    /// Include the outline/bookmark tree. Defaults to true for one file and to
    /// false for several (one compact block per file).
    #[serde(default)]
    pub include_outline: Option<bool>,
    /// Maximum outline entries to print per file. Defaults to the configured
    /// `max_outline_entries` (200) for one file and to an equal share of it
    /// (at least 10) for several.
    #[serde(default)]
    pub max_outline_entries: Option<usize>,
    /// Password for an encrypted PDF (used for every file of the call).
    #[serde(default)]
    pub password: Option<String>,
}

/// Arguments for `search_pdf`.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct SearchArgs {
    /// PDF file to search. To search several PDFs at once, pass a list of
    /// paths, a directory (its PDF files) or a glob pattern such as
    /// "papers/**/*.pdf"; results are grouped by file with per-file counts.
    pub file_path: FilePaths,
    /// Text to look for. Matched literally (not as a regular expression).
    pub query: String,
    /// Maximum number of match snippets to return in total. Defaults to 15,
    /// maximum 200. With several files the snippets are spread across files.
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
    /// Password for an encrypted PDF (used for every file of the call).
    #[serde(default)]
    pub password: Option<String>,
}

/// Arguments for `extract_pdf_images`.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct ExtractImagesArgs {
    /// PDF file to extract images from. For several PDFs in one call, pass a
    /// list of paths, a directory (its PDF files) or a glob pattern such as
    /// "papers/**/*.pdf".
    pub file_path: FilePaths,
    /// Pages to scan, 1-indexed, same syntax as `read_pdf`. Defaults to all pages.
    #[serde(default)]
    pub pages: Option<String>,
    /// Maximum images to return in total. Defaults to 8, maximum 50. With
    /// several files each file gets an equal share.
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
    /// Password for an encrypted PDF (used for every file of the call).
    #[serde(default)]
    pub password: Option<String>,
}

/// Arguments for `save_pdf_images`.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct SaveImagesArgs {
    /// PDF file to save images from. For several PDFs in one call, pass a list
    /// of paths, a directory (its PDF files) or a glob pattern such as
    /// "papers/**/*.pdf".
    pub file_path: FilePaths,
    /// Directory to write images into; created when missing. Files are named
    /// `<pdf name>-p<page>-<index>.<png|jpg>`.
    pub output_dir: String,
    /// Pages to scan, 1-indexed, same syntax as `read_pdf`. Defaults to all pages.
    #[serde(default)]
    pub pages: Option<String>,
    /// Maximum images to save in total. Defaults to 100, maximum 500.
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
    /// Password for an encrypted PDF (used for every file of the call).
    #[serde(default)]
    pub password: Option<String>,
}

fn default_max_matches() -> usize {
    DEFAULT_MAX_MATCHES
}

fn default_context_chars() -> usize {
    DEFAULT_CONTEXT_CHARS
}

/// A document request whose path is filled in per file.
fn doc(password: Option<String>) -> DocRequest {
    DocRequest {
        path: PathBuf::new(),
        password,
    }
}

#[tool_router]
impl PdfReaderServer {
    /// Read text from a local PDF file, or from several PDFs at once.
    ///
    /// Returns the text of the selected pages, each preceded by a
    /// `--- Page N/M (chars) ---` header. Long results are cut at `max_chars`;
    /// the trailing note states which page was cut and how to continue.
    /// Use `get_pdf_info` first to learn the page count and outline, and
    /// `search_pdf` to locate a topic before reading. With several files, each
    /// file gets its own section and an equal share of `max_chars`.
    #[tool(annotations(title = "Read PDF", read_only_hint = true))]
    pub async fn read_pdf(
        &self,
        Parameters(args): Parameters<ReadPdfArgs>,
    ) -> Result<String, String> {
        let mut request = ReadRequest {
            doc: doc(args.password),
            pages: args.pages,
            max_chars: args.max_chars,
        };
        match self
            .select(&args.file_path)
            .await
            .map_err(|err| report(&err))?
        {
            Selection::Single(path) => {
                tracing::info!(
                    path = %args.file_path,
                    pages = ?request.pages,
                    max_chars = ?request.max_chars,
                    "read_pdf"
                );
                request.doc.path = path;
                self.engine
                    .read(request)
                    .await
                    .map(|outcome| render::read(&outcome))
                    .map_err(|err| report(&err))
            }
            Selection::Many(set) => {
                check_pages(request.pages.as_deref()).map_err(|err| report(&err))?;
                let budget = self.config.output_budget(request.max_chars);
                tracing::info!(
                    files = set.files.len(),
                    path = %args.file_path,
                    pages = ?request.pages,
                    budget,
                    "read_pdf over several files"
                );
                let result = batch::read(&self.engine, set, self.limits(), request, budget).await;
                finish("read_pdf", &result.batch, render::batch::read(&result))
            }
        }
    }

    /// Inspect a PDF: page count, PDF version, encryption, metadata and the
    /// outline/bookmark tree.
    ///
    /// Call this before reading an unfamiliar document: it is cheaper than
    /// paging through the file and reveals whether a password is required.
    /// Pass a directory or a glob pattern to get a compact overview (pages,
    /// size, title, author) of every PDF in it.
    #[tool(annotations(title = "PDF info", read_only_hint = true))]
    pub async fn get_pdf_info(
        &self,
        Parameters(args): Parameters<InfoArgs>,
    ) -> Result<String, String> {
        match self
            .select(&args.file_path)
            .await
            .map_err(|err| report(&err))?
        {
            Selection::Single(path) => {
                let request = InfoRequest {
                    doc: DocRequest {
                        path,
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
            Selection::Many(set) => {
                let files = set.files.len();
                let per_file = args.max_outline_entries.unwrap_or_else(|| {
                    (self.config.max_outline_entries / files.max(1)).max(MIN_OUTLINE_SHARE)
                });
                let template = InfoRequest {
                    doc: doc(args.password),
                    include_outline: args.include_outline.unwrap_or(false),
                    max_outline_entries: Some(per_file),
                };
                tracing::info!(files, path = %args.file_path, "get_pdf_info over several files");
                let result = batch::info(&self.engine, set, self.limits(), template).await;
                finish("get_pdf_info", &result, render::batch::info(&result))
            }
        }
    }

    /// Search one or more PDFs for text or keywords.
    ///
    /// Matching is literal and case-insensitive by default; each hit reports
    /// the page number and up to `context_chars` characters of surrounding
    /// text. Search a topic first, then read only the pages that matched.
    /// Pass a list, a directory or a glob pattern to search many PDFs at once;
    /// matches are grouped by file with a count for each file.
    #[tool(annotations(title = "Search PDF", read_only_hint = true))]
    pub async fn search_pdf(
        &self,
        Parameters(args): Parameters<SearchArgs>,
    ) -> Result<String, String> {
        if args.query.trim().is_empty() {
            return Err(report(&ToolError::EmptyQuery));
        }
        let mut request = SearchRequest {
            doc: doc(args.password),
            query: args.query,
            pages: args.pages,
            max_matches: args.max_matches,
            context_chars: args.context_chars,
            case_sensitive: args.case_sensitive,
        };
        match self
            .select(&args.file_path)
            .await
            .map_err(|err| report(&err))?
        {
            Selection::Single(path) => {
                tracing::info!(
                    path = %args.file_path,
                    case_sensitive = request.case_sensitive,
                    pages = ?request.pages,
                    "search_pdf"
                );
                request.doc.path = path;
                self.engine
                    .search(request)
                    .await
                    .map(|outcome| render::search(&outcome))
                    .map_err(|err| report(&err))
            }
            Selection::Many(set) => {
                check_pages(request.pages.as_deref()).map_err(|err| report(&err))?;
                tracing::info!(
                    files = set.files.len(),
                    path = %args.file_path,
                    case_sensitive = request.case_sensitive,
                    pages = ?request.pages,
                    "search_pdf over several files"
                );
                let result = batch::search(&self.engine, set, self.limits(), request).await;
                finish("search_pdf", &result, render::batch::search(&result))
            }
        }
    }

    /// Extract the images embedded in one or more PDFs and return them so you
    /// can look at them.
    ///
    /// Returns a summary, then for each image a caption (page, position on the
    /// page, native size) followed by the image itself. Use it for figures,
    /// photos and scanned pages (a scan is one image per page). Images are
    /// de-duplicated and scaled to `max_dimension`. Vector drawings are not
    /// images and are not returned. With several files, captions name the
    /// file and `max_images` is shared.
    #[tool(annotations(title = "Extract PDF images", read_only_hint = true))]
    pub async fn extract_pdf_images(
        &self,
        Parameters(args): Parameters<ExtractImagesArgs>,
    ) -> CallToolResult {
        let budget_bytes = self.config.inline_image_budget_bytes();
        let mut request = ImageRequest {
            doc: doc(args.password),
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
                budget_bytes,
            },
            file_stem: None,
            known_images: HashSet::new(),
        };
        let selection = match self.select(&args.file_path).await {
            Ok(selection) => selection,
            Err(err) => return CallToolResult::error(vec![ContentBlock::text(report(&err))]),
        };
        match selection {
            Selection::Single(path) => {
                tracing::info!(
                    path = %args.file_path,
                    pages = ?request.pages,
                    max_images = request.max_images,
                    "extract_pdf_images"
                );
                request.doc.path = path;
                match self.engine.images(request).await {
                    Ok(outcome) => {
                        let total = outcome.images.len();
                        let mut content =
                            vec![ContentBlock::text(render::images_summary(&outcome))];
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
            Selection::Many(set) => {
                if let Err(err) = check_pages(request.pages.as_deref()) {
                    return CallToolResult::error(vec![ContentBlock::text(report(&err))]);
                }
                let max_images = request.max_images;
                tracing::info!(
                    files = set.files.len(),
                    path = %args.file_path,
                    pages = ?request.pages,
                    max_images,
                    "extract_pdf_images over several files"
                );
                let result = batch::images(&self.engine, set, self.limits(), request).await;
                let summary =
                    render::batch::images_summary(&result, Some((max_images, budget_bytes)));
                if let Err(summary) = finish("extract_pdf_images", &result, summary.clone()) {
                    return CallToolResult::error(vec![ContentBlock::text(summary)]);
                }
                let total: usize = result
                    .items
                    .iter()
                    .filter_map(|item| match &item.status {
                        Status::Done(outcome) => Some(outcome.images.len()),
                        _ => None,
                    })
                    .sum();
                let mut content = vec![ContentBlock::text(summary)];
                let mut position = 0;
                for item in &result.items {
                    let Status::Done(outcome) = &item.status else {
                        continue;
                    };
                    for image in &outcome.images {
                        if let ImagePayload::Inline(encoded) = &image.payload {
                            position += 1;
                            content.push(ContentBlock::text(render::batch::image_caption(
                                position, total, &item.path, image,
                            )));
                            content.push(ContentBlock::image(
                                BASE64.encode(&encoded.bytes),
                                encoded.mime,
                            ));
                        }
                    }
                }
                CallToolResult::success(content)
            }
        }
    }

    /// Save the images embedded in one or more PDFs to a directory at full
    /// resolution.
    ///
    /// Writes one file per image and returns the list of paths. Existing files
    /// are kept unless `overwrite` is true. Use `extract_pdf_images` instead
    /// when you only need to look at the images. With several files, names
    /// stay unique even when PDFs in different folders share a name.
    #[tool(annotations(
        title = "Save PDF images",
        read_only_hint = false,
        destructive_hint = false,
        idempotent_hint = true
    ))]
    pub async fn save_pdf_images(
        &self,
        Parameters(args): Parameters<SaveImagesArgs>,
    ) -> Result<String, String> {
        if args.output_dir.trim().is_empty() {
            return Err(report(&ToolError::EmptyOutputDir));
        }
        let dir = path_util::resolve(&args.output_dir);
        let mut request = ImageRequest {
            doc: doc(args.password),
            pages: args.pages,
            max_images: args
                .max_images
                .unwrap_or(DEFAULT_SAVED_IMAGES)
                .clamp(1, MAX_SAVED_IMAGES),
            min_side: args.min_side.unwrap_or(DEFAULT_MIN_IMAGE_SIDE).max(1),
            format: args.format.unwrap_or_default(),
            target: ImageTarget::Directory {
                dir: dir.clone(),
                overwrite: args.overwrite,
            },
            file_stem: None,
            known_images: HashSet::new(),
        };
        match self
            .select(&args.file_path)
            .await
            .map_err(|err| report(&err))?
        {
            Selection::Single(path) => {
                tracing::info!(
                    path = %args.file_path,
                    output_dir = %args.output_dir,
                    pages = ?request.pages,
                    "save_pdf_images"
                );
                request.doc.path = path;
                self.engine
                    .images(request)
                    .await
                    .map(|outcome| render::images_summary(&outcome))
                    .map_err(|err| report(&err))
            }
            Selection::Many(set) => {
                check_pages(request.pages.as_deref()).map_err(|err| report(&err))?;
                // Report a bad destination once rather than once per file.
                if dir.exists() && !dir.is_dir() {
                    return Err(report(&ToolError::NotADirectory(display_path(&dir))));
                }
                tracing::info!(
                    files = set.files.len(),
                    path = %args.file_path,
                    output_dir = %args.output_dir,
                    pages = ?request.pages,
                    "save_pdf_images over several files"
                );
                let result = batch::images(&self.engine, set, self.limits(), request).await;
                finish(
                    "save_pdf_images",
                    &result,
                    render::batch::images_summary(&result, None),
                )
            }
        }
    }
}

// Keep `version` in sync with Cargo.toml; the macro accepts literals only.
#[tool_handler(
    name = "pdf-reader",
    version = "0.2.0",
    instructions = "Read, inspect and search local PDF files. Start with get_pdf_info for the page count, \
outline and metadata, use search_pdf to find a topic, then read_pdf with a pages range. \
read_pdf page headers show how many images a page holds; call extract_pdf_images on \
those pages to look at figures, photos or scanned pages, or save_pdf_images to write \
them to a directory. Every tool also works on several PDFs at once: pass file_path as a \
list of paths, a directory or a glob pattern such as \"papers/**/*.pdf\"; results are \
grouped by file and the output budget is shared across files."
)]
impl rmcp::ServerHandler for PdfReaderServer {}

/// Rejects a malformed `pages` argument once instead of once per file.
fn check_pages(spec: Option<&str>) -> Result<(), ToolError> {
    pages::parse(spec, 1)
        .map(|_| ())
        .map_err(|err| ToolError::BadPageSelection {
            spec: err.token,
            detail: err.reason,
        })
}

/// Logs the outcome of a multi-file call. The call fails only when no file
/// could be processed; the rendered text then lists every file's error.
fn finish<T>(tool: &str, batch: &Batch<T>, text: String) -> Result<String, String> {
    let (done, failed, skipped) = batch.tally();
    tracing::info!(
        tool,
        done,
        failed,
        skipped,
        omitted = batch.omitted,
        "multi-file call finished"
    );
    if batch.any_done() {
        Ok(text)
    } else {
        Err(text)
    }
}

/// Logs a failure and converts it to the message returned to the MCP client.
fn report(err: &ToolError) -> String {
    match err {
        ToolError::EmptyPath
        | ToolError::NoFilesMatched(_)
        | ToolError::NotFound(_)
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
