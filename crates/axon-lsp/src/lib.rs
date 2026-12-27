//! Single-document client for a dedicated native worker. Never call from the render loop.
//! The caller owns trust policy and starts a trusted server with piped stdin/stdout.
#![cfg(not(target_arch = "wasm32"))]
mod position;
pub mod summary;
mod transport;
mod wire;
pub use lsp_types::Uri as LspUri;
use lsp_types::{
    CompletionResponse, Diagnostic, GotoDefinitionResponse, PublishDiagnosticsParams, Uri,
};
pub use position::Encoding;
use serde_json::{json, Value};
use std::{
    io,
    process::Child,
    sync::mpsc::RecvTimeoutError,
    time::{Duration, Instant},
};
pub use summary::{
    parse_completions, parse_definition_for_doc, parse_diagnostics_for_doc, path_to_file_uri,
    sanitize_lsp_text, LspCompletionItem, LspDefinition, LspDiagnostic, LspSeverity,
    MAX_COMPLETION_ITEMS, MAX_DIAGNOSTIC_ITEMS, MAX_LSP_TEXT_BYTES,
};
use transport::Transport;
use wire::invalid;

pub struct Client {
    io: Transport,
    timeout: Duration,
    id: u64,
    encoding: Encoding,
    capabilities: Value,
    doc: Option<Document>,
    diagnostics: Option<Vec<Diagnostic>>,
}

struct Document {
    uri: Uri,
    text: String,
    version: i32,
    revision: u64,
}

impl Client {
    /// Takes ownership of the server. Drop kills and reaps the direct child.
    pub fn attach(child: Child, timeout: Duration, trusted_root: Uri) -> io::Result<Self> {
        Self::attach_cancellable(child, timeout, trusted_root, || false)
    }

    /// Same as [`Self::attach`], allowing initialization to abort promptly when
    /// `cancel()` becomes `true` (e.g. user stops/restarts/exits on a hung server).
    pub fn attach_cancellable(
        child: Child,
        timeout: Duration,
        trusted_root: Uri,
        cancel: impl FnMut() -> bool,
    ) -> io::Result<Self> {
        Self::initialize_cancellable(
            Transport::attach(child)?,
            timeout,
            Some(trusted_root),
            cancel,
        )
    }

    #[cfg(test)]
    fn initialize(io: Transport, timeout: Duration, root: Option<Uri>) -> io::Result<Self> {
        Self::initialize_cancellable(io, timeout, root, || false)
    }

    fn initialize_cancellable(
        io: Transport,
        timeout: Duration,
        root: Option<Uri>,
        cancel: impl FnMut() -> bool,
    ) -> io::Result<Self> {
        let mut client = Self {
            io,
            timeout,
            id: 0,
            encoding: Encoding::Utf16,
            capabilities: Value::Null,
            doc: None,
            diagnostics: None,
        };
        let mut result = client.request(
            "initialize",
            json!({
                "processId":null, "rootUri":root,
                "capabilities":{"general":{"positionEncodings":["utf-8","utf-16","utf-32"]},
                    "textDocument":{"diagnostic":{"relatedDocumentSupport":false},"publishDiagnostics":{"versionSupport":true}}},
                "initializationOptions":{
                    "cargo":{
                        "buildScripts":{"enable":false},
                        "offline":true
                    },
                    "procMacro":{"enable":false},
                    "checkOnSave":false,
                    "diagnostics":{"enable":true}
                }
            }),
            cancel,
        )?;
        let caps = result["capabilities"].take();
        if !caps.is_object() {
            return Err(invalid());
        }
        client.encoding = match caps.get("positionEncoding") {
            None => Encoding::Utf16,
            Some(v) if v == "utf-8" => Encoding::Utf8,
            Some(v) if v == "utf-16" => Encoding::Utf16,
            Some(v) if v == "utf-32" => Encoding::Utf32,
            _ => return Err(invalid()),
        };
        client.capabilities = caps;
        client.notify("initialized", json!({}))?;
        Ok(client)
    }

    fn notify(&self, method: &str, params: Value) -> io::Result<()> {
        self.io
            .send(json!({"jsonrpc":"2.0","method":method,"params":params}))
    }

