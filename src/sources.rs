//! Expansion of the `file_path` argument into the PDF files a call covers.
//!
//! Every tool takes `file_path` as one string or a list of strings. Each entry
//! may be
//!
//! - a file, used as given (it does not need a `.pdf` extension);
//! - a directory, meaning the PDF files directly inside it;
//! - a glob pattern: `*`, `?` and `[...]` match within one path component and
//!   `**` matches any number of folders.
//!
//! One entry naming one file keeps the original single-file behaviour and
//! messages. Anything that can name several files (a list, a directory, a
//! pattern) switches the tool to multi-file output, even when only one file
//! matches.
//!
//! Like a shell, wildcards and directory listings skip hidden names (a leading
//! `.`) unless the pattern spells the dot. Expansion is bounded: each pattern
//! visits at most [`MAX_WALK_ENTRIES`] directory entries, links to folders are
//! not followed, and a call keeps at most `max_files` files.

use std::borrow::Cow;
use std::collections::HashSet;
use std::ffi::OsStr;
use std::fmt;
use std::path::{Component, Path, PathBuf};

use glob::{MatchOptions, Pattern};
use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::Deserialize;
use serde::de::{self, Deserializer, SeqAccess, Visitor};
use walkdir::WalkDir;

use crate::error::{ToolError, display_path};
use crate::path_util;

/// Directory entries one pattern may visit before expansion stops.
pub const MAX_WALK_ENTRIES: usize = 100_000;

/// Wildcard semantics: case-insensitive, `*` stays within one component, and
/// hidden names need a literal dot.
const MATCH_OPTIONS: MatchOptions = MatchOptions {
    case_sensitive: false,
    require_literal_separator: true,
    require_literal_leading_dot: true,
};

/// The `file_path` argument: one path or a list of paths.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FilePaths {
    /// A single entry.
    One(String),
    /// Several entries, in the caller's order.
    Many(Vec<String>),
}

impl FilePaths {
    /// The entries as written by the caller.
    ///
    /// Some MCP clients flatten list arguments into text, so a string holding
    /// a JSON list of strings (that is not itself an existing path) counts as
    /// that list.
    pub fn entries(&self) -> Vec<String> {
        match self {
            Self::One(raw) => json_list(raw).unwrap_or_else(|| vec![raw.clone()]),
            Self::Many(items) => items.clone(),
        }
    }
}

impl fmt::Display for FilePaths {
    /// Short form for logs: the first entry and how many others follow.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.entries().as_slice() {
            [] => formatter.write_str("(none)"),
            [only] => formatter.write_str(only),
            [first, rest @ ..] => write!(formatter, "{first} (+{} more)", rest.len()),
        }
    }
}

fn json_list(raw: &str) -> Option<Vec<String>> {
    let trimmed = raw.trim();
    if !trimmed.starts_with('[') || !trimmed.ends_with(']') || Path::new(trimmed).exists() {
        return None;
    }
    serde_json::from_str(trimmed).ok()
}

impl<'de> Deserialize<'de> for FilePaths {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct PathsVisitor;

        impl<'de> Visitor<'de> for PathsVisitor {
            type Value = FilePaths;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a path string or a list of path strings")
            }

            fn visit_str<E: de::Error>(self, value: &str) -> Result<FilePaths, E> {
                Ok(FilePaths::One(value.to_string()))
            }

            fn visit_string<E: de::Error>(self, value: String) -> Result<FilePaths, E> {
                Ok(FilePaths::One(value))
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<FilePaths, A::Error> {
                let mut items = Vec::with_capacity(seq.size_hint().unwrap_or(0).min(1_024));
                while let Some(item) = seq.next_element::<String>()? {
                    items.push(item);
                }
                Ok(FilePaths::Many(items))
            }
        }

        deserializer.deserialize_any(PathsVisitor)
    }
}

impl JsonSchema for FilePaths {
    fn inline_schema() -> bool {
        true
    }

    fn schema_name() -> Cow<'static, str> {
        "FilePaths".into()
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "anyOf": [
                { "type": "string" },
                { "type": "array", "items": { "type": "string" }, "minItems": 1 }
            ]
        })
    }
}

/// What a `file_path` argument selected.
#[derive(Debug)]
pub enum Selection {
    /// One literal file: the tool keeps its single-file behaviour.
    Single(PathBuf),
    /// Files from a list, a directory or a pattern.
    Many(FileSet),
}

