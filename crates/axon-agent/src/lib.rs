//! ACP v1 text-only protocol client and bounded caller-owned stdio framing.
//! The state machine does not perform I/O. The stdio module owns framing and
//! connection fencing; a host must supervise deadlines and child processes.
//! No provider, credential collection or executable launch is implemented.
pub mod context;
pub mod controller;
#[cfg(target_os = "linux")]
pub mod offline_profile;
#[cfg(target_os = "linux")]
pub mod offline_session;
pub mod patch;
pub mod proposal;
pub mod stdio;
#[cfg(target_os = "linux")]
pub mod supervisor;
mod wire;

use serde_json::{json, Value};
use wire::{decode, encode, safe_id, Message};
pub use wire::{Fault, MAX_FRAME};

pub const PROTOCOL_VERSION: u64 = 1;
pub const MAX_PROMPT: usize = 64 << 10;
pub const MAX_OUTPUT: usize = 256 << 10;
pub const MAX_EVENTS: usize = 4096;
pub const MAX_AUTH_METHODS: usize = 16;
const MAX_CWD: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    New,
    Initializing,
    Initialized,
    AuthRequired,
    Authenticating,
    CreatingSession,
    Ready,
    Running,
    Cancelling,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stop {
    EndTurn,
    MaxTokens,
    MaxTurnRequests,
    Refusal,
    Cancelled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    Stopped(Stop),
    RemoteError(i32),
    AuthRequired,
    Disconnected,
    TimedOut,
    Protocol(Fault),
}

/// Agent capability metadata only. Optional capabilities are not implemented
/// merely because the agent advertises them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Capabilities {
    pub load_session: bool,
    pub image: bool,
    pub audio: bool,
    pub embedded_context: bool,
}

/// Every callback response is produced synchronously; no grant can be deferred
/// or stored. No arbitrary method is ever executed.
#[derive(PartialEq, Eq)]
pub enum Receive {
    Updated,
    Ignored,
    Respond(Vec<u8>),
}

#[derive(Clone, Copy)]
enum Op {
    Initialize,
    Authenticate,
    NewSession,
    Prompt,
}

pub struct Client {
    state: State,
    next_id: u32,
    awaiting: Option<(u32, Op)>,
    session: Option<String>,
    auth_methods: Vec<String>,
    capabilities: Capabilities,
    output: String,
    events: usize,
    end: Option<End>,
}

impl Default for Client {
    fn default() -> Self {
        Self::new()
    }
}

impl Client {
    pub fn new() -> Self {
        Self {
            state: State::New,
            next_id: 0,
            awaiting: None,
            session: None,
            auth_methods: Vec::new(),
            capabilities: Capabilities::default(),
            output: String::new(),
            events: 0,
            end: None,
        }
    }

    pub fn state(&self) -> State {
        self.state
    }

    pub fn capabilities(&self) -> Capabilities {
        self.capabilities
    }

    pub fn agent_auth_methods(&self) -> &[String] {
        &self.auth_methods
    }

    pub fn session_id(&self) -> Option<&str> {
        self.session.as_deref()
    }

    /// Untrusted agent message text, not commands or instructions.
    /// A future UI must render as escaped display text, not terminal controls.
    pub fn output(&self) -> &str {
        &self.output
    }

    pub fn end(&self) -> Option<End> {
        self.end
    }

    fn request(&mut self, op: Op, method: &str, params: Value) -> Result<Vec<u8>, Fault> {
        if self.awaiting.is_some() {
            return Err(Fault::State);
        }
        let id = self.next_id;
        let next = id.checked_add(1).ok_or(Fault::IdExhausted)?;
        let bytes = encode(&json!({
            "jsonrpc": "2.0", "id": id, "method": method, "params": params
        }))?;
        self.next_id = next;
        self.awaiting = Some((id, op));
        Ok(bytes)
    }

    pub fn initialize(&mut self) -> Result<Vec<u8>, Fault> {
        if self.state != State::New {
            return Err(Fault::State);
        }
        let bytes = self.request(
            Op::Initialize,
            "initialize",
            json!({
                "protocolVersion": PROTOCOL_VERSION,
                "clientCapabilities": {},
                "clientInfo": {"name":"axon", "version":env!("CARGO_PKG_VERSION")}
            }),
        )?;
        self.state = State::Initializing;
        Ok(bytes)
    }

    /// Explicit caller choice of an advertised protocol-driven method.
    /// No credential or terminal method can be submitted by this API.
    pub fn authenticate(&mut self, method: &str) -> Result<Vec<u8>, Fault> {
        if self.state != State::AuthRequired {
            return Err(Fault::State);
        }
        if !self.auth_methods.iter().any(|id| id == method) {
            return Err(Fault::UnsupportedAuth);
        }
        let bytes = self.request(
            Op::Authenticate,
            "authenticate",
            json!({"methodId": method}),
        )?;
        self.state = State::Authenticating;
        Ok(bytes)
    }

