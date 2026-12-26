//! Portable, bounded, cancellable literal search and single-transaction replace-all.

use crate::document::{ChangeSet, Document, Edit, EditError, Origin, Revision, Transaction};
use axon_buffer::TextBuffer;
use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// Cooperative cancellation handle shared between callers and search/replace scans.
#[derive(Debug, Clone, Default)]
pub struct CancelToken {
    cancelled: Arc<AtomicBool>,
}

impl CancelToken {
    /// Create a new uncancelled token.
    pub fn new() -> Self {
        Self::default()
    }

    /// Signal cancellation to any in-flight search or replace operation.
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }

    /// Return `true` if cancellation has been requested.
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }
}

/// Options controlling literal search behavior and bounds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SearchOptions {
    /// When `false`, **ASCII letters only** are matched case-insensitively.
    pub case_sensitive: bool,
    /// Optional cap on the number of matches returned.
    pub max_matches: Option<usize>,
}

impl Default for SearchOptions {
    fn default() -> Self {
        Self {
            case_sensitive: true,
            max_matches: None,
        }
    }
}

/// A single non-overlapping literal match expressed in UTF-8 byte coordinates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchMatch {
    pub range: Range<usize>,
    pub matched: String,
}

/// Errors returned when searching or planning replacements.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchError {
    EmptyQuery,
    Cancelled,
}

/// Errors returned when applying a cancellable replace-all transaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplaceAllError {
    Search(SearchError),
    Edit(EditError),
}

impl From<SearchError> for ReplaceAllError {
    fn from(err: SearchError) -> Self {
        Self::Search(err)
    }
}

impl From<EditError> for ReplaceAllError {
    fn from(err: EditError) -> Self {
        Self::Edit(err)
    }
}

/// Find non-overlapping literal occurrences of `query` in `buffer` using
/// bounded streaming over Ropey chunks (no full-buffer `String` allocation).
///
/// Working memory is bounded to roughly one Ropey chunk plus `query.len() + 1`
/// overlap bytes (plus the returned match vector). Honors `options.max_matches`
/// and checks `cancel` cooperatively at entry, every 1024 iterations, and
/// before returning (including short scans and `max_matches` early exits).
/// Matches never split UTF-8 scalars or existing CRLF pairs, including across
/// chunk boundaries; ranges are half-open UTF-8 byte offsets.
///
/// Limitations:
/// - `case_sensitive: false` performs **ASCII-only** case folding.
pub fn find_matches(
    buffer: &TextBuffer,
    query: &str,
    options: SearchOptions,
    cancel: Option<&CancelToken>,
) -> Result<Vec<SearchMatch>, SearchError> {
    if query.is_empty() {
        return Err(SearchError::EmptyQuery);
    }
    if cancel.is_some_and(CancelToken::is_cancelled) {
        return Err(SearchError::Cancelled);
    }
    if options.max_matches == Some(0) {
        return Ok(Vec::new());
    }

    let needle = query.as_bytes();
    let needle_len = needle.len();
    if needle_len > buffer.len_bytes() {
        return Ok(Vec::new());
    }

    let mut matches = Vec::new();
    let mut window: Vec<u8> = Vec::with_capacity(needle_len.saturating_add(1024));
    let mut window_base: usize = 0;
    let mut prev_byte: Option<u8> = None;
    let mut next_min_abs: usize = 0;
    let mut steps: usize = 0;
    let mut hit_cap = false;

    let mut chunks = buffer.rope().chunks().peekable();
    while let Some(chunk) = chunks.next() {
        if cancel.is_some_and(CancelToken::is_cancelled) {
            return Err(SearchError::Cancelled);
        }
        let has_more = chunks.peek().is_some();
        window.extend_from_slice(chunk.as_bytes());

        // When more chunks follow, defer any candidate whose end sits at the
        // very end of `window` so we can inspect the following byte for `\n`
        // (preserving CRLF boundary integrity across chunk edges).
        let max_rel_start = if has_more {
            if window.len() <= needle_len {
                continue;
            }
            window.len() - needle_len - 1
        } else {
            if window.len() < needle_len {
                break;
            }
            window.len() - needle_len
        };

        let mut rel = next_min_abs.saturating_sub(window_base);
        while rel <= max_rel_start {
            steps += 1;
            if steps % 1024 == 0 && cancel.is_some_and(CancelToken::is_cancelled) {
                return Err(SearchError::Cancelled);
            }

            let rel_end = rel + needle_len;
            if is_utf8_boundary(&window, rel)
                && is_utf8_boundary(&window, rel_end)
                && bytes_match(&window[rel..rel_end], needle, options.case_sensitive)
                && !is_inside_crlf_window(&window, prev_byte, rel)
                && !is_inside_crlf_window(&window, prev_byte, rel_end)
            {
                if let Ok(matched) = std::str::from_utf8(&window[rel..rel_end]) {
                    let abs_start = window_base + rel;
                    let abs_end = window_base + rel_end;
                    matches.push(SearchMatch {
                        range: abs_start..abs_end,
                        matched: matched.to_owned(),
                    });
                    if let Some(max) = options.max_matches {
                        if matches.len() >= max {
                            hit_cap = true;
                            break;
                        }
                    }
                    next_min_abs = abs_end;
                    rel = rel_end;
                    continue;
                }
            }
            rel += 1;
        }

        if hit_cap {
            break;
        }

        // Advance the sliding window, retaining only enough tail bytes to match
        // cross-chunk needles and detect cross-chunk CRLF pairs.
        let keep_from = if has_more {
            let resume = next_min_abs.saturating_sub(window_base);
            let min_keep = (max_rel_start + 1).max(resume);
            min_keep.min(window.len())
        } else {
            window.len()
        };

        if keep_from > 0 {
            prev_byte = Some(window[keep_from - 1]);
            window.drain(0..keep_from);
            window_base += keep_from;
        }
    }

    if cancel.is_some_and(CancelToken::is_cancelled) {
        return Err(SearchError::Cancelled);
    }

    Ok(matches)
}

