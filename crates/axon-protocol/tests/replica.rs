use axon_core::DocumentId;
use axon_platform::ContentHash;
use axon_protocol::*;
use serde_json::{json, Value};

const OWNER: Binding = Binding {
    session: 11,
    client: 3,
    document: DocumentId(7),
};

struct Adapter(Binding);
impl TrustedAdapter for Adapter {
    fn authorized_writer(&self) -> Option<Binding> {
        Some(self.0)
    }
}

fn connect(
    replica: &mut Replica,
    host: &mut Authority,
    binding: Binding,
    frame: usize,
    page: usize,
) -> Lease {
    let lease = host.connect(&Adapter(binding)).unwrap();
    let hello = replica.hello(binding, frame, page).unwrap();
    replica
        .receive(&host.handle(&lease, &hello).unwrap())
        .unwrap();
    lease
}

fn snapshot(replica: &mut Replica, host: &mut Authority, lease: &Lease) {
    while replica.state() == ReplicaState::Snapshot {
        let request = replica.next_page().unwrap();
        replica
            .receive(&host.handle(lease, &request).unwrap())
            .unwrap();
    }
}

fn ready(text: &str) -> (Replica, Authority, Lease) {
    let mut replica = Replica::new(OWNER);
    let mut host = Authority::new(OWNER, text.into()).unwrap();
    let lease = connect(&mut replica, &mut host, OWNER, MAX_FRAME, 4);
    snapshot(&mut replica, &mut host, &lease);
    assert_eq!(replica.state(), ReplicaState::Ready);
    (replica, host, lease)
}

fn confirmed(replica: &Replica) -> (u64, &str) {
    let snapshot = replica.confirmed().unwrap();
    (snapshot.revision(), snapshot.text())
}

fn mutate_reply(bytes: &[u8], f: impl FnOnce(&mut Value)) -> Vec<u8> {
    let mut reply: Value = serde_json::from_slice(bytes).unwrap();
    f(&mut reply);
    serde_json::to_vec(&reply).unwrap()
}

#[test]
fn partial_snapshots_never_publish_and_validate_unicode_crlf() {
    let original = "a\r\n界🦀e\u{301}";
    let mut replica = Replica::new(OWNER);
    let mut host = Authority::new(OWNER, original.into()).unwrap();
    let lease = connect(&mut replica, &mut host, OWNER, MAX_FRAME, 4);
    let first = replica.next_page().unwrap();
    replica
        .receive(&host.handle(&lease, &first).unwrap())
        .unwrap();
    assert_eq!(replica.state(), ReplicaState::Snapshot);
    assert!(replica.confirmed().is_none());
    assert_eq!(replica.draft(), "");
    assert!(replica.set_draft("premature".into()).is_err());
    snapshot(&mut replica, &mut host, &lease);
    assert_eq!(confirmed(&replica), (0, original));
    assert_eq!(replica.draft(), original);
    assert!(!replica.dirty());
    let (empty, _, _) = ready("");
    assert_eq!(confirmed(&empty), (0, ""));
}

#[test]
fn delayed_ack_preserves_later_typing_and_rejects_wrong_ids() {
    let (mut replica, mut host, lease) = ready("界\r\n");
    replica.set_draft("界\r\n🦀".into()).unwrap();
    let request = replica.edit(5..5, "🦀").unwrap();
    replica.set_draft("界\r\n🦀 later".into()).unwrap();
    assert_eq!(replica.edit(0..0, ""), Err(ReplicaError::State));
    let ack = host.handle(&lease, &request).unwrap();
    for wrong in [
        mutate_reply(&ack, |r| r["id"] = json!("10000")),
        mutate_reply(&ack, |r| r["session"] = json!("9")),
        mutate_reply(&ack, |r| r["doc"] = json!("8")),
    ] {
        assert_eq!(replica.receive(&wrong), Err(ReplicaError::Uncorrelated));
        assert_eq!(confirmed(&replica), (0, "界\r\n"));
    }
    replica.receive(&ack).unwrap();
    assert_eq!(confirmed(&replica), (1, "界\r\n🦀"));
    assert_eq!(replica.draft(), "界\r\n🦀 later");
    assert!(replica.dirty());
    assert_eq!(replica.receive(&ack), Err(ReplicaError::Uncorrelated));
    let next = replica.edit(9..9, " later").unwrap();
    replica
        .receive(&host.handle(&lease, &next).unwrap())
        .unwrap();
    assert_eq!(confirmed(&replica), (2, "界\r\n🦀 later"));
    assert!(!replica.dirty());
}

