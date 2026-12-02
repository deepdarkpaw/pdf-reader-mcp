//! Thin binary wrapper: argument parsing and process exit codes live in
//! [`pdf_reader_mcp::cli`].

use std::process::ExitCode;

fn main() -> ExitCode {
    pdf_reader_mcp::cli::run()
}
