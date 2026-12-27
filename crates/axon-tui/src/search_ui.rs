//! Cancellable search and single-transaction replace-all UI state (issue #9).

use axon_core::{
    find_matches, find_regex_matches, plan_regex_replace_all, plan_replace_all, user_transaction,
    CancelToken, DocumentId, Edit, EditError, Editor, EditorError, RegexSearchError,
    ReplaceAllError, Revision, SearchError, SearchMatch, SearchOptions, TextBuffer, UndoGroupId,
};

/// Default match cap for interactive search scans.
pub const DEFAULT_MAX_SEARCH_MATCHES: usize = 500;

/// Safe upper bound for interactive replace-all plans (no silent partial replace).
pub const DEFAULT_MAX_REPLACE_MATCHES: usize = 500;

/// Replacing at least this many matches requires explicit user confirmation.
pub const REPLACE_CONFIRM_THRESHOLD: usize = 5;

/// Observable status of the latest search scan.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum SearchStatus {
    #[default]
    Idle,
    Searching,
    EmptyQuery,
    Matches {
        count: usize,
        capped: bool,
    },
    NoMatches,
    Cancelled,
    Error(String),
}

/// Immutable, bounded replace-all plan computed off the event loop and frozen
/// against the exact document, revision, query, and replacement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrozenReplacePlan {
    pub doc_id: DocumentId,
    pub expected_revision: Revision,
    pub query: String,
    pub replacement: String,
    pub case_sensitive: bool,
    pub regex: bool,
    pub examples: Vec<(String, String)>,
    pub edits: Vec<Edit>,
}

impl FrozenReplacePlan {
    pub fn count(&self) -> usize {
        self.edits.len()
    }
}

/// Interactive search & replace state linked to a specific document [`Revision`].
#[derive(Debug, Clone, Default)]
pub struct SearchState {
    pub query: String,
    pub replacement: String,
    pub case_sensitive: bool,
    pub regex: bool,
    pub matches: Vec<SearchMatch>,
    pub selected: usize,
    pub scanned_revision: Option<Revision>,
    pub status: SearchStatus,
}

impl SearchState {
    pub fn new() -> Self {
        Self {
            case_sensitive: true,
            ..Self::default()
        }
    }

    /// Execute a bounded, cancellable literal search over `buffer`.
    ///
    /// Note: `case_sensitive: false` is ASCII-only in `axon_core::search`.
    pub fn run_on_buffer(
        &mut self,
        buffer: &TextBuffer,
        revision: Revision,
        max_matches: usize,
        cancel: &CancelToken,
    ) {
        self.scanned_revision = Some(revision);
        if self.query.is_empty() {
            self.matches.clear();
            self.selected = 0;
            self.status = SearchStatus::EmptyQuery;
            return;
        }
        let probe_cap = max_matches.saturating_add(1);
        let opts = SearchOptions {
            case_sensitive: self.case_sensitive,
            max_matches: Some(probe_cap),
        };
        let result = if self.regex {
            find_regex_matches(buffer, &self.query, opts, Some(cancel)).map_err(|e| match e {
                RegexSearchError::EmptyQuery => SearchStatus::EmptyQuery,
                RegexSearchError::Cancelled => SearchStatus::Cancelled,
                other => SearchStatus::Error(regex_error(other).into()),
            })
        } else {
            find_matches(buffer, &self.query, opts, Some(cancel)).map_err(|e| match e {
                SearchError::EmptyQuery => SearchStatus::EmptyQuery,
                SearchError::Cancelled => SearchStatus::Cancelled,
            })
        };
        match result {
            Ok(mut found) => {
                let capped = found.len() > max_matches;
                if capped {
                    found.truncate(max_matches);
                }
                if found.is_empty() {
                    self.matches.clear();
                    self.selected = 0;
                    self.status = SearchStatus::NoMatches;
                } else {
                    self.selected = self.selected.min(found.len() - 1);
                    let count = found.len();
                    self.matches = found;
                    self.status = SearchStatus::Matches { count, capped };
                }
            }
            Err(status) => {
                self.matches.clear();
                self.selected = 0;
                self.status = status;
            }
        }
    }

