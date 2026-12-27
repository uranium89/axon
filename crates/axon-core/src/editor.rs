//! Headless multi-document editor controller, commands, and view snapshots.

use crate::document::{
    ChangeSet, Document, DocumentId, Edit, EditError, HistoryLimits, HistoryStats, Origin,
    Revision, Transaction, UndoGroupId, ViewId,
};
use crate::selection::{move_offset, Movement, Selection, SelectionSet};
use axon_buffer::LineEnding;
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;

/// Default tab stop width used when computing visual columns.
pub const DEFAULT_TAB_WIDTH: usize = 4;

/// High-level commands dispatched by any frontend (TUI, desktop, web).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Insert(String),
    DeleteBackward,
    DeleteForward,
    Move(Movement),
    SetSelection(Selection),
    SetSelections(SelectionSet),
    Undo,
    Redo,
}

/// Errors returned by [`Editor`] operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditorError {
    UnknownDocument,
    UnknownView,
    DocumentInUse,
    Edit(EditError),
}

/// Limit simultaneous cloned document histories in one in-memory agent batch.
pub const MAX_AGENT_BATCH_DOCUMENTS: usize = 8;

/// One already reviewed document's original-coordinate edits. This DTO
/// does not grant write permission; only trusted callers may create a batch.
pub struct AgentEditBatch {
    pub document: DocumentId,
    pub expected_revision: Revision,
    pub edits: Vec<Edit>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentBatchError {
    Empty,
    Limit,
    DuplicateDocument(DocumentId),
    Document {
        document: DocumentId,
        error: EditorError,
    },
}

impl From<EditError> for EditorError {
    fn from(err: EditError) -> Self {
        Self::Edit(err)
    }
}

/// Per-view state kept distinct from authoritative document content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewState {
    pub id: ViewId,
    pub document: DocumentId,
    pub selections: SelectionSet,
    pub preferred_col: Option<usize>,
    pub tab_width: usize,
}

/// Lightweight snapshot of visible lines and metadata for a frontend frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewSnapshot {
    pub view: ViewId,
    pub document: DocumentId,
    pub revision: Revision,
    pub line_range: Range<usize>,
    pub lines: Vec<String>,
    pub selections: SelectionSet,
    pub line_ending: LineEnding,
    pub has_bom: bool,
    pub history: HistoryStats,
}

#[derive(Debug, Clone)]
struct SelectionSnapshot {
    view: ViewId,
    before: SelectionSet,
    after: SelectionSet,
}

/// Headless deterministic editor owning documents and views.
#[derive(Debug, Default)]
pub struct Editor {
    documents: BTreeMap<DocumentId, Document>,
    views: BTreeMap<ViewId, ViewState>,
    undo_selections: BTreeMap<DocumentId, Vec<Option<SelectionSnapshot>>>,
    redo_selections: BTreeMap<DocumentId, Vec<Option<SelectionSnapshot>>>,
    next_doc_id: u64,
    next_view_id: u64,
}

impl Editor {
    /// Create an empty headless editor.
    pub fn new() -> Self {
        Self::default()
    }

    /// Open a new document and return its [`DocumentId`].
    pub fn open_document(&mut self, text: String, limits: HistoryLimits) -> DocumentId {
        let id = DocumentId(self.next_doc_id);
        self.next_doc_id = self.next_doc_id.wrapping_add(1);
        self.documents
            .insert(id, Document::with_id(id, text, limits));
        id
    }

    /// Create a view attached to an existing document.
    pub fn open_view(&mut self, document: DocumentId) -> Result<ViewId, EditorError> {
        if !self.documents.contains_key(&document) {
            return Err(EditorError::UnknownDocument);
        }
        let id = ViewId(self.next_view_id);
        self.next_view_id = self.next_view_id.wrapping_add(1);
        self.views.insert(
            id,
            ViewState {
                id,
                document,
                selections: SelectionSet::single_caret(0),
                preferred_col: None,
                tab_width: DEFAULT_TAB_WIDTH,
            },
        );
        Ok(id)
    }

    /// Close a single view, keeping the shared document and undo history.
    pub fn close_view(&mut self, view: ViewId) -> Result<(), EditorError> {
        self.views
            .remove(&view)
            .map(|_| ())
            .ok_or(EditorError::UnknownView)
    }

