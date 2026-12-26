//! M2.2 non-blocking overlay controller for file picker, command palette,
//! cancellable search, and single-transaction replace-all (issue #9).
//!
//! Keeps `DocumentSession` focused on the authoritative editor buffer while
//! overlays run bounded workspace scans and `O(1)` rope-snapshot searches on
//! background threads with cooperative [`CancelToken`] cancellation.

use crate::keymap::ShortcutConfig;
use crate::palette::{filter_palette, PaletteCommand};
use crate::picker::{
    filter_picker_entries, scan_workspace_bounded, PickerEntry, PickerPolicy, PickerScanState,
};
use crate::search_ui::{
    apply_replace_all_single_tx, SearchState, SearchStatus, DEFAULT_MAX_SEARCH_MATCHES,
};
use crate::viewport::{
    expand_and_clip_line, sanitize_control_chars, DocumentSession, EditorAction,
};
use axon_core::{CancelToken, Command, HistoryLimits, Revision, Selection, TextBuffer};
use axon_platform::FileSystem;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver};
use std::thread;
use unicode_width::UnicodeWidthStr;

/// Active M2.2 overlay above the normal editor surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OverlayKind {
    #[default]
    None,
    FilePicker,
    CommandPalette,
    Search,
    ReplaceQuery,
    ReplaceWith,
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

struct SearchResult {
    revision: Revision,
    state: SearchState,
}

/// Stateful controller owning M2.2 overlays and background worker channels.
pub struct OverlayController {
    pub kind: OverlayKind,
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

    pub search: SearchState,
    search_cancel: Option<CancelToken>,
    search_rx: Option<Receiver<SearchResult>>,
}

impl OverlayController {
    pub fn new(workspace_root: PathBuf) -> Self {
        Self {
            kind: OverlayKind::None,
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
            search: SearchState::new(),
            search_cancel: None,
            search_rx: None,
        }
    }

    pub fn is_active(&self) -> bool {
        self.kind != OverlayKind::None
    }

    /// Cancel all in-flight background work and return focus to the editor.
    pub fn close(&mut self) {
        self.cancel_picker();
        self.cancel_search();
        self.kind = OverlayKind::None;
    }

    pub fn cancel_picker(&mut self) {
        if let Some(tok) = self.picker_cancel.take() {
            tok.cancel();
        }
        self.picker_rx = None;
    }

    pub fn cancel_search(&mut self) {
        if let Some(tok) = self.search_cancel.take() {
            tok.cancel();
        }
        self.search_rx = None;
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
        self.kind = OverlayKind::ReplaceQuery;
    }

    /// Trigger a non-blocking background search over an `O(1)` rope snapshot.
    pub fn spawn_search(&mut self, session: &DocumentSession) {
        self.cancel_search();
        let Ok(doc) = session.editor.document(session.document) else {
            return;
        };
        let rev = doc.revision();
        if self.search.query.is_empty() {
            self.search.matches.clear();
            self.search.selected = 0;
            self.search.scanned_revision = Some(rev);
            self.search.status = SearchStatus::EmptyQuery;
            return;
        }
        let rope_snapshot = doc.buffer().snapshot();
        let query = self.search.query.clone();
        let case_sensitive = self.search.case_sensitive;
        let token = CancelToken::new();
        let worker_token = token.clone();
        let (tx, rx) = mpsc::channel();
        self.search_cancel = Some(token);
        self.search_rx = Some(rx);

        thread::spawn(move || {
            let buffer = TextBuffer::from_rope(rope_snapshot);
            let mut st = SearchState {
                query,
                case_sensitive,
                ..SearchState::new()
            };
            st.run_on_buffer(&buffer, rev, DEFAULT_MAX_SEARCH_MATCHES, &worker_token);
            let _ = tx.send(SearchResult {
                revision: rev,
                state: st,
            });
        });
    }

