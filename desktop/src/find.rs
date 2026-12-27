//! Bounded search of an immutable rope snapshot. No document edits or UI state.
use axon_core::{find_matches, CancelToken, SearchError, SearchOptions, TextBuffer};
use std::ops::Range;
pub const MAX_QUERY_BYTES: usize = 256;
pub const MAX_MATCHES: usize = 4096;

#[derive(Debug)]
pub struct FindResult {
    pub ranges: Vec<Range<usize>>,
    pub capped: bool,
}
pub fn scan(
    buffer: &TextBuffer,
    query: &str,
    cancel: &CancelToken,
) -> Result<FindResult, SearchError> {
    // The caller bounds the query before scheduling; fail closed in this
    // worker too, rather than allowing an unbounded match allocation.
    if query.is_empty() || query.len() > MAX_QUERY_BYTES {
        return Err(SearchError::EmptyQuery);
    }
    let matches = find_matches(
        buffer,
        query,
        SearchOptions {
            case_sensitive: true,
            max_matches: Some(MAX_MATCHES + 1),
        },
        Some(cancel),
    )?;
    let capped = matches.len() > MAX_MATCHES;
    let ranges = matches
        .into_iter()
        .take(MAX_MATCHES)
        .filter_map(|m| {
            (buffer.is_grapheme_boundary(m.range.start) && buffer.is_grapheme_boundary(m.range.end))
                .then_some(m.range)
        })
        .collect();
    if cancel.is_cancelled() {
        return Err(SearchError::Cancelled);
    }
    Ok(FindResult { ranges, capped })
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unicode_literal_exact_and_limit_and_cancel() {
        let token = CancelToken::new();
        let buf = TextBuffer::new("界🦀\r\n界🦀\r\ne\u{301}".into());
        let r = scan(&buf, "界🦀", &token).unwrap();
        assert_eq!(r.ranges, vec![0..7, 9..16]);
        assert!(!r.capped);
        assert!(scan(&buf, "\r", &token).unwrap().ranges.is_empty());
        assert!(scan(&buf, "e", &token).unwrap().ranges.is_empty());
        let many = TextBuffer::new("a".repeat(MAX_MATCHES + 10));
        let r = scan(&many, "a", &token).unwrap();
        assert!(r.capped);
        assert_eq!(r.ranges.len(), MAX_MATCHES);
        token.cancel();
        assert!(matches!(
            scan(&buf, "界", &token),
            Err(SearchError::Cancelled)
        ));
        assert!(scan(&buf, &"x".repeat(MAX_QUERY_BYTES + 1), &CancelToken::new()).is_err());
    }
}
