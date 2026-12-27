//! Portable headless editor core backed by `axon_buffer::TextBuffer`.
//!
//! No OS, process, network, UI, or native runtime dependencies; compiles to
//! `wasm32-unknown-unknown`.

mod clipboard;
mod document;
mod editor;
mod persistence;
mod regex_search;
mod review_coverage;
mod search;
mod selection;
mod workspace;

pub use axon_buffer::{
    LineCol, LineEnding, PositionEncoding, PositionError, RangeError, TextBuffer,
};
pub use clipboard::{ClipboardError, LocalClipboard, MAX_LOCAL_CLIPBOARD_BYTES};
pub use document::{
    Change, ChangeSet, Document, DocumentId, Edit, EditError, HistoryLimits, HistoryStats, Origin,
    Revision, Transaction, UndoGroupId, ViewId,
};
pub use editor::{
    user_transaction, AgentBatchError, AgentEditBatch, Command, Editor, EditorError, ViewSnapshot,
    ViewState, DEFAULT_TAB_WIDTH, MAX_AGENT_BATCH_DOCUMENTS,
};
pub use persistence::{
    checkpoint_recovery, clear_recovery, open_from_fs, reload_from_fs, restore_recovery,
    save_to_fs, BaseVersion, PersistenceError, ReloadOutcome, SavedState,
};
pub use regex_search::{
    find_regex_matches, plan_regex_replace_all, RegexSearchError, MAX_REGEX_INPUT_BYTES,
};
pub use review_coverage::ReviewCoverage;
pub use search::{
    find_matches, plan_replace_all, replace_all_in_document, CancelToken, ReplaceAllError,
    SearchError, SearchMatch, SearchOptions,
};
pub use selection::{byte_to_utf16_position, move_offset, Movement, Selection, SelectionSet};
pub use workspace::{
    CloseTab, CompletedWorkspaceSave, PaneState, PreparedWorkspaceSave, TabInfo, WorkspaceEditor,
    WorkspaceError, MAX_WORKSPACE_FILE_BYTES, MAX_WORKSPACE_TABS,
};

#[cfg(test)]
mod tests {
    use super::*;
    use std::ops::Range;

    #[test]
    fn rejected_edits_are_atomic() {
        use RangeError::*;
        let original = "🦀\r\n";
        let mut doc = Document::new(original.into());
        let rev = doc.snapshot().0;
        for (range, error) in [
            (0..2, InsideScalar),
            (5..6, InsideCrlf),
            (0..usize::MAX, OutOfBounds),
            (Range { start: 4, end: 0 }, Reversed),
        ] {
            assert_eq!(
                doc.replace(rev, range, ""),
                Err(EditError::InvalidRange(error))
            );
            assert_eq!(doc.snapshot().0, rev);
            assert!(doc.snapshot().1 == original);
        }
        doc.set_revision_for_test(Revision(u64::MAX));
        assert_eq!(
            doc.replace(doc.revision(), 0..0, "x"),
            Err(EditError::RevisionExhausted)
        );
        assert_eq!(doc.snapshot().0, Revision(u64::MAX));
        assert!(doc.snapshot().1 == original);
    }

    #[test]
    fn insert_replace_delete_and_reject_stale() {
        let mut doc = Document::new("\u{feff}界\r\n".into());
        let initial = doc.snapshot().0;
        let one = doc.replace(initial, 8..8, "e\u{301}").unwrap();
        let two = doc.replace(one, 3..6, "🦀").unwrap();
        assert_eq!(doc.replace(one, 0..3, ""), Err(EditError::Stale));
        assert_eq!(doc.snapshot().0, Revision(2));
        assert!(doc.snapshot().1 == "\u{feff}🦀\r\ne\u{301}");
        doc.replace(two, 9..12, "").unwrap();
        assert_eq!(doc.snapshot().0, Revision(3));
        assert!(doc.snapshot().1 == "\u{feff}🦀\r\n");
    }
}
