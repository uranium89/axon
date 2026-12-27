//! Bounded portable regex search and capture replacement planning. Call on a
//! snapshot worker, not a render thread. Literal search remains streaming.
use crate::{CancelToken, Edit, SearchMatch, SearchOptions};
use axon_buffer::TextBuffer;
use regex::{Captures, Regex, RegexBuilder};

pub const MAX_REGEX_INPUT_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_REGEX_PATTERN_BYTES: usize = 4096;
pub const MAX_REGEX_MATCHES: usize = 1000;
pub const MAX_REGEX_RESULT_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegexSearchError {
    EmptyQuery,
    InvalidPattern,
    Limit,
    Cancelled,
    ZeroWidth,
    Boundary,
    InvalidReplacement,
}

fn cancelled(token: Option<&CancelToken>) -> Result<(), RegexSearchError> {
    if token.is_some_and(CancelToken::is_cancelled) {
        Err(RegexSearchError::Cancelled)
    } else {
        Ok(())
    }
}
fn prepare(
    buffer: &TextBuffer,
    pattern: &str,
    options: SearchOptions,
    token: Option<&CancelToken>,
) -> Result<(Regex, String, usize), RegexSearchError> {
    cancelled(token)?;
    if pattern.is_empty() {
        return Err(RegexSearchError::EmptyQuery);
    }
    let cap = options.max_matches.unwrap_or(MAX_REGEX_MATCHES + 1);
    if buffer.len_bytes() > MAX_REGEX_INPUT_BYTES
        || pattern.len() > MAX_REGEX_PATTERN_BYTES
        || cap > MAX_REGEX_MATCHES + 1
    {
        return Err(RegexSearchError::Limit);
    }
    let regex = RegexBuilder::new(pattern)
        .case_insensitive(!options.case_sensitive)
        .size_limit(1024 * 1024)
        .dfa_size_limit(1024 * 1024)
        .build()
        .map_err(|_| RegexSearchError::InvalidPattern)?;
    cancelled(token)?;
    let text = buffer.to_string();
    cancelled(token)?;
    Ok((regex, text, cap))
}
fn range(buffer: &TextBuffer, start: usize, end: usize) -> Result<(), RegexSearchError> {
    if start == end {
        return Err(RegexSearchError::ZeroWidth);
    }
    buffer
        .validate_range(&(start..end))
        .map_err(|_| RegexSearchError::Boundary)
}
fn budget(total: &mut usize, n: usize) -> Result<(), RegexSearchError> {
    if n > MAX_REGEX_RESULT_BYTES.saturating_sub(*total) {
        return Err(RegexSearchError::Limit);
    }
    *total += n;
    Ok(())
}
/// Return bounded non-overlapping positive-width matches. A caller-specified
/// cap is a preview/pagination limit, not permission to silently replace a
/// subset. With no cap, >1000 hits fail closed rather than silently truncate.
/// Cancellation is cooperative between bounded regex engine calls.
pub fn find_regex_matches(
    buffer: &TextBuffer,
    pattern: &str,
    options: SearchOptions,
    token: Option<&CancelToken>,
) -> Result<Vec<SearchMatch>, RegexSearchError> {
    let (regex, text, cap) = prepare(buffer, pattern, options, token)?;
    if cap == 0 {
        return Ok(Vec::new());
    }
    let mut found = Vec::new();
    let mut total = 0;
    for m in regex.find_iter(&text) {
        cancelled(token)?;
        range(buffer, m.start(), m.end())?;
        budget(&mut total, m.len())?;
        found.push(SearchMatch {
            range: m.start()..m.end(),
            matched: m.as_str().into(),
        });
        if found.len() == cap {
            break;
        }
    }
    cancelled(token)?;
    if options.max_matches.is_none() && found.len() > MAX_REGEX_MATCHES {
        return Err(RegexSearchError::Limit);
    }
    Ok(found)
}

