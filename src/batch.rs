//! Multi-file tool calls.
//!
//! When `file_path` names several PDFs, a tool runs once per file through the
//! engine queue. Files are processed one at a time, so other requests can
//! interleave and a cancelled call stops between files. A file that fails is
//! reported in place and does not fail the call.
//!
//! The output budget of a call is shared by its files:
//!
//! - `read_pdf`: `max_chars` is split evenly, and characters a file does not
//!   use pass on to the files after it. Once less than [`MIN_READ_SHARE`]
//!   remains, the remaining files are listed as not read.
//! - `search_pdf`: each file is searched for up to `max_matches` hits, then the
//!   `max_matches` snippets are spread round-robin, so every matching file
//!   shows a hit before any file shows a second one.
//! - `extract_pdf_images`: `max_images` is split like `max_chars`; the inline
//!   byte budget is used in file order.
//! - `save_pdf_images`: `max_images` is used in file order.
//!
//! Images are de-duplicated across the whole call. The configured time limit
//! is checked between files; the first file always runs.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::engine::Engine;
use crate::engine::types::{
    ImageOutcome, ImagePayload, ImageRequest, ImageStop, ImageTarget, InfoOutcome, InfoRequest,
    MAX_SEARCH_MATCHES, ReadOutcome, ReadRequest, SearchOutcome, SearchRequest,
};
use crate::error::ToolError;
use crate::imaging;
use crate::sources::FileSet;

/// Smallest share of `max_chars` worth giving one file. With less left, the
/// remaining files are listed as not read instead of getting a few characters.
pub const MIN_READ_SHARE: usize = 400;

/// Per-call bounds that apply to every multi-file tool.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// Most files one call covers (already applied by the file selection).
    pub max_files: usize,
    /// Stop starting new files after this long.
    pub time_limit: Option<Duration>,
}

/// Why a file was not processed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Skip {
    /// The call's time limit passed before the file was reached.
    TimeLimit,
    /// The shared output budget was used up by earlier files.
    Budget,
}

/// What happened to one file.
#[derive(Debug)]
pub enum Status<T> {
    /// The operation succeeded.
    Done(T),
    /// The operation failed for this file only.
    Failed(ToolError),
    /// The file was not processed.
    Skipped(Skip),
}

/// One file of a multi-file call.
#[derive(Debug)]
pub struct Item<T> {
    /// Resolved path of the file.
    pub path: PathBuf,
    /// Result for this file.
    pub status: Status<T>,
}

/// Results of a multi-file call, in file order.
#[derive(Debug)]
pub struct Batch<T> {
    /// One entry per selected file.
    pub items: Vec<Item<T>>,
    /// Selection notes: entries that matched nothing or were cut short.
    pub notes: Vec<String>,
    /// Matching files left out because of `max_files`.
    pub omitted: usize,
    /// Limits that applied.
    pub limits: Limits,
}

impl<T> Batch<T> {
    /// Takes the files out of `set` and keeps its notes.
    fn start(set: FileSet, limits: Limits) -> (Vec<PathBuf>, Self) {
        let batch = Self {
            items: Vec::with_capacity(set.files.len()),
            notes: set.notes,
            omitted: set.omitted,
            limits,
        };
        (set.files, batch)
    }

    /// True when at least one file was processed successfully.
    pub fn any_done(&self) -> bool {
        self.items
            .iter()
            .any(|item| matches!(item.status, Status::Done(_)))
    }

    /// Paths of the files skipped for `reason`.
    pub fn skipped(&self, reason: Skip) -> Vec<&Path> {
        self.items
            .iter()
            .filter(|item| matches!(item.status, Status::Skipped(skip) if skip == reason))
            .map(|item| item.path.as_path())
            .collect()
    }

    /// Number of files with each status: (done, failed, skipped).
    pub fn tally(&self) -> (usize, usize, usize) {
        self.items
            .iter()
            .fold((0, 0, 0), |(done, failed, skipped), item| {
                match item.status {
                    Status::Done(_) => (done + 1, failed, skipped),
                    Status::Failed(_) => (done, failed + 1, skipped),
                    Status::Skipped(_) => (done, failed, skipped + 1),
                }
            })
    }
}

/// Deadline for starting new files.
struct Clock {
    deadline: Option<Instant>,
}

impl Clock {
    fn start(limit: Option<Duration>) -> Self {
        Self {
            deadline: limit.and_then(|limit| Instant::now().checked_add(limit)),
        }
    }

    /// True once the limit has passed. The first file always runs.
    fn expired(&self, index: usize) -> bool {
        index > 0
            && self
                .deadline
                .is_some_and(|deadline| Instant::now() >= deadline)
    }
}

