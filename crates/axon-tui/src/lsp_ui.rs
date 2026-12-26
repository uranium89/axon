//! Native opt-in LSP UI controller and bounded background worker (issue #11 / AX-010).
//!
//! Security & reliability invariants:
//! - Never auto-spawns on opening a file. Requires **both** an explicit trusted
//!   analyzer binary path (`AXON_LSP_BIN`) and an explicit trusted workspace root
//!   (`AXON_LSP_ROOT`) that canonically contains the active document, plus an
//!   explicit user action (`F6` to start/stop, `F7` to restart).
//! - All LSP I/O runs on a dedicated worker thread with bounded channels and
//!   cooperative cancellation; the render/event loop never blocks.
//! - Uses an LF-normalized shadow copy for `axon-lsp` with exact bidirectional
//!   byte offset mapping so CRLF documents are never mutated.
//! - Discards stale responses/diagnostics whose `(doc_id, revision, generation)`
//!   no longer matches the authoritative buffer.
//! - Restart kills/reaps the previous analyzer child, spawns a **new PID**,
//!   re-opens the current dirty buffer at its current revision, and preserves
//!   text, cursor, selection, undo history, and terminal state.

use crate::viewport::{sanitize_control_chars, DocumentSession};
use axon_core::{Command, DocumentId, Revision, Selection};
use axon_lsp::{
    parse_completions, parse_definition_for_doc, parse_diagnostics_for_doc, path_to_file_uri,
    Client, LspCompletionItem, LspDiagnostic, LspSeverity, MAX_COMPLETION_ITEMS,
    MAX_DIAGNOSTIC_ITEMS,
};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command as ProcessCommand, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError, TrySendError};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const CMD_CAPACITY: usize = 16;
const EVT_CAPACITY: usize = 32;
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_LSP_DOC_BYTES: usize = 1024 * 1024;

/// Explicit trusted configuration for spawning an LSP server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LspConfig {
    pub server_bin: PathBuf,
    pub workspace_root: PathBuf,
    pub timeout: Duration,
}

impl LspConfig {
    /// Load explicit opt-in configuration from `AXON_LSP_BIN` and `AXON_LSP_ROOT`.
    ///
    /// Returns `None` unless both variables are set, `AXON_LSP_BIN` points to an
    /// existing regular file, and `AXON_LSP_ROOT` points to an existing directory.
    pub fn from_env() -> Option<Self> {
        let bin = PathBuf::from(std::env::var_os("AXON_LSP_BIN")?);
        let root = PathBuf::from(std::env::var_os("AXON_LSP_ROOT")?);
        Self::validated(bin, root, DEFAULT_TIMEOUT).ok()
    }

    /// Validate that `server_bin` is an existing regular file and `workspace_root`
    /// is an existing directory, returning canonicalized paths.
    pub fn validated(
        server_bin: PathBuf,
        workspace_root: PathBuf,
        timeout: Duration,
    ) -> Result<Self, String> {
        let canon_bin = fs::canonicalize(&server_bin)
            .map_err(|e| sanitize_control_chars(&format!("LSP binary unavailable: {e}")))?;
        let bin_meta = fs::metadata(&canon_bin)
            .map_err(|e| sanitize_control_chars(&format!("LSP binary unreadable: {e}")))?;
        if !bin_meta.is_file() {
            return Err("LSP binary path is not a regular file".to_string());
        }
        let canon_root = fs::canonicalize(&workspace_root)
            .map_err(|e| sanitize_control_chars(&format!("LSP workspace root unavailable: {e}")))?;
        let root_meta = fs::metadata(&canon_root)
            .map_err(|e| sanitize_control_chars(&format!("LSP workspace root unreadable: {e}")))?;
        if !root_meta.is_dir() {
            return Err("LSP workspace root is not a directory".to_string());
        }
        Ok(Self {
            server_bin: canon_bin,
            workspace_root: canon_root,
            timeout,
        })
    }

    /// Verify `doc_path` resolves canonically inside `self.workspace_root` and
    /// return its canonical path.
    pub fn validate_doc_path(&self, doc_path: &Path) -> Result<PathBuf, String> {
        let canon_doc = fs::canonicalize(doc_path)
            .map_err(|e| sanitize_control_chars(&format!("LSP document unavailable: {e}")))?;
        if !canon_doc.starts_with(&self.workspace_root) {
            return Err("LSP refused: document is outside trusted workspace root".to_string());
        }
        Ok(canon_doc)
    }
}

