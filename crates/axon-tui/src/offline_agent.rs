//! Linux opt-in modal reviewed agent turn. No automatic prompt, editor patch,
//! provider login, or edit while the review is active.
use crate::{
    agent_preview::logical_label,
    overlay::OverlayView,
    viewport::{DocumentSession, EditorAction},
};
use axon_agent::{
    context::{capture_entries, Entry, Selection},
    offline_profile::OfflineProfile,
    offline_session::{escaped, OfflineSession, SessionPhase, SessionView},
    supervisor::FactoryError,
};
use axon_platform::{ContentHash, FileSystem};
use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};
use std::{io, path::Path, time::Duration};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

const PROMPT_LIMIT: usize = 4096;
const MIN_COLS: usize = 50;
const MIN_ROWS: usize = 8;

pub(crate) struct AgentPanel {
    profile: Option<OfflineProfile>,
    active: bool,
    prompt: String,
    selection_summary: String,
    worker: Option<OfflineSession>,
    view: Option<SessionView>,
    notice: String,
    blocked: bool,
    recovery: Option<String>,
    top: usize,
    seen_until: usize,
    reviewed_digest: Option<ContentHash>,
    cached_rows: Vec<String>,
    size: (usize, usize),
    dirty: bool,
}
fn selected(session: &DocumentSession, workspace: &Path) -> Result<Vec<Entry>, &'static str> {
    let doc = session
        .editor
        .document(session.document)
        .map_err(|_| "No document")?;
    let view = session
        .editor
        .view(session.view)
        .map_err(|_| "No editor view")?;
    if view.selections.as_slice().len() != 1 || view.selections.primary().is_empty() {
        return Err("Select one nonempty range before F8");
    }
    let label = logical_label(Path::new(&session.saved.path), workspace)?;
    capture_entries(&[Selection {
        document: doc,
        logical_path: &label,
        range: view.selections.primary().range(),
    }])
    .map_err(|_| "Invalid selection or context exceeds 64 KiB")
}
fn terminal(phase: SessionPhase) -> bool {
    matches!(
        phase,
        SessionPhase::Ended
            | SessionPhase::Cancelled
            | SessionPhase::Refused
            | SessionPhase::AuthRequired
            | SessionPhase::Failed
    )
}
fn wrap(body: &str, cols: usize) -> Vec<String> {
    let mut rows = Vec::new();
    if cols == 0 {
        return rows;
    }
    for line in body.split('\n') {
        let mut row = String::new();
        let mut w = 0;
        for g in line.graphemes(true) {
            let width = g.width();
            if w + width > cols && !row.is_empty() {
                rows.push(std::mem::take(&mut row));
                w = 0;
            }
            row.push_str(g);
            w += width;
        }
        rows.push(row);
    }
    rows
}
impl AgentPanel {
    pub fn new(profile: Option<OfflineProfile>) -> Self {
        Self {
            profile,
            active: false,
            prompt: String::new(),
            selection_summary: String::new(),
            worker: None,
            view: None,
            notice: String::new(),
            blocked: false,
            recovery: None,
            top: 0,
            seen_until: 0,
            reviewed_digest: None,
            cached_rows: Vec::new(),
            size: (0, 0),
            dirty: true,
        }
    }
    pub fn configured(&self) -> bool {
        self.profile.is_some()
    }
    pub fn active(&self) -> bool {
        self.active
    }
    pub fn open(&mut self, session: &mut DocumentSession, workspace: &Path) {
        if !self.configured() {
            return;
        }
        if self.blocked {
            session.status_message = Some(format!(
                "Offline agent recovery required; owned lease {}",
                self.recovery.as_deref().unwrap_or("unknown")
            ));
            return;
        }
        let Ok(entries) = selected(session, workspace) else {
            session.status_message =
                Some("Select one nonempty workspace-relative range (max 64 KiB) before F8".into());
            return;
        };
        self.selection_summary = entries
            .iter()
            .map(|e| {
                format!(
                    "{} · bytes {}..{} · rev {}",
                    escaped(e.path()),
                    e.range().start,
                    e.range().end,
                    e.revision().get()
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        self.active = true;
        self.prompt.clear();
        self.view = None;
        self.notice.clear();
        self.reset_scroll();
    }
    fn reset_scroll(&mut self) {
        self.top = 0;
        self.seen_until = 0;
        self.reviewed_digest = None;
        self.dirty = true;
    }
    fn start(&mut self, session: &DocumentSession, workspace: &Path, generation: u64) {
        if self.prompt.trim().is_empty() {
            self.notice = "Enter a nonempty prompt".into();
            self.dirty = true;
            return;
        }
        if self.size.0 < MIN_COLS || self.size.1 < MIN_ROWS {
            self.notice = "Resize terminal before starting".into();
            self.dirty = true;
            return;
        }
        let Some(profile) = self.profile.as_ref() else {
            return;
        };
        let entries = match selected(session, workspace) {
            Ok(entries) => entries,
            Err(error) => {
                self.notice = error.into();
                self.dirty = true;
                return;
            }
        };
        let factory = match profile.factory() {
            Ok(factory) => factory,
            Err(error) => {
                self.notice = format!("Profile refused: {error:?}");
                self.dirty = true;
                return;
            }
        };
        match OfflineSession::start(
            factory,
            profile.name().into(),
            1,
            generation,
            self.prompt.clone(),
            entries,
            Duration::from_secs(120),
        ) {
            Ok(worker) => {
                self.view = worker.view();
                self.worker = Some(worker);
                self.notice.clear();
                self.reset_scroll();
            }
            Err(error) => {
                self.notice = format!("Start refused: {error:?}");
                self.dirty = true;
            }
        }
    }
    pub fn poll(&mut self) {
        let Some(worker) = self.worker.as_mut() else {
            return;
        };
        let next = worker.view();
        if next.is_none() {
            worker.cancel();
        }
        let result = worker.try_finish();
        // End the mutable worker borrow before modifying panel state.
        if let Some(next) = next {
            let prev_phase = self.view.as_ref().map(|v| v.phase);
            if self.view.as_ref() != Some(&next) {
                let new_review = next.phase == SessionPhase::Reviewing
                    && prev_phase != Some(SessionPhase::Reviewing);
                self.view = Some(next);
                self.dirty = true;
                if new_review {
                    self.reset_scroll();
                }
            }
        }
        if let Some(result) = result {
            if let Some(view) = self.worker.as_ref().and_then(OfflineSession::view) {
                self.view = Some(view);
            }
            match result {
                Ok(_) => {
                    self.notice = "Sandbox cleanup verified; no automatic editor changes".into()
                }
                Err(error) => {
                    if let FactoryError::CleanupUnverified { ref lease } = error {
                        self.blocked = true;
                        self.recovery = Some(lease.clone());
                    }
                    if self.view.as_ref().is_none_or(|v| !terminal(v.phase)) {
                        self.view = Some(SessionView {
                            phase: SessionPhase::Failed,
                            review: None,
                            output: String::new(),
                            end: None,
                            error: Some(error.clone()),
                        });
                    }
                    self.notice = format!("Outcome: {error:?}");
                }
            }
            self.worker = None;
            self.dirty = true;
            // No patch application. Released context is deliberately dropped.
        }
    }
    fn can_approve(&self) -> bool {
        self.size.0 >= MIN_COLS
            && self.size.1 >= MIN_ROWS
            && self.seen_until >= self.cached_rows.len()
            && self
                .view
                .as_ref()
                .and_then(|v| v.review.as_ref())
                .is_some_and(|r| Some(r.digest) == self.reviewed_digest)
            && self
                .view
                .as_ref()
                .is_some_and(|v| v.phase == SessionPhase::Reviewing)
    }
    fn approve(&mut self, session: &DocumentSession, workspace: &Path) {
        if !self.can_approve() {
            self.notice = "Review every page (PgDn) before F9; nothing sent".into();
            return;
        }
        let Some(worker) = self.worker.as_ref() else {
            return;
        };
        let Some(digest) = self.reviewed_digest else {
            return;
        };
        let fresh = match selected(session, workspace) {
            Ok(entries) => entries,
            Err(_) => {
                worker.refuse();
                self.notice = "Selection changed; refused, nothing sent".into();
                self.dirty = true;
                return;
            }
        };
        if worker.approve(digest, fresh) {
            self.notice = "Approval submitted; verifying current selection".into();
        } else {
            self.notice = "Approval refused; no automatic retry".into();
        }
        self.dirty = true;
    }
    fn dismiss(&mut self) {
        if let Some(worker) = self.worker.as_ref() {
            if self
                .view
                .as_ref()
                .is_some_and(|v| v.phase == SessionPhase::Reviewing)
            {
                if worker.refuse() {
                    self.notice = "Refusing review; waiting for verified cleanup".into();
                } else {
                    worker.cancel();
                }
            } else {
                worker.cancel();
                self.notice = "Cancelling sandbox; waiting for verified cleanup".into();
            }
        } else {
            self.active = false;
            self.prompt.clear();
            self.view = None;
            self.notice.clear();
            self.cached_rows.clear();
            self.reset_scroll();
        }
        self.dirty = true;
    }
    pub fn handle(
        &mut self,
        ev: &Event,
        session: &mut DocumentSession,
        fs: &mut dyn FileSystem,
        workspace: &Path,
        generation: u64,
    ) {
        if let Event::Resize(w, h) = ev {
            session.apply_action(
                EditorAction::Resize {
                    width: *w,
                    height: *h,
                },
                fs,
            );
            self.reset_scroll();
            return;
        }
        if let Event::Paste(text) = ev {
            if self.worker.is_none() && self.view.is_none() {
                if self.prompt.len() + text.len() <= PROMPT_LIMIT {
                    self.prompt.push_str(text);
                    self.dirty = true;
                } else {
                    self.notice = "Prompt exceeds 4096 bytes; paste refused".into();
                    self.dirty = true;
                }
            }
            return;
        }
        let Event::Key(key) = ev else {
            return;
        };
        if key.kind == KeyEventKind::Release {
            return;
        }
        let press = key.kind == KeyEventKind::Press;
        if press
            && (key.code == KeyCode::Esc
                || (key.modifiers.contains(KeyModifiers::CONTROL)
                    && matches!(key.code, KeyCode::Char('c' | 'q'))))
        {
            self.dismiss();
            return;
        }
        if self.worker.is_none() && self.view.is_none() {
            match key.code {
                KeyCode::Enter if press => self.start(session, workspace, generation),
                KeyCode::Backspace => {
                    self.prompt.pop();
                    self.dirty = true;
                }
                KeyCode::Char(ch)
                    if !key
                        .modifiers
                        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
                        && !ch.is_control() =>
                {
                    if self.prompt.len() + ch.len_utf8() <= PROMPT_LIMIT {
                        self.prompt.push(ch);
                        self.dirty = true;
                    } else {
                        self.notice = "Prompt exceeds 4096 bytes".into();
                        self.dirty = true;
                    }
                }
                _ => {}
            }
            return;
        }
        match key.code {
            KeyCode::F(9) if press => self.approve(session, workspace),
            KeyCode::Up => self.top = self.top.saturating_sub(1),
            KeyCode::Down => self.top = self.top.saturating_add(1),
            KeyCode::PageUp => {
                self.top = self
                    .top
                    .saturating_sub(self.size.1.saturating_sub(3).max(1))
            }
            KeyCode::PageDown => {
                self.top = self
                    .top
                    .saturating_add(self.size.1.saturating_sub(3).max(1))
            }
            KeyCode::Home => self.top = 0,
            KeyCode::End => self.top = self.cached_rows.len(),
            _ => {}
        }
    }
    pub fn build_view(&mut self, cols: usize, rows: usize) -> Option<OverlayView> {
        if !self.active {
            return None;
        }
        if self.size != (cols, rows) {
            self.size = (cols, rows);
            self.reset_scroll();
        }
        if cols < MIN_COLS || rows < MIN_ROWS {
            return Some(OverlayView {
                title: "Offline agent".into(),
                rows: vec!["Resize terminal · Esc to cancel".into()],
                selected_row: None,
            });
        }
        let reviewing = self
            .view
            .as_ref()
            .is_some_and(|v| v.phase == SessionPhase::Reviewing);
        let digest = self
            .view
            .as_ref()
            .and_then(|v| v.review.as_ref().map(|r| r.digest));
        if reviewing && self.reviewed_digest != digest {
            self.reset_scroll();
            self.reviewed_digest = digest;
        }
        if self.dirty {
            let text = if let Some(v) = self.view.as_ref() {
                if let Some(review) = v.review.as_ref() {
                    format!(
                        "REVIEW: {}\nPrompt: {}\nSelected context:\n{}\nReview SHA-256: {}",
                        review.target,
                        review.prompt,
                        review.context.join("\n"),
                        review.digest
                    )
                } else {
                    format!(
                        "Phase: {:?}\n{}\n{}\n{}",
                        v.phase,
                        v.output,
                        v.end
                            .map(|end| format!("Stop: {end:?}"))
                            .unwrap_or_default(),
                        v.error
                            .as_ref()
                            .map(|e| format!("Error: {e:?}"))
                            .unwrap_or_default()
                    )
                }
            } else {
                format!(
                    "Selected: {}\nPrompt (4096-byte limit):\n{}",
                    self.selection_summary,
                    escaped(&self.prompt)
                )
            };
            let old_bottom = self.top
                >= self
                    .cached_rows
                    .len()
                    .saturating_sub(rows.saturating_sub(3));
            self.cached_rows = wrap(&text, cols);
            if !reviewing && (old_bottom || self.view.is_none()) {
                self.top = self
                    .cached_rows
                    .len()
                    .saturating_sub(rows.saturating_sub(3));
            }
            self.dirty = false;
        }
        let capacity = rows.saturating_sub(3).max(1);
        self.top = self
            .top
            .min(self.cached_rows.len().saturating_sub(capacity));
        let end = (self.top + capacity).min(self.cached_rows.len());
        if reviewing && self.top <= self.seen_until {
            self.seen_until = self.seen_until.max(end);
        }
        let mut output = self.cached_rows[self.top..end].to_vec();
        let instruction = if reviewing {
            if self.can_approve() {
                "F9 approve exact review · Esc refuse"
            } else {
                "PgDn through complete review · Esc refuse"
            }
        } else if self.view.is_none() {
            "Enter: start review only · Esc close"
        } else if self.view.as_ref().is_some_and(|v| terminal(v.phase)) && self.worker.is_none() {
            "Esc: return to editor"
        } else {
            "Esc: cancel · waiting for verified outcome"
        };
        output.push(crate::viewport::expand_and_clip_line(&self.notice, 0, cols, 4).0);
        let footer = format!("{instruction} [{}/{}]", end, self.cached_rows.len());
        output.push(crate::viewport::expand_and_clip_line(&footer, 0, cols, 4).0);
        Some(OverlayView {
            title: "Offline agent · selected context only · no provider".into(),
            rows: output,
            selected_row: None,
        })
    }
    /// Called after terminal guard restoration on all graceful/error exits.
    /// Never intentionally abandon an active worker from the UI.
    pub fn shutdown(&mut self) -> io::Result<()> {
        if let Some(worker) = self.worker.as_ref() {
            worker.cancel();
        }
        while self.worker.is_some() {
            self.poll();
            if self.worker.is_some() {
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        if self.blocked {
            return Err(io::Error::other(format!(
                "Offline sandbox cleanup requires recovery, owned lease: {}",
                self.recovery.as_deref().unwrap_or("unknown")
            )));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axon_agent::offline_session::ReviewView;
    use axon_core::{Command, HistoryLimits, Selection as EditorSelection};
    use axon_platform::memory::MemoryFileSystem;
    fn view() -> SessionView {
        SessionView {
            phase: SessionPhase::Reviewing,
            review: Some(ReviewView {
                target: "Synthetic runtime".into(),
                prompt: "Read".into(),
                context: vec!["X".repeat(5000)],
                digest: ContentHash::compute(b"review"),
            }),
            output: String::new(),
            end: None,
            error: None,
        }
    }

    #[test]
    fn review_must_visit_every_contiguous_page_and_resize_invalidates() {
        let mut panel = AgentPanel::new(None);
        panel.active = true;
        panel.view = Some(view());
        panel.build_view(60, 14);
        assert!(!panel.can_approve());
        panel.top = usize::MAX;
        panel.build_view(60, 14);
        assert!(!panel.can_approve(), "jump end skipped unseen pages");
        panel.top = 0;
        for _ in 0..200 {
            panel.build_view(60, 14);
            if panel.can_approve() {
                break;
            }
            panel.top = panel.seen_until;
        }
        assert!(panel.can_approve());
        panel.build_view(40, 7);
        assert!(!panel.can_approve());
        panel.build_view(80, 14);
        assert!(!panel.can_approve(), "layout change reset coverage");
    }

    #[test]
    fn selection_is_exact_and_disabled_panel_never_opens() {
        let mut fs = MemoryFileSystem::new();
        fs.seed_file(
            "work/fixture.txt",
            "PRIVATE_PREFIX|界\r\n🦀|PRIVATE_SUFFIX".as_bytes().to_vec(),
        );
        let mut session = DocumentSession::open_from_fs(
            &fs,
            "work/fixture.txt",
            None,
            HistoryLimits::default(),
            80,
            24,
            false,
        )
        .unwrap();
        assert!(selected(&session, Path::new("work")).is_err());
        session
            .editor
            .dispatch(
                session.view,
                Command::SetSelection(EditorSelection::new(24, 15)),
            )
            .unwrap();
        let entries = selected(&session, Path::new("work")).unwrap();
        assert_eq!(entries[0].content(), "界\r\n🦀");
        let mut panel = AgentPanel::new(None);
        panel.open(&mut session, Path::new("work"));
        assert!(!panel.active() && !panel.configured());
    }
}
