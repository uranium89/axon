//! Portable, cancellable literal search and single-transaction replace-all.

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

/// Find non-overlapping literal occurrences of `query` in `buffer`.
///
/// Honors `options.max_matches` and checks `cancel` cooperatively at entry,
/// every 1024 iterations, and before returning (including short scans and
/// `max_matches` early exits). Matches never split UTF-8 scalars or existing
/// CRLF pairs; ranges are half-open UTF-8 byte offsets.
///
/// Limitations:
/// - `case_sensitive: false` performs **ASCII-only** case folding.
/// - Currently materializes `buffer.to_string()`; bounded chunked scanning for
///   100 MiB fixtures is tracked as a follow-up under #12 (E10).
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

    let text = buffer.to_string();
    let haystack = text.as_bytes();
    let needle = query.as_bytes();
    if needle.len() > haystack.len() {
        return Ok(Vec::new());
    }

    let mut matches = Vec::new();
    let mut pos = 0usize;
    let mut steps = 0usize;
    let limit = haystack.len() - needle.len();

    while pos <= limit {
        steps += 1;
        if steps % 1024 == 0 && cancel.is_some_and(CancelToken::is_cancelled) {
            return Err(SearchError::Cancelled);
        }

        if text.is_char_boundary(pos)
            && text.is_char_boundary(pos + needle.len())
            && bytes_match(
                &haystack[pos..pos + needle.len()],
                needle,
                options.case_sensitive,
            )
        {
            let end = pos + needle.len();
            // Skip any match whose edge splits an existing CRLF pair.
            if !is_inside_crlf(haystack, pos) && !is_inside_crlf(haystack, end) {
                matches.push(SearchMatch {
                    range: pos..end,
                    matched: text[pos..end].to_owned(),
                });
                if let Some(max) = options.max_matches {
                    if matches.len() >= max {
                        break;
                    }
                }
                pos = end;
                continue;
            }
        }
        pos += 1;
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

fn is_inside_crlf(bytes: &[u8], offset: usize) -> bool {
    offset > 0 && offset < bytes.len() && bytes[offset - 1] == b'\r' && bytes[offset] == b'\n'
}