    /// Release a document and its history after every attached view is closed.
    /// The caller must separately resolve any unsaved-file confirmation.
    pub fn close_document(&mut self, document: DocumentId) -> Result<(), EditorError> {
        if !self.documents.contains_key(&document) {
            return Err(EditorError::UnknownDocument);
        }
        if self.views.values().any(|view| view.document == document) {
            return Err(EditorError::DocumentInUse);
        }
        self.documents.remove(&document);
        self.undo_selections.remove(&document);
        self.redo_selections.remove(&document);
        Ok(())
    }

    /// Borrow a document by ID.
    pub fn document(&self, id: DocumentId) -> Result<&Document, EditorError> {
        self.documents.get(&id).ok_or(EditorError::UnknownDocument)
    }

    /// Borrow a view state by ID.
    pub fn view(&self, id: ViewId) -> Result<&ViewState, EditorError> {
        self.views.get(&id).ok_or(EditorError::UnknownView)
    }

    /// Apply a raw revision-checked transaction and map all attached views' selections.
    pub fn apply(&mut self, tx: Transaction) -> Result<ChangeSet, EditorError> {
        let doc_id = tx.document;
        let doc = self
            .documents
            .get_mut(&doc_id)
            .ok_or(EditorError::UnknownDocument)?;
        let prev_stats = doc.history_stats();
        let changeset = doc.apply(tx)?;
        let stats = doc.history_stats();
        self.sync_selection_history_after_apply(doc_id, prev_stats, stats, None);
        self.map_views_for_steps(doc_id, std::slice::from_ref(&changeset.changes), None);
        Ok(changeset)
    }

    /// Apply a separately approved in-memory agent patch as an independent
    /// undoable group. This core API does not confer approval; trusted callers
    /// must enforce their review and authorization before calling it.
    /// No mutation or view mapping occurs if the staged change cannot be undone.
    pub fn apply_agent_edits_undoable(
        &mut self,
        document: DocumentId,
        expected: Revision,
        edits: Vec<Edit>,
    ) -> Result<ChangeSet, EditorError> {
        let doc = self
            .documents
            .get(&document)
            .ok_or(EditorError::UnknownDocument)?;
        let previous = doc.history_stats();
        let (staged, change) = doc.stage_agent_edits(expected, edits)?;
        let stats = staged.history_stats();
        self.documents.insert(document, staged);
        self.sync_selection_history_after_apply(document, previous, stats, None);
        self.map_views_for_steps(document, std::slice::from_ref(&change.changes), None);
        Ok(change)
    }

    /// Publish an approved in-memory multi-document agent batch only after
    /// every target has an independently staged, retained and verified inverse.
    /// All current revisions are checked under this exclusive editor borrow.
    /// Histories remain per-document; this is not workspace-wide undo or disk
    /// persistence. Approval is a trusted caller responsibility.
    pub fn apply_agent_batch_undoable(
        &mut self,
        batches: Vec<AgentEditBatch>,
    ) -> Result<Vec<ChangeSet>, AgentBatchError> {
        if batches.is_empty() {
            return Err(AgentBatchError::Empty);
        }
        if batches.len() > MAX_AGENT_BATCH_DOCUMENTS {
            return Err(AgentBatchError::Limit);
        }
        let mut ids = BTreeSet::new();
        for batch in &batches {
            if !ids.insert(batch.document) {
                return Err(AgentBatchError::DuplicateDocument(batch.document));
            }
        }

        // No document, history or view is mutated while staging any target.
        let mut prepared = Vec::with_capacity(batches.len());
        for batch in batches {
            let id = batch.document;
            let doc = self
                .document(id)
                .map_err(|error| AgentBatchError::Document {
                    document: id,
                    error,
                })?;
            let previous = doc.history_stats();
            let (staged, change) = doc
                .stage_agent_edits(batch.expected_revision, batch.edits)
                .map_err(|error| AgentBatchError::Document {
                    document: id,
                    error: error.into(),
                })?;
            prepared.push((id, previous, staged, change));
        }

        // All fallible validation completed. Swap prepared documents into the
        // authoritative editor, then update their selection history and views.
        let mut changes = Vec::with_capacity(prepared.len());
        for (id, previous, staged, change) in prepared {
            let stats = staged.history_stats();
            self.documents.insert(id, staged);
            self.sync_selection_history_after_apply(id, previous, stats, None);
            self.map_views_for_steps(id, std::slice::from_ref(&change.changes), None);
            changes.push(change);
        }
        Ok(changes)
    }

