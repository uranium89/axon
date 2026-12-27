//! M2.2 non-blocking overlay controller for file picker, command palette,
//! cancellable search, and single-transaction replace-all (issue #9).
//!
//! Keeps `DocumentSession` focused on the authoritative editor buffer while
//! overlays run bounded workspace scans, `O(1)` rope-snapshot searches, and
//! bounded replace-all planning on background threads with cooperative
//! [`CancelToken`] cancellation and generation/revision checks.

use crate::agent_preview::LocalContextPreview;
use crate::keymap::{BoundCommand, ShortcutConfig};
use crate::palette::{filter_palette_with_config, PaletteCommand};
use crate::picker::{
    filter_picker_entries, scan_workspace_bounded, validate_picker_open_path, PickerEntry,
    PickerPolicy, PickerScanState,
};
use crate::search_ui::{
    apply_frozen_replace_plan, plan_replace_mode, FrozenReplacePlan, SearchState, SearchStatus,
    DEFAULT_MAX_REPLACE_MATCHES, DEFAULT_MAX_SEARCH_MATCHES, REPLACE_CONFIRM_THRESHOLD,
};
use crate::viewport::{
    expand_and_clip_line, sanitize_control_chars, DocumentSession, EditorAction,
};
use axon_core::{CancelToken, Command, DocumentId, HistoryLimits, Revision, Selection, TextBuffer};
use axon_platform::{FileSystem, LoadError};
use std::path::PathBuf;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc::{self, Receiver, TryRecvError},
    Arc,
};
use std::thread;
use unicode_width::UnicodeWidthStr;

/// Active M2.2 overlay above the normal editor surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OverlayKind {
    #[default]
    None,
    FilePicker,
    CommandPalette,
    AgentContextPreview,
    Search,
    ReplaceQuery,
    ReplaceWith,
    PlanningReplace,
    ConfirmReplaceAll {
        count: usize,
    },
}

/// Composed render lines for an active M2.2 overlay.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverlayView {
    pub title: String,
    pub rows: Vec<String>,
    pub selected_row: Option<usize>,
}

struct WorkSlot(Arc<AtomicBool>);
impl Drop for WorkSlot {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

struct SearchResult {
    gen: u64,
    doc_id: DocumentId,
    revision: Revision,
    query: String,
    state: SearchState,
}

struct ReplacePlanResult {
    gen: u64,
    doc_id: DocumentId,
    revision: Revision,
    outcome: Result<FrozenReplacePlan, String>,
}

/// Stateful controller owning M2.2 overlays and background worker channels.
pub struct OverlayController {
    pub kind: OverlayKind,
    pub(crate) session_epoch: u64,
    pub(crate) allow_file_switch: bool,
    pub shortcuts: ShortcutConfig,
    pub workspace_root: PathBuf,
    pub picker_policy: PickerPolicy,
    pub picker_query: String,
    pub picker_selected: usize,
    pub picker_state: PickerScanState,
    picker_cancel: Option<CancelToken>,
    picker_rx: Option<Receiver<PickerScanState>>,

    pub palette_query: String,
    pub palette_selected: usize,
    pub agent_preview: Option<LocalContextPreview>,

    pub search: SearchState,
    search_gen: u64,
    search_active_doc: Option<DocumentId>,
    search_active_rev: Option<Revision>,
    search_active_query: Option<String>,
    search_active_regex: Option<bool>,
    work_busy: Arc<AtomicBool>,
    search_deferred: bool,
    replace_deferred: bool,
    search_cancel: Option<CancelToken>,
    search_rx: Option<Receiver<SearchResult>>,

    pending_replace: Option<FrozenReplacePlan>,
    replace_gen: u64,
    replace_cancel: Option<CancelToken>,
    replace_rx: Option<Receiver<ReplacePlanResult>>,
}

impl OverlayController {
    pub fn new(workspace_root: PathBuf) -> Self {
        Self {
            kind: OverlayKind::None,
            session_epoch: 0,
            allow_file_switch: true,
            shortcuts: ShortcutConfig::default(),
            workspace_root,
            picker_policy: PickerPolicy::default(),
            picker_query: String::new(),
            picker_selected: 0,
            picker_state: PickerScanState::Idle,
            picker_cancel: None,
            picker_rx: None,
            palette_query: String::new(),
            palette_selected: 0,
            agent_preview: None,
            search: SearchState::new(),
            search_gen: 0,
            search_active_doc: None,
            search_active_rev: None,
            search_active_query: None,
            search_active_regex: None,
            work_busy: Arc::new(AtomicBool::new(false)),
            search_deferred: false,
            replace_deferred: false,
            search_cancel: None,
            search_rx: None,
            pending_replace: None,
            replace_gen: 0,
            replace_cancel: None,
            replace_rx: None,
        }
    }

    pub fn is_active(&self) -> bool {
        self.kind != OverlayKind::None
    }

    /// Cancel all in-flight background work and return focus to the editor.
    pub fn close(&mut self) {
        self.cancel_picker();
        self.cancel_search();
        self.cancel_replace();
        self.agent_preview = None;
        self.kind = OverlayKind::None;
    }