/// Convert authoritative document text (which may contain `\r\n` or lone `\r`)
/// into an LF-only shadow string suitable for `axon-lsp`.
pub fn to_lf_shadow(doc_text: &str) -> String {
    if !doc_text.contains('\r') {
        return doc_text.to_string();
    }
    let mut out = String::with_capacity(doc_text.len());
    let bytes = doc_text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\r' {
            out.push('\n');
            if i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
                i += 2;
            } else {
                i += 1;
            }
        } else {
            let ch = doc_text[i..].chars().next().unwrap_or('\0');
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

/// Map a byte offset in the authoritative `doc_text` (CRLF or LF) to its
/// corresponding byte offset in `to_lf_shadow(doc_text)`.
pub fn doc_byte_to_lf(doc_text: &str, doc_byte: usize) -> usize {
    let clamped = doc_byte.min(doc_text.len());
    if !doc_text.contains('\r') {
        return clamped;
    }
    let bytes = doc_text.as_bytes();
    let mut i = 0usize;
    let mut lf = 0usize;
    while i < clamped {
        if bytes[i] == b'\r' {
            lf += 1;
            if i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
                i += 2;
                if i > clamped {
                    break;
                }
            } else {
                i += 1;
            }
        } else {
            let ch = doc_text[i..].chars().next().unwrap_or('\0');
            let next = i + ch.len_utf8();
            if next > clamped {
                break;
            }
            lf += ch.len_utf8();
            i = next;
        }
    }
    lf
}

/// Map a byte offset in `to_lf_shadow(doc_text)` back to the corresponding
/// byte offset in the authoritative `doc_text` (preserving CRLF).
pub fn lf_byte_to_doc(doc_text: &str, lf_byte: usize) -> usize {
    if !doc_text.contains('\r') {
        return lf_byte.min(doc_text.len());
    }
    let bytes = doc_text.as_bytes();
    let mut i = 0usize;
    let mut lf = 0usize;
    while i < bytes.len() && lf < lf_byte {
        if bytes[i] == b'\r' {
            lf += 1;
            if i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
                i += 2;
            } else {
                i += 1;
            }
        } else {
            let ch = doc_text[i..].chars().next().unwrap_or('\0');
            lf += ch.len_utf8();
            i += ch.len_utf8();
        }
    }
    i
}

/// Observable LSP lifecycle state for explicit status-bar labels.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum LspStatus {
    #[default]
    Off,
    Starting,
    Ready {
        pid: u32,
    },
    Disconnected(String),
}

enum WorkerCmd {
    Sync {
        doc_id: DocumentId,
        revision: u64,
        lf_text: String,
    },
    Definition {
        doc_id: DocumentId,
        revision: u64,
        generation: u64,
        lf_byte: usize,
    },
    Completion {
        doc_id: DocumentId,
        revision: u64,
        generation: u64,
        lf_byte: usize,
    },
    Shutdown,
}

enum WorkerEvt {
    Ready {
        pid: u32,
    },
    Diagnostics {
        doc_id: DocumentId,
        revision: u64,
        items: Vec<LspDiagnostic>,
    },
    Definition {
        doc_id: DocumentId,
        revision: u64,
        generation: u64,
        target_lf_byte: Option<usize>,
    },
    Completion {
        doc_id: DocumentId,
        revision: u64,
        generation: u64,
        items: Vec<LspCompletionItem>,
    },
    Error(String),
    Disconnected(String),
}

/// High-level UI notification emitted when [`LspController::poll`] finishes work.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LspUiEffect {
    /// Open completion overlay with the sanitized plain-text candidates.
    ShowCompletions,
}

struct WorkerHandle {
    tx: SyncSender<WorkerCmd>,
    rx: Receiver<WorkerEvt>,
    shutdown: Arc<AtomicBool>,
    latest_rev: Arc<AtomicU64>,
    latest_gen: Arc<AtomicU64>,
    join: Option<JoinHandle<()>>,
}

impl Drop for WorkerHandle {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Relaxed);
        let _ = self.tx.try_send(WorkerCmd::Shutdown);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