/// Files selected for a multi-file call.
#[derive(Debug, Default)]
pub struct FileSet {
    /// Files to process, in the caller's order; directory and pattern matches
    /// are in natural order ("ch2" before "ch10").
    pub files: Vec<PathBuf>,
    /// Entries that matched nothing or could not be listed completely.
    pub notes: Vec<String>,
    /// Matching files beyond `max_files` that were left out.
    pub omitted: usize,
}

/// Expands `input` into the files a call works on, keeping at most
/// `max_files` of them.
pub fn select(input: &FilePaths, max_files: usize) -> Result<Selection, ToolError> {
    let entries: Vec<String> = input
        .entries()
        .into_iter()
        .filter(|entry| !path_util::clean_text(entry).is_empty())
        .collect();
    if entries.is_empty() {
        return Err(ToolError::EmptyPath);
    }

    if let [entry] = entries.as_slice()
        && let Target::File(path) = classify(entry)
    {
        return Ok(Selection::Single(path));
    }

    let mut expansion = Expansion {
        set: FileSet::default(),
        seen: HashSet::new(),
        max_files: max_files.max(1),
    };
    for entry in &entries {
        expansion.add(entry);
    }
    let set = expansion.set;
    if set.files.is_empty() {
        return Err(ToolError::NoFilesMatched(set.notes.join(" ")));
    }
    Ok(Selection::Many(set))
}

/// How one entry is interpreted.
enum Target {
    /// A file path. It may not exist; opening it reports the error.
    File(PathBuf),
    /// A directory: the PDF files directly inside it.
    Directory(PathBuf),
    /// Wildcard components below an existing base directory.
    Pattern { base: PathBuf, walk: WalkSpec },
    /// An entry that cannot be used, with the reason.
    Invalid(String),
}

fn classify(entry: &str) -> Target {
    let shown = path_util::clean_text(entry);
    let path = path_util::absolute(entry);
    if path.is_dir() {
        return Target::Directory(path_util::canonical(path));
    }
    if path.exists() {
        return Target::File(path_util::canonical(path));
    }
    match split_pattern(&path) {
        None => Target::File(path),
        Some(Err(reason)) => Target::Invalid(format!("'{shown}' {reason}.")),
        Some(Ok((base, parts))) => match WalkSpec::new(&parts) {
            Ok(walk) => Target::Pattern { base, walk },
            Err(err) => Target::Invalid(format!("'{shown}' is not a valid pattern: {}.", err.msg)),
        },
    }
}

/// Splits an absolute path at its first wildcard component.
///
/// Components before it form the base directory. A component that contains
/// wildcard characters but exists literally (a folder named `set [1]`) stays
/// part of the base. Returns `None` when no component is a wildcard.
fn split_pattern(path: &Path) -> Option<Result<(PathBuf, Vec<String>), String>> {
    let mut base = PathBuf::new();
    let mut parts: Vec<String> = Vec::new();
    for component in path.components() {
        if parts.is_empty() {
            if let Component::Normal(name) = component {
                let text = name.to_string_lossy();
                if has_wildcard(&text) && !base.join(name).exists() {
                    parts.push(text.into_owned());
                    continue;
                }
            }
            base.push(component.as_os_str());
            continue;
        }
        match component {
            Component::Normal(name) => parts.push(name.to_string_lossy().into_owned()),
            Component::CurDir => {}
            _ => {
                return Some(Err(
                    "uses '..' after a wildcard, which is not supported".into()
                ));
            }
        }
    }
    (!parts.is_empty()).then_some(Ok((base, parts)))
}

fn has_wildcard(text: &str) -> bool {
    text.contains(['*', '?', '['])
}

/// A compiled wildcard tail and how far below the base it can reach.
struct WalkSpec {
    pattern: Pattern,
    max_depth: usize,
    allow_hidden: bool,
}

impl WalkSpec {
    fn new(parts: &[String]) -> Result<Self, glob::PatternError> {
        Ok(Self {
            pattern: Pattern::new(&parts.join("/"))?,
            max_depth: if parts.iter().any(|part| part == "**") {
                usize::MAX
            } else {
                parts.len()
            },
            // Hidden folders are pruned from the walk unless the pattern names one.
            allow_hidden: parts.iter().any(|part| part.starts_with('.')),
        })
    }

