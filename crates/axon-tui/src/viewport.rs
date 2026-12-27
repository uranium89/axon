//! Headless viewport, editor action dispatch, safe save, dirty-quit state
//! machine, and frame composition backed directly by `axon_core::Editor`.
//!
//! Holds **no** duplicate authoritative document buffer. Follows
//! `docs/ux-guidelines.md` (TasteKit):
//! - Dirty edits survive failed or conflicting saves (`shopify-polaris`).
//! - External changes are never silently overwritten (`atlassian-design`).
//! - Reversible edits apply immediately with Undo/Redo; quitting with unsaved
//!   changes opens an explicit `Save / Keep editing / Discard` choice
//!   (`material-design`).
//! - Topmost active surface owns `Escape`; single-letter `q` quit is scoped
//!   strictly to read-only mode (`accessibility-focus`).
//! - Caret, scroll, and focus are preserved across resize (`linear-design`).

use axon_buffer::LineEnding;
use axon_core::{
    save_to_fs, BaseVersion, ClipboardError, Command, DocumentId, Editor, EditorError,
    HistoryLimits, LocalClipboard, Movement, PersistenceError, SavedState, Selection, ViewId,
    ViewSnapshot, DEFAULT_TAB_WIDTH,
};
use axon_platform::{Durability, FileSystem, LoadError, LoadedFile, SaveError, SymlinkPolicy};
use std::ops::Range;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// Active modal/surface focus for keyboard layering (`Escape` owns topmost).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UiMode {
    /// Normal editor/viewer surface.
    #[default]
    Normal,
    /// Explicit confirmation prompt when quitting with unsaved edits.
    ConfirmQuit { selected: QuitChoice },
}

/// Action highlighted inside [`UiMode::ConfirmQuit`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum QuitChoice {
    Save,
    #[default]
    KeepEditing,
    Discard,
}

impl QuitChoice {
    pub const fn next(self) -> Self {
        match self {
            Self::Save => Self::KeepEditing,
            Self::KeepEditing => Self::Discard,
            Self::Discard => Self::Save,
        }
    }

    pub const fn prev(self) -> Self {
        match self {
            Self::Save => Self::Discard,
            Self::KeepEditing => Self::Save,
            Self::Discard => Self::KeepEditing,
        }
    }
}

/// Minimal input events consumed by the headless viewport helpers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputEvent {
    Quit,
    Resize { width: u16, height: u16 },
    ScrollUp(usize),
    ScrollDown(usize),
    None,
}

/// High-level editor/viewer actions translated from frontend events.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EditorAction {
    Insert(String),
    Paste(String),
    CopyLocal,
    CutLocal,
    PasteLocal,
    Newline,
    Backspace,
    Delete,
    Move(Movement),
    SelectMove(Movement),
    Undo,
    Redo,
    Save,
    Quit,
    Escape,
    Resize { width: u16, height: u16 },
    ScrollUp(usize),
    ScrollDown(usize),
    PromptPrev,
    PromptNext,
    PromptConfirm,
    PromptSave,
    PromptKeepEditing,
    PromptDiscard,
    None,
}

/// Zero-based caret position in document lines and visual display columns.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CaretPosition {
    pub line: usize,
    pub col: usize,
}

/// View-only viewport state kept strictly separate from authoritative buffer text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Viewport {
    pub top_line: usize,
    pub left_col: usize,
    pub width: u16,
    pub height: u16,
    pub tab_width: usize,
    pub readonly: bool,
    pub should_quit: bool,
}

impl Viewport {
    /// Create a viewport for the given terminal dimensions.
    pub fn new(width: u16, height: u16, readonly: bool) -> Self {
        Self {
            top_line: 0,
            left_col: 0,
            width,
            height,
            tab_width: DEFAULT_TAB_WIDTH,
            readonly,
            should_quit: false,
        }
    }

    /// Number of rows available for document text (reserves 1 row for status when `height >= 1`).
    pub fn text_rows(&self) -> usize {
        usize::from(self.height).saturating_sub(1)
    }

    /// Half-open line range to request from [`Editor::view_snapshot`].
    pub fn visible_line_range(&self) -> Range<usize> {
        let end = self.top_line.saturating_add(self.text_rows());
        self.top_line..end
    }

    /// Resize the viewport and clamp scroll bounds against `total_lines`.
    pub fn resize(&mut self, width: u16, height: u16, total_lines: usize) {
        self.width = width;
        self.height = height;
        self.clamp_scroll(total_lines);
    }

    /// Clamp `top_line` so scrolling never runs past the end of the document.
    pub fn clamp_scroll(&mut self, total_lines: usize) {
        let max_top = total_lines.saturating_sub(self.text_rows().max(1));
        if self.top_line > max_top {
            self.top_line = max_top;
        }
    }

    /// Adjust `top_line` and `left_col` minimally so the caret stays visible.
    pub fn ensure_caret_visible(&mut self, caret: CaretPosition, total_lines: usize) {
        let rows = self.text_rows();
        if rows > 0 {
            if caret.line < self.top_line {
                self.top_line = caret.line;
            } else if caret.line >= self.top_line.saturating_add(rows) {
                self.top_line = caret.line.saturating_sub(rows - 1);
            }
        }
        self.clamp_scroll(total_lines);

        let cols = usize::from(self.width);
        if cols > 0 {
            if caret.col < self.left_col {
                self.left_col = caret.col;
            } else if caret.col >= self.left_col.saturating_add(cols) {
                self.left_col = caret.col.saturating_sub(cols - 1);
            }
        }
    }

    /// Scroll vertically by `delta` lines (negative scrolls up, positive down).
    pub fn scroll_lines(&mut self, delta: isize, total_lines: usize) {
        if delta < 0 {
            self.top_line = self.top_line.saturating_sub(delta.unsigned_abs());
        } else {
            self.top_line = self.top_line.saturating_add(delta as usize);
        }
        self.clamp_scroll(total_lines);
    }

    /// Apply a minimal viewport [`InputEvent`].
    pub fn apply_input(&mut self, event: InputEvent, total_lines: usize) {
        match event {
            InputEvent::Quit => self.should_quit = true,
            InputEvent::Resize { width, height } => self.resize(width, height, total_lines),
            InputEvent::ScrollUp(n) => {
                self.top_line = self.top_line.saturating_sub(n);
            }
            InputEvent::ScrollDown(n) => {
                self.top_line = self.top_line.saturating_add(n);
                self.clamp_scroll(total_lines);
            }
            InputEvent::None => {}
        }
    }
}

/// One clipped visual row prepared for a frontend renderer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VisualLine {
    /// Zero-based document line index, or `None` for empty rows past EOF.
    pub line_index: Option<usize>,
    /// Tab-expanded, control-sanitized UTF-8 text fitting within `width` cells.
    pub text: String,
    /// Viewport-relative half-open display column ranges selected on this row.
    pub selected_cols: Vec<Range<usize>>,
    pub truncated_left: bool,
    pub truncated_right: bool,
}

