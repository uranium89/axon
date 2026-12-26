//! Cancellable search and single-transaction replace-all UI state (issue #9).

use axon_core::{
    find_matches, plan_replace_all, user_transaction, CancelToken, DocumentId, EditError, Editor,
    EditorError, ReplaceAllError, Revision, SearchError, SearchMatch, SearchOptions, TextBuffer,
};

/// Default match cap for interactive search scans.
pub const DEFAULT_MAX_SEARCH_MATCHES: usize = 500;

/// Replacing at least this many matches requires explicit user confirmation.
pub const REPLACE_CONFIRM_THRESHOLD: usize = 5;

/// Observable status of the latest search scan.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum SearchStatus {
    #[default]
    Idle,
    EmptyQuery,
    Matches {
        count: usize,
        capped: bool,
    },
    NoMatches,
    Cancelled,
    Error(String),
}

/// Interactive search & replace state linked to a specific document [`Revision`].
#[derive(Debug, Clone, Default)]
pub struct SearchState {
    pub query: String,
    pub replacement: String,
    pub case_sensitive: bool,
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
        match find_matches(buffer, &self.query, opts, Some(cancel)) {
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
            Err(SearchError::EmptyQuery) => {
                self.matches.clear();
                self.selected = 0;
                self.status = SearchStatus::EmptyQuery;
            }
            Err(SearchError::Cancelled) => {
                self.status = SearchStatus::Cancelled;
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

/// Execute replace-all as **one revision-checked transaction** (one undo group).
pub fn apply_replace_all_single_tx(
    editor: &mut Editor,
    doc_id: DocumentId,
    expected_revision: Revision,
    query: &str,
    replacement: &str,
    case_sensitive: bool,
    cancel: &CancelToken,
) -> Result<usize, ReplaceAllError> {
    let (current_rev, edits, undo_group) = {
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
                max_matches: None,
            },
            Some(cancel),
        )?;
        let undo_group = axon_core::UndoGroupId(u64::MAX.wrapping_sub(current_rev.get()));
        (current_rev, edits, undo_group)
    };

    if edits.is_empty() {
        return Ok(0);
    }
    let count = edits.len();
    let tx = user_transaction(doc_id, current_rev, undo_group, edits);
    editor.apply(tx).map_err(|err| match err {
        EditorError::Edit(e) => ReplaceAllError::Edit(e),
        _ => ReplaceAllError::Edit(EditError::Stale),
    })?;
    Ok(count)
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
