//! PDF operations executed on the engine thread.
//!
//! Every operation follows the same shape: resolve and size-check the file,
//! load it from memory (PDFium cannot open non-ASCII paths on Windows), read
//! page text through the bounded cache, and return structured data.
//!
//! A document is loaded per call. PDFium parses lazily, so this costs a few
//! milliseconds for typical files and avoids holding handles (and the file)
//! open between tool calls.

use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::time::UNIX_EPOCH;

use pdfium_render::prelude::{
    PdfBookmark, PdfDocument, PdfDocumentMetadataTagType, PdfDocumentVersion,
    PdfSecurityHandlerRevision, Pdfium, PdfiumError, PdfiumInternalError,
};
use regex::RegexBuilder;

use crate::config::Config;
use crate::error::{ToolError, ToolResult, display_path};
use crate::imaging;
use crate::pages;
use crate::render::page_header;
use crate::text;

use super::cache::{DocRevision, PageCache, PageContent, PageKey};
use super::images::{self, Collector};
use super::types::{
    DEFAULT_MIN_IMAGE_SIDE, ImageOutcome, ImageRequest, ImageTarget, InfoOutcome, InfoRequest,
    MAX_CONTEXT_CHARS, MAX_PAGES_PER_READ, MAX_SEARCH_MATCHES, OutlineEntry, PageBlock,
    PageTextSource, ReadOutcome, ReadRequest, SearchHit, SearchOutcome, SearchRequest, StopReason,
    Truncation,
};

/// Deepest bookmark nesting that will be reported.
const MAX_OUTLINE_DEPTH: usize = 24;

/// Owns the PDFium bindings and the page cache; lives on a single thread.
pub struct Core {
    pdfium: Pdfium,
    cache: PageCache,
    config: Arc<Config>,
}

/// A loaded, size-checked PDF file.
struct OpenInput {
    path: std::path::PathBuf,
    bytes: Vec<u8>,
    size: u64,
    revision: Arc<DocRevision>,
}

impl Core {
    /// Creates a core bound to an already-loaded PDFium library.
    pub fn new(config: Arc<Config>, pdfium: Pdfium) -> Self {
        let capacity = config.cache_capacity_bytes();
        Self {
            pdfium,
            cache: PageCache::new(capacity),
            config,
        }
    }

    /// Cache statistics, logged after each call.
    pub fn cache_stats(&self) -> (usize, usize, u64, u64) {
        (
            self.cache.len(),
            self.cache.bytes(),
            self.cache.hits(),
            self.cache.misses(),
        )
    }

    /// Reads text from the selected pages within a character budget.
    pub fn read(&mut self, req: ReadRequest) -> ToolResult<ReadOutcome> {
        let input = self.open_input(&req.doc.path)?;
        let budget = self.config.output_budget(req.max_chars);

        let Core { pdfium, cache, .. } = self;
        let doc = load_document(pdfium, &input, req.doc.password.as_deref())?;
        let total_pages = page_count(&doc);
        if total_pages == 0 {
            return Err(ToolError::NoPages(display_path(&input.path)));
        }
        let selection = parse_selection(req.pages.as_deref(), total_pages)?;

        let mut blocks: Vec<PageBlock> = Vec::new();
        let mut used = 0usize;
        let mut truncation = None;
        let mut stop_reason = None;

        for &page_index in &selection.indices {
            if blocks.len() >= MAX_PAGES_PER_READ {
                truncation = Some(Truncation::BeforePage {
                    page_number: page_index + 1,
                });
                stop_reason = Some(StopReason::PageLimit);
                break;
            }

            let (content, source) = page_content_cached(&doc, cache, &input.revision, page_index);
            let page_text = &content.text;
            let full_chars = text::char_count(page_text);
            let page_number = page_index + 1;
            let header = page_header(page_number, total_pages, full_chars, content.images);
            let header_chars = text::char_count(&header);
            let trailing = 2; // the blank line after each page body
            let remaining = budget.saturating_sub(used);

            if header_chars + full_chars + trailing <= remaining {
                used += header_chars + full_chars + trailing;
                blocks.push(PageBlock {
                    page_number,
                    total_pages,
                    full_chars,
                    shown: page_text.to_string(),
                    images: content.images,
                    source,
                });
                continue;
            }

            // The page does not fit. Return a prefix when a useful excerpt fits,
            // and say exactly where the response stopped.
            let marker = "\n[...]\n";
            let marker_chars = text::char_count(marker);
            if remaining > header_chars + marker_chars + 24 {
                let keep = remaining - header_chars - marker_chars;
                let (piece, taken) = text::take_chars(page_text, keep);
                used += header_chars + taken + marker_chars;
                let mut shown = String::with_capacity(piece.len() + marker.len());
                shown.push_str(piece);
                shown.push_str(marker);
                blocks.push(PageBlock {
                    page_number,
                    total_pages,
                    full_chars,
                    shown,
                    images: content.images,
                    source,
                });
                truncation = Some(Truncation::MidPage {
                    page_number,
                    shown: taken,
                    full_chars,
                });
            } else {
                truncation = Some(Truncation::BeforePage { page_number });
            }
            stop_reason = Some(StopReason::CharBudget);
            break;
        }

        let from_cache = blocks
            .iter()
            .filter(|block| block.source == PageTextSource::Cache)
            .count();
        tracing::debug!(
            pages = blocks.len(),
            from_cache,
            total_pages,
            "read_pdf assembled"
        );

        Ok(ReadOutcome {
            total_pages,
            budget,
            used_chars: used,
            blocks,
            truncation,
            stop_reason,
            selected_pages: selection.len(),
        })
    }

