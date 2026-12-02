//! Bind only the bundled PDFium library or an explicitly configured absolute path.
//! MCP clients may start in arbitrary project directories; those directories are not
//! trusted sources of executable code.

use crate::config::Config;
use crate::error::ToolError;
use pdfium_render::prelude::Pdfium;
use std::path::Path;

#[derive(Debug)]
pub struct BoundPdfium {
    pub pdfium: Pdfium,
    pub source: String,
}

/// Resolve the library once; never fall back to the working directory or PATH.
pub fn load(config: &Config, exe_dir: &Path) -> Result<BoundPdfium, ToolError> {
    let requested = config.pdfium_library.trim();
    let path = if requested.eq_ignore_ascii_case("auto") {
        Pdfium::pdfium_platform_library_name_at_path(exe_dir)
    } else {
        requested.into()
    };
    if !path.is_absolute() {
        return Err(ToolError::EngineUnavailable {
            detail: "PDFium library path must be absolute".into(),
        });
    }
    let bindings = Pdfium::bind_to_library(&path).map_err(|err| ToolError::EngineUnavailable {
        detail: format!("could not load {}: {err}. Place the matching PDFium library next to the executable or set PDFIUM_DLL_PATH to its absolute path.", path.display()),
    })?;
    Ok(BoundPdfium {
        pdfium: Pdfium::new(bindings),
        source: path.display().to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_relative_library_is_rejected() {
        let config = Config {
            pdfium_library: "./pdfium.dll".into(),
            ..Config::default()
        };
        assert!(
            load(&config, Path::new("."))
                .unwrap_err()
                .to_string()
                .contains("absolute")
        );
    }

    #[test]
    fn missing_bundle_does_not_fall_back_to_another_library() {
        let dir = std::env::current_dir().unwrap().join("absent-bundle");
        assert!(
            load(&Config::default(), &dir)
                .unwrap_err()
                .to_string()
                .contains("absent-bundle")
        );
    }
}