/// Native opt-in LSP session controller attached to the TUI event loop.
pub struct LspController {
    pub config: Option<LspConfig>,
    pub status: LspStatus,
    pub diagnostics: Vec<LspDiagnostic>,
    pub diagnostics_revision: Option<Revision>,
    pub completions: Vec<LspCompletionItem>,
    pub completions_selected: usize,
    pub completions_revision: Option<Revision>,
    pub last_doc_id: Option<DocumentId>,
    pub last_synced_revision: Option<Revision>,
    pub generation: u64,
    worker: Option<WorkerHandle>,
}

impl LspController {
    pub fn new(config: Option<LspConfig>) -> Self {
        Self {
            config,
            status: LspStatus::Off,
            diagnostics: Vec::new(),
            diagnostics_revision: None,
            completions: Vec::new(),
            completions_selected: 0,
            completions_revision: None,
            last_doc_id: None,
            last_synced_revision: None,
            generation: 0,
            worker: None,
        }
    }

    pub fn from_env() -> Self {
        Self::new(LspConfig::from_env())
    }

    pub fn is_configured(&self) -> bool {
        self.config.is_some()
    }

    pub fn current_pid(&self) -> Option<u32> {
        match self.status {
            LspStatus::Ready { pid } => Some(pid),
            _ => None,
        }
    }

    /// Concise explicit LSP status label (never relies on color alone).
    pub fn status_badge(&self, current_rev: Revision) -> Option<String> {
        self.config.as_ref()?;
        let badge = match &self.status {
            LspStatus::Off => "LSP[off F6]".to_string(),
            LspStatus::Starting => "LSP[starting]".to_string(),
            LspStatus::Ready { pid } => {
                if self.diagnostics_revision == Some(current_rev) {
                    let errors = self
                        .diagnostics
                        .iter()
                        .filter(|d| d.severity == LspSeverity::Error)
                        .count();
                    let warns = self
                        .diagnostics
                        .iter()
                        .filter(|d| d.severity == LspSeverity::Warning)
                        .count();
                    format!("LSP[pid={pid} E:{errors} W:{warns}]")
                } else {
                    format!("LSP[pid={pid}]")
                }
            }
            LspStatus::Disconnected(_) => "LSP[disc F7]".to_string(),
        };
        Some(badge)
    }

    /// Toggle LSP on/off (`F6`): explicit opt-in start when off/disconnected,
    /// clean shutdown when starting/running.
    pub fn toggle(&mut self, session: &mut DocumentSession) {
        if self.worker.is_some() {
            self.stop();
            session.status_message = Some("LSP stopped".to_string());
        } else {
            self.start(session);
        }
    }

    /// Explicitly stop the active worker and kill/reap the analyzer child.
    pub fn stop(&mut self) {
        self.worker = None;
        self.diagnostics.clear();
        self.diagnostics_revision = None;
        self.completions.clear();
        self.completions_revision = None;
        self.last_synced_revision = None;
        self.status = LspStatus::Off;
    }

    /// Start the dedicated worker for the active trusted document.
    pub fn start(&mut self, session: &mut DocumentSession) {
        let Some(cfg) = self.config.clone() else {
            session.status_message =
                Some("LSP disabled: set trusted AXON_LSP_BIN and AXON_LSP_ROOT".to_string());
            return;
        };
        let canon_doc = match cfg.validate_doc_path(Path::new(&session.saved.path)) {
            Ok(p) => p,
            Err(msg) => {
                self.status = LspStatus::Disconnected(msg.clone());
                session.status_message = Some(msg);
                return;
            }
        };
        let (doc_id, rev, raw_text) = match session.editor.document(session.document) {
            Ok(doc) => (session.document, doc.revision(), doc.text()),
            Err(_) => return,
        };
        let lf_text = to_lf_shadow(&raw_text);
        if lf_text.len() > MAX_LSP_DOC_BYTES {
            session.status_message = Some("LSP refused: document exceeds 1 MiB limit".to_string());
            return;
        }

        // Drop any previous worker cleanly before spawning the new one.
        self.worker = None;
        self.diagnostics.clear();
        self.diagnostics_revision = None;
        self.completions.clear();
        self.completions_revision = None;
        self.last_doc_id = Some(doc_id);
        self.last_synced_revision = Some(rev);
        self.generation = self.generation.wrapping_add(1);
        self.status = LspStatus::Starting;

        let (cmd_tx, cmd_rx) = mpsc::sync_channel::<WorkerCmd>(CMD_CAPACITY);
        let (evt_tx, evt_rx) = mpsc::sync_channel::<WorkerEvt>(EVT_CAPACITY);
        let shutdown = Arc::new(AtomicBool::new(false));
        let latest_rev = Arc::new(AtomicU64::new(rev.get()));
        let latest_gen = Arc::new(AtomicU64::new(self.generation));

        let w_shutdown = shutdown.clone();
        let w_latest_rev = latest_rev.clone();
        let w_latest_gen = latest_gen.clone();

        let join = thread::spawn(move || {
            run_worker(
                cfg,
                canon_doc,
                doc_id,
                rev.get(),
                lf_text,
                cmd_rx,
                evt_tx,
                w_shutdown,
                w_latest_rev,
                w_latest_gen,
            );
        });

        self.worker = Some(WorkerHandle {
            tx: cmd_tx,
            rx: evt_rx,
            shutdown,
            latest_rev,
            latest_gen,
            join: Some(join),
        });
        session.status_message = Some("LSP starting...".to_string());
    }