    pub fn cancel_picker(&mut self) {
        if let Some(tok) = self.picker_cancel.take() {
            tok.cancel();
        }
        self.picker_rx = None;
    }

    pub fn cancel_search(&mut self) {
        self.search_deferred = false;
        if let Some(tok) = self.search_cancel.take() {
            tok.cancel();
        }
        self.search_rx = None;
    }

    pub fn cancel_replace(&mut self) {
        self.replace_deferred = false;
        if let Some(tok) = self.replace_cancel.take() {
            tok.cancel();
        }
        self.replace_rx = None;
        self.pending_replace = None;
    }

    fn invalidate_search_results(&mut self) {
        self.search.matches.clear();
        self.search.selected = 0;
        self.search.scanned_revision = None;
        self.search_active_doc = None;
        self.search_active_rev = None;
        self.search_active_query = None;
        self.search_active_regex = None;
    }

    /// Open the bounded workspace file picker and start scanning off the event loop.
    pub fn open_file_picker(&mut self) {
        self.cancel_picker();
        self.picker_query.clear();
        self.picker_selected = 0;
        self.picker_state = PickerScanState::Scanning;
        self.kind = OverlayKind::FilePicker;

        let token = CancelToken::new();
        let worker_token = token.clone();
        let root = self.workspace_root.clone();
        let policy = self.picker_policy;
        let (tx, rx) = mpsc::channel();
        self.picker_cancel = Some(token);
        self.picker_rx = Some(rx);

        thread::spawn(move || {
            let state = scan_workspace_bounded(&root, &policy, &worker_token);
            let _ = tx.send(state);
        });
    }

    pub fn open_palette(&mut self) {
        self.palette_query.clear();
        self.palette_selected = 0;
        self.kind = OverlayKind::CommandPalette;
    }

    pub fn open_search(&mut self) {
        self.kind = OverlayKind::Search;
    }

    pub fn open_replace(&mut self) {
        self.cancel_replace();
        self.kind = OverlayKind::ReplaceQuery;
    }

    /// Trigger a non-blocking background search over an `O(1)` rope snapshot.
    ///
    /// Immediately clears stale matches and marks status as
    /// [`SearchStatus::Searching`] so Enter can never jump to old results.
    pub fn spawn_search(&mut self, session: &DocumentSession) {
        self.cancel_search();
        self.search_gen = self.search_gen.wrapping_add(1);
        let gen = self.search_gen;
        self.invalidate_search_results();

        let Ok(doc) = session.editor.document(session.document) else {
            self.search.status = SearchStatus::Error("Document unavailable".to_string());
            return;
        };
        let rev = doc.revision();
        let doc_id = session.document;
        if self.search.query.is_empty() {
            self.search.scanned_revision = Some(rev);
            self.search.status = SearchStatus::EmptyQuery;
            return;
        }

        self.search.status = SearchStatus::Searching;
        self.search_active_doc = Some(doc_id);
        self.search_active_rev = Some(rev);
        self.search_active_query = Some(self.search.query.clone());
        self.search_active_regex = Some(self.search.regex);
        if self.work_busy.swap(true, Ordering::AcqRel) {
            self.search_deferred = true;
            return;
        }
        let slot = WorkSlot(self.work_busy.clone());

        let rope_snapshot = doc.buffer().snapshot();
        let query = self.search.query.clone();
        let case_sensitive = self.search.case_sensitive;
        let regex = self.search.regex;
        let token = CancelToken::new();
        let worker_token = token.clone();
        let (tx, rx) = mpsc::channel();
        self.search_cancel = Some(token);
        self.search_rx = Some(rx);

        thread::spawn(move || {
            let _slot = slot;
            let buffer = TextBuffer::from_rope(rope_snapshot);
            let mut st = SearchState {
                query: query.clone(),
                case_sensitive,
                regex,
                ..SearchState::new()
            };
            st.run_on_buffer(&buffer, rev, DEFAULT_MAX_SEARCH_MATCHES, &worker_token);
            let _ = tx.send(SearchResult {
                gen,
                doc_id,
                revision: rev,
                query,
                state: st,
            });
        });
    }

    /// Start bounded, cancellable replace-all planning off the event thread.
    pub fn spawn_replace_plan(&mut self, session: &mut DocumentSession) {
        if session.viewport.readonly {
            session.status_message = Some("Read-only: replace disabled".to_string());
            self.close();
            return;
        }
        if self.search.query.is_empty() {
            self.search.status = SearchStatus::EmptyQuery;
            session.status_message = Some("Replace: empty query".to_string());
            return;
        }
        let Ok(doc) = session.editor.document(session.document) else {
            self.close();
            return;
        };

        self.cancel_search();
        self.cancel_replace();
        self.kind = OverlayKind::PlanningReplace;
        if self.work_busy.swap(true, Ordering::AcqRel) {
            self.replace_deferred = true;
            return;
        }
        let slot = WorkSlot(self.work_busy.clone());
        self.replace_gen = self.replace_gen.wrapping_add(1);
        let gen = self.replace_gen;
        let doc_id = session.document;
        let rev = doc.revision();
        let rope_snapshot = doc.buffer().snapshot();
        let query = self.search.query.clone();
        let replacement = self.search.replacement.clone();
        let case_sensitive = self.search.case_sensitive;
        let regex = self.search.regex;
        let token = CancelToken::new();
        let worker_token = token.clone();
        let (tx, rx) = mpsc::channel();
        self.replace_cancel = Some(token);
        self.replace_rx = Some(rx);
        self.kind = OverlayKind::PlanningReplace;

        thread::spawn(move || {
            let _slot = slot;
            let buffer = TextBuffer::from_rope(rope_snapshot);
            let outcome = plan_replace_mode(
                doc_id,
                &buffer,
                rev,
                &query,
                &replacement,
                case_sensitive,
                regex,
                DEFAULT_MAX_REPLACE_MATCHES,
                &worker_token,
            );
            let _ = tx.send(ReplacePlanResult {
                gen,
                doc_id,
                revision: rev,
                outcome,
            });
        });
    }

