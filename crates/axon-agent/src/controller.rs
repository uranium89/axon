//! A connection-scoped prompt review boundary for a trusted native I/O worker.
//! This does not launch, authenticate, or grant a real provider access.
//! Review/submit must be serialized with the authoritative editor snapshot.
use crate::context::{
    capture_entries, ContextBundle, ContextError, Entry, ReviewPlan, Selection, Target,
};
use crate::stdio::{Event, StdioClient, TransportError};
use crate::{End, State, MAX_PROMPT};
use axon_platform::ContentHash;
use serde_json::json;
use std::io::{Read, Write};
use std::sync::atomic::{AtomicU64, Ordering};

// Process-local monotonic review identity, including across connections with
// identical remote IDs. Never persisted, received from a peer or reset.
static NEXT_TURN: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Ready,
    Reviewing,
    Running,
    Cancelling,
    TurnEnded,
    AuthRequired,
    Closed,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DispatchError {
    NotReady,
    NoReview,
    TurnExhausted,
    EncodedLimit,
    Context(ContextError),
    Transport(TransportError),
}

impl From<ContextError> for DispatchError {
    fn from(value: ContextError) -> Self {
        Self::Context(value)
    }
}

impl From<TransportError> for DispatchError {
    fn from(value: TransportError) -> Self {
        Self::Transport(value)
    }
}

/// Owns an already negotiated ready connection. The symbolic binding is
/// immutable; replacing a profile/workspace/connection requires dropping or
/// closing the old controller. A caller must not share the underlying streams
/// with other writers or treat a symbolic profile as an authentication grant.
pub struct Controller<R: Read, W: Write> {
    transport: StdioClient<R, W>,
    profile: String,
    profile_generation: u64,
    workspace_generation: u64,
    review: Option<ReviewPlan>,
}

impl<R: Read, W: Write> Controller<R, W> {
    pub fn bind(
        transport: StdioClient<R, W>,
        profile: &str,
        profile_generation: u64,
        workspace_generation: u64,
    ) -> Result<Self, DispatchError> {
        if transport.is_closed() || transport.client().state() != State::Ready {
            return Err(DispatchError::NotReady);
        }
        let session = transport
            .client()
            .session_id()
            .ok_or(DispatchError::NotReady)?;
        Target::new(
            profile,
            profile_generation,
            workspace_generation,
            session,
            1,
        )?;
        Ok(Self {
            transport,
            profile: profile.into(),
            profile_generation,
            workspace_generation,
            review: None,
        })
    }

    fn target(&self, turn: u64) -> Result<Target, DispatchError> {
        if self.transport.is_closed() || self.transport.client().state() != State::Ready {
            return Err(DispatchError::NotReady);
        }
        Ok(Target::new(
            &self.profile,
            self.profile_generation,
            self.workspace_generation,
            self.transport
                .client()
                .session_id()
                .ok_or(DispatchError::NotReady)?,
            turn,
        )?)
    }

    pub fn phase(&self) -> Phase {
        let client = self.transport.client();
        match client.state() {
            State::Ready if self.review.is_some() => Phase::Reviewing,
            State::Ready if client.end().is_some() => Phase::TurnEnded,
            State::Ready => Phase::Ready,
            State::Running => Phase::Running,
            State::Cancelling => Phase::Cancelling,
            State::AuthRequired => Phase::AuthRequired,
            State::Failed if matches!(client.end(), Some(End::Disconnected)) => Phase::Closed,
            _ => Phase::Failed,
        }
    }

    /// Raw untrusted text for a frontend's escaped display projection.
    pub fn output(&self) -> &str {
        self.transport.client().output()
    }

    /// Inspect the actual stop/error outcome; TurnEnded does not mean success.
    pub fn end(&self) -> Option<End> {
        self.transport.client().end()
    }

    pub fn pending_request_id(&self) -> Option<u32> {
        self.transport.client().pending_request_id()
    }

    pub fn review(&self) -> Option<&ReviewPlan> {
        self.review.as_ref()
    }