    /// Restart the analyzer with a **new child PID**, preserving dirty buffer
    /// text, cursor, selection, undo history, and terminal state.
    pub fn restart(&mut self, session: &mut DocumentSession) {
        self.stop();
        self.start(session);
        if matches!(self.status, LspStatus::Starting) {
            session.status_message =
                Some("LSP restarting (current buffer preserved)...".to_string());
        }
    }

    /// Sync document edits to the running LSP worker using an LF shadow copy.
    pub fn sync_if_changed(&mut self, session: &DocumentSession) {
        let Some(worker) = self.worker.as_ref() else {
            return;
        };
        let Ok(doc) = session.editor.document(session.document) else {
            return;
        };
        let rev = doc.revision();
        if self.last_doc_id == Some(session.document) && self.last_synced_revision == Some(rev) {
            return;
        }
        let lf_text = to_lf_shadow(&doc.text());
        if lf_text.len() > MAX_LSP_DOC_BYTES {
            return;
        }
        worker.latest_rev.store(rev.get(), Ordering::Relaxed);
        if worker
            .tx
            .try_send(WorkerCmd::Sync {
                doc_id: session.document,
                revision: rev.get(),
                lf_text,
            })
            .is_ok()
        {
            self.last_doc_id = Some(session.document);
            self.last_synced_revision = Some(rev);
            self.diagnostics.clear();
            self.diagnostics_revision = None;
        }
    }

    /// Request validated same-document go-to-definition at the primary caret (`F12`).
    pub fn request_definition(&mut self, session: &mut DocumentSession) {
        self.sync_if_changed(session);
        let Some(worker) = self.worker.as_ref() else {
            session.status_message = Some("LSP not running (press F6 to start)".to_string());
            return;
        };
        let (Ok(doc), Ok(view)) = (
            session.editor.document(session.document),
            session.editor.view(session.view),
        ) else {
            return;
        };
        let rev = doc.revision();
        let raw = doc.text();
        let lf_byte = doc_byte_to_lf(&raw, view.selections.primary().head);
        self.generation = self.generation.wrapping_add(1);
        let gen = self.generation;
        worker.latest_rev.store(rev.get(), Ordering::Relaxed);
        worker.latest_gen.store(gen, Ordering::Relaxed);
        match worker.tx.try_send(WorkerCmd::Definition {
            doc_id: session.document,
            revision: rev.get(),
            generation: gen,
            lf_byte,
        }) {
            Ok(()) => {
                session.status_message = Some("LSP: finding definition...".to_string());
            }
            Err(TrySendError::Full(_)) => {
                session.status_message = Some("LSP busy (queue full)".to_string());
            }
            Err(TrySendError::Disconnected(_)) => {
                self.status = LspStatus::Disconnected("worker disconnected".to_string());
                session.status_message = Some("LSP disconnected — press F7 to restart".to_string());
            }
        }
    }