/// Complete structured frame composed from a [`ViewSnapshot`] and [`Viewport`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewportFrame {
    pub width: u16,
    pub height: u16,
    pub rows: Vec<VisualLine>,
    /// Caret screen coordinates `(x, y)` relative to the document area when visible.
    pub caret_screen: Option<(u16, u16)>,
    /// Status row or modal prompt text (`None` when `height == 0`).
    pub status: Option<String>,
    /// Current modal/surface focus for styling and keyboard layering.
    pub ui_mode: UiMode,
}

/// Maximum on-disk input admitted by the terminal's direct-open path.
pub const MAX_TERMINAL_FILE_BYTES: u64 = 128 * 1024 * 1024;
/// Limit for interactive picker opens on the terminal event loop.
pub const MAX_PICKER_FILE_BYTES: u64 = 8 * 1024 * 1024;
/// Initial line limit: the renderer currently materializes visible whole lines.
pub const MAX_INITIAL_LINE_BYTES: usize = 1024 * 1024;

/// Session tying together the authoritative [`Editor`], its active view ID,
/// persisted metadata, view-only [`Viewport`] state, and modal UI state.
pub struct DocumentSession {
    pub editor: Editor,
    pub document: DocumentId,
    pub view: ViewId,
    pub saved: SavedState,
    pub viewport: Viewport,
    pub ui_mode: UiMode,
    pub status_message: Option<String>,
    pub(crate) requested_readonly: bool,
    pub(crate) workspace_start: bool,
    pub(crate) local_clipboard: LocalClipboard,
    pub(crate) save_epoch: u64,
}

impl DocumentSession {
    /// Open a document directly through a [`FileSystem`] port into [`Editor`]
    /// without cloning the loaded buffer text.
    ///
    /// If the storage metadata marks the file read-only, the session enforces
    /// read-only mode even when `requested_readonly` is `false`.
    pub fn open_from_fs(
        fs: &dyn FileSystem,
        path: &str,
        max_bytes: Option<u64>,
        limits: HistoryLimits,
        width: u16,
        height: u16,
        requested_readonly: bool,
    ) -> Result<Self, PersistenceError> {
        let cap = max_bytes
            .unwrap_or(MAX_TERMINAL_FILE_BYTES)
            .min(MAX_TERMINAL_FILE_BYTES);
        let loaded = fs.load(path, Some(cap))?;
        Self::from_loaded(loaded, limits, width, height, requested_readonly)
    }

    /// Scoped picker path: re-open through the platform's root-validated
    /// file descriptor, retaining the stricter synchronous input cap.
    pub fn open_workspace_file(
        fs: &dyn FileSystem,
        root: &std::path::Path,
        path: &str,
        limits: HistoryLimits,
        width: u16,
        height: u16,
        requested_readonly: bool,
    ) -> Result<Self, PersistenceError> {
        let loaded = fs.load_in_workspace(root, path, MAX_PICKER_FILE_BYTES)?;
        Self::from_loaded(loaded, limits, width, height, requested_readonly)
    }

    fn from_loaded(
        loaded: LoadedFile,
        limits: HistoryLimits,
        width: u16,
        height: u16,
        requested_readonly: bool,
    ) -> Result<Self, PersistenceError> {
        if loaded.decoded.text.split_inclusive('\n').any(|line| {
            // Ropey's configured line separator is LF. A bare CR is
            // content, not a separator; only strip actual LF/CRLF.
            let content = line
                .strip_suffix('\n')
                .map_or(line, |prefix| prefix.strip_suffix('\r').unwrap_or(prefix));
            content.len() > MAX_INITIAL_LINE_BYTES
        }) {
            return Err(LoadError::Io(
                "line exceeds 1 MiB interactive render limit; split the file or use another tool"
                    .into(),
            )
            .into());
        }
        let effective_readonly = requested_readonly || loaded.version.readonly;
        let mut editor = Editor::new();
        let document = editor.open_document(loaded.decoded.text, limits);
        let view = match editor.open_view(document) {
            Ok(id) => id,
            Err(_) => {
                return Err(PersistenceError::Edit(axon_core::EditError::InvalidRange(
                    axon_buffer::RangeError::OutOfBounds,
                )));
            }
        };
        let rev = editor.document(document).map(|d| d.revision()).ok();
        let saved = SavedState {
            path: loaded.path,
            base: BaseVersion::Known(loaded.version),
            saved_revision: rev,
        };
        Ok(Self {
            editor,
            document,
            view,
            saved,
            viewport: Viewport::new(width, height, effective_readonly),
            ui_mode: UiMode::Normal,
            status_message: None,
            requested_readonly,
            workspace_start: false,
            local_clipboard: LocalClipboard::new(),
            save_epoch: 0,
        })
    }

    /// Clean non-editable placeholder; only selecting an existing workspace
    /// file creates an editable session. No implicit path or file creation.
    pub fn open_workspace(
        root: String,
        width: u16,
        height: u16,
        requested_readonly: bool,
    ) -> Result<Self, PersistenceError> {
        let mut session = Self::empty_session(root, HistoryLimits::default(), width, height)?;
        session.saved.saved_revision = session
            .editor
            .document(session.document)
            .ok()
            .map(|d| d.revision());
        session.viewport.readonly = true;
        session.requested_readonly = requested_readonly;
        session.workspace_start = true;
        session.status_message =
            Some("Workspace: choose a file (Ctrl+P) or quit; no document open".into());
        Ok(session)
    }

    /// Explicit named empty buffer, marked unsaved until a conflict-checked
    /// creation. The CLI validates existence/parent before constructing it.
    pub fn new_unsaved(
        path: String,
        limits: HistoryLimits,
        width: u16,
        height: u16,
    ) -> Result<Self, PersistenceError> {
        let mut session = Self::empty_session(path, limits, width, height)?;
        session.status_message = Some("New unsaved document; Ctrl+S creates the file".into());
        Ok(session)
    }

    fn empty_session(
        path: String,
        limits: HistoryLimits,
        width: u16,
        height: u16,
    ) -> Result<Self, PersistenceError> {
        let mut editor = Editor::new();
        let document = editor.open_document(String::new(), limits);
        let view = editor.open_view(document).map_err(|_| {
            PersistenceError::Edit(axon_core::EditError::InvalidRange(
                axon_buffer::RangeError::OutOfBounds,
            ))
        })?;
        Ok(Self {
            editor,
            document,
            view,
            saved: SavedState {
                path,
                base: BaseVersion::NewFile,
                saved_revision: None,
            },
            viewport: Viewport::new(width, height, false),
            ui_mode: UiMode::Normal,
            status_message: None,
            requested_readonly: false,
            workspace_start: false,
            local_clipboard: LocalClipboard::new(),
            save_epoch: 0,
        })
    }