    /// Return `true` when replacing the current match set should confirm first.
    pub fn needs_bulk_confirm(&self) -> Option<usize> {
        match self.status {
            SearchStatus::Matches { count, .. } if count >= REPLACE_CONFIRM_THRESHOLD => {
                Some(count)
            }
            _ => None,
        }
    }
}

fn regex_error(error: RegexSearchError) -> &'static str {
    match error {
        RegexSearchError::EmptyQuery => "Regex: empty query",
        RegexSearchError::InvalidPattern => "Regex: invalid or unsupported pattern",
        RegexSearchError::Limit => {
            "Regex limit exceeded (8 MiB document, 4096-byte pattern/template, 1 MiB results)"
        }
        RegexSearchError::Cancelled => "Regex cancelled",
        RegexSearchError::ZeroWidth => {
            "Regex: zero-width matches unsupported; use a consuming pattern"
        }
        RegexSearchError::Boundary => "Regex: match splits CRLF or UTF-8; narrow pattern",
        RegexSearchError::InvalidReplacement => {
            "Regex: invalid capture reference or template (use $1, ${name}, $$)"
        }
    }
}
fn preview_text(text: &str) -> String {
    let mut chars = text.chars();
    let sample: String = chars.by_ref().take(25).collect();
    let quoted = format!("{sample:?}");
    if chars.next().is_some() {
        format!("{quoted}… ({} bytes)", text.len())
    } else {
        quoted
    }
}