    /// One explicit user replacement with a revision-checked original range.
    /// Unlike setting a temporary selection and inserting, undo retains the
    /// user's actual prior selection and failure cannot change it.
    pub fn replace_user_range(
        &mut self,
        view_id: ViewId,
        expected_revision: Revision,
        range: std::ops::Range<usize>,
        text: String,
    ) -> Result<ChangeSet, EditorError> {
        let view = self.view(view_id)?.clone();
        let doc_id = view.document;
        let doc = self
            .documents
            .get_mut(&doc_id)
            .ok_or(EditorError::UnknownDocument)?;
        if doc.revision() != expected_revision {
            return Err(EditError::Stale.into());
        }
        doc.buffer()
            .validate_range(&range)
            .map_err(EditError::InvalidRange)?;
        let end = range
            .start
            .checked_add(text.len())
            .ok_or(EditError::InvalidRange(crate::RangeError::OutOfBounds))?;
        let prev_stats = doc.history_stats();
        let group = doc.next_undo_group();
        let cs = doc.apply(Transaction {
            document: doc_id,
            expected_revision,
            edits: vec![Edit::new(range, text)],
            origin: Origin::User,
            undo_group: group,
        })?;
        let stats = doc.history_stats();
        let caret = Selection::caret(end).clamp_to_buffer(doc.buffer());
        self.map_views_for_steps(doc_id, std::slice::from_ref(&cs.changes), None);
        let current = self.views.get_mut(&view_id).expect("attached view");
        current.selections = SelectionSet::normalized(vec![caret], 0);
        current.preferred_col = None;
        let after = current.selections.clone();
        self.sync_selection_history_after_apply(
            doc_id,
            prev_stats,
            stats,
            Some(SelectionSnapshot {
                view: view_id,
                before: view.selections,
                after,
            }),
        );
        Ok(cs)
    }

