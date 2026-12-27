//! This entire module is test-only. It deliberately cannot be launched as an
//! application or bind a public address. The original grant is supplied by
//! the test, not by request headers. Linux tests also exercise a real scoped
//! local capability gate; it does not establish human identity.
#[cfg(target_os = "linux")]
use crate::auth::{Grant as AuthGrant, LocalAuth as AuthState, Ticket, TICKET_BYTES};
use axon_core::DocumentId;
#[cfg(not(target_os = "linux"))]
type AuthGrant = ();
#[cfg(not(target_os = "linux"))]
type AuthState = ();
use axon_protocol::{
    Authority, Binding, Fault, Lease, Replica, ReplicaState, TrustedAdapter, MAX_FRAME, MAX_PAGE,
    MIN_FRAME,
};
use axum::{
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        State,
    },
    http::{header, HeaderMap, StatusCode, Uri},
    response::{IntoResponse, Response},
    routing::get,
    Router,
};
use futures_util::{SinkExt, StreamExt};
use std::{
    net::{Ipv4Addr, SocketAddr},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::Notify,
    task::JoinHandle,
    time::timeout,
};
use tokio_tungstenite::{
    connect_async,
    tungstenite::{
        client::IntoClientRequest,
        protocol::{
            frame::{
                coding::{Data, OpCode},
                Frame,
            },
            Message as PeerMessage,
        },
        Error as PeerError,
    },
    MaybeTlsStream, WebSocketStream,
};

const OWNER: Binding = Binding {
    session: 11,
    client: 3,
    document: DocumentId(7),
};
const SUBPROTOCOL: &str = "axon.v1";
const BUFFER: usize = 4096;
const WRITE_CAP: usize = MAX_FRAME + BUFFER;
const CONNECTION_MESSAGES: usize = 256;
const IO_DEADLINE: Duration = Duration::from_secs(3);
const CONNECTION_DEADLINE: Duration = Duration::from_secs(10);
const TEST_DEADLINE: Duration = Duration::from_secs(5);
const TEXT: &str = "fixture\r\n界🦀";

struct FixtureGrant(Option<Binding>);
impl TrustedAdapter for FixtureGrant {
    fn authorized_writer(&self) -> Option<Binding> {
        self.0
    }
}

struct Shared {
    authority: Mutex<Authority>,
    grant: FixtureGrant,
    origin: String,
    host: String,
    idle: Duration,
    closed: Notify,
    auth: Option<Mutex<AuthState>>,
    // Trusted test-only fault injection, never an HTTP or wire option.
    drop_ack_once: std::sync::atomic::AtomicBool,
    dropped_frame: Mutex<Option<Vec<u8>>>,
    observed_exact_retry: std::sync::atomic::AtomicBool,
    // Test-only synthetic one-way application delay; never configurable by peer.
    delay_one_way_ms: std::sync::atomic::AtomicU64,
    #[cfg(target_os = "linux")]
    pending: std::sync::atomic::AtomicBool,
}

fn exact_header(headers: &HeaderMap, name: header::HeaderName, expected: &str) -> bool {
    let all = headers.get_all(name);
    let mut values = all.iter();
    values.next().and_then(|v| v.to_str().ok()) == Some(expected) && values.next().is_none()
}

async fn upgrade(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    uri: Uri,
    ws: WebSocketUpgrade,
) -> Response {
    // Only the trusted fixture configuration supplies a grant. Do not
    // construct one from the peer's Origin, Host, identity or query parameters.
    if shared.grant.authorized_writer().is_none()
        || !exact_header(&headers, header::ORIGIN, &shared.origin)
        || !exact_header(&headers, header::HOST, &shared.host)
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    if uri.query().is_some() || !exact_header(&headers, header::SEC_WEBSOCKET_PROTOCOL, SUBPROTOCOL)
    {
        return StatusCode::BAD_REQUEST.into_response();
    }
    #[cfg(target_os = "linux")]
    if shared.auth.is_some() {
        use std::sync::atomic::Ordering;
        if shared
            .pending
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return StatusCode::CONFLICT.into_response();
        }
        let pending = PendingAuth(shared.clone());
        return limited(ws).on_upgrade(move |socket| authenticate(socket, pending));
    }
    let grant = shared.grant.authorized_writer();
    let lease = {
        let Ok(mut authority) = shared.authority.lock() else {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        };
        match authority.connect(&FixtureGrant(grant)) {
            Ok(lease) => lease,
            Err(Fault::Busy) => return StatusCode::CONFLICT.into_response(),
            Err(_) => return StatusCode::FORBIDDEN.into_response(),
        }
    };
    // Limits are installed before the WebSocket layer accepts any frames.
    // Negotiated smaller limits are enforced again by Authority before JSON
    // decoding; WebSocket reassembly itself remains globally capped by MAX_FRAME.
    limited(ws).on_upgrade(move |socket| connection(socket, shared, lease, None))
}

fn limited(ws: WebSocketUpgrade) -> WebSocketUpgrade {
    ws.protocols([SUBPROTOCOL])
        .read_buffer_size(BUFFER)
        .write_buffer_size(0)
        .max_write_buffer_size(WRITE_CAP)
        .max_frame_size(MAX_FRAME)
        .max_message_size(MAX_FRAME)
        .accept_unmasked_frames(false)
}

#[cfg(target_os = "linux")]
struct PendingAuth(Arc<Shared>);
#[cfg(target_os = "linux")]
impl Drop for PendingAuth {
    fn drop(&mut self) {
        self.0
            .pending
            .store(false, std::sync::atomic::Ordering::Release);
    }
}

#[cfg(target_os = "linux")]
async fn authenticate(mut socket: WebSocket, pending: PendingAuth) {
    let shared = pending.0.clone();
    // Browser-compatible: first complete application message only. No ticket
    // in URL, HTTP header, negotiated subprotocol or reflected response.
    let authorized = match timeout(IO_DEADLINE, socket.recv()).await {
        Ok(Some(Ok(message))) => {
            let bytes = match &message {
                Message::Binary(bytes) => bytes.as_ref(),
                Message::Text(text) => text.as_str().as_bytes(),
                _ => &[],
            };
            // Admit malformed attempts too (bounded guess budget). The WS
            // layer enforces the global frame/reassembly cap before this.
            let bounded = if bytes.len() == TICKET_BYTES {
                bytes
            } else {
                &[]
            };
            shared.auth.as_ref().and_then(|gate| {
                let mut gate = gate.lock().ok()?;
                let grant = gate.admit(bounded).ok()?;
                // Same locking order as dispatch. No wire-provided binding.
                let lease = shared.authority.lock().ok()?.connect(&shared.grant).ok()?;
                Some((grant, lease))
            })
        }
        _ => None,
    };
    if let Some((grant, lease)) = authorized {
        drop(pending);
        connection(socket, shared, lease, Some(grant)).await;
    } else {
        // Keep the sole unauthenticated slot until the bounded close finishes.
        let _ = timeout(IO_DEADLINE, socket.send(Message::Close(None))).await;
        drop(pending);
    }
}