    /// Return `true` when the document has unsaved edits relative to `saved`.
    pub fn is_dirty(&self) -> bool {
        self.editor
            .document(self.document)
            .map(|doc| self.saved.is_dirty(doc))
            .unwrap_or(false)
    }

    /// Return the authoritative caret line and visual display column.
    pub fn caret_position(&self) -> CaretPosition {
        let (Ok(doc), Ok(view)) = (
            self.editor.document(self.document),
            self.editor.view(self.view),
        ) else {
            return CaretPosition::default();
        };
        let head = view.selections.primary().head;
        let buf = doc.buffer();
        let line = buf.byte_to_line(head).unwrap_or(0);
        let col = buf
            .byte_to_display_col(head, self.viewport.tab_width)
            .unwrap_or(0);
        CaretPosition { line, col }
    }

    /// Adjust scroll offsets so the current caret stays inside the viewport.
    pub fn sync_caret_viewport(&mut self) {
        let caret = self.caret_position();
        let total = self
            .editor
            .document(self.document)
            .map(|d| d.buffer().len_lines())
            .unwrap_or(0);
        self.viewport.ensure_caret_visible(caret, total);
    }

    /// Attempt to save the document via [`save_to_fs`], preserving BOM/EOL and
    /// keeping dirty edits intact on conflict or any failure.
    pub fn save(&mut self, fs: &mut dyn FileSystem) -> Result<u64, String> {
        if self.workspace_start || self.viewport.readonly {
            let msg = if self.workspace_start {
                "No document open; select a workspace file".to_string()
            } else {
                "Read-only: save disabled".to_string()
            };
            self.status_message = Some(msg.clone());
            return Err(msg);
        }
        let doc = match self.editor.document(self.document) {
            Ok(doc) => doc,
            Err(err) => {
                let msg = sanitize_control_chars(&format!("Save failed: {err:?}"));
                self.status_message = Some(msg.clone());
                return Err(msg);
            }
        };
        match save_to_fs(
            fs,
            doc,
            &mut self.saved,
            SymlinkPolicy::Reject,
            Durability::SyncFile,
        ) {
            Ok(outcome) => {
                self.save_epoch = self.save_epoch.saturating_add(1);
                self.status_message = Some(format!("Saved {} bytes", outcome.bytes_written));
                Ok(outcome.bytes_written)
            }
            Err(err) => {
                let msg = format_save_error(&err);
                self.status_message = Some(msg.clone());
                Err(msg)
            }
        }
    }

    /// Dispatch a high-level [`EditorAction`] respecting modal layering,
    /// read-only protection, caret-following scroll, and safe dirty-quit flows.
    pub fn apply_action(&mut self, action: EditorAction, fs: &mut dyn FileSystem) {
        if let UiMode::ConfirmQuit { selected } = self.ui_mode {
            match action {
                EditorAction::Resize { width, height } => {
                    let total = self.total_lines();
                    self.viewport.resize(width, height, total);
                    self.sync_caret_viewport();
                }
                EditorAction::PromptPrev => {
                    self.ui_mode = UiMode::ConfirmQuit {
                        selected: selected.prev(),
                    };
                }
                EditorAction::PromptNext => {
                    self.ui_mode = UiMode::ConfirmQuit {
                        selected: selected.next(),
                    };
                }
                EditorAction::PromptKeepEditing | EditorAction::Escape => {
                    self.ui_mode = UiMode::Normal;
                    self.status_message = Some("Quit cancelled — edits kept".to_string());
                }
                EditorAction::PromptSave => {
                    self.save_and_maybe_quit(fs);
                }
                EditorAction::PromptDiscard => {
                    self.try_discard_and_quit();
                }
                EditorAction::PromptConfirm => match selected {
                    QuitChoice::Save => self.save_and_maybe_quit(fs),
                    QuitChoice::KeepEditing => {
                        self.ui_mode = UiMode::Normal;
                        self.status_message = Some("Quit cancelled — edits kept".to_string());
                    }
                    QuitChoice::Discard => {
                        self.try_discard_and_quit();
                    }
                },
                // Ignore unrelated typing/navigation while confirmation modal is topmost.
                _ => {}
            }
            return;
        }

        match action {
            // Paste inserts UTF-8 text verbatim via `Command::Insert` without
            // silently normalizing existing file EOLs or BOM.
            EditorAction::Insert(text) | EditorAction::Paste(text) => {
                self.dispatch_mutating(Command::Insert(text));
            }
            EditorAction::CopyLocal => self.clipboard_edit(false, false),
            EditorAction::CutLocal => self.clipboard_edit(true, false),
            EditorAction::PasteLocal => self.clipboard_edit(false, true),
            EditorAction::Newline => {
                let eol = self
                    .editor
                    .document(self.document)
                    .map(|d| match d.line_ending() {
                        LineEnding::Crlf => "\r\n",
                        _ => "\n",
                    })
                    .unwrap_or("\n");
                self.dispatch_mutating(Command::Insert(eol.to_string()));
            }
            EditorAction::Backspace => self.dispatch_mutating(Command::DeleteBackward),
            EditorAction::Delete => self.dispatch_mutating(Command::DeleteForward),
            EditorAction::Undo => self.dispatch_mutating(Command::Undo),
            EditorAction::Redo => self.dispatch_mutating(Command::Redo),
            EditorAction::Move(movement) => {
                let _ = self.editor.dispatch(self.view, Command::Move(movement));
                self.status_message = None;
                self.sync_caret_viewport();
            }
            EditorAction::SelectMove(movement) => {
                self.extend_selection(movement);
                self.status_message = None;
                self.sync_caret_viewport();
            }
            EditorAction::ScrollUp(n) => {
                self.viewport.top_line = self.viewport.top_line.saturating_sub(n);
            }
            EditorAction::ScrollDown(n) => {
                let total = self.total_lines();
                self.viewport.top_line = self.viewport.top_line.saturating_add(n);
                self.viewport.clamp_scroll(total);
            }
            EditorAction::Resize { width, height } => {
                let total = self.total_lines();
                self.viewport.resize(width, height, total);
                self.sync_caret_viewport();
            }
            EditorAction::Save => {
                let _ = self.save(fs);
            }
            EditorAction::Quit => {
                if self.is_dirty() {
                    self.ui_mode = UiMode::ConfirmQuit {
                        selected: QuitChoice::KeepEditing,
                    };
                } else {
                    self.viewport.should_quit = true;
                }
            }
            EditorAction::Escape
            | EditorAction::PromptPrev
            | EditorAction::PromptNext
            | EditorAction::PromptConfirm
            | EditorAction::PromptSave
            | EditorAction::PromptKeepEditing
            | EditorAction::PromptDiscard
            | EditorAction::None => {}
        }
    }