#[test]
fn lost_ack_replay_requires_verified_snapshot_and_exact_bytes() {
    for delivered in [false, true] {
        let (mut replica, mut host, lease) = ready("base");
        replica.set_draft("base!".into()).unwrap();
        let edit = replica.edit(4..4, "!").unwrap();
        if delivered {
            let _lost = host.handle(&lease, &edit).unwrap();
        }
        replica.set_draft("base!more".into()).unwrap();
        host.disconnect(&lease).unwrap();
        replica.disconnect();
        let lease = connect(&mut replica, &mut host, OWNER, MAX_FRAME, 4);
        assert_eq!(replica.retry(), Err(ReplicaError::State));
        let first = replica.next_page().unwrap();
        replica
            .receive(&host.handle(&lease, &first).unwrap())
            .unwrap();
        if delivered {
            assert_eq!(replica.state(), ReplicaState::Snapshot);
            assert_eq!(confirmed(&replica), (0, "base"));
            assert_eq!(replica.retry(), Err(ReplicaError::State));
        }
        snapshot(&mut replica, &mut host, &lease);
        assert_eq!(replica.state(), ReplicaState::RetryAvailable);
        let retry = replica.retry().unwrap();
        assert_eq!(retry, edit);
        replica
            .receive(&host.handle(&lease, &retry).unwrap())
            .unwrap();
        assert_eq!(confirmed(&replica), (1, "base!"));
        assert_eq!(replica.draft(), "base!more");
    }
}

#[test]
fn reduced_frame_after_reconnect_preserves_draft_in_conflict() {
    let (mut replica, mut host, lease) = ready("original");
    let replacement = "🦀".repeat(400);
    replica.set_draft(replacement.clone()).unwrap();
    let edit = replica.edit(0..8, &replacement).unwrap();
    assert!(edit.len() > MIN_FRAME);
    host.disconnect(&lease).unwrap();
    replica.disconnect();
    let lease = connect(&mut replica, &mut host, OWNER, MIN_FRAME, 4);
    snapshot(&mut replica, &mut host, &lease);
    assert_eq!(
        replica.state(),
        ReplicaState::Conflict(Conflict::FrameTooSmall)
    );
    assert_eq!(replica.draft(), replacement);
    assert_eq!(confirmed(&replica), (0, "original"));
    assert_eq!(replica.retry(), Err(ReplicaError::State));
    assert_eq!(replica.edit(0..8, &replacement), Err(ReplicaError::State));
    replica.resolve(Resolution::KeepDraft).unwrap();
    assert_eq!(replica.draft(), replacement);
    assert!(replica.dirty());
}

#[test]
fn session_replacement_never_replays_pending_edit() {
    let (mut replica, mut old, lease) = ready("old");
    replica.set_draft("old!".into()).unwrap();
    let original = replica.edit(3..3, "!").unwrap();
    old.disconnect(&lease).unwrap();
    replica.disconnect();
    let binding = Binding {
        session: 12,
        ..OWNER
    };
    let mut new = Authority::new(binding, "new".into()).unwrap();
    let lease = connect(&mut replica, &mut new, binding, MAX_FRAME, 4);
    snapshot(&mut replica, &mut new, &lease);
    assert_eq!(
        replica.state(),
        ReplicaState::Conflict(Conflict::SessionChanged)
    );
    assert_eq!(confirmed(&replica), (0, "new"));
    assert_eq!(replica.draft(), "old!");
    assert_eq!(replica.retry(), Err(ReplicaError::State));
    replica.resolve(Resolution::UseConfirmed).unwrap();
    assert_eq!(replica.draft(), "new");
    assert!(!replica.dirty());
    assert_eq!(Request::decode(&original, MAX_FRAME).unwrap().session, "11");
}

