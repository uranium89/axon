//! One-turn frontend worker, offline and owner-authorized only. No model
//! provider, file/exec grant, or UI-thread blocking reads. All review snapshots
//! include only deliberately selected entries captured by the trusted editor.
use crate::{
    context::{ContextBundle, Entry, MAX_CONTEXT_BYTES, MAX_SELECTIONS},
    controller::{Controller, DispatchError, Phase},
    proposal::PatchProposal,
    stdio::StdioClient,
    supervisor::{Cancellation, FactoryError, Failure, OfflineFactory},
    End, State, Stop, MAX_PROMPT,
};
use axon_platform::ContentHash;
use std::{
    io::{Read, Write},
    sync::{
        mpsc::{self, Receiver, RecvTimeoutError, SyncSender},
        Arc, Mutex,
    },
    thread::{self, JoinHandle},
    time::Duration,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionPhase {
    Starting,
    Reviewing,
    Submitting,
    Running,
    Finishing,
    Cancelling,
    Cancelled,
    Ended,
    Refused,
    AuthRequired,
    Failed,
}
#[derive(Clone, PartialEq, Eq)]
pub struct ReviewView {
    pub target: String,
    pub prompt: String,
    pub context: Vec<String>,
    pub digest: ContentHash,
}
#[derive(Clone, PartialEq, Eq)]
pub struct SessionView {
    pub phase: SessionPhase,
    pub review: Option<ReviewView>,
    pub output: String,
    pub end: Option<End>,
    pub error: Option<FactoryError>,
}
pub struct Completion {
    pub released: Option<ContextBundle>,
    pub proposal: Option<PatchProposal>,
    pub end: Option<End>,
    pub phase: SessionPhase,
}
enum Decision {
    Approve(ContentHash, Vec<Entry>),
    Refuse,
}

/// Display only; escape controls, hidden directional/zero-width controls and
/// literal backslashes. Never interpret peer output as terminal escape bytes.
pub fn escaped(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        if c.is_control()
            || matches!(c,'\\'|'\u{00ad}'|'\u{034f}'|'\u{061c}'|'\u{180b}'..='\u{180f}'|'\u{200b}'..='\u{200f}'|'\u{202a}'..='\u{202e}'|'\u{2060}'..='\u{206f}'|'\u{fe00}'..='\u{fe0f}'|'\u{feff}'|'\u{e0000}'..='\u{e007f}'|'\u{e0100}'..='\u{e01ef}')
        {
            out.extend(c.escape_default());
        } else {
            out.push(c);
        }
    }
    out
}
pub struct OfflineSession {
    view: Arc<Mutex<SessionView>>,
    decision: SyncSender<Decision>,
    cancellation: Cancellation,
    worker: Option<JoinHandle<Result<Completion, FactoryError>>>,
}
fn update(view: &Arc<Mutex<SessionView>>, f: impl FnOnce(&mut SessionView)) {
    if let Ok(mut view) = view.lock() {
        f(&mut view);
    }
}
fn valid_entries(entries: &[Entry]) -> bool {
    entries.len() <= MAX_SELECTIONS
        && entries.iter().enumerate().all(|(index, entry)| {
            !entries[..index].iter().any(|prior| {
                prior.id() == entry.id() || prior.path().eq_ignore_ascii_case(entry.path())
            })
        })
        && entries
            .iter()
            .try_fold(0usize, |sum, e| sum.checked_add(e.content().len()))
            .is_some_and(|n| n <= MAX_CONTEXT_BYTES)
}
impl OfflineSession {
    pub fn start(
        factory: OfflineFactory,
        profile: String,
        profile_generation: u64,
        workspace_generation: u64,
        prompt: String,
        entries: Vec<Entry>,
        wall: Duration,
    ) -> Result<Self, FactoryError> {
        if prompt.is_empty() || prompt.len() > MAX_PROMPT || !valid_entries(&entries) {
            return Err(FactoryError::InvalidConfig);
        }
        let view = Arc::new(Mutex::new(SessionView {
            phase: SessionPhase::Starting,
            review: None,
            output: String::new(),
            end: None,
            error: None,
        }));
        let cancellation = Cancellation::default();
        let (decision, receiver) = mpsc::sync_channel(1);
        let worker_view = view.clone();
        let worker_cancel = cancellation.clone();
        let (image, entrypoint, args) = factory.review_identity();
        let runtime = format!(
            "offline image {} · executable {} · literal argv {:?}",
            escaped(image),
            escaped(entrypoint),
            args.iter().map(|arg| escaped(arg)).collect::<Vec<_>>()
        );
        let input = TurnInput {
            runtime,
            profile,
            profile_generation,
            workspace_generation,
            prompt,
            entries,
        };
        let worker = thread::Builder::new()
            .spawn(move || {
                let turn_view = worker_view.clone();
                let turn_cancel = worker_cancel.clone();
                let outcome = factory.run_cancellable(wall, worker_cancel, move |client| {
                    run_turn(client, input, receiver, &turn_view, &turn_cancel)
                });
                update(&worker_view, |v| {
                    v.review = None;
                    match &outcome {
                        Ok(done) => {
                            v.phase = done.phase;
                            v.end = done.end;
                        }
                        Err(error) => {
                            v.phase =
                                if matches!(error, FactoryError::Supervision(Failure::Cancelled)) {
                                    SessionPhase::Cancelled
                                } else {
                                    SessionPhase::Failed
                                };
                            v.error = Some(error.clone());
                        }
                    }
                });
                outcome
            })
            .map_err(|_| FactoryError::Supervision(Failure::Worker))?;
        Ok(Self {
            view,
            decision,
            cancellation,
            worker: Some(worker),
        })
    }
    pub fn view(&self) -> Option<SessionView> {
        self.view.lock().ok().map(|v| v.clone())
    }
    /// UI must capture fresh selections from stable editor state and freeze
    /// editing until Running/terminal state, not reuse the initial entries.
    pub fn approve(&self, digest: ContentHash, current: Vec<Entry>) -> bool {
        let Ok(mut v) = self.view.lock() else {
            return false;
        };
        if v.phase != SessionPhase::Reviewing {
            return false;
        }
        let allow = valid_entries(&current) && v.review.as_ref().map(|r| r.digest) == Some(digest);
        // A stale displayed digest or invalid snapshot consumes this action
        // as a refusal, never leaves an old review silently armed.
        let decision = if allow {
            Decision::Approve(digest, current)
        } else {
            Decision::Refuse
        };
        if self.decision.try_send(decision).is_err() {
            return false;
        }
        v.phase = SessionPhase::Submitting;
        v.review = None;
        allow
    }
    pub fn refuse(&self) -> bool {
        let Ok(mut v) = self.view.lock() else {
            return false;
        };
        if v.phase != SessionPhase::Reviewing {
            return false;
        }
        if self.decision.try_send(Decision::Refuse).is_err() {
            return false;
        }
        v.phase = SessionPhase::Submitting;
        v.review = None;
        true
    }
    pub fn cancel(&self) {
        self.cancellation.cancel();
        update(&self.view, |v| {
            if matches!(
                v.phase,
                SessionPhase::Starting
                    | SessionPhase::Reviewing
                    | SessionPhase::Submitting
                    | SessionPhase::Running
                    | SessionPhase::Finishing
            ) {
                v.phase = SessionPhase::Cancelling;
                v.review = None;
            }
        });
    }
    pub fn try_finish(&mut self) -> Option<Result<Completion, FactoryError>> {
        if !self.worker.as_ref()?.is_finished() {
            return None;
        }
        let result = self.worker.take()?.join().unwrap_or_else(|_| {
            let error = FactoryError::Supervision(Failure::Worker);
            update(&self.view, |v| {
                v.phase = SessionPhase::Failed;
                v.review = None;
                v.error = Some(error.clone());
            });
            Err(error)
        });
        Some(result)
    }
}
impl Drop for OfflineSession {
    fn drop(&mut self) {
        if self.worker.is_some() {
            self.cancel();
        }
    }
}
struct TurnInput {
    runtime: String,
    profile: String,
    profile_generation: u64,
    workspace_generation: u64,
    prompt: String,
    entries: Vec<Entry>,
}