enum Piece<'a> {
    Literal(&'a str),
    Dollar,
    Capture(usize),
}
fn template<'a>(regex: &Regex, replacement: &'a str) -> Result<Vec<Piece<'a>>, RegexSearchError> {
    if replacement.len() > MAX_REGEX_PATTERN_BYTES || replacement.contains('\0') {
        return Err(RegexSearchError::InvalidReplacement);
    }
    let mut pieces = Vec::new();
    let bytes = replacement.as_bytes();
    let mut at = 0;
    while at < bytes.len() {
        let start = at;
        while at < bytes.len() && bytes[at] != b'$' {
            at += 1;
        }
        if at > start {
            pieces.push(Piece::Literal(&replacement[start..at]));
        }
        if at == bytes.len() {
            break;
        }
        at += 1;
        if bytes.get(at) == Some(&b'$') {
            at += 1;
            pieces.push(Piece::Dollar);
            continue;
        }
        let name = if bytes.get(at) == Some(&b'{') {
            at += 1;
            let begin = at;
            while at < bytes.len() && bytes[at] != b'}' {
                at += 1;
            }
            if at == bytes.len() || at == begin {
                return Err(RegexSearchError::InvalidReplacement);
            }
            let name = &replacement[begin..at];
            at += 1;
            name
        } else {
            let begin = at;
            while at < bytes.len() && (bytes[at].is_ascii_alphanumeric() || bytes[at] == b'_') {
                at += 1;
            }
            if at == begin {
                return Err(RegexSearchError::InvalidReplacement);
            }
            &replacement[begin..at]
        };
        let group = if name.bytes().all(|b| b.is_ascii_digit()) {
            name.parse::<usize>()
                .ok()
                .filter(|n| *n < regex.captures_len())
        } else {
            regex.capture_names().position(|n| n == Some(name))
        }
        .ok_or(RegexSearchError::InvalidReplacement)?;
        pieces.push(Piece::Capture(group));
    }
    Ok(pieces)
}
fn expand(
    pieces: &[Piece<'_>],
    captures: &Captures<'_>,
    total: &mut usize,
) -> Result<String, RegexSearchError> {
    let mut out = String::new();
    for piece in pieces {
        let text = match piece {
            Piece::Literal(text) => *text,
            Piece::Dollar => "$",
            Piece::Capture(index) => captures.get(*index).map(|m| m.as_str()).unwrap_or(""),
        };
        budget(total, text.len())?;
        out.push_str(text);
    }
    Ok(out)
}
/// Plan exact capture expansions without mutation. Missing optional groups
/// expand to empty; unknown/malformed group references are rejected.
pub fn plan_regex_replace_all(
    buffer: &TextBuffer,
    pattern: &str,
    replacement: &str,
    options: SearchOptions,
    token: Option<&CancelToken>,
) -> Result<Vec<Edit>, RegexSearchError> {
    let (regex, text, cap) = prepare(buffer, pattern, options, token)?;
    let pieces = template(&regex, replacement)?;
    if cap == 0 {
        return Ok(Vec::new());
    }
    let mut edits = Vec::new();
    let mut total = 0;
    for caps in regex.captures_iter(&text) {
        cancelled(token)?;
        let m = caps.get(0).ok_or(RegexSearchError::InvalidPattern)?;
        range(buffer, m.start(), m.end())?;
        budget(&mut total, m.len())?;
        let out = expand(&pieces, &caps, &mut total)?;
        edits.push(Edit::new(m.start()..m.end(), out));
        if edits.len() == cap {
            break;
        }
    }
    cancelled(token)?;
    if options.max_matches.is_none() && edits.len() > MAX_REGEX_MATCHES {
        return Err(RegexSearchError::Limit);
    }
    Ok(edits)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn capture_expansion_exact_ranges_and_optional_groups() {
        let buf = TextBuffer::from("界 alpha-12\r\nbeta-34 🦀\r\n");
        let opts = SearchOptions::default();
        let pattern = r"(?P<word>[a-z]+)-(\d+)";
        let found = find_regex_matches(&buf, pattern, opts, None).unwrap();
        assert_eq!(
            found.iter().map(|m| m.matched.as_str()).collect::<Vec<_>>(),
            ["alpha-12", "beta-34"]
        );
        let edits = plan_regex_replace_all(&buf, pattern, "$2:${word} $$ $0", opts, None).unwrap();
        assert_eq!(edits[0].replacement, "12:alpha $ alpha-12");
        assert_eq!(edits[0].range(), found[0].range);
        assert_eq!(edits[1].replacement, "34:beta $ beta-34");
        let opts = SearchOptions {
            case_sensitive: false,
            ..opts
        };
        assert_eq!(
            find_regex_matches(&TextBuffer::from("É é"), "é", opts, None)
                .unwrap()
                .len(),
            2
        );
        let edits =
            plan_regex_replace_all(&TextBuffer::from("x xy"), "x(y)?", "[$1]", opts, None).unwrap();
        assert_eq!(edits[0].replacement, "[]");
        assert_eq!(edits[1].replacement, "[y]");
    }
    #[test]
    fn invalid_zero_width_crlf_capture_and_limits_fail_closed() {
        let buf = TextBuffer::from("a\r\nb");
        for (p, e) in [
            ("[", RegexSearchError::InvalidPattern),
            ("^", RegexSearchError::ZeroWidth),
            ("\\n", RegexSearchError::Boundary),
        ] {
            assert_eq!(
                find_regex_matches(&buf, p, SearchOptions::default(), None),
                Err(e)
            );
        }
        for r in ["$2", "$", "${", "${missing}", "x\0"] {
            assert_eq!(
                plan_regex_replace_all(&buf, "(a)", r, SearchOptions::default(), None),
                Err(RegexSearchError::InvalidReplacement)
            );
        }
        let token = CancelToken::new();
        token.cancel();
        assert_eq!(
            find_regex_matches(&buf, "a", SearchOptions::default(), Some(&token)),
            Err(RegexSearchError::Cancelled)
        );
        assert_eq!(
            find_regex_matches(
                &buf,
                &"a".repeat(MAX_REGEX_PATTERN_BYTES + 1),
                SearchOptions::default(),
                None
            ),
            Err(RegexSearchError::Limit)
        );
        let big = TextBuffer::from("a".repeat(MAX_REGEX_RESULT_BYTES + 1).as_str());
        assert_eq!(
            find_regex_matches(&big, "a+", SearchOptions::default(), None),
            Err(RegexSearchError::Limit)
        );
        let expanded = TextBuffer::from("a".repeat(MAX_REGEX_RESULT_BYTES / 2).as_str());
        assert_eq!(
            plan_regex_replace_all(&expanded, "(a+)", "$1$1", SearchOptions::default(), None),
            Err(RegexSearchError::Limit)
        );
        let huge = TextBuffer::from("a".repeat(MAX_REGEX_INPUT_BYTES + 1).as_str());
        assert_eq!(
            find_regex_matches(&huge, "a", SearchOptions::default(), None),
            Err(RegexSearchError::Limit)
        );
        let many = TextBuffer::from("a".repeat(MAX_REGEX_MATCHES + 1).as_str());
        assert_eq!(
            find_regex_matches(&many, "a", SearchOptions::default(), None),
            Err(RegexSearchError::Limit)
        );
        assert_eq!(
            find_regex_matches(
                &many,
                "a",
                SearchOptions {
                    max_matches: Some(2),
                    ..SearchOptions::default()
                },
                None
            )
            .unwrap()
            .len(),
            2
        );
    }
}