    /// Searches page text with surrounding context.
    pub fn search(&mut self, req: SearchRequest) -> ToolResult<SearchOutcome> {
        if req.query.trim().is_empty() {
            return Err(ToolError::EmptyQuery);
        }
        let input = self.open_input(&req.doc.path)?;
        let limit = req.max_matches.clamp(1, MAX_SEARCH_MATCHES);
        let context = req.context_chars.min(MAX_CONTEXT_CHARS);

        let Core { pdfium, cache, .. } = self;
        let doc = load_document(pdfium, &input, req.doc.password.as_deref())?;
        let total_pages = page_count(&doc);
        if total_pages == 0 {
            return Err(ToolError::NoPages(display_path(&input.path)));
        }
        let selection = parse_selection(req.pages.as_deref(), total_pages)?;

        let pattern = RegexBuilder::new(&regex::escape(&req.query))
            .case_insensitive(!req.case_sensitive)
            .size_limit(4 * 1024 * 1024)
            .build()
            .map_err(|err| ToolError::BadPattern(err.to_string()))?;

        let mut hits: Vec<SearchHit> = Vec::new();
        let mut scanned_pages = 0usize;
        let mut scanned_chars = 0usize;
        let mut limit_reached = false;

        'pages: for &page_index in &selection.indices {
            let (content, _) = page_content_cached(&doc, cache, &input.revision, page_index);
            let page_text = &*content.text;
            scanned_pages += 1;
            scanned_chars += text::char_count(page_text);
            for found in pattern.find_iter(page_text) {
                let (snippet, left_clipped, right_clipped) =
                    text::snippet(page_text, found.start(), found.end(), context);
                let snippet = decorate_snippet(snippet, left_clipped, right_clipped);
                hits.push(SearchHit {
                    page_number: page_index + 1,
                    snippet,
                });
                if hits.len() == limit {
                    limit_reached = true;
                    break 'pages;
                }
            }
        }

