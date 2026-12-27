//! Owner-launched RAM preview. IPv4 loopback only; no remote identity,
//! filesystem route, TLS or proxy. Only trusted terminal owner can export a copy.
use crate::auth::{Grant, LocalAuth, Ticket};
use crate::{
    owner_file::OwnerFile,
    workspace::{CopyError, StagedCopy, WorkspaceRoot},
};
use axon_core::DocumentId;
use axon_core::Revision;
use axon_platform::ContentHash;
use axon_protocol::{Authority, Binding, Lease, TrustedAdapter, MAX_FRAME};
use axum::{
    body::Bytes,
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        State,
    },
    http::{header, HeaderMap, Method, Request, StatusCode, Uri},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::get,
    Router,
};
use hyper::server::conn::http1;
use hyper_util::{
    rt::{TokioIo, TokioTimer},
    service::TowerToHyperService,
};
use std::{
    net::{Ipv4Addr, SocketAddr},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};
use tokio::{
    net::TcpListener,
    sync::watch,
    task::{JoinHandle, JoinSet},
    time::timeout,
};

pub const MAX_PREVIEW_DOCUMENT: usize = 128 << 10;
pub const MAX_WASM: usize = 8 << 20;
const MAX_HTTP: usize = 8;
const HTTP_TIME: Duration = Duration::from_secs(8);
const HEADER_TIME: Duration = Duration::from_secs(3);
const IO_TIME: Duration = Duration::from_secs(3);
const IDLE: Duration = Duration::from_secs(60);
const SESSION: Duration = Duration::from_secs(600);
fn fresh_binding() -> Result<Binding, PreviewError> {
    let mut bytes = [0u8; 8];
    let mut filled = 0;
    for _ in 0..64 {
        match rustix::rand::getrandom(&mut bytes[filled..], rustix::rand::GetRandomFlags::NONBLOCK)
        {
            Ok(0) => return Err(PreviewError::Authority),
            Ok(n) => filled += n,
            Err(rustix::io::Errno::INTR) => continue,
            Err(_) => return Err(PreviewError::Authority),
        }
        if filled == bytes.len() {
            let session = u64::from_le_bytes(bytes);
            if session == 0 {
                return Err(PreviewError::Authority);
            }
            return Ok(Binding {
                session,
                client: 3,
                document: DocumentId(7),
            });
        }
    }
    Err(PreviewError::Authority)
}
const TEXT: &str = "fixture\r\n界🦀";
const PROTOCOL: &str = "axon.v1";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewError {
    Artifact,
    Bind,
    Authority,
    Stopped,
    Ticket,
}
struct Owner(Binding);
impl TrustedAdapter for Owner {
    fn authorized_writer(&self) -> Option<Binding> {
        Some(self.0)
    }
}
struct Shared {
    authority: Mutex<Authority>,
    binding: Binding,
    auth: Mutex<LocalAuth>,
    address: SocketAddr,
    origin: String,
    host: String,
    occupied: AtomicBool,
    stop: watch::Sender<bool>,
}
struct Slot(Arc<Shared>);
impl Drop for Slot {
    fn drop(&mut self) {
        self.0.occupied.store(false, Ordering::Release);
    }
}
struct Writer {
    shared: Arc<Shared>,
    lease: Lease,
    grant: Grant,
}
impl Drop for Writer {
    fn drop(&mut self) {
        if let Ok(mut authority) = self.shared.authority.lock() {
            let _ = authority.disconnect(&self.lease);
        }
    }
}

