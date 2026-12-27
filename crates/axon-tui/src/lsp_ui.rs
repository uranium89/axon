//! Native opt-in LSP UI controller and bounded background worker (issue #11 / AX-010).
//!
//! Security & reliability invariants:
//! - Never auto-spawns on opening a file. Requires **both** an explicit trusted
//!   analyzer binary path (`AXON_LSP_BIN`) and an explicit trusted workspace root
//!   (`AXON_LSP_ROOT`) that canonically contains the active document, plus an
//!   explicit user action (`F6` to start/stop, `F7` to restart).
//! - All LSP I/O runs on a dedicated worker thread with bounded channels,
//!   cancellable `initialize`/requests, and non-blocking off-loop teardown so
//!   `F6`/`F7`/exit stay responsive even on a hung server.
//! - Uses an LF-normalized shadow copy for `axon-lsp` with exact bidirectional
//!   byte offset mapping so CRLF documents are never mutated.
//! - Coalesces bursts of `Sync` edits without dropping queued `Definition` or
//!   `Completion` commands; preserves ordering until the latest `Sync` succeeds.
//! - Discards stale responses/diagnostics whose `(doc_id, revision, generation)`
//!   no longer matches the authoritative buffer.
//! - Applies validated completion replacements (explicit `textEdit` or
//!   identifier prefix before caret) as one revision-checked transaction,
//!   refusing read-only buffers and stale caret/selection states.
//! - A pending restart waits for the previous worker to finish without blocking
//!   input. Final cleanup joins after terminal restoration.

