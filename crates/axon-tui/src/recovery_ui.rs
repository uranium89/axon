//! Explicit Linux-only recovery mode. One bounded worker, one outstanding
//! command. Capture a cheap rope clone on the render loop; serialize/hash/fsync
//! only on the worker. No I/O on a frame/event thread.
use crate::viewport::DocumentSession;
use axon_buffer::TextBuffer;
use axon_core::{BaseVersion, Revision, SavedState};
use axon_platform::{
    native::{NativeRecoveryJournal, SystemClock, MAX_RECOVERY_BYTES},
    Clock, RecoveryEntry, RecoveryError, RecoveryJournal,
};
use std::{
    io,
    sync::mpsc::{self, Receiver, SyncSender, TryRecvError},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const DEBOUNCE: Duration = Duration::from_millis(300);
enum Work {
    Checkpoint {
        revision: Revision,
        buffer: TextBuffer,
        state: SavedState,
    },
    Clear,
}
struct ResultMessage {
    revision: Option<Revision>,
    result: Result<(), RecoveryError>,
}
pub(crate) struct RecoveryController {
    tx: Option<SyncSender<Work>>,
    rx: Receiver<ResultMessage>,
    worker: Option<JoinHandle<()>>,
    path: String,
    present: bool,
    ack: Option<Revision>,
    observed: Option<(Revision, bool)>,
    changed: Instant,
    pending: bool,
    error: Option<String>,
    keep_review: Option<Revision>,
    keep_exit: bool,
}
impl RecoveryController {
    pub(crate) fn new(
        mut journal: NativeRecoveryJournal,
        key: String,
        session: &DocumentSession,
        restored: bool,
    ) -> io::Result<Self> {
        let (tx, requests) = mpsc::sync_channel::<Work>(1);
        let (replies, rx) = mpsc::sync_channel(1);
        let worker = thread::Builder::new()
            .name("axon-recovery".into())
            .spawn(move || {
                while let Ok(work) = requests.recv() {
                    let (revision, result) = match work {
                        Work::Checkpoint {
                            revision,
                            buffer,
                            state,
                        } => {
                            let (base_hash, base_len) = match state.base {
                                BaseVersion::Known(v) => (Some(v.hash), Some(v.len)),
                                BaseVersion::HashOnly(h) => (Some(h), None),
                                BaseVersion::NewFile => (None, None),
                            };
                            let result = if buffer.len_bytes() > MAX_RECOVERY_BYTES {
                                Err(RecoveryError::Corrupt(
                                    "recovery buffer exceeds 128 MiB".into(),
                                ))
                            } else {
                                let entry = RecoveryEntry {
                                    doc_key: key.clone(),
                                    target_path: state.path,
                                    base_hash,
                                    base_len,
                                    bytes: buffer.to_string().into_bytes(),
                                    created_at_ms: SystemClock.now_ms(),
                                };
                                journal.checkpoint(&entry).map(|_| ())
                            };
                            (Some(revision), result)
                        }
                        Work::Clear => (None, journal.clear(&key)),
                    };
                    if replies.send(ResultMessage { revision, result }).is_err() {
                        break;
                    }
                }
            })?;
        let ack = if restored {
            session
                .editor
                .document(session.document)
                .ok()
                .map(|d| d.revision())
        } else {
            None
        };
        Ok(Self {
            tx: Some(tx),
            rx,
            worker: Some(worker),
            path: session.saved.path.clone(),
            present: restored,
            ack,
            observed: None,
            changed: Instant::now(),
            pending: false,
            error: None,
            keep_review: None,
            keep_exit: false,
        })
    }
    fn report(&mut self, r: ResultMessage) {
        self.pending = false;
        match r.result {
            Ok(()) => {
                self.present = r.revision.is_some();
                self.ack = r.revision;
            }
            Err(e) => {
                self.error = Some(format!("Recovery failed: {e:?}"));
            }
        }
    }
    fn poll(&mut self) {
        if !self.pending {
            return;
        }
        match self.rx.try_recv() {
            Ok(r) => self.report(r),
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => {
                self.pending = false;
                self.error = Some("Recovery worker stopped; checkpoint status unverified".into());
            }
        }
    }
    fn send(&mut self, w: Work) {
        if self.pending || self.error.is_some() {
            return;
        }
        if self.tx.as_ref().is_some_and(|tx| tx.try_send(w).is_ok()) {
            self.pending = true;
        } else {
            self.error = Some("Recovery worker unavailable".into());
        }
    }
    pub(crate) fn tick(&mut self, session: &DocumentSession) {
        self.poll();
        if self.error.is_some() || self.path != session.saved.path {
            return;
        }
        let Ok(doc) = session.editor.document(session.document) else {
            return;
        };
        let dirty = session.is_dirty();
        let observed = (doc.revision(), dirty);
        if self.observed != Some(observed) {
            self.observed = Some(observed);
            self.changed = Instant::now();
        }
        if self.pending {
            return;
        }
        if !dirty {
            if self.present {
                self.send(Work::Clear);
            }
        } else if self.ack != Some(doc.revision()) && self.changed.elapsed() >= DEBOUNCE {
            // Ropey clone is structural sharing; no full document copy here.
            self.send(Work::Checkpoint {
                revision: doc.revision(),
                buffer: doc.buffer().clone(),
                state: session.saved.clone(),
            });
        }
    }
    fn eligible(&self, session: &DocumentSession) -> Option<Revision> {
        if self.error.is_some()
            || self.pending
            || !self.present
            || self.path != session.saved.path
            || !session.is_dirty()
            || session.viewport.width < 70
            || session.viewport.height < 3
        {
            return None;
        }
        let rev = session.editor.document(session.document).ok()?.revision();
        (self.ack == Some(rev)).then_some(rev)
    }
    /// Distinct F5 review/F4 confirm. While armed, only confirmation or Escape
    /// is accepted; resize invalidates review and is handled by normal loop.
    pub(crate) fn handle_keep_quit(
        &mut self,
        ev: &crossterm::event::Event,
        session: &mut DocumentSession,
        normal: bool,
    ) -> bool {
        use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};
        if matches!(ev, Event::Resize(..)) {
            self.keep_review = None;
            return false;
        }
        if let Some(reviewed) = self.keep_review {
            if let Event::Key(key) = ev {
                if key.kind == KeyEventKind::Press && key.modifiers == KeyModifiers::NONE {
                    match key.code {
                        KeyCode::Esc => self.keep_review = None,
                        KeyCode::F(4) => {
                            self.keep_review = None;
                            if self.eligible(session) == Some(reviewed) {
                                self.keep_exit = true;
                                session.viewport.should_quit = true;
                            } else {
                                session.status_message =
                                    Some("Recovery changed; keep and quit refused".into());
                            }
                        }
                        _ => {}
                    }
                }
            }
            return true;
        }
        if normal
            && matches!(ev,Event::Key(key) if key.kind==KeyEventKind::Press && key.modifiers==KeyModifiers::NONE && key.code==KeyCode::F(5))
        {
            self.keep_review = self.eligible(session);
            if self.keep_review.is_none() {
                session.status_message =
                    Some("Wait for latest verified dirty checkpoint and resize before F5".into());
            }
            return true;
        }
        false
    }
    pub(crate) fn badge(&self) -> String {
        if let Some(rev) = self.keep_review {
            return format!(
                "F4 keep checkpoint r{} & quit (no save) | Esc cancel",
                rev.get()
            );
        }
        if self.error.is_some() {
            return "Recovery ERROR (checkpoint retained)".into();
        }
        if self.pending {
            return "Recovery writing…".into();
        }
        if let Some(rev) = self.ack {
            if self
                .observed
                .is_some_and(|(current, dirty)| dirty && current != rev)
            {
                return format!("Recovery pending (r{})", rev.get());
            }
            return format!("Recovery checkpoint r{} verified | F5 keep+quit", rev.get());
        }
        if self.observed.is_some_and(|(_, dirty)| dirty) {
            return "Recovery pending".into();
        }
        "Recovery on".into()
    }
    fn wait_pending(&mut self) {
        if self.pending {
            match self.rx.recv() {
                Ok(r) => self.report(r),
                Err(_) => {
                    self.pending = false;
                    self.error =
                        Some("Recovery worker stopped; checkpoint status unverified".into());
                }
            }
        }
    }
    /// Join outside raw/alternate terminal. Only a verified graceful quit is
    /// allowed to clear (clean save or explicit dirty discard); errors retain.
    pub(crate) fn finish(&mut self, graceful: bool) -> io::Result<()> {
        self.wait_pending();
        if graceful && !self.keep_exit && self.present && self.error.is_none() {
            self.send(Work::Clear);
            self.wait_pending();
        }
        self.tx.take();
        if self.worker.take().is_some_and(|w| w.join().is_err()) {
            self.error = Some("Recovery worker panicked; checkpoint status unverified".into());
        }
        if let Some(error) = self.error.take() {
            return Err(io::Error::other(error));
        }
        Ok(())
    }
}
impl Drop for RecoveryController {
    fn drop(&mut self) {
        // Never clear on unexpected unwind; unblock any pending worker result
        // before joining. The last acknowledged checkpoint remains.
        let _ = self.finish(false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::viewport::EditorAction;
    use axon_core::{Command, HistoryLimits};
    use axon_platform::memory::MemoryFileSystem;
    use std::{fs, path::PathBuf};
    struct Fixture(PathBuf);
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    #[test]
    fn worker_checkpoints_latest_revision_and_clears_only_after_verified_save() {
        let root =
            Fixture(std::env::temp_dir().join(format!("axon-tui-recovery-{}", std::process::id())));
        fs::create_dir(&root.0).unwrap();
        let journal_path = root.0.join("state");
        let journal = NativeRecoveryJournal::open(&journal_path).unwrap();
        journal.lock_terminal_session().unwrap();
        let observer = NativeRecoveryJournal::open(&journal_path).unwrap();
        assert!(observer.lock_terminal_session().is_err());
        let mut fs = MemoryFileSystem::new();
        fs.seed_file("fixture.txt", "界\r\n".as_bytes().to_vec());
        let mut session = DocumentSession::open_from_fs(
            &fs,
            "fixture.txt",
            None,
            HistoryLimits::default(),
            80,
            24,
            false,
        )
        .unwrap();
        let mut worker =
            RecoveryController::new(journal, "fixture".into(), &session, false).unwrap();
        worker.tick(&session);
        assert!(observer.load("fixture").unwrap().is_none());
        session
            .editor
            .dispatch(session.view, Command::Insert("A".into()))
            .unwrap();
        worker.tick(&session);
        worker.changed = Instant::now() - DEBOUNCE;
        worker.tick(&session);
        worker.wait_pending();
        assert_eq!(
            observer.load("fixture").unwrap().unwrap().bytes,
            "A界\r\n".as_bytes()
        );
        assert!(worker.badge().contains("verified"));
        use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
        let key = |code| Event::Key(KeyEvent::new(code, KeyModifiers::NONE));
        assert!(worker.handle_keep_quit(&key(KeyCode::F(5)), &mut session, true));
        assert!(worker.badge().contains("F4 keep"));
        assert!(!worker.handle_keep_quit(&Event::Resize(30, 8), &mut session, true));
        assert!(!worker.handle_keep_quit(&key(KeyCode::F(4)), &mut session, true));
        assert!(!session.viewport.should_quit);
        assert!(worker.handle_keep_quit(&key(KeyCode::F(5)), &mut session, true));
        assert!(worker.handle_keep_quit(&key(KeyCode::Esc), &mut session, true));
        assert!(!session.viewport.should_quit);
        session
            .editor
            .dispatch(session.view, Command::Insert("B".into()))
            .unwrap();
        worker.tick(&session);
        assert!(worker.badge().contains("pending"));
        worker.changed = Instant::now() - DEBOUNCE;
        worker.tick(&session);
        worker.wait_pending();
        assert_eq!(
            observer.load("fixture").unwrap().unwrap().bytes,
            "AB界\r\n".as_bytes()
        );
        session.apply_action(EditorAction::Save, &mut fs);
        assert!(!session.is_dirty());
        worker.tick(&session);
        worker.wait_pending();
        assert!(observer.load("fixture").unwrap().is_none());
        worker.finish(true).unwrap();
        observer.lock_terminal_session().unwrap();
    }
}
