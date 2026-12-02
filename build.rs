//! Copies the PDFium shared library next to the built binaries.
//!
//! PDFium is loaded dynamically at run time. Putting a copy beside the
//! executable makes `cargo run`, `cargo test` and a packaged `release/` folder
//! work without extra setup. Nothing is fatal here: if no library is found the
//! build still succeeds and `pdf-reader --check` explains what is missing.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

/// Directories searched for the PDFium library, relative to the crate root.
/// The pinned archives put `pdfium.dll` in `bin/` and the `.so`/`.dylib` in `lib/`.
const LIBRARY_DIRS: [&str; 4] = [
    ".",
    "vendor/pdfium",
    "vendor/pdfium/bin",
    "vendor/pdfium/lib",
];

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=PDFIUM_DLL_PATH");
    for candidate in ["pdfium.dll", "libpdfium.so", "libpdfium.dylib"] {
        for base in LIBRARY_DIRS {
            println!("cargo:rerun-if-changed={base}/{candidate}");
        }
    }

    let Some(profile_dir) = profile_directory() else {
        return;
    };
    let Some(library) = locate_library() else {
        println!(
            "cargo:warning=PDFium library not found; run tools/fetch-pdfium.ps1 (Windows) or \
             tools/fetch-pdfium.sh (Linux/macOS), or set PDFIUM_DLL_PATH"
        );
        return;
    };

    for target in [profile_dir.clone(), profile_dir.join("deps")] {
        if let Err(err) = copy_if_changed(&library, &target) {
            println!(
                "cargo:warning=could not copy {} to {}: {err}",
                library.display(),
                target.display()
            );
        }
    }
}

/// `target/<profile>`, derived from `OUT_DIR = target/<profile>/build/<pkg>/out`.
fn profile_directory() -> Option<PathBuf> {
    let out_dir = env::var_os("OUT_DIR")?;
    let out_dir = PathBuf::from(out_dir);
    out_dir.ancestors().nth(3).map(Path::to_path_buf)
}

fn locate_library() -> Option<PathBuf> {
    let file_name = platform_library_name();
    if let Some(value) = env::var_os("PDFIUM_DLL_PATH") {
        let candidate = PathBuf::from(value);
        if candidate.is_file() {
            return Some(candidate);
        }
        if candidate.is_dir() {
            for path in [
                candidate.join(file_name),
                candidate.join("bin").join(file_name),
                candidate.join("lib").join(file_name),
            ] {
                if path.is_file() {
                    return Some(path);
                }
            }
        }
    }
    for base in LIBRARY_DIRS {
        let path = Path::new(base).join(file_name);
        if path.is_file() {
            return Some(path);
        }
    }
    None
}

fn platform_library_name() -> &'static str {
    if cfg!(target_os = "windows") {
        "pdfium.dll"
    } else if cfg!(target_os = "macos") {
        "libpdfium.dylib"
    } else {
        "libpdfium.so"
    }
}

/// Copies the library unless an identical copy (same size and timestamp) is present.
fn copy_if_changed(source: &Path, target_dir: &Path) -> std::io::Result<()> {
    fs::create_dir_all(target_dir)?;
    let target = target_dir.join(source.file_name().unwrap_or_default());
    let source_meta = fs::metadata(source)?;
    if let Ok(target_meta) = fs::metadata(&target)
        && target_meta.len() == source_meta.len()
        && target_meta.modified().ok() == source_meta.modified().ok()
    {
        return Ok(());
    }
    fs::copy(source, &target)?;
    Ok(())
}