#[test]
fn malformed_snapshot_never_replaces_last_confirmed_or_draft() {
    for field in ["offset", "total", "hash", "revision", "text"] {
        let (mut replica, mut host, lease) = ready("abcdef");
        replica.set_draft("my draft".into()).unwrap();
        host.disconnect(&lease).unwrap();
        replica.disconnect();
        let lease = connect(&mut replica, &mut host, OWNER, MAX_FRAME, 4);
        let request = replica.next_page().unwrap();
        let reply = host.handle(&lease, &request).unwrap();
        replica.receive(&reply).unwrap();
        let second = replica.next_page().unwrap();
        let reply = host.handle(&lease, &second).unwrap();
        let bad = mutate_reply(&reply, |r| {
            r["body"]["page"][field] = match field {
                "offset" => json!(0),
                "total" => json!(MAX_DOCUMENT + 1),
                "hash" => json!("0".repeat(64)),
                "revision" => json!("01"),
                "text" => json!(""),
                _ => unreachable!(),
            };
        });
        assert_eq!(replica.receive(&bad), Err(ReplicaError::InvalidSnapshot));
        assert_eq!(replica.state(), ReplicaState::Disconnected);
        assert_eq!(confirmed(&replica), (0, "abcdef"));
        assert_eq!(replica.draft(), "my draft");
    }
}

#[test]
fn snapshot_hash_and_crlf_split_are_rejected() {
    for parts in [["ab", "cx"], ["a\r", "\nb"]] {
        let original = if parts[0] == "ab" { "abcd" } else { "a\r\nb" };
        let mut replica = Replica::new(OWNER);
        let mut host = Authority::new(OWNER, original.into()).unwrap();
        let _lease = connect(&mut replica, &mut host, OWNER, MAX_FRAME, 4);
        let hash = ContentHash::compute(original.as_bytes()).to_hex();
        for (index, part) in parts.into_iter().enumerate() {
            let request = replica.next_page().unwrap();
            let id = Request::decode(&request, MAX_FRAME).unwrap().id;
            let response = Reply {
                v: VERSION,
                doc: "7".into(),
                session: "11".into(),
                id,
                body: Outcome::Page {
                    revision: "0".into(),
                    hash: hash.clone(),
                    offset: (index * 2) as u32,
                    total: 4,
                    text: part.into(),
                },
            }
            .encode(MAX_FRAME)
            .unwrap();
            if index == 0 {
                replica.receive(&response).unwrap();
                assert!(replica.confirmed().is_none());
            } else {
                assert_eq!(
                    replica.receive(&response),
                    Err(ReplicaError::InvalidSnapshot)
                );
                assert!(replica.confirmed().is_none());
            }
        }
    }
}

#[test]
fn malformed_welcome_does_not_enable_replica() {
    for field in ["features", "maxFrame", "maxPage", "revision", "lastEditId"] {
        let mut replica = Replica::new(OWNER);
        let mut host = Authority::new(OWNER, "text".into()).unwrap();
        let lease = host.connect(&Adapter(OWNER)).unwrap();
        let hello = replica.hello(OWNER, MIN_FRAME, 4).unwrap();
        let response = host.handle(&lease, &hello).unwrap();
        let bad = mutate_reply(&response, |r| {
            r["body"]["welcome"][field] = match field {
                "features" => json!(0),
                "maxFrame" => json!(MIN_FRAME + 1),
                "maxPage" => json!(5),
                "revision" => json!("01"),
                "lastEditId" => json!("18446744073709551616"),
                _ => unreachable!(),
            };
        });
        assert_eq!(replica.receive(&bad), Err(ReplicaError::InvalidWelcome));
        assert_eq!(replica.state(), ReplicaState::Disconnected);
        assert!(replica.confirmed().is_none());
    }
}

#[test]
fn invalid_range_mismatched_draft_and_false_ack_fail_closed() {
    let (mut replica, mut host, lease) = ready("界\r\n");
    replica.set_draft("other".into()).unwrap();
    assert_eq!(replica.edit(1..1, "x"), Err(ReplicaError::InvalidRange));
    assert_eq!(replica.edit(4..4, "x"), Err(ReplicaError::InvalidRange));
    assert_eq!(replica.edit(5..5, "x"), Err(ReplicaError::DraftMismatch));
    let request = replica.edit(0..5, "other").unwrap();
    let ack = host.handle(&lease, &request).unwrap();
    let bad = mutate_reply(&ack, |r| r["body"]["ack"]["revision"] = json!("9"));
    assert_eq!(replica.receive(&bad), Err(ReplicaError::InvalidAck));
    assert_eq!(confirmed(&replica), (0, "界\r\n"));
    assert_eq!(replica.draft(), "other");
    assert_eq!(replica.state(), ReplicaState::Disconnected);
    host.disconnect(&lease).unwrap();
    let lease = connect(&mut replica, &mut host, OWNER, MAX_FRAME, 4);
    snapshot(&mut replica, &mut host, &lease);
    assert_eq!(replica.state(), ReplicaState::RetryAvailable);
    let retry = replica.retry().unwrap();
    assert_eq!(retry, request);
    replica
        .receive(&host.handle(&lease, &retry).unwrap())
        .unwrap();
    assert_eq!(confirmed(&replica), (1, "other"));
}