fn without_release(phase: SessionPhase, end: Option<End>) -> Completion {
    Completion {
        released: None,
        proposal: None,
        end,
        phase,
    }
}

fn starting_auth_required<R: Read, W: Write>(client: &mut StdioClient<R, W>) -> Completion {
    client.close();
    without_release(SessionPhase::AuthRequired, Some(End::AuthRequired))
}

/// The real worker, split from its OS supervisor so the review state machine
/// can also be exercised on deterministic owned pipes.
fn run_turn<R: Read, W: Write>(
    mut client: StdioClient<R, W>,
    input: TurnInput,
    receiver: Receiver<Decision>,
    view: &Arc<Mutex<SessionView>>,
    cancellation: &Cancellation,
) -> Result<Completion, Failure> {
    client.initialize().map_err(|_| Failure::Worker)?;
    while client.client().state() == State::Initializing {
        client.receive_one().map_err(|_| Failure::Worker)?;
    }
    if client.client().state() == State::AuthRequired {
        return Ok(starting_auth_required(&mut client));
    }
    if client.client().state() != State::Initialized {
        return Err(Failure::Worker);
    }
    client.new_session("/tmp").map_err(|_| Failure::Worker)?;
    while client.client().state() == State::CreatingSession {
        client.receive_one().map_err(|_| Failure::Worker)?;
    }
    if client.client().state() == State::AuthRequired {
        return Ok(starting_auth_required(&mut client));
    }
    let mut controller = Controller::bind(
        client,
        &input.profile,
        input.profile_generation,
        input.workspace_generation,
    )
    .map_err(|_| Failure::Worker)?;
    let plan = controller
        .prepare_entries(&input.prompt, input.entries)
        .map_err(|_| Failure::Worker)?;
    let display = ReviewView {
        target: format!(
            "{} · {} · profile generation {} · workspace generation {} · session {} · turn {}",
            input.runtime,
            escaped(plan.target().profile()),
            plan.target().profile_generation(),
            plan.target().workspace_generation(),
            escaped(plan.target().session()),
            plan.target().turn()
        ),
        prompt: escaped(plan.prompt()),
        context: plan
            .entries()
            .iter()
            .map(|e| {
                format!(
                    "{} · rev {} · bytes {}..{} · SHA-256 {}\n{}",
                    escaped(e.path()),
                    e.revision().get(),
                    e.range().start,
                    e.range().end,
                    e.hash(),
                    escaped(e.content())
                )
            })
            .collect(),
        digest: plan.digest(),
    };
    update(view, |v| {
        if v.phase != SessionPhase::Cancelling {
            v.phase = SessionPhase::Reviewing;
            v.review = Some(display);
        }
    });
    let Some((digest, current)) = wait_approval(receiver, cancellation) else {
        controller.dismiss();
        controller.close();
        return Ok(without_release(SessionPhase::Refused, None));
    };
    if cancellation.is_cancelled() {
        return Err(Failure::Cancelled);
    }
    let bundle = match controller.submit_entries(digest, &current) {
        Ok(bundle) => bundle,
        Err(DispatchError::Context(_) | DispatchError::NoReview) => {
            controller.close();
            return Ok(without_release(SessionPhase::Refused, None));
        }
        Err(_) => return Err(Failure::Worker),
    };
    update(view, |v| {
        v.review = None;
        if v.phase != SessionPhase::Cancelling {
            v.phase = SessionPhase::Running;
        }
    });
    let mut seen_raw = 0;
    while matches!(controller.phase(), Phase::Running | Phase::Cancelling) {
        let result = controller.receive_one();
        let output = controller.output();
        // A single turn only appends. Escape each new suffix once instead
        // of rescanning the accumulated transcript for every streamed token.
        update(view, |v| {
            if output.len() >= seen_raw && output.is_char_boundary(seen_raw) {
                v.output.push_str(&escaped(&output[seen_raw..]));
            } else {
                v.output = escaped(output);
            }
            v.end = controller.end();
        });
        seen_raw = output.len();
        if result.is_err() {
            return Err(Failure::Worker);
        }
    }
    let end = controller.end();
    // Full exact JSON only after a successful logical turn. Candidate is
    // exposed only if the supervisor subsequently verifies clean cleanup.
    let proposal = if end == Some(End::Stopped(Stop::EndTurn)) {
        PatchProposal::parse(controller.output(), &bundle).ok()
    } else {
        None
    };
    controller.close();
    update(view, |v| {
        if v.phase != SessionPhase::Cancelling {
            v.phase = SessionPhase::Finishing;
        }
    });
    Ok(Completion {
        proposal,
        released: if end == Some(End::Stopped(Stop::EndTurn)) {
            Some(bundle)
        } else {
            None
        },
        end,
        phase: match end {
            Some(End::AuthRequired) => SessionPhase::AuthRequired,
            Some(End::Stopped(_)) => SessionPhase::Ended,
            _ => SessionPhase::Failed,
        },
    })
}

