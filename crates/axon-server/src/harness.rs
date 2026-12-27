//! This entire module is test-only. It deliberately cannot be launched as an
//! application or bind a public address. The fixture grant is supplied by the
//! test, not by request headers, and is NOT an authentication implementation.
use axon_core::DocumentId;
use axon_protocol::{
    Authority, Binding, Fault, Lease, Replica, ReplicaState, TrustedAdapter, MAX_FRAME, MAX_PAGE,
    MIN_FRAME,
};
use axum::{
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        State,
    },
    http::{header, HeaderMap, StatusCode},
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
}

fn exact_header(headers: &HeaderMap, name: header::HeaderName, expected: &str) -> bool {
    let all = headers.get_all(name);
    let mut values = all.iter();
    values.next().and_then(|v| v.to_str().ok()) == Some(expected) && values.next().is_none()
}

async fn upgrade(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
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
    if !exact_header(&headers, header::SEC_WEBSOCKET_PROTOCOL, SUBPROTOCOL) {
        return StatusCode::BAD_REQUEST.into_response();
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
    ws.protocols([SUBPROTOCOL])
        .read_buffer_size(BUFFER)
        .write_buffer_size(0)
        .max_write_buffer_size(WRITE_CAP)
        .max_frame_size(MAX_FRAME)
        .max_message_size(MAX_FRAME)
        .accept_unmasked_frames(false)
        .on_upgrade(move |socket| connection(socket, shared, lease))
}

async fn connection(mut socket: WebSocket, shared: Arc<Shared>, lease: Lease) {
    let _ = timeout(CONNECTION_DEADLINE, dispatch(&mut socket, &shared, &lease)).await;
    // No error payload or secret information is reflected to the peer.
    let _ = timeout(IO_DEADLINE, socket.send(Message::Close(None))).await;
    if let Ok(mut authority) = shared.authority.lock() {
        let _ = authority.disconnect(&lease);
    }
    shared.closed.notify_one();
}

async fn dispatch(socket: &mut WebSocket, shared: &Shared, lease: &Lease) {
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
        let reply = {
            let Ok(mut authority) = shared.authority.lock() else {
                return;
            };
            let Ok(reply) = authority.handle(lease, bytes) else {
                return;
            };
            reply
        };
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
        });
        let app = Router::new()
            .route("/fixture", get(upgrade))
            .with_state(shared.clone());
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
