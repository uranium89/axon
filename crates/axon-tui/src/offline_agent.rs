//! Linux opt-in modal reviewed agent turn. No automatic prompt, editor patch,
//! provider login, or edit while the review is active.
use crate::{
    agent_preview::logical_label,
    overlay::OverlayView,
    viewport::{DocumentSession, EditorAction},
};
use axon_agent::{
    context::{capture_entries, ContextBundle, Entry, Selection},
    offline_profile::OfflineProfile,
    offline_session::{escaped, OfflineSession, SessionPhase, SessionView},
    patch::PatchPlan,
    proposal::PatchProposal,
    supervisor::FactoryError,
};
use axon_core::ReviewCoverage;
use axon_platform::{ContentHash, FileSystem};
use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};
use std::{io, path::Path, time::Duration};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

const PROMPT_LIMIT: usize = 4096;
const MIN_COLS: usize = 50;
const MIN_ROWS: usize = 8;

pub(crate) struct AgentPanel {
    profile: Option<OfflineProfile>,
    active: bool,
    prompt: String,
    selection_summary: String,
    worker: Option<OfflineSession>,
    bundle: Option<ContextBundle>,
    proposal: Option<PatchProposal>,
    patch: Option<PatchPlan>,
    view: Option<SessionView>,
    notice: String,
    blocked: bool,
    recovery: Option<String>,
    top: usize,
    coverage: ReviewCoverage,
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
/// Quote exact patch text and make whitespace/zero-width scalars visible.
fn patch_text(text: &str) -> String {
    let mut out = String::from("\"");
    for ch in text.chars() {
        if ch == '"' {
            out.push_str("\\\"");
        } else if ch == ' ' {
            out.push_str("\\x20");
        } else if ch.width().unwrap_or(0) == 0 || ch.is_whitespace() {
            out.extend(ch.escape_default());
        } else {
            out.push_str(&escaped(&ch.to_string()));
        }
    }
    out.push('"');
    out
}
impl AgentPanel {
    pub fn new(profile: Option<OfflineProfile>) -> Self {
        Self {
            profile,
            active: false,
            prompt: String::new(),
            selection_summary: String::new(),
            worker: None,
            bundle: None,
            proposal: None,
            patch: None,
            view: None,
            notice: String::new(),
            blocked: false,
            recovery: None,
            top: 0,
            coverage: ReviewCoverage::default(),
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
        self.bundle = None;
        self.proposal = None;
        self.patch = None;
        self.notice.clear();
        self.coverage.reset();
        self.reset_scroll();
    }
    fn reset_scroll(&mut self) {
        self.top = 0;
        self.coverage.invalidate_layout();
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
                Ok(mut done) => {
                    if done.proposal.is_some() {
                        self.proposal = done.proposal.take();
                        self.bundle = done.released.take();
                        self.notice =
                            "Patch proposal available; separate write review required".into();
                    } else {
                        self.notice =
                            "Sandbox cleanup verified; no automatic editor changes".into();
                    }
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
            // A candidate is retained only for an independent patch review.
        }
    }
    fn active_digest(&self) -> Option<ContentHash> {
        self.patch.as_ref().map(PatchPlan::digest).or_else(|| {
            self.view
                .as_ref()
                .and_then(|v| v.review.as_ref().map(|r| r.digest))
        })
    }
    fn start_patch_review(&mut self, session: &DocumentSession, workspace: &Path) {
        if self.worker.is_some() || session.viewport.readonly || self.patch.is_some() {
            self.notice = "Patch review unavailable (read-only or active worker)".into();
            return;
        }
        let Some(proposal) = self.proposal.take() else {
            return;
        };
        let Some(bundle) = self.bundle.as_ref() else {
            return;
        };
        let Ok(path) = logical_label(Path::new(&session.saved.path), workspace) else {
            self.bundle = None;
            self.notice = "Patch refused: path changed".into();
            return;
        };
        match proposal.stage(bundle, &session.editor, session.document, &path) {
            Ok(plan) => {
                self.patch = Some(plan);
                self.notice = "Review exact before/after; file remains unchanged".into();
                self.reset_scroll();
            }
            Err(error) => {
                self.bundle = None;
                self.notice = format!("Patch refused: {error:?}");
                self.dirty = true;
            }
        }
    }
    fn apply_patch(&mut self, session: &mut DocumentSession, workspace: &Path) {
        if self.patch.is_none() {
            if self.proposal.is_some() {
                self.notice = "Review every patch page before F11; unchanged".into();
            }
            return;
        }
        if !self.can_approve() {
            self.notice = "Review every patch page before F11; unchanged".into();
            return;
        }
        let Some(digest) = self.active_digest() else {
            return;
        };
        if !self.coverage.consume_approval(digest) {
            return;
        }
        let plan = self.patch.take().unwrap();
        let bundle = self.bundle.take();
        self.reset_scroll();
        if session.viewport.readonly {
            self.notice = "Read-only; patch rejected".into();
            return;
        }
        let Some(bundle) = bundle else {
            return;
        };
        let Ok(path) = logical_label(Path::new(&session.saved.path), workspace) else {
            self.notice = "Patch refused: path changed".into();
            return;
        };
        if plan.document() != session.document {
            self.notice = "Patch refused: document changed".into();
            return;
        }
        match plan.approve(digest).and_then(|approved| {
            approved.apply(&mut session.editor, bundle.target(), bundle.prompt(), &path)
        }) {
            Ok(_) => {
                session.sync_caret_viewport();
                self.notice = "Patch applied in memory · Undo available · file not saved".into();
                session.status_message = Some("Agent patch applied in memory; Ctrl+Z undo".into());
            }
            Err(error) => self.notice = format!("Patch refused: {error:?}"),
        }
        self.dirty = true;
    }

    fn can_approve(&self) -> bool {
        self.size.0 >= MIN_COLS
            && self.size.1 >= MIN_ROWS
            && self
                .active_digest()
                .is_some_and(|digest| self.coverage.can_approve(digest))
            && (self.patch.is_some()
                || self
                    .view
                    .as_ref()
                    .is_some_and(|v| v.phase == SessionPhase::Reviewing))
    }
    fn approve(&mut self, session: &DocumentSession, workspace: &Path) {
        if self.patch.is_some()
            || self
                .view
                .as_ref()
                .is_none_or(|view| view.phase != SessionPhase::Reviewing)
            || self
                .active_digest()
                .is_some_and(|digest| self.coverage.decided(digest))
        {
            // A repeated key or stale event must not replace the outcome,
            // start another decision or approve a separate patch.
            return;
        }
        if !self.can_approve() {
            self.notice = "Review every page (PgDn) before F9; nothing sent".into();
            return;
        }
        let Some(worker) = self.worker.as_ref() else {
            return;
        };
        let Some(digest) = self.active_digest() else {
            return;
        };
        if !self.coverage.consume_approval(digest) {
            return;
        }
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
        if self.patch.take().is_some() {
            self.bundle = None;
            self.notice = "Patch rejected; document unchanged".into();
            self.reset_scroll();
            return;
        }
        if let Some(worker) = self.worker.as_ref() {
            if self
                .view
                .as_ref()
                .is_some_and(|v| v.phase == SessionPhase::Reviewing)
            {
                let already_decided = self.active_digest().is_some_and(|digest| {
                    let used = self.coverage.decided(digest);
                    let addressed = self.coverage.mark_refused(digest);
                    used || !addressed
                });
                if !already_decided && worker.refuse() {
                    self.notice = "Refusing review; waiting for verified cleanup".into();
                } else {
                    worker.cancel();
                    self.notice = "Cancelling sandbox; waiting for verified cleanup".into();
                }
            } else {
                worker.cancel();
                self.notice = "Cancelling sandbox; waiting for verified cleanup".into();
            }
        } else {
            self.active = false;
            self.bundle = None;
            self.proposal = None;
            self.patch = None;
            self.prompt.clear();
            self.view = None;
            self.notice.clear();
            self.cached_rows.clear();
            self.coverage.reset();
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
            KeyCode::F(10) if press => self.start_patch_review(session, workspace),
            KeyCode::F(11) if press => self.apply_patch(session, workspace),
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
        let patch_mode = self.patch.is_some();
        let reviewing = patch_mode
            || self
                .view
                .as_ref()
                .is_some_and(|v| v.phase == SessionPhase::Reviewing);
        let digest = self.active_digest();
        if reviewing && self.coverage.digest() != digest {
            self.reset_scroll();
        }
        if self.dirty {
            let text = if let Some(plan) = self.patch.as_ref() {
                let hunks = plan
                    .hunks()
                    .iter()
                    .map(|h| {
                        format!(
                            "Bytes {}..{}\n- {}\n+ {}",
                            h.range().start,
                            h.range().end,
                            patch_text(h.before()),
                            patch_text(h.after())
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                format!("PATCH REVIEW: {} · rev {}\n{}\nSelected before: {}\nSelected after: {}\nPatch SHA-256: {}",escaped(plan.path()),plan.revision().get(),hunks,patch_text(plan.before()),patch_text(plan.after()),plan.digest())
            } else if let Some(v) = self.view.as_ref() {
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
        if reviewing {
            if let Some(digest) = digest {
                self.coverage.bind(digest, self.cached_rows.len());
                self.coverage.mark_visible(self.top..end);
            }
        } else {
            self.coverage.reset();
        }
        let mut output = self.cached_rows[self.top..end].to_vec();
        let instruction = if patch_mode {
            if self.can_approve() {
                "F11 apply exact patch · Esc reject"
            } else {
                "PgDn through patch review · Esc reject"
            }
        } else if reviewing {
            if digest.is_some_and(|digest| self.coverage.decided(digest)) {
                "Review decision used · Esc cancel"
            } else if self.can_approve() {
                "F9 approve exact review · Esc refuse"
            } else {
                "PgDn through complete review · Esc refuse"
            }
        } else if self.view.is_none() {
            "Enter: start review only · Esc close"
        } else if self.view.as_ref().is_some_and(|v| terminal(v.phase)) && self.worker.is_none() {
            if self.proposal.is_some() {
                "F10 review proposed patch · Esc editor"
            } else {
                "Esc: return to editor"
            }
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
            panel.top = panel.coverage.seen_until();
        }
        assert!(panel.can_approve());
        panel.build_view(40, 7);
        assert!(!panel.can_approve());
        panel.build_view(80, 14);
        assert!(!panel.can_approve(), "layout change reset coverage");
    }

    #[test]
    fn decision_latch_survives_stale_review_redraw_and_resize() {
        let mut panel = AgentPanel::new(None);
        panel.active = true;
        panel.view = Some(view());
        panel.build_view(60, 14);
        for _ in 0..200 {
            panel.top = panel.coverage.seen_until();
            panel.build_view(60, 14);
            if panel.can_approve() {
                break;
            }
        }
        let digest = panel.active_digest().unwrap();
        assert!(panel.can_approve());
        assert!(panel.coverage.consume_approval(digest));
        panel.build_view(60, 14);
        assert!(!panel.can_approve());
        panel.build_view(80, 20);
        for _ in 0..200 {
            panel.top = panel.coverage.seen_until();
            panel.build_view(80, 20);
        }
        assert!(!panel.can_approve());
        assert!(panel.coverage.decided(digest));
        panel.coverage.reset();
        assert!(panel.coverage.mark_refused(digest));
        panel.build_view(60, 14);
        assert!(!panel.can_approve());
    }

    #[test]
    fn patch_text_makes_whitespace_and_zero_width_visible() {
        assert_eq!(patch_text(" a\n\u{0301}\"\\"), r#""\x20a\n\u{301}\"\\""#);
    }

    #[test]
    fn patch_review_separate_confirmation_and_readonly_refusal() {
        use axon_agent::context::{ReviewPlan, Target};
        let source = "PRIVATE_PREFIX|界\r\n🦀|PRIVATE_SUFFIX";
        let mut fs = MemoryFileSystem::new();
        fs.seed_file("work/fixture.txt", source.as_bytes().to_vec());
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
        session
            .editor
            .dispatch(
                session.view,
                Command::SetSelection(EditorSelection::new(15, 24)),
            )
            .unwrap();
        let target = Target::new("offline-preview", 1, 1, "fixture", 1).unwrap();
        let selections = [Selection {
            document: session.editor.document(session.document).unwrap(),
            logical_path: "fixture.txt",
            range: 15..24,
        }];
        let review = ReviewPlan::prepare(target.clone(), "Change selected", &selections).unwrap();
        let digest = review.digest();
        let bundle = review
            .approve(digest)
            .unwrap()
            .release(&target, "Change selected", &selections)
            .unwrap();
        let raw = r#"{"kind":"axon.patch.v1","path":"fixture.txt","revision":0,"edits":[{"startByte":15,"endByte":18,"replacement":"中"}]}"#;
        let mut panel = AgentPanel::new(None);
        panel.active = true;
        panel.proposal = Some(PatchProposal::parse(raw, &bundle).unwrap());
        panel.bundle = Some(bundle);
        panel.view = Some(SessionView {
            phase: SessionPhase::Ended,
            review: None,
            output: raw.into(),
            end: None,
            error: None,
        });
        panel.apply_patch(&mut session, Path::new("work"));
        assert!(!session.is_dirty());
        session.viewport.readonly = true;
        panel.start_patch_review(&session, Path::new("work"));
        assert!(panel.patch.is_none());
        session.viewport.readonly = false;
        panel.start_patch_review(&session, Path::new("work"));
        assert!(panel.patch.is_some());
        panel.build_view(50, 8);
        assert!(!panel.can_approve());
        panel.apply_patch(&mut session, Path::new("work"));
        assert!(!session.is_dirty());
        panel.build_view(120, 36);
        assert!(panel.can_approve());
        panel.approve(&session, Path::new("work"));
        assert!(!session.is_dirty());
        panel.apply_patch(&mut session, Path::new("work"));
        assert!(session.is_dirty());
        assert_eq!(
            session.editor.document(session.document).unwrap().text(),
            "PRIVATE_PREFIX|中\r\n🦀|PRIVATE_SUFFIX"
        );
        panel.apply_patch(&mut session, Path::new("work"));
        session.apply_action(EditorAction::Undo, &mut fs);
        // Monotonic revisions deliberately keep the buffer dirty until save.
        assert!(session.is_dirty());
        assert_eq!(
            session.editor.document(session.document).unwrap().text(),
            source
        );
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