fn wait_approval(
    receiver: Receiver<Decision>,
    cancellation: &Cancellation,
) -> Option<(ContentHash, Vec<Entry>)> {
    while !cancellation.is_cancelled() {
        match receiver.recv_timeout(Duration::from_millis(50)) {
            Ok(Decision::Approve(digest, current)) => return Some((digest, current)),
            Ok(Decision::Refuse) | Err(RecvTimeoutError::Disconnected) => return None,
            Err(RecvTimeoutError::Timeout) => (),
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::{capture_entries, Selection};
    use axon_core::{Document, DocumentId, HistoryLimits};
    use std::io::Cursor;

    const INIT: &str = "{\"jsonrpc\":\"2.0\",\"id\":0,\"result\":{\"protocolVersion\":1,\"agentCapabilities\":{},\"authMethods\":[]}}\n";
    const SESSION: &str =
        "{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"sessionId\":\"synthetic\"}}\n";
    const CALLBACK: &str = "{\"jsonrpc\":\"2.0\",\"id\":\"peer-permission\",\"method\":\"session/request_permission\",\"params\":{\"sessionId\":\"synthetic\",\"toolCall\":{\"toolCallId\":\"a\",\"title\":\"write\"},\"options\":[{\"optionId\":\"any\",\"name\":\"Allow always\",\"kind\":\"allow_always\"}]}}\n";
    const CHUNK: &str = "{\"jsonrpc\":\"2.0\",\"method\":\"session/update\",\"params\":{\"sessionId\":\"synthetic\",\"update\":{\"sessionUpdate\":\"agent_message_chunk\",\"content\":{\"type\":\"text\",\"text\":\"chunk\\u001b界\"}}}}\n";
    const STOP: &str = "{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"stopReason\":\"end_turn\"}}\n";
    #[derive(Clone, Default)]
    struct Recorded(Arc<Mutex<Vec<u8>>>);
    impl Write for Recorded {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    fn doc(text: &str) -> Document {
        Document::with_id(DocumentId(7), text.into(), HistoryLimits::default())
    }
    fn entries(doc: &Document) -> Vec<Entry> {
        capture_entries(&[Selection {
            document: doc,
            logical_path: "fixture.txt",
            range: 15..24,
        }])
        .unwrap()
    }
    fn input() -> TurnInput {
        TurnInput {
            runtime: "synthetic offline runtime".into(),
            profile: "offline-preview".into(),
            profile_generation: 1,
            workspace_generation: 1,
            prompt: "Explain selected".into(),
            entries: entries(&doc("PRIVATE_PREFIX|界\r\n🦀|PRIVATE_SUFFIX")),
        }
    }
    fn view() -> Arc<Mutex<SessionView>> {
        Arc::new(Mutex::new(SessionView {
            phase: SessionPhase::Starting,
            review: None,
            output: String::new(),
            end: None,
            error: None,
        }))
    }
    fn wait_review(view: &Arc<Mutex<SessionView>>) -> ReviewView {
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        loop {
            if let Some(review) = view.lock().unwrap().review.clone() {
                return review;
            }
            assert!(std::time::Instant::now() < deadline, "review missing");
            thread::sleep(Duration::from_millis(2));
        }
    }
    #[test]
    fn owned_review_wire_exact_selection_permission_denial_and_stop() {
        let v = view();
        let writer = Recorded::default();
        let peer = writer.clone();
        let (tx, rx) = mpsc::sync_channel(1);
        let worker_view = v.clone();
        let worker = thread::spawn(move || {
            run_turn(
                StdioClient::new(
                    Cursor::new(format!("{INIT}{SESSION}{CALLBACK}{CHUNK}{STOP}").into_bytes()),
                    peer,
                ),
                input(),
                rx,
                &worker_view,
                &Cancellation::default(),
            )
        });
        let review = wait_review(&v);
        let before = writer.0.lock().unwrap().clone();
        assert_eq!(
            before
                .split(|b| *b == b'\n')
                .filter(|s| !s.is_empty())
                .count(),
            2
        );
        assert!(review.target.contains("session synthetic") && review.prompt == "Explain selected");
        assert!(!review.context[0].contains("PRIVATE_"));
        assert!(review.context[0].contains("界\\r\\n🦀"));
        tx.send(Decision::Approve(
            review.digest,
            entries(&doc("PRIVATE_PREFIX|界\r\n🦀|PRIVATE_SUFFIX")),
        ))
        .unwrap();
        let done = worker.join().unwrap().unwrap();
        assert_eq!(done.phase, SessionPhase::Ended);
        assert_eq!(done.end, Some(End::Stopped(Stop::EndTurn)));
        assert_eq!(done.released.unwrap().entries()[0].content(), "界\r\n🦀");
        let after = writer.0.lock().unwrap().clone();
        let lines: Vec<_> = after
            .split(|b| *b == b'\n')
            .filter(|s| !s.is_empty())
            .collect();
        assert_eq!(lines.len(), 4);
        // The original C peer independently asserts every byte, including
        // ordered nested JSON and CRLF escaping. Keep the fixture aligned.
        let literal = include_str!("../../../scripts/isolation/probe.c")
            .lines()
            .find_map(|line| line.trim().strip_prefix("static const char expected[] = "))
            .unwrap()
            .trim_end_matches(';');
        let expected: String = serde_json::from_str(literal).unwrap();
        assert_eq!(lines[2], expected.trim_end_matches('\n').as_bytes());
        let request: serde_json::Value = serde_json::from_slice(lines[2]).unwrap();
        let text = request["params"]["prompt"][0]["text"].as_str().unwrap();
        assert!(!text.contains("PRIVATE_"));
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(text).unwrap(),
            serde_json::json!({
                "instruction":"Explain selected","selectedContext":[{"path":"fixture.txt","startByte":15,"endByte":24,"revision":0,"sha256":"303dc943d35861fe8b4effaf7265e283ed5065eac535e40f10a258c86d37f13a","text":"界\r\n🦀"}]
            })
        );
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(lines[3]).unwrap()["result"],
            serde_json::json!({"outcome":{"outcome":"cancelled"}})
        );
        assert_eq!(v.lock().unwrap().output, "chunk\\u{1b}界");
        assert_eq!(v.lock().unwrap().phase, SessionPhase::Finishing);
    }

    #[test]
    fn only_clean_end_turn_releases_a_structured_patch_candidate() {
        let patch = serde_json::json!({"kind":"axon.patch.v1","path":"fixture.txt","revision":0,
            "edits":[{"startByte":15,"endByte":18,"replacement":"中"}]})
        .to_string();
        let update = serde_json::json!({"jsonrpc":"2.0","method":"session/update",
            "params":{"sessionId":"synthetic","update":{"sessionUpdate":"agent_message_chunk",
            "content":{"type":"text","text":patch}}}});
        for (stop, expected) in [
            (STOP.to_string(), true),
            (STOP.replace("end_turn", "max_tokens"), false),
        ] {
            let v = view();
            let (tx, rx) = mpsc::sync_channel(1);
            let worker_view = v.clone();
            let stream = format!("{INIT}{SESSION}{update}\n{stop}");
            let worker = thread::spawn(move || {
                run_turn(
                    StdioClient::new(Cursor::new(stream.into_bytes()), Recorded::default()),
                    input(),
                    rx,
                    &worker_view,
                    &Cancellation::default(),
                )
            });
            let review = wait_review(&v);
            tx.send(Decision::Approve(
                review.digest,
                entries(&doc("PRIVATE_PREFIX|界\r\n🦀|PRIVATE_SUFFIX")),
            ))
            .unwrap();
            let done = worker.join().unwrap().unwrap();
            assert_eq!(done.proposal.is_some(), expected);
            assert_eq!(done.released.is_some(), expected);
        }
    }

    #[test]
    fn remote_error_preserves_partial_display_without_released_patch_context() {
        let v = view();
        let writer = Recorded::default();
        let (tx, rx) = mpsc::sync_channel(1);
        let worker_view = v.clone();
        let worker = thread::spawn(move || {
            let error = "{\"jsonrpc\":\"2.0\",\"id\":2,\"error\":{\"code\":-32001,\"message\":\"synthetic\"}}\n";
            run_turn(
                StdioClient::new(
                    Cursor::new(format!("{INIT}{SESSION}{CHUNK}{error}").into_bytes()),
                    writer,
                ),
                input(),
                rx,
                &worker_view,
                &Cancellation::default(),
            )
        });
        let review = wait_review(&v);
        tx.send(Decision::Approve(
            review.digest,
            entries(&doc("PRIVATE_PREFIX|界\r\n🦀|PRIVATE_SUFFIX")),
        ))
        .unwrap();
        let done = worker.join().unwrap().unwrap();
        assert_eq!(done.phase, SessionPhase::Failed);
        assert_eq!(done.end, Some(End::RemoteError(-32001)));
        assert!(done.released.is_none());
        assert!(done.proposal.is_none());
        assert_eq!(v.lock().unwrap().output, "chunk\\u{1b}界");
    }

    #[test]
    fn stale_owned_snapshot_same_revision_emits_no_prompt() {
        let v = view();
        let writer = Recorded::default();
        let peer = writer.clone();
        let (tx, rx) = mpsc::sync_channel(1);
        let worker_view = v.clone();
        let worker = thread::spawn(move || {
            run_turn(
                StdioClient::new(Cursor::new(format!("{INIT}{SESSION}").into_bytes()), peer),
                input(),
                rx,
                &worker_view,
                &Cancellation::default(),
            )
        });
        let review = wait_review(&v);
        tx.send(Decision::Approve(
            review.digest,
            entries(&doc("PRIVATE_PREFIX|中\r\n🦀|PRIVATE_SUFFIX")),
        ))
        .unwrap();
        let done = worker.join().unwrap().unwrap();
        assert_eq!(done.phase, SessionPhase::Refused);
        assert!(done.released.is_none());
        assert_eq!(
            writer
                .0
                .lock()
                .unwrap()
                .split(|b| *b == b'\n')
                .filter(|s| !s.is_empty())
                .count(),
            2
        );
    }

    #[test]
    fn wrong_review_digest_consumes_action_without_approval() {
        let v = view();
        let (tx, rx) = mpsc::sync_channel(1);
        update(&v, |v| {
            v.phase = SessionPhase::Reviewing;
            v.review = Some(ReviewView {
                target: "x".into(),
                prompt: "p".into(),
                context: vec![],
                digest: ContentHash::compute(b"right"),
            });
        });
        let session = OfflineSession {
            view: v,
            decision: tx,
            cancellation: Cancellation::default(),
            worker: None,
        };
        assert!(!session.approve(ContentHash::compute(b"wrong"), vec![]));
        assert!(matches!(rx.try_recv(), Ok(Decision::Refuse)));
        assert_eq!(session.view().unwrap().phase, SessionPhase::Submitting);
        assert!(session.view().unwrap().review.is_none());
        assert!(!session.approve(ContentHash::compute(b"right"), vec![]));
    }

    #[test]
    fn cancellation_wakes_review_wait_and_escapes_controls() {
        let cancel = Cancellation::default();
        let waiter = cancel.clone();
        let (_tx, rx) = mpsc::sync_channel(1);
        let thread = thread::spawn(move || wait_approval(rx, &waiter));
        cancel.cancel();
        assert!(thread.join().unwrap().is_none());
        assert_eq!(
            escaped("a\\\r\n\u{1b}\u{202e}界"),
            "a\\\\\\r\\n\\u{1b}\\u{202e}界"
        );
    }
}
