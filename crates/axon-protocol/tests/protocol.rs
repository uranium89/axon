use axon_core::DocumentId;
use axon_platform::ContentHash;
use axon_protocol::*;
use serde_json::{json, Value};

const OWNER: Binding = Binding {
    session: 11,
    client: 3,
    document: DocumentId(7),
};
struct Adapter(Option<Binding>);
impl TrustedAdapter for Adapter {
    fn authorized_writer(&self) -> Option<Binding> {
        self.0
    }
}

fn open(text: &str) -> (Authority, Lease) {
    let mut host = Authority::new(OWNER, text.into()).unwrap();
    let lease = host.connect(&Adapter(Some(OWNER))).unwrap();
    (host, lease)
}

fn frame(id: u64, body: Value) -> Vec<u8> {
    serde_json::to_vec(&json!({"v":1,"session":"11","doc":"7","id":id.to_string(),"body":body}))
        .unwrap()
}

fn hello(limit: usize, page: usize) -> Vec<u8> {
    frame(
        1,
        json!({"hello":{"features":5,"maxFrame":limit,"maxPage":page}}),
    )
}

fn edit(id: u64, rev: u64, start: usize, end: usize, text: &str) -> Vec<u8> {
    frame(
        id,
        json!({"edit":{"baseRev":rev.to_string(),"start":start,"end":end,"text":text}}),
    )
}

fn snapshot(rev: u64, offset: usize) -> Vec<u8> {
    frame(
        1,
        json!({"snapshot":{"baseRev":rev.to_string(),"offset":offset}}),
    )
}

fn send(host: &mut Authority, lease: &Lease, bytes: &[u8]) -> Value {
    let response = host.handle(lease, bytes).unwrap();
    let parsed = Reply::decode(&response, MAX_FRAME).unwrap();
    assert_eq!(parsed.id, Request::decode(bytes, MAX_FRAME).unwrap().id);
    assert_eq!(parsed.encode(MAX_FRAME).unwrap(), response);
    serde_json::from_slice::<Value>(&response).unwrap()["body"].take()
}

fn ready(text: &str) -> (Authority, Lease) {
    let (mut host, lease) = open(text);
    let welcome = send(&mut host, &lease, &hello(MAX_FRAME, MAX_PAGE));
    assert_eq!(welcome["welcome"]["revision"], "0");
    (host, lease)
}

#[test]
fn only_trusted_writer_and_current_lease_can_read_or_edit() {
    let (mut host, active) = open("private");
    for binding in [
        None,
        Some(Binding { client: 8, ..OWNER }),
        Some(Binding {
            session: 4,
            ..OWNER
        }),
        Some(Binding {
            document: DocumentId(8),
            ..OWNER
        }),
    ] {
        assert!(matches!(
            host.connect(&Adapter(binding)),
            Err(Fault::Denied)
        ));
    }
    assert!(matches!(
        host.connect(&Adapter(Some(OWNER))),
        Err(Fault::Busy)
    ));
    let (_, foreign) = ready("unrelated");
    assert_eq!(host.handle(&foreign, &snapshot(0, 0)), Err(Fault::Fenced));
    assert_eq!(host.disconnect(&foreign), Err(Fault::Fenced));
    let bytes = String::from_utf8(hello(1024, 4)).unwrap();
    for wrong in [
        bytes.replace("\"11\"", "\"10\""),
        bytes.replace("\"7\"", "\"8\""),
    ] {
        assert_eq!(host.handle(&active, wrong.as_bytes()), Err(Fault::Denied));
    }
    assert_eq!(
        send(&mut host, &active, &snapshot(0, 0))["rejected"]["code"],
        "helloRequired"
    );
    assert_eq!(
        send(&mut host, &active, &edit(1, 0, 0, 0, "a"))["rejected"]["code"],
        "helloRequired"
    );
}

