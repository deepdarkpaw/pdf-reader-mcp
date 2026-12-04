//! User-facing error type shared by the engine and the MCP tool layer.
//!
//! Every variant is written as a complete sentence fragment so that tool
//! callers see an actionable message instead of a bare `Result::Err` debug
//! dump. Errors are reported to the MCP client as failed tool calls
//! (`isError: true`) rather than as successful text starting with "Error:".

use thiserror::Error;

/// Failure modes that can abort a single tool call.
#[derive(Debug, Error)]
pub enum ToolError {
    #[error(
        "file_path is empty. Pass a PDF path, a directory, a glob pattern such as \
         \"papers/**/*.pdf\", or a list of them."
    )]
    EmptyPath,

    #[error("No PDF files to work on: {0}")]
    NoFilesMatched(String),

    #[error("PDF file not found at '{0}'")]
    NotFound(String),

    #[error("Path exists but is not a regular file: '{0}'")]
    NotAFile(String),

    #[error("Output path exists but is not a directory: '{0}'")]
    NotADirectory(String),

    #[error(
        "PDF is {size}, which exceeds the configured limit of {limit}. \
         Raise `max_file_size_mb` in {config} or point at a smaller file."
    )]
    TooLarge {
        size: String,
        limit: String,
        config: String,
    },

    #[error("I/O error on '{path}': {source}")]
    Io {
        path: String,
        source: std::io::Error,
    },

    #[error("PDF has no pages: '{0}'")]
    NoPages(String),

    #[error(
        "PDF is encrypted and requires a password. \
         Pass the `password` argument (for example password=\"...\") and retry."
    )]
    PasswordRequired,

    #[error("A PDF password cannot contain a NUL character.")]
    InvalidPassword,

    #[error("Incorrect password for '{0}'.")]
    WrongPassword(String),

    #[error("Could not parse '{path}' as a PDF: {detail}")]
    Malformed { path: String, detail: String },

    #[error("The PDF engine (PDFium) is unavailable: {detail}")]
    EngineUnavailable { detail: String },

    #[error("Page selection '{spec}' is invalid: {detail}")]
    BadPageSelection { spec: String, detail: String },

    #[error(
        "Page selection '{spec}' matched no page of this {total}-page PDF. \
         Pages are 1-indexed; use \"1-{total}\", \"3\", \"2,7,10-12\" or \"all\"."
    )]
    EmptyPageSelection { spec: String, total: usize },

    #[error("The search query is empty. Provide at least one non-whitespace character.")]
    EmptyQuery,

    #[error("output_dir is empty. Provide the directory to write images into.")]
    EmptyOutputDir,

    #[error("Search pattern is invalid: {0}")]
    BadPattern(String),

    #[error("PDF engine queue is full; retry the request later")]
    Busy,

    #[error("PDF engine worker stopped unexpectedly; the server must be restarted")]
    WorkerGone,

    #[error("PDF engine crashed while handling the request: {0}")]
    EnginePanic(String),

    #[error("Internal error: {0}")]
    Internal(String),
}

impl ToolError {
    /// Builds a [`ToolError::Io`] from a path and an I/O error.
    pub fn io(path: &std::path::Path, source: std::io::Error) -> Self {
        Self::Io {
            path: display_path(path),
            source,
        }
    }

    /// Builds a [`ToolError::NotFound`] from a path.
    pub fn not_found(path: &std::path::Path) -> Self {
        Self::NotFound(display_path(path))
    }

    /// Builds a [`ToolError::Malformed`] from a path and a reason.
    pub fn malformed(path: &std::path::Path, detail: impl Into<String>) -> Self {
        Self::Malformed {
            path: display_path(path),
            detail: detail.into(),
        }
    }
}

/// Renders a path without the Windows verbatim (`\\?\`) prefix when possible.
pub fn display_path(path: &std::path::Path) -> String {
    let cleaned = dunce::simplified(path);
    let text = cleaned.display().to_string();
    if let Some(stripped) = text.strip_prefix("\\\\?\\") {
        return stripped.to_string();
    }
    text
}

/// Convenience alias used throughout the engine.
pub type ToolResult<T> = Result<T, ToolError>;

/// Formats an error for the MCP tool result.
pub fn tool_error_message(err: &ToolError) -> String {
    format!("Error: {err}")
}