    /// Apply a frozen pending replace plan if the document and revision still match.
    pub fn regex_confirmation(&self) -> bool {
        self.pending_replace.as_ref().is_some_and(|plan| plan.regex)
    }

    pub fn confirm_pending_replace(&mut self, session: &mut DocumentSession) {
        let Some(plan) = self.pending_replace.take() else {
            self.close();
            return;
        };
        if session.viewport.readonly
            || plan.doc_id != session.document
            || plan.query != self.search.query
            || plan.replacement != self.search.replacement
            || plan.regex != self.search.regex
            || plan.case_sensitive != self.search.case_sensitive
        {
            session.status_message =
                Some("Replace cancelled: document or search changed/read-only".to_string());
            self.close();
            return;
        }
        let undo_hint = self.shortcuts.label_for(BoundCommand::Undo);
        match apply_frozen_replace_plan(&mut session.editor, &plan) {
            Ok(0) => {
                session.status_message = Some("Replace: no matches".to_string());
            }
            Ok(n) => {
                session.status_message =
                    Some(format!("Replaced {n} matches ({undo_hint} to undo)"));
                session.sync_caret_viewport();
            }
            Err(err) => {
                session.status_message =
                    Some(sanitize_control_chars(&format!("Replace failed: {err:?}")));
            }
        }
        self.close();
    }

    /// Drain completed background scan/search/replace-plan results without blocking.
    ///
    /// Discards stale results whose generation, document, revision, or query no
    /// longer matches the authoritative state, and handles disconnected workers.
    pub fn poll_background(&mut self, session: &mut DocumentSession) {
        if self.kind == OverlayKind::AgentContextPreview
            && self
                .agent_preview
                .as_ref()
                .is_none_or(|preview| !preview.is_current(session, &self.workspace_root))
        {
            self.close();
            session.status_message = Some("Context changed — preview closed; nothing sent".into());
        }
        if let Some(rx) = &self.picker_rx {
            match rx.try_recv() {
                Ok(state) => {
                    self.picker_state = state;
                    self.picker_rx = None;
                    self.picker_cancel = None;
                }
                Err(TryRecvError::Disconnected) => {
                    self.picker_state =
                        PickerScanState::Error("Workspace scan worker stopped".to_string());
                    self.picker_rx = None;
                    self.picker_cancel = None;
                }
                Err(TryRecvError::Empty) => {}
            }
        }

        if let Some(rx) = &self.search_rx {
            match rx.try_recv() {
                Ok(res) => {
                    let current_rev = session
                        .editor
                        .document(session.document)
                        .map(|d| d.revision())
                        .ok();
                    if res.gen == self.search_gen
                        && res.doc_id == session.document
                        && current_rev == Some(res.revision)
                        && res.query == self.search.query
                        && res.state.regex == self.search.regex
                        && res.state.case_sensitive == self.search.case_sensitive
                    {
                        self.search.matches = res.state.matches;
                        self.search.selected = res.state.selected;
                        self.search.scanned_revision = res.state.scanned_revision;
                        self.search.status = res.state.status;
                        self.search_active_doc = Some(res.doc_id);
                        self.search_active_rev = Some(res.revision);
                        self.search_active_query = Some(res.query);
                        self.search_active_regex = Some(res.state.regex);
                    } else if res.gen == self.search_gen {
                        self.invalidate_search_results();
                        self.search.status = SearchStatus::Cancelled;
                    }
                    self.search_rx = None;
                    self.search_cancel = None;
                }
                Err(TryRecvError::Disconnected) => {
                    self.invalidate_search_results();
                    self.search.status = SearchStatus::Error("Search worker stopped".to_string());
                    self.search_rx = None;
                    self.search_cancel = None;
                }
                Err(TryRecvError::Empty) => {}
            }
        }

        if let Some(rx) = &self.replace_rx {
            match rx.try_recv() {
                Ok(res) => {
                    self.replace_rx = None;
                    self.replace_cancel = None;
                    if res.gen != self.replace_gen {
                        return;
                    }
                    let current_rev = session
                        .editor
                        .document(session.document)
                        .map(|d| d.revision())
                        .ok();
                    if res.doc_id != session.document || current_rev != Some(res.revision) {
                        session.status_message =
                            Some("Replace cancelled: document changed".to_string());
                        self.close();
                        return;
                    }
                    match res.outcome {
                        Ok(plan) => {
                            let count = plan.count();
                            if count == 0 {
                                session.status_message = Some("Replace: no matches".to_string());
                                self.close();
                            } else if plan.regex || count >= REPLACE_CONFIRM_THRESHOLD {
                                self.pending_replace = Some(plan);
                                self.kind = OverlayKind::ConfirmReplaceAll { count };
                            } else {
                                self.pending_replace = Some(plan);
                                self.confirm_pending_replace(session);
                            }
                        }
                        Err(msg) => {
                            session.status_message = Some(sanitize_control_chars(&msg));
                            self.close();
                        }
                    }
                }
                Err(TryRecvError::Disconnected) => {
                    self.replace_rx = None;
                    self.replace_cancel = None;
                    session.status_message =
                        Some("Replace planner stopped unexpectedly".to_string());
                    self.close();
                }
                Err(TryRecvError::Empty) => {}
            }
        }
        if !self.work_busy.load(Ordering::Acquire) {
            if self.replace_deferred && self.kind == OverlayKind::PlanningReplace {
                self.spawn_replace_plan(session);
            } else if self.search_deferred
                && matches!(
                    self.kind,
                    OverlayKind::Search | OverlayKind::ReplaceQuery | OverlayKind::ReplaceWith
                )
            {
                self.spawn_search(session);
            }
        }
    }