#[test]
fn negotiation_caps_both_directions_including_json_escapes() {
    let (mut host, lease) = open(&"\0".repeat(500));
    for bad in [
        hello(1023, 10),
        hello(1024, 3),
        frame(
            1,
            json!({"hello":{"features":2,"maxFrame":1024,"maxPage":8}}),
        ),
    ] {
        assert_eq!(
            send(&mut host, &lease, &bad)["rejected"]["code"],
            "incompatible"
        );
    }
    let welcome = send(&mut host, &lease, &hello(1024, MAX_PAGE));
    assert_eq!(
        welcome["welcome"],
        json!({"features":1,"maxFrame":1024,"maxPage":85,"revision":"0","lastEditId":"0"})
    );
    assert_eq!(
        send(&mut host, &lease, &hello(2048, 4))["rejected"]["code"],
        "alreadyNegotiated"
    );
    let page = host.handle(&lease, &snapshot(0, 0)).unwrap();
    assert!(page.len() <= 1024);
    assert_eq!(
        serde_json::from_slice::<Value>(&page).unwrap()["body"]["page"]["text"],
        "\0".repeat(85)
    );
    let request = edit(1, 0, 0, 0, &"x".repeat(1024));
    assert_eq!(host.handle(&lease, &request), Err(Fault::FrameLimit));
    assert_eq!(
        Request::decode(&request, MAX_FRAME).unwrap().encode(1024),
        Err(Fault::FrameLimit)
    );
}

#[test]
fn malformed_truncated_and_oversized_frames_fail_closed() {
    let (mut host, lease) = ready("untouched");
    let good = edit(1, 0, 0, 1, "[\"\\]界");
    let s = String::from_utf8(good.clone()).unwrap();
    for cut in 0..good.len() {
        assert_eq!(host.handle(&lease, &good[..cut]), Err(Fault::Malformed));
    }
    for bad in [
        s.replace("\"1\"", "1"),
        s.replace("\"1\"", "\"01\""),
        s.replace("\"1\"", "\"18446744073709551616\""),
        s.replace("\"v\":1", "\"v\":1,\"v\":1"),
        s.replace("\"text\":", "\"text\":\"X\",\"text\":"),
        s.replace("\"start\":0", "\"start\":-1"),
        s.replace("\"edit\"", "\"deleteFile\""),
        s.replace("\"end\":1", "\"end\":1,\"path\":\"../outside\""),
        s.replace("\"body\":", "\"client\":3,\"body\":"),
        format!("{s}{{}}"),
        "{".repeat(5000),
        r#"{"v":1,"session":"11","doc":"7","id":"1","body":{"edit":["0",0,1,"x"]}}"#.into(),
    ] {
        assert_eq!(
            host.handle(&lease, bad.as_bytes()),
            Err(Fault::Malformed),
            "{bad}"
        );
    }
    assert_eq!(host.handle(&lease, &[0xff]), Err(Fault::Malformed));
    assert_eq!(
        host.handle(&lease, &vec![0; MAX_FRAME + 1]),
        Err(Fault::FrameLimit)
    );
    assert_eq!(
        host.handle(&lease, s.replace("\"v\":1", "\"v\":2").as_bytes()),
        Err(Fault::UnsupportedVersion)
    );
    assert_eq!(
        send(&mut host, &lease, &snapshot(0, 0))["page"]["text"],
        "untouched"
    );
    assert_eq!(send(&mut host, &lease, &good)["ack"]["revision"], "1");
}

#[test]
fn pages_preserve_utf8_crlf_and_detect_intervening_edits() {
    let original = "abc\r\n界🦀e\u{301}";
    let (mut host, lease) = open(original);
    send(&mut host, &lease, &hello(MAX_FRAME, 4));
    let mut all = String::new();
    while all.len() < original.len() {
        let response = send(&mut host, &lease, &snapshot(0, all.len()));
        let page = &response["page"];
        assert_eq!(
            page["hash"],
            ContentHash::compute(original.as_bytes()).to_hex()
        );
        assert_eq!(page["total"], original.len());
        let chunk = page["text"].as_str().unwrap();
        assert!(!chunk.is_empty() && chunk.len() <= 4 && !chunk.ends_with('\r'));
        all.push_str(chunk);
    }
    assert_eq!(all, original);
    for offset in [4, 6, 9, 100] {
        assert_eq!(
            send(&mut host, &lease, &snapshot(0, offset))["rejected"]["code"],
            "invalidRange"
        );
    }
    for (idx, (start, end)) in [(4, 4), (5, 6), (9, 10), (1, 0), (0, usize::from(u16::MAX))]
        .into_iter()
        .enumerate()
    {
        assert_eq!(
            send(&mut host, &lease, &edit(idx as u64 + 1, 0, start, end, ""))["rejected"]["code"],
            "invalidRange"
        );
    }
    assert_eq!(
        send(&mut host, &lease, &edit(6, 0, 0, 3, "x"))["ack"]["revision"],
        "1"
    );
    assert_eq!(
        send(&mut host, &lease, &snapshot(0, 3))["rejected"]["code"],
        "staleRevision"
    );
    assert_eq!(
        send(&mut host, &lease, &snapshot(1, 0))["page"]["hash"],
        ContentHash::compute("x\r\n界🦀e\u{301}".as_bytes()).to_hex()
    );
}