        Ok(SearchOutcome {
            file_name: file_name(&input.path),
            total_pages,
            scanned_pages,
            scanned_chars,
            hits,
            limit,
            limit_reached,
        })
    }

    /// Reports metadata, page count, version and outline.
    pub fn info(&mut self, req: InfoRequest) -> ToolResult<InfoOutcome> {
        let input = self.open_input(&req.doc.path)?;
        let max_entries = req
            .max_outline_entries
            .unwrap_or(self.config.max_outline_entries)
            .clamp(1, 10_000);

        let Core { pdfium, .. } = self;
        let doc = match load_document(pdfium, &input, req.doc.password.as_deref()) {
            Ok(doc) => doc,
            Err(err @ (ToolError::PasswordRequired | ToolError::WrongPassword(_))) => {
                return Ok(InfoOutcome {
                    file_name: file_name(&input.path),
                    path: display_path(&input.path),
                    size_bytes: input.size,
                    pages: None,
                    pdf_version: None,
                    encrypted: true,
                    encryption_detail: None,
                    metadata: Vec::new(),
                    outline: Vec::new(),
                    outline_truncated: false,
                    note: Some(format!(
                        "{err} File statistics are reported without opening the document."
                    )),
                });
            }
            Err(err) => return Err(err),
        };

        let total_pages = page_count(&doc);
        let (encrypted, encryption_detail) = describe_encryption(&doc);
        let metadata = collect_metadata(&doc);
        let (outline, outline_truncated) = if req.include_outline {
            collect_outline(&doc, max_entries)
        } else {
            (Vec::new(), false)
        };

        Ok(InfoOutcome {
            file_name: file_name(&input.path),
            path: display_path(&input.path),
            size_bytes: input.size,
            pages: Some(total_pages),
            pdf_version: version_string(doc.version()),
            encrypted,
            encryption_detail,
            metadata,
            outline,
            outline_truncated,
            note: None,
        })
    }

    /// Extracts embedded images, returning them inline or writing them to disk.
    pub fn extract_images(&mut self, req: ImageRequest) -> ToolResult<ImageOutcome> {
        let input = self.open_input(&req.doc.path)?;

        let Core { pdfium, .. } = self;
        let doc = load_document(pdfium, &input, req.doc.password.as_deref())?;
        let total_pages = page_count(&doc);
        if total_pages == 0 {
            return Err(ToolError::NoPages(display_path(&input.path)));
        }
        let selection = parse_selection(req.pages.as_deref(), total_pages)?;

        // Create the output directory only once the document and the page
        // selection are known to be valid, so a failed call leaves no trace.
        let (target, output_dir, budget_bytes) = match req.target {
            ImageTarget::Directory { dir, overwrite } => {
                if dir.exists() && !dir.is_dir() {
                    return Err(ToolError::NotADirectory(display_path(&dir)));
                }
                std::fs::create_dir_all(&dir).map_err(|err| ToolError::io(&dir, err))?;
                let dir = dunce::canonicalize(&dir).map_err(|err| ToolError::io(&dir, err))?;
                let shown = display_path(&dir);
                (ImageTarget::Directory { dir, overwrite }, Some(shown), None)
            }
            ImageTarget::Inline {
                max_dimension,
                budget_bytes,
            } => (
                ImageTarget::Inline {
                    max_dimension,
                    budget_bytes,
                },
                None,
                Some(budget_bytes),
            ),
        };

        let stem = req.file_stem.unwrap_or_else(|| {
            input
                .path
                .file_stem()
                .map(|stem| imaging::file_stem_for(&stem.to_string_lossy()))
                .unwrap_or_else(|| "pdf".to_string())
        });
        let mut collector = Collector::new(
            req.max_images,
            req.min_side,
            req.format,
            &target,
            stem,
            req.known_images,
        );

        for &page_index in &selection.indices {
            let page = match doc.pages().get(page_index as i32) {
                Ok(page) => page,
                Err(err) => {
                    collector
                        .outcome
                        .failures
                        .push(format!("page {}: could not load ({err})", page_index + 1));
                    continue;
                }
            };
            if collector.visit_page(&doc, &page, page_index + 1).is_break() {
                break;
            }
        }

        let mut outcome = collector.finish();
        outcome.file_name = file_name(&input.path);
        outcome.total_pages = total_pages;
        outcome.output_dir = output_dir;
        outcome.budget_bytes = budget_bytes;
        Ok(outcome)
    }

    fn open_input(&self, path: &Path) -> ToolResult<OpenInput> {
        let metadata = match fs::metadata(path) {
            Ok(metadata) => metadata,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Err(ToolError::not_found(path));
            }
            Err(err) => return Err(ToolError::io(path, err)),
        };
        if !metadata.is_file() {
            return Err(ToolError::NotAFile(display_path(path)));
        }

        let size = metadata.len();
        let limit = self.config.max_file_size_bytes();
        if size > limit {
            return Err(ToolError::TooLarge {
                size: text::human_size(size),
                limit: text::human_size(limit),
                config: format!(
                    "the pdf-reader configuration (max_file_size_mb = {})",
                    self.config.max_file_size_mb
                ),
            });
        }

        let bytes = fs::read(path).map_err(|err| ToolError::io(path, err))?;
        let modified_ns = metadata
            .modified()
            .ok()
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map(|delta| delta.as_nanos())
            .unwrap_or(0);

        let revision = Arc::new(DocRevision {
            path: display_path(path),
            size,
            modified_ns,
        });

        Ok(OpenInput {
            path: path.to_path_buf(),
            bytes,
            size,
            revision,
        })
    }
}

