//! Text post-processing: normalisation, character-budgeted slicing and
//! human-oriented formatting.
//!
//! Every public length in the tool API is measured in **characters** (Unicode
//! scalar values), not bytes, so a CJK page costs the same budget as an ASCII
//! page of the same visible length. All slicing happens on `char_indices`
//! boundaries so that truncation never panics on multi-byte text.

/// Collapses the newline variants PDFium emits and drops NUL padding.
///
/// PDFium returns CRLF for most documents; callers of the original Python
/// implementation saw bare LF. Normalising here keeps snippets and page bodies
/// stable across engines.
pub fn normalise(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push('\n');
            }
            '\0' => {}
            other => out.push(other),
        }
    }
    out.trim_end().to_string()
}

/// Number of characters in `text`.
pub fn char_count(text: &str) -> usize {
    text.chars().count()
}

/// Returns at most `limit` leading characters and how many were returned.
pub fn take_chars(text: &str, limit: usize) -> (&str, usize) {
    if limit == 0 {
        return ("", 0);
    }
    match text.char_indices().nth(limit) {
        Some((byte_idx, _)) => (&text[..byte_idx], limit),
        None => (text, text.chars().count()),
    }
}

/// Extracts `context_chars` characters on each side of the byte range
/// `match_start..match_end`.
///
/// Returns the snippet with newlines flattened, plus flags telling the caller
/// whether the snippet was clipped at the left/right edge of the page.
pub fn snippet(
    text: &str,
    match_start: usize,
    match_end: usize,
    context_chars: usize,
) -> (String, bool, bool) {
    let total_chars = char_count(text);
    let start_char = char_index_of_byte(text, match_start);
    let end_char = char_index_of_byte(text, match_end);

    let clip_start = start_char.saturating_sub(context_chars);
    let clip_end = end_char.saturating_add(context_chars).min(total_chars);

    let (head, _) = take_chars(text, clip_start);
    let offset = head.len();
    let (tail, _) = take_chars(&text[offset..], clip_end - clip_start);
    let slice = &text[offset..offset + tail.len()];

    (flatten(slice), clip_start > 0, clip_end < total_chars)
}

/// Converts a byte offset into a character offset (0-based).
pub fn char_index_of_byte(text: &str, byte_offset: usize) -> usize {
    let bound = byte_offset.min(text.len());
    text[..bound].chars().count()
}

/// Replaces line breaks with spaces and squeezes runs of whitespace.
pub fn flatten(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut last_was_space = true; // trims leading whitespace
    for ch in text.chars() {
        if ch.is_whitespace() {
            if !last_was_space {
                out.push(' ');
                last_was_space = true;
            }
        } else {
            out.push(ch);
            last_was_space = false;
        }
    }
    while out.ends_with(' ') {
        out.pop();
    }
    out
}

/// Formats a byte count using KB / MB / GB, as required for user-facing output.
pub fn human_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let value = bytes as f64;
    if value >= GB {
        format!("{:.1} GB", value / GB)
    } else if value >= MB {
        format!("{:.1} MB", value / MB)
    } else if value >= KB {
        format!("{:.1} KB", value / KB)
    } else {
        format!("{bytes} B")
    }
}