    fn save_and_maybe_quit(&mut self, fs: &mut dyn FileSystem) {
        if self.save(fs).is_ok() && !self.is_dirty() {
            self.ui_mode = UiMode::Normal;
            self.viewport.should_quit = true;
        } else {
            // Keep editing surface active with dirty buffer intact and error visible.
            self.ui_mode = UiMode::Normal;
        }
    }

    fn try_discard_and_quit(&mut self) {
        if usize::from(self.viewport.width) < MIN_VISIBLE_DISCARD_COLS || self.viewport.height == 0
        {
            self.ui_mode = UiMode::Normal;
            self.status_message =
                Some("Narrow view: resize to confirm discard — edits kept".to_string());
        } else {
            self.ui_mode = UiMode::Normal;
            self.viewport.should_quit = true;
        }
    }

    fn clipboard_edit(&mut self, cut: bool, paste: bool) {
        if self.workspace_start {
            self.status_message = Some("No document open; select a workspace file".into());
            return;
        }
        if (cut || paste) && self.viewport.readonly {
            self.status_message = Some("Read-only: cut and paste disabled".into());
            return;
        }
        let result = if cut {
            self.local_clipboard.cut(&mut self.editor, self.view)
        } else if paste {
            self.local_clipboard.paste(&mut self.editor, self.view)
        } else {
            self.local_clipboard.copy(&self.editor, self.view)
        };
        let verb = if cut {
            "Cut"
        } else if paste {
            "Pasted"
        } else {
            "Copied"
        };
        self.status_message = Some(match result {
            Ok(n) => {
                if cut || paste {
                    self.sync_caret_viewport();
                }
                format!("{verb} {n} bytes (local clipboard)")
            }
            Err(ClipboardError::EmptySelection) => "No selection; local clipboard unchanged".into(),
            Err(ClipboardError::MultipleSelections) => {
                "Clipboard requires one selection/caret".into()
            }
            Err(ClipboardError::Limit) => "Selection exceeds 1 MiB; clipboard unchanged".into(),
            Err(ClipboardError::EmptyClipboard) => {
                "Local clipboard empty; copy or cut first".into()
            }
            Err(ClipboardError::Editor(_)) => "Clipboard edit refused; unchanged".into(),
        });
    }

    fn dispatch_mutating(&mut self, command: Command) {
        if self.workspace_start || self.viewport.readonly {
            self.status_message = Some("Read-only: edits disabled".to_string());
            return;
        }
        match self.editor.dispatch(self.view, command) {
            Ok(_) => {
                self.status_message = None;
                self.sync_caret_viewport();
            }
            Err(EditorError::Edit(axon_core::EditError::NothingToUndo)) => {
                self.status_message = Some("Nothing to undo".to_string());
            }
            Err(EditorError::Edit(axon_core::EditError::NothingToRedo)) => {
                self.status_message = Some("Nothing to redo".to_string());
            }
            Err(err) => {
                self.status_message =
                    Some(sanitize_control_chars(&format!("Edit failed: {err:?}")));
            }
        }
    }

    fn extend_selection(&mut self, movement: Movement) {
        let (anchor, new_head) = {
            let (Ok(doc), Ok(view)) = (
                self.editor.document(self.document),
                self.editor.view(self.view),
            ) else {
                return;
            };
            let primary = view.selections.primary();
            let (next_head, _pref) = axon_core::move_offset(
                doc.buffer(),
                primary.head,
                movement,
                view.preferred_col,
                self.viewport.tab_width,
            );
            (primary.anchor, next_head)
        };
        let _ = self.editor.dispatch(
            self.view,
            Command::SetSelection(Selection::new(anchor, new_head)),
        );
    }

    fn total_lines(&self) -> usize {
        self.editor
            .document(self.document)
            .map(|d| d.buffer().len_lines())
            .unwrap_or(0)
    }

    /// Build a [`ViewportFrame`] from a fresh [`ViewSnapshot`] of the editor.
    pub fn frame(&self) -> Result<ViewportFrame, EditorError> {
        self.frame_with_hint(quit_hint(self.viewport.readonly))
    }

    /// Build a [`ViewportFrame`] using an explicit status-bar shortcut hint
    /// derived from the active keymap configuration.
    pub fn frame_with_hint(&self, hint: &str) -> Result<ViewportFrame, EditorError> {
        let snapshot = self
            .editor
            .view_snapshot(self.view, self.viewport.visible_line_range())?;
        let is_dirty = self.is_dirty();
        let caret = self.caret_position();
        let large_hint;
        let hint = if self
            .editor
            .document(self.document)
            .is_ok_and(|doc| doc.buffer().len_bytes() > axon_syntax::MAX_BYTES)
        {
            large_hint = format!("Plain text (large file) | {hint}");
            &large_hint
        } else {
            hint
        };
        let mut frame =
            compose_frame_with_hint(&snapshot, &self.viewport, &self.saved.path, is_dirty, hint);
        frame.ui_mode = self.ui_mode;

        if let Ok(doc) = self.editor.document(self.document) {
            let buf = doc.buffer();
            let left = self.viewport.left_col;
            let width = usize::from(self.viewport.width);
            let right = left.saturating_add(width);
            for row in &mut frame.rows {
                let Some(line_idx) = row.line_index else {
                    continue;
                };
                let Ok(line_range) = buf.line_byte_range(line_idx) else {
                    continue;
                };
                let line_content_len = buf
                    .line_without_eol(line_idx)
                    .map(|s| s.len_bytes())
                    .unwrap_or(0);
                let line_content_end = line_range.start.saturating_add(line_content_len);
                let line_end_col = buf
                    .byte_to_display_col(line_content_end, self.viewport.tab_width)
                    .unwrap_or(0);

                for sel in snapshot.selections.as_slice() {
                    let sr = sel.range();
                    if sr.start >= sr.end {
                        continue;
                    }
                    // Skip selections that end at or before this line starts,
                    // or start after this line ends.
                    if sr.end <= line_range.start || sr.start >= line_range.end {
                        continue;
                    }
                    let start_col = if sr.start <= line_range.start {
                        0
                    } else {
                        buf.byte_to_display_col(
                            sr.start.min(line_content_end),
                            self.viewport.tab_width,
                        )
                        .unwrap_or(0)
                    };
                    let end_col = if sr.end >= line_range.end {
                        // Indicate newline inclusion with 1 extra column when visible.
                        line_end_col.saturating_add(1)
                    } else {
                        buf.byte_to_display_col(
                            sr.end.min(line_content_end),
                            self.viewport.tab_width,
                        )
                        .unwrap_or(line_end_col)
                    };
                    let vis_start = start_col.max(left);
                    let vis_end = end_col.min(right);
                    if vis_start < vis_end {
                        row.selected_cols.push((vis_start - left)..(vis_end - left));
                    }
                }
            }
        }

        if self.viewport.height >= 1 {
            match self.ui_mode {
                UiMode::ConfirmQuit { selected } => {
                    frame.status = Some(format_quit_prompt(
                        selected,
                        usize::from(self.viewport.width),
                    ));
                }
                UiMode::Normal => {
                    if let Some(msg) = &self.status_message {
                        let prefix = if self.viewport.readonly && !msg.starts_with("[RO]") {
                            "[RO] "
                        } else if is_dirty && !msg.starts_with('*') {
                            "* "
                        } else {
                            ""
                        };
                        let safe = sanitize_control_chars(&format!("{prefix}{msg}"));
                        let (clipped, _, _) = expand_and_clip_line(
                            &safe,
                            0,
                            usize::from(self.viewport.width),
                            self.viewport.tab_width,
                        );
                        frame.status = Some(clipped);
                    }
                }
            }
        }

        if self.ui_mode == UiMode::Normal {
            let text_rows = self.viewport.text_rows();
            let cols = usize::from(self.viewport.width);
            if caret.line >= self.viewport.top_line
                && caret.line < self.viewport.top_line.saturating_add(text_rows)
                && caret.col >= self.viewport.left_col
                && caret.col < self.viewport.left_col.saturating_add(cols)
            {
                let x = (caret.col - self.viewport.left_col) as u16;
                let y = (caret.line - self.viewport.top_line) as u16;
                frame.caret_screen = Some((x, y));
            }
        }

        Ok(frame)
    }
}