/// Preview non-overlapping replacement edits for all matching occurrences without
/// mutating the document.
pub fn plan_replace_all(
    buffer: &TextBuffer,
    query: &str,
    replacement: &str,
    options: SearchOptions,
    cancel: Option<&CancelToken>,
) -> Result<Vec<Edit>, SearchError> {
    let matches = find_matches(buffer, query, options, cancel)?;
    Ok(matches
        .into_iter()
        .map(|m| Edit::new(m.range, replacement))
        .collect())
}

/// Apply all matching literal replacements as a single revision-checked
/// transaction and single undo group.
///
/// Returns `Ok(None)` when no matches exist (leaving the document revision
/// unchanged). On cancellation or stale revision, the document is untouched.
pub fn replace_all_in_document(
    doc: &mut Document,
    expected: Revision,
    query: &str,
    replacement: &str,
    options: SearchOptions,
    cancel: Option<&CancelToken>,
) -> Result<Option<ChangeSet>, ReplaceAllError> {
    if expected != doc.revision() {
        return Err(ReplaceAllError::Edit(EditError::Stale));
    }
    let edits = plan_replace_all(doc.buffer(), query, replacement, options, cancel)?;
    if cancel.is_some_and(CancelToken::is_cancelled) {
        return Err(ReplaceAllError::Search(SearchError::Cancelled));
    }
    if edits.is_empty() {
        return Ok(None);
    }
    let group = doc.next_undo_group();
    let cs = doc.apply(Transaction {
        document: doc.id(),
        expected_revision: expected,
        edits,
        origin: Origin::User,
        undo_group: group,
    })?;
    Ok(Some(cs))
}

fn bytes_match(candidate: &[u8], needle: &[u8], case_sensitive: bool) -> bool {
    if case_sensitive {
        candidate == needle
    } else {
        candidate.len() == needle.len()
            && candidate
                .iter()
                .zip(needle.iter())
                .all(|(a, b)| a.eq_ignore_ascii_case(b))
    }
}

/// In valid UTF-8, a byte index is a scalar boundary iff it is at the end or
/// not a continuation byte (`10xxxxxx`).
fn is_utf8_boundary(bytes: &[u8], idx: usize) -> bool {
    idx == bytes.len() || (bytes[idx] & 0xc0) != 0x80
}

fn is_inside_crlf_window(window: &[u8], prev_byte: Option<u8>, rel_offset: usize) -> bool {
    if rel_offset >= window.len() {
        return false;
    }
    let before = if rel_offset > 0 {
        Some(window[rel_offset - 1])
    } else {
        prev_byte
    };
    before == Some(b'\r') && window[rel_offset] == b'\n'
}
