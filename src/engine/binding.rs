//! Locating and binding the PDFium shared library.
//!
//! `pdf-reader` links to PDFium dynamically. The library is looked up in this
//! order:
//!
//! 1. the `pdfium_library` configuration value (or `PDFIUM_DLL_PATH`), when it
//!    is not `auto`,
//! 2. the executable's directory,
//! 3. the executable's parent directory (covers `target/debug/deps` during
//!    tests),
//! 4. the current working directory,
//! 5. the system library search path.
//!
//! Binding happens exactly once per process: `pdfium-render` keeps global
//! bindings, and creating a second [`Pdfium`] from a different path fails.

use std::path::{Path, PathBuf};

use pdfium_render::prelude::Pdfium;

use crate::config::Config;
use crate::error::ToolError;

/// Human-readable hint appended to every binding failure.
const SETUP_HINT: &str = "Place the PDFium shared library (pdfium.dll on Windows) next to the executable, \
set PDFIUM_DLL_PATH to its full path, or run tools/fetch-pdfium.ps1 (Windows) or \
tools/fetch-pdfium.sh (Linux/macOS) from the repository root.";

/// PDFium bindings plus where they came from, for `--check` reporting.
#[derive(Debug)]
pub struct BoundPdfium {
    /// Ready-to-use engine.
    pub pdfium: Pdfium,
    /// Library file that was loaded, or `"system"`.
    pub source: String,
}

/// Binds the PDFium library and returns the engine ready for use.
pub fn load(config: &Config, exe_dir: &Path) -> Result<BoundPdfium, ToolError> {
    let requested = config.pdfium_library.trim();
    if !requested.eq_ignore_ascii_case("auto") {
        return bind_file(Path::new(requested));
    }

    let mut tried: Vec<PathBuf> = Vec::new();
    for dir in candidate_dirs(exe_dir) {
        let candidate = Pdfium::pdfium_platform_library_name_at_path(&dir);
        if candidate.is_file() {
            match bind_file(&candidate) {
                Ok(bound) => {
                    tracing::info!(library = %candidate.display(), "bound PDFium");
                    return Ok(bound);
                }
                Err(err) => {
                    tracing::warn!(
                        library = %candidate.display(),
                        error = %err,
                        "PDFium library found but could not be bound"
                    );
                    tried.push(candidate);
                }
            }
        }
    }

    if let Ok(bindings) = Pdfium::bind_to_system_library() {
        tracing::info!("bound the system PDFium library");
        return Ok(BoundPdfium {
            pdfium: Pdfium::new(bindings),
            source: "system PDFium library".to_string(),
        });
    }

    let searched = if tried.is_empty() {
        candidate_dirs(exe_dir)
            .iter()
            .map(|dir| {
                Pdfium::pdfium_platform_library_name_at_path(dir)
                    .display()
                    .to_string()
            })
            .collect::<Vec<_>>()
            .join(", ")
    } else {
        tried
            .iter()
            .map(|path| path.display().to_string())
            .collect::<Vec<_>>()
            .join(", ")
    };

    Err(ToolError::EngineUnavailable {
        detail: format!("PDFium library not found. Searched: {searched}. {SETUP_HINT}"),
    })
}

fn bind_file(path: &Path) -> Result<BoundPdfium, ToolError> {
    if !path.is_file() {
        return Err(ToolError::EngineUnavailable {
            detail: format!(
                "configured PDFium library '{}' does not exist. {SETUP_HINT}",
                path.display()
            ),
        });
    }
    Pdfium::bind_to_library(path)
        .map(|bindings| BoundPdfium {
            pdfium: Pdfium::new(bindings),
            source: path.display().to_string(),
        })
        .map_err(|err| ToolError::EngineUnavailable {
            detail: format!("failed to load '{}': {err}. {SETUP_HINT}", path.display()),
        })
}

fn candidate_dirs(exe_dir: &Path) -> Vec<PathBuf> {
    let mut dirs = Vec::with_capacity(4);
    dirs.push(exe_dir.to_path_buf());
    if let Some(parent) = exe_dir.parent() {
        dirs.push(parent.to_path_buf());
    }
    if let Ok(cwd) = std::env::current_dir()
        && !dirs.iter().any(|dir| dir == &cwd)
    {
        dirs.push(cwd);
    }
    dirs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn candidate_dirs_start_with_the_executable_directory() {
        let exe_dir = Path::new("C:/app/bin");
        let dirs = candidate_dirs(exe_dir);
        assert_eq!(dirs.first().unwrap(), exe_dir);
        assert!(!dirs.is_empty());
    }

    #[test]
    fn missing_explicit_library_reports_the_setup_hint() {
        let config = Config {
            pdfium_library: "C:/definitely/missing/pdfium.dll".to_string(),
            ..Config::default()
        };
        let err = load(&config, Path::new("C:/app")).unwrap_err();
        assert!(err.to_string().contains("PDFium library"));
        assert!(err.to_string().contains(SETUP_HINT));
    }
}