/// Format an explicit, actionable save error with control bytes neutralized.
pub fn format_save_error(err: &PersistenceError) -> String {
    let raw = match err {
        PersistenceError::Save(SaveError::Conflict(_)) => {
            "Save conflict: file changed on disk — edits kept".to_string()
        }
        PersistenceError::Save(SaveError::PermissionDenied(msg)) => {
            format!("Save failed (permission denied): {msg} — edits kept")
        }
        PersistenceError::Save(SaveError::SymlinkRejected) => {
            "Save blocked (symlink target) — edits kept".to_string()
        }
        PersistenceError::Save(SaveError::ParentNotFound) => {
            "Save failed (directory missing) — edits kept".to_string()
        }
        PersistenceError::Save(SaveError::IsDirectory) => {
            "Save failed (path is a directory) — edits kept".to_string()
        }
        PersistenceError::Save(SaveError::TempWriteFailed(msg)) => {
            format!("Save failed (temp write): {msg} — edits kept")
        }
        PersistenceError::Save(SaveError::RenameFailed(msg)) => {
            format!("Save failed (replace): {msg} — edits kept")
        }
        PersistenceError::Save(SaveError::Io(msg)) => {
            format!("Save failed (I/O): {msg} — edits kept")
        }
        other => format!("Save failed: {other:?} — edits kept"),
    };
    sanitize_control_chars(&raw)
}

/// Minimum viewport width required before allowing destructive dirty discard.
pub const MIN_VISIBLE_DISCARD_COLS: usize = 11;

/// Format the dirty-quit confirmation prompt with explicit text markers for
/// the selected action (never relying on color alone).
///
/// The currently selected action is rendered **first** on narrow terminals so
/// pressing `Enter` can never silently execute a hidden destructive choice.
pub fn format_quit_prompt(selected: QuitChoice, max_cols: usize) -> String {
    if max_cols == 0 {
        return String::new();
    }
    let (active_full, active_short, others) = match selected {
        QuitChoice::Save => ("[>Save<]", "[>S<]", "[K]eep [D]iscard"),
        QuitChoice::KeepEditing => ("[>Keep editing<]", "[>K<]", "[S]ave [D]iscard"),
        QuitChoice::Discard => ("[>Discard<]", "[>D<]", "[S]ave [K]eep"),
    };
    let full = format!("Unsaved: {active_full} {others} (Esc cancel)");
    let medium = format!("{active_full} {others}");
    let narrow = format!("{active_full} S/K/D/Esc");
    let tiny = format!("{active_short} S/K/D");
    let candidate = if full.width() <= max_cols {
        full
    } else if medium.width() <= max_cols {
        medium
    } else if narrow.width() <= max_cols {
        narrow
    } else if active_full.width() <= max_cols {
        active_full.to_string()
    } else {
        tiny
    };
    let (clipped, _, _) = expand_and_clip_line(&candidate, 0, max_cols, DEFAULT_TAB_WIDTH);
    clipped
}

/// Compose a structured [`ViewportFrame`] from a core [`ViewSnapshot`].
pub fn compose_frame(
    snapshot: &ViewSnapshot,
    viewport: &Viewport,
    label: &str,
    is_dirty: bool,
) -> ViewportFrame {
    compose_frame_with_hint(
        snapshot,
        viewport,
        label,
        is_dirty,
        quit_hint(viewport.readonly),
    )
}

/// Compose a structured [`ViewportFrame`] with an explicit status-bar shortcut hint.
pub fn compose_frame_with_hint(
    snapshot: &ViewSnapshot,
    viewport: &Viewport,
    label: &str,
    is_dirty: bool,
    hint: &str,
) -> ViewportFrame {
    let text_rows = viewport.text_rows();
    let max_cols = usize::from(viewport.width);
    let mut rows = Vec::with_capacity(text_rows);

    for i in 0..text_rows {
        if let Some(line) = snapshot.lines.get(i) {
            let (text, truncated_left, truncated_right) =
                expand_and_clip_line(line, viewport.left_col, max_cols, viewport.tab_width);
            rows.push(VisualLine {
                line_index: Some(snapshot.line_range.start.saturating_add(i)),
                text,
                selected_cols: Vec::new(),
                truncated_left,
                truncated_right,
            });
        } else {
            rows.push(VisualLine {
                line_index: None,
                text: String::new(),
                selected_cols: Vec::new(),
                truncated_left: false,
                truncated_right: false,
            });
        }
    }

    let status = if viewport.height >= 1 {
        Some(format_status_for_width_with_hint(
            label, snapshot, viewport, is_dirty, max_cols, hint,
        ))
    } else {
        None
    };

    ViewportFrame {
        width: viewport.width,
        height: viewport.height,
        rows,
        caret_screen: None,
        status,
        ui_mode: UiMode::Normal,
    }
}

/// Format a deterministic single-line status bar summarizing document metadata.
pub fn format_status(
    label: &str,
    snapshot: &ViewSnapshot,
    viewport: &Viewport,
    is_dirty: bool,
) -> String {
    let eol = match snapshot.line_ending {
        LineEnding::None => "NONE",
        LineEnding::Lf => "LF",
        LineEnding::Crlf => "CRLF",
        LineEnding::Mixed => "MIX",
    };
    let bom = if snapshot.has_bom { " BOM" } else { "" };
    let ro = if viewport.readonly { " [RO]" } else { "" };
    let dirty = if is_dirty { "*" } else { "" };
    let hint = quit_hint(viewport.readonly);
    let line_1 = snapshot.line_range.start.saturating_add(1);
    let safe_label = sanitize_control_chars(label);
    format!(
        "{safe_label}{dirty}{ro} | r{} | L{line_1} | {eol}{bom} | {hint}",
        snapshot.revision.get()
    )
}

