//! `pdf-reader-mcp`: an MCP stdio server for local PDF files.
//!
//! The crate is split so that the binary is a thin wrapper:
//!
//! - [`cli`] — argument parsing, start-up checks, `--init-config`.
//! - [`tools`] — MCP tool definitions and argument validation.
//! - [`sources`] — expansion of `file_path` (lists, directories, globs).
//! - [`batch`] — multi-file calls with a shared output budget.
//! - [`engine`] — PDFium binding, the single engine thread, the page cache and
//!   the PDF operations themselves.
//! - [`render`] — outcome-to-text formatting.
//! - [`imaging`] — scaling and encoding of extracted images.
//! - [`pages`], [`text`], [`path_util`], [`config`], [`error`] — helpers.
//!
//! The binary must never write to stdout outside the MCP transport. All
//! diagnostics go through [`logging`] to stderr and a rolling file.

pub mod batch;
pub mod cli;
pub mod config;
pub mod engine;
pub mod error;
pub mod imaging;
pub mod logging;
pub mod pages;
pub mod path_util;
pub mod render;
pub mod sources;
pub mod text;
pub mod tools;