use crate::viewport::{sanitize_control_chars, DocumentSession};
use axon_core::{user_transaction, Command, DocumentId, Edit, Revision, Selection, UndoGroupId};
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
        if !server_bin.is_absolute() || !workspace_root.is_absolute() {
            return Err("LSP paths must be absolute".into());
        }
        let canon_bin = fs::canonicalize(&server_bin)
            .map_err(|e| sanitize_control_chars(&format!("LSP binary unavailable: {e}")))?;
        let bin_meta = fs::metadata(&canon_bin)
            .map_err(|e| sanitize_control_chars(&format!("LSP binary unreadable: {e}")))?;
        if !bin_meta.is_file() {
            return Err("LSP binary path is not a regular file".to_string());
        }
        let canon_root = fs::canonicalize(&workspace_root)
            .map_err(|e| sanitize_control_chars(&format!("LSP workspace root unavailable: {e}")))?;
        if canon_bin.starts_with(&canon_root) {
            return Err("LSP executable must be outside the workspace".into());
        }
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
        if !fs::metadata(&canon_doc).is_ok_and(|m| m.is_file()) {
            return Err("LSP refused: document must be a regular file".into());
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

/// Return the starting byte offset of the contiguous identifier prefix
/// (`char::is_alphanumeric() || ch == '_'`) immediately preceding `caret`.
pub fn ident_prefix_start(text: &str, caret: usize) -> usize {
    let clamped = caret.min(text.len());
    let Some(prefix) = text.get(..clamped) else {
        return clamped;
    };
    let mut start = clamped;
    for (idx, ch) in prefix.char_indices().rev() {
        if ch.is_alphanumeric() || ch == '_' {
            start = idx;
        } else {
            break;
        }
    }
    start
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

struct SavedSync {
    doc_id: DocumentId,
    revision: u64,
    epoch: u64,
    lf_text: String,
}
enum WorkerCmd {
    Save(SavedSync),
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
    /// Open completion overlay with the validated plain-text candidates.
    ShowCompletions,
}

struct WorkerHandle {
    tx: SyncSender<WorkerCmd>,
    rx: Receiver<WorkerEvt>,
    shutdown: Arc<AtomicBool>,
    latest_rev: Arc<AtomicU64>,
    latest_gen: Arc<AtomicU64>,
    save_requested: Arc<AtomicU64>,
    save_processed: Arc<AtomicU64>,
    join: JoinHandle<()>,
}

impl WorkerHandle {
    /// Signal cancellation without blocking the event/render thread, returning
    /// the join handle to the controller until cleanup finishes.
    fn signal_stop(self) -> JoinHandle<()> {
        self.shutdown.store(true, Ordering::Relaxed);
        let _ = self.tx.try_send(WorkerCmd::Shutdown);
        self.join
    }
}

/// Origin snapshot captured when a completion request/list is created so stale
/// caret movement, selection changes, or edits invalidate acceptance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompletionOrigin {
    pub doc_id: DocumentId,
    pub revision: Revision,
    pub anchor: usize,
    pub head: usize,
}

/// Native opt-in LSP session controller attached to the TUI event loop.
pub struct LspController {
    pub config: Option<LspConfig>,
    pub status: LspStatus,
    pub diagnostics: Vec<LspDiagnostic>,
    pub diagnostics_revision: Option<Revision>,
    pub completions: Vec<LspCompletionItem>,
    pub completions_selected: usize,
    pub completions_origin: Option<CompletionOrigin>,
    pub last_doc_id: Option<DocumentId>,
    pub last_synced_revision: Option<Revision>,
    pub generation: u64,
    worker: Option<WorkerHandle>,
    stopping: Option<JoinHandle<()>>,
    pending_start: bool,
    observed_save_epoch: u64,
    pending_save: Option<SavedSync>,
}

impl Drop for LspController {
    fn drop(&mut self) {
        // The terminal guard has already restored the screen. Requests check
        // cancellation every 10 ms and the command wait wakes within 50 ms.
        // Transport drops the owned child with kill + wait before join returns.
        self.stop();
        if let Some(old) = self.stopping.take() {
            let _ = old.join();
        }
    }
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
            completions_origin: None,
            last_doc_id: None,
            last_synced_revision: None,
            generation: 0,
            worker: None,
            stopping: None,
            pending_start: false,
            observed_save_epoch: 0,
            pending_save: None,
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

    /// Clear any active completion items/origin and bump generation so late
    /// in-flight completion responses cannot reopen the overlay.
    pub fn invalidate_completions(&mut self) {
        self.completions.clear();
        self.completions_selected = 0;
        self.completions_origin = None;
        self.generation = self.generation.wrapping_add(1);
        if let Some(worker) = self.worker.as_ref() {
            worker.latest_gen.store(self.generation, Ordering::Relaxed);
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
            LspStatus::Disconnected(msg) if msg.contains("1 MiB") => {
                "LSP[limit 1MiB F7]".to_string()
            }
            LspStatus::Disconnected(_) => "LSP[disc F7]".to_string(),
        };
        Some(badge)
    }

    /// Toggle LSP on/off (`F6`): explicit opt-in start when off/disconnected,
    /// non-blocking shutdown when starting/running.
    pub fn toggle(&mut self, session: &mut DocumentSession) {
        if self.worker.is_some() || self.pending_start {
            self.stop();
            session.status_message = Some("LSP stopped".to_string());
        } else {
            self.start(session);
        }
    }

    /// Explicitly stop the active worker without blocking the event loop.
    pub fn stop(&mut self) {
        self.pending_start = false;
        self.pending_save = None;
        if let Some(worker) = self.worker.take() {
            debug_assert!(self.stopping.is_none());
            self.stopping = Some(worker.signal_stop());
        }
        self.diagnostics.clear();
        self.diagnostics_revision = None;
        self.invalidate_completions();
        self.last_synced_revision = None;
        self.status = LspStatus::Off;
    }

    /// Start the dedicated worker for the active trusted document.
    pub fn start(&mut self, session: &mut DocumentSession) {
        self.stop();
        if self.stopping.is_some() {
            // Coalesce restarts without building a chain of waiting threads.
            self.pending_start = true;
            self.status = LspStatus::Starting;
            session.status_message = Some("LSP starting...".to_string());
            return;
        }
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
            Ok(doc) if doc.buffer().len_bytes() <= MAX_LSP_DOC_BYTES => {
                (session.document, doc.revision(), doc.text())
            }
            Ok(_) => {
                self.status = LspStatus::Disconnected("document exceeds 1 MiB limit".into());
                session.status_message = Some("LSP refused: document exceeds 1 MiB limit".into());
                return;
            }
            Err(_) => {
                return;
            }
        };
        let lf_text = to_lf_shadow(&raw_text);
        if lf_text.len() > MAX_LSP_DOC_BYTES {
            session.status_message = Some("LSP refused: document exceeds 1 MiB limit".to_string());
            return;
        }

        self.last_doc_id = Some(doc_id);
        self.last_synced_revision = Some(rev);
        self.observed_save_epoch = session.save_epoch;
        self.pending_save = None;
        self.status = LspStatus::Starting;

        let (cmd_tx, cmd_rx) = mpsc::sync_channel::<WorkerCmd>(CMD_CAPACITY);
        let (evt_tx, evt_rx) = mpsc::sync_channel::<WorkerEvt>(EVT_CAPACITY);
        let shutdown = Arc::new(AtomicBool::new(false));
        let latest_rev = Arc::new(AtomicU64::new(rev.get()));
        let latest_gen = Arc::new(AtomicU64::new(self.generation));
        let save_requested = Arc::new(AtomicU64::new(session.save_epoch));
        let save_processed = Arc::new(AtomicU64::new(session.save_epoch));

        let w_shutdown = shutdown.clone();
        let w_latest_rev = latest_rev.clone();
        let w_latest_gen = latest_gen.clone();
        let w_save_requested = save_requested.clone();
        let w_save_processed = save_processed.clone();

        let join = thread::spawn(move || {
            if w_shutdown.load(Ordering::Relaxed) {
                return;
            }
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
                w_save_requested,
                w_save_processed,
            );
        });

        self.worker = Some(WorkerHandle {
            tx: cmd_tx,
            rx: evt_rx,
            shutdown,
            latest_rev,
            latest_gen,
            save_requested,
            save_processed,
            join,
        });
        session.status_message = Some("LSP starting...".to_string());
    }

    /// Restart after the previous child is reaped, preserving unsaved edits.
    pub fn restart(&mut self, session: &mut DocumentSession) {
        self.start(session);
        if matches!(self.status, LspStatus::Starting) {
            session.status_message =
                Some("LSP restarting (current buffer preserved)...".to_string());
        }
    }

    /// Sync document edits to the running LSP worker using an LF shadow copy.
    pub fn sync_if_changed(&mut self, session: &DocumentSession) {
        if self.worker.is_none() {
            return;
        }
        let Ok(doc) = session.editor.document(session.document) else {
            return;
        };
        // Check rope length before making a String or LF shadow, even on
        // requests after a large edit. Never clone a 100 MiB file on frame path.
        if doc.buffer().len_bytes() > MAX_LSP_DOC_BYTES
            || self.last_doc_id != Some(session.document)
        {
            self.stop();
            self.status = LspStatus::Disconnected("document exceeds 1 MiB limit or changed".into());
            return;
        }
        let rev = doc.revision();
        let Some(worker) = self.worker.as_ref() else {
            return;
        };
        worker.latest_rev.store(rev.get(), Ordering::Relaxed);
        if self.observed_save_epoch != session.save_epoch {
            self.observed_save_epoch = session.save_epoch;
            // Only completed disk saves with an exact matching buffer
            // revision are authorized for didSave; never synthesize on open.
            if session.saved.saved_revision == Some(rev) {
                self.pending_save = Some(SavedSync {
                    doc_id: session.document,
                    revision: rev.get(),
                    epoch: session.save_epoch,
                    lf_text: to_lf_shadow(&doc.text()),
                });
                worker
                    .save_requested
                    .store(session.save_epoch, Ordering::Release);
            }
        }
        // A save is a queue barrier. If the queue is full retain exactly the
        // latest unsent saved snapshot, and never enqueue a newer Sync first.
        if let Some(saved) = self.pending_save.take() {
            let saved_rev = Revision::new(saved.revision);
            match worker.tx.try_send(WorkerCmd::Save(saved)) {
                Ok(()) => {
                    self.last_synced_revision = Some(saved_rev);
                    self.diagnostics.clear();
                    self.diagnostics_revision = None;
                    self.completions.clear();
                    self.completions_origin = None;
                }
                Err(TrySendError::Full(WorkerCmd::Save(saved))) => {
                    self.pending_save = Some(saved);
                    return;
                }
                Err(_) => return,
            }
        }
        if self.last_synced_revision == Some(rev) {
            return;
        }
        let lf_text = to_lf_shadow(&doc.text());
        if worker
            .tx
            .try_send(WorkerCmd::Sync {
                doc_id: session.document,
                revision: rev.get(),
                lf_text,
            })
            .is_ok()
        {
            self.last_synced_revision = Some(rev);
            self.diagnostics.clear();
            self.diagnostics_revision = None;
            self.completions.clear();
            self.completions_origin = None;
        }
    }

    /// A local save never depends on LSP. On graceful quit only, after raw
    /// terminal restoration, give queued save barriers a short bounded drain.
    pub(crate) fn finish_saved(&mut self, session: &DocumentSession) -> bool {
        let deadline = Instant::now() + Duration::from_millis(500);
        loop {
            if self.pending_save.is_some() || self.observed_save_epoch != session.save_epoch {
                self.sync_if_changed(session);
            }
            let Some(worker) = self.worker.as_ref() else {
                return true;
            };
            if self.pending_save.is_none()
                && worker.save_processed.load(Ordering::Acquire)
                    >= worker.save_requested.load(Ordering::Acquire)
            {
                return true;
            }
            if worker.join.is_finished() || Instant::now() >= deadline {
                return false;
            }
            thread::sleep(Duration::from_millis(10));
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
        if self.pending_save.is_some() || self.last_synced_revision != Some(rev) {
            session.status_message = Some("LSP busy syncing saved revision; retry request".into());
            return;
        }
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
                self.stop();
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
        if self.pending_save.is_some() || self.last_synced_revision != Some(rev) {
            session.status_message = Some("LSP busy syncing saved revision; retry request".into());
            return;
        }
        let sel = view.selections.primary();
        let raw = doc.text();
        let lf_byte = doc_byte_to_lf(&raw, sel.head);
        self.generation = self.generation.wrapping_add(1);
        let gen = self.generation;
        self.completions.clear();
        self.completions_selected = 0;
        self.completions_origin = Some(CompletionOrigin {
            doc_id: session.document,
            revision: rev,
            anchor: sel.anchor,
            head: sel.head,
        });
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
                self.completions_origin = None;
                session.status_message = Some("LSP busy (queue full)".to_string());
            }
            Err(TrySendError::Disconnected(_)) => {
                self.stop();
                self.status = LspStatus::Disconnected("worker disconnected".to_string());
                session.status_message = Some("LSP disconnected — press F7 to restart".to_string());
            }
        }
    }

    /// Apply the currently selected validated completion candidate as **one
    /// revision-checked edit transaction** (single undo group).
    ///
    /// - Refuses read-only documents without modifying the buffer.
    /// - Refuses stale `(doc_id, revision, anchor, head)` origins.
    /// - Replaces the validated `textEdit` range when present, otherwise
    ///   replaces the contiguous identifier prefix before the caret (`app` → `apple`).
    pub fn apply_selected_completion(&mut self, session: &mut DocumentSession) -> bool {
        if session.viewport.readonly {
            session.status_message = Some("Read-only: completion disabled".to_string());
            self.invalidate_completions();
            return false;
        }
        let Some(origin) = self.completions_origin else {
            self.invalidate_completions();
            return false;
        };
        let (Ok(doc), Ok(view)) = (
            session.editor.document(session.document),
            session.editor.view(session.view),
        ) else {
            self.invalidate_completions();
            return false;
        };
        let current_rev = doc.revision();
        let sel = view.selections.primary();
        if origin.doc_id != session.document
            || origin.revision != current_rev
            || origin.anchor != sel.anchor
            || origin.head != sel.head
        {
            session.status_message = Some("Completion discarded: cursor/doc changed".to_string());
            self.invalidate_completions();
            return false;
        }
        let Some(item) = self.completions.get(self.completions_selected).cloned() else {
            self.invalidate_completions();
            return false;
        };
        let doc_text = doc.text();
        let (start, end) = match item.replace_range {
            Some((lf_start, lf_end)) => {
                let ds = lf_byte_to_doc(&doc_text, lf_start);
                let de = lf_byte_to_doc(&doc_text, lf_end);
                if !(ds..=de).contains(&sel.head)
                    || doc_text
                        .get(ds..de)
                        .is_none_or(|range| range.contains(['\r', '\n']))
                    || de > doc_text.len()
                    || !doc_text.is_char_boundary(ds)
                    || !doc_text.is_char_boundary(de)
                {
                    session.status_message =
                        Some("Completion rejected: invalid edit range".to_string());
                    self.invalidate_completions();
                    return false;
                }
                (ds, de)
            }
            None => {
                let start = ident_prefix_start(&doc_text, sel.head);
                let end = sel.head.min(doc_text.len());
                if start > end
                    || !doc_text.is_char_boundary(start)
                    || !doc_text.is_char_boundary(end)
                {
                    session.status_message =
                        Some("Completion rejected: invalid caret range".to_string());
                    self.invalidate_completions();
                    return false;
                }
                (start, end)
            }
        };

        self.invalidate_completions();
        let undo_group = UndoGroupId(u64::MAX.wrapping_sub(current_rev.get()));
        let tx = user_transaction(
            session.document,
            current_rev,
            undo_group,
            vec![Edit::new(start..end, &item.new_text)],
        );
        match session.editor.apply(tx) {
            Ok(_) => {
                let new_caret = start.saturating_add(item.new_text.len());
                let _ = session.editor.dispatch(
                    session.view,
                    Command::SetSelection(Selection::new(new_caret, new_caret)),
                );
                session.sync_caret_viewport();
                session.status_message = None;
                self.sync_if_changed(session);
                true
            }
            Err(_) => {
                session.status_message = Some("Completion rejected: document changed".to_string());
                false
            }
        }
    }

    /// Non-blockingly drain worker events, discarding stale results and keeping
    /// editor state intact on disconnects/errors.
    pub fn poll(&mut self, session: &mut DocumentSession) -> Option<LspUiEffect> {
        let mut effect = None;
        if self.stopping.as_ref().is_some_and(JoinHandle::is_finished) {
            if let Some(old) = self.stopping.take() {
                let _ = old.join();
            }
            if self.pending_start {
                self.start(session);
            }
        }
        let mut disconnected = None;
        let current_doc = session.document;
        let (current_rev, current_sel) = match (
            session.editor.document(current_doc),
            session.editor.view(session.view),
        ) {
            (Ok(d), Ok(v)) => (Some(d.revision().get()), Some(v.selections.primary())),
            _ => (None, None),
        };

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
                        let origin_matches = matches!((self.completions_origin, current_sel), (Some(o), Some(s))
                            if o.doc_id == doc_id
                                && o.revision.get() == revision
                                && o.anchor == s.anchor
                                && o.head == s.head);
                        if doc_id == current_doc
                            && current_rev == Some(revision)
                            && generation == self.generation
                            && origin_matches
                        {
                            if items.is_empty() {
                                self.completions_origin = None;
                                session.status_message = Some("LSP: no completions".to_string());
                            } else {
                                self.completions = items;
                                self.completions_selected = 0;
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
            self.stop();
            effect = None;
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

/// Coalescing queue helper extracted so burst Sync + queued Definition/Completion
/// ordering is deterministically unit-testable without spawning a server.
#[derive(Default)]
struct PendingQueue {
    sync: Option<(u64, String)>,
    cmd: Option<WorkerCmd>,
}

impl PendingQueue {
    fn ingest(&mut self, incoming: WorkerCmd, doc_id: DocumentId, current_rev: u64) {
        match incoming {
            WorkerCmd::Sync {
                doc_id: d,
                revision,
                lf_text,
            } => {
                if d == doc_id
                    && revision > current_rev
                    && self.sync.as_ref().is_none_or(|(r, _)| revision >= *r)
                {
                    self.sync = Some((revision, lf_text));
                }
            }
            other => {
                // Preserve non-Sync command (Definition/Completion/Shutdown) instead of dropping it!
                self.cmd = Some(other);
            }
        }
    }

    fn drain_syncs(&mut self, rx: &Receiver<WorkerCmd>, doc_id: DocumentId, current_rev: u64) {
        while self.cmd.is_none() {
            match rx.try_recv() {
                Ok(next) => self.ingest(next, doc_id, current_rev),
                Err(_) => break,
            }
        }
    }

    fn take_ready_cmd(&mut self) -> Option<WorkerCmd> {
        if self.sync.is_some() {
            // Wait until the latest Sync actually succeeds before running Definition/Completion.
            if matches!(self.cmd, Some(WorkerCmd::Shutdown)) {
                return self.cmd.take();
            }
            None
        } else {
            self.cmd.take()
        }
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
    save_requested: Arc<AtomicU64>,
    save_processed: Arc<AtomicU64>,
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

    let mut client = match Client::attach_cancellable(child, cfg.timeout, root_uri, || {
        shutdown.load(Ordering::Relaxed)
    }) {
        Ok(c) => c,
        Err(err) => {
            if !shutdown.load(Ordering::Relaxed) {
                let _ = evt_tx.try_send(WorkerEvt::Disconnected(format!("init failed: {err}")));
            }
            return;
        }
    };
    if shutdown.load(Ordering::Relaxed) {
        return;
    }
    if let Err(err) = client.open(doc_uri.clone(), current_lf_text.clone(), initial_rev) {
        let _ = evt_tx.try_send(WorkerEvt::Disconnected(format!("didOpen failed: {err}")));
        return;
    }

    let mut current_rev = initial_rev;
    let mut last_diags: Option<Vec<LspDiagnostic>> = None;
    let mut queue = PendingQueue::default();
    let mut need_diag_pull = false;
    let mut startup_recheck: Option<Instant> = None;
    let _ = evt_tx.try_send(WorkerEvt::Ready { pid });

    let _ = client.pull_diagnostics(current_rev, || {
        shutdown.load(Ordering::Relaxed)
            || latest_rev.load(Ordering::Relaxed) != current_rev
            || save_requested.load(Ordering::Acquire) > save_processed.load(Ordering::Acquire)
    });
    if let Some(raw_diags) = client.diagnostics(current_rev) {
        let parsed = parse_diagnostics_for_doc(
            raw_diags,
            &current_lf_text,
            client.encoding(),
            MAX_DIAGNOSTIC_ITEMS,
        );
        if parsed.is_empty() {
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

        // Flush any pending latest Sync before dispatching queued Definition/Completion.
        if let Some((rev, text)) = queue.sync.take() {
            if rev > current_rev {
                match client.change(text.clone(), rev) {
                    Ok(()) => {
                        current_rev = rev;
                        current_lf_text = text;
                        last_diags = None;
                        need_diag_pull = true;
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        queue.sync = Some((rev, text));
                    }
                    Err(err) => {
                        let _ = evt_tx
                            .try_send(WorkerEvt::Disconnected(format!("didChange failed: {err}")));
                        return;
                    }
                }
            }
        }

        // WouldBlock means the transport did not enqueue the change. Do
        // not ingest any newer command while a preserved barrier waits.
        if queue.sync.is_some() {
            if let Err(err) = client.poll() {
                let _ = evt_tx.try_send(WorkerEvt::Disconnected(format!("server exited: {err}")));
                return;
            }
            thread::sleep(Duration::from_millis(10));
            continue;
        }
        let next_cmd = match queue.take_ready_cmd() {
            Some(cmd) => Some(cmd),
            None => match cmd_rx.recv_timeout(Duration::from_millis(50)) {
                Ok(cmd) => {
                    queue.ingest(cmd, doc_id, current_rev);
                    queue.drain_syncs(&cmd_rx, doc_id, current_rev);
                    queue.take_ready_cmd()
                }
                Err(mpsc::RecvTimeoutError::Timeout) => None,
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            },
        };

        if let Some(cmd) = next_cmd {
            match cmd {
                WorkerCmd::Shutdown => break,
                WorkerCmd::Sync { .. } => {}
                WorkerCmd::Save(saved) => {
                    if saved.doc_id != doc_id
                        || saved.revision < current_rev
                        || (saved.revision == current_rev && saved.lf_text != current_lf_text)
                    {
                        let _ = evt_tx.try_send(WorkerEvt::Error(
                            "LSP ignored stale save notification".into(),
                        ));
                        save_processed.store(saved.epoch, Ordering::Release);
                        continue;
                    }
                    if saved.revision > current_rev {
                        match client.change(saved.lf_text.clone(), saved.revision) {
                            Ok(()) => {
                                current_rev = saved.revision;
                                current_lf_text = saved.lf_text.clone();
                                last_diags = None;
                            }
                            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                                queue.cmd = Some(WorkerCmd::Save(saved));
                                let _ = client.poll();
                                thread::sleep(Duration::from_millis(10));
                                continue;
                            }
                            Err(err) => {
                                let _ = evt_tx.try_send(WorkerEvt::Disconnected(format!(
                                    "didChange before save failed: {err}"
                                )));
                                return;
                            }
                        }
                    }
                    match client.saved(saved.revision) {
                        Ok(()) => {
                            save_processed.store(saved.epoch, Ordering::Release);
                            need_diag_pull = true;
                        }
                        Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                            queue.cmd = Some(WorkerCmd::Save(saved));
                            let _ = client.poll();
                            thread::sleep(Duration::from_millis(10));
                            continue;
                        }
                        Err(err) => {
                            let _ = evt_tx.try_send(WorkerEvt::Disconnected(format!(
                                "didSave failed: {err}"
                            )));
                            return;
                        }
                    }
                }
                WorkerCmd::Definition {
                    doc_id: req_doc,
                    revision,
                    generation,
                    lf_byte,
                } => {
                    if req_doc == doc_id && revision == current_rev {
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
                                let _ = evt_tx
                                    .try_send(WorkerEvt::Disconnected("broken pipe".to_string()));
                                return;
                            }
                            Err(err) => {
                                let _ = evt_tx.try_send(WorkerEvt::Error(format!(
                                    "LSP definition error: {err}"
                                )));
                            }
                        }
                    }
                }
                WorkerCmd::Completion {
                    doc_id: req_doc,
                    revision,
                    generation,
                    lf_byte,
                } => {
                    if req_doc == doc_id && revision == current_rev {
                        let stale = || {
                            shutdown.load(Ordering::Relaxed)
                                || latest_rev.load(Ordering::Relaxed) != revision
                                || latest_gen.load(Ordering::Relaxed) != generation
                        };
                        match client.completion(revision, lf_byte, stale) {
                            Ok(resp) => {
                                let items = parse_completions(
                                    resp,
                                    &current_lf_text,
                                    client.encoding(),
                                    lf_byte,
                                    MAX_COMPLETION_ITEMS,
                                );
                                let _ = evt_tx.try_send(WorkerEvt::Completion {
                                    doc_id,
                                    revision,
                                    generation,
                                    items,
                                });
                            }
                            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
                            Err(err) if err.kind() == std::io::ErrorKind::BrokenPipe => {
                                let _ = evt_tx
                                    .try_send(WorkerEvt::Disconnected("broken pipe".to_string()));
                                return;
                            }
                            Err(err) => {
                                let _ = evt_tx.try_send(WorkerEvt::Error(format!(
                                    "LSP completion error: {err}"
                                )));
                            }
                        }
                    }
                }
            }
        }

        if need_diag_pull
            && queue.sync.is_none()
            && latest_rev.load(Ordering::Relaxed) == current_rev
            && save_requested.load(Ordering::Acquire) <= save_processed.load(Ordering::Acquire)
        {
            need_diag_pull = false;
            let _ = client.pull_diagnostics(current_rev, || {
                shutdown.load(Ordering::Relaxed)
                    || latest_rev.load(Ordering::Relaxed) != current_rev
                    || save_requested.load(Ordering::Acquire)
                        > save_processed.load(Ordering::Acquire)
            });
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

    // Do not let an unresponsive server consume the normal 15 s request timeout.
    let _ = client.shutdown_within(Duration::from_millis(250));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::viewport::EditorAction;
    use axon_core::{Command, HistoryLimits};
    use axon_platform::memory::MemoryFileSystem;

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
    fn save_is_a_barrier_between_older_and_newer_syncs() {
        let doc = DocumentId(1);
        let (tx, rx) = mpsc::sync_channel(8);
        tx.send(WorkerCmd::Sync {
            doc_id: doc,
            revision: 1,
            lf_text: "a".into(),
        })
        .unwrap();
        tx.send(WorkerCmd::Save(SavedSync {
            doc_id: doc,
            revision: 1,
            epoch: 1,
            lf_text: "a".into(),
        }))
        .unwrap();
        tx.send(WorkerCmd::Sync {
            doc_id: doc,
            revision: 2,
            lf_text: "ab".into(),
        })
        .unwrap();
        let mut q = PendingQueue::default();
        q.drain_syncs(&rx, doc, 0);
        assert_eq!(q.sync.as_ref().map(|(r, _)| *r), Some(1));
        assert!(q.take_ready_cmd().is_none());
        q.sync = None;
        assert!(matches!(
            q.take_ready_cmd(),
            Some(WorkerCmd::Save(SavedSync {
                revision: 1,
                epoch: 1,
                ..
            }))
        ));
        q.drain_syncs(&rx, doc, 1);
        assert_eq!(q.sync.as_ref().map(|(r, _)| *r), Some(2));
    }

    #[test]
    fn pending_queue_preserves_definition_after_burst_sync() {
        let doc_id = DocumentId(1);
        let (tx, rx) = mpsc::sync_channel(8);
        tx.send(WorkerCmd::Sync {
            doc_id,
            revision: 1,
            lf_text: "a".into(),
        })
        .unwrap();
        tx.send(WorkerCmd::Sync {
            doc_id,
            revision: 2,
            lf_text: "ab".into(),
        })
        .unwrap();
        tx.send(WorkerCmd::Definition {
            doc_id,
            revision: 2,
            generation: 7,
            lf_byte: 1,
        })
        .unwrap();

        let mut q = PendingQueue::default();
        q.drain_syncs(&rx, doc_id, 0);
        // Must hold latest sync (rev 2) AND preserve Definition (never dropped!).
        assert_eq!(q.sync.as_ref().map(|(r, _)| *r), Some(2));
        // Definition MUST wait until Sync succeeds.
        assert!(q.take_ready_cmd().is_none());
        // Simulate successful Sync flush:
        q.sync = None;
        assert!(matches!(
            q.take_ready_cmd(),
            Some(WorkerCmd::Definition {
                revision: 2,
                generation: 7,
                lf_byte: 1,
                ..
            })
        ));
    }

    #[test]
    fn completion_replaces_prefix_and_text_edit_with_undo_and_readonly_guards() {
        let mut fs = MemoryFileSystem::new();
        fs.seed_file(
            "c.rs",
            "fn main() {\r\n    let x = \"界\"; app\r\n}\r\n"
                .as_bytes()
                .to_vec(),
        );
        let mut session = DocumentSession::open_from_fs(
            &fs,
            "c.rs",
            None,
            HistoryLimits::default(),
            80,
            24,
            false,
        )
        .unwrap();
        let text = session.editor.document(session.document).unwrap().text();
        let caret = text.find("app").unwrap() + 3;
        session
            .editor
            .dispatch(
                session.view,
                Command::SetSelection(Selection::new(caret, caret)),
            )
            .unwrap();
        let rev = session
            .editor
            .document(session.document)
            .unwrap()
            .revision();

        // 1. Prefix completion (no textEdit): `app` -> `apple`, NOT `appapple`!
        let mut lsp = LspController::new(None);
        lsp.completions = vec![LspCompletionItem {
            label: "apple".into(),
            new_text: "apple".into(),
            replace_range: None,
            detail: None,
        }];
        lsp.completions_origin = Some(CompletionOrigin {
            doc_id: session.document,
            revision: rev,
            anchor: caret,
            head: caret,
        });
        assert!(lsp.apply_selected_completion(&mut session));
        assert_eq!(
            session.editor.document(session.document).unwrap().text(),
            "fn main() {\r\n    let x = \"界\"; apple\r\n}\r\n"
        );
        // Single undo restores exact original CRLF/Unicode text!
        session.apply_action(EditorAction::Undo, &mut fs);
        assert_eq!(
            session.editor.document(session.document).unwrap().text(),
            "fn main() {\r\n    let x = \"界\"; app\r\n}\r\n"
        );

        // 2. Explicit textEdit range mapped through LF->CRLF shadow.
        let rev2 = session
            .editor
            .document(session.document)
            .unwrap()
            .revision();
        let lf = to_lf_shadow(&text);
        let lf_start = lf.find("app").unwrap();
        let lf_end = lf_start + 3;
        session
            .editor
            .dispatch(
                session.view,
                Command::SetSelection(Selection::new(caret, caret)),
            )
            .unwrap();
        lsp.completions = vec![LspCompletionItem {
            label: "apply_fn".into(),
            new_text: "apply_fn".into(),
            replace_range: Some((lf_start, lf_end)),
            detail: None,
        }];
        lsp.completions_origin = Some(CompletionOrigin {
            doc_id: session.document,
            revision: rev2,
            anchor: caret,
            head: caret,
        });
        assert!(lsp.apply_selected_completion(&mut session));
        assert_eq!(
            session.editor.document(session.document).unwrap().text(),
            "fn main() {\r\n    let x = \"界\"; apply_fn\r\n}\r\n"
        );

        // 3. Stale caret movement rejects completion without editing.
        let rev3 = session
            .editor
            .document(session.document)
            .unwrap()
            .revision();
        lsp.completions = vec![LspCompletionItem {
            label: "nope".into(),
            new_text: "nope".into(),
            replace_range: None,
            detail: None,
        }];
        lsp.completions_origin = Some(CompletionOrigin {
            doc_id: session.document,
            revision: rev3,
            anchor: 0,
            head: 0,
        });
        assert!(!lsp.apply_selected_completion(&mut session));

        // 4. Readonly document rejects completion without editing.
        session.viewport.readonly = true;
        let cur = session
            .editor
            .view(session.view)
            .unwrap()
            .selections
            .primary();
        lsp.completions = vec![LspCompletionItem {
            label: "ro".into(),
            new_text: "ro".into(),
            replace_range: None,
            detail: None,
        }];
        lsp.completions_origin = Some(CompletionOrigin {
            doc_id: session.document,
            revision: rev3,
            anchor: cur.anchor,
            head: cur.head,
        });
        assert!(!lsp.apply_selected_completion(&mut session));
        assert_eq!(
            session.editor.document(session.document).unwrap().text(),
            "fn main() {\r\n    let x = \"界\"; apply_fn\r\n}\r\n"
        );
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
        let outside = tmp.join("outside.rs");
        let root = tmp.join("workspace");
        fs::create_dir_all(&root).unwrap();
        let fake_bin = tmp.join("fake_lsp");
        let inside_doc = root.join("main.rs");
        fs::write(&fake_bin, "#!/bin/sh\n").unwrap();
        fs::write(&inside_doc, "fn main() {}\n").unwrap();
        fs::write(&outside, "fn ext() {}\n").unwrap();

        assert!(LspConfig::validated(fake_bin.clone(), tmp.clone(), DEFAULT_TIMEOUT).is_err());
        assert!(LspConfig::validated("relative".into(), root.clone(), DEFAULT_TIMEOUT).is_err());
        let cfg = LspConfig::validated(fake_bin, root, DEFAULT_TIMEOUT).unwrap();
        assert!(cfg.validate_doc_path(&inside_doc).is_ok());
        assert!(cfg.validate_doc_path(&outside).is_err());

        let _ = fs::remove_dir_all(&tmp);
    }
}
