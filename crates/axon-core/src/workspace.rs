//! Frontend-neutral multi-tab/two-pane session for the desktop adapter.
//! Storage is explicit and caller-owned. No renderer, native GUI, picker,
//! background I/O, or permission grant is hidden in the workspace model.
use crate::persistence::save_bytes_to_fs;
use crate::{
    BaseVersion, ClipboardError, Command, DocumentId, Editor, EditorError, HistoryLimits,
    LocalClipboard, PersistenceError, Revision, SavedState, TextBuffer, ViewId, ViewSnapshot,
    MAX_LOCAL_CLIPBOARD_BYTES,
};
use axon_platform::{Durability, FileSystem, LoadedFile, SaveOutcome, SymlinkPolicy};
use std::sync::Arc;

pub const MAX_WORKSPACE_TABS: usize = 16;
pub const MAX_WORKSPACE_FILE_BYTES: usize = 128 * 1024 * 1024;
const MAX_OPEN_BYTES: usize = 256 * 1024 * 1024;
const MAX_VISIBLE_LINES: usize = 256;
const MAX_VISIBLE_BYTES: usize = 1 << 20;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkspaceError {
    Editor(EditorError),
    Persistence(PersistenceError),
    InvalidPath,
    InvalidLoaded,
    Limit,
    UnknownTab,
    InactiveView,
    AlreadySplit,
    SinglePane,
    ReadOnly,
    StaleClose,
    SaveInProgress,
    StaleSave,
    StaleInput,
    Clipboard(ClipboardError),
    ViewportLimit,
}
impl From<EditorError> for WorkspaceError {
    fn from(value: EditorError) -> Self {
        Self::Editor(value)
    }
}
impl From<PersistenceError> for WorkspaceError {
    fn from(value: PersistenceError) -> Self {
        Self::Persistence(value)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PaneState {
    pub view: ViewId,
    pub first_line: usize,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabInfo {
    pub document: DocumentId,
    pub path: String,
    pub dirty: bool,
    pub readonly: bool,
    pub focused: ViewId,
    pub panes: Vec<PaneState>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseTab {
    Closed,
    NeedsConfirmation {
        document: DocumentId,
        revision: Revision,
    },
}
struct Tab {
    document: DocumentId,
    saved: SavedState,
    readonly: bool,
    panes: Vec<PaneState>,
    focused: ViewId,
}

/// An opaque, one-use save job holding a structurally shared text snapshot.
/// Run outside the UI thread; always return its completion to the same workspace.
pub struct PreparedWorkspaceSave {
    ticket: Arc<()>,
    document: DocumentId,
    revision: Revision,
    text: TextBuffer,
    saved: SavedState,
}

/// Result of a prepared save. Only executing the job can produce one.
pub struct CompletedWorkspaceSave {
    ticket: Arc<()>,
    document: DocumentId,
    saved: SavedState,
    outcome: Result<SaveOutcome, PersistenceError>,
}

impl PreparedWorkspaceSave {
    pub fn execute(self, fs: &mut dyn FileSystem) -> CompletedWorkspaceSave {
        let mut saved = self.saved;
        let outcome = save_bytes_to_fs(
            fs,
            self.text.to_string().into_bytes(),
            self.revision,
            &mut saved,
            SymlinkPolicy::Reject,
            Durability::SyncFile,
        );
        CompletedWorkspaceSave {
            ticket: self.ticket,
            document: self.document,
            saved,
            outcome,
        }
    }
}

#[derive(Default)]
pub struct WorkspaceEditor {
    editor: Editor,
    tabs: Vec<Tab>,
    active: Option<DocumentId>,
    pending_save: Option<(DocumentId, Arc<()>)>,
}

impl WorkspaceEditor {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn editor(&self) -> &Editor {
        &self.editor
    }
    pub fn active_document(&self) -> Option<DocumentId> {
        self.active
    }
    pub fn active_view(&self) -> Option<ViewId> {
        self.active.and_then(|id| {
            self.tabs
                .iter()
                .find(|tab| tab.document == id)
                .map(|tab| tab.focused)
        })
    }
    fn index(&self, id: DocumentId) -> Result<usize, WorkspaceError> {
        self.tabs
            .iter()
            .position(|t| t.document == id)
            .ok_or(WorkspaceError::UnknownTab)
    }
    pub fn activate_open_path(&mut self, path: &str) -> Option<DocumentId> {
        let id = self
            .tabs
            .iter()
            .find(|tab| tab.saved.path == path)?
            .document;
        self.active = Some(id);
        Some(id)
    }
    fn budget(&self, additional: usize) -> bool {
        self.tabs
            .iter()
            .try_fold(additional, |sum, tab| {
                sum.checked_add(
                    self.editor
                        .document(tab.document)
                        .ok()?
                        .buffer()
                        .len_bytes(),
                )
            })
            .is_some_and(|sum| sum <= MAX_OPEN_BYTES)
    }
    fn add_tab(
        &mut self,
        text: String,
        saved: SavedState,
        readonly: bool,
    ) -> Result<DocumentId, WorkspaceError> {
        if self.tabs.len() >= MAX_WORKSPACE_TABS
            || text.len() > MAX_WORKSPACE_FILE_BYTES
            || !self.budget(text.len())
        {
            return Err(WorkspaceError::Limit);
        }
        let document = self.editor.open_document(text, HistoryLimits::default());
        let view = self.editor.open_view(document)?;
        self.tabs.push(Tab {
            document,
            saved,
            readonly,
            panes: vec![PaneState {
                view,
                first_line: 0,
            }],
            focused: view,
        });
        self.active = Some(document);
        Ok(document)
    }
    /// Open an explicitly selected path through the caller's filesystem port.
    /// An identical open path activates the existing tab; path aliases are
    /// not silently canonicalized or merged.
    pub fn open_path(
        &mut self,
        fs: &dyn FileSystem,
        path: &str,
    ) -> Result<DocumentId, WorkspaceError> {
        if let Some(id) = self.activate_open_path(path) {
            return Ok(id);
        }
        if self.tabs.len() >= MAX_WORKSPACE_TABS {
            return Err(WorkspaceError::Limit);
        }
        let loaded = fs
            .load(path, Some(MAX_WORKSPACE_FILE_BYTES as u64))
            .map_err(PersistenceError::Load)?;
        self.accept_loaded(loaded)
    }

    /// Accept a completed trusted FileSystem load (for example on a
    /// desktop background worker). The frontend must fence stale/cancelled
    /// requests before calling. An already-open path is activated, never
    /// replaced, even if the loaded result predates a local edit.
    pub fn accept_loaded(&mut self, loaded: LoadedFile) -> Result<DocumentId, WorkspaceError> {
        if let Some(id) = self.activate_open_path(&loaded.path) {
            return Ok(id);
        }
        if loaded.version.len != loaded.decoded.text.len() as u64 {
            return Err(WorkspaceError::InvalidLoaded);
        }
        let saved = SavedState {
            path: loaded.path,
            base: BaseVersion::Known(loaded.version),
            saved_revision: Some(Revision::new(0)),
        };
        self.add_tab(loaded.decoded.text, saved, loaded.version.readonly)
    }
    /// Create an explicitly named unsaved document; no filesystem creation
    /// occurs until a successful explicit no-clobber save.
    pub fn new_file(&mut self, path: &str) -> Result<DocumentId, WorkspaceError> {
        if path.is_empty() || path.contains('\0') {
            return Err(WorkspaceError::InvalidPath);
        }
        if let Some(id) = self.activate_open_path(path) {
            return Ok(id);
        }
        self.add_tab(
            String::new(),
            SavedState {
                path: path.into(),
                base: BaseVersion::NewFile,
                saved_revision: None,
            },
            false,
        )
    }
    pub fn tabs(&self) -> Vec<TabInfo> {
        self.tabs
            .iter()
            .map(|tab| {
                let doc = self
                    .editor
                    .document(tab.document)
                    .expect("workspace owns document");
                TabInfo {
                    document: tab.document,
                    path: tab.saved.path.clone(),
                    dirty: tab.saved.is_dirty(doc),
                    readonly: tab.readonly,
                    focused: tab.focused,
                    panes: tab.panes.clone(),
                }
            })
            .collect()
    }
    pub fn activate(&mut self, document: DocumentId) -> Result<(), WorkspaceError> {
        self.index(document)?;
        self.active = Some(document);
        Ok(())
    }
    pub fn focus_view(&mut self, view: ViewId) -> Result<(), WorkspaceError> {
        let id = self.active.ok_or(WorkspaceError::InactiveView)?;
        let index = self.index(id)?;
        let tab = &mut self.tabs[index];
        if !tab.panes.iter().any(|pane| pane.view == view) {
            return Err(WorkspaceError::InactiveView);
        }
        tab.focused = view;
        Ok(())
    }
    /// Split one active tab into two views sharing the exact same core
    /// document, revision and history, with independent selection/scroll.
    pub fn split_active(&mut self) -> Result<ViewId, WorkspaceError> {
        let id = self.active.ok_or(WorkspaceError::UnknownTab)?;
        let index = self.index(id)?;
        let tab = &mut self.tabs[index];
        if tab.panes.len() != 1 {
            return Err(WorkspaceError::AlreadySplit);
        }
        let old = tab.focused;
        let selections = self.editor.view(old)?.selections.clone();
        let first_line = tab.panes[0].first_line;
        let view = self.editor.open_view(id)?;
        if let Err(error) = self
            .editor
            .dispatch(view, Command::SetSelections(selections))
        {
            let _ = self.editor.close_view(view);
            return Err(error.into());
        }
        tab.panes.push(PaneState { view, first_line });
        tab.focused = view;
        Ok(view)
    }
    /// Close only a pane, never its document or any unsaved contents.
    pub fn close_split(&mut self, view: ViewId) -> Result<(), WorkspaceError> {
        let id = self.active.ok_or(WorkspaceError::UnknownTab)?;
        let index = self.index(id)?;
        let tab = &mut self.tabs[index];
        if tab.panes.len() != 2 {
            return Err(WorkspaceError::SinglePane);
        }
        let pane = tab
            .panes
            .iter()
            .position(|pane| pane.view == view)
            .ok_or(WorkspaceError::InactiveView)?;
        self.editor.close_view(view)?;
        tab.panes.remove(pane);
        tab.focused = tab.panes[0].view;
        Ok(())
    }
    /// Dispatch only to the currently focused pane; stale events from
    /// hidden tabs or formerly focused panes cannot mutate any document.
    pub fn dispatch(&mut self, view: ViewId, command: Command) -> Result<(), WorkspaceError> {
        if self.active_view() != Some(view) {
            return Err(WorkspaceError::InactiveView);
        }
        let id = self.active.ok_or(WorkspaceError::UnknownTab)?;
        let index = self.index(id)?;
        if self.tabs[index].readonly
            && matches!(
                &command,
                Command::Insert(_)
                    | Command::DeleteBackward
                    | Command::DeleteForward
                    | Command::Undo
                    | Command::Redo
            )
        {
            return Err(WorkspaceError::ReadOnly);
        }
        if let Command::Insert(text) = &command {
            let view_state = self.editor.view(view)?;
            let additional = text
                .len()
                .checked_mul(view_state.selections.as_slice().len())
                .ok_or(WorkspaceError::Limit)?;
            if self
                .editor
                .document(id)?
                .buffer()
                .len_bytes()
                .checked_add(additional)
                .is_none_or(|n| n > MAX_WORKSPACE_FILE_BYTES)
                || !self.budget(additional)
            {
                return Err(WorkspaceError::Limit);
            }
        }
        self.editor.dispatch(view, command)?;
        let last = self
            .editor
            .document(id)?
            .buffer()
            .len_lines()
            .saturating_sub(1);
        for pane in &mut self.tabs[index].panes {
            pane.first_line = pane.first_line.min(last);
        }
        Ok(())
    }
    /// Extract only a bounded, nonempty, current single selection. Copy is
    /// read-only and never alters the clipboard on refusal.
    pub fn copy_selection(&self, view: ViewId) -> Result<String, WorkspaceError> {
        if self.active_view() != Some(view) {
            return Err(WorkspaceError::InactiveView);
        }
        LocalClipboard::selected(&self.editor, view).map_err(WorkspaceError::Clipboard)
    }
    /// Return the cut bytes only after successful removal through the normal
    /// read-only/active-view/transaction checks. The frontend retains a local
    /// recovery copy before sending to any optional platform clipboard.
    pub fn cut_selection(&mut self, view: ViewId) -> Result<String, WorkspaceError> {
        let text = self.copy_selection(view)?;
        self.dispatch(view, Command::DeleteBackward)?;
        Ok(text)
    }
    /// Insert only bounded plain UTF-8 clipboard text in a single active view.
    /// Do not normalize Unicode or EOLs; use the same edit/undo and size guards.
    pub fn paste_text(&mut self, view: ViewId, text: String) -> Result<(), WorkspaceError> {
        if self.active_view() != Some(view) {
            return Err(WorkspaceError::InactiveView);
        }
        if text.is_empty() {
            return Err(WorkspaceError::Clipboard(ClipboardError::EmptyClipboard));
        }
        if text.len() > MAX_LOCAL_CLIPBOARD_BYTES {
            return Err(WorkspaceError::Clipboard(ClipboardError::Limit));
        }
        if self.editor.view(view)?.selections.as_slice().len() != 1 {
            return Err(WorkspaceError::Clipboard(
                ClipboardError::MultipleSelections,
            ));
        }
        self.dispatch(view, Command::Insert(text))
    }
    /// Commit a bounded native input replacement only against the exact active
    /// document, revision and selection captured by the frontend. No mutation
    /// is possible on stale, read-only, scalar/CRLF or size failures.
    pub fn replace_input_range(
        &mut self,
        view: ViewId,
        expected_revision: Revision,
        expected_selection: crate::Selection,
        range: std::ops::Range<usize>,
        text: String,
    ) -> Result<(), WorkspaceError> {
        if self.active_view() != Some(view) {
            return Err(WorkspaceError::InactiveView);
        }
        let id = self.active.ok_or(WorkspaceError::UnknownTab)?;
        let index = self.index(id)?;
        if self.tabs[index].readonly {
            return Err(WorkspaceError::ReadOnly);
        }
        let state = self.editor.view(view)?;
        let doc = self.editor.document(id)?;
        if state.selections.as_slice().len() != 1
            || state.selections.primary() != expected_selection
            || doc.revision() != expected_revision
        {
            return Err(WorkspaceError::StaleInput);
        }
        doc.buffer()
            .validate_range(&range)
            .map_err(crate::EditError::InvalidRange)
            .map_err(EditorError::from)?;
        if !doc.buffer().is_grapheme_boundary(range.start)
            || !doc.buffer().is_grapheme_boundary(range.end)
        {
            return Err(WorkspaceError::StaleInput);
        }
        let remaining = doc.buffer().len_bytes() - range.len();
        if text.len() > MAX_LOCAL_CLIPBOARD_BYTES
            || remaining
                .checked_add(text.len())
                .is_none_or(|len| len > MAX_WORKSPACE_FILE_BYTES)
            || !self.budget(text.len().saturating_sub(range.len()))
        {
            return Err(WorkspaceError::Limit);
        }
        self.editor
            .replace_user_range(view, expected_revision, range, text)?;
        let last = self
            .editor
            .document(id)?
            .buffer()
            .len_lines()
            .saturating_sub(1);
        for pane in &mut self.tabs[index].panes {
            pane.first_line = pane.first_line.min(last);
        }
        Ok(())
    }
    pub fn scroll_to(&mut self, view: ViewId, first_line: usize) -> Result<(), WorkspaceError> {
        let id = self.active.ok_or(WorkspaceError::UnknownTab)?;
        let index = self.index(id)?;
        let total = self.editor.document(id)?.buffer().len_lines();
        let pane = self.tabs[index]
            .panes
            .iter_mut()
            .find(|pane| pane.view == view)
            .ok_or(WorkspaceError::InactiveView)?;
        pane.first_line = first_line.min(total.saturating_sub(1));
        Ok(())
    }
    /// Only the visible lines are copied, with explicit row/byte caps.
    /// Oversized rows are refused, never silently truncated before shaping.
    pub fn snapshot(&self, view: ViewId, rows: usize) -> Result<ViewSnapshot, WorkspaceError> {
        if rows > MAX_VISIBLE_LINES {
            return Err(WorkspaceError::ViewportLimit);
        }
        let id = self.active.ok_or(WorkspaceError::UnknownTab)?;
        let tab = &self.tabs[self.index(id)?];
        let pane = tab
            .panes
            .iter()
            .find(|pane| pane.view == view)
            .ok_or(WorkspaceError::InactiveView)?;
        let buffer = self.editor.document(id)?.buffer();
        let start = pane.first_line.min(buffer.len_lines().saturating_sub(1));
        let end = start.saturating_add(rows).min(buffer.len_lines());
        let mut bytes = 0;
        for line in start..end {
            let len = buffer
                .line_without_eol(line)
                .map(|item| item.len_bytes())
                .unwrap_or(0);
            bytes = usize::checked_add(bytes, len).ok_or(WorkspaceError::ViewportLimit)?;
            if bytes > MAX_VISIBLE_BYTES {
                return Err(WorkspaceError::ViewportLimit);
            }
        }
        Ok(self.editor.view_snapshot(view, start..end)?)
    }
    /// At most one save can be in flight; edits remain available while the
    /// worker serializes/writes the immutable snapshot. Closing its tab is
    /// blocked until completion so an in-flight write cannot outlive a discard.
    pub fn prepare_save(
        &mut self,
        document: DocumentId,
    ) -> Result<PreparedWorkspaceSave, WorkspaceError> {
        if self.pending_save.is_some() {
            return Err(WorkspaceError::SaveInProgress);
        }
        let index = self.index(document)?;
        let tab = &self.tabs[index];
        if tab.readonly {
            return Err(WorkspaceError::ReadOnly);
        }
        let doc = self.editor.document(document)?;
        let ticket = Arc::new(());
        let job = PreparedWorkspaceSave {
            ticket: ticket.clone(),
            document,
            revision: doc.revision(),
            text: doc.buffer().clone(),
            saved: tab.saved.clone(),
        };
        self.pending_save = Some((document, ticket));
        Ok(job)
    }
    pub fn saving_document(&self) -> Option<DocumentId> {
        self.pending_save.as_ref().map(|(id, _)| *id)
    }
    /// Success advances the disk baseline to the actual written snapshot,
    /// never to any newer in-memory revision. Failure leaves the baseline intact.
    pub fn finish_save(
        &mut self,
        completion: CompletedWorkspaceSave,
    ) -> Result<SaveOutcome, WorkspaceError> {
        if !self.pending_save.as_ref().is_some_and(|(id, ticket)| {
            *id == completion.document && Arc::ptr_eq(ticket, &completion.ticket)
        }) {
            return Err(WorkspaceError::StaleSave);
        }
        self.pending_save = None;
        let index = self.index(completion.document)?;
        let outcome = completion.outcome?;
        self.tabs[index].saved = completion.saved;
        Ok(outcome)
    }
    /// Synchronous callers use the identical snapshot/commit protocol.
    pub fn save(
        &mut self,
        fs: &mut dyn FileSystem,
        document: DocumentId,
    ) -> Result<SaveOutcome, WorkspaceError> {
        let job = self.prepare_save(document)?;
        self.finish_save(job.execute(fs))
    }
    pub fn request_close(&mut self, document: DocumentId) -> Result<CloseTab, WorkspaceError> {
        if self.saving_document() == Some(document) {
            return Err(WorkspaceError::SaveInProgress);
        }
        let index = self.index(document)?;
        let doc = self.editor.document(document)?;
        if self.tabs[index].saved.is_dirty(doc) {
            return Ok(CloseTab::NeedsConfirmation {
                document,
                revision: doc.revision(),
            });
        }
        self.remove_tab(index)?;
        Ok(CloseTab::Closed)
    }
    /// Deliberate dirty discard must name the exact reviewed revision.
    pub fn confirm_discard(
        &mut self,
        document: DocumentId,
        revision: Revision,
    ) -> Result<(), WorkspaceError> {
        if self.saving_document() == Some(document) {
            return Err(WorkspaceError::SaveInProgress);
        }
        let index = self.index(document)?;
        let doc = self.editor.document(document)?;
        if doc.revision() != revision || !self.tabs[index].saved.is_dirty(doc) {
            return Err(WorkspaceError::StaleClose);
        }
        self.remove_tab(index)
    }
    fn remove_tab(&mut self, index: usize) -> Result<(), WorkspaceError> {
        let tab = &self.tabs[index];
        let document = tab.document;
        for pane in &tab.panes {
            self.editor.close_view(pane.view)?;
        }
        self.editor.close_document(document)?;
        self.tabs.remove(index);
        if self.active == Some(document) {
            self.active = self
                .tabs
                .get(index.min(self.tabs.len().saturating_sub(1)))
                .map(|t| t.document);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Movement, Selection};
    use axon_platform::memory::MemoryFileSystem;

    #[test]
    fn tabs_split_share_edits_but_preserve_focus_and_scroll() {
        let mut fs = MemoryFileSystem::new();
        fs.seed_file("a", "界\r\n🦀\nlast".as_bytes().to_vec());
        fs.seed_file("b", b"other".to_vec());
        let mut workspace = WorkspaceEditor::new();
        let a = workspace.open_path(&fs, "a").unwrap();
        let first = workspace.active_view().unwrap();
        workspace.scroll_to(first, 1).unwrap();
        workspace
            .dispatch(first, Command::Move(Movement::DocEnd))
            .unwrap();
        let second = workspace.split_active().unwrap();
        workspace
            .dispatch(second, Command::Insert("!".into()))
            .unwrap();
        assert_eq!(
            workspace.editor().document(a).unwrap().text(),
            "界\r\n🦀\nlast!"
        );
        assert_eq!(
            workspace.dispatch(first, Command::Insert("stale".into())),
            Err(WorkspaceError::InactiveView)
        );
        workspace.scroll_to(second, 2).unwrap();
        workspace.focus_view(first).unwrap();
        workspace.dispatch(first, Command::Undo).unwrap();
        assert_eq!(
            workspace.editor().document(a).unwrap().text(),
            "界\r\n🦀\nlast"
        );
        let b = workspace.open_path(&fs, "b").unwrap();
        assert_ne!(a, b);
        assert_eq!(workspace.open_path(&fs, "a").unwrap(), a);
        assert_eq!(workspace.active_view(), Some(first));
        assert_eq!(workspace.snapshot(first, 1).unwrap().line_range, 1..2);
        assert_eq!(workspace.snapshot(second, 1).unwrap().line_range, 2..3);
        workspace.close_split(second).unwrap();
        assert_eq!(
            workspace.editor().view(second),
            Err(EditorError::UnknownView)
        );
        assert_eq!(workspace.active_view(), Some(first));
    }

    #[test]
    fn dirty_close_is_revision_bound_and_conflict_preserves_buffer() {
        let mut fs = MemoryFileSystem::new();
        fs.seed_file("a", b"old".to_vec());
        fs.seed_file("b", b"other".to_vec());
        let mut workspace = WorkspaceEditor::new();
        let a = workspace.open_path(&fs, "a").unwrap();
        let pane = workspace.active_view().unwrap();
        workspace
            .dispatch(pane, Command::SetSelection(Selection::new(0, 3)))
            .unwrap();
        workspace
            .dispatch(pane, Command::Insert("new".into()))
            .unwrap();
        let CloseTab::NeedsConfirmation { revision, .. } = workspace.request_close(a).unwrap()
        else {
            panic!("dirty")
        };
        workspace
            .dispatch(pane, Command::Insert("!".into()))
            .unwrap();
        assert_eq!(
            workspace.confirm_discard(a, revision),
            Err(WorkspaceError::StaleClose)
        );
        fs.seed_file("a", b"external".to_vec());
        assert!(workspace.save(&mut fs, a).is_err());
        assert_eq!(fs.raw_bytes("a"), Some(b"external".as_slice()));
        assert_eq!(workspace.editor().document(a).unwrap().text(), "new!");
        assert!(workspace.tabs()[0].dirty);
        let b = workspace.open_path(&fs, "b").unwrap();
        let bview = workspace.active_view().unwrap();
        let CloseTab::NeedsConfirmation { revision, .. } = workspace.request_close(a).unwrap()
        else {
            panic!("dirty")
        };
        workspace.confirm_discard(a, revision).unwrap();
        assert_eq!(workspace.active_document(), Some(b));
        assert_eq!(workspace.active_view(), Some(bview));
        assert!(matches!(
            workspace.editor().document(a),
            Err(EditorError::UnknownDocument)
        ));
        assert_eq!(workspace.request_close(b).unwrap(), CloseTab::Closed);
        assert_eq!(workspace.active_view(), None);
        assert!(workspace.tabs().is_empty());
    }

    #[test]
    fn readonly_new_file_and_viewport_bounds() {
        let mut fs = MemoryFileSystem::new();
        fs.seed_file("ro", b"read".to_vec());
        fs.set_readonly("ro", true);
        let mut workspace = WorkspaceEditor::new();
        let ro = workspace.open_path(&fs, "ro").unwrap();
        let view = workspace.active_view().unwrap();
        assert_eq!(
            workspace.dispatch(view, Command::Insert("x".into())),
            Err(WorkspaceError::ReadOnly)
        );
        workspace
            .dispatch(view, Command::Move(Movement::DocEnd))
            .unwrap();
        assert_eq!(workspace.save(&mut fs, ro), Err(WorkspaceError::ReadOnly));
        assert_eq!(
            workspace.snapshot(view, MAX_VISIBLE_LINES + 1),
            Err(WorkspaceError::ViewportLimit)
        );
        let new = workspace.new_file("fresh").unwrap();
        let view = workspace.active_view().unwrap();
        workspace
            .dispatch(view, Command::Insert("界\r\n🦀".into()))
            .unwrap();
        assert!(fs.raw_bytes("fresh").is_none());
        workspace.save(&mut fs, new).unwrap();
        assert_eq!(fs.raw_bytes("fresh"), Some("界\r\n🦀".as_bytes()));
        assert_eq!(workspace.request_close(new).unwrap(), CloseTab::Closed);
        assert_eq!(workspace.active_document(), Some(ro));
    }
    #[test]
    fn tab_cap_and_large_visible_line_fail_closed() {
        let mut fs = MemoryFileSystem::new();
        let mut workspace = WorkspaceEditor::new();
        for index in 0..MAX_WORKSPACE_TABS {
            workspace.new_file(&format!("tab-{index}")).unwrap();
        }
        assert_eq!(workspace.new_file("overflow"), Err(WorkspaceError::Limit));
        let last = workspace.active_document().unwrap();
        let CloseTab::NeedsConfirmation { revision, .. } = workspace.request_close(last).unwrap()
        else {
            panic!("new dirty")
        };
        workspace.confirm_discard(last, revision).unwrap();
        fs.seed_file("long", vec![b'a'; MAX_VISIBLE_BYTES + 1]);
        workspace.open_path(&fs, "long").unwrap();
        assert_eq!(
            workspace.snapshot(workspace.active_view().unwrap(), 1),
            Err(WorkspaceError::ViewportLimit)
        );
        assert_eq!(
            workspace
                .editor()
                .document(workspace.active_document().unwrap())
                .unwrap()
                .buffer()
                .len_bytes(),
            MAX_VISIBLE_BYTES + 1
        );
    }
    #[test]
    fn completed_background_load_never_replaces_dirty_open_tab() {
        let mut fs = MemoryFileSystem::new();
        fs.seed_file("a", b"original".to_vec());
        let mut workspace = WorkspaceEditor::new();
        let a = workspace.open_path(&fs, "a").unwrap();
        let loaded = fs.load("a", Some(MAX_WORKSPACE_FILE_BYTES as u64)).unwrap();
        let view = workspace.active_view().unwrap();
        workspace
            .dispatch(view, Command::Insert("dirty: ".into()))
            .unwrap();
        fs.seed_file("b", b"other".to_vec());
        workspace.open_path(&fs, "b").unwrap();
        assert_eq!(workspace.accept_loaded(loaded).unwrap(), a);
        assert_eq!(
            workspace.editor().document(a).unwrap().text(),
            "dirty: original"
        );
        assert_eq!(workspace.active_view(), Some(view));
        assert!(
            workspace
                .tabs()
                .iter()
                .find(|tab| tab.document == a)
                .unwrap()
                .dirty
        );
    }
    #[test]
    fn background_save_advances_only_written_revision_and_blocks_discard() {
        let mut fs = MemoryFileSystem::new();
        fs.seed_file("a", b"old".to_vec());
        let mut workspace = WorkspaceEditor::new();
        let a = workspace.open_path(&fs, "a").unwrap();
        let view = workspace.active_view().unwrap();
        workspace
            .dispatch(view, Command::Move(Movement::DocEnd))
            .unwrap();
        workspace
            .dispatch(view, Command::Insert(" first".into()))
            .unwrap();
        let revision = workspace.editor().document(a).unwrap().revision();
        let save = workspace.prepare_save(a).unwrap();
        assert!(matches!(
            workspace.prepare_save(a),
            Err(WorkspaceError::SaveInProgress)
        ));
        assert_eq!(
            workspace.request_close(a),
            Err(WorkspaceError::SaveInProgress)
        );
        assert_eq!(
            workspace.confirm_discard(a, revision),
            Err(WorkspaceError::SaveInProgress)
        );
        workspace
            .dispatch(view, Command::Insert(" second".into()))
            .unwrap();
        workspace.finish_save(save.execute(&mut fs)).unwrap();
        assert_eq!(fs.raw_bytes("a"), Some(b"old first".as_slice()));
        assert_eq!(
            workspace.editor().document(a).unwrap().text(),
            "old first second"
        );
        assert!(workspace.tabs()[0].dirty);
        workspace.save(&mut fs, a).unwrap();
        assert_eq!(fs.raw_bytes("a"), Some(b"old first second".as_slice()));
        assert!(!workspace.tabs()[0].dirty);
    }
    #[test]
    fn background_conflict_keeps_baseline_and_releases_ticket() {
        let mut fs = MemoryFileSystem::new();
        fs.seed_file("a", b"old".to_vec());
        let mut workspace = WorkspaceEditor::new();
        let a = workspace.open_path(&fs, "a").unwrap();
        let view = workspace.active_view().unwrap();
        workspace
            .dispatch(view, Command::Insert("x".into()))
            .unwrap();
        let save = workspace.prepare_save(a).unwrap();
        fs.seed_file("a", b"external".to_vec());
        assert!(workspace.finish_save(save.execute(&mut fs)).is_err());
        assert!(workspace.saving_document().is_none());
        assert_eq!(fs.raw_bytes("a"), Some(b"external".as_slice()));
        assert!(workspace.tabs()[0].dirty);
        assert!(workspace.save(&mut fs, a).is_err());
        assert_eq!(workspace.editor().document(a).unwrap().text(), "xold");
    }
    #[test]
    fn foreign_completion_cannot_release_or_change_pending_save() {
        let mut fs_a = MemoryFileSystem::new();
        let mut fs_b = MemoryFileSystem::new();
        fs_a.seed_file("same", b"a".to_vec());
        fs_b.seed_file("same", b"b".to_vec());
        let mut a = WorkspaceEditor::new();
        let mut b = WorkspaceEditor::new();
        let a_id = a.open_path(&fs_a, "same").unwrap();
        let b_id = b.open_path(&fs_b, "same").unwrap();
        assert_eq!(a_id, b_id);
        let a_job = a.prepare_save(a_id).unwrap();
        let b_job = b.prepare_save(b_id).unwrap();
        assert_eq!(
            a.finish_save(b_job.execute(&mut fs_b)),
            Err(WorkspaceError::StaleSave)
        );
        assert_eq!(a.saving_document(), Some(a_id));
        a.finish_save(a_job.execute(&mut fs_a)).unwrap();
        assert_eq!(a.saving_document(), None);
        assert_eq!(fs_a.raw_bytes("same"), Some(b"a".as_slice()));
    }
    #[test]
    fn workspace_clipboard_guards_and_unicode_undo() {
        let mut fs = MemoryFileSystem::new();
        let text = "界\r\n🦀";
        fs.seed_file("a", text.as_bytes().to_vec());
        fs.seed_file("ro", b"read".to_vec());
        fs.set_readonly("ro", true);
        let mut workspace = WorkspaceEditor::new();
        let a = workspace.open_path(&fs, "a").unwrap();
        let view = workspace.active_view().unwrap();
        workspace
            .dispatch(view, Command::SetSelection(Selection::new(0, text.len())))
            .unwrap();
        let revision = workspace.editor().document(a).unwrap().revision();
        assert_eq!(workspace.copy_selection(view).unwrap(), text);
        assert_eq!(workspace.editor().document(a).unwrap().revision(), revision);
        let clip = workspace.cut_selection(view).unwrap();
        assert_eq!(clip, text);
        assert_eq!(workspace.editor().document(a).unwrap().text(), "");
        workspace.paste_text(view, clip).unwrap();
        assert_eq!(workspace.editor().document(a).unwrap().text(), text);
        workspace.dispatch(view, Command::Undo).unwrap();
        assert_eq!(workspace.editor().document(a).unwrap().text(), "");
        workspace.dispatch(view, Command::Undo).unwrap();
        assert_eq!(workspace.editor().document(a).unwrap().text(), text);
        assert_eq!(
            workspace.paste_text(view, "".into()),
            Err(WorkspaceError::Clipboard(ClipboardError::EmptyClipboard))
        );
        assert_eq!(
            workspace.paste_text(view, "x".repeat(MAX_LOCAL_CLIPBOARD_BYTES + 1)),
            Err(WorkspaceError::Clipboard(ClipboardError::Limit))
        );
        let ro = workspace.open_path(&fs, "ro").unwrap();
        let ro_view = workspace.active_view().unwrap();
        workspace
            .dispatch(ro_view, Command::SetSelection(Selection::new(0, 4)))
            .unwrap();
        assert_eq!(workspace.copy_selection(ro_view).unwrap(), "read");
        assert_eq!(
            workspace.cut_selection(ro_view),
            Err(WorkspaceError::ReadOnly)
        );
        assert_eq!(
            workspace.paste_text(ro_view, "x".into()),
            Err(WorkspaceError::ReadOnly)
        );
        assert_eq!(workspace.editor().document(ro).unwrap().text(), "read");
        assert_eq!(
            workspace.copy_selection(view),
            Err(WorkspaceError::InactiveView)
        );
    }
    #[test]
    fn ime_replacement_is_atomic_and_undo_restores_actual_selection() {
        let mut fs = MemoryFileSystem::new();
        fs.seed_file("a", "e\u{301}🦀\r\nlast".as_bytes().to_vec());
        let mut w = WorkspaceEditor::new();
        let id = w.open_path(&fs, "a").unwrap();
        let v = w.active_view().unwrap();
        let selected = Selection::caret(0);
        let rev = w.editor().document(id).unwrap().revision();
        assert!(w
            .replace_input_range(v, rev, selected, 1..3, "x".into())
            .is_err());
        assert!(w
            .replace_input_range(v, rev, selected, 3..5, "x".into())
            .is_err());
        assert!(w
            .replace_input_range(v, rev, selected, 7..8, "x".into())
            .is_err());
        assert_eq!(
            w.editor().document(id).unwrap().text(),
            "e\u{301}🦀\r\nlast"
        );
        w.replace_input_range(v, rev, selected, 3..7, "Việt".into())
            .unwrap();
        assert_eq!(
            w.editor().document(id).unwrap().text(),
            "e\u{301}Việt\r\nlast"
        );
        assert_eq!(
            w.replace_input_range(v, rev, selected, 0..0, "stale".into()),
            Err(WorkspaceError::StaleInput)
        );
        w.dispatch(v, Command::Undo).unwrap();
        assert_eq!(
            w.editor().document(id).unwrap().text(),
            "e\u{301}🦀\r\nlast"
        );
        assert_eq!(w.editor().view(v).unwrap().selections.primary(), selected);
    }
}