    /// Dispatch a high-level command targeting `view`.
    pub fn dispatch(
        &mut self,
        view_id: ViewId,
        command: Command,
    ) -> Result<Option<ChangeSet>, EditorError> {
        let view = self
            .views
            .get(&view_id)
            .ok_or(EditorError::UnknownView)?
            .clone();
        let doc_id = view.document;
        let doc = self
            .documents
            .get_mut(&doc_id)
            .ok_or(EditorError::UnknownDocument)?;

        match command {
            Command::SetSelection(sel) => {
                let clamped = sel.clamp_to_buffer(doc.buffer());
                if let Some(v) = self.views.get_mut(&view_id) {
                    v.selections = SelectionSet::normalized(vec![clamped], 0);
                    v.preferred_col = None;
                }
                Ok(None)
            }
            Command::SetSelections(set) => {
                let clamped = set
                    .as_slice()
                    .iter()
                    .map(|s| s.clamp_to_buffer(doc.buffer()))
                    .collect();
                if let Some(v) = self.views.get_mut(&view_id) {
                    v.selections = SelectionSet::normalized(clamped, set.primary_index());
                    v.preferred_col = None;
                }
                Ok(None)
            }
            Command::Move(movement) => {
                let (new_head, pref) = move_offset(
                    doc.buffer(),
                    view.selections.primary().head,
                    movement,
                    view.preferred_col,
                    view.tab_width,
                );
                if let Some(v) = self.views.get_mut(&view_id) {
                    v.selections = SelectionSet::single_caret(new_head);
                    v.preferred_col = pref;
                }
                Ok(None)
            }
            Command::Insert(text) => {
                let before_sel = view.selections.clone();
                let edits: Vec<Edit> = view
                    .selections
                    .as_slice()
                    .iter()
                    .map(|s| Edit::new(s.range(), text.clone()))
                    .collect();
                let prev_stats = doc.history_stats();
                let group = doc.next_undo_group();
                let tx = Transaction {
                    document: doc_id,
                    expected_revision: doc.revision(),
                    edits,
                    origin: Origin::User,
                    undo_group: group,
                };
                let cs = doc.apply(tx)?;
                let stats = doc.history_stats();
                self.map_views_for_steps(doc_id, std::slice::from_ref(&cs.changes), None);
                if let Some(v) = self.views.get_mut(&view_id) {
                    v.preferred_col = None;
                    let after_sel = v.selections.clone();
                    self.sync_selection_history_after_apply(
                        doc_id,
                        prev_stats,
                        stats,
                        Some(SelectionSnapshot {
                            view: view_id,
                            before: before_sel,
                            after: after_sel,
                        }),
                    );
                }
                Ok(Some(cs))
            }
            Command::DeleteBackward => {
                let before_sel = view.selections.clone();
                let edits: Vec<Edit> = view
                    .selections
                    .as_slice()
                    .iter()
                    .filter_map(|s| {
                        let r = s.range();
                        if r.start < r.end {
                            Some(Edit::new(r, ""))
                        } else if r.start > 0 {
                            let prev = doc.buffer().prev_grapheme_boundary(r.start);
                            Some(Edit::new(prev..r.start, ""))
                        } else {
                            None
                        }
                    })
                    .collect();
                if edits.is_empty() {
                    return Ok(None);
                }
                let prev_stats = doc.history_stats();
                let group = doc.next_undo_group();
                let cs = doc.apply(Transaction {
                    document: doc_id,
                    expected_revision: doc.revision(),
                    edits,
                    origin: Origin::User,
                    undo_group: group,
                })?;
                let stats = doc.history_stats();
                self.map_views_for_steps(doc_id, std::slice::from_ref(&cs.changes), None);
                if let Some(v) = self.views.get_mut(&view_id) {
                    v.preferred_col = None;
                    let after_sel = v.selections.clone();
                    self.sync_selection_history_after_apply(
                        doc_id,
                        prev_stats,
                        stats,
                        Some(SelectionSnapshot {
                            view: view_id,
                            before: before_sel,
                            after: after_sel,
                        }),
                    );
                }
                Ok(Some(cs))
            }
            Command::DeleteForward => {
                let before_sel = view.selections.clone();
                let len = doc.buffer().len_bytes();
                let edits: Vec<Edit> = view
                    .selections
                    .as_slice()
                    .iter()
                    .filter_map(|s| {
                        let r = s.range();
                        if r.start < r.end {
                            Some(Edit::new(r, ""))
                        } else if r.start < len {
                            let next = doc.buffer().next_grapheme_boundary(r.start);
                            Some(Edit::new(r.start..next, ""))
                        } else {
                            None
                        }
                    })
                    .collect();
                if edits.is_empty() {
                    return Ok(None);
                }
                let prev_stats = doc.history_stats();
                let group = doc.next_undo_group();
                let cs = doc.apply(Transaction {
                    document: doc_id,
                    expected_revision: doc.revision(),
                    edits,
                    origin: Origin::User,
                    undo_group: group,
                })?;
                let stats = doc.history_stats();
                self.map_views_for_steps(doc_id, std::slice::from_ref(&cs.changes), None);
                if let Some(v) = self.views.get_mut(&view_id) {
                    v.preferred_col = None;
                    let after_sel = v.selections.clone();
                    self.sync_selection_history_after_apply(
                        doc_id,
                        prev_stats,
                        stats,
                        Some(SelectionSnapshot {
                            view: view_id,
                            before: before_sel,
                            after: after_sel,
                        }),
                    );
                }
                Ok(Some(cs))
            }
            Command::Undo => {
                let (cs, steps) = doc.undo_with_steps()?;
                let restored = self
                    .undo_selections
                    .entry(doc_id)
                    .or_default()
                    .pop()
                    .unwrap_or(None);
                let skip_view = restored.as_ref().map(|s| s.view);
                self.map_views_for_steps(doc_id, &steps, skip_view);
                if let Some(snap) = &restored {
                    if let (Some(v), Some(doc_ref)) =
                        (self.views.get_mut(&snap.view), self.documents.get(&doc_id))
                    {
                        let clamped = snap
                            .before
                            .as_slice()
                            .iter()
                            .map(|s| s.clamp_to_buffer(doc_ref.buffer()))
                            .collect();
                        v.selections =
                            SelectionSet::normalized(clamped, snap.before.primary_index());
                        v.preferred_col = None;
                    }
                }
                self.redo_selections
                    .entry(doc_id)
                    .or_default()
                    .push(restored);
                if let Some(v) = self.views.get_mut(&view_id) {
                    v.preferred_col = None;
                }
                Ok(Some(cs))
            }
            Command::Redo => {
                let (cs, steps) = doc.redo_with_steps()?;
                let restored = self
                    .redo_selections
                    .entry(doc_id)
                    .or_default()
                    .pop()
                    .unwrap_or(None);
                let skip_view = restored.as_ref().map(|s| s.view);
                self.map_views_for_steps(doc_id, &steps, skip_view);
                if let Some(snap) = &restored {
                    if let (Some(v), Some(doc_ref)) =
                        (self.views.get_mut(&snap.view), self.documents.get(&doc_id))
                    {
                        let clamped = snap
                            .after
                            .as_slice()
                            .iter()
                            .map(|s| s.clamp_to_buffer(doc_ref.buffer()))
                            .collect();
                        v.selections =
                            SelectionSet::normalized(clamped, snap.after.primary_index());
                        v.preferred_col = None;
                    }
                }
                self.undo_selections
                    .entry(doc_id)
                    .or_default()
                    .push(restored);
                if let Some(v) = self.views.get_mut(&view_id) {
                    v.preferred_col = None;
                }
                Ok(Some(cs))
            }
        }
    }