    /// Accept a virtual absolute POSIX directory supplied by the mock caller.
    /// Not a filesystem check or a real host workspace grant.
    pub fn new_session(&mut self, virtual_cwd: &str) -> Result<Vec<u8>, Fault> {
        if self.state != State::Initialized {
            return Err(Fault::State);
        }
        if virtual_cwd.len() > MAX_CWD
            || !virtual_cwd.starts_with('/')
            || virtual_cwd.chars().any(char::is_control)
            || virtual_cwd
                .split('/')
                .any(|part| matches!(part, "." | ".."))
        {
            return Err(Fault::InputLimit);
        }
        let bytes = self.request(
            Op::NewSession,
            "session/new",
            json!({"cwd": virtual_cwd, "mcpServers": []}),
        )?;
        self.state = State::CreatingSession;
        Ok(bytes)
    }

    /// Only an explicit caller-provided text prompt. No context gathering,
    /// files, model IDs, provider settings, embedded resources or MCP.
    pub fn prompt(&mut self, text: &str) -> Result<Vec<u8>, Fault> {
        if self.state != State::Ready {
            return Err(Fault::State);
        }
        if text.is_empty() || text.len() > MAX_PROMPT {
            return Err(Fault::InputLimit);
        }
        let session = self.session.as_deref().ok_or(Fault::State)?;
        let bytes = self.request(
            Op::Prompt,
            "session/prompt",
            json!({"sessionId":session, "prompt":[{"type":"text", "text":text}]}),
        )?;
        self.output.clear();
        self.events = 0;
        self.end = None;
        self.state = State::Running;
        Ok(bytes)
    }

    /// Cancellation is a notification, not proof that a provider stopped.
    /// Remain cancelling until the prompt response or adapter deadline.
    pub fn cancel(&mut self) -> Result<Vec<u8>, Fault> {
        if self.state != State::Running {
            return Err(Fault::State);
        }
        let session = self.session.as_deref().ok_or(Fault::State)?;
        let bytes = encode(&json!({
            "jsonrpc":"2.0", "method":"session/cancel", "params":{"sessionId":session}
        }))?;
        self.state = State::Cancelling;
        Ok(bytes)
    }

    /// Adapter reports transport loss; never automatically resume or resend.
    /// Keep partial output for review, but destroy the session handle.
    pub fn disconnect(&mut self) {
        self.fail(End::Disconnected);
    }

    /// The current request identity, for the adapter to correlate its timer.
    pub fn pending_request_id(&self) -> Option<u32> {
        self.awaiting.map(|(id, _)| id)
    }

    /// Adapter enforces the actual deadline. Stale timers cannot fail a
    /// later request. This is not a process-kill or transport cancellation.
    pub fn timeout(&mut self, request_id: u32) -> Result<(), Fault> {
        if self.pending_request_id() != Some(request_id) {
            return Err(Fault::Uncorrelated);
        }
        self.fail(End::TimedOut);
        Ok(())
    }

    fn fail(&mut self, end: End) {
        self.awaiting = None;
        self.session = None;
        self.auth_methods.clear();
        self.capabilities = Capabilities::default();
        self.state = State::Failed;
        self.end = Some(end);
    }

    pub fn receive(&mut self, bytes: &[u8]) -> Result<Receive, Fault> {
        if self.state == State::Failed || self.state == State::New {
            return Err(Fault::State);
        }
        let result = decode(bytes).and_then(|message| match message {
            Message::Response { id, outcome } => self.response(id, outcome),
            Message::Call { id, method, params } => self.call(id, &method, &params),
        });
        if let Err(fault) = result.as_ref() {
            if !matches!(fault, Fault::Uncorrelated | Fault::UnknownSession) {
                self.fail(End::Protocol(*fault));
            }
        }
        result
    }

    fn response(&mut self, id: u32, outcome: Result<Value, i32>) -> Result<Receive, Fault> {
        let (expected, op) = self.awaiting.ok_or(Fault::Uncorrelated)?;
        if id != expected {
            return Err(Fault::Uncorrelated);
        }
        self.awaiting = None;
        let value = match outcome {
            Ok(value) => value,
            Err(code) => {
                if code == -32000 && !matches!(op, Op::Initialize) {
                    self.state = State::AuthRequired;
                    self.end = Some(End::AuthRequired);
                } else if matches!(op, Op::Prompt) {
                    self.state = State::Ready;
                    self.end = Some(End::RemoteError(code));
                } else if matches!(op, Op::Authenticate) {
                    self.state = State::AuthRequired;
                    self.end = Some(End::RemoteError(code));
                } else {
                    self.fail(End::RemoteError(code));
                }
                return Ok(Receive::Updated);
            }
        };
        if !value.is_object() {
            return Err(Fault::Malformed);
        }
        match op {
            Op::Initialize => {
                self.accept_initialize(&value)?;
                self.state = State::Initialized;
            }
            Op::Authenticate => {
                self.state = if self.session.is_some() {
                    State::Ready
                } else {
                    State::Initialized
                };
                self.end = None;
            }
            Op::NewSession => {
                let session = value
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .filter(|s| safe_id(s))
                    .ok_or(Fault::Malformed)?;
                self.session = Some(session.into());
                self.state = State::Ready;
                self.end = None;
            }
            Op::Prompt => {
                let stop = match value.get("stopReason").and_then(Value::as_str) {
                    Some("end_turn") => Stop::EndTurn,
                    Some("max_tokens") => Stop::MaxTokens,
                    Some("max_turn_requests") => Stop::MaxTurnRequests,
                    Some("refusal") => Stop::Refusal,
                    Some("cancelled") => Stop::Cancelled,
                    _ => return Err(Fault::Malformed),
                };
                self.end = Some(End::Stopped(stop));
                self.state = State::Ready;
            }
        }
        Ok(Receive::Updated)
    }