    fn request(
        &mut self,
        method: &str,
        params: Value,
        mut stale: impl FnMut() -> bool,
    ) -> io::Result<Value> {
        self.id += 1;
        let id = self.id;
        self.io
            .send(json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))?;
        let start = Instant::now();
        loop {
            let remaining = self.timeout.saturating_sub(start.elapsed());
            let cancelled = stale();
            if remaining.is_zero() || cancelled {
                let _ = self.notify("$/cancelRequest", json!({"id":id}));
                return Err(if cancelled {
                    io::ErrorKind::Interrupted
                } else {
                    io::ErrorKind::TimedOut
                }
                .into());
            }
            let mut msg = match self
                .io
                .rx
                .recv_timeout(remaining.min(Duration::from_millis(10)))
            {
                Ok(result) => result?,
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => return Err(io::ErrorKind::BrokenPipe.into()),
            };
            if self.handle(&mut msg)? {
                continue;
            }
            if msg["id"] != id {
                continue;
            }
            if stale() {
                return Err(io::ErrorKind::Interrupted.into());
            }
            if start.elapsed() >= self.timeout {
                return Err(io::ErrorKind::TimedOut.into());
            }
            if msg.get("error").is_some() {
                return Err(io::Error::other("LSP request failed"));
            }
            return msg.get_mut("result").map(Value::take).ok_or_else(invalid);
        }
    }

    fn handle(&mut self, msg: &mut Value) -> io::Result<bool> {
        if let Some(name) = msg.get("method").and_then(Value::as_str) {
            if let Some(server_id) = msg.get("id") {
                self.io.send(json!({"jsonrpc":"2.0","id":server_id,"error":{"code":-32601,"message":"unsupported"}}))?;
            } else if name == "textDocument/publishDiagnostics" {
                self.publish(msg["params"].take())?;
            }
            return Ok(true);
        }
        Ok(false)
    }

    /// Drain at most one inbox worth of notifications. Late responses are discarded.
    pub fn poll(&mut self) -> io::Result<()> {
        use std::sync::mpsc::TryRecvError;
        for _ in 0..transport::CAPACITY {
            match self.io.rx.try_recv() {
                Ok(message) => {
                    self.handle(&mut message?)?;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return Err(io::ErrorKind::BrokenPipe.into()),
            }
        }
        Ok(())
    }

    pub fn encoding(&self) -> Encoding {
        self.encoding
    }

    /// Return the direct child process ID when attached to a live server process.
    pub fn child_pid(&self) -> Option<u32> {
        self.io.child.as_ref().map(Child::id)
    }

    fn publish(&mut self, params: Value) -> io::Result<()> {
        let Some(doc) = &self.doc else { return Ok(()) };
        if params["version"] != doc.version || params["uri"] != doc.uri.as_str() {
            return Ok(());
        }
        let update: PublishDiagnosticsParams =
            serde_json::from_value(params).map_err(|_| invalid())?;
        self.diagnostics = Some(update.diagnostics);
        Ok(())
    }

    /// Only observations from the current revision, collected by poll or a request.
    pub fn diagnostics(&self, revision: u64) -> Option<&[Diagnostic]> {
        self.doc.as_ref().filter(|d| d.revision == revision)?;
        self.diagnostics.as_deref()
    }

    /// Request a complete report without a previous result ID.
    pub fn pull_diagnostics(
        &mut self,
        revision: u64,
        stale: impl FnMut() -> bool,
    ) -> io::Result<()> {
        let provider = &self.capabilities["diagnosticProvider"];
        if !provider.is_object() {
            return Err(io::ErrorKind::Unsupported.into());
        }
        let doc = self
            .doc
            .as_ref()
            .filter(|doc| doc.revision == revision)
            .ok_or_else(invalid)?;
        let mut params = json!({"textDocument":{"uri":doc.uri}});
        if let Some(identifier) = provider["identifier"].as_str() {
            params["identifier"] = json!(identifier);
        }
        let mut result = self.request("textDocument/diagnostic", params, stale)?;
        if result["kind"] != "full" {
            return Err(invalid());
        }
        self.diagnostics =
            Some(serde_json::from_value(result["items"].take()).map_err(|_| invalid())?);
        Ok(())
    }

    pub fn open(&mut self, uri: Uri, text: String, revision: u64) -> io::Result<()> {
        if self.doc.is_some() || text.len() > 1024 * 1024 || text.contains('\r') {
            return Err(invalid());
        }
        let sync = &self.capabilities["textDocumentSync"];
        if !(sync == 1
            || sync == 2
            || (sync["openClose"] == true && (sync["change"] == 1 || sync["change"] == 2)))
        {
            return Err(io::ErrorKind::Unsupported.into());
        }
        self.notify(
            "textDocument/didOpen",
            json!({"textDocument":{"uri":uri,"languageId":"rust","version":1,"text":text}}),
        )?;
        self.doc = Some(Document {
            uri,
            text,
            revision,
            version: 1,
        });
        Ok(())
    }

    pub fn change(&mut self, text: String, revision: u64) -> io::Result<()> {
        let doc = self.doc.as_ref().ok_or_else(invalid)?;
        if revision <= doc.revision || text.len() > 1024 * 1024 || text.contains('\r') {
            return Err(invalid());
        }
        let version = doc.version.checked_add(1).ok_or_else(invalid)?;
        let mut change = json!({"text":text});
        let sync = &self.capabilities["textDocumentSync"];
        if sync == 2 || sync["change"] == 2 {
            let end = self
                .encoding
                .position(&doc.text, doc.text.len())
                .ok_or_else(invalid)?;
            change["range"] = json!({"start":{"line":0,"character":0},"end":end});
        }
        self.notify(
            "textDocument/didChange",
            json!({"textDocument":{"uri":doc.uri,"version":version},"contentChanges":[change]}),
        )?;
        self.doc = Some(Document {
            uri: doc.uri.clone(),
            text,
            version,
            revision,
        });
        self.diagnostics = None;
        Ok(())
    }

    pub fn saved(&self, revision: u64) -> io::Result<()> {
        let doc = self
            .doc
            .as_ref()
            .filter(|d| d.revision == revision)
            .ok_or_else(invalid)?;
        let save = &self.capabilities["textDocumentSync"]["save"];
        if save == true || save.is_object() {
            let mut params = json!({"textDocument":{"uri":doc.uri}});
            if save["includeText"] == true {
                params["text"] = json!(doc.text);
            }
            self.notify("textDocument/didSave", params)?;
        }
        Ok(())
    }

    fn query(
        &mut self,
        feature: &str,
        revision: u64,
        byte: usize,
        stale: impl FnMut() -> bool,
    ) -> io::Result<Value> {
        let provider = &self.capabilities[format!("{feature}Provider")];
        if provider != true && !provider.is_object() {
            return Err(io::ErrorKind::Unsupported.into());
        }
        let doc = self
            .doc
            .as_ref()
            .filter(|d| d.revision == revision)
            .ok_or_else(invalid)?;
        let position = self
            .encoding
            .position(&doc.text, byte)
            .ok_or_else(invalid)?;
        self.request(
            &format!("textDocument/{feature}"),
            json!({"textDocument":{"uri":doc.uri},"position":position}),
            stale,
        )
    }

    pub fn definition(
        &mut self,
        revision: u64,
        byte: usize,
        stale: impl FnMut() -> bool,
    ) -> io::Result<Option<GotoDefinitionResponse>> {
        serde_json::from_value(self.query("definition", revision, byte, stale)?)
            .map_err(|_| invalid())
    }

    pub fn completion(
        &mut self,
        revision: u64,
        byte: usize,
        stale: impl FnMut() -> bool,
    ) -> io::Result<Option<CompletionResponse>> {
        serde_json::from_value(self.query("completion", revision, byte, stale)?)
            .map_err(|_| invalid())
    }

    pub fn shutdown(self) -> io::Result<()> {
        let timeout = self.timeout;
        self.shutdown_within(timeout)
    }

    /// Share a single grace period between the shutdown reply and child exit.
    /// On timeout Transport still kills and waits for this owned child.
    pub fn shutdown_within(mut self, budget: Duration) -> io::Result<()> {
        let start = Instant::now();
        self.timeout = self.timeout.min(budget);
        if let Some(doc) = self.doc.take() {
            self.notify(
                "textDocument/didClose",
                json!({"textDocument":{"uri":doc.uri}}),
            )?;
        }
        self.request("shutdown", Value::Null, || false)?;
        self.notify("exit", Value::Null)?;
        self.io.wait(self.timeout.saturating_sub(start.elapsed()))
    }
}
#[cfg(test)]
mod tests;