fn settle<T>(result: Result<T, ToolError>) -> Status<T> {
    match result {
        Ok(outcome) => Status::Done(outcome),
        Err(err) => {
            tracing::debug!(error = %err, "file failed in a multi-file call");
            Status::Failed(err)
        }
    }
}

/// Collects document information for every file.
pub async fn info(
    engine: &Engine,
    set: FileSet,
    limits: Limits,
    template: InfoRequest,
) -> Batch<InfoOutcome> {
    let clock = Clock::start(limits.time_limit);
    let (files, mut batch) = Batch::start(set, limits);
    for (index, path) in files.into_iter().enumerate() {
        let status = if clock.expired(index) {
            Status::Skipped(Skip::TimeLimit)
        } else {
            let mut request = template.clone();
            request.doc.path = path.clone();
            settle(engine.info(request).await)
        };
        batch.items.push(Item { path, status });
    }
    batch
}

/// Results of a multi-file `read_pdf`.
#[derive(Debug)]
pub struct ReadBatch {
    /// Per-file results.
    pub batch: Batch<ReadOutcome>,
    /// The `max_chars` budget shared by the files.
    pub budget: usize,
}

/// Reads the selected pages of every file within one shared character budget.
pub async fn read(
    engine: &Engine,
    set: FileSet,
    limits: Limits,
    template: ReadRequest,
    budget: usize,
) -> ReadBatch {
    let clock = Clock::start(limits.time_limit);
    let (files, mut batch) = Batch::start(set, limits);
    let total = files.len();
    let floor = MIN_READ_SHARE.min(budget);
    let mut remaining = budget;
    for (index, path) in files.into_iter().enumerate() {
        let status = if clock.expired(index) {
            Status::Skipped(Skip::TimeLimit)
        } else if remaining < floor || remaining == 0 {
            Status::Skipped(Skip::Budget)
        } else {
            let share = read_share(remaining, total - index);
            let mut request = template.clone();
            request.doc.path = path.clone();
            request.max_chars = Some(share);
            let status = settle(engine.read(request).await);
            if let Status::Done(outcome) = &status {
                remaining = remaining.saturating_sub(outcome.used_chars);
            }
            status
        };
        batch.items.push(Item { path, status });
    }
    ReadBatch { batch, budget }
}

/// Characters offered to the next file: an equal share of what is left, at
/// least [`MIN_READ_SHARE`], never more than what is left.
pub fn read_share(remaining: usize, files_left: usize) -> usize {
    (remaining / files_left.max(1))
        .max(MIN_READ_SHARE)
        .min(remaining)
}

/// Search results for one file.
#[derive(Debug)]
pub struct FileMatches {
    /// The search outcome; `hits` holds only the snippets shown.
    pub outcome: SearchOutcome,
    /// Matches found in the file (at most `max_matches`; `outcome.limit_reached`
    /// says whether the file has more).
    pub found: usize,
}

/// Searches every file, then spreads the `max_matches` snippets across files.
pub async fn search(
    engine: &Engine,
    set: FileSet,
    limits: Limits,
    template: SearchRequest,
) -> Batch<FileMatches> {
    let clock = Clock::start(limits.time_limit);
    let budget = template.max_matches.clamp(1, MAX_SEARCH_MATCHES);
    let (files, mut batch) = Batch::start(set, limits);
    for (index, path) in files.into_iter().enumerate() {
        let status = if clock.expired(index) {
            Status::Skipped(Skip::TimeLimit)
        } else {
            let mut request = template.clone();
            request.doc.path = path.clone();
            match settle(engine.search(request).await) {
                Status::Done(outcome) => Status::Done(FileMatches {
                    found: outcome.hits.len(),
                    outcome,
                }),
                Status::Failed(err) => Status::Failed(err),
                Status::Skipped(skip) => Status::Skipped(skip),
            }
        };
        batch.items.push(Item { path, status });
    }

    let counts: Vec<usize> = batch
        .items
        .iter()
        .map(|item| match &item.status {
            Status::Done(matches) => matches.found,
            _ => 0,
        })
        .collect();
    for (item, keep) in batch.items.iter_mut().zip(spread(&counts, budget)) {
        if let Status::Done(matches) = &mut item.status {
            matches.outcome.hits.truncate(keep);
        }
    }
    batch
}

/// Splits `budget` snippets across files round-robin: every file with matches
/// gets one before any file gets a second.
pub fn spread(counts: &[usize], budget: usize) -> Vec<usize> {
    let mut shown = vec![0usize; counts.len()];
    let mut left = budget;
    let mut round = 0usize;
    while left > 0 {
        let mut progressed = false;
        for (slot, &count) in shown.iter_mut().zip(counts) {
            if left == 0 {
                break;
            }
            if count > round {
                *slot += 1;
                left -= 1;
                progressed = true;
            }
        }
        if !progressed {
            break;
        }
        round += 1;
    }
    shown
}