    /// Snapshot only the requested visible line range for `view`.
    pub fn view_snapshot(
        &self,
        view_id: ViewId,
        visible_lines: Range<usize>,
    ) -> Result<ViewSnapshot, EditorError> {
        let view = self.views.get(&view_id).ok_or(EditorError::UnknownView)?;
        let doc = self
            .documents
            .get(&view.document)
            .ok_or(EditorError::UnknownDocument)?;
        let total = doc.buffer().len_lines();
        let start = visible_lines.start.min(total);
        let end = visible_lines.end.min(total).max(start);
        let mut lines = Vec::with_capacity(end - start);
        for line_idx in start..end {
            lines.push(
                doc.buffer()
                    .line_without_eol(line_idx)
                    .map(|s| s.to_string())
                    .unwrap_or_default(),
            );
        }
        Ok(ViewSnapshot {
            view: view.id,
            document: doc.id(),
            revision: doc.revision(),
            line_range: start..end,
            lines,
            selections: view.selections.clone(),
            line_ending: doc.line_ending(),
            has_bom: doc.has_bom(),
            history: doc.history_stats(),
        })
    }

    fn sync_selection_history_after_apply(
        &mut self,
        doc_id: DocumentId,
        prev_stats: HistoryStats,
        stats: HistoryStats,
        snapshot: Option<SelectionSnapshot>,
    ) {
        let redo = self.redo_selections.entry(doc_id).or_default();
        if stats.redo_groups == 0 {
            redo.clear();
        }
        let undo = self.undo_selections.entry(doc_id).or_default();
        let dropped_delta = stats
            .dropped_groups
            .saturating_sub(prev_stats.dropped_groups);
        let added_new_group =
            stats.undo_groups.saturating_add(dropped_delta) > prev_stats.undo_groups;
        if added_new_group {
            undo.push(snapshot);
        } else if stats.bytes != prev_stats.bytes {
            if let (Some(snap), Some(Some(existing))) = (snapshot, undo.last_mut()) {
                existing.after = snap.after;
            }
        }
        while undo.len() > stats.undo_groups {
            undo.remove(0);
        }
    }

    fn map_views_for_steps(
        &mut self,
        doc_id: DocumentId,
        step_changes: &[Vec<crate::document::Change>],
        skip_view: Option<ViewId>,
    ) {
        let Some(doc) = self.documents.get(&doc_id) else {
            return;
        };
        let buffer = doc.buffer();
        for view in self.views.values_mut() {
            if view.document == doc_id && Some(view.id) != skip_view {
                let mut set = view.selections.clone();
                for changes in step_changes {
                    set = set.map_through(changes);
                }
                let clamped = set
                    .as_slice()
                    .iter()
                    .map(|s| s.clamp_to_buffer(buffer))
                    .collect();
                view.selections = SelectionSet::normalized(clamped, set.primary_index());
            }
        }
    }
}

/// Convenience helper to construct a user transaction for tests and callers.
pub fn user_transaction(
    document: DocumentId,
    expected_revision: Revision,
    undo_group: UndoGroupId,
    edits: Vec<Edit>,
) -> Transaction {
    Transaction {
        document,
        expected_revision,
        edits,
        origin: Origin::User,
        undo_group,
    }
}