#[test]
fn advanced_authority_requires_conflict_not_historical_ack() {
    let (mut replica, mut host, lease) = ready("abc");
    replica.set_draft("abc!".into()).unwrap();
    let pending = replica.edit(3..3, "!").unwrap();
    let historical = host.handle(&lease, &pending).unwrap();
    let pending_id: u64 = Request::decode(&pending, MAX_FRAME)
        .unwrap()
        .id
        .parse()
        .unwrap();
    host.disconnect(&lease).unwrap();
    replica.disconnect();

    // Simulate another process using the same grant, serially. Force replay
    // eviction while the first local replica still retains its draft.
    let second = host.connect(&Adapter(OWNER)).unwrap();
    let frame = |id: u64, body: Command| {
        Request {
            v: VERSION,
            session: "11".into(),
            doc: "7".into(),
            id: id.to_string(),
            body,
        }
        .encode(MAX_FRAME)
        .unwrap()
    };
    host.handle(
        &second,
        &frame(
            1,
            Command::Hello {
                features: EDIT,
                max_frame: MAX_FRAME as u32,
                max_page: 4,
            },
        ),
    )
    .unwrap();
    for i in 1..=REPLAY_ENTRIES as u64 {
        let bytes = frame(
            pending_id + i,
            Command::Edit {
                base_rev: i.to_string(),
                start: 0,
                end: 0,
                text: "z".into(),
            },
        );
        let reply = host.handle(&second, &bytes).unwrap();
        assert!(matches!(
            Reply::decode(&reply, MAX_FRAME).unwrap().body,
            Outcome::Ack { .. }
        ));
    }
    let reply = host.handle(&second, &pending).unwrap();
    assert!(matches!(
        Reply::decode(&reply, MAX_FRAME).unwrap().body,
        Outcome::Rejected {
            code: Rejection::ReplayExpired,
            ..
        }
    ));
    host.disconnect(&second).unwrap();
    let lease = connect(&mut replica, &mut host, OWNER, MAX_FRAME, 4);
    snapshot(&mut replica, &mut host, &lease);
    assert_eq!(
        replica.state(),
        ReplicaState::Conflict(Conflict::ReplayUnavailable)
    );
    assert_eq!(replica.draft(), "abc!");
    assert_eq!(
        replica.receive(&historical),
        Err(ReplicaError::Uncorrelated)
    );
    assert_eq!(confirmed(&replica).0, REPLAY_ENTRIES as u64 + 1);
    assert_eq!(replica.retry(), Err(ReplicaError::State));
    replica.resolve(Resolution::KeepDraft).unwrap();
    assert!(replica.dirty());
}

#[test]
fn truncated_or_oversized_page_aborts_assembly() {
    for oversized in [false, true] {
        let (mut replica, mut host, old) = ready("long text");
        replica.set_draft("typing".into()).unwrap();
        host.disconnect(&old).unwrap();
        replica.disconnect();
        let lease = connect(&mut replica, &mut host, OWNER, MIN_FRAME, 4);
        let request = replica.next_page().unwrap();
        let reply = host.handle(&lease, &request).unwrap();
        let malformed = if oversized {
            vec![0; MIN_FRAME + 1]
        } else {
            reply[..reply.len() - 1].to_vec()
        };
        let error = if oversized {
            Fault::FrameLimit
        } else {
            Fault::Malformed
        };
        assert_eq!(replica.receive(&malformed), Err(ReplicaError::Wire(error)));
        assert_eq!(replica.state(), ReplicaState::Disconnected);
        assert_eq!(confirmed(&replica), (0, "long text"));
        assert_eq!(replica.draft(), "typing");
    }
}

