//! Reproducible bounded mutation corpus, not coverage-guided fuzzing.
use axon_core::DocumentId;
use axon_protocol::*;
use serde_json::json;

const OWNER: Binding = Binding {
    session: 11,
    client: 3,
    document: DocumentId(7),
};
const ORIGINAL: &str = "a\r\n界🦀e\u{301}";
const SEED: u64 = 0xa31d_2026_1227_0128;
const CASES: usize = 1024;

struct Adapter;
impl TrustedAdapter for Adapter {
    fn authorized_writer(&self) -> Option<Binding> {
        Some(OWNER)
    }
}

fn draw(seed: &mut u64) -> usize {
    *seed ^= *seed << 13;
    *seed ^= *seed >> 7;
    *seed ^= *seed << 17;
    *seed as usize
}

fn mutated(seed: &mut u64, base: &[u8], case: usize) -> Vec<u8> {
    if case % 8 == 0 {
        return base.to_vec();
    }
    if case % 4 == 0 {
        let len = draw(seed) % 256;
        return (0..len).map(|_| draw(seed) as u8).collect();
    }
    let mut out = base.to_vec();
    for _ in 0..1 + draw(seed) % 5 {
        let n = draw(seed) % (out.len() + 1);
        match draw(seed) % 3 {
            0 if n < out.len() => {
                out[n] = draw(seed) as u8;
            }
            1 if n < out.len() => {
                out.remove(n);
            }
            _ => out.insert(n, draw(seed) as u8),
        }
    }
    out
}

fn frame(id: u64, body: serde_json::Value) -> Vec<u8> {
    serde_json::to_vec(&json!({"v":1,"session":"11","doc":"7","id":id.to_string(),"body":body}))
        .unwrap()
}

fn ready_authority() -> (Authority, Lease) {
    let mut host = Authority::new(OWNER, ORIGINAL.into()).unwrap();
    let lease = host.connect(&Adapter).unwrap();
    let hello = frame(
        1,
        json!({"hello":{"features":1,"maxFrame":MAX_FRAME,"maxPage":MAX_PAGE}}),
    );
    assert!(matches!(
        Reply::decode(&host.handle(&lease, &hello).unwrap(), MAX_FRAME)
            .unwrap()
            .body,
        Outcome::Welcome { .. }
    ));
    (host, lease)
}

fn canonical_reply(bytes: &[u8]) -> Reply {
    let reply = Reply::decode(bytes, MAX_FRAME).unwrap();
    let encoded = reply.encode(MAX_FRAME).unwrap();
    assert_eq!(
        Reply::decode(&encoded, MAX_FRAME)
            .unwrap()
            .encode(MAX_FRAME)
            .unwrap(),
        encoded
    );
    reply
}