    /// Jump editor selection/caret to the currently selected search match ONLY
    /// if the results belong to the current document, revision, and query.
    pub fn jump_to_selected_match(&mut self, session: &mut DocumentSession) -> bool {
        if !matches!(self.search.status, SearchStatus::Matches { .. }) {
            return false;
        }
        let current_rev = session
            .editor
            .document(session.document)
            .map(|d| d.revision())
            .ok();
        if self.search_active_doc != Some(session.document)
            || self.search_active_rev != current_rev
            || self.search_active_query.as_deref() != Some(self.search.query.as_str())
            || self.search_active_regex != Some(self.search.regex)
        {
            return false;
        }
        let Some(m) = self.search.matches.get(self.search.selected) else {
            return false;
        };
        let _ = session.editor.dispatch(
            session.view,
            Command::SetSelection(Selection::new(m.range.start, m.range.end)),
        );
        session.sync_caret_viewport();
        self.search.selected = (self.search.selected + 1) % self.search.matches.len();
        true
    }

    /// Attempt to open the selected file from the picker, preserving any dirty
    /// edits and revalidating path containment/symlinks at open time.
    pub fn open_selected_picker_entry(
        &mut self,
        session: &mut DocumentSession,
        fs: &dyn FileSystem,
    ) {
        if !self.allow_file_switch {
            session.status_message =
                Some("File switching disabled in single-document recovery mode".into());
            self.close();
            return;
        }
        if session.is_dirty() {
            let save_hint = self.shortcuts.label_for(BoundCommand::Save);
            session.status_message = Some(format!(
                "Unsaved changes — save ({save_hint}) or discard before switching"
            ));
            self.close();
            return;
        }
        let PickerScanState::Entries { items, .. } = &self.picker_state else {
            return;
        };
        let filtered = filter_picker_entries(items, &self.picker_query);
        let Some(entry) = filtered.get(self.picker_selected) else {
            return;
        };
        let path_str = match validate_picker_open_path(
            &self.workspace_root,
            &entry.full_path,
            &self.picker_policy,
        ) {
            Ok(p) => p,
            Err(msg) => {
                session.status_message = Some(msg);
                self.close();
                return;
            }
        };
        let width = session.viewport.width;
        let height = session.viewport.height;
        let ro = session.requested_readonly;
        let canonical_root = match std::fs::canonicalize(&self.workspace_root) {
            Ok(path) => path,
            Err(_) => {
                session.status_message = Some("Workspace unavailable".into());
                self.close();
                return;
            }
        };
        match DocumentSession::open_workspace_file(
            fs,
            &canonical_root,
            &path_str,
            HistoryLimits::default(),
            width,
            height,
            ro,
        ) {
            Ok(mut next) => {
                next.status_message = Some(format!("Opened {}", entry.display_path));
                next.local_clipboard = std::mem::take(&mut session.local_clipboard);
                *session = next;
                self.session_epoch = self.session_epoch.wrapping_add(1);
                self.close();
            }
            Err(axon_core::PersistenceError::Load(LoadError::TooLarge { .. })) => {
                session.status_message =
                    Some("Large file: open directly with axon PATH (picker limit 8 MiB)".into());
                self.close();
            }
            Err(err) => {
                session.status_message = Some(sanitize_control_chars(&format!(
                    "Open failed ({}): {err:?}",
                    entry.display_path
                )));
                self.close();
            }
        }
    }