#[test]
fn semantic_rejection_requires_new_snapshot_and_explicit_review() {
    let (mut replica, mut host, lease) = ready("base");
    replica.set_draft("base!".into()).unwrap();
    let bytes = replica.edit(4..4, "!").unwrap();
    let id = Request::decode(&bytes, MAX_FRAME).unwrap().id;
    // Simulate receiving a bounded explicit rejection from the current peer.
    let response = Reply {
        v: VERSION,
        session: "11".into(),
        doc: "7".into(),
        id,
        body: Outcome::Rejected {
            code: Rejection::ReplayExpired,
            revision: "0".into(),
        },
    }
    .encode(MAX_FRAME)
    .unwrap();
    // The synthetic rejection is not backed by Authority's high-water mark.
    // Exercise a fresh authority session to preserve the local draft.
    assert_eq!(
        replica.receive(&response),
        Err(ReplicaError::Rejected(Rejection::ReplayExpired))
    );
    assert_eq!(replica.retry(), Err(ReplicaError::State));
    assert_eq!(replica.draft(), "base!");
    host.disconnect(&lease).unwrap();
    let binding = Binding {
        session: 12,
        ..OWNER
    };
    let mut replacement = Authority::new(binding, "new".into()).unwrap();
    let lease = connect(&mut replica, &mut replacement, binding, MAX_FRAME, 4);
    snapshot(&mut replica, &mut replacement, &lease);
    assert_eq!(
        replica.state(),
        ReplicaState::Conflict(Conflict::SessionChanged)
    );
    assert_eq!(replica.draft(), "base!");
    replica.resolve(Resolution::KeepDraft).unwrap();
    assert_eq!(replica.draft(), "base!");
}

#[test]
fn authority_rejection_is_not_retried_after_reconnect() {
    let (mut replica, mut host, lease) = ready("base");
    replica.set_draft("base!".into()).unwrap();
    let bytes = replica.edit(4..4, "!").unwrap();
    let mut other = Request::decode(&bytes, MAX_FRAME).unwrap();
    other.body = Command::Edit {
        base_rev: "0".into(),
        start: 4,
        end: 4,
        text: "?".into(),
    };
    let reply = host
        .handle(&lease, &other.encode(MAX_FRAME).unwrap())
        .unwrap();
    assert!(matches!(
        Reply::decode(&reply, MAX_FRAME).unwrap().body,
        Outcome::Ack { .. }
    ));
    let rejection = host.handle(&lease, &bytes).unwrap();
    assert_eq!(
        replica.receive(&rejection),
        Err(ReplicaError::Rejected(Rejection::IdReused))
    );
    assert_eq!(replica.draft(), "base!");
    host.disconnect(&lease).unwrap();
    let lease = connect(&mut replica, &mut host, OWNER, MAX_FRAME, 4);
    snapshot(&mut replica, &mut host, &lease);
    assert_eq!(
        replica.state(),
        ReplicaState::Conflict(Conflict::Rejected(Rejection::IdReused))
    );
    assert_eq!(replica.draft(), "base!");
    assert_eq!(confirmed(&replica), (1, "base?"));
    assert_eq!(replica.retry(), Err(ReplicaError::State));
    replica.resolve(Resolution::KeepDraft).unwrap();
    assert_eq!(replica.draft(), "base!");
}

#[test]
fn deterministic_reconnect_trace_matches_authority() {
    let (mut replica, mut host, mut lease) = ready("");
    let mut oracle = String::new();
    for step in 0..64 {
        let fragment = ["界", "\r\n", "🦀e\u{301}", ""][step % 4];
        replica.set_draft(format!("{oracle}{fragment}")).unwrap();
        let edit = replica.edit(oracle.len()..oracle.len(), fragment).unwrap();
        let delivered = step % 3 != 2;
        let first = delivered.then(|| host.handle(&lease, &edit).unwrap());
        oracle.push_str(fragment);
        if step % 3 == 0 {
            replica.receive(&first.unwrap()).unwrap();
        } else {
            host.disconnect(&lease).unwrap();
            replica.disconnect();
            lease = connect(&mut replica, &mut host, OWNER, MAX_FRAME, 7);
            snapshot(&mut replica, &mut host, &lease);
            assert_eq!(replica.state(), ReplicaState::RetryAvailable);
            let retry = replica.retry().unwrap();
            assert_eq!(retry, edit);
            let reply = host.handle(&lease, &retry).unwrap();
            replica.receive(&reply).unwrap();
        }
        assert_eq!(confirmed(&replica), (step as u64 + 1, oracle.as_str()));
        assert!(!replica.dirty());
    }
}