    /// Request safe plain-text completion candidates at the primary caret (`F2`).
    pub fn request_completion(&mut self, session: &mut DocumentSession) {
        self.sync_if_changed(session);
        let Some(worker) = self.worker.as_ref() else {
            session.status_message = Some("LSP not running (press F6 to start)".to_string());
            return;
        };
        let (Ok(doc), Ok(view)) = (
            session.editor.document(session.document),
            session.editor.view(session.view),
        ) else {
            return;
        };
        let rev = doc.revision();
        let raw = doc.text();
        let lf_byte = doc_byte_to_lf(&raw, view.selections.primary().head);
        self.generation = self.generation.wrapping_add(1);
        let gen = self.generation;
        worker.latest_rev.store(rev.get(), Ordering::Relaxed);
        worker.latest_gen.store(gen, Ordering::Relaxed);
        match worker.tx.try_send(WorkerCmd::Completion {
            doc_id: session.document,
            revision: rev.get(),
            generation: gen,
            lf_byte,
        }) {
            Ok(()) => {
                session.status_message = Some("LSP: requesting completions...".to_string());
            }
            Err(TrySendError::Full(_)) => {
                session.status_message = Some("LSP busy (queue full)".to_string());
            }
            Err(TrySendError::Disconnected(_)) => {
                self.status = LspStatus::Disconnected("worker disconnected".to_string());
                session.status_message = Some("LSP disconnected — press F7 to restart".to_string());
            }
        }
    }

    /// Insert the currently selected plain-text completion candidate if the
    /// authoritative document revision still matches the completion snapshot.
    pub fn apply_selected_completion(&mut self, session: &mut DocumentSession) -> bool {
        let current_rev = session
            .editor
            .document(session.document)
            .map(|d| d.revision())
            .ok();
        if self.completions_revision != current_rev {
            session.status_message = Some("Completion discarded: document changed".to_string());
            self.completions.clear();
            self.completions_revision = None;
            return false;
        }
        let Some(item) = self.completions.get(self.completions_selected) else {
            return false;
        };
        let text = item.insert_text.clone();
        self.completions.clear();
        self.completions_revision = None;
        if session
            .editor
            .dispatch(session.view, Command::Insert(text))
            .is_ok()
        {
            session.sync_caret_viewport();
            session.status_message = None;
            self.sync_if_changed(session);
            true
        } else {
            false
        }
    }

    /// Non-blockingly drain worker events, discarding stale results and keeping
    /// editor state intact on disconnects/errors.
    pub fn poll(&mut self, session: &mut DocumentSession) -> Option<LspUiEffect> {
        let mut effect = None;
        let mut disconnected = None;
        let current_doc = session.document;
        let current_rev = session
            .editor
            .document(current_doc)
            .map(|d| d.revision().get())
            .ok();

        if let Some(worker) = self.worker.as_ref() {
            loop {
                match worker.rx.try_recv() {
                    Ok(WorkerEvt::Ready { pid }) => {
                        self.status = LspStatus::Ready { pid };
                        session.status_message = Some(format!("LSP ready (pid={pid})"));
                    }
                    Ok(WorkerEvt::Diagnostics {
                        doc_id,
                        revision,
                        items,
                    }) => {
                        if doc_id == current_doc && current_rev == Some(revision) {
                            let count = items.len();
                            let first_msg = items
                                .first()
                                .map(|d| format!(" L{}: {}", d.line + 1, d.message))
                                .unwrap_or_default();
                            self.diagnostics = items;
                            self.diagnostics_revision = Some(Revision::new(revision));
                            if count == 0 {
                                session.status_message = Some("LSP: 0 diagnostics".to_string());
                            } else {
                                session.status_message = Some(sanitize_control_chars(&format!(
                                    "LSP: {count} diag(s){first_msg}"
                                )));
                            }
                        }
                    }
                    Ok(WorkerEvt::Definition {
                        doc_id,
                        revision,
                        generation,
                        target_lf_byte,
                    }) => {
                        if doc_id == current_doc
                            && current_rev == Some(revision)
                            && generation == self.generation
                        {
                            if let Some(lf_byte) = target_lf_byte {
                                if let Ok(doc) = session.editor.document(current_doc) {
                                    let doc_byte = lf_byte_to_doc(&doc.text(), lf_byte);
                                    let _ = session.editor.dispatch(
                                        session.view,
                                        Command::SetSelection(Selection::new(doc_byte, doc_byte)),
                                    );
                                    session.sync_caret_viewport();
                                    let pos = session.caret_position();
                                    session.status_message =
                                        Some(format!("LSP: definition L{}", pos.line + 1));
                                }
                            } else {
                                session.status_message =
                                    Some("LSP: no same-file definition".to_string());
                            }
                        }
                    }
                    Ok(WorkerEvt::Completion {
                        doc_id,
                        revision,
                        generation,
                        items,
                    }) => {
                        if doc_id == current_doc
                            && current_rev == Some(revision)
                            && generation == self.generation
                        {
                            if items.is_empty() {
                                session.status_message = Some("LSP: no completions".to_string());
                            } else {
                                self.completions = items;
                                self.completions_selected = 0;
                                self.completions_revision = Some(Revision::new(revision));
                                effect = Some(LspUiEffect::ShowCompletions);
                            }
                        }
                    }
                    Ok(WorkerEvt::Error(msg)) => {
                        session.status_message = Some(sanitize_control_chars(&msg));
                    }
                    Ok(WorkerEvt::Disconnected(msg)) => {
                        disconnected = Some(msg);
                        break;
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        disconnected = Some("LSP worker stopped".to_string());
                        break;
                    }
                }
            }
        }

        if let Some(msg) = disconnected {
            self.worker = None;
            self.status = LspStatus::Disconnected(msg.clone());
            session.status_message = Some(sanitize_control_chars(&format!(
                "LSP disconnected ({msg}) — press F7 to restart"
            )));
        }
        effect
    }