    fn accept_initialize(&mut self, value: &Value) -> Result<(), Fault> {
        if value.get("protocolVersion").and_then(Value::as_u64) != Some(PROTOCOL_VERSION) {
            return Err(Fault::UnsupportedVersion);
        }
        let capabilities = value.get("agentCapabilities").ok_or(Fault::Malformed)?;
        if !capabilities.is_object() {
            return Err(Fault::Malformed);
        }
        let prompt = capabilities.get("promptCapabilities");
        if prompt.is_some_and(|p| !p.is_object() && !p.is_null()) {
            return Err(Fault::Malformed);
        }
        let bool_field = |v: Option<&Value>| -> Result<bool, Fault> {
            match v {
                None | Some(Value::Null) => Ok(false),
                Some(Value::Bool(value)) => Ok(*value),
                _ => Err(Fault::Malformed),
            }
        };
        self.capabilities = Capabilities {
            load_session: bool_field(capabilities.get("loadSession"))?,
            image: bool_field(prompt.and_then(|p| p.get("image")))?,
            audio: bool_field(prompt.and_then(|p| p.get("audio")))?,
            embedded_context: bool_field(prompt.and_then(|p| p.get("embeddedContext")))?,
        };
        if let Some(methods) = value.get("authMethods") {
            let methods = methods.as_array().ok_or(Fault::Malformed)?;
            if methods.len() > MAX_AUTH_METHODS {
                return Err(Fault::InputLimit);
            }
            let mut ids = Vec::new();
            for method in methods {
                let id = method
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|s| safe_id(s))
                    .ok_or(Fault::Malformed)?;
                // Validate the descriptor without retaining its display text.
                method
                    .get("name")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty() && s.len() <= MAX_CWD)
                    .ok_or(Fault::Malformed)?;
                if ids.contains(&id) {
                    return Err(Fault::Malformed);
                }
                ids.push(id);
                if method.get("type").is_none()
                    || method.get("type").and_then(Value::as_str) == Some("agent")
                {
                    self.auth_methods.push(id.into());
                }
                // Never retain terminal arguments, environment, descriptions
                // or credential-like metadata.
            }
        }
        Ok(())
    }

    fn current_session(&self, params: &Value) -> bool {
        self.session
            .as_deref()
            .is_some_and(|session| params.get("sessionId").and_then(Value::as_str) == Some(session))
    }

    fn call(&mut self, id: Option<Value>, method: &str, params: &Value) -> Result<Receive, Fault> {
        let active = matches!(self.state, State::Running | State::Cancelling);
        if active {
            self.events = self.events.checked_add(1).ok_or(Fault::OutputLimit)?;
            if self.events > MAX_EVENTS {
                return Err(Fault::OutputLimit);
            }
        }
        if let Some(id) = id {
            // Deny all client callbacks. Permission requests get a cancellation
            // response for this session; unknown/other session gets no grant.
            let response = if method == "session/request_permission" {
                if self.current_session(params) {
                    json!({"jsonrpc":"2.0","id":id,
                        "result":{"outcome":{"outcome":"cancelled"}}})
                } else {
                    json!({"jsonrpc":"2.0","id":id,
                        "error":{"code":-32602,"message":"Invalid params"}})
                }
            } else {
                json!({"jsonrpc":"2.0","id":id,
                    "error":{"code":-32601,"message":"Method not found"}})
            };
            return Ok(Receive::Respond(encode(&response)?));
        }
        if method != "session/update" {
            return Ok(Receive::Ignored);
        }
        if !self.current_session(params) {
            return Err(Fault::UnknownSession);
        }
        if !active {
            return Ok(Receive::Ignored);
        }
        let update = params.get("update").ok_or(Fault::Malformed)?;
        let kind = update
            .get("sessionUpdate")
            .and_then(Value::as_str)
            .ok_or(Fault::Malformed)?;
        if kind != "agent_message_chunk" {
            // No tool invocations, thoughts, metadata, commands or resources
            // enter the output stream. Unsupported variants are ignored.
            return Ok(Receive::Ignored);
        }
        let content = update.get("content").ok_or(Fault::Malformed)?;
        match content.get("type").and_then(Value::as_str) {
            Some("text") => {
                let text = content
                    .get("text")
                    .and_then(Value::as_str)
                    .ok_or(Fault::Malformed)?;
                if text.len() > MAX_OUTPUT - self.output.len() {
                    return Err(Fault::OutputLimit);
                }
                self.output.push_str(text);
                Ok(Receive::Updated)
            }
            Some(_) => Ok(Receive::Ignored),
            None => Err(Fault::Malformed),
        }
    }
}