#[test]
fn lost_ack_retry_survives_reconnect_and_fences_old_connection() {
    let (mut host, old) = ready("");
    let id = 9_007_199_254_740_993;
    let request = edit(id, 0, 0, 0, "🙂");
    let lost = host.handle(&old, &request).unwrap();
    host.disconnect(&old).unwrap();
    let next = host.connect(&Adapter(Some(OWNER))).unwrap();
    assert_eq!(host.handle(&old, &request), Err(Fault::Fenced));
    assert_eq!(host.disconnect(&old), Err(Fault::Fenced));
    assert_eq!(
        send(&mut host, &next, &request)["rejected"]["code"],
        "helloRequired"
    );
    assert_eq!(
        send(&mut host, &next, &hello(4096, 32))["welcome"]["lastEditId"],
        id.to_string()
    );
    assert_eq!(host.handle(&next, &request).unwrap(), lost);
    assert_eq!(Reply::decode(&lost, 4096).unwrap().id, id.to_string());
    assert_eq!(
        send(&mut host, &next, &edit(id, 1, 0, 0, "y"))["rejected"]["code"],
        "idReused"
    );
    let stale = edit(id + 1, 0, 0, 0, "x");
    let rejection = host.handle(&next, &stale).unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&rejection).unwrap()["body"]["rejected"],
        json!({"code":"staleRevision","revision":"1"})
    );
    assert_eq!(
        send(&mut host, &next, &edit(u64::MAX, 1, 4, 4, "!"))["ack"]["revision"],
        "2"
    );
    assert_eq!(host.handle(&next, &stale).unwrap(), rejection);
    assert_eq!(host.handle(&next, &request).unwrap(), lost);
    assert_eq!(
        send(&mut host, &next, &snapshot(2, 0))["page"]["text"],
        "🙂!"
    );
}

#[test]
fn eviction_by_count_or_bytes_never_reapplies_old_ids() {
    for (count, size) in [(REPLAY_ENTRIES + 1, 1), (3, MAX_FRAME - 256)] {
        let (mut host, lease) = ready("");
        let first = edit(1, 0, 0, 0, &"a".repeat(size));
        for i in 0..count {
            let rev = i as u64;
            let bytes = edit(
                rev + 1,
                rev,
                0,
                if i == 0 { 0 } else { size },
                &"a".repeat(size),
            );
            assert_eq!(
                send(&mut host, &lease, &bytes)["ack"]["revision"],
                (rev + 1).to_string()
            );
        }
        assert_eq!(
            send(&mut host, &lease, &first)["rejected"]["code"],
            "replayExpired"
        );
        assert_eq!(
            send(&mut host, &lease, &edit(1, count as u64, 0, 0, "!"))["rejected"]["code"],
            "replayExpired"
        );
    }
}

#[test]
fn document_cap_is_checked_before_mutation() {
    assert!(matches!(
        Authority::new(OWNER, "a".repeat(MAX_DOCUMENT + 1)),
        Err(Fault::DocumentLimit)
    ));
    let (mut host, lease) = ready(&"a".repeat(MAX_DOCUMENT));
    assert_eq!(
        send(&mut host, &lease, &edit(1, 0, 0, 0, "!"))["rejected"]["code"],
        "documentLimit"
    );
    assert_eq!(
        send(&mut host, &lease, &edit(2, 0, 0, 1, "b"))["ack"]["revision"],
        "1"
    );
}