    /// The PDF files directly inside a directory.
    fn pdfs_in_directory() -> Self {
        Self::new(&["*.pdf".to_string()]).expect("static pattern is valid")
    }
}

/// Files matched by one walk.
struct Walk {
    files: Vec<PathBuf>,
    truncated: bool,
    unreadable: usize,
}

/// Lists the PDF files below `base` whose path relative to it matches `spec`.
fn walk(base: &Path, spec: &WalkSpec) -> Walk {
    let mut found: Vec<(String, PathBuf)> = Vec::new();
    let mut visited = 0usize;
    let mut unreadable = 0usize;
    let mut truncated = false;

    let entries = WalkDir::new(base)
        .min_depth(1)
        .max_depth(spec.max_depth)
        .follow_links(false)
        .into_iter()
        .filter_entry(|entry| {
            entry.depth() == 0 || spec.allow_hidden || !is_hidden(entry.file_name())
        });
    for item in entries {
        visited += 1;
        if visited > MAX_WALK_ENTRIES {
            truncated = true;
            break;
        }
        let entry = match item {
            Ok(entry) => entry,
            Err(_) => {
                unreadable += 1;
                continue;
            }
        };
        if !is_pdf_name(entry.file_name()) || !is_file(&entry) {
            continue;
        }
        let Ok(relative) = entry.path().strip_prefix(base) else {
            continue;
        };
        let relative = slash_separated(relative);
        if spec.pattern.matches_with(&relative, MATCH_OPTIONS) {
            found.push((relative, entry.into_path()));
        }
    }

    found.sort_by(|left, right| natord::compare_ignore_case(&left.0, &right.0));
    Walk {
        files: found.into_iter().map(|(_, path)| path).collect(),
        truncated,
        unreadable,
    }
}

fn is_hidden(name: &OsStr) -> bool {
    name.to_string_lossy().starts_with('.')
}

fn is_pdf_name(name: &OsStr) -> bool {
    Path::new(name)
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("pdf"))
}

/// True for regular files and for links that point at one.
fn is_file(entry: &walkdir::DirEntry) -> bool {
    let kind = entry.file_type();
    kind.is_file() || (kind.is_symlink() && entry.path().is_file())
}