fn load_document<'a>(
    pdfium: &'a Pdfium,
    input: &'a OpenInput,
    password: Option<&str>,
) -> ToolResult<PdfDocument<'a>> {
    if password.is_some_and(|password| password.contains('\0')) {
        return Err(ToolError::InvalidPassword);
    }
    pdfium
        .load_pdf_from_byte_slice(&input.bytes, password)
        .map_err(|err| {
            map_open_error(
                err,
                &input.path,
                password.is_some_and(|value| !value.is_empty()),
            )
        })
}

fn map_open_error(err: PdfiumError, path: &Path, password_supplied: bool) -> ToolError {
    match &err {
        PdfiumError::PdfiumLibraryInternalError(PdfiumInternalError::PasswordError) => {
            if password_supplied {
                ToolError::WrongPassword(display_path(path))
            } else {
                ToolError::PasswordRequired
            }
        }
        PdfiumError::PdfiumLibraryInternalError(PdfiumInternalError::FormatError) => {
            ToolError::malformed(path, "the file is not a valid PDF (format error)")
        }
        PdfiumError::PdfiumLibraryInternalError(PdfiumInternalError::FileError) => {
            ToolError::malformed(path, "PDFium could not access the file contents")
        }
        PdfiumError::PdfiumLibraryInternalError(PdfiumInternalError::SecurityError) => {
            ToolError::malformed(
                path,
                "the document's security settings prevent it from being opened",
            )
        }
        other => ToolError::malformed(path, other.to_string()),
    }
}

fn page_count(doc: &PdfDocument<'_>) -> usize {
    doc.pages().len().max(0) as usize
}

fn parse_selection(spec: Option<&str>, total_pages: usize) -> ToolResult<pages::PageSelection> {
    let selection = pages::parse(spec, total_pages).map_err(|err| ToolError::BadPageSelection {
        spec: err.token,
        detail: err.reason,
    })?;
    if selection.is_empty() {
        return Err(ToolError::EmptyPageSelection {
            spec: spec.unwrap_or("").trim().to_string(),
            total: total_pages,
        });
    }
    Ok(selection)
}

/// Returns the content of one page, consulting and filling the cache.
fn page_content_cached(
    doc: &PdfDocument<'_>,
    cache: &mut PageCache,
    revision: &Arc<DocRevision>,
    page_index: usize,
) -> (PageContent, PageTextSource) {
    let key = PageKey::new(revision, page_index);
    if let Some(cached) = cache.get(&key) {
        return (cached, PageTextSource::Cache);
    }

    let content = match extract_page_content(doc, page_index) {
        Ok((raw, images)) => PageContent::new(&text::normalise(&raw), images),
        Err(err) => {
            tracing::warn!(page = page_index + 1, error = %err, "page extraction failed");
            // Do not cache failures: a later call may succeed (e.g. after a
            // transient memory error) and must not be served a stale error.
            return (
                PageContent::new(
                    &format!("[text extraction failed on page {}: {err}]", page_index + 1),
                    0,
                ),
                PageTextSource::Extracted,
            );
        }
    };
    cache.insert(key, content.clone());
    (content, PageTextSource::Extracted)
}

fn extract_page_content(
    doc: &PdfDocument<'_>,
    page_index: usize,
) -> Result<(String, usize), PdfiumError> {
    let page = doc.pages().get(page_index as i32)?;
    let text = page.text()?.all();
    let images = images::count_images(&page, DEFAULT_MIN_IMAGE_SIDE);
    Ok((text, images))
}

fn collect_metadata(doc: &PdfDocument<'_>) -> Vec<(String, String)> {
    let metadata = doc.metadata();
    const ORDER: [PdfDocumentMetadataTagType; 8] = [
        PdfDocumentMetadataTagType::Title,
        PdfDocumentMetadataTagType::Author,
        PdfDocumentMetadataTagType::Subject,
        PdfDocumentMetadataTagType::Keywords,
        PdfDocumentMetadataTagType::Creator,
        PdfDocumentMetadataTagType::Producer,
        PdfDocumentMetadataTagType::CreationDate,
        PdfDocumentMetadataTagType::ModificationDate,
    ];
    ORDER
        .iter()
        .filter_map(|tag| {
            let value = metadata.get(*tag)?.value().trim().to_string();
            if value.is_empty() {
                return None;
            }
            Some((metadata_label(*tag).to_string(), value))
        })
        .collect()
}