    /// Execute the selected command-palette item, returning focus to the editor
    /// or opening the target overlay.
    pub fn run_selected_palette_command(
        &mut self,
        session: &mut DocumentSession,
        fs: &mut dyn FileSystem,
    ) {
        let filtered = filter_palette_with_config(&self.palette_query, &self.shortcuts);
        let Some(entry) = filtered.get(self.palette_selected) else {
            self.close();
            return;
        };
        match entry.command {
            PaletteCommand::OpenFilePicker => self.open_file_picker(),
            PaletteCommand::OpenSearch => {
                self.open_search();
                self.spawn_search(session);
            }
            PaletteCommand::OpenReplace => {
                self.open_replace();
                self.spawn_search(session);
            }
            PaletteCommand::PreviewAgentContext => {
                self.close();
                match LocalContextPreview::capture(session, &self.workspace_root) {
                    Ok(preview) => {
                        self.agent_preview = Some(preview);
                        self.kind = OverlayKind::AgentContextPreview;
                        session.status_message =
                            Some("Local preview — no agent connected; nothing sent".into());
                    }
                    Err(message) => session.status_message = Some(message.into()),
                }
            }
            PaletteCommand::CopyLocal => {
                self.close();
                session.apply_action(EditorAction::CopyLocal, fs);
            }
            PaletteCommand::CutLocal => {
                self.close();
                session.apply_action(EditorAction::CutLocal, fs);
            }
            PaletteCommand::PasteLocal => {
                self.close();
                session.apply_action(EditorAction::PasteLocal, fs);
            }
            PaletteCommand::Save => {
                self.close();
                session.apply_action(EditorAction::Save, fs);
            }
            PaletteCommand::Undo => {
                self.close();
                session.apply_action(EditorAction::Undo, fs);
            }
            PaletteCommand::Redo => {
                self.close();
                session.apply_action(EditorAction::Redo, fs);
            }
            PaletteCommand::Quit => {
                self.close();
                session.apply_action(EditorAction::Quit, fs);
            }
        }
    }

    /// Return `true` only when the active overlay's confirmation/selection row
    /// is actually visible at `(max_cols, max_rows)` (excluding the bottom status bar).
    pub fn can_confirm_overlay(&self, max_cols: usize, max_rows: usize) -> bool {
        match self.kind {
            OverlayKind::ConfirmReplaceAll { count } => {
                if self.pending_replace.as_ref().is_some_and(|p| p.regex) {
                    return max_cols >= 60 && max_rows >= 4;
                }
                let min_msg = format!("Replace {count}? Y/Enter Esc");
                max_rows >= 2 && max_cols >= min_msg.width()
            }
            OverlayKind::ReplaceQuery | OverlayKind::ReplaceWith => max_rows >= 3 && max_cols >= 12,
            OverlayKind::FilePicker | OverlayKind::CommandPalette => max_rows >= 3 && max_cols >= 6,
            OverlayKind::AgentContextPreview => false,
            _ => max_rows >= 2 && max_cols >= 4,
        }
    }

    /// Produce a clipped, control-sanitized render description using a default
    /// 7-row panel budget.
    pub fn build_view(&self, max_cols: usize) -> Option<OverlayView> {
        self.build_view_for_size(max_cols, 7)
    }