async fn connection(
    mut socket: WebSocket,
    shared: Arc<Shared>,
    lease: Lease,
    grant: Option<AuthGrant>,
) {
    let _ = timeout(
        CONNECTION_DEADLINE,
        dispatch(&mut socket, &shared, &lease, grant.as_ref()),
    )
    .await;
    // No error payload or secret information is reflected to the peer.
    let _ = timeout(IO_DEADLINE, socket.send(Message::Close(None))).await;
    if let Ok(mut authority) = shared.authority.lock() {
        let _ = authority.disconnect(&lease);
    }
    shared.closed.notify_one();
}

fn handle_frame(
    shared: &Shared,
    lease: &Lease,
    bytes: &[u8],
    grant: Option<&AuthGrant>,
) -> Option<Vec<u8>> {
    #[cfg(target_os = "linux")]
    let _authorization = match (&shared.auth, grant) {
        (Some(auth), Some(grant)) => {
            let auth = auth.lock().ok()?;
            if !auth.valid(grant) {
                return None;
            }
            Some(auth)
        }
        (None, None) => None,
        _ => return None,
    };
    #[cfg(not(target_os = "linux"))]
    if shared.auth.is_some() || grant.is_some() {
        return None;
    }
    // Hold auth lock through authority mutation; issue/revoke cannot race
    // a validated operation. Neither lock is held across async network I/O.
    shared.authority.lock().ok()?.handle(lease, bytes).ok()
}

async fn dispatch(
    socket: &mut WebSocket,
    shared: &Shared,
    lease: &Lease,
    grant: Option<&AuthGrant>,
) {
    // One complete message dispatches at a time. No unbounded application
    // queue and no concurrent authority calls. The test fixture is tiny;
    // production needs an isolated worker for large synchronous snapshots.
    for _ in 0..CONNECTION_MESSAGES {
        let Ok(Some(Ok(message))) = timeout(shared.idle, socket.recv()).await else {
            return;
        };
        let bytes = match &message {
            Message::Binary(bytes) => bytes.as_ref(),
            Message::Text(text) => text.as_str().as_bytes(),
            Message::Close(_) => return,
            Message::Ping(_) | Message::Pong(_) => continue,
        };
        if bytes.len() > MAX_FRAME {
            return;
        }
        let one_way = shared
            .delay_one_way_ms
            .load(std::sync::atomic::Ordering::Acquire);
        if one_way != 0 {
            tokio::time::sleep(Duration::from_millis(one_way)).await;
        }
        let Some(reply) = handle_frame(shared, lease, bytes, grant) else {
            return;
        };
        // Lose one ACK only AFTER Authority committed the actual edit.
        if matches!(
            axon_protocol::Reply::decode(&reply, MAX_FRAME).map(|r| r.body),
            Ok(axon_protocol::Outcome::Ack { .. })
        ) {
            if shared
                .drop_ack_once
                .swap(false, std::sync::atomic::Ordering::AcqRel)
            {
                *shared.dropped_frame.lock().unwrap() = Some(bytes.to_vec());
                return;
            }
            // Bounded synthetic test evidence: independently compare the
            // exact serialized original and replay delivered to Authority.
            if shared.dropped_frame.lock().unwrap().as_deref() == Some(bytes) {
                shared
                    .observed_exact_retry
                    .store(true, std::sync::atomic::Ordering::Release);
            }
        }
        if one_way != 0 {
            tokio::time::sleep(Duration::from_millis(one_way)).await;
        }
        if reply.len() > MAX_FRAME
            || !matches!(
                timeout(IO_DEADLINE, socket.send(Message::Binary(reply.into()))).await,
                Ok(Ok(()))
            )
        {
            return;
        }
    }
}

type Peer = WebSocketStream<MaybeTlsStream<TcpStream>>;

struct Fixture {
    address: SocketAddr,
    shared: Arc<Shared>,
    task: JoinHandle<()>,
}

impl Fixture {
    async fn start(grant: Option<Binding>, idle: Duration, text: &str) -> Self {
        Self::start_inner(grant, idle, text, None, None).await
    }

    #[cfg(target_os = "linux")]
    async fn authenticated(grant_life: Duration) -> (Self, Ticket) {
        let mut auth = AuthState::default();
        let ticket = auth.issue(IO_DEADLINE, grant_life).unwrap();
        (
            Self::start_inner(Some(OWNER), IO_DEADLINE, TEXT, Some(auth), None).await,
            ticket,
        )
    }

    async fn start_inner(
        grant: Option<Binding>,
        idle: Duration,
        text: &str,
        auth: Option<AuthState>,
        wasm: Option<Arc<Vec<u8>>>,
    ) -> Self {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let address = listener.local_addr().unwrap();
        assert!(address.ip().is_loopback());
        let shared = Arc::new(Shared {
            authority: Mutex::new(Authority::new(OWNER, text.into()).unwrap()),
            grant: FixtureGrant(grant),
            origin: format!("http://{address}"),
            host: address.to_string(),
            idle,
            closed: Notify::new(),
            auth: auth.map(Mutex::new),
            drop_ack_once: std::sync::atomic::AtomicBool::new(false),
            dropped_frame: Mutex::new(None),
            observed_exact_retry: std::sync::atomic::AtomicBool::new(false),
            delay_one_way_ms: std::sync::atomic::AtomicU64::new(0),
            #[cfg(target_os = "linux")]
            pending: std::sync::atomic::AtomicBool::new(false),
        });
        let mut app = Router::new().route("/fixture", get(upgrade));
        // Browser-only synthetic fixture. Static source and a trusted built
        // WASM artifact, never a ticket or workspace bytes in HTML/HTTP.
        if let Some(wasm) = wasm {
            app = app
                .route(
                    "/",
                    get(|| async {
                        (
                            [
                                (header::CACHE_CONTROL, "no-store"),
                                (header::CONTENT_TYPE, "text/html; charset=utf-8"),
                            ],
                            include_str!("../../axon-web/remote-preview.html"),
                        )
                    }),
                )
                .route(
                    "/remote-preview.mjs",
                    get(|| async {
                        (
                            [
                                (header::CACHE_CONTROL, "no-store"),
                                (header::CONTENT_TYPE, "text/javascript; charset=utf-8"),
                            ],
                            include_str!("../../axon-web/remote-preview.mjs"),
                        )
                    }),
                )
                .route(
                    "/remote.wasm",
                    get(move || {
                        let wasm = wasm.clone();
                        async move {
                            (
                                [
                                    (header::CACHE_CONTROL, "no-store"),
                                    (header::CONTENT_TYPE, "application/wasm"),
                                ],
                                wasm.as_ref().clone(),
                            )
                        }
                    }),
                );
        }
        let app = app.with_state(shared.clone());
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        Self {
            address,
            shared,
            task,
        }
    }

