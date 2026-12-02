//! Parsing of the `pages` argument.
//!
//! Page numbers in the public API are 1-indexed and inclusive, matching what a
//! human sees in a PDF viewer. The parser accepts:
//!
//! - `""`, `all`, `*` — every page,
//! - `7` — a single page,
//! - `2,7,10-12` — a mixed list,
//! - `1-5` — a closed range,
//! - `-5` — a range starting at page 1,
//! - `10-` — a range ending at the last page.
//!
//! Unicode dashes (en dash, minus sign, ...) are normalised to `-` because
//! models routinely emit them. Out-of-range bounds are clamped; malformed
//! tokens are reported instead of silently dropped.

/// One parsed `pages` argument.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageSelection {
    /// Zero-based page indices, sorted and de-duplicated.
    pub indices: Vec<usize>,
}

impl PageSelection {
    /// Number of selected pages.
    pub fn len(&self) -> usize {
        self.indices.len()
    }

    /// True when nothing was selected.
    pub fn is_empty(&self) -> bool {
        self.indices.is_empty()
    }
}

/// Why a `pages` argument could not be parsed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageSpecError {
    /// Offending token, exactly as the caller wrote it.
    pub token: String,
    /// Human-readable reason.
    pub reason: String,
}

/// Parses a `pages` argument against a document page count.
///
/// Returns an empty selection when the argument is syntactically valid but
/// every page is outside `1..=total_pages`; the caller decides how to report
/// that.
pub fn parse(spec: Option<&str>, total_pages: usize) -> Result<PageSelection, PageSpecError> {
    let mut indices: Vec<usize> = Vec::new();
    let raw = spec.unwrap_or("").trim();
    let lowered = raw.to_ascii_lowercase();
    if raw.is_empty() || lowered == "all" || raw == "*" {
        indices.extend(0..total_pages);
        return Ok(PageSelection { indices });
    }

    let normalised = normalise_dashes(raw);
    let mut selected = vec![false; total_pages];

    for token in normalised.split(',') {
        let token = token.trim();
        if token.is_empty() {
            continue;
        }
        match parse_token(token, total_pages)? {
            TokenRange::Single(page) => {
                if let Some(slot) = page.checked_sub(1).filter(|idx| *idx < total_pages) {
                    selected[slot] = true;
                }
            }
            TokenRange::Span { start, end } => {
                if start > end {
                    return Err(PageSpecError {
                        token: token.to_string(),
                        reason: format!("range start {start} is after range end {end}"),
                    });
                }
                let clamped_start = start.max(1);
                let clamped_end = end.min(total_pages);
                if clamped_start <= clamped_end {
                    for page in clamped_start..=clamped_end {
                        selected[page - 1] = true;
                    }
                }
            }
        }
    }

    indices.extend(
        selected
            .iter()
            .enumerate()
            .filter_map(|(idx, chosen)| chosen.then_some(idx)),
    );
    Ok(PageSelection { indices })
}

enum TokenRange {
    Single(usize),
    Span { start: usize, end: usize },
}

fn parse_token(token: &str, total_pages: usize) -> Result<TokenRange, PageSpecError> {
    let invalid = |reason: &str| PageSpecError {
        token: token.to_string(),
        reason: reason.to_string(),
    };

    match token.split_once('-') {
        None => {
            let page = parse_page_number(token).ok_or_else(|| invalid("expected a page number"))?;
            Ok(TokenRange::Single(page))
        }
        Some((start_raw, end_raw)) => {
            let start_raw = start_raw.trim();
            let end_raw = end_raw.trim();
            if start_raw.is_empty() && end_raw.is_empty() {
                // A bare "-" is an open range covering the whole document.
                return Ok(TokenRange::Span {
                    start: 1,
                    end: total_pages.max(1),
                });
            }
            let start = if start_raw.is_empty() {
                1
            } else {
                parse_page_number(start_raw)
                    .ok_or_else(|| invalid("expected a page number before '-'"))?
            };
            let end = if end_raw.is_empty() {
                total_pages.max(1)
            } else {
                parse_page_number(end_raw)
                    .ok_or_else(|| invalid("expected a page number after '-'"))?
            };
            Ok(TokenRange::Span { start, end })
        }
    }
}

fn parse_page_number(raw: &str) -> Option<usize> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    trimmed.parse::<usize>().ok()
}

fn normalise_dashes(input: &str) -> String {
    input
        .chars()
        .map(|ch| match ch {
            '\u{2010}'..='\u{2015}' | '\u{2212}' | '\u{FE58}' | '\u{FE63}' | '\u{FF0D}' => '-',
            other => other,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn indices(spec: &str, total: usize) -> Vec<usize> {
        parse(Some(spec), total).expect("spec should parse").indices
    }

    #[test]
    fn empty_and_all_select_everything() {
        assert_eq!(indices("", 3), vec![0, 1, 2]);
        assert_eq!(indices("all", 3), vec![0, 1, 2]);
        assert_eq!(indices("*", 3), vec![0, 1, 2]);
        assert_eq!(indices("  ALL ", 3), vec![0, 1, 2]);
        assert_eq!(parse(None, 2).unwrap().indices, vec![0, 1]);
    }

    #[test]
    fn single_and_mixed_lists_are_deduplicated_and_sorted() {
        assert_eq!(indices("3", 5), vec![2]);
        assert_eq!(indices("3,1,3", 5), vec![0, 2]);
        assert_eq!(indices("1-3,5,7", 7), vec![0, 1, 2, 4, 6]);
        assert_eq!(indices("2,7,10-12", 12), vec![1, 6, 9, 10, 11]);
    }

    #[test]
    fn open_ended_ranges_are_supported() {
        assert_eq!(indices("-2", 5), vec![0, 1]);
        assert_eq!(indices("4-", 5), vec![3, 4]);
        assert_eq!(indices("3-", 5), vec![2, 3, 4]);
        assert_eq!(indices("-", 4), vec![0, 1, 2, 3]);
    }

    #[test]
    fn bounds_are_clamped_to_the_document() {
        assert_eq!(indices("4-99", 5), vec![3, 4]);
        assert_eq!(indices("0-2", 5), vec![0, 1]);
        assert!(indices("99", 5).is_empty());
    }

    #[test]
    fn unicode_dashes_are_accepted() {
        assert_eq!(indices("1\u{2013}3", 5), vec![0, 1, 2]);
        assert_eq!(indices("2\u{2212}3", 5), vec![1, 2]);
    }

    #[test]
    fn malformed_tokens_report_the_offender() {
        let err = parse(Some("1-x"), 5).unwrap_err();
        assert_eq!(err.token, "1-x");
        assert!(err.reason.contains("after '-'"));

        let err = parse(Some("3-1"), 5).unwrap_err();
        assert!(err.reason.contains("after range end"));

        let err = parse(Some("abc"), 5).unwrap_err();
        assert_eq!(err.token, "abc");
    }

    #[test]
    fn whitespace_around_tokens_is_ignored() {
        assert_eq!(indices(" 1 , 3 - 4 ", 5), vec![0, 2, 3]);
    }
}