/// Formats an integer with thousands separators.
pub fn grouped(value: u64) -> String {
    let digits = value.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (idx, ch) in digits.chars().enumerate() {
        if idx > 0 && (digits.len() - idx).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// Shortens `text` to at most `max_chars` characters, marking the cut with `…`.
pub fn clip(text: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    match text.char_indices().nth(max_chars) {
        None => text.to_string(),
        Some(_) => {
            let (head, _) = take_chars(text, max_chars - 1);
            format!("{head}…")
        }
    }
}

/// Formats a PDF date (`D:YYYYMMDDHHmmSSOHH'mm'`, every field after the year
/// optional) as `YYYY-MM-DD HH:MM:SS +HH:MM`.
///
/// Returns `None` when the value is not a well-formed PDF date, so the caller
/// can show it unchanged.
pub fn pdf_date(raw: &str) -> Option<String> {
    let value = raw.trim();
    let value = value.strip_prefix("D:").unwrap_or(value);
    let digits_len = value.bytes().take_while(u8::is_ascii_digit).count();
    let (digits, zone) = value.split_at(digits_len);
    if !(4..=14).contains(&digits_len) || !digits_len.is_multiple_of(2) {
        return None;
    }
    let field = |start: usize| digits.get(start..start + 2).map(|f| f.parse::<u32>().ok());
    let year = &digits[..4];
    let month = field(4).flatten();
    let day = field(6).flatten();
    let hour = field(8).flatten();
    let minute = field(10).flatten().unwrap_or(0);
    let second = field(12).flatten().unwrap_or(0);

    let in_range =
        |value: Option<u32>, low: u32, high: u32| value.is_none_or(|v| (low..=high).contains(&v));
    if !in_range(month, 1, 12)
        || !in_range(day, 1, 31)
        || !in_range(hour, 0, 23)
        || minute > 59
        || second > 59
    {
        return None;
    }

    let mut out = year.to_string();
    if let Some(month) = month {
        out.push_str(&format!("-{month:02}"));
    }
    if let Some(day) = day {
        out.push_str(&format!("-{day:02}"));
    }
    if let Some(hour) = hour {
        out.push_str(&format!(" {hour:02}:{minute:02}:{second:02}"));
        match zone.chars().next() {
            Some('Z') => out.push_str(" UTC"),
            Some(sign @ ('+' | '-')) => {
                let offset: String = zone[1..].chars().filter(char::is_ascii_digit).collect();
                if offset.len() >= 2 {
                    let minutes = offset.get(2..4).unwrap_or("00");
                    out.push_str(&format!(" {sign}{}:{minutes}", &offset[..2]));
                }
            }
            _ => {}
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clip_marks_cut_text_and_respects_characters() {
        assert_eq!(clip("short", 10), "short");
        assert_eq!(clip("exactly10!", 10), "exactly10!");
        assert_eq!(clip("激光原理研究", 4), "激光原…");
        assert_eq!(clip("abc", 0), "");
    }

    #[test]
    fn pdf_dates_are_formatted_for_people() {
        assert_eq!(
            pdf_date("D:20240115093000+08'00'").as_deref(),
            Some("2024-01-15 09:30:00 +08:00")
        );
        assert_eq!(
            pdf_date("D:20231231235959Z").as_deref(),
            Some("2023-12-31 23:59:59 UTC")
        );
        assert_eq!(
            pdf_date("D:199812231952-08'00").as_deref(),
            Some("1998-12-23 19:52:00 -08:00")
        );
        assert_eq!(pdf_date("20240115").as_deref(), Some("2024-01-15"));
        assert_eq!(pdf_date("D:2024").as_deref(), Some("2024"));
        assert_eq!(pdf_date("D:20241301"), None, "month 13");
        assert_eq!(pdf_date("Tuesday"), None);
        assert_eq!(pdf_date("D:202401151"), None, "odd digit count");
    }

    #[test]
    fn normalises_crlf_and_null_padding() {
        assert_eq!(normalise("a\r\nb\rc\0\n\n"), "a\nb\nc");
        assert_eq!(normalise(""), "");
    }

    #[test]
    fn take_chars_respects_multibyte_boundaries() {
        let text = "激光原理abc";
        let (head, taken) = take_chars(text, 4);
        assert_eq!(head, "激光原理");
        assert_eq!(taken, 4);
        assert_eq!(take_chars(text, 99), (text, 7));
        assert_eq!(take_chars(text, 0), ("", 0));
    }

    #[test]
    fn snippets_center_on_the_match_and_report_clipping() {
        let text = "0123456789abcdefghij".repeat(2);
        let start = 10;
        let end = 12;
        let (snippet, left_clipped, right_clipped) = snippet(&text, start, end, 3);
        assert_eq!(snippet, "789abcde");
        assert!(left_clipped);
        assert!(right_clipped);
    }

    #[test]
    fn snippets_handle_cjk_without_panicking() {
        let text = "前言部分：激光原理是研究激光产生机理的学科。";
        let byte_start = text.find("激光").unwrap();
        let byte_end = byte_start + "激光".len();
        let (snippet, left, right) = snippet(text, byte_start, byte_end, 2);
        assert_eq!(snippet, "分：激光原理");
        assert!(left);
        assert!(right);
    }

    #[test]
    fn flatten_collapses_whitespace_runs() {
        assert_eq!(flatten("  a \n\n b\t c  "), "a b c");
    }

    #[test]
    fn sizes_use_human_units() {
        assert_eq!(human_size(900), "900 B");
        assert_eq!(human_size(1536), "1.5 KB");
        assert_eq!(human_size(7_050_190), "6.7 MB");
        assert_eq!(human_size(3 * 1024 * 1024 * 1024), "3.0 GB");
    }

    #[test]
    fn grouped_inserts_thousands_separators() {
        assert_eq!(grouped(0), "0");
        assert_eq!(grouped(999), "999");
        assert_eq!(grouped(1_234_567), "1,234,567");
    }
}