    fn request(&self) -> tokio_tungstenite::tungstenite::handshake::client::Request {
        let mut request = format!("ws://{}/fixture", self.address)
            .into_client_request()
            .unwrap();
        request
            .headers_mut()
            .insert(header::ORIGIN, self.shared.origin.parse().unwrap());
        request
            .headers_mut()
            .insert(header::SEC_WEBSOCKET_PROTOCOL, SUBPROTOCOL.parse().unwrap());
        request
    }

    async fn peer(&self) -> Peer {
        let (socket, reply) = timeout(TEST_DEADLINE, connect_async(self.request()))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(reply.headers()[header::SEC_WEBSOCKET_PROTOCOL], SUBPROTOCOL);
        socket
    }

    async fn denied(
        &self,
        request: tokio_tungstenite::tungstenite::handshake::client::Request,
        status: StatusCode,
    ) {
        let result = timeout(TEST_DEADLINE, connect_async(request))
            .await
            .unwrap();
        let Err(PeerError::Http(response)) = result else {
            panic!("expected HTTP upgrade denial");
        };
        assert_eq!(response.status(), status);
        assert!(response.body().as_ref().is_none_or(|body| body.is_empty()));
    }

    async fn shutdown(mut self) {
        self.task.abort();
        let _ = (&mut self.task).await;
        // Verify the ephemeral listener really stopped (not just task state).
        assert!(TcpStream::connect(self.address).await.is_err());
    }