/// Reports whether an opened document is encrypted and with which handler.
fn describe_encryption(doc: &PdfDocument<'_>) -> (bool, Option<String>) {
    match doc.permissions().security_handler_revision() {
        Ok(PdfSecurityHandlerRevision::Unprotected) => (false, None),
        Ok(revision) => {
            let code = match revision {
                PdfSecurityHandlerRevision::Revision2 => 2,
                PdfSecurityHandlerRevision::Revision3 => 3,
                PdfSecurityHandlerRevision::Revision4 => 4,
                PdfSecurityHandlerRevision::Unprotected => -1,
            };
            (true, Some(format!("security handler revision {code}")))
        }
        Err(err) => {
            tracing::debug!(error = %err, "security handler revision unavailable");
            // The wrapper recognizes -1 (unprotected) separately. A non-enumerated
            // revision, e.g. 6, is not an unencrypted document.
            (true, Some("unrecognized security handler revision".into()))
        }
    }
}

fn metadata_label(tag: PdfDocumentMetadataTagType) -> &'static str {
    match tag {
        PdfDocumentMetadataTagType::Title => "Title",
        PdfDocumentMetadataTagType::Author => "Author",
        PdfDocumentMetadataTagType::Subject => "Subject",
        PdfDocumentMetadataTagType::Keywords => "Keywords",
        PdfDocumentMetadataTagType::Creator => "Creator",
        PdfDocumentMetadataTagType::Producer => "Producer",
        PdfDocumentMetadataTagType::CreationDate => "Creation Date",
        PdfDocumentMetadataTagType::ModificationDate => "Modification Date",
    }
}

fn version_string(version: PdfDocumentVersion) -> Option<String> {
    match version {
        PdfDocumentVersion::Unset => None,
        PdfDocumentVersion::Pdf1_0 => Some("1.0".into()),
        PdfDocumentVersion::Pdf1_1 => Some("1.1".into()),
        PdfDocumentVersion::Pdf1_2 => Some("1.2".into()),
        PdfDocumentVersion::Pdf1_3 => Some("1.3".into()),
        PdfDocumentVersion::Pdf1_4 => Some("1.4".into()),
        PdfDocumentVersion::Pdf1_5 => Some("1.5".into()),
        PdfDocumentVersion::Pdf1_6 => Some("1.6".into()),
        PdfDocumentVersion::Pdf1_7 => Some("1.7".into()),
        PdfDocumentVersion::Pdf2_0 => Some("2.0".into()),
        PdfDocumentVersion::Other(raw) => Some(format!("{}.{}", raw / 10, raw % 10)),
    }
}

fn collect_outline(doc: &PdfDocument<'_>, limit: usize) -> (Vec<OutlineEntry>, bool) {
    let mut entries = Vec::new();
    let mut truncated = false;
    walk_outline(
        doc.bookmarks().root(),
        0,
        &mut entries,
        limit,
        &mut truncated,
    );
    (entries, truncated)
}

fn walk_outline(
    node: Option<PdfBookmark<'_>>,
    depth: usize,
    entries: &mut Vec<OutlineEntry>,
    limit: usize,
    truncated: &mut bool,
) {
    if depth > MAX_OUTLINE_DEPTH {
        *truncated = true;
        return;
    }
    let mut current = node;
    while let Some(bookmark) = current {
        if entries.len() >= limit {
            *truncated = true;
            return;
        }
        let title = bookmark
            .title()
            .map(|title| title.trim().to_string())
            .filter(|title| !title.is_empty())
            .unwrap_or_else(|| "(untitled bookmark)".to_string());
        let page_number = bookmark
            .destination()
            .and_then(|dest| dest.page_index().ok())
            .map(|index| index as usize + 1);
        entries.push(OutlineEntry {
            depth,
            title,
            page_number,
        });
        walk_outline(bookmark.first_child(), depth + 1, entries, limit, truncated);
        current = bookmark.next_sibling();
    }
}

fn decorate_snippet(snippet: String, left_clipped: bool, right_clipped: bool) -> String {
    let mut out = String::with_capacity(snippet.len() + 8);
    if left_clipped {
        out.push_str("...");
    }
    out.push_str(&snippet);
    if right_clipped {
        out.push_str("...");
    }
    out
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| display_path(path))
}