    /// Drain completed background scan/search results without blocking.
    ///
    /// Discards stale search results whose revision no longer matches the
    /// authoritative document.
    pub fn poll_background(&mut self, session: &mut DocumentSession) {
        if let Some(rx) = &self.picker_rx {
            if let Ok(state) = rx.try_recv() {
                self.picker_state = state;
                self.picker_rx = None;
                self.picker_cancel = None;
            }
        }
        if let Some(rx) = &self.search_rx {
            if let Ok(res) = rx.try_recv() {
                let current_rev = session
                    .editor
                    .document(session.document)
                    .map(|d| d.revision())
                    .ok();
                if current_rev == Some(res.revision) {
                    self.search.matches = res.state.matches;
                    self.search.selected = res.state.selected;
                    self.search.scanned_revision = res.state.scanned_revision;
                    self.search.status = res.state.status;
                }
                self.search_rx = None;
                self.search_cancel = None;
            }
        }
    }

    /// Jump editor selection/caret to the currently selected search match.
    pub fn jump_to_selected_match(&self, session: &mut DocumentSession) {
        let Some(m) = self.search.matches.get(self.search.selected) else {
            return;
        };
        let _ = session.editor.dispatch(
            session.view,
            Command::SetSelection(Selection::new(m.range.start, m.range.end)),
        );
        session.sync_caret_viewport();
    }

    /// Apply replace-all as a single revision-checked transaction, gating large
    /// replacements behind [`OverlayKind::ConfirmReplaceAll`].
    pub fn request_replace_all(&mut self, session: &mut DocumentSession, confirmed: bool) {
        if session.viewport.readonly {
            session.status_message = Some("Read-only: replace disabled".to_string());
            self.close();
            return;
        }
        let Ok(doc) = session.editor.document(session.document) else {
            self.close();
            return;
        };
        let rev = doc.revision();
        let cancel = CancelToken::new();
        self.search
            .run_on_buffer(doc.buffer(), rev, DEFAULT_MAX_SEARCH_MATCHES, &cancel);

        if !confirmed {
            if let Some(count) = self.search.needs_bulk_confirm() {
                self.kind = OverlayKind::ConfirmReplaceAll { count };
                return;
            }
        }

        let res = apply_replace_all_single_tx(
            &mut session.editor,
            session.document,
            rev,
            &self.search.query,
            &self.search.replacement,
            self.search.case_sensitive,
            &cancel,
        );
        match res {
            Ok(0) => {
                session.status_message = Some("Replace: no matches".to_string());
            }
            Ok(n) => {
                session.status_message = Some(format!("Replaced {n} matches (Ctrl+Z to undo)"));
                session.sync_caret_viewport();
            }
            Err(err) => {
                session.status_message =
                    Some(sanitize_control_chars(&format!("Replace failed: {err:?}")));
            }
        }
        self.close();
    }