/// Extracts or saves the images of every file. `template.max_images` and the
/// inline byte budget cover the whole call.
pub async fn images(
    engine: &Engine,
    set: FileSet,
    limits: Limits,
    template: ImageRequest,
) -> Batch<ImageOutcome> {
    let clock = Clock::start(limits.time_limit);
    let (files, mut batch) = Batch::start(set, limits);
    let total = files.len();
    let stems = unique_stems(&files);
    let inline = matches!(template.target, ImageTarget::Inline { .. });
    let mut remaining_images = template.max_images;
    let mut remaining_bytes = match template.target {
        ImageTarget::Inline { budget_bytes, .. } => budget_bytes,
        ImageTarget::Directory { .. } => usize::MAX,
    };
    let mut known: HashSet<u64> = HashSet::new();
    let mut budget_exhausted = false;

    for (index, (path, stem)) in files.into_iter().zip(stems).enumerate() {
        let status = if clock.expired(index) {
            Status::Skipped(Skip::TimeLimit)
        } else if budget_exhausted || remaining_images == 0 {
            Status::Skipped(Skip::Budget)
        } else {
            // Inline images share max_images evenly so every file is represented;
            // saving takes what is left, in file order.
            let share = if inline {
                remaining_images.div_ceil(total - index)
            } else {
                remaining_images
            };
            let mut request = template.clone();
            request.doc.path = path.clone();
            request.max_images = share;
            request.file_stem = Some(stem);
            request.known_images = known.clone();
            if let ImageTarget::Inline { budget_bytes, .. } = &mut request.target {
                *budget_bytes = remaining_bytes;
            }
            match settle(engine.images(request).await) {
                Status::Done(mut outcome) => {
                    known = std::mem::take(&mut outcome.known_images);
                    remaining_images = remaining_images.saturating_sub(outcome.images.len());
                    remaining_bytes = remaining_bytes.saturating_sub(inline_bytes(&outcome));
                    if matches!(outcome.stop, Some((ImageStop::Budget, ..))) {
                        budget_exhausted = true;
                    }
                    Status::Done(outcome)
                }
                other => other,
            }
        };
        batch.items.push(Item { path, status });
    }
    batch
}

/// Encoded bytes returned inline by one file.
pub fn inline_bytes(outcome: &ImageOutcome) -> usize {
    outcome
        .images
        .iter()
        .map(|image| match &image.payload {
            ImagePayload::Inline(encoded) => encoded.bytes.len(),
            _ => 0,
        })
        .sum()
}

/// File-name prefixes for saved images, made unique when PDFs in different
/// folders share a name (`paper`, `paper-2`, ...). Comparison ignores case
/// because Windows and macOS file systems do.
pub fn unique_stems(files: &[PathBuf]) -> Vec<String> {
    let mut used: HashSet<String> = HashSet::new();
    files
        .iter()
        .map(|path| {
            let base = path
                .file_stem()
                .map(|stem| imaging::file_stem_for(&stem.to_string_lossy()))
                .unwrap_or_else(|| "pdf".to_string());
            let mut candidate = base.clone();
            let mut suffix = 2;
            while !used.insert(candidate.to_lowercase()) {
                candidate = format!("{base}-{suffix}");
                suffix += 1;
            }
            candidate
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snippets_are_spread_round_robin() {
        assert_eq!(spread(&[10, 0, 3, 1], 6), vec![3, 0, 2, 1]);
        assert_eq!(spread(&[10, 2], 15), vec![10, 2]);
        assert_eq!(spread(&[5, 5, 5], 2), vec![1, 1, 0]);
        assert_eq!(spread(&[], 5), Vec::<usize>::new());
        assert_eq!(spread(&[0, 0], 5), vec![0, 0]);
    }

    #[test]
    fn read_shares_split_evenly_with_a_floor() {
        assert_eq!(read_share(20_000, 4), 5_000);
        assert_eq!(read_share(20_000, 100), MIN_READ_SHARE);
        assert_eq!(read_share(300, 2), 300, "never more than what is left");
        assert_eq!(read_share(9_000, 1), 9_000);
    }

    #[test]
    fn saved_image_prefixes_are_unique_per_call() {
        let files = [
            PathBuf::from("/a/paper.pdf"),
            PathBuf::from("/b/Paper.pdf"),
            PathBuf::from("/c/paper.pdf"),
            PathBuf::from("/c/notes.pdf"),
        ];
        assert_eq!(
            unique_stems(&files),
            vec!["paper", "Paper-2", "paper-3", "notes"]
        );
    }

    #[test]
    fn the_first_file_always_runs_even_after_the_deadline() {
        let clock = Clock::start(Some(Duration::ZERO));
        assert!(!clock.expired(0));
        assert!(clock.expired(1));
        assert!(!Clock::start(None).expired(5));
    }
}