    /// Replace any old review, even on invalid input. This never writes to ACP.
    /// The frontend must display the actual target, prompt and selected entries
    /// before invoking submit and use the digest of that displayed plan.
    pub fn prepare(
        &mut self,
        prompt: &str,
        selections: &[Selection<'_>],
    ) -> Result<&ReviewPlan, DispatchError> {
        self.review = None;
        self.prepare_entries(prompt, capture_entries(selections)?)
    }

    pub fn prepare_entries(
        &mut self,
        prompt: &str,
        entries: Vec<Entry>,
    ) -> Result<&ReviewPlan, DispatchError> {
        self.review = None;
        let turn = NEXT_TURN
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
            .map_err(|_| DispatchError::TurnExhausted)?;
        let plan = ReviewPlan::prepare_entries(self.target(turn)?, prompt, entries)?;
        encode_text(plan.prompt(), plan.entries())?;
        Ok(self.review.insert(plan))
    }

    pub fn dismiss(&mut self) {
        self.review = None;
    }

    /// Explicit trusted local approval of the displayed review. Always consume
    /// the review (also on error). The caller must supply the current stable
    /// selection snapshot; a digest is not an authentication credential.
    /// Successful return retains the exact released bundle for local patch
    /// review. An ambiguous transport error is never retried.
    pub fn submit(
        &mut self,
        displayed_digest: ContentHash,
        current: &[Selection<'_>],
    ) -> Result<ContextBundle, DispatchError> {
        let plan = self.review.take().ok_or(DispatchError::NoReview)?;
        let target = self.target(plan.target().turn())?;
        let prompt = plan.prompt().to_owned();
        let bundle = plan
            .approve(displayed_digest)?
            .release(&target, &prompt, current)?;
        let text = encode_text(bundle.prompt(), bundle.entries())?;
        self.transport.prompt(&text)?;
        Ok(bundle)
    }

    pub fn submit_entries(
        &mut self,
        displayed_digest: ContentHash,
        current: &[Entry],
    ) -> Result<ContextBundle, DispatchError> {
        let plan = self.review.take().ok_or(DispatchError::NoReview)?;
        let target = self.target(plan.target().turn())?;
        let prompt = plan.prompt().to_owned();
        let bundle = plan
            .approve(displayed_digest)?
            .release_entries(&target, &prompt, current)?;
        let text = encode_text(bundle.prompt(), bundle.entries())?;
        self.transport.prompt(&text)?;
        Ok(bundle)
    }

    /// Blocking, worker-only. A real supervisor must enforce process deadlines.
    pub fn receive_one(&mut self) -> Result<Event, DispatchError> {
        let result = self.transport.receive_one();
        if self.transport.is_closed() || self.transport.client().state() != State::Ready {
            self.dismiss();
        }
        Ok(result?)
    }

    pub fn cancel(&mut self) -> Result<(), DispatchError> {
        if self.review.take().is_some() {
            return Ok(());
        }
        Ok(self.transport.cancel()?)
    }

    pub fn timeout(&mut self, request_id: u32) -> Result<(), DispatchError> {
        self.transport.timeout(request_id)?;
        self.dismiss();
        Ok(())
    }

    pub fn close(&mut self) {
        self.dismiss();
        self.transport.close();
    }
}

/// Deterministic text-only ACP payload. JSON is an unambiguous data envelope,
/// not protection against model prompt injection. Only explicitly selected
/// text and its visible metadata are included; no hidden absolute paths,
/// credentials, internal routing generations, or additional file contents.
fn encode_text(prompt: &str, entries: &[Entry]) -> Result<String, DispatchError> {
    let context: Vec<_> = entries
        .iter()
        .map(|entry| {
            let range = entry.range();
            json!({
                "path": entry.path(),
                "startByte": range.start,
                "endByte": range.end,
                "revision": entry.revision().get(),
                "sha256": entry.hash().to_string(),
                "text": entry.content(),
            })
        })
        .collect();
    let text = json!({"instruction":prompt, "selectedContext": context}).to_string();
    if text.len() > MAX_PROMPT {
        return Err(DispatchError::EncodedLimit);
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axon_core::{Document, DocumentId};
    use serde_json::Value;
    use std::io::Cursor;
    use std::io::{BufRead, BufReader, Write};
    use std::sync::{Arc, Mutex};

    #[derive(Clone, Default)]
    struct Recorded(Arc<Mutex<Vec<u8>>>, Arc<Mutex<Option<usize>>>);
    impl Write for Recorded {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            let mut remaining = self.1.lock().unwrap();
            let count = match *remaining {
                Some(0) => return Err(std::io::ErrorKind::BrokenPipe.into()),
                Some(n) => {
                    let count = n.min(buf.len());
                    *remaining = Some(n - count);
                    count
                }
                None => buf.len(),
            };
            self.0.lock().unwrap().extend_from_slice(&buf[..count]);
            Ok(count)
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    impl Recorded {
        fn len(&self) -> usize {
            self.0.lock().unwrap().len()
        }
    }

    const HANDSHAKE: &str = concat!(
        "{\"jsonrpc\":\"2.0\",\"id\":0,\"result\":{\"protocolVersion\":1,\"agentCapabilities\":{},\"authMethods\":[]}}\n",
        "{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"sessionId\":\"same-session\"}}\n"
    );

    fn recorded(extra: &str) -> (Controller<Cursor<Vec<u8>>, Recorded>, Recorded) {
        let output = Recorded::default();
        let mut transport = StdioClient::new(
            Cursor::new(format!("{HANDSHAKE}{extra}").into_bytes()),
            output.clone(),
        );
        transport.initialize().unwrap();
        transport.receive_one().unwrap();
        transport.new_session("/workspace").unwrap();
        transport.receive_one().unwrap();
        (Controller::bind(transport, "local", 1, 1).unwrap(), output)
    }

    #[test]
    fn replaced_cross_connection_dismissed_and_wrong_digest_never_write() {
        let (mut one, bytes) = recorded("");
        let (mut two, other) = recorded("");
        let before = bytes.len();
        let before_other = other.len();
        let old = one.prepare("ask", &[]).unwrap().digest();
        let latest = one.prepare("ask", &[]).unwrap().digest();
        let peer = two.prepare("ask", &[]).unwrap().digest();
        assert_ne!(old, latest);
        assert_ne!(peer, latest);
        assert!(matches!(
            one.submit(old, &[]),
            Err(DispatchError::Context(ContextError::ReviewMismatch))
        ));
        assert!(matches!(
            one.submit(latest, &[]),
            Err(DispatchError::NoReview)
        ));
        assert!(matches!(
            two.submit(latest, &[]),
            Err(DispatchError::Context(ContextError::ReviewMismatch))
        ));
        let next = one.prepare("ask", &[]).unwrap().digest();
        one.cancel().unwrap();
        assert_eq!(one.phase(), Phase::Ready);
        assert!(matches!(
            one.submit(next, &[]),
            Err(DispatchError::NoReview)
        ));
        assert_eq!(bytes.len(), before);
        assert_eq!(other.len(), before_other);
    }

    #[test]
    fn oversize_encoded_and_disconnect_clear_review() {
        let (mut controller, bytes) = recorded("");
        let before = bytes.len();
        let old = controller.prepare("valid", &[]).unwrap().digest();
        assert!(matches!(
            controller.prepare(&"\n".repeat(MAX_PROMPT / 2), &[]),
            Err(DispatchError::EncodedLimit)
        ));
        assert!(matches!(
            controller.submit(old, &[]),
            Err(DispatchError::NoReview)
        ));
        let next = controller.prepare("valid", &[]).unwrap().digest();
        assert_eq!(controller.receive_one(), Ok(Event::Disconnected));
        assert_eq!(controller.phase(), Phase::Closed);
        assert!(matches!(
            controller.submit(next, &[]),
            Err(DispatchError::NoReview)
        ));
        assert_eq!(bytes.len(), before);
    }

    #[test]
    fn partial_send_and_deadline_never_replay() {
        let (mut controller, bytes) = recorded("");
        let before = bytes.len();
        let digest = controller.prepare("valid", &[]).unwrap().digest();
        *bytes.1.lock().unwrap() = Some(7);
        assert!(matches!(
            controller.submit(digest, &[]),
            Err(DispatchError::Transport(TransportError::Frame(
                crate::stdio::FrameError::Io
            )))
        ));
        assert_eq!(bytes.len(), before + 7);
        assert_eq!(controller.phase(), Phase::Closed);
        assert!(matches!(
            controller.submit(digest, &[]),
            Err(DispatchError::NoReview)
        ));
        assert!(matches!(
            controller.prepare("valid", &[]),
            Err(DispatchError::NotReady)
        ));
        assert_eq!(bytes.len(), before + 7);

        let (mut controller, bytes) = recorded("");
        let digest = controller.prepare("valid", &[]).unwrap().digest();
        controller.submit(digest, &[]).unwrap();
        let id = controller.pending_request_id().unwrap();
        let sent = bytes.len();
        assert!(controller.timeout(id - 1).is_err());
        assert_eq!(controller.phase(), Phase::Running);
        controller.timeout(id).unwrap();
        assert_eq!(controller.phase(), Phase::Failed);
        assert_eq!(controller.end(), Some(End::TimedOut));
        assert!(matches!(
            controller.prepare("valid", &[]),
            Err(DispatchError::NotReady)
        ));
        assert_eq!(bytes.len(), sent);
    }

    #[test]
    fn same_revision_different_text_emits_no_bytes() {
        let (mut controller, bytes) = recorded("");
        let before = bytes.len();
        let doc = Document::new("selected".into());
        let different = Document::new("replaced".into());
        let selected = [Selection {
            document: &doc,
            logical_path: "a.rs",
            range: 0..8,
        }];
        let changed = [Selection {
            document: &different,
            logical_path: "a.rs",
            range: 0..8,
        }];
        let digest = controller.prepare("review", &selected).unwrap().digest();
        assert!(matches!(
            controller.submit(digest, &changed),
            Err(DispatchError::Context(ContextError::StaleSelection))
        ));
        assert_eq!(bytes.len(), before);
        // Even same reviewed text after an edit+undo is stale. The underlying
        // Grant has dedicated transaction/undo revision tests.
        assert!(matches!(
            controller.submit(digest, &selected),
            Err(DispatchError::NoReview)
        ));
    }

    #[test]
    fn real_pipes_send_only_exact_review_and_stream_cancelled_output() {
        let (peer_input, client_output) = std::io::pipe().unwrap();
        let (client_input, mut peer_output) = std::io::pipe().unwrap();
        let peer = std::thread::spawn(move || {
            let mut input = BufReader::new(peer_input);
            let mut line = String::new();
            for response in HANDSHAKE.lines() {
                line.clear();
                input.read_line(&mut line).unwrap();
                writeln!(peer_output, "{response}").unwrap();
            }
            line.clear();
            input.read_line(&mut line).unwrap();
            let req: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(req["method"], "session/prompt");
            assert_eq!(req["params"]["sessionId"], "same-session");
            let text = req["params"]["prompt"][0]["text"].as_str().unwrap();
            let sent: Value = serde_json::from_str(text).unwrap();
            assert_eq!(sent["instruction"], "Explain \"this\"");
            assert_eq!(sent["selectedContext"][0]["text"], "界\r\n");
            assert_eq!(sent["selectedContext"][0]["path"], "src/a.rs");
            assert_eq!(sent["selectedContext"][0]["startByte"], 6);
            assert_eq!(sent["selectedContext"][0]["endByte"], 11);
            assert_eq!(sent["selectedContext"].as_array().unwrap().len(), 1);
            assert!(!text.contains("SECRET"));
            writeln!(peer_output, "{}", json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"same-session","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"partial"}}}})).unwrap();
            line.clear();
            input.read_line(&mut line).unwrap();
            assert_eq!(
                serde_json::from_str::<Value>(&line).unwrap()["method"],
                "session/cancel"
            );
            writeln!(
                peer_output,
                "{}",
                json!({"jsonrpc":"2.0","id":2,"result":{"stopReason":"cancelled"}})
            )
            .unwrap();
            line.clear();
            assert_eq!(input.read_line(&mut line).unwrap(), 0);
        });
        let mut transport = StdioClient::new(client_input, client_output);
        transport.initialize().unwrap();
        transport.receive_one().unwrap();
        transport.new_session("/workspace").unwrap();
        transport.receive_one().unwrap();
        let mut controller = Controller::bind(transport, "local", 1, 1).unwrap();
        let document = Document::with_id(
            DocumentId(5),
            "SECRET界\r\nSECRET".into(),
            axon_core::HistoryLimits::default(),
        );
        let selected = [Selection {
            document: &document,
            logical_path: "src/a.rs",
            range: 6..11,
        }];
        let digest = controller
            .prepare("Explain \"this\"", &selected)
            .unwrap()
            .digest();
        let wrong = [Selection {
            document: &document,
            logical_path: "src/a.rs",
            range: 0..6,
        }];
        assert!(matches!(
            controller.submit(digest, &wrong),
            Err(DispatchError::Context(ContextError::StaleSelection))
        ));
        let digest = controller
            .prepare("Explain \"this\"", &selected)
            .unwrap()
            .digest();
        let bundle = controller.submit(digest, &selected).unwrap();
        assert_eq!(bundle.review_digest(), digest);
        assert_eq!(controller.phase(), Phase::Running);
        assert!(matches!(
            controller.submit(digest, &selected),
            Err(DispatchError::NoReview)
        ));
        controller.receive_one().unwrap();
        assert_eq!(controller.output(), "partial");
        controller.cancel().unwrap();
        assert_eq!(controller.phase(), Phase::Cancelling);
        controller.receive_one().unwrap();
        assert_eq!(controller.phase(), Phase::TurnEnded);
        assert_eq!(controller.end(), Some(End::Stopped(crate::Stop::Cancelled)));
        controller.close();
        peer.join().unwrap();
    }
}