/// Format the status bar to fit within `max_cols` display cells, prioritizing
/// explicit state (`*`, `[RO]`) and the visible shortcuts over secondary
/// metadata and long leading directory segments.
///
/// Raw C0/DEL control bytes in `label` are neutralized to `\u{fffd}`.
pub fn format_status_for_width(
    label: &str,
    snapshot: &ViewSnapshot,
    viewport: &Viewport,
    is_dirty: bool,
    max_cols: usize,
) -> String {
    format_status_for_width_with_hint(
        label,
        snapshot,
        viewport,
        is_dirty,
        max_cols,
        quit_hint(viewport.readonly),
    )
}

/// Same as [`format_status_for_width`], using an explicit shortcut hint string
/// derived from the active keymap configuration.
pub fn format_status_for_width_with_hint(
    label: &str,
    snapshot: &ViewSnapshot,
    viewport: &Viewport,
    is_dirty: bool,
    max_cols: usize,
    hint: &str,
) -> String {
    if max_cols == 0 {
        return String::new();
    }

    let safe_label = sanitize_control_chars(label);
    let eol = match snapshot.line_ending {
        LineEnding::None => "NONE",
        LineEnding::Lf => "LF",
        LineEnding::Crlf => "CRLF",
        LineEnding::Mixed => "MIX",
    };
    let bom = if snapshot.has_bom { " BOM" } else { "" };
    let ro = if viewport.readonly { " [RO]" } else { "" };
    let dirty = if is_dirty { "*" } else { "" };
    let line_1 = snapshot.line_range.start.saturating_add(1);
    let rev = snapshot.revision.get();

    // Ordered from richest to most compact so mode and quit hint survive on narrow screens.
    let suffixes = [
        format!("{dirty}{ro} | r{rev} | L{line_1} | {eol}{bom} | {hint}"),
        format!("{dirty}{ro} | L{line_1} | {hint}"),
        format!("{dirty}{ro} | {hint}"),
    ];

    let label_width = safe_label.width();
    for suffix in &suffixes {
        let suffix_width = suffix.width();
        if label_width.saturating_add(suffix_width) <= max_cols {
            return format!("{safe_label}{suffix}");
        }
    }

    for suffix in &suffixes {
        let suffix_width = suffix.width();
        if suffix_width < max_cols {
            let room = max_cols - suffix_width;
            if room >= 6 {
                let clipped = truncate_left_graphemes(&safe_label, room);
                return format!("{clipped}{suffix}");
            }
        }
    }

    let minimal = suffixes.last().map(String::as_str).unwrap_or(hint);
    let trimmed = minimal.trim_start();
    let (clipped, _, _) = expand_and_clip_line(trimmed, 0, max_cols, viewport.tab_width);
    clipped
}

fn quit_hint(readonly: bool) -> &'static str {
    if readonly {
        "q/Ctrl+Q quit"
    } else {
        "Ctrl+S save | Ctrl+Q quit"
    }
}

fn truncate_left_graphemes(text: &str, max_cols: usize) -> String {
    if max_cols == 0 {
        return String::new();
    }
    if text.width() <= max_cols {
        return text.to_string();
    }
    if max_cols == 1 {
        return "\u{2026}".to_string();
    }

    let budget = max_cols - 1;
    let mut kept = Vec::new();
    let mut used = 0usize;
    for g in text.graphemes(true).rev() {
        let w = g.width();
        if used.saturating_add(w) > budget {
            break;
        }
        used = used.saturating_add(w);
        kept.push(g);
    }
    kept.reverse();
    let mut out = String::from("\u{2026}");
    for g in kept {
        out.push_str(g);
    }
    out
}

/// Expand tabs to explicit stops, neutralize raw C0/DEL control bytes so
/// untrusted file text cannot inject terminal escape sequences, and clip a
/// single line to `[start_col, start_col + max_cols)` without splitting wide
/// grapheme clusters across either boundary.
pub fn expand_and_clip_line(
    line: &str,
    start_col: usize,
    max_cols: usize,
    tab_width: usize,
) -> (String, bool, bool) {
    if max_cols == 0 {
        let has_content = !line.is_empty();
        return (String::new(), start_col > 0 && has_content, has_content);
    }

    let end_col = start_col.saturating_add(max_cols);
    let mut out = String::new();
    let mut col = 0usize;
    let mut truncated_left = false;
    let mut truncated_right = false;

    for grapheme in line.graphemes(true) {
        if grapheme == "\t" {
            let w = if tab_width == 0 {
                0
            } else {
                tab_width - (col % tab_width)
            };
            for _ in 0..w {
                if col < start_col {
                    truncated_left = true;
                } else if col < end_col {
                    out.push(' ');
                } else {
                    truncated_right = true;
                }
                col = col.saturating_add(1);
            }
            continue;
        }

        let sanitized = sanitize_control_chars(grapheme);
        let w = sanitized.width();
        let next_col = col.saturating_add(w);

        if w == 0 {
            if col >= start_col && col < end_col && !out.is_empty() {
                out.push_str(&sanitized);
            }
            continue;
        }

        if next_col <= start_col {
            truncated_left = true;
        } else if col < start_col && next_col > start_col {
            truncated_left = true;
            let visible_end = next_col.min(end_col);
            for _ in start_col..visible_end {
                out.push(' ');
            }
            if next_col > end_col {
                truncated_right = true;
            }
        } else if col >= end_col || next_col > end_col {
            truncated_right = true;
            break;
        } else {
            out.push_str(&sanitized);
        }

        col = next_col;
    }

    (out, truncated_left, truncated_right)
}

