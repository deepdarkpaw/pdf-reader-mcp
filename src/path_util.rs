//! Path handling for tool arguments.
//!
//! Models often send paths wrapped in quotes or backticks, with a leading `~`,
//! or relative to their own project. Resolving them here keeps every tool
//! consistent and keeps the verbatim `\\?\` prefix out of user-facing messages.

use std::env;
use std::path::PathBuf;

/// Cleans and absolutises a path supplied by an MCP client.
///
/// The result is canonicalised when the path exists (removing `..` segments and
/// symlinks) and otherwise resolved against the current directory.
pub fn resolve(raw: &str) -> PathBuf {
    let trimmed = strip_wrappers(raw.trim());
    let expanded = expand_home(trimmed);
    let absolute = if expanded.is_absolute() {
        expanded
    } else {
        env::current_dir()
            .map(|cwd| cwd.join(&expanded))
            .unwrap_or(expanded)
    };
    dunce::canonicalize(&absolute).unwrap_or(absolute)
}

/// Removes one layer of matching quotes/backticks and surrounding whitespace.
fn strip_wrappers(raw: &str) -> &str {
    let pairs = [('"', '"'), ('\'', '\''), ('`', '`')];
    for (open, close) in pairs {
        if raw.len() >= 2 && raw.starts_with(open) && raw.ends_with(close) {
            return raw[open.len_utf8()..raw.len() - close.len_utf8()].trim();
        }
    }
    raw
}

/// Expands a leading `~` or `~/` using the user's home directory.
fn expand_home(raw: &str) -> PathBuf {
    if raw == "~" {
        return dirs::home_dir().unwrap_or_else(|| PathBuf::from(raw));
    }
    if let Some(rest) = raw.strip_prefix("~/").or_else(|| raw.strip_prefix("~\\"))
        && let Some(home) = dirs::home_dir()
    {
        return home.join(rest);
    }
    PathBuf::from(raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_quotes_and_backticks() {
        assert_eq!(strip_wrappers("\"a b.pdf\""), "a b.pdf");
        assert_eq!(strip_wrappers("'a.pdf'"), "a.pdf");
        assert_eq!(strip_wrappers("`a.pdf`"), "a.pdf");
        assert_eq!(strip_wrappers("a.pdf"), "a.pdf");
        assert_eq!(strip_wrappers("\"a.pdf"), "\"a.pdf");
    }

    #[test]
    fn expands_home_directory() {
        let home = dirs::home_dir().expect("home directory");
        assert_eq!(expand_home("~"), home);
        assert_eq!(expand_home("~/docs/a.pdf"), home.join("docs/a.pdf"));
        assert_eq!(expand_home("~\\docs\\a.pdf"), home.join("docs\\a.pdf"));
        assert_eq!(expand_home("/abs/a.pdf"), PathBuf::from("/abs/a.pdf"));
    }

    #[test]
    fn resolves_relative_paths_against_the_current_directory() {
        let cwd = std::env::current_dir().unwrap();
        assert_eq!(resolve("missing-file.pdf"), cwd.join("missing-file.pdf"));
    }

    #[test]
    fn resolves_existing_paths_to_a_canonical_form() {
        let cwd = std::env::current_dir().unwrap();
        let resolved = resolve("./Cargo.toml");
        assert_eq!(
            resolved,
            dunce::canonicalize(cwd.join("Cargo.toml")).unwrap()
        );
        assert!(!crate::error::display_path(&resolved).starts_with(r"\\?\"));
    }
}