    /// Produce a clipped, control-sanitized render description that fits within
    /// `(max_cols, max_rows)` and keeps `selected_row` scrolled into view.
    pub fn build_view_for_size(&self, max_cols: usize, max_rows: usize) -> Option<OverlayView> {
        if self.kind == OverlayKind::None || max_cols == 0 || max_rows == 0 {
            return None;
        }
        let clip = |s: &str| {
            let safe = sanitize_control_chars(s);
            expand_and_clip_line(&safe, 0, max_cols, 4).0
        };
        let list_window = max_rows.saturating_sub(2).min(5);

        match self.kind {
            OverlayKind::None => None,
            OverlayKind::FilePicker => {
                let mut rows = vec![clip(&format!("Filter: {}", self.picker_query))];
                let mut selected_row = None;
                let mut title = "Open file (Enter open, Esc cancel)".to_owned();
                match &self.picker_state {
                    PickerScanState::Idle | PickerScanState::Scanning => {
                        rows.push(clip("Scanning workspace... (Esc cancel)"));
                    }
                    PickerScanState::Empty => {
                        rows.push(clip("Workspace is empty (Esc close)"));
                    }
                    PickerScanState::Cancelled => {
                        rows.push(clip("Scan cancelled (Esc close)"));
                    }
                    PickerScanState::Error(msg) => {
                        rows.push(clip(&format!("Scan error: {msg}")));
                    }
                    PickerScanState::Entries {
                        items,
                        truncated,
                        skipped,
                    } => {
                        if skipped.any() || *truncated {
                            let mut suffix = format!(
                                "Skipped: {} oversized, {} non-text, {} unreadable",
                                skipped.oversized, skipped.non_text, skipped.unreadable
                            );
                            if *truncated {
                                suffix.push_str(if skipped.byte_budget_exhausted {
                                    " | byte scan capped"
                                } else {
                                    " | scan capped"
                                });
                            }
                            title = format!("Open file | Enter/Esc | {suffix}");
                        }
                        let filtered = filter_picker_entries(items, &self.picker_query);
                        if filtered.is_empty() {
                            rows.push(clip("No matching files"));
                        } else if list_window == 0 {
                            rows.push(clip("Resize to view files"));
                        } else {
                            let start = self
                                .picker_selected
                                .saturating_add(1)
                                .saturating_sub(list_window);
                            for (i, entry) in
                                filtered.iter().enumerate().skip(start).take(list_window)
                            {
                                let marker = if i == self.picker_selected {
                                    selected_row = Some(rows.len());
                                    "> "
                                } else {
                                    "  "
                                };
                                rows.push(clip(&format!("{marker}{}", entry.display_path)));
                            }
                            if *truncated && rows.len() + 1 < max_rows {
                                rows.push(clip(&format!(
                                    "(scan capped at {} files — open narrower workspace)",
                                    items.len()
                                )));
                            }
                        }
                    }
                }
                Some(OverlayView {
                    title: clip(&title),
                    rows,
                    selected_row,
                })
            }
            OverlayKind::CommandPalette => {
                let filtered = filter_palette_with_config(&self.palette_query, &self.shortcuts);
                let mut rows = vec![clip(&format!("> {}", self.palette_query))];
                let mut selected_row = None;
                if filtered.is_empty() {
                    rows.push(clip("No matching commands"));
                } else if list_window == 0 {
                    rows.push(clip("Resize to view commands"));
                } else {
                    let start = self
                        .palette_selected
                        .saturating_add(1)
                        .saturating_sub(list_window);
                    for (i, entry) in filtered.iter().enumerate().skip(start).take(list_window) {
                        let marker = if i == self.palette_selected {
                            selected_row = Some(rows.len());
                            "> "
                        } else {
                            "  "
                        };
                        let shortcut = entry.shortcut_label(&self.shortcuts);
                        let label = if shortcut.is_empty() {
                            format!("{marker}{}", entry.label)
                        } else {
                            format!("{marker}{} ({shortcut})", entry.label)
                        };
                        rows.push(clip(&label));
                    }
                }
                Some(OverlayView {
                    title: clip("Command palette (Enter run, Esc cancel)"),
                    rows,
                    selected_row,
                })
            }
            OverlayKind::AgentContextPreview => {
                let preview = self.agent_preview.as_ref()?;
                let (row, total, left) = preview.position(max_cols);
                let mut rows = vec![clip(&format!(
                    "Local only | nothing sent | {row}/{total}, col {left}"
                ))];
                rows.extend(
                    preview
                        .rows(max_cols, max_rows)
                        .into_iter()
                        .map(|row| clip(&row)),
                );
                Some(OverlayView {
                    title: clip("Context preview (↑↓ PgUp/PgDn ←→ Esc)"),
                    rows,
                    selected_row: None,
                })
            }
            OverlayKind::Search => {
                let status_line = format_search_status(&self.search.status);
                Some(OverlayView {
                    title: clip(if self.search.regex {
                        "Search [Regex] (F3 mode, Enter next, Esc)"
                    } else {
                        "Search [Literal] (F3 mode, Enter next, Esc)"
                    }),
                    rows: vec![
                        clip(&format!("Find: {}", self.search.query)),
                        clip(&status_line),
                    ],
                    selected_row: None,
                })
            }
            OverlayKind::ReplaceQuery | OverlayKind::ReplaceWith => {
                let find_mark = if self.kind == OverlayKind::ReplaceQuery {
                    "> "
                } else {
                    "  "
                };
                let repl_mark = if self.kind == OverlayKind::ReplaceWith {
                    "> "
                } else {
                    "  "
                };
                let status_line = format_search_status(&self.search.status);
                let mut rows = Vec::new();
                let selected_row;
                if self.kind == OverlayKind::ReplaceWith && max_rows == 2 {
                    selected_row = Some(0);
                    rows.push(clip(&format!(
                        "{repl_mark}With: {}",
                        self.search.replacement
                    )));
                } else {
                    rows.push(clip(&format!("{find_mark}Find: {}", self.search.query)));
                    rows.push(clip(&format!(
                        "{repl_mark}With: {}",
                        self.search.replacement
                    )));
                    rows.push(clip(&status_line));
                    selected_row = Some(if self.kind == OverlayKind::ReplaceQuery {
                        0
                    } else {
                        1
                    });
                }
                Some(OverlayView {
                    title: clip(if self.search.regex {
                        "Replace [Regex] (F3 mode, Tab field, Enter review, Esc)"
                    } else {
                        "Replace [Literal] (F3 mode, Tab field, Enter apply all, Esc)"
                    }),
                    rows,
                    selected_row,
                })
            }
            OverlayKind::PlanningReplace => Some(OverlayView {
                title: clip("Replace (Esc cancel)"),
                rows: vec![clip("Planning replacements...")],
                selected_row: None,
            }),
            OverlayKind::ConfirmReplaceAll { count } => {
                if let Some(plan) = self.pending_replace.as_ref().filter(|p| p.regex) {
                    let examples = plan.examples.len().min(max_rows.saturating_sub(3));
                    let mut rows = vec![clip(&format!(
                        "{count} matches · first {examples} examples (clipped) · one undo group"
                    ))];
                    for (before, after) in plan.examples.iter().take(examples) {
                        rows.push(clip(&format!("- {before}  + {after}")));
                    }
                    rows.push(clip("Y apply exact regex plan · Esc/N cancel"));
                    return Some(OverlayView {
                        title: clip("Regex replace preview"),
                        rows,
                        selected_row: None,
                    });
                }
                let msg = format!("Replace {count} matches? [Y/Enter] Yes  [Esc/N] Cancel");
                let compact = format!("Replace {count}? Y/Enter Esc");
                let line = if msg.width() <= max_cols {
                    msg
                } else {
                    compact
                };
                Some(OverlayView {
                    title: clip("Confirm bulk replace"),
                    rows: vec![clip(&line)],
                    selected_row: None,
                })
            }
        }
    }