    /// Build a clipped, control-sanitized overlay view for plain-text LSP
    /// completion candidates with the selected row scrolled into view.
    pub fn build_completion_overlay(
        &self,
        max_cols: usize,
        max_rows: usize,
    ) -> Option<crate::overlay::OverlayView> {
        if self.completions.is_empty() || max_cols == 0 || max_rows < 2 {
            return None;
        }
        let clip = |s: &str| {
            let safe = sanitize_control_chars(s);
            crate::viewport::expand_and_clip_line(&safe, 0, max_cols, 4).0
        };
        let list_window = max_rows.saturating_sub(1).min(8);
        let start = self
            .completions_selected
            .saturating_add(1)
            .saturating_sub(list_window);
        let mut rows = Vec::new();
        let mut selected_row = None;
        for (i, item) in self
            .completions
            .iter()
            .enumerate()
            .skip(start)
            .take(list_window)
        {
            let marker = if i == self.completions_selected {
                selected_row = Some(rows.len());
                "> "
            } else {
                "  "
            };
            let line = match &item.detail {
                Some(d) => format!("{marker}{} — {d}", item.label),
                None => format!("{marker}{}", item.label),
            };
            rows.push(clip(&line));
        }
        Some(crate::overlay::OverlayView {
            title: clip("LSP completions (Enter insert, Esc cancel)"),
            rows,
            selected_row,
        })
    }
}