/// Sole trusted owner handle; dropping it revokes grants and stops accepting.
/// Do not publish or forward this loopback listener over another transport.
pub struct Preview {
    shared: Arc<Shared>,
    task: JoinHandle<()>,
    export: Option<ExportTarget>,
    review: Option<ExportReview>,
}
struct ExportTarget {
    root: Arc<WorkspaceRoot>,
    name: String,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportReview {
    pub revision: Revision,
    pub hash: ContentHash,
    pub byte_count: usize,
    pub name: String,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportError {
    Unavailable,
    NoReview,
    Stale,
    Stopped,
    InvalidText,
    Storage(CopyError),
}

impl Preview {
    pub async fn start(wasm: Vec<u8>) -> Result<Self, PreviewError> {
        Self::start_inner(wasm, TEXT.into(), None).await
    }
    pub async fn start_file(wasm: Vec<u8>, file: OwnerFile) -> Result<Self, PreviewError> {
        Self::start_inner(
            wasm,
            file.text,
            Some(ExportTarget {
                root: file.root,
                name: file.output,
            }),
        )
        .await
    }
    async fn start_inner(
        wasm: Vec<u8>,
        text: String,
        export: Option<ExportTarget>,
    ) -> Result<Self, PreviewError> {
        if wasm.len() > MAX_WASM || !wasm.starts_with(b"\0asm\x01\0\0\0") {
            return Err(PreviewError::Artifact);
        }
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .map_err(|_| PreviewError::Bind)?;
        let address = listener.local_addr().map_err(|_| PreviewError::Bind)?;
        let binding = fresh_binding()?;
        let (stop_tx, receiver) = watch::channel(false);
        let shared = Arc::new(Shared {
            authority: Mutex::new(
                Authority::with_document_limit(binding, text, MAX_PREVIEW_DOCUMENT)
                    .map_err(|_| PreviewError::Authority)?,
            ),
            binding,
            auth: Mutex::new(LocalAuth::default()),
            address,
            origin: format!("http://{address}"),
            host: address.to_string(),
            occupied: AtomicBool::new(false),
            stop: stop_tx,
        });
        let is_file = export.is_some();
        let wasm = Bytes::from(wasm);
        let router = Router::new()
            .route(
                "/",
                get(move || async move {
                    // One server-generated decimal, never peer data, in the
                    // static original document. A new host cannot reuse an
                    // old page's binding or pending frame.
                    (
                        [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
                        include_str!("../../axon-web/remote-preview.html")
                            .replace(
                                "data-session=\"11\"",
                                &format!("data-session=\"{}\"", binding.session),
                            )
                            .replace(
                                "Private synthetic document",
                                if is_file {
                                    "Owner-selected document · export copy only from terminal"
                                } else {
                                    "Private synthetic document"
                                },
                            ),
                    )
                }),
            )
            .route(
                "/remote-preview.mjs",
                get(|| async {
                    (
                        [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
                        include_str!("../../axon-web/remote-preview.mjs"),
                    )
                }),
            )
            .route(
                "/remote.wasm",
                get(move || {
                    let wasm = wasm.clone();
                    async move { ([(header::CONTENT_TYPE, "application/wasm")], wasm) }
                }),
            )
            .route("/fixture", get(upgrade))
            .with_state(shared.clone())
            .layer(middleware::from_fn_with_state(shared.clone(), guard));
        let owned = shared.clone();
        let task = tokio::spawn(async move {
            tokio::select! {
                () = serve(listener, router, receiver) => {},
                () = tokio::time::sleep(SESSION) => {},
            }
            stop(&owned);
        });
        Ok(Self {
            shared,
            task,
            export,
            review: None,
        })
    }
    pub fn address(&self) -> SocketAddr {
        self.shared.address
    }
    /// Explicit local-only owner operation. Replaces prior offer and grant.
    pub fn ticket(&self) -> Result<Ticket, PreviewError> {
        let mut auth = self.shared.auth.lock().map_err(|_| PreviewError::Stopped)?;
        if *self.shared.stop.borrow() {
            return Err(PreviewError::Stopped);
        }
        auth.issue(Duration::from_secs(120), SESSION)
            .map_err(|_| PreviewError::Ticket)
    }
    /// Explicit trusted terminal action; review confirmed server bytes only.
    pub fn review_export(&mut self) -> Result<ExportReview, ExportError> {
        self.review = None;
        let target = self.export.as_ref().ok_or(ExportError::Unavailable)?;
        let authority = self
            .shared
            .authority
            .lock()
            .map_err(|_| ExportError::Stopped)?;
        if *self.shared.stop.borrow() {
            return Err(ExportError::Stopped);
        }
        let (revision, text) = authority.local_snapshot();
        if axon_platform::inspect_utf8(text.as_bytes()).is_err() {
            return Err(ExportError::InvalidText);
        }
        let review = ExportReview {
            revision,
            hash: ContentHash::compute(text.as_bytes()),
            byte_count: text.len(),
            name: target.name.clone(),
        };
        self.review = Some(review.clone());
        Ok(review)
    }

    pub fn cancel_export(&mut self) {
        self.review = None;
    }

    /// One shot. Write anonymous inode outside the authority lock, then
    /// revalidate exact revision/hash under the mutation serialization lock
    /// immediately before the no-clobber atomic link.
    pub async fn confirm_export(&mut self) -> Result<ExportReview, ExportError> {
        let review = self.review.take().ok_or(ExportError::NoReview)?;
        let target = self.export.as_ref().ok_or(ExportError::Unavailable)?;
        let root = target.root.clone();
        let shared = self.shared.clone();
        tokio::task::spawn_blocking(move || {
            let text = {
                let authority = shared.authority.lock().map_err(|_| ExportError::Stopped)?;
                if *shared.stop.borrow() {
                    return Err(ExportError::Stopped);
                }
                let (revision, text) = authority.local_snapshot();
                if revision != review.revision
                    || ContentHash::compute(text.as_bytes()) != review.hash
                {
                    return Err(ExportError::Stale);
                }
                text
            };
            let staged = root
                .stage_copy(text.as_bytes())
                .map_err(ExportError::Storage)?;
            publish_reviewed_copy(&shared, &root, staged, &review)?;
            Ok(review)
        })
        .await
        .map_err(|_| ExportError::Stopped)?
    }
    pub async fn finished(&mut self) {
        let _ = (&mut self.task).await;
    }
}
// Isolate the commit boundary so tests can deterministically mutate the
// authority after the anonymous inode is staged and before publication.
fn publish_reviewed_copy(
    shared: &Shared,
    root: &WorkspaceRoot,
    staged: StagedCopy,
    review: &ExportReview,
) -> Result<(), ExportError> {
    // Same lock order as wire mutation; revocation/stop and edits cannot race
    // the final exact snapshot comparison and publication.
    let auth = shared.auth.lock().map_err(|_| ExportError::Stopped)?;
    let authority = shared.authority.lock().map_err(|_| ExportError::Stopped)?;
    if *shared.stop.borrow() {
        return Err(ExportError::Stopped);
    }
    let (revision, text) = authority.local_snapshot();
    if revision != review.revision || ContentHash::compute(text.as_bytes()) != review.hash {
        return Err(ExportError::Stale);
    }
    root.publish_copy(staged, &review.name)
        .map_err(ExportError::Storage)?;
    drop(authority);
    drop(auth);
    // Already published, no repeat even if directory sync fails.
    root.sync_copy_directory().map_err(ExportError::Storage)
}
fn stop(shared: &Shared) {
    if let Ok(mut gate) = shared.auth.lock() {
        gate.revoke();
        shared.stop.send_replace(true);
    } else {
        shared.stop.send_replace(true);
    }
}
impl Drop for Preview {
    fn drop(&mut self) {
        stop(&self.shared);
        self.task.abort();
    }
}

async fn serve(listener: TcpListener, router: Router, mut stop: watch::Receiver<bool>) {
    let mut tasks = JoinSet::new();
    loop {
        tokio::select! {
            biased;
            _ = stop.changed() => break,
            _ = tasks.join_next(), if !tasks.is_empty() => {},
            result = listener.accept(), if tasks.len() < MAX_HTTP => {
                let Ok((stream, peer)) = result else { break; };
                if !peer.ip().is_loopback() { continue; }
                let service = TowerToHyperService::new(router.clone());
                tasks.spawn(async move {
                    let mut builder = http1::Builder::new();
                    builder.keep_alive(false).max_headers(32).max_buf_size(16*1024)
                        .timer(TokioTimer::new()).header_read_timeout(HEADER_TIME);
                    let _ = timeout(HTTP_TIME, builder.serve_connection(TokioIo::new(stream), service).with_upgrades()).await;
                });
            }
        }
    }
    tasks.abort_all();
}

fn header_is(headers: &HeaderMap, name: header::HeaderName, expected: &str) -> bool {
    let mut values = headers.get_all(name).iter();
    values.next().and_then(|v| v.to_str().ok()) == Some(expected) && values.next().is_none()
}
async fn guard(
    State(shared): State<Arc<Shared>>,
    request: Request<axum::body::Body>,
    next: Next,
) -> Response {
    let headers = request.headers();
    if *shared.stop.borrow()
        || request.method() != Method::GET
        || request.uri().scheme().is_some()
        || request.uri().authority().is_some()
        || request.uri().query().is_some()
        || !header_is(headers, header::HOST, &shared.host)
        || (headers.contains_key(header::ORIGIN)
            && !header_is(headers, header::ORIGIN, &shared.origin))
        || headers.contains_key(header::TRANSFER_ENCODING)
        || (headers.contains_key(header::CONTENT_LENGTH)
            && !header_is(headers, header::CONTENT_LENGTH, "0"))
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    headers.insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        header::HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::REFERRER_POLICY,
        header::HeaderValue::from_static("no-referrer"),
    );
    if let Ok(csp) = header::HeaderValue::from_str(&format!(
        "default-src 'none'; script-src 'self' 'wasm-unsafe-eval'; style-src 'unsafe-inline'; connect-src 'self' ws://{}; frame-ancestors 'none'; form-action 'none'; base-uri 'none'", shared.host)) {
        headers.insert(header::CONTENT_SECURITY_POLICY, csp);
    }
    response
}

async fn upgrade(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    uri: Uri,
    ws: WebSocketUpgrade,
) -> Response {
    if uri.query().is_some()
        || !header_is(&headers, header::ORIGIN, &shared.origin)
        || !header_is(&headers, header::SEC_WEBSOCKET_PROTOCOL, PROTOCOL)
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    if shared
        .occupied
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return StatusCode::CONFLICT.into_response();
    }
    // Hold sole slot across upgrade, preauth, active writer and bounded close.
    let slot = Slot(shared);
    ws.protocols([PROTOCOL])
        .read_buffer_size(4096)
        .write_buffer_size(0)
        .max_write_buffer_size(MAX_FRAME + 4096)
        .max_frame_size(MAX_FRAME)
        .max_message_size(MAX_FRAME)
        .accept_unmasked_frames(false)
        .on_upgrade(move |socket| session(socket, slot))
}

async fn session(mut socket: WebSocket, slot: Slot) {
    let shared = slot.0.clone();
    let mut stop = shared.stop.subscribe();
    if *stop.borrow() {
        return;
    }
    tokio::select! {
        biased;
        _ = stop.changed() => {},
        _ = timeout(SESSION, authenticate_and_dispatch(&mut socket, &shared)) => {},
    }
    let _ = timeout(IO_TIME, socket.send(Message::Close(None))).await;
}
async fn authenticate_and_dispatch(socket: &mut WebSocket, shared: &Arc<Shared>) {
    let Ok(Some(Ok(message))) = timeout(IO_TIME, socket.recv()).await else {
        return;
    };
    let bytes = match &message {
        Message::Text(text) => text.as_str().as_bytes(),
        Message::Binary(bytes) => bytes.as_ref(),
        _ => &[],
    };
    let writer = {
        let Ok(mut auth) = shared.auth.lock() else {
            return;
        };
        if *shared.stop.borrow() {
            return;
        }
        let Ok(grant) = auth.admit(bytes) else {
            return;
        };
        let Ok(mut authority) = shared.authority.lock() else {
            return;
        };
        let Ok(lease) = authority.connect(&Owner(shared.binding)) else {
            return;
        };
        Writer {
            shared: shared.clone(),
            lease,
            grant,
        }
    };
    let mut budget = 16 << 20;
    for _ in 0..8192 {
        let Ok(Some(Ok(message))) = timeout(IDLE, socket.recv()).await else {
            return;
        };
        let bytes = match &message {
            Message::Text(text) => text.as_str().as_bytes(),
            Message::Binary(bytes) => bytes.as_ref(),
            Message::Close(_) => return,
            Message::Ping(_) | Message::Pong(_) => continue,
        };
        if bytes.len() > MAX_FRAME || bytes.len() > budget {
            return;
        }
        budget -= bytes.len();
        let reply = {
            let Ok(auth) = shared.auth.lock() else {
                return;
            };
            if !auth.valid(&writer.grant) {
                return;
            }
            let Ok(mut authority) = shared.authority.lock() else {
                return;
            };
            let Ok(reply) = authority.handle(&writer.lease, bytes) else {
                return;
            };
            reply
        };
        if reply.len() > MAX_FRAME || reply.len() > budget {
            return;
        }
        budget -= reply.len();
        if !matches!(
            timeout(IO_TIME, socket.send(Message::Binary(reply.into()))).await,
            Ok(Ok(()))
        ) {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axon_protocol::{Replica, ReplicaState};
    use futures_util::{SinkExt, StreamExt};
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpStream,
    };
    use tokio_tungstenite::{
        connect_async,
        tungstenite::{client::IntoClientRequest, Message as PeerMessage},
        MaybeTlsStream, WebSocketStream,
    };
    type Peer = WebSocketStream<MaybeTlsStream<TcpStream>>;
    const WASM: &[u8] = b"\0asm\x01\0\0\0";

    async fn raw(preview: &Preview, request: &str) -> String {
        let mut stream = TcpStream::connect(preview.address()).await.unwrap();
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut bytes = Vec::new();
        timeout(Duration::from_secs(6), stream.read_to_end(&mut bytes))
            .await
            .unwrap()
            .unwrap();
        String::from_utf8_lossy(&bytes).into_owned()
    }
    async fn peer(preview: &Preview) -> Peer {
        let mut request = format!("ws://{}/fixture", preview.address())
            .into_client_request()
            .unwrap();
        request
            .headers_mut()
            .insert(header::ORIGIN, preview.shared.origin.parse().unwrap());
        request
            .headers_mut()
            .insert(header::SEC_WEBSOCKET_PROTOCOL, PROTOCOL.parse().unwrap());
        timeout(IO_TIME, connect_async(request))
            .await
            .unwrap()
            .unwrap()
            .0
    }
    async fn vacant(preview: &Preview) {
        timeout(IO_TIME + IO_TIME, async {
            while preview.shared.occupied.load(Ordering::Acquire) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
    }
    async fn exchange(peer: &mut Peer, bytes: Vec<u8>) -> Vec<u8> {
        peer.send(PeerMessage::Binary(bytes.into())).await.unwrap();
        let Some(Ok(PeerMessage::Binary(reply))) = timeout(IO_TIME, peer.next()).await.unwrap()
        else {
            panic!("Missing reply")
        };
        reply.to_vec()
    }
    async fn snapshot(peer: &mut Peer, binding: Binding) -> Replica {
        let mut replica = Replica::new(binding);
        let hello = replica.hello(binding, 4096, 256).unwrap();
        replica.receive(&exchange(peer, hello).await).unwrap();
        while replica.state() == ReplicaState::Snapshot {
            let page = replica.next_page().unwrap();
            replica.receive(&exchange(peer, page).await).unwrap();
        }
        replica
    }
    #[tokio::test]
    async fn owner_preview_http_bounds_and_no_public_routes() {
        assert!(Preview::start(vec![]).await.is_err());
        let preview = Preview::start(WASM.to_vec()).await.unwrap();
        assert_eq!(preview.address().ip(), Ipv4Addr::LOCALHOST);
        let host = preview.address();
        let page = raw(&preview, &format!("GET / HTTP/1.1\r\nHost: {host}\r\n\r\n")).await;
        assert!(page.starts_with("HTTP/1.1 200"));
        assert!(
            page.contains("cache-control: no-store") && page.contains("frame-ancestors 'none'")
        );
        assert!(page.contains("Local owner authorization") && !page.contains(TEXT));
        for request in [
            "GET / HTTP/1.1\r\nHost: attacker.invalid\r\n\r\n".into(),
            format!("GET /?ticket=avoid HTTP/1.1\r\nHost: {host}\r\n\r\n"),
            format!("GET / HTTP/1.1\r\nHost: {host}\r\nOrigin: http://attacker.invalid\r\n\r\n"),
            format!("POST / HTTP/1.1\r\nHost: {host}\r\n\r\n"),
        ] {
            assert!(raw(&preview, &request).await.starts_with("HTTP/1.1 403"));
        }
        assert!(raw(
            &preview,
            &format!("GET /ticket HTTP/1.1\r\nHost: {host}\r\n\r\n")
        )
        .await
        .starts_with("HTTP/1.1 404"));
        // Fill every HTTP slot with incomplete headers. They must expire,
        // letting an ordinary request complete without unbounded task creation.
        let mut slow = Vec::new();
        for _ in 0..MAX_HTTP {
            let mut stream = TcpStream::connect(host).await.unwrap();
            stream.write_all(b"GET / HTTP/1.1\r\nHost: ").await.unwrap();
            slow.push(stream);
        }
        let page = raw(&preview, &format!("GET / HTTP/1.1\r\nHost: {host}\r\n\r\n")).await;
        assert!(page.starts_with("HTTP/1.1 200"));
        drop(slow);
        drop(preview);
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(TcpStream::connect(host).await.is_err());
    }
    #[tokio::test]
    async fn owner_preview_real_ticket_edit_replay_and_fresh_snapshot() {
        let preview = Preview::start(WASM.to_vec()).await.unwrap();
        let ticket = preview.ticket().unwrap();
        let mut bad = peer(&preview).await;
        bad.send(PeerMessage::Text("wrong".into())).await.unwrap();
        assert!(matches!(
            timeout(IO_TIME, bad.next()).await.unwrap(),
            Some(Ok(PeerMessage::Close(_)))
        ));
        drop(bad);
        vacant(&preview).await;
        let mut client = peer(&preview).await;
        client
            .send(PeerMessage::Binary(ticket.as_bytes().to_vec().into()))
            .await
            .unwrap();
        let mut replica = snapshot(&mut client, preview.shared.binding).await;
        assert_eq!(replica.confirmed().unwrap().text(), TEXT);
        replica.set_draft("fixture\r\n中🦀".into()).unwrap();
        let frame = replica.edit(9..12, "中").unwrap();
        replica
            .receive(&exchange(&mut client, frame).await)
            .unwrap();
        assert_eq!(replica.confirmed().unwrap().revision(), 1);
        client.close(None).await.unwrap();
        drop(client);
        vacant(&preview).await;
        let mut bad = peer(&preview).await;
        bad.send(PeerMessage::Binary(ticket.as_bytes().to_vec().into()))
            .await
            .unwrap();
        assert!(matches!(
            timeout(IO_TIME, bad.next()).await.unwrap(),
            Some(Ok(PeerMessage::Close(_)))
        ));
        drop(bad);
        vacant(&preview).await;
        let fresh = preview.ticket().unwrap();
        let mut client = peer(&preview).await;
        client
            .send(PeerMessage::Binary(fresh.as_bytes().to_vec().into()))
            .await
            .unwrap();
        let replica = snapshot(&mut client, preview.shared.binding).await;
        assert_eq!(replica.confirmed().unwrap().text(), "fixture\r\n中🦀");
        assert_eq!(replica.confirmed().unwrap().revision(), 1);
    }
    #[tokio::test]
    async fn runtime_rotation_revokes_old_writer_and_new_authority_has_distinct_binding() {
        let preview = Preview::start(WASM.to_vec()).await.unwrap();
        let other = Preview::start(WASM.to_vec()).await.unwrap();
        assert_ne!(preview.shared.binding.session, other.shared.binding.session);
        let first = preview.ticket().unwrap();
        let mut active = peer(&preview).await;
        active
            .send(PeerMessage::Binary(first.as_bytes().to_vec().into()))
            .await
            .unwrap();
        let mut replica = snapshot(&mut active, preview.shared.binding).await;
        let fresh = preview.ticket().unwrap();
        replica.set_draft("fixture\r\n中🦀".into()).unwrap();
        let edit = replica.edit(9..12, "中").unwrap();
        active.send(PeerMessage::Binary(edit.into())).await.unwrap();
        assert!(matches!(
            timeout(IO_TIME, active.next()).await.unwrap(),
            Some(Ok(PeerMessage::Close(_)))
        ));
        drop(active);
        vacant(&preview).await;
        let mut current = peer(&preview).await;
        current
            .send(PeerMessage::Binary(fresh.as_bytes().to_vec().into()))
            .await
            .unwrap();
        let replica = snapshot(&mut current, preview.shared.binding).await;
        assert_eq!(replica.confirmed().unwrap().revision(), 0);
        assert_eq!(replica.confirmed().unwrap().text(), TEXT);

        let token = other.ticket().unwrap();
        let mut wrong = peer(&other).await;
        wrong
            .send(PeerMessage::Binary(token.as_bytes().to_vec().into()))
            .await
            .unwrap();
        let mut old_replica = Replica::new(preview.shared.binding);
        wrong
            .send(PeerMessage::Binary(
                old_replica
                    .hello(preview.shared.binding, 4096, 256)
                    .unwrap()
                    .into(),
            ))
            .await
            .unwrap();
        assert!(matches!(
            timeout(IO_TIME, wrong.next()).await.unwrap(),
            Some(Ok(PeerMessage::Close(_)))
        ));
    }

    struct FixtureDir(std::path::PathBuf);
    impl FixtureDir {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "axon-owner-copy-{}",
                fresh_binding().unwrap().session
            ));
            std::fs::create_dir(&path).unwrap();
            Self(path)
        }
        fn owner(&self, source: &str, output: &str) -> OwnerFile {
            OwnerFile::open(std::fs::File::open(&self.0).unwrap(), source, output).unwrap()
        }
    }
    impl Drop for FixtureDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    #[tokio::test]
    async fn owner_selected_file_copy_is_revision_bound_and_never_overwrites() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let dir = FixtureDir::new();
        let original = "\u{feff}fixture\r\n界🦀";
        std::fs::write(dir.0.join("source.txt"), original.as_bytes()).unwrap();
        assert!(OwnerFile::open(
            std::fs::File::open(&dir.0).unwrap(),
            "source.txt",
            "source.txt"
        )
        .is_err());
        assert!(OwnerFile::open(
            std::fs::File::open(&dir.0).unwrap(),
            "source.txt",
            "../outside"
        )
        .is_err());
        let mut preview = Preview::start_file(WASM.to_vec(), dir.owner("source.txt", "copy.txt"))
            .await
            .unwrap();
        assert!(matches!(
            preview.confirm_export().await,
            Err(ExportError::NoReview)
        ));
        let initial = preview.review_export().unwrap();
        assert_eq!(initial.hash, ContentHash::compute(original.as_bytes()));
        let ticket = preview.ticket().unwrap();
        let mut client = peer(&preview).await;
        client
            .send(PeerMessage::Binary(ticket.as_bytes().to_vec().into()))
            .await
            .unwrap();
        let mut replica = snapshot(&mut client, preview.shared.binding).await;
        assert_eq!(replica.confirmed().unwrap().text(), original);
        let expected = "\u{feff}fixture\r\n中🦀";
        replica.set_draft(expected.into()).unwrap();
        let frame = replica.edit(12..15, "中").unwrap();
        replica
            .receive(&exchange(&mut client, frame).await)
            .unwrap();
        assert!(matches!(
            preview.confirm_export().await,
            Err(ExportError::Stale)
        ));
        assert!(!dir.0.join("copy.txt").exists());
        let review = preview.review_export().unwrap();
        assert_eq!(review.revision.get(), 1);
        assert_eq!(review.hash, ContentHash::compute(expected.as_bytes()));
        symlink("absent", dir.0.join("copy.txt")).unwrap();
        assert!(matches!(
            preview.confirm_export().await,
            Err(ExportError::Storage(CopyError::Exists))
        ));
        assert!(std::fs::symlink_metadata(dir.0.join("copy.txt"))
            .unwrap()
            .is_symlink());
        std::fs::remove_file(dir.0.join("copy.txt")).unwrap();
        preview.review_export().unwrap();
        assert_eq!(preview.confirm_export().await.unwrap(), review);
        assert_eq!(
            std::fs::read(dir.0.join("copy.txt")).unwrap(),
            expected.as_bytes()
        );
        assert_eq!(
            std::fs::metadata(dir.0.join("copy.txt"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        assert_eq!(
            std::fs::read(dir.0.join("source.txt")).unwrap(),
            original.as_bytes()
        );
        preview.review_export().unwrap();
        assert!(matches!(
            preview.confirm_export().await,
            Err(ExportError::Storage(CopyError::Exists))
        ));
        assert_eq!(
            std::fs::read(dir.0.join("copy.txt")).unwrap(),
            expected.as_bytes()
        );
    }

    #[tokio::test]
    async fn staged_copy_is_discarded_if_authority_changes_before_link() {
        let dir = FixtureDir::new();
        std::fs::write(dir.0.join("source.txt"), TEXT.as_bytes()).unwrap();
        let mut preview = Preview::start_file(WASM.to_vec(), dir.owner("source.txt", "copy.txt"))
            .await
            .unwrap();
        let review = preview.review_export().unwrap();
        let root = preview.export.as_ref().unwrap().root.clone();
        let staged = root.stage_copy(TEXT.as_bytes()).unwrap();
        assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 1);
        let ticket = preview.ticket().unwrap();
        let mut client = peer(&preview).await;
        client
            .send(PeerMessage::Binary(ticket.as_bytes().to_vec().into()))
            .await
            .unwrap();
        let mut replica = snapshot(&mut client, preview.shared.binding).await;
        replica.set_draft("fixture\r\n中🦀".into()).unwrap();
        let edit = replica.edit(9..12, "中").unwrap();
        replica.receive(&exchange(&mut client, edit).await).unwrap();
        assert!(matches!(
            publish_reviewed_copy(&preview.shared, &root, staged, &review),
            Err(ExportError::Stale)
        ));
        assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 1);
        assert_eq!(
            std::fs::read(dir.0.join("source.txt")).unwrap(),
            TEXT.as_bytes()
        );
    }

    #[tokio::test]
    async fn anonymous_copy_is_pinned_to_original_directory_not_replacement() {
        let dir = FixtureDir::new();
        let old = dir.0.join("original");
        let moved = dir.0.join("moved");
        std::fs::create_dir(&old).unwrap();
        let root =
            WorkspaceRoot::from_trusted_directory(std::fs::File::open(&old).unwrap()).unwrap();
        let staged = root.stage_copy(b"synthetic").unwrap();
        std::fs::rename(&old, &moved).unwrap();
        std::fs::create_dir(&old).unwrap();
        let replacement =
            WorkspaceRoot::from_trusted_directory(std::fs::File::open(&old).unwrap()).unwrap();
        let foreign = root.stage_copy(b"wrong target").unwrap();
        assert_eq!(
            replacement.publish_copy(foreign, "copy.txt"),
            Err(CopyError::Publish)
        );
        root.publish_copy(staged, "copy.txt").unwrap();
        root.sync_copy_directory().unwrap();
        assert_eq!(std::fs::read(moved.join("copy.txt")).unwrap(), b"synthetic");
        assert!(!old.join("copy.txt").exists());
    }

    #[tokio::test]
    #[ignore = "requires explicitly built WASM and installed sandboxed Chrome"]
    async fn actual_browser_owner_preview() {
        use std::{
            io::Write,
            path::Path,
            process::{Command, Stdio},
            time::Instant,
        };
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let wasm = std::fs::read(root.join("target/wasm32-unknown-unknown/release/axon_web.wasm"))
            .unwrap();
        let dir = FixtureDir::new();
        std::fs::write(dir.0.join("source.txt"), TEXT.as_bytes()).unwrap();
        let mut preview = Preview::start_file(wasm, dir.owner("source.txt", "copy.txt"))
            .await
            .unwrap();
        let ticket = preview.ticket().unwrap();
        let address = preview.address();
        let result = tokio::task::spawn_blocking(move || {
            let mut runner = Command::new("node")
                .arg("crates/axon-web/remote-browser.mjs")
                .arg(format!("http://{address}"))
                .arg("owner")
                .current_dir(root)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            let mut stdin = runner.stdin.take().unwrap();
            stdin.write_all(ticket.as_bytes()).unwrap();
            stdin.write_all(b"\n").unwrap();
            drop(stdin);
            drop(ticket);
            let deadline = Instant::now() + Duration::from_secs(45);
            loop {
                if runner.try_wait().unwrap().is_some() {
                    break;
                }
                if Instant::now() >= deadline {
                    let _ = runner.kill();
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            runner.wait_with_output().unwrap()
        })
        .await
        .unwrap();
        assert!(result.stdout.len() < 1024 && result.stderr.len() < 1024);
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert!(result
            .stdout
            .starts_with(b"PASS: Chrome owner-auth form and keyboard edit on runtime preview"));
        println!("{}", String::from_utf8_lossy(&result.stdout).trim());
        vacant(&preview).await;
        let ticket = preview.ticket().unwrap();
        let mut client = peer(&preview).await;
        client
            .send(PeerMessage::Binary(ticket.as_bytes().to_vec().into()))
            .await
            .unwrap();
        let replica = snapshot(&mut client, preview.shared.binding).await;
        assert_eq!(replica.confirmed().unwrap().revision(), 1);
        assert_eq!(replica.confirmed().unwrap().text(), "fixture\r\n中🦀");
        println!("PASS: independent native re-read verified owner preview revision 1");
        let review = preview.review_export().unwrap();
        assert_eq!(review.revision.get(), 1);
        preview.confirm_export().await.unwrap();
        assert_eq!(
            std::fs::read(dir.0.join("copy.txt")).unwrap(),
            "fixture\r\n中🦀".as_bytes()
        );
        assert_eq!(
            std::fs::read(dir.0.join("source.txt")).unwrap(),
            TEXT.as_bytes()
        );
        println!("PASS: actual browser edit exported exact confirmed copy, original unchanged");
    }
}