    /// Access helper for tests inspecting filtered picker entries.
    pub fn picker_entries(&self) -> &[PickerEntry] {
        match &self.picker_state {
            PickerScanState::Entries { items, .. } => items,
            _ => &[],
        }
    }
}

fn format_search_status(status: &SearchStatus) -> String {
    match status {
        SearchStatus::Idle => "Type query to search".to_string(),
        SearchStatus::Searching => "Searching...".to_string(),
        SearchStatus::EmptyQuery => "Empty query".to_string(),
        SearchStatus::Matches {
            count,
            capped: true,
        } => format!("{count}+ matches (capped)"),
        SearchStatus::Matches {
            count,
            capped: false,
        } => format!("{count} matches"),
        SearchStatus::NoMatches => "No matches".to_string(),
        SearchStatus::Cancelled => "Search cancelled".to_string(),
        SearchStatus::Error(msg) => sanitize_control_chars(&format!("Error: {msg}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axon_platform::memory::MemoryFileSystem;
    use std::time::{Duration, Instant};

    fn wait_for_replace_idle(overlays: &mut OverlayController, session: &mut DocumentSession) {
        let deadline = Instant::now() + Duration::from_secs(3);
        while overlays.replace_rx.is_some() && Instant::now() < deadline {
            overlays.poll_background(session);
            thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn dirty_document_survives_picker_open_attempt() {
        let mut fs = MemoryFileSystem::new();
        fs.seed_file("a.txt", b"alpha\n".to_vec());
        fs.seed_file("b.txt", b"beta\n".to_vec());

        let mut session = DocumentSession::open_from_fs(
            &fs,
            "a.txt",
            None,
            HistoryLimits::default(),
            80,
            24,
            false,
        )
        .expect("open");
        session.apply_action(EditorAction::Insert("!".to_string()), &mut fs);
        assert!(session.is_dirty());

        let mut overlays = OverlayController::new(PathBuf::from("."));
        overlays.picker_state = PickerScanState::Entries {
            items: vec![PickerEntry {
                display_path: "b.txt".to_string(),
                full_path: PathBuf::from("b.txt"),
            }],
            truncated: false,
            skipped: crate::picker::PickerSkips::default(),
        };
        overlays.open_selected_picker_entry(&mut session, &fs);
        assert_eq!(session.saved.path, "a.txt");
        assert!(session.is_dirty());
        assert!(session
            .status_message
            .as_deref()
            .unwrap_or("")
            .contains("Unsaved changes"));
    }

    #[test]
    fn spawn_search_invalidates_stale_results_and_blocks_stale_jump() {
        let mut fs = MemoryFileSystem::new();
        fs.seed_file("s.txt", b"alpha beta\n".to_vec());
        let mut session = DocumentSession::open_from_fs(
            &fs,
            "s.txt",
            None,
            HistoryLimits::default(),
            80,
            24,
            false,
        )
        .expect("open");

        let mut overlays = OverlayController::new(PathBuf::from("."));
        let rev = session
            .editor
            .document(session.document)
            .unwrap()
            .revision();
        // Inject an older completed search result.
        overlays.search.query = "alpha".to_string();
        overlays.search.matches = vec![axon_core::SearchMatch {
            range: 0..5,
            matched: "alpha".to_string(),
        }];
        overlays.search.status = SearchStatus::Matches {
            count: 1,
            capped: false,
        };
        overlays.search_active_doc = Some(session.document);
        overlays.search_active_rev = Some(rev);
        overlays.search_active_query = Some("alpha".to_string());

        // Inject a delayed worker channel carrying an old generation result.
        let (tx, rx) = mpsc::channel();
        overlays.search_gen = 5;
        overlays.search_rx = Some(rx);
        let _ = tx.send(SearchResult {
            gen: 4, // stale generation!
            doc_id: session.document,
            revision: rev,
            query: "alpha".to_string(),
            state: SearchState::new(),
        });

        // Updating query clears old results and blocks jump until new scan completes.
        overlays.search.query = "beta".to_string();
        overlays.search.status = SearchStatus::Searching;
        overlays.invalidate_search_results();
        assert!(overlays.search.matches.is_empty());
        assert!(!overlays.jump_to_selected_match(&mut session));

        // Disconnected worker surfaces an error instead of silently hanging.
        let (tx2, rx2) = mpsc::channel::<SearchResult>();
        drop(tx2);
        overlays.search_rx = Some(rx2);
        overlays.poll_background(&mut session);
        assert!(matches!(overlays.search.status, SearchStatus::Error(_)));
    }

    #[test]
    fn async_bulk_replace_confirms_single_undo_and_refuses_above_500() {
        let mut fs = MemoryFileSystem::new();
        fs.seed_file("m.txt", b"x x x x x x\n".to_vec());
        let mut session = DocumentSession::open_from_fs(
            &fs,
            "m.txt",
            None,
            HistoryLimits::default(),
            80,
            24,
            false,
        )
        .expect("open");

        let mut overlays = OverlayController::new(PathBuf::from("."));
        overlays.search.query = "x".to_string();
        overlays.search.replacement = "Y".to_string();

        // Starts async planning without mutating.
        overlays.spawn_replace_plan(&mut session);
        assert_eq!(overlays.kind, OverlayKind::PlanningReplace);
        wait_for_replace_idle(&mut overlays, &mut session);
        assert_eq!(overlays.kind, OverlayKind::ConfirmReplaceAll { count: 6 });
        assert_eq!(
            session.editor.document(session.document).expect("d").text(),
            "x x x x x x\n"
        );

        // Confirm applies single transaction; one undo restores all 6.
        overlays.confirm_pending_replace(&mut session);
        assert_eq!(overlays.kind, OverlayKind::None);
        assert_eq!(
            session.editor.document(session.document).expect("d").text(),
            "Y Y Y Y Y Y\n"
        );
        session.apply_action(EditorAction::Undo, &mut fs);
        assert_eq!(
            session.editor.document(session.document).expect("d").text(),
            "x x x x x x\n"
        );

        // Narrow terminal blocks destructive confirm.
        overlays.kind = OverlayKind::ConfirmReplaceAll { count: 6 };
        assert!(!overlays.can_confirm_overlay(10, 5));
        assert!(!overlays.can_confirm_overlay(60, 1));
        assert!(overlays.can_confirm_overlay(60, 3));

        // > 500 matches refused explicitly without edits.
        let big = "a ".repeat(DEFAULT_MAX_REPLACE_MATCHES + 10);
        fs.seed_file("big.txt", big.as_bytes().to_vec());
        let mut big_session = DocumentSession::open_from_fs(
            &fs,
            "big.txt",
            None,
            HistoryLimits::default(),
            80,
            24,
            false,
        )
        .expect("open big");
        overlays.search.query = "a".to_string();
        overlays.search.replacement = "Z".to_string();
        overlays.spawn_replace_plan(&mut big_session);
        wait_for_replace_idle(&mut overlays, &mut big_session);
        assert_eq!(overlays.kind, OverlayKind::None);
        assert!(big_session
            .status_message
            .as_deref()
            .unwrap_or("")
            .contains("more than 500"));
        assert_eq!(
            big_session
                .editor
                .document(big_session.document)
                .expect("d")
                .text(),
            big
        );
    }

    #[test]
    fn build_view_for_size_keeps_selected_row_visible_in_short_panel() {
        let mut overlays = OverlayController::new(PathBuf::from("."));
        overlays.open_palette();
        overlays.palette_selected = filter_palette_with_config("", &overlays.shortcuts)
            .iter()
            .position(|entry| entry.command == PaletteCommand::Quit)
            .expect("Quit entry");
        let view = overlays.build_view_for_size(60, 3).expect("view");
        assert!(view.selected_row.is_some());
        let sel = view.selected_row.unwrap();
        assert!(sel < view.rows.len());
        assert!(view.rows[sel].contains("Quit"));
    }

    #[test]
    fn stale_agent_preview_is_closed_on_revision_change() {
        let mut fs = MemoryFileSystem::new();
        fs.seed_file("doc.txt", b"selected data".to_vec());
        let mut session = DocumentSession::open_from_fs(
            &fs,
            "doc.txt",
            None,
            HistoryLimits::default(),
            80,
            24,
            false,
        )
        .unwrap();
        session
            .editor
            .dispatch(session.view, Command::SetSelection(Selection::new(0, 8)))
            .unwrap();
        let mut overlays = OverlayController::new(PathBuf::from("."));
        overlays.open_palette();
        overlays.palette_query = "preview agent".into();
        overlays.run_selected_palette_command(&mut session, &mut fs);
        assert_eq!(overlays.kind, OverlayKind::AgentContextPreview);
        session.apply_action(EditorAction::Insert("changed".into()), &mut fs);
        let changed = session.editor.document(session.document).unwrap().text();
        overlays.poll_background(&mut session);
        assert_eq!(overlays.kind, OverlayKind::None);
        assert!(overlays.agent_preview.is_none());
        assert_eq!(
            session.editor.document(session.document).unwrap().text(),
            changed
        );
        assert!(session
            .status_message
            .as_deref()
            .unwrap()
            .contains("Context changed"));
    }

    #[test]
    fn escape_closes_overlay_and_cancels_in_flight_scan() {
        let mut overlays = OverlayController::new(PathBuf::from("."));
        let tok = CancelToken::new();
        overlays.picker_cancel = Some(tok.clone());
        overlays.kind = OverlayKind::FilePicker;
        overlays.close();
        assert!(!overlays.is_active());
        assert!(tok.is_cancelled());
    }
}