    /// Attempt to open the selected file from the picker, preserving any dirty
    /// edits instead of silently discarding them.
    pub fn open_selected_picker_entry(
        &mut self,
        session: &mut DocumentSession,
        fs: &dyn FileSystem,
    ) {
        if session.is_dirty() {
            session.status_message =
                Some("Unsaved changes — save (Ctrl+S) or discard before switching".to_string());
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
        let path_str = entry.full_path.to_string_lossy().to_string();
        let width = session.viewport.width;
        let height = session.viewport.height;
        let ro = session.viewport.readonly;
        match DocumentSession::open_from_fs(
            fs,
            &path_str,
            None,
            HistoryLimits::default(),
            width,
            height,
            ro,
        ) {
            Ok(mut next) => {
                next.status_message = Some(format!("Opened {}", entry.display_path));
                *session = next;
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
        let filtered = filter_palette(&self.palette_query);
        let Some(entry) = filtered.get(self.palette_selected) else {
            self.close();
            return;
        };
        match entry.command {
            PaletteCommand::OpenFilePicker => self.open_file_picker(),
            PaletteCommand::OpenSearch => self.open_search(),
            PaletteCommand::OpenReplace => self.open_replace(),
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

    /// Produce a clipped, control-sanitized render description for the active overlay.
    pub fn build_view(&self, max_cols: usize) -> Option<OverlayView> {
        if self.kind == OverlayKind::None || max_cols == 0 {
            return None;
        }
        let clip = |s: &str| {
            let safe = sanitize_control_chars(s);
            expand_and_clip_line(&safe, 0, max_cols, 4).0
        };

        match self.kind {
            OverlayKind::None => None,
            OverlayKind::FilePicker => {
                let mut rows = vec![clip(&format!("Filter: {}", self.picker_query))];
                let mut selected_row = None;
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
                    PickerScanState::Entries { items, truncated } => {
                        let filtered = filter_picker_entries(items, &self.picker_query);
                        if filtered.is_empty() {
                            rows.push(clip("No matching files"));
                        } else {
                            let start = self.picker_selected.saturating_sub(2);
                            for (i, entry) in filtered.iter().enumerate().skip(start).take(5) {
                                let marker = if i == self.picker_selected {
                                    selected_row = Some(rows.len());
                                    "> "
                                } else {
                                    "  "
                                };
                                rows.push(clip(&format!("{marker}{}", entry.display_path)));
                            }
                            if *truncated {
                                rows.push(clip(&format!(
                                    "(capped at {} files — narrow filter)",
                                    items.len()
                                )));
                            }
                        }
                    }
                }
                Some(OverlayView {
                    title: clip("Open file (Enter open, Esc cancel)"),
                    rows,
                    selected_row,
                })
            }
            OverlayKind::CommandPalette => {
                let filtered = filter_palette(&self.palette_query);
                let mut rows = vec![clip(&format!("> {}", self.palette_query))];
                let mut selected_row = None;
                if filtered.is_empty() {
                    rows.push(clip("No matching commands"));
                } else {
                    let start = self.palette_selected.saturating_sub(2);
                    for (i, entry) in filtered.iter().enumerate().skip(start).take(5) {
                        let marker = if i == self.palette_selected {
                            selected_row = Some(rows.len());
                            "> "
                        } else {
                            "  "
                        };
                        let label = format!("{marker}{} ({})", entry.label, entry.shortcut);
                        rows.push(clip(&label));
                    }
                }
                Some(OverlayView {
                    title: clip("Command palette (Enter run, Esc cancel)"),
                    rows,
                    selected_row,
                })
            }
            OverlayKind::Search => {
                let status_line = format_search_status(&self.search.status);
                Some(OverlayView {
                    title: clip("Search (Enter next, Esc cancel)"),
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
                Some(OverlayView {
                    title: clip("Replace (Tab field, Enter apply all, Esc cancel)"),
                    rows: vec![
                        clip(&format!("{find_mark}Find: {}", self.search.query)),
                        clip(&format!("{repl_mark}With: {}", self.search.replacement)),
                        clip(&status_line),
                    ],
                    selected_row: Some(if self.kind == OverlayKind::ReplaceQuery {
                        0
                    } else {
                        1
                    }),
                })
            }
            OverlayKind::ConfirmReplaceAll { count } => {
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
        };
        overlays.open_selected_picker_entry(&mut session, &fs);
        // Dirty buffer 'a.txt' MUST survive!
        assert_eq!(session.saved.path, "a.txt");
        assert!(session.is_dirty());
        assert!(session
            .status_message
            .as_deref()
            .unwrap_or("")
            .contains("Unsaved changes"));
    }

    #[test]
    fn bulk_replace_requires_confirm_and_is_single_undo() {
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

        // 6 matches >= threshold (5) -> enters ConfirmReplaceAll without mutating!
        overlays.request_replace_all(&mut session, false);
        assert_eq!(overlays.kind, OverlayKind::ConfirmReplaceAll { count: 6 });
        assert_eq!(
            session.editor.document(session.document).expect("d").text(),
            "x x x x x x\n"
        );

        // Confirm applies single transaction; one undo restores all 6!
        overlays.request_replace_all(&mut session, true);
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