#[allow(clippy::too_many_arguments)]
fn run_worker(
    cfg: LspConfig,
    canon_doc: PathBuf,
    doc_id: DocumentId,
    initial_rev: u64,
    mut current_lf_text: String,
    cmd_rx: Receiver<WorkerCmd>,
    evt_tx: SyncSender<WorkerEvt>,
    shutdown: Arc<AtomicBool>,
    latest_rev: Arc<AtomicU64>,
    latest_gen: Arc<AtomicU64>,
) {
    let Ok(root_uri) = path_to_file_uri(&cfg.workspace_root) else {
        let _ = evt_tx.try_send(WorkerEvt::Disconnected("invalid workspace URI".to_string()));
        return;
    };
    let Ok(doc_uri) = path_to_file_uri(&canon_doc) else {
        let _ = evt_tx.try_send(WorkerEvt::Disconnected("invalid document URI".to_string()));
        return;
    };

    let child = match ProcessCommand::new(&cfg.server_bin)
        .current_dir(&cfg.workspace_root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(c) => c,
        Err(err) => {
            let _ = evt_tx.try_send(WorkerEvt::Disconnected(format!("spawn failed: {err}")));
            return;
        }
    };
    let pid = child.id();

    let mut client = match Client::attach(child, cfg.timeout, root_uri) {
        Ok(c) => c,
        Err(err) => {
            let _ = evt_tx.try_send(WorkerEvt::Disconnected(format!("init failed: {err}")));
            return;
        }
    };
    if let Err(err) = client.open(doc_uri.clone(), current_lf_text.clone(), initial_rev) {
        let _ = evt_tx.try_send(WorkerEvt::Disconnected(format!("didOpen failed: {err}")));
        return;
    }

    let mut current_rev = initial_rev;
    let mut last_diags: Option<Vec<LspDiagnostic>> = None;
    let mut pending_sync: Option<(u64, String)> = None;
    let mut need_diag_pull = false;
    let mut startup_recheck: Option<Instant> = None;
    let _ = evt_tx.try_send(WorkerEvt::Ready { pid });

    // Best-effort initial diagnostic poll/pull.
    let _ = client.pull_diagnostics(current_rev, || {
        shutdown.load(Ordering::Relaxed) || latest_rev.load(Ordering::Relaxed) != current_rev
    });
    if let Some(raw_diags) = client.diagnostics(current_rev) {
        let parsed = parse_diagnostics_for_doc(
            raw_diags,
            &current_lf_text,
            client.encoding(),
            MAX_DIAGNOSTIC_ITEMS,
        );
        if parsed.is_empty() {
            // Analyzer may still be warming up right after initialize/didOpen; retry once.
            startup_recheck = Some(Instant::now() + Duration::from_millis(1500));
        }
        last_diags = Some(parsed.clone());
        let _ = evt_tx.try_send(WorkerEvt::Diagnostics {
            doc_id,
            revision: current_rev,
            items: parsed,
        });
    } else {
        startup_recheck = Some(Instant::now() + Duration::from_millis(1500));
    }

    loop {
        if shutdown.load(Ordering::Relaxed) {
            break;
        }
        if let Some(deadline) = startup_recheck {
            if Instant::now() >= deadline {
                startup_recheck = None;
                need_diag_pull = true;
            }
        }
        // Coalesce any burst of queued Sync messages before flushing to LSP.
        if let Some((rev, text)) = pending_sync.take() {
            if rev > current_rev {
                match client.change(text.clone(), rev) {
                    Ok(()) => {
                        current_rev = rev;
                        current_lf_text = text;
                        last_diags = None;
                        need_diag_pull = true;
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        // Bounded transport queue is transiently full; retry next tick.
                        pending_sync = Some((rev, text));
                    }
                    Err(err) => {
                        let _ = evt_tx
                            .try_send(WorkerEvt::Disconnected(format!("didChange failed: {err}")));
                        return;
                    }
                }
            }
        }
        if need_diag_pull
            && pending_sync.is_none()
            && latest_rev.load(Ordering::Relaxed) == current_rev
        {
            need_diag_pull = false;
            let _ = client.pull_diagnostics(current_rev, || {
                shutdown.load(Ordering::Relaxed)
                    || latest_rev.load(Ordering::Relaxed) != current_rev
            });
        }

        match cmd_rx.recv_timeout(Duration::from_millis(60)) {
            Ok(WorkerCmd::Shutdown) => break,
            Ok(WorkerCmd::Sync {
                doc_id: sync_doc,
                revision,
                lf_text,
            }) => {
                if sync_doc != doc_id {
                    continue;
                }
                if revision > current_rev {
                    pending_sync = Some((revision, lf_text));
                }
                // Drain any additional immediately queued Syncs so we send only the latest.
                let mut next_non_sync = None;
                while let Ok(extra) = cmd_rx.try_recv() {
                    match extra {
                        WorkerCmd::Sync {
                            doc_id: d,
                            revision: r,
                            lf_text: t,
                        } if d == doc_id && r > current_rev => {
                            pending_sync = Some((r, t));
                        }
                        WorkerCmd::Sync { .. } => {}
                        other => {
                            next_non_sync = Some(other);
                            break;
                        }
                    }
                }
                if let Some((rev, text)) = pending_sync.take() {
                    if rev > current_rev {
                        match client.change(text.clone(), rev) {
                            Ok(()) => {
                                current_rev = rev;
                                current_lf_text = text;
                                last_diags = None;
                                need_diag_pull = true;
                            }
                            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                                pending_sync = Some((rev, text));
                            }
                            Err(err) => {
                                let _ = evt_tx.try_send(WorkerEvt::Disconnected(format!(
                                    "didChange failed: {err}"
                                )));
                                return;
                            }
                        }
                    }
                }
                if let Some(WorkerCmd::Shutdown) = next_non_sync {
                    break;
                }
            }
            Ok(WorkerCmd::Definition {
                doc_id: req_doc,
                revision,
                generation,
                lf_byte,
            }) => {
                if req_doc != doc_id || revision != current_rev {
                    continue;
                }
                let stale = || {
                    shutdown.load(Ordering::Relaxed)
                        || latest_rev.load(Ordering::Relaxed) != revision
                        || latest_gen.load(Ordering::Relaxed) != generation
                };
                match client.definition(revision, lf_byte, stale) {
                    Ok(resp) => {
                        let target_lf_byte = parse_definition_for_doc(
                            resp,
                            &doc_uri,
                            &current_lf_text,
                            client.encoding(),
                        )
                        .map(|d| d.lf_byte_offset);
                        let _ = evt_tx.try_send(WorkerEvt::Definition {
                            doc_id,
                            revision,
                            generation,
                            target_lf_byte,
                        });
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(err) if err.kind() == std::io::ErrorKind::BrokenPipe => {
                        let _ = evt_tx.try_send(WorkerEvt::Disconnected("broken pipe".to_string()));
                        return;
                    }
                    Err(err) => {
                        let _ = evt_tx
                            .try_send(WorkerEvt::Error(format!("LSP definition error: {err}")));
                    }
                }
            }
            Ok(WorkerCmd::Completion {
                doc_id: req_doc,
                revision,
                generation,
                lf_byte,
            }) => {
                if req_doc != doc_id || revision != current_rev {
                    continue;
                }
                let stale = || {
                    shutdown.load(Ordering::Relaxed)
                        || latest_rev.load(Ordering::Relaxed) != revision
                        || latest_gen.load(Ordering::Relaxed) != generation
                };
                match client.completion(revision, lf_byte, stale) {
                    Ok(resp) => {
                        let items = parse_completions(resp, MAX_COMPLETION_ITEMS);
                        let _ = evt_tx.try_send(WorkerEvt::Completion {
                            doc_id,
                            revision,
                            generation,
                            items,
                        });
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(err) if err.kind() == std::io::ErrorKind::BrokenPipe => {
                        let _ = evt_tx.try_send(WorkerEvt::Disconnected("broken pipe".to_string()));
                        return;
                    }
                    Err(err) => {
                        let _ = evt_tx
                            .try_send(WorkerEvt::Error(format!("LSP completion error: {err}")));
                    }
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }

        if let Err(err) = client.poll() {
            let _ = evt_tx.try_send(WorkerEvt::Disconnected(format!("server exited: {err}")));
            return;
        }
        if let Some(raw_diags) = client.diagnostics(current_rev) {
            let parsed = parse_diagnostics_for_doc(
                raw_diags,
                &current_lf_text,
                client.encoding(),
                MAX_DIAGNOSTIC_ITEMS,
            );
            if last_diags.as_ref() != Some(&parsed) {
                last_diags = Some(parsed.clone());
                let _ = evt_tx.try_send(WorkerEvt::Diagnostics {
                    doc_id,
                    revision: current_rev,
                    items: parsed,
                });
            }
        }
    }

    let _ = client.shutdown();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lf_crlf_shadow_offset_mapping_round_trips_unicode() {
        let crlf = "fn main() {\r\n    let s = \"界🦀\";\r\n}\r\n";
        let lf = to_lf_shadow(crlf);
        assert!(!lf.contains('\r'));
        assert_eq!(lf, "fn main() {\n    let s = \"界🦀\";\n}\n");

        let bytes = crlf.as_bytes();
        for (idx, _) in crlf.char_indices() {
            if idx > 0 && bytes[idx - 1] == b'\r' && bytes[idx] == b'\n' {
                continue;
            }
            let mapped_lf = doc_byte_to_lf(crlf, idx);
            let mapped_back = lf_byte_to_doc(crlf, mapped_lf);
            assert_eq!(mapped_back, idx, "round-trip failed at doc byte {idx}");
        }
    }

    #[test]
    fn config_requires_existing_paths_and_contains_document() {
        let missing = PathBuf::from("/nonexistent/axon-lsp-missing-xyz");
        assert!(LspConfig::validated(missing.clone(), missing, DEFAULT_TIMEOUT).is_err());

        let tmp = std::env::temp_dir().join(format!(
            "axon_lsp_cfg_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let outside = std::env::temp_dir().join("axon_lsp_outside_file.rs");
        fs::create_dir_all(&tmp).unwrap();
        let fake_bin = tmp.join("fake_lsp");
        let inside_doc = tmp.join("main.rs");
        fs::write(&fake_bin, "#!/bin/sh\n").unwrap();
        fs::write(&inside_doc, "fn main() {}\n").unwrap();
        fs::write(&outside, "fn ext() {}\n").unwrap();

        let cfg = LspConfig::validated(fake_bin, tmp.clone(), DEFAULT_TIMEOUT).unwrap();
        assert!(cfg.validate_doc_path(&inside_doc).is_ok());
        assert!(cfg.validate_doc_path(&outside).is_err());

        let _ = fs::remove_dir_all(&tmp);
        let _ = fs::remove_file(&outside);
    }
}