/// Build a bounded, cancellable [`FrozenReplacePlan`] off the event loop.
///
/// Refuses explicitly when matches exceed `max_matches` instead of silently
/// performing a partial replacement.
#[allow(clippy::too_many_arguments)]
pub fn plan_replace_bounded(
    doc_id: DocumentId,
    buffer: &TextBuffer,
    expected_revision: Revision,
    query: &str,
    replacement: &str,
    case_sensitive: bool,
    max_matches: usize,
    cancel: &CancelToken,
) -> Result<FrozenReplacePlan, String> {
    plan_replace_mode(
        doc_id,
        buffer,
        expected_revision,
        query,
        replacement,
        case_sensitive,
        false,
        max_matches,
        cancel,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn plan_replace_mode(
    doc_id: DocumentId,
    buffer: &TextBuffer,
    expected_revision: Revision,
    query: &str,
    replacement: &str,
    case_sensitive: bool,
    regex: bool,
    max_matches: usize,
    cancel: &CancelToken,
) -> Result<FrozenReplacePlan, String> {
    let probe_cap = max_matches.saturating_add(1);
    let options = SearchOptions {
        case_sensitive,
        max_matches: Some(probe_cap),
    };
    let edits = if regex {
        plan_regex_replace_all(buffer, query, replacement, options, Some(cancel))
            .map_err(|e| regex_error(e).to_owned())?
    } else {
        plan_replace_all(buffer, query, replacement, options, Some(cancel)).map_err(
            |e| match e {
                SearchError::EmptyQuery => "Replace: empty query".to_string(),
                SearchError::Cancelled => "Replace cancelled".to_string(),
            },
        )?
    };

    if edits.len() > max_matches {
        return Err(format!(
            "Replace refused: more than {max_matches} matches — narrow query (no edits made)"
        ));
    }

    let examples = if regex {
        edits
            .iter()
            .take(3)
            .map(|edit| {
                let before = buffer
                    .slice(&edit.range())
                    .map_err(|_| "Regex preview boundary changed".to_string())?
                    .to_string();
                Ok((preview_text(&before), preview_text(&edit.replacement)))
            })
            .collect::<Result<Vec<_>, String>>()?
    } else {
        Vec::new()
    };
    Ok(FrozenReplacePlan {
        doc_id,
        expected_revision,
        query: query.to_string(),
        replacement: replacement.to_string(),
        case_sensitive,
        regex,
        examples,
        edits,
    })
}

/// Apply a previously prepared [`FrozenReplacePlan`] as **one revision-checked
/// transaction** only if the authoritative document and revision still match.
pub fn apply_frozen_replace_plan(
    editor: &mut Editor,
    plan: &FrozenReplacePlan,
) -> Result<usize, ReplaceAllError> {
    let doc = editor
        .document(plan.doc_id)
        .map_err(|_| ReplaceAllError::Edit(EditError::Stale))?;
    if doc.revision() != plan.expected_revision {
        return Err(ReplaceAllError::Edit(EditError::Stale));
    }
    if plan.edits.is_empty() {
        return Ok(0);
    }
    let count = plan.edits.len();
    let undo_group = UndoGroupId(u64::MAX.wrapping_sub(plan.expected_revision.get()));
    let tx = user_transaction(
        plan.doc_id,
        plan.expected_revision,
        undo_group,
        plan.edits.clone(),
    );
    editor.apply(tx).map_err(|err| match err {
        EditorError::Edit(e) => ReplaceAllError::Edit(e),
        _ => ReplaceAllError::Edit(EditError::Stale),
    })?;
    Ok(count)
}

/// Execute replace-all as **one revision-checked transaction** (one undo group).
///
/// Enforces [`DEFAULT_MAX_REPLACE_MATCHES`] so callers cannot perform unbounded
/// replacements silently.
pub fn apply_replace_all_single_tx(
    editor: &mut Editor,
    doc_id: DocumentId,
    expected_revision: Revision,
    query: &str,
    replacement: &str,
    case_sensitive: bool,
    cancel: &CancelToken,
) -> Result<usize, ReplaceAllError> {
    let plan = {
        let doc = editor
            .document(doc_id)
            .map_err(|_| ReplaceAllError::Edit(EditError::Stale))?;
        let current_rev = doc.revision();
        if current_rev != expected_revision {
            return Err(ReplaceAllError::Edit(EditError::Stale));
        }
        let edits = plan_replace_all(
            doc.buffer(),
            query,
            replacement,
            SearchOptions {
                case_sensitive,
                max_matches: Some(DEFAULT_MAX_REPLACE_MATCHES.saturating_add(1)),
            },
            Some(cancel),
        )?;
        if edits.len() > DEFAULT_MAX_REPLACE_MATCHES {
            return Err(ReplaceAllError::Edit(EditError::InvalidRange(
                axon_buffer::RangeError::OutOfBounds,
            )));
        }
        FrozenReplacePlan {
            doc_id,
            expected_revision: current_rev,
            query: query.to_string(),
            replacement: replacement.to_string(),
            case_sensitive,
            regex: false,
            examples: Vec::new(),
            edits,
        }
    };
    apply_frozen_replace_plan(editor, &plan)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axon_core::{Command, HistoryLimits};

    #[test]
    fn search_distinguishes_empty_no_match_capped_and_cancelled() {
        let buf = TextBuffer::new("foo foo foo foo foo foo\n".to_string());
        let rev = Revision::new(0);
        let mut st = SearchState::new();

        st.run_on_buffer(&buf, rev, 10, &CancelToken::new());
        assert_eq!(st.status, SearchStatus::EmptyQuery);

        st.query = "zzz".to_string();
        st.run_on_buffer(&buf, rev, 10, &CancelToken::new());
        assert_eq!(st.status, SearchStatus::NoMatches);

        st.query = "foo".to_string();
        st.run_on_buffer(&buf, rev, 3, &CancelToken::new());
        assert_eq!(
            st.status,
            SearchStatus::Matches {
                count: 3,
                capped: true
            }
        );

        let cancel = CancelToken::new();
        cancel.cancel();
        st.run_on_buffer(&buf, rev, 10, &cancel);
        assert_eq!(st.status, SearchStatus::Cancelled);
        assert!(st.matches.is_empty());
    }

    #[test]
    fn bounded_replace_plan_refuses_above_limit_and_rejects_stale_or_cancelled() {
        let mut editor = Editor::new();
        let text = "a ".repeat(DEFAULT_MAX_REPLACE_MATCHES + 5);
        let doc = editor.open_document(text.clone(), HistoryLimits::default());
        let view = editor.open_view(doc).expect("view");
        let rev0 = editor.document(doc).expect("doc").revision();

        // > 500 matches refused explicitly rather than silently partial-replacing.
        let over = plan_replace_bounded(
            doc,
            editor.document(doc).expect("doc").buffer(),
            rev0,
            "a",
            "Z",
            true,
            DEFAULT_MAX_REPLACE_MATCHES,
            &CancelToken::new(),
        );
        assert!(
            over.is_err() && over.unwrap_err().contains("more than 500"),
            "expected explicit refusal above limit"
        );

        // Cancelled token aborts without producing a plan.
        let cancel = CancelToken::new();
        cancel.cancel();
        let cancelled = plan_replace_bounded(
            doc,
            editor.document(doc).expect("doc").buffer(),
            rev0,
            "a",
            "Z",
            true,
            DEFAULT_MAX_REPLACE_MATCHES,
            &cancel,
        );
        assert_eq!(cancelled, Err("Replace cancelled".to_string()));

        // Valid frozen plan fails closed if revision advances before apply.
        let small = editor.open_document("k k k\n".to_string(), HistoryLimits::default());
        let small_view = editor.open_view(small).expect("view");
        let srev0 = editor.document(small).expect("doc").revision();
        let plan = plan_replace_bounded(
            small,
            editor.document(small).expect("doc").buffer(),
            srev0,
            "k",
            "M",
            true,
            DEFAULT_MAX_REPLACE_MATCHES,
            &CancelToken::new(),
        )
        .expect("plan");
        editor
            .dispatch(small_view, Command::Insert("!".to_string()))
            .expect("edit");
        assert_eq!(
            apply_frozen_replace_plan(&mut editor, &plan),
            Err(ReplaceAllError::Edit(EditError::Stale))
        );
        assert_eq!(editor.document(small).expect("doc").text(), "!k k k\n");
        let _ = (view, text);
    }

    #[test]
    fn replace_all_is_one_atomic_undo_and_rejects_stale_revision() {
        let mut editor = Editor::new();
        let doc = editor.open_document("a b a b a\n".to_string(), HistoryLimits::default());
        let view = editor.open_view(doc).expect("view");
        let rev0 = editor.document(doc).expect("doc").revision();

        // Stale revision rejected without mutating buffer.
        editor
            .dispatch(view, Command::Insert("!".to_string()))
            .expect("edit");
        let stale = apply_replace_all_single_tx(
            &mut editor,
            doc,
            rev0,
            "a",
            "Z",
            true,
            &CancelToken::new(),
        );
        assert_eq!(stale, Err(ReplaceAllError::Edit(EditError::Stale)));

        // Current revision replaces all 3 occurrences in ONE undo step.
        let rev1 = editor.document(doc).expect("doc").revision();
        let count = apply_replace_all_single_tx(
            &mut editor,
            doc,
            rev1,
            "a",
            "Z",
            true,
            &CancelToken::new(),
        )
        .expect("replace");
        assert_eq!(count, 3);
        assert_eq!(editor.document(doc).expect("doc").text(), "!Z b Z b Z\n");

        // Single undo restores all 3 occurrences simultaneously.
        editor.dispatch(view, Command::Undo).expect("undo");
        assert_eq!(editor.document(doc).expect("doc").text(), "!a b a b a\n");
    }
}