#[test]
fn deterministic_offset_trace_matches_string_oracle() {
    let mut oracle = String::from("a\r\n界🦀e\u{301}");
    let (mut host, lease) = ready(&oracle);
    let mut rev = 0;
    let mut seed = 0x8172_5254_u32;
    let mut draw = |bound| {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        seed as usize % bound
    };
    for id in 1..=400 {
        let start = draw(oracle.len() + 2);
        let end = if id % 2 == 0 {
            start
        } else {
            draw(oracle.len() + 2)
        };
        let text = ["\r", "\n", "界", "🙂", "", "e\u{301}"][draw(6)];
        let boundary = |pos: usize| {
            oracle.is_char_boundary(pos)
                && !(oracle[..pos].ends_with('\r') && oracle[pos..].starts_with('\n'))
        };
        let valid = start <= end && boundary(start) && boundary(end);
        let bytes = edit(id, rev, start, end, text);
        let result = send(&mut host, &lease, &bytes);
        if valid {
            oracle.replace_range(start..end, text);
            rev += 1;
            assert_eq!(result["ack"]["revision"], rev.to_string());
        } else {
            assert_eq!(result["rejected"]["code"], "invalidRange");
        }
        assert_eq!(send(&mut host, &lease, &bytes), result);
        assert_eq!(
            send(&mut host, &lease, &snapshot(rev, 0))["page"]["text"],
            oracle
        );
    }
}

#[test]
fn dropped_lease_releases_writer_but_not_authorization_or_negotiation() {
    let (mut host, lease) = ready("abc");
    drop(lease);
    assert!(matches!(host.connect(&Adapter(None)), Err(Fault::Denied)));
    let fresh = host.connect(&Adapter(Some(OWNER))).unwrap();
    assert_eq!(
        send(&mut host, &fresh, &snapshot(0, 0))["rejected"]["code"],
        "helloRequired"
    );
    let welcome = send(
        &mut host,
        &fresh,
        &hello(usize::from(u16::MAX) * 20, MAX_PAGE * 2),
    );
    assert_eq!(welcome["welcome"]["maxFrame"], MAX_FRAME);
    assert_eq!(welcome["welcome"]["maxPage"], MAX_PAGE);
    let invalid = frame(1, json!({"snapshot":{"baseRev":"01","offset":0}}));
    assert_eq!(
        send(&mut host, &fresh, &invalid)["rejected"]["code"],
        "invalidRevision"
    );
}

#[test]
fn documented_transcript_round_trips_through_authority() {
    let (mut host, lease) = open("");
    let guide = include_str!("../../../docs/remote-protocol.md");
    let mut lines = guide.lines().skip_while(|line| *line != "```jsonl").skip(1);
    for _ in 0..3 {
        let request = lines.next().unwrap().as_bytes();
        let response = host.handle(&lease, request).unwrap();
        assert_eq!(response, lines.next().unwrap().as_bytes());
        Reply::decode(&response, 4096).unwrap();
    }
    assert_eq!(lines.next(), Some("```"));
}

#[test]
fn host_document_cap_rejects_without_mutation_and_preserves_replay() {
    assert!(matches!(
        Authority::with_document_limit(OWNER, "ab".into(), 1),
        Err(Fault::DocumentLimit)
    ));
    assert!(matches!(
        Authority::with_document_limit(OWNER, "".into(), MAX_DOCUMENT + 1),
        Err(Fault::DocumentLimit)
    ));
    let mut host = Authority::with_document_limit(OWNER, "a".into(), 4).unwrap();
    let lease = host.connect(&Adapter(Some(OWNER))).unwrap();
    send(&mut host, &lease, &hello(MAX_FRAME, MAX_PAGE));
    let rejected = edit(2, 0, 1, 1, "🦀");
    let reply = send(&mut host, &lease, &rejected);
    assert_eq!(reply["rejected"]["code"], "documentLimit");
    assert_eq!(send(&mut host, &lease, &rejected), reply);
    assert_eq!(
        send(&mut host, &lease, &snapshot(0, 0))["page"]["text"],
        "a"
    );
    assert_eq!(
        send(&mut host, &lease, &edit(3, 0, 0, 1, "🦀"))["ack"]["revision"],
        "1"
    );
    assert_eq!(
        send(&mut host, &lease, &snapshot(1, 0))["page"]["text"],
        "🦀"
    );
}