    async fn wait_closed(&self) {
        timeout(TEST_DEADLINE, self.shared.closed.notified())
            .await
            .unwrap();
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn receive(peer: &mut Peer) -> Vec<u8> {
    let result = timeout(TEST_DEADLINE, peer.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let PeerMessage::Binary(bytes) = result else {
        panic!("not a protocol reply");
    };
    assert!(bytes.len() <= MAX_FRAME);
    bytes.to_vec()
}

async fn exchange(peer: &mut Peer, bytes: Vec<u8>) -> Vec<u8> {
    timeout(TEST_DEADLINE, peer.send(PeerMessage::Binary(bytes.into())))
        .await
        .unwrap()
        .unwrap();
    receive(peer).await
}

async fn read_snapshot(replica: &mut Replica, peer: &mut Peer, frame: usize, page: usize) {
    let hello = replica.hello(OWNER, frame, page).unwrap();
    let reply = exchange(peer, hello).await;
    assert!(reply.len() <= frame);
    replica.receive(&reply).unwrap();
    while replica.state() == ReplicaState::Snapshot {
        let request = replica.next_page().unwrap();
        let response = exchange(peer, request).await;
        assert!(response.len() <= frame);
        replica.receive(&response).unwrap();
    }
}

async fn close(fixture: &Fixture, mut socket: Peer) {
    let _ = timeout(TEST_DEADLINE, socket.close(None)).await;
    drop(socket);
    fixture.wait_closed().await;
}

async fn assert_closed_without_data(fixture: &Fixture, mut socket: Peer) {
    let result = timeout(TEST_DEADLINE, socket.next()).await.unwrap();
    assert!(!matches!(
        result,
        Some(Ok(PeerMessage::Binary(_) | PeerMessage::Text(_)))
    ));
    drop(socket);
    fixture.wait_closed().await;
}

// Full response is not passed into Replica, modelling a lost delivery even
// when the server committed and sent an ACK.
#[tokio::test]
async fn actual_loopback_reconnect_replays_exact_edit_and_preserves_later_draft() {
    let fixture = Fixture::start(Some(OWNER), IO_DEADLINE, TEXT).await;
    let mut peer = fixture.peer().await;
    let mut replica = Replica::new(OWNER);
    read_snapshot(&mut replica, &mut peer, MIN_FRAME, 4).await;
    assert_eq!(replica.confirmed().unwrap().text(), TEXT);
    replica.set_draft(format!("{TEXT}!")).unwrap();
    let original = replica.edit(TEXT.len()..TEXT.len(), "!").unwrap();
    let _lost_ack = exchange(&mut peer, original.clone()).await;
    replica.set_draft(format!("{TEXT}!more")).unwrap();
    replica.disconnect();
    close(&fixture, peer).await;

    let mut peer = fixture.peer().await;
    read_snapshot(&mut replica, &mut peer, MIN_FRAME, 4).await;
    assert_eq!(replica.state(), ReplicaState::RetryAvailable);
    assert_eq!(replica.confirmed().unwrap().revision(), 1);
    let retry = replica.retry().unwrap();
    assert_eq!(retry, original);
    replica.receive(&exchange(&mut peer, retry).await).unwrap();
    assert_eq!(replica.confirmed().unwrap().text(), format!("{TEXT}!"));
    assert_eq!(replica.confirmed().unwrap().revision(), 1);
    assert_eq!(replica.draft(), format!("{TEXT}!more"));
    close(&fixture, peer).await;
}

#[tokio::test]
async fn upgrade_denials_precede_any_document_transfer() {
    let denied = Fixture::start(None, IO_DEADLINE, TEXT).await;
    denied.denied(denied.request(), StatusCode::FORBIDDEN).await;
    let incorrect = Fixture::start(
        Some(Binding {
            client: 99,
            ..OWNER
        }),
        IO_DEADLINE,
        TEXT,
    )
    .await;
    incorrect
        .denied(incorrect.request(), StatusCode::FORBIDDEN)
        .await;
    let fixture = Fixture::start(Some(OWNER), IO_DEADLINE, TEXT).await;
    let mut wrong = fixture.request();
    wrong
        .headers_mut()
        .insert(header::ORIGIN, "http://invalid.example".parse().unwrap());
    fixture.denied(wrong, StatusCode::FORBIDDEN).await;
    let mut missing = fixture.request();
    missing.headers_mut().remove(header::ORIGIN);
    fixture.denied(missing, StatusCode::FORBIDDEN).await;
    let mut duplicate = fixture.request();
    duplicate
        .headers_mut()
        .append(header::ORIGIN, fixture.shared.origin.parse().unwrap());
    fixture.denied(duplicate, StatusCode::FORBIDDEN).await;
    let mut host = fixture.request();
    host.headers_mut()
        .insert(header::HOST, "invalid.example".parse().unwrap());
    fixture.denied(host, StatusCode::FORBIDDEN).await;
    let mut protocol = fixture.request();
    protocol
        .headers_mut()
        .insert(header::SEC_WEBSOCKET_PROTOCOL, "wrong".parse().unwrap());
    fixture.denied(protocol, StatusCode::BAD_REQUEST).await;
    let socket = fixture.peer().await;
    fixture
        .denied(fixture.request(), StatusCode::CONFLICT)
        .await;
    close(&fixture, socket).await;
    let next = fixture.peer().await;
    close(&fixture, next).await;
}

#[tokio::test]
async fn library_reassembles_fragmented_binary_message_before_dispatch() {
    let fixture = Fixture::start(Some(OWNER), IO_DEADLINE, TEXT).await;
    let mut peer = fixture.peer().await;
    let mut replica = Replica::new(OWNER);
    let bytes = replica.hello(OWNER, MAX_FRAME, MAX_PAGE).unwrap();
    let split = bytes.len() / 2;
    peer.send(PeerMessage::Frame(Frame::message(
        bytes[..split].to_vec(),
        OpCode::Data(Data::Binary),
        false,
    )))
    .await
    .unwrap();
    // Neither a partial protocol reply nor an edit is emitted.
    assert!(timeout(Duration::from_millis(100), peer.next())
        .await
        .is_err());
    peer.send(PeerMessage::Frame(Frame::message(
        bytes[split..].to_vec(),
        OpCode::Data(Data::Continue),
        true,
    )))
    .await
    .unwrap();
    replica.receive(&receive(&mut peer).await).unwrap();
    assert_eq!(replica.state(), ReplicaState::Snapshot);
    while replica.state() == ReplicaState::Snapshot {
        let request = replica.next_page().unwrap();
        replica
            .receive(&exchange(&mut peer, request).await)
            .unwrap();
    }
    assert_eq!(replica.confirmed().unwrap().text(), TEXT);
    close(&fixture, peer).await;
}

#[tokio::test]
async fn malformed_foreign_and_negotiated_limit_close_without_reply() {
    for bad in [vec![0xff], b"{".to_vec(), vec![b' ';MIN_FRAME+1],
        br#"{"v":1,"session":"99","doc":"7","id":"99","body":{"snapshot":{"baseRev":"0","offset":0}}}"#.to_vec()] {
        let fixture=Fixture::start(Some(OWNER), IO_DEADLINE,TEXT).await;
        let mut peer=fixture.peer().await;
        let mut replica=Replica::new(OWNER);
        read_snapshot(&mut replica,&mut peer,MIN_FRAME,4).await;
        peer.send(PeerMessage::Binary(bad.into())).await.unwrap();
        assert_closed_without_data(&fixture,peer).await;
        let mut next=fixture.peer().await;
        let mut replica=Replica::new(OWNER);
        read_snapshot(&mut replica,&mut next,MIN_FRAME,4).await;
        assert_eq!(replica.confirmed().unwrap().text(),TEXT);
        assert_eq!(replica.confirmed().unwrap().revision(),0);
        close(&fixture,next).await;
    }
}

#[tokio::test]
async fn oversized_fragmented_message_is_rejected_at_global_reassembly_limit() {
    let fixture = Fixture::start(Some(OWNER), IO_DEADLINE, TEXT).await;
    let mut peer = fixture.peer().await;
    peer.send(PeerMessage::Frame(Frame::message(
        vec![b'a'; MAX_FRAME / 2],
        OpCode::Data(Data::Binary),
        false,
    )))
    .await
    .unwrap();
    peer.send(PeerMessage::Frame(Frame::message(
        vec![b'a'; MAX_FRAME / 2 + 1],
        OpCode::Data(Data::Continue),
        true,
    )))
    .await
    .unwrap();
    assert_closed_without_data(&fixture, peer).await;
    let mut peer = fixture.peer().await;
    let mut replica = Replica::new(OWNER);
    read_snapshot(&mut replica, &mut peer, MIN_FRAME, 4).await;
    assert_eq!(replica.confirmed().unwrap().text(), TEXT);
    close(&fixture, peer).await;
}

#[tokio::test]
async fn idle_deadline_releases_writer_and_no_socket_is_left_running() {
    let fixture = Fixture::start(Some(OWNER), Duration::from_millis(200), TEXT).await;
    let peer = fixture.peer().await;
    assert_closed_without_data(&fixture, peer).await;
    let socket = fixture.peer().await;
    close(&fixture, socket).await;
    fixture.shutdown().await;
}

#[tokio::test]
async fn single_oversize_frame_and_worst_case_escaped_reply_bounds() {
    let text = "\0".repeat(300);
    let fixture = Fixture::start(Some(OWNER), IO_DEADLINE, &text).await;
    let mut peer = fixture.peer().await;
    let _ = peer
        .send(PeerMessage::Binary(vec![b'a'; MAX_FRAME + 1].into()))
        .await;
    assert_closed_without_data(&fixture, peer).await;
    let mut peer = fixture.peer().await;
    let mut replica = Replica::new(OWNER);
    read_snapshot(&mut replica, &mut peer, MIN_FRAME, MAX_PAGE).await;
    assert_eq!(replica.confirmed().unwrap().text(), text);
    assert_eq!(replica.confirmed().unwrap().revision(), 0);
    close(&fixture, peer).await;
    fixture.shutdown().await;
}

#[tokio::test]
async fn connection_message_budget_closes_after_bounded_dispatch() {
    let fixture = Fixture::start(Some(OWNER), IO_DEADLINE, TEXT).await;
    let mut peer = fixture.peer().await;
    let mut replica = Replica::new(OWNER);
    let hello = replica.hello(OWNER, MAX_FRAME, MAX_PAGE).unwrap();
    replica.receive(&exchange(&mut peer, hello).await).unwrap();
    let request = replica.next_page().unwrap();
    // Snapshot is read-only; the fixture repeats identical requests to
    // demonstrate a bounded number of actual dispatches, not unbounded queues.
    for _ in 1..CONNECTION_MESSAGES {
        let reply = exchange(&mut peer, request.clone()).await;
        assert!(axon_protocol::Reply::decode(&reply, MAX_FRAME).is_ok());
    }
    assert_closed_without_data(&fixture, peer).await;
    fixture.shutdown().await;
}

#[cfg(target_os = "linux")]
async fn send_ticket(peer: &mut Peer, bytes: &[u8]) {
    // Browser uses a text frame; exact ASCII ticket has no URI/header/cookie.
    let text = std::str::from_utf8(bytes).unwrap().to_owned();
    timeout(TEST_DEADLINE, peer.send(PeerMessage::Text(text.into())))
        .await
        .unwrap()
        .unwrap();
}

#[cfg(target_os = "linux")]
async fn auth_closed(mut peer: Peer) {
    let received = timeout(TEST_DEADLINE, peer.next()).await.unwrap();
    assert!(!matches!(
        received,
        Some(Ok(PeerMessage::Binary(_) | PeerMessage::Text(_)))
    ));
    drop(peer);
}

#[cfg(target_os = "linux")]
async fn await_auth_slot(fixture: &Fixture) {
    timeout(TEST_DEADLINE, async {
        while fixture
            .shared
            .pending
            .load(std::sync::atomic::Ordering::Acquire)
        {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn actual_one_use_ticket_authentication_and_revocation_fence() {
    let (fixture, ticket) = Fixture::authenticated(Duration::from_secs(10)).await;
    // Foreign origin denied before upgrade/attempt. Origin alone does not
    // authenticate: a raw protocol hello as the first message gets no data.
    let mut foreign = fixture.request();
    foreign
        .headers_mut()
        .insert(header::ORIGIN, "http://other.invalid".parse().unwrap());
    fixture.denied(foreign, StatusCode::FORBIDDEN).await;
    let mut via_query = fixture.request();
    *via_query.uri_mut() = format!("ws://{}/fixture?invalid=1", fixture.address)
        .parse()
        .unwrap();
    fixture.denied(via_query, StatusCode::BAD_REQUEST).await;
    let mut unauth = fixture.peer().await;
    let mut wrong_replica = Replica::new(OWNER);
    unauth
        .send(PeerMessage::Binary(
            wrong_replica.hello(OWNER, MIN_FRAME, 4).unwrap().into(),
        ))
        .await
        .unwrap();
    auth_closed(unauth).await;
    await_auth_slot(&fixture).await;

    let mut peer = fixture.peer().await;
    send_ticket(&mut peer, ticket.as_bytes()).await;
    let mut replica = Replica::new(OWNER);
    read_snapshot(&mut replica, &mut peer, MIN_FRAME, 4).await;
    assert_eq!(replica.confirmed().unwrap().text(), TEXT);

    // A ticket cannot create another writer; it was consumed on admission.
    let mut replay = fixture.peer().await;
    send_ticket(&mut replay, ticket.as_bytes()).await;
    auth_closed(replay).await;
    await_auth_slot(&fixture).await;

    // A trusted local replacement ticket revokes the currently held grant.
    // Mutation after revocation must not reach Authority. Old socket closes.
    let fresh = fixture
        .shared
        .auth
        .as_ref()
        .unwrap()
        .lock()
        .unwrap()
        .issue(IO_DEADLINE, Duration::from_secs(10))
        .unwrap();
    replica.set_draft(format!("{TEXT}!")).unwrap();
    let edit = replica.edit(TEXT.len()..TEXT.len(), "!").unwrap();
    peer.send(PeerMessage::Binary(edit.into())).await.unwrap();
    assert_closed_without_data(&fixture, peer).await;

    let mut peer = fixture.peer().await;
    send_ticket(&mut peer, fresh.as_bytes()).await;
    let mut replica = Replica::new(OWNER);
    read_snapshot(&mut replica, &mut peer, MIN_FRAME, 4).await;
    assert_eq!(replica.confirmed().unwrap().text(), TEXT);
    assert_eq!(replica.confirmed().unwrap().revision(), 0);
    replica.set_draft(format!("{TEXT}界")).unwrap();
    let edit = replica.edit(TEXT.len()..TEXT.len(), "界").unwrap();
    replica.receive(&exchange(&mut peer, edit).await).unwrap();
    assert_eq!(replica.confirmed().unwrap().text(), format!("{TEXT}界"));
    close(&fixture, peer).await;
    fixture.shutdown().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn actual_preauth_slot_and_active_expiry() {
    let (fixture, ticket) = Fixture::authenticated(Duration::from_millis(750)).await;
    let pending = fixture.peer().await;
    // Before auth there is only one waiting connection and a bounded
    // deadline. No protocol lease acquired or document read.
    fixture
        .denied(fixture.request(), StatusCode::CONFLICT)
        .await;
    auth_closed(pending).await; // actual read deadline, no credential sent
    await_auth_slot(&fixture).await;
    // The initial short-lived ticket may also have expired while waiting.
    // A fresh local owner action is necessary; no automatic refresh.
    drop(ticket);
    let ticket = fixture
        .shared
        .auth
        .as_ref()
        .unwrap()
        .lock()
        .unwrap()
        .issue(IO_DEADLINE, Duration::from_millis(750))
        .unwrap();
    let mut peer = fixture.peer().await;
    send_ticket(&mut peer, ticket.as_bytes()).await;
    let mut replica = Replica::new(OWNER);
    read_snapshot(&mut replica, &mut peer, MIN_FRAME, 4).await;
    tokio::time::sleep(Duration::from_millis(850)).await;
    replica.set_draft(format!("{TEXT}!")).unwrap();
    peer.send(PeerMessage::Binary(
        replica.edit(TEXT.len()..TEXT.len(), "!").unwrap().into(),
    ))
    .await
    .unwrap();
    assert_closed_without_data(&fixture, peer).await;

    let ticket = fixture
        .shared
        .auth
        .as_ref()
        .unwrap()
        .lock()
        .unwrap()
        .issue(IO_DEADLINE, Duration::from_secs(10))
        .unwrap();
    let mut peer = fixture.peer().await;
    send_ticket(&mut peer, ticket.as_bytes()).await;
    let mut replica = Replica::new(OWNER);
    read_snapshot(&mut replica, &mut peer, MIN_FRAME, 4).await;
    assert_eq!(replica.confirmed().unwrap().text(), TEXT);
    assert_eq!(replica.confirmed().unwrap().revision(), 0);
    close(&fixture, peer).await;
    fixture.shutdown().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn actual_lost_ack_reconnect_keeps_draft_and_replays_identical_bytes() {
    let (fixture, ticket) = Fixture::authenticated(Duration::from_secs(10)).await;
    fixture
        .shared
        .drop_ack_once
        .store(true, std::sync::atomic::Ordering::Release);
    let mut peer = fixture.peer().await;
    send_ticket(&mut peer, ticket.as_bytes()).await;
    let mut replica = Replica::new(OWNER);
    read_snapshot(&mut replica, &mut peer, MIN_FRAME, 4).await;
    let draft = "fixture\r\n中🦀";
    replica.set_draft(draft.into()).unwrap();
    let sent = replica.edit(9..12, "中").unwrap();
    peer.send(PeerMessage::Binary(sent.clone().into()))
        .await
        .unwrap();
    assert_closed_without_data(&fixture, peer).await;
    assert!(!fixture
        .shared
        .drop_ack_once
        .load(std::sync::atomic::Ordering::Acquire));
    replica.disconnect();
    assert!(replica.dirty());
    assert_eq!(replica.confirmed().unwrap().revision(), 0);
    assert_eq!(replica.draft(), draft);

    let ticket = fixture
        .shared
        .auth
        .as_ref()
        .unwrap()
        .lock()
        .unwrap()
        .issue(IO_DEADLINE, Duration::from_secs(10))
        .unwrap();
    let mut peer = fixture.peer().await;
    send_ticket(&mut peer, ticket.as_bytes()).await;
    read_snapshot(&mut replica, &mut peer, MIN_FRAME, 4).await;
    assert_eq!(replica.state(), ReplicaState::RetryAvailable);
    assert_eq!(replica.confirmed().unwrap().revision(), 1);
    assert_eq!(replica.draft(), draft);
    assert_eq!(replica.retry().unwrap(), sent);
    replica.receive(&exchange(&mut peer, sent).await).unwrap();
    assert_eq!(replica.confirmed().unwrap().revision(), 1);
    assert_eq!(replica.confirmed().unwrap().text(), draft);
    assert!(!replica.dirty());
    assert!(fixture
        .shared
        .observed_exact_retry
        .load(std::sync::atomic::Ordering::Acquire));
    close(&fixture, peer).await;
    fixture.shutdown().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn actual_authenticated_500_edits_with_five_lost_acks() {
    run_remote_edit_stress(false).await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore = "opt-in: 500 edits with synthetic bidirectional application delays"]
async fn remote_profile_500_edits() {
    run_remote_edit_stress(true).await;
}

#[cfg(target_os = "linux")]
async fn authenticated_stress_reconnect(fixture: &Fixture, replica: &mut Replica) -> Peer {
    await_auth_slot(fixture).await;
    let fresh = fixture
        .shared
        .auth
        .as_ref()
        .unwrap()
        .lock()
        .unwrap()
        .issue(IO_DEADLINE, Duration::from_secs(10))
        .unwrap();
    let mut peer = fixture.peer().await;
    send_ticket(&mut peer, fresh.as_bytes()).await;
    drop(fresh);
    read_snapshot(replica, &mut peer, MIN_FRAME, 64).await;
    peer
}

#[cfg(target_os = "linux")]
async fn run_remote_edit_stress(profiled: bool) {
    use std::sync::atomic::Ordering;
    use std::time::Instant;

    const EDITS: usize = 500;
    const LOSS_COUNT: usize = 5;
    const RTT_MS: [u64; 3] = [40, 100, 200];
    let (fixture, ticket) = Fixture::authenticated(Duration::from_secs(10)).await;
    let mut group = 0;
    if profiled {
        fixture
            .shared
            .delay_one_way_ms
            .store(RTT_MS[group] / 2, Ordering::Release);
    }
    let mut peer = fixture.peer().await;
    send_ticket(&mut peer, ticket.as_bytes()).await;
    drop(ticket);
    let mut replica = Replica::new(OWNER);
    read_snapshot(&mut replica, &mut peer, MIN_FRAME, 64).await;
    let mut oracle = TEXT.to_owned();
    let replacements = [
        "中",
        "🧪",
        "",
        "e\u{301}",
        "\r\n",
        "α",
        "界",
        "x\nY",
        "🧑\u{200d}💻",
    ];
    let mut normal_us: [Vec<u128>; 3] = std::array::from_fn(|_| Vec::new());
    let mut recovery_us: [Vec<u128>; 3] = std::array::from_fn(|_| Vec::new());
    let mut prepare_us: [Vec<u128>; 3] = std::array::from_fn(|_| Vec::new());
    let started = Instant::now();

    for index in 0..EDITS {
        if profiled {
            let next = index * RTT_MS.len() / EDITS;
            // Keep every synthetic delayed connection within the existing
            // 10-second hard deadline; no enlargement of production bounds.
            if index != 0 && (index % 20 == 0 || next != group) {
                close(&fixture, peer).await;
                replica.disconnect();
                group = next;
                fixture
                    .shared
                    .delay_one_way_ms
                    .store(RTT_MS[group] / 2, Ordering::Release);
                peer = authenticated_stress_reconnect(&fixture, &mut replica).await;
                assert_eq!(replica.state(), ReplicaState::Ready);
                assert!(!replica.dirty());
            }
        }
        assert_eq!(replica.confirmed().unwrap().text(), oracle);
        assert_eq!(replica.confirmed().unwrap().revision(), index as u64);
        let end = oracle.len() - "🦀".len();
        let replacement = replacements[index % replacements.len()];
        // Independent String oracle with stable raw prefix and suffix.
        assert_ne!(&oracle[9..end], replacement);
        oracle.replace_range(9..end, replacement);
        let prepare = Instant::now();
        replica.set_draft(oracle.clone()).unwrap();
        let sent = replica.edit(9..end, replacement).unwrap();
        prepare_us[group].push(prepare.elapsed().as_micros());
        let latency = Instant::now();
        if index % 100 == 49 {
            // Five deliberately lost committed application ACKs, not IP loss.
            fixture
                .shared
                .observed_exact_retry
                .store(false, Ordering::Release);
            fixture.shared.drop_ack_once.store(true, Ordering::Release);
            peer.send(PeerMessage::Binary(sent.clone().into()))
                .await
                .unwrap();
            assert_closed_without_data(&fixture, peer).await;
            assert!(!fixture.shared.drop_ack_once.load(Ordering::Acquire));
            assert_eq!(
                fixture.shared.dropped_frame.lock().unwrap().as_deref(),
                Some(sent.as_slice())
            );
            replica.disconnect();
            assert_eq!(replica.confirmed().unwrap().revision(), index as u64);
            assert_eq!(replica.draft(), oracle);
            let later = format!("{oracle} local-only");
            replica.set_draft(later.clone()).unwrap();
            peer = authenticated_stress_reconnect(&fixture, &mut replica).await;
            assert_eq!(replica.state(), ReplicaState::RetryAvailable);
            assert_eq!(replica.confirmed().unwrap().revision(), (index + 1) as u64);
            assert_eq!(replica.confirmed().unwrap().text(), oracle);
            assert_eq!(replica.draft(), later);
            let retry = replica.retry().unwrap();
            assert_eq!(retry, sent);
            replica.receive(&exchange(&mut peer, retry).await).unwrap();
            assert!(fixture.shared.observed_exact_retry.load(Ordering::Acquire));
            assert_eq!(replica.draft(), later);
            assert!(replica.dirty());
            // Deliberately discard only this generated unsent suffix.
            replica.set_draft(oracle.clone()).unwrap();
            recovery_us[group].push(latency.elapsed().as_micros());
        } else {
            replica.receive(&exchange(&mut peer, sent).await).unwrap();
            normal_us[group].push(latency.elapsed().as_micros());
        }
        assert_eq!(replica.state(), ReplicaState::Ready);
        assert_eq!(replica.confirmed().unwrap().revision(), (index + 1) as u64);
        assert_eq!(replica.confirmed().unwrap().text(), oracle);
        assert_eq!(replica.draft(), oracle);
        assert!(!replica.dirty());
    }
    assert_eq!(
        normal_us.iter().map(Vec::len).sum::<usize>(),
        EDITS - LOSS_COUNT
    );
    assert_eq!(recovery_us.iter().map(Vec::len).sum::<usize>(), LOSS_COUNT);
    assert_eq!(prepare_us.iter().map(Vec::len).sum::<usize>(), EDITS);
    let elapsed = started.elapsed().as_millis();

    close(&fixture, peer).await;
    let mut independent = Replica::new(OWNER);
    let peer = authenticated_stress_reconnect(&fixture, &mut independent).await;
    assert_eq!(independent.confirmed().unwrap().revision(), EDITS as u64);
    assert_eq!(independent.confirmed().unwrap().text(), oracle);
    assert_eq!(independent.draft(), oracle);
    assert!(!independent.dirty());
    close(&fixture, peer).await;
    fixture.shutdown().await;

    let percentile = |values: &[u128], pct: usize| values[(values.len() * pct).div_ceil(100) - 1];
    if profiled {
        assert_eq!(prepare_us.each_ref().map(Vec::len), [167, 167, 166]);
        assert_eq!(recovery_us.each_ref().map(Vec::len), [2, 1, 2]);
    }
    println!("PASS: authenticated loopback {EDITS} edits, {LOSS_COUNT} dropped committed ACKs, identical retries, independent revision {EDITS}");
    for g in 0..if profiled { 3 } else { 1 } {
        let delay = if profiled { RTT_MS[g] } else { 0 };
        if profiled {
            println!("REMOTE_RAW configured_application_delay_ms={delay} prepare_us={:?} normal_ack_us={:?} recovery_us={:?}",
                prepare_us[g], normal_us[g], recovery_us[g]);
        }
        normal_us[g].sort_unstable();
        recovery_us[g].sort_unstable();
        prepare_us[g].sort_unstable();
        let ack_p50 = percentile(&normal_us[g], 50);
        if profiled {
            // Check delay was observable (2ms scheduler tolerance), not a
            // speed threshold for variable hosted infrastructure.
            assert!(ack_p50 >= u128::from(delay.saturating_sub(2)) * 1000);
        }
        println!("REMOTE_PROFILE configured_application_delay_ms={delay} prepare_n={} prepare_p95_us={} ack_n={} ack_p50_us={ack_p50} ack_p95_us={} ack_p99_us={} recovery_n={} recovery_min_us={} recovery_max_us={} total_elapsed_ms={elapsed}",
            prepare_us[g].len(), percentile(&prepare_us[g], 95), normal_us[g].len(),
            percentile(&normal_us[g], 95), percentile(&normal_us[g], 99),
            recovery_us[g].len(), recovery_us[g][0], recovery_us[g][recovery_us[g].len() - 1]);
    }
}

#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore = "requires explicitly built WASM and installed sandboxed Chrome"]
async fn actual_browser_authenticated_wasm_replica() {
    let _ = browser_case(false, false, false, false).await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore = "requires explicitly built WASM and installed sandboxed Chrome"]
async fn actual_browser_reconnect_lost_ack() {
    let _ = browser_case(true, false, false, false).await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore = "requires explicitly built WASM and installed sandboxed Chrome"]
async fn actual_browser_throttled_payload() {
    let _ = browser_case(false, true, false, false).await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore = "requires explicitly built WASM and installed sandboxed Chrome"]
async fn actual_browser_local_draft_review() {
    let _ = browser_case(false, false, true, false).await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore = "requires explicitly built WASM and installed sandboxed Chrome"]
async fn actual_browser_draft_reconnect_later_typing() {
    let _ = browser_case(true, false, true, false).await;
}

#[cfg(target_os = "linux")]
struct BrowserMetrics {
    encoded_bytes: u64,
    transfer_bytes: u64,
    ready_ms: f64,
    ack_ms: f64,
}

#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore = "opt-in benchmark: 30 fresh sandboxed Chrome profiles"]
async fn browser_reference_profile_30_fresh() {
    const SAMPLES: usize = 30;
    let mut ready = Vec::with_capacity(SAMPLES);
    let mut ack = Vec::with_capacity(SAMPLES);
    let mut encoded = Vec::with_capacity(SAMPLES);
    let mut transfer = Vec::with_capacity(SAMPLES);
    for index in 0..SAMPLES {
        let metrics = browser_case(false, true, false, true)
            .await
            .expect("verified profile metrics");
        println!(
            "REFERENCE_SAMPLE {} ready_ms={:.2} ack_ms={:.2} encoded_bytes={} transfer_bytes={}",
            index + 1,
            metrics.ready_ms,
            metrics.ack_ms,
            metrics.encoded_bytes,
            metrics.transfer_bytes
        );
        ready.push(metrics.ready_ms);
        ack.push(metrics.ack_ms);
        encoded.push(metrics.encoded_bytes);
        transfer.push(metrics.transfer_bytes);
    }
    ready.sort_by(f64::total_cmp);
    ack.sort_by(f64::total_cmp);
    encoded.sort_unstable();
    transfer.sort_unstable();
    let at = |pct: usize| (SAMPLES * pct).div_ceil(100) - 1;
    println!("REFERENCE_SUMMARY n={SAMPLES} configured_latency_ms=40 configured_download_Bps=6250000 configured_upload_Bps=6250000 ready_p50_ms={:.2} ready_p95_ms={:.2} ready_p99_ms={:.2} ack_p50_ms={:.2} ack_p95_ms={:.2} ack_p99_ms={:.2} encoded_max_bytes={} transfer_max_bytes={}",
        ready[at(50)], ready[at(95)], ready[at(99)], ack[at(50)], ack[at(95)], ack[at(99)],
        encoded[SAMPLES - 1], transfer[SAMPLES - 1]);
    assert!(
        ready[at(95)] <= 3000.0,
        "configured cold-browser ready p95 exceeded three seconds"
    );
    assert!(
        encoded[SAMPLES - 1] <= 10 * 1024 * 1024,
        "encoded route exceeds ten MiB"
    );
}

#[cfg(target_os = "linux")]
async fn browser_case(
    reconnect: bool,
    performance: bool,
    draft: bool,
    reference: bool,
) -> Option<BrowserMetrics> {
    use std::{
        io::{BufRead, BufReader, Read, Write},
        path::Path,
        process::{Command, Stdio},
        time::Instant,
    };
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let artifact = root.join("target/wasm32-unknown-unknown/release/axon_web.wasm");
    let metadata = std::fs::metadata(&artifact).expect("build pinned WASM first");
    assert!(metadata.is_file() && metadata.len() <= 16 << 20);
    let wasm = std::fs::read(artifact).unwrap();
    let expected_decoded = wasm.len()
        + include_str!("../../axon-web/remote-preview.html").len()
        + include_str!("../../axon-web/remote-preview.mjs").len();
    let mut auth = AuthState::default();
    let ticket = auth
        .issue(Duration::from_secs(90), Duration::from_secs(90))
        .unwrap();
    let fixture = Fixture::start_inner(
        Some(OWNER),
        IO_DEADLINE,
        TEXT,
        Some(auth),
        Some(Arc::new(wasm)),
    )
    .await;
    fixture
        .shared
        .drop_ack_once
        .store(reconnect, std::sync::atomic::Ordering::Release);
    let address = fixture.address;
    // The trusted test runner may request another explicitly issued ticket
    // only by a fixed stdout marker. Actual ticket travels ONLY by stdin.
    let (marked, ready) = tokio::sync::oneshot::channel::<()>();
    let (handoff, fresh) = std::sync::mpsc::sync_channel::<Ticket>(1);
    let runner = tokio::task::spawn_blocking(move || {
        let mut child = Command::new("node")
            .arg("crates/axon-web/remote-browser.mjs")
            .arg(format!("http://{address}"))
            .arg(if reconnect && draft {
                "draft-reconnect"
            } else if reconnect {
                "reconnect"
            } else if reference {
                "performance-reference"
            } else if performance {
                "performance"
            } else if draft {
                "draft"
            } else {
                "normal"
            })
            .current_dir(root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("preinstalled Node");
        let mut stdin = child.stdin.take();
        let writer = stdin.as_mut().unwrap();
        writer.write_all(ticket.as_bytes()).unwrap();
        writer.write_all(b"\n").unwrap();
        drop(ticket);
        if !reconnect {
            stdin = None;
        }
        let stdout = child.stdout.take().unwrap();
        let reader = std::thread::spawn(move || {
            let mut reader = BufReader::new(stdout.take(1025));
            let mut output = String::new();
            let mut marked = Some(marked);
            loop {
                let start = output.len();
                if reader.read_line(&mut output).unwrap() == 0 {
                    break;
                }
                if output[start..].trim_end() == "AXON_NEEDS_FRESH_TICKET" {
                    if let Some(tx) = marked.take() {
                        let _ = tx.send(());
                    }
                }
                if output.len() > 1024 {
                    break;
                }
            }
            output
        });
        let deadline = Instant::now() + Duration::from_secs(50);
        loop {
            if let Some(writer) = stdin.as_mut() {
                match fresh.try_recv() {
                    Ok(ticket) => {
                        let _ = writer
                            .write_all(ticket.as_bytes())
                            .and_then(|()| writer.write_all(b"\n"));
                        // The trusted runner must still prove receipt/result.
                        stdin = None;
                    }
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => stdin = None,
                    Err(std::sync::mpsc::TryRecvError::Empty) => (),
                }
            }
            if child.try_wait().unwrap().is_some() {
                break;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("browser runner deadline");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let result = child.wait_with_output().unwrap();
        let output = reader.join().unwrap();
        assert!(output.len() < 1024 && result.stderr.len() < 1024);
        (result, output)
    });
    let marked = if reconnect {
        let marked = matches!(timeout(Duration::from_secs(25), ready).await, Ok(Ok(())));
        if marked {
            // Actual first connection closed after the committed ACK drop.
            fixture.wait_closed().await;
            assert!(!fixture
                .shared
                .drop_ack_once
                .load(std::sync::atomic::Ordering::Acquire));
            let ticket = fixture
                .shared
                .auth
                .as_ref()
                .unwrap()
                .lock()
                .unwrap()
                .issue(Duration::from_secs(30), Duration::from_secs(90))
                .unwrap();
            handoff.send(ticket).unwrap();
        }
        marked
    } else {
        true
    };
    drop(handoff);
    let (result, output) = runner.await.unwrap();
    assert!(
        result.status.success() && marked,
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let mut measured = None;
    if reconnect {
        let expected = if draft {
            "PASS: Chrome draft lost ACK, later typing, exact retry and separate reviewed send"
        } else {
            "PASS: Chrome lost ACK, fresh ticket, retained draft and explicit keyboard retry"
        };
        assert!(output.lines().any(|line| line == expected));
        assert!(fixture
            .shared
            .observed_exact_retry
            .load(std::sync::atomic::Ordering::Acquire));
        println!("PASS: actual Authority received byte-identical retained edit frame");
    } else if performance {
        assert!(
            output.starts_with("PASS: Chrome throttled authenticated snapshot and keyboard edit")
        );
        let values: Vec<_> = output
            .lines()
            .filter_map(|line| line.strip_prefix("AXON_PERF "))
            .collect();
        assert_eq!(values.len(), 1);
        let fields: Vec<_> = values[0].split_ascii_whitespace().collect();
        assert_eq!(fields.len(), 10);
        let integer = |index: usize| fields[index].parse::<u64>().expect("integer metric");
        let duration = |index: usize| {
            let n = fields[index].parse::<f64>().expect("duration metric");
            assert!(n.is_finite() && n > 0.0 && n < 30_000.0);
            n
        };
        let (latency, download, upload) = if reference {
            (40, 6_250_000, 6_250_000)
        } else {
            (60, 1_250_000, 625_000)
        };
        assert_eq!(integer(0), latency);
        assert_eq!(integer(1), download);
        assert_eq!(integer(2), upload);
        assert_eq!(integer(3), 3);
        assert_eq!(integer(4), 3);
        assert_eq!(integer(6), expected_decoded as u64);
        assert!((1..=10 * 1024 * 1024).contains(&integer(5)));
        assert!(integer(7) >= integer(5));
        let metrics = BrowserMetrics {
            encoded_bytes: integer(5),
            transfer_bytes: integer(7),
            ready_ms: duration(8),
            ack_ms: duration(9),
        };
        println!("PERF: Chrome loopback CDP {latency}ms/{download}/{upload} Bps, resources=3, applied_rule=3, route_encoded_bytes={}, route_decoded_bytes={}, transfer_bytes={}, ready_ms={:.2}, key_ack_ms={:.2}",
            metrics.encoded_bytes, integer(6), metrics.transfer_bytes, metrics.ready_ms, metrics.ack_ms);
        measured = Some(metrics);
    } else if draft {
        assert!(output
            .starts_with("PASS: Chrome local draft, cancel review, explicit send and exact CRLF"));
        assert!(output.lines().any(|line| line ==
            "PASS: hidden inserted and removed Unicode review is reversible; exact raw edits confirmed"));
    } else {
        assert!(output.starts_with(
            "PASS: Chrome WebSocket auth/replay denial, WASM snapshot and keyboard edit"
        ));
    }
    // Fixed control marker is not a credential; log only PASS outcome.
    for line in output.lines().filter(|line| line.starts_with("PASS:")) {
        println!("{line}");
    }
    fixture.wait_closed().await;
    await_auth_slot(&fixture).await;
    // Independent trusted native replica re-reads actual authority bytes, not
    // merely browser DOM. Lost-ACK retry must NOT produce revision 2.
    let ticket = fixture
        .shared
        .auth
        .as_ref()
        .unwrap()
        .lock()
        .unwrap()
        .issue(IO_DEADLINE, IO_DEADLINE)
        .unwrap();
    let mut peer = fixture.peer().await;
    send_ticket(&mut peer, ticket.as_bytes()).await;
    let mut replica = Replica::new(OWNER);
    read_snapshot(&mut replica, &mut peer, MIN_FRAME, 4).await;
    assert_eq!(
        replica.confirmed().unwrap().text(),
        if reconnect && draft {
            "fixture\r\n界🦀 local more later"
        } else if draft {
            "fixture\r\n界🦀 local more;safe"
        } else {
            "fixture\r\n中🦀"
        }
    );
    let expected_revision = if reconnect && draft {
        2
    } else if draft {
        3
    } else {
        1
    };
    assert_eq!(replica.confirmed().unwrap().revision(), expected_revision);
    println!("PASS: independent authority re-read verified exact Unicode/CRLF at revision {expected_revision}");
    close(&fixture, peer).await;
    fixture.shutdown().await;
    measured
}