/// Replace all C0/DEL/C1 control characters (except `\t`) with `\u{fffd}` so
/// untrusted paths, file contents, or OS error messages cannot inject terminal
/// escape sequences.
pub fn sanitize_control_chars(text: &str) -> String {
    let mut needs_replace = false;
    for ch in text.chars() {
        if ch.is_control() && ch != '\t' {
            needs_replace = true;
            break;
        }
    }
    if !needs_replace {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        if ch.is_control() && ch != '\t' {
            out.push('\u{fffd}');
        } else {
            out.push(ch);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn clean_workspace_placeholder_and_explicit_new_document_are_distinct() {
        let mut fs = axon_platform::memory::MemoryFileSystem::new();
        let mut workspace = DocumentSession::open_workspace("root".into(), 80, 24, false).unwrap();
        assert!(!workspace.is_dirty());
        assert!(workspace.viewport.readonly && !workspace.requested_readonly);
        workspace.apply_action(EditorAction::Insert("no".into()), &mut fs);
        assert!(workspace.save(&mut fs).is_err());
        assert_eq!(
            workspace
                .editor
                .document(workspace.document)
                .unwrap()
                .text(),
            ""
        );
        assert!(fs.stat("root").unwrap().is_none());
        let mut fresh =
            DocumentSession::new_unsaved("root/new.txt".into(), HistoryLimits::default(), 80, 24)
                .unwrap();
        assert!(fresh.is_dirty() && !fresh.viewport.readonly);
        fresh.apply_action(EditorAction::Insert("界".into()), &mut fs);
        assert!(fs.stat("root/new.txt").unwrap().is_none());
        fresh.save(&mut fs).unwrap();
        assert!(!fresh.is_dirty());
        assert_eq!(fs.load("root/new.txt", None).unwrap().decoded.text, "界");
    }

    use super::*;
    use axon_platform::memory::MemoryFileSystem;

    #[test]
    fn empty_and_short_terminals_never_underflow() {
        let mut editor = Editor::new();
        let doc = editor.open_document(String::new(), HistoryLimits::default());
        let view = editor.open_view(doc).expect("open view");

        for (w, h) in [(0, 0), (1, 1), (80, 1), (80, 2), (10, 0)] {
            let vp = Viewport::new(w, h, false);
            let snap = editor
                .view_snapshot(view, vp.visible_line_range())
                .expect("snapshot");
            let frame = compose_frame(&snap, &vp, "empty.txt", false);
            assert_eq!(frame.rows.len(), vp.text_rows());
            assert_eq!(frame.status.is_some(), h >= 1);
            if let Some(status) = &frame.status {
                assert!(status.width() <= usize::from(w));
            }
        }
    }

    #[test]
    fn expands_tabs_and_preserves_unicode_and_wide_glyphs() {
        let (text, left, right) = expand_and_clip_line("a\tb\t界e\u{0301}", 0, 20, 4);
        assert_eq!(text, "a   b   界e\u{0301}");
        assert!(!left);
        assert!(!right);

        let (zero_tab, _, _) = expand_and_clip_line("a\tb", 0, 10, 0);
        assert_eq!(zero_tab, "ab");
    }

    #[test]
    fn wide_glyph_never_splits_across_left_or_right_edge() {
        let (right_clip, left, right) = expand_and_clip_line("a界b", 0, 2, 4);
        assert_eq!(right_clip, "a");
        assert!(!left);
        assert!(right);

        let (left_clip, left, right) = expand_and_clip_line("a界b", 2, 2, 4);
        assert_eq!(left_clip, " b");
        assert!(left);
        assert!(!right);
    }

    #[test]
    fn neutralizes_control_and_escape_bytes() {
        let (text, _, _) = expand_and_clip_line("hi\x1b[31m!", 0, 20, 4);
        assert!(!text.contains('\x1b'));
        assert!(text.contains('\u{fffd}'));
    }

    #[test]
    fn resize_and_scroll_clamp_cleanly() {
        let mut vp = Viewport::new(40, 5, true);
        vp.apply_input(InputEvent::ScrollDown(100), 10);
        assert_eq!(vp.top_line, 6);
        vp.apply_input(
            InputEvent::Resize {
                width: 40,
                height: 20,
            },
            10,
        );
        assert_eq!(vp.top_line, 0);
        vp.apply_input(InputEvent::Quit, 10);
        assert!(vp.should_quit);
    }

    #[test]
    fn terminal_load_honors_explicit_limit_and_rejects_oversized_initial_line() {
        let mut fs = MemoryFileSystem::new();
        fs.seed_file("normal.txt", "界\r\nnext".as_bytes().to_vec());
        let open = |fs: &MemoryFileSystem, path, cap| {
            DocumentSession::open_from_fs(fs, path, cap, HistoryLimits::default(), 80, 5, false)
        };
        assert!(matches!(
            open(&fs, "normal.txt", Some(2)),
            Err(PersistenceError::Load(LoadError::TooLarge { limit: 2, .. }))
        ));
        assert!(open(&fs, "normal.txt", None).is_ok());
        fs.seed_file("long.txt", vec![b'x'; MAX_INITIAL_LINE_BYTES + 1]);
        // Bare CR does not divide a Rope line.
        fs.seed_file("bare-cr.txt", vec![b'\r'; MAX_INITIAL_LINE_BYTES + 1]);
        assert!(matches!(
            open(&fs, "bare-cr.txt", None),
            Err(PersistenceError::Load(LoadError::Io(_)))
        ));
        assert!(
            matches!(open(&fs, "long.txt", None), Err(PersistenceError::Load(LoadError::Io(msg))) if msg.contains("1 MiB"))
        );
    }

    #[test]
    fn edit_undo_redo_readonly_save_conflict_and_dirty_quit() {
        let mut fs = MemoryFileSystem::new();
        fs.seed_file("note.txt", "\u{feff}ab\r\ncd\r\n".as_bytes().to_vec());

        // Read-only rejects mutations and save without changing buffer.
        let mut ro = DocumentSession::open_from_fs(
            &fs,
            "note.txt",
            None,
            HistoryLimits::default(),
            80,
            5,
            true,
        )
        .expect("open ro");
        ro.apply_action(EditorAction::Insert("X".to_string()), &mut fs);
        assert!(!ro.is_dirty());
        assert!(ro
            .status_message
            .as_deref()
            .unwrap_or("")
            .contains("Read-only"));
        ro.apply_action(EditorAction::Save, &mut fs);
        assert!(ro
            .status_message
            .as_deref()
            .unwrap_or("")
            .contains("Read-only"));

        // Editable session: insert, undo, redo, dirty quit cancel/discard/save.
        let mut ed = DocumentSession::open_from_fs(
            &fs,
            "note.txt",
            None,
            HistoryLimits::default(),
            80,
            5,
            false,
        )
        .expect("open rw");
        ed.apply_action(EditorAction::Move(Movement::LineEnd), &mut fs);
        ed.apply_action(EditorAction::Insert("!".to_string()), &mut fs);
        assert!(ed.is_dirty());
        assert_eq!(
            ed.editor.document(ed.document).expect("doc").text(),
            "\u{feff}ab!\r\ncd\r\n"
        );
        ed.apply_action(EditorAction::Undo, &mut fs);
        assert_eq!(
            ed.editor.document(ed.document).expect("doc").text(),
            "\u{feff}ab\r\ncd\r\n"
        );
        ed.apply_action(EditorAction::Redo, &mut fs);
        assert_eq!(
            ed.editor.document(ed.document).expect("doc").text(),
            "\u{feff}ab!\r\ncd\r\n"
        );

        // Dirty quit enters ConfirmQuit defaulting safely to KeepEditing.
        ed.apply_action(EditorAction::Quit, &mut fs);
        assert_eq!(
            ed.ui_mode,
            UiMode::ConfirmQuit {
                selected: QuitChoice::KeepEditing
            }
        );
        // Typing while modal is open does NOT mutate buffer.
        ed.apply_action(EditorAction::Insert("Z".to_string()), &mut fs);
        assert_eq!(
            ed.editor.document(ed.document).expect("doc").text(),
            "\u{feff}ab!\r\ncd\r\n"
        );
        // Escape cancels back to Normal keeping edits intact.
        ed.apply_action(EditorAction::Escape, &mut fs);
        assert_eq!(ed.ui_mode, UiMode::Normal);
        assert!(!ed.viewport.should_quit);
        assert!(ed.is_dirty());

        // Simulate external change on disk: save fails with Conflict, keeping edits!
        fs.seed_file("note.txt", b"external edit\r\n".to_vec());
        ed.apply_action(EditorAction::Quit, &mut fs);
        ed.apply_action(EditorAction::PromptSave, &mut fs);
        assert!(!ed.viewport.should_quit);
        assert!(ed.is_dirty());
        assert_eq!(
            ed.editor.document(ed.document).expect("doc").text(),
            "\u{feff}ab!\r\ncd\r\n"
        );
        assert!(ed
            .status_message
            .as_deref()
            .unwrap_or("")
            .contains("conflict"));

        // Restore matching disk content: save succeeds preserving BOM + CRLF!
        fs.seed_file("note.txt", "\u{feff}ab\r\ncd\r\n".as_bytes().to_vec());
        ed.apply_action(EditorAction::Quit, &mut fs);
        ed.apply_action(EditorAction::PromptSave, &mut fs);
        assert!(ed.viewport.should_quit);
        assert!(!ed.is_dirty());
        assert_eq!(
            fs.load("note.txt", None).expect("reload").decoded.text,
            "\u{feff}ab!\r\ncd\r\n"
        );
    }

    #[test]
    fn caret_viewport_follows_navigation_and_resize() {
        let mut fs = MemoryFileSystem::new();
        let content = (0..30)
            .map(|i| format!("line-{i:02}-abcdefghijkl\n"))
            .collect::<String>();
        fs.seed_file("tall.txt", content.into_bytes());

        let mut session = DocumentSession::open_from_fs(
            &fs,
            "tall.txt",
            None,
            HistoryLimits::default(),
            12,
            5, // 4 text rows
            false,
        )
        .expect("open");

        session.apply_action(EditorAction::Move(Movement::DocEnd), &mut fs);
        let caret = session.caret_position();
        assert_eq!(caret.line, 30);
        assert!(session.viewport.top_line <= caret.line);
        assert!(caret.line < session.viewport.top_line + session.viewport.text_rows());

        session.apply_action(EditorAction::Move(Movement::DocStart), &mut fs);
        assert_eq!(session.viewport.top_line, 0);
        assert_eq!(session.viewport.left_col, 0);

        session.apply_action(EditorAction::Move(Movement::LineEnd), &mut fs);
        assert!(session.viewport.left_col > 0);
        session.apply_action(
            EditorAction::Resize {
                width: 80,
                height: 40,
            },
            &mut fs,
        );
        let f = session.frame().expect("frame");
        assert!(f.caret_screen.is_some());
    }

    #[test]
    fn narrow_status_prioritizes_mode_and_quit_hint_for_long_unicode_paths() {
        let mut editor = Editor::new();
        let doc = editor.open_document("hello\r\n".to_string(), HistoryLimits::default());
        let view = editor.open_view(doc).expect("open view");
        let snap = editor.view_snapshot(view, 0..1).expect("snapshot");

        let long_path = "very/deeply/nested/directory/\x1b[31m日本語テスト🦀-notes.txt";
        for width in [50usize, 32usize] {
            let vp = Viewport::new(width as u16, 4, true);
            let status = format_status_for_width(long_path, &snap, &vp, false, width);
            assert!(status.width() <= width, "width={width} status={status:?}");
            assert!(!status.contains('\x1b'), "escape leaked: {status:?}");
            assert!(status.contains("[RO]"), "missing [RO]: {status:?}");
            assert!(
                status.contains("q/Ctrl+Q quit"),
                "missing quit hint: {status:?}"
            );
            let expected_suffix = if width >= 50 { "-notes.txt" } else { "s.txt" };
            assert!(
                status.contains(expected_suffix),
                "missing basename suffix {expected_suffix}: {status:?}"
            );
        }

        let vp_tiny = Viewport::new(10, 2, true);
        let tiny = format_status_for_width(long_path, &snap, &vp_tiny, false, 10);
        assert!(tiny.width() <= 10, "tiny={tiny:?}");
        assert!(!tiny.contains('\x1b'));
    }

    #[test]
    fn narrow_quit_prompt_keeps_selected_first_and_blocks_invisible_discard() {
        for width in [0usize, 1, 10, 11, 20, 40] {
            let p = format_quit_prompt(QuitChoice::Discard, width);
            assert!(p.width() <= width, "width={width} prompt={p:?}");
            if width >= MIN_VISIBLE_DISCARD_COLS {
                assert!(
                    p.starts_with("[>Discard<]") || p.contains("[>Discard<]"),
                    "width={width} prompt={p:?}"
                );
            }
        }

        let mut fs = MemoryFileSystem::new();
        fs.seed_file("guard.txt", b"base\n".to_vec());
        let mut session = DocumentSession::open_from_fs(
            &fs,
            "guard.txt",
            None,
            HistoryLimits::default(),
            8, // narrower than MIN_VISIBLE_DISCARD_COLS (10)
            3,
            false,
        )
        .expect("open");
        session.apply_action(EditorAction::Insert("!".to_string()), &mut fs);
        assert!(session.is_dirty());

        // Even selecting Discard and pressing Enter or 'd' refuses to discard invisibly.
        session.apply_action(EditorAction::Quit, &mut fs);
        session.apply_action(EditorAction::PromptNext, &mut fs); // Discard
        assert_eq!(
            session.ui_mode,
            UiMode::ConfirmQuit {
                selected: QuitChoice::Discard
            }
        );
        session.apply_action(EditorAction::PromptConfirm, &mut fs);
        assert!(!session.viewport.should_quit);
        assert!(session.is_dirty());
        assert_eq!(session.ui_mode, UiMode::Normal);

        // Transient error/status message keeps explicit dirty '*' prefix.
        let f = session.frame().expect("frame");
        assert!(
            f.status.as_deref().unwrap_or("").starts_with("* "),
            "status={:?}",
            f.status
        );

        // At width >= 10, explicit Discard proceeds.
        session.apply_action(
            EditorAction::Resize {
                width: 40,
                height: 5,
            },
            &mut fs,
        );
        session.apply_action(EditorAction::Quit, &mut fs);
        session.apply_action(EditorAction::PromptDiscard, &mut fs);
        assert!(session.viewport.should_quit);
    }
}