fn slash_separated(path: &Path) -> String {
    path.components()
        .map(|component| component.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

/// Accumulates the files of a multi-file selection.
struct Expansion {
    set: FileSet,
    seen: HashSet<PathBuf>,
    max_files: usize,
}

impl Expansion {
    fn add(&mut self, entry: &str) {
        let shown = path_util::clean_text(entry).to_string();
        match classify(entry) {
            Target::File(path) => self.push(path),
            Target::Directory(dir) => {
                let shown_dir = display_path(&dir);
                if self.add_walk(&shown, &dir, &WalkSpec::pdfs_in_directory()) == 0 {
                    self.set.notes.push(format!(
                        "'{shown_dir}' contains no PDF files (subfolders are not searched; \
                         use '{}/**/*.pdf' to include them).",
                        shown_dir.trim_end_matches(['/', '\\'])
                    ));
                }
            }
            Target::Pattern { base, walk } => {
                if !base.is_dir() {
                    self.set.notes.push(format!(
                        "'{shown}' matched no PDF files ('{}' is not a folder).",
                        display_path(&base)
                    ));
                    return;
                }
                let base = path_util::canonical(base);
                if self.add_walk(&shown, &base, &walk) == 0 {
                    self.set
                        .notes
                        .push(format!("'{shown}' matched no PDF files."));
                }
            }
            Target::Invalid(reason) => self.set.notes.push(reason),
        }
    }

    /// Adds the files of one walk; returns how many matched.
    fn add_walk(&mut self, shown: &str, base: &Path, spec: &WalkSpec) -> usize {
        let result = walk(base, spec);
        if result.truncated {
            self.set.notes.push(format!(
                "Listing '{shown}' stopped after {MAX_WALK_ENTRIES} entries; narrow the pattern \
                 to reach the rest."
            ));
        }
        if result.unreadable > 0 {
            self.set.notes.push(format!(
                "{} entries under '{}' could not be read.",
                result.unreadable,
                display_path(base)
            ));
        }
        let matched = result.files.len();
        for path in result.files {
            self.push(path);
        }
        matched
    }

    fn push(&mut self, path: PathBuf) {
        if !self.seen.insert(path.clone()) {
            return;
        }
        if self.set.files.len() < self.max_files {
            self.set.files.push(path);
        } else {
            self.set.omitted += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A scratch tree under the workspace `.tmp/` (removed on drop):
    ///
    /// ```text
    /// a.pdf  B.PDF  ch2.pdf  ch10.pdf  notes.txt  .hidden.pdf
    /// sub/c.pdf  sub/deeper/d.pdf  .git/e.pdf  set [1]/f.pdf  empty/
    /// ```
    fn tree() -> tempfile::TempDir {
        let scratch = Path::new(env!("CARGO_MANIFEST_DIR")).join(".tmp");
        std::fs::create_dir_all(&scratch).unwrap();
        let dir = tempfile::tempdir_in(scratch).unwrap();
        let root = dir.path();
        for folder in ["sub/deeper", ".git", "set [1]", "empty"] {
            std::fs::create_dir_all(root.join(folder)).unwrap();
        }
        for file in [
            "a.pdf",
            "B.PDF",
            "ch2.pdf",
            "ch10.pdf",
            "notes.txt",
            ".hidden.pdf",
            "sub/c.pdf",
            "sub/deeper/d.pdf",
            ".git/e.pdf",
            "set [1]/f.pdf",
        ] {
            std::fs::write(root.join(file), b"%PDF-").unwrap();
        }
        dir
    }

    fn arg(path: &Path) -> String {
        path.to_string_lossy().into_owned()
    }

    /// Selected files relative to `root`, with `/` separators.
    fn many(input: FilePaths, root: &Path, max_files: usize) -> (Vec<String>, FileSet) {
        let Selection::Many(set) = select(&input, max_files).expect("selection") else {
            panic!("expected a multi-file selection for {input:?}");
        };
        let root = dunce::canonicalize(root).unwrap();
        let names = set
            .files
            .iter()
            .map(|path| slash_separated(path.strip_prefix(&root).unwrap()))
            .collect();
        (names, set)
    }

    #[test]
    fn one_existing_file_keeps_single_file_mode() {
        let dir = tree();
        let file = dir.path().join("a.pdf");
        match select(&FilePaths::One(arg(&file)), 10).unwrap() {
            Selection::Single(path) => assert_eq!(path, dunce::canonicalize(&file).unwrap()),
            other => panic!("expected single mode, got {other:?}"),
        }
        let quoted = FilePaths::Many(vec![format!("\"{}\"", arg(&file))]);
        assert!(matches!(select(&quoted, 10).unwrap(), Selection::Single(_)));
    }

    #[test]
    fn a_missing_file_stays_single_so_the_engine_reports_it() {
        let dir = tree();
        let missing = dir.path().join("missing.pdf");
        match select(&FilePaths::One(arg(&missing)), 10).unwrap() {
            Selection::Single(path) => assert_eq!(path, missing),
            other => panic!("expected single mode, got {other:?}"),
        }
    }

    #[test]
    fn a_directory_lists_its_pdfs_in_natural_order() {
        let dir = tree();
        let (names, set) = many(FilePaths::One(arg(dir.path())), dir.path(), 10);
        assert_eq!(names, ["a.pdf", "B.PDF", "ch2.pdf", "ch10.pdf"]);
        assert!(set.notes.is_empty(), "{:?}", set.notes);
    }

    #[test]
    fn recursive_patterns_skip_hidden_folders_and_files() {
        let dir = tree();
        let pattern = dir.path().join("**").join("*.pdf");
        let (names, _) = many(FilePaths::One(arg(&pattern)), dir.path(), 10);
        assert_eq!(
            names,
            [
                "a.pdf",
                "B.PDF",
                "ch2.pdf",
                "ch10.pdf",
                "set [1]/f.pdf",
                "sub/c.pdf",
                "sub/deeper/d.pdf"
            ]
        );
    }

    #[test]
    fn literal_folders_with_wildcard_characters_and_dot_folders_work() {
        let dir = tree();
        let bracket = dir.path().join("set [1]").join("*.pdf");
        assert_eq!(
            many(FilePaths::One(arg(&bracket)), dir.path(), 10).0,
            ["set [1]/f.pdf"]
        );
        let hidden = dir.path().join(".git").join("*.pdf");
        assert_eq!(
            many(FilePaths::One(arg(&hidden)), dir.path(), 10).0,
            [".git/e.pdf"]
        );
        let single_level = dir.path().join("*").join("*.pdf");
        assert_eq!(
            many(FilePaths::One(arg(&single_level)), dir.path(), 10).0,
            ["set [1]/f.pdf", "sub/c.pdf"]
        );
    }

    #[test]
    fn lists_mix_files_and_patterns_without_duplicates() {
        let dir = tree();
        let input = FilePaths::Many(vec![
            arg(&dir.path().join("ch10.pdf")),
            arg(&dir.path().join("c*.pdf")),
            arg(&dir.path().join("sub").join("c.pdf")),
        ]);
        let (names, _) = many(input, dir.path(), 10);
        assert_eq!(names, ["ch10.pdf", "ch2.pdf", "sub/c.pdf"]);
    }

    #[test]
    fn files_beyond_the_cap_are_counted() {
        let dir = tree();
        let (names, set) = many(FilePaths::One(arg(dir.path())), dir.path(), 3);
        assert_eq!(names.len(), 3);
        assert_eq!(set.omitted, 1);
    }

    #[test]
    fn entries_that_match_nothing_are_reported() {
        let dir = tree();
        let input = FilePaths::Many(vec![
            arg(&dir.path().join("a.pdf")),
            arg(&dir.path().join("zz*.pdf")),
            arg(&dir.path().join("empty")),
        ]);
        let (names, set) = many(input, dir.path(), 10);
        assert_eq!(names, ["a.pdf"]);
        assert_eq!(set.notes.len(), 2, "{:?}", set.notes);
        assert!(set.notes[0].contains("matched no PDF files"));
        assert!(set.notes[1].contains("contains no PDF files"));
        assert!(set.notes[1].contains("**/*.pdf"));

        let err = select(&FilePaths::One(arg(&dir.path().join("zz*.pdf"))), 10).unwrap_err();
        assert!(matches!(err, ToolError::NoFilesMatched(_)), "{err}");
    }

    #[test]
    fn parent_segments_after_a_wildcard_are_rejected() {
        let dir = tree();
        // Windows collapses "*\..\a.pdf" to an existing "a.pdf" before any
        // wildcard handling, so the tail must not name a real file.
        let pattern = format!("{}/*/../a*.pdf", arg(dir.path()));
        let err = select(&FilePaths::One(pattern), 10).unwrap_err();
        assert!(err.to_string().contains("'..' after a wildcard"), "{err}");
    }

    #[test]
    fn a_json_list_inside_a_string_counts_as_a_list() {
        let dir = tree();
        let list = serde_json::to_string(&[
            arg(&dir.path().join("a.pdf")),
            arg(&dir.path().join("B.PDF")),
        ])
        .unwrap();
        let (names, _) = many(FilePaths::One(list), dir.path(), 10);
        assert_eq!(names, ["a.pdf", "B.PDF"]);
    }

    #[test]
    fn empty_input_is_rejected() {
        for input in [
            FilePaths::One("  ".into()),
            FilePaths::One("\"\"".into()),
            FilePaths::Many(Vec::new()),
            FilePaths::Many(vec![String::new(), "``".into()]),
        ] {
            assert!(
                matches!(select(&input, 10), Err(ToolError::EmptyPath)),
                "{input:?}"
            );
        }
    }

    #[test]
    fn deserializes_a_string_or_a_list() {
        let one: FilePaths = serde_json::from_value(serde_json::json!("a.pdf")).unwrap();
        assert_eq!(one, FilePaths::One("a.pdf".into()));
        let many: FilePaths =
            serde_json::from_value(serde_json::json!(["a.pdf", "b.pdf"])).unwrap();
        assert_eq!(many, FilePaths::Many(vec!["a.pdf".into(), "b.pdf".into()]));
        let err = serde_json::from_value::<FilePaths>(serde_json::json!(5)).unwrap_err();
        assert!(err.to_string().contains("a path string or a list"), "{err}");
    }

    #[test]
    fn the_schema_accepts_a_string_or_a_list_inline() {
        let schema = serde_json::to_value(schemars::schema_for!(FilePaths)).unwrap();
        let variants = schema["anyOf"].as_array().expect("anyOf");
        assert_eq!(variants[0]["type"], "string");
        assert_eq!(variants[1]["type"], "array");
        assert_eq!(variants[1]["items"]["type"], "string");
    }
}