#[test]
fn request_mutations_preserve_authority_or_match_string_oracle() {
    let mut seed = SEED;
    let valid = [
        frame(
            2,
            json!({"edit":{"baseRev":"0","start":3,"end":6,"text":"[\\\"\\\\]界"}}),
        ),
        frame(
            2,
            json!({"edit":{"baseRev":"0","start":0,"end":0,"text":"x"}}),
        ),
        frame(2, json!({"snapshot":{"baseRev":"0","offset":0}})),
        frame(
            2,
            json!({"edit":{"baseRev":"0","start":2,"end":3,"text":""}}),
        ),
    ];
    let (_other, foreign) = ready_authority();
    let (mut accepted, mut refused) = (0, 0);
    for case in 0..CASES {
        let bytes = mutated(&mut seed, &valid[(case / 8) % valid.len()], case);
        let (mut host, lease) = ready_authority();
        assert_eq!(
            host.handle(&foreign, &bytes),
            Err(Fault::Fenced),
            "case {case}"
        );
        let decoded = Request::decode(&bytes, MAX_FRAME);
        if let Ok(request) = &decoded {
            let encoded = request.encode(MAX_FRAME).unwrap();
            assert_eq!(
                Request::decode(&encoded, MAX_FRAME)
                    .unwrap()
                    .encode(MAX_FRAME)
                    .unwrap(),
                encoded,
                "case {case}"
            );
        }
        let mut oracle = ORIGINAL.to_owned();
        let mut rev = 0;
        match (decoded, host.handle(&lease, &bytes)) {
            (Err(expected), Err(actual)) => {
                assert_eq!(actual, expected, "case {case}");
                refused += 1;
            }
            (Ok(request), Err(actual)) => {
                assert_eq!(actual, Fault::Denied, "case {case}");
                assert!(request.session != "11" || request.doc != "7", "case {case}");
                refused += 1;
            }
            (Ok(request), Ok(response)) => {
                let reply = canonical_reply(&response);
                assert_eq!(reply.id, request.id, "case {case}");
                assert_eq!(reply.session, request.session);
                assert_eq!(reply.doc, request.doc);
                if let Outcome::Ack { revision } = reply.body {
                    let Command::Edit {
                        base_rev,
                        start,
                        end,
                        text,
                    } = request.body
                    else {
                        panic!("non-edit ack at case {case}")
                    };
                    assert_eq!(base_rev, "0");
                    assert_eq!(revision, "1");
                    let (a, b) = (start as usize, end as usize);
                    assert!(
                        a <= b
                            && b <= oracle.len()
                            && oracle.is_char_boundary(a)
                            && oracle.is_char_boundary(b),
                        "case {case}"
                    );
                    assert!(
                        [a, b]
                            .iter()
                            .all(|&p| !(oracle[..p].ends_with('\r')
                                && oracle[p..].starts_with('\n'))),
                        "case {case}"
                    );
                    oracle.replace_range(a..b, &text);
                    rev = 1;
                    accepted += 1;
                } else {
                    refused += 1;
                }
            }
            (Err(_), Ok(_)) => panic!("malformed request accepted at case {case}"),
        }
        let snapshot = frame(
            1,
            json!({"snapshot":{"baseRev":rev.to_string(),"offset":0}}),
        );
        let Outcome::Page { revision, text, .. } =
            canonical_reply(&host.handle(&lease, &snapshot).unwrap()).body
        else {
            panic!("snapshot failed at case {case}")
        };
        assert_eq!(revision, rev.to_string(), "case {case}");
        assert_eq!(text, oracle, "case {case}");
    }
    assert!(accepted > 0 && refused > 0);
    eprintln!("wire request mutation seed={SEED:x}, cases={CASES}, edits={accepted}, non-edits/refusals={refused}");
}

fn ready_replica() -> (Replica, Authority, Lease) {
    let mut replica = Replica::new(OWNER);
    let mut host = Authority::new(OWNER, ORIGINAL.into()).unwrap();
    let lease = host.connect(&Adapter).unwrap();
    let hello = replica.hello(OWNER, MAX_FRAME, MAX_PAGE).unwrap();
    replica
        .receive(&host.handle(&lease, &hello).unwrap())
        .unwrap();
    while replica.state() == ReplicaState::Snapshot {
        let request = replica.next_page().unwrap();
        replica
            .receive(&host.handle(&lease, &request).unwrap())
            .unwrap();
    }
    assert_eq!(replica.state(), ReplicaState::Ready);
    (replica, host, lease)
}

#[test]
fn ack_mutations_never_replace_later_local_typing() {
    let mut seed = SEED ^ 0x9b;
    let (mut accepted, mut refused) = (0, 0);
    let predicted = format!("{ORIGINAL}!");
    let later = format!("{predicted} later");
    for case in 0..CASES {
        let (mut replica, mut host, lease) = ready_replica();
        replica.set_draft(predicted.clone()).unwrap();
        let request = replica.edit(ORIGINAL.len()..ORIGINAL.len(), "!").unwrap();
        replica.set_draft(later.clone()).unwrap();
        let ack = host.handle(&lease, &request).unwrap();
        let bytes = mutated(&mut seed, &ack, case);
        if let Ok(reply) = Reply::decode(&bytes, MAX_FRAME) {
            let encoded = reply.encode(MAX_FRAME).unwrap();
            assert_eq!(
                Reply::decode(&encoded, MAX_FRAME)
                    .unwrap()
                    .encode(MAX_FRAME)
                    .unwrap(),
                encoded
            );
        }
        let outcome = replica.receive(&bytes);
        assert_eq!(replica.draft(), later, "case {case}");
        let confirmed = replica.confirmed().unwrap();
        if outcome.is_ok() {
            accepted += 1;
            assert_eq!(confirmed.revision(), 1, "case {case}");
            assert_eq!(confirmed.text(), predicted, "case {case}");
            assert_eq!(replica.state(), ReplicaState::Ready, "case {case}");
        } else {
            refused += 1;
            assert_eq!(confirmed.revision(), 0, "case {case}");
            assert_eq!(confirmed.text(), ORIGINAL, "case {case}");
        }
    }
    assert!(accepted > 0 && refused > 0);
    eprintln!(
        "wire ACK mutation seed={:x}, cases={CASES}, accepted={accepted}, refused={refused}",
        SEED ^ 0x9b
    );
}
