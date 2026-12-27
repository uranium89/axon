# Remote protocol v1 · headless preview (#54, part of #17)

One synchronous Authority owns one in-memory axon-core Document. No listener, files, paths, subprocesses, persistence, credential handling or browser session. Exercise the adapter-facing API with `cargo test --locked -p axon-protocol --test protocol`. The same library compiles for wasm32-unknown-unknown. Axon's web application does not import it yet.

## Boundary and lifecycle

1. A trusted host chooses a fresh session ID for this authority lifetime, binds one client and one document, and supplies UTF-8 text to Authority::new. Never reuse a session after restart. Prevent multiple authorities for one writable workspace. History is disabled in this preview.
2. Only trusted application code implements TrustedAdapter. It must authenticate the connection, validate origin and permissions, and supply the matching Binding from verified state. Session, client and document numbers are routing labels. None authorize access. A malicious adapter is outside this boundary.
3. Call connect once per authorized connection. It rejects missing or different grants and simultaneous writers. Keep the returned non-serializable Lease local. The authority checks its identity before parsing any request. Pass complete frame bytes to handle serially. Deliver the entire returned frame or treat delivery as ambiguous.
4. On loss, expiry or revocation, stop dispatch and disconnect that lease. A delayed old disconnect cannot revoke the new lease. Dropping the lease also releases the writer. Reconnect requires a fresh grant and hello. Only document state and edit replay state persist across connections in this authority.
5. The adapter must bound input **before** allocation, enforce one in-flight operation, cap queues, time and rate, cancel incomplete frames, and avoid logging text or grants. No built-in timers, streaming reassembly or network security are provided.

## Wire contract

One UTF-8 JSON object per message. Required fields only, no duplicates, positional arrays, unknown commands or trailing messages. Request::decode and Reply::decode check structure, envelope IDs, version and size. The authority also checks negotiation, binding and operation semantics. A future client must correlate replies and validate page continuity before use.

The envelope has numeric v=1, session, doc, id and a body with exactly one operation key. IDs and revisions use canonical unsigned 64-bit decimal **strings** to preserve values above JavaScript's exact integer range. No signs, whitespace or leading zeros. Request id must be positive. Offsets, byte limits and feature masks are unsigned 32-bit JSON integers. Replies echo the exact session, document and request ID. Unlike the illustrative architecture sketch, v1 supports one replacement per edit.

Example transcript for an empty document. Each line is an independent frame, alternating request and response.

```jsonl
{"v":1,"session":"11","doc":"7","id":"1","body":{"hello":{"features":1,"maxFrame":4096,"maxPage":256}}}
{"v":1,"session":"11","doc":"7","id":"1","body":{"welcome":{"features":1,"maxFrame":4096,"maxPage":256,"revision":"0","lastEditId":"0"}}}
{"v":1,"session":"11","doc":"7","id":"2","body":{"edit":{"baseRev":"0","start":0,"end":0,"text":"界"}}}
{"v":1,"session":"11","doc":"7","id":"2","body":{"ack":{"revision":"1"}}}
{"v":1,"session":"11","doc":"7","id":"3","body":{"snapshot":{"baseRev":"1","offset":0}}}
{"v":1,"session":"11","doc":"7","id":"3","body":{"page":{"revision":"1","hash":"e89b8e5fa2ab010e2bf4d9245b9e0fc2dbd5213500605240ec8a768cbdbd96f2","offset":0,"total":3,"text":"界"}}}
```

- **Hello** must be first. Bit 0 (edit) required, extra offered bits ignored. The host accepts one hello and selects frame bytes up to 1 MiB (minimum offer 1,024). Max page counts raw UTF-8 bytes, minimum 4. Selected page is the smallest of the offer, 65,536 and floor((frame − 512) / 6). This reserves room for bounded envelope fields and worst-case JSON escapes. The pre-handshake cap is 1 MiB. Outbound serialization stops at the cap.
- **Snapshot** requires the current baseRev. Begin at offset 0, advance by UTF-8 byte length of text and finish at total. Each page ends on a scalar boundary outside CRLF. Empty text at total is valid. Verify one revision, offsets, total and lowercase SHA-256 over the assembled bytes using the existing ContentHash convention. This digest is for consistency only. The first page after mutation hashes a temporary full copy of at most 20 MiB, then caches the digest. Restart paging on any mismatch.
- **Edit** uses a half-open byte range in the confirmed base revision. Equal endpoints insert, empty text deletes. The result may not exceed 20 MiB. Reject invalid scalar or CRLF boundaries and stale bases before mutation. One successful Origin::Remote transaction advances the revision once, including a no-op. An ack confirms memory only. No disk save has occurred.

## Retry and recovery

Use strictly increasing edit IDs within the binding. Hello and snapshot IDs are correlation-only. Validate the welcome revision and lastEditId (0 initially). Keep each unresolved edit's exact serialized bytes. A well-formed, authorized edit after hello consumes its new ID even on a semantic rejection. The latest 32 outcomes are retained subject to a second FIFO limit of 2 MiB of request bytes. Only small ack or rejection frames are retained alongside them. No snapshot bodies enter replay storage.

After losing a reply, reconnect to the same authority and retry only the identical frame within the negotiated limit. A retained match returns the original response including its historical revision. Never roll back a newer confirmed baseline. A changed byte, even whitespace, gives idReused. Lower or equal IDs outside the window, including skipped IDs, give replayExpired. The high-water mark survives eviction. At maximum ID, establish a new authority only after reconciliation. If the session changed, replay expired, or the old frame no longer fits, keep local pending text and compare a fresh snapshot before explicit conflict resolution. No blind resubmission under a new ID.

| Failure | Handling |
|---|---|
| Fault::Denied, Busy, Fenced | No wire reply or document information. Stop dispatch and recheck access. |
| Fault::Malformed, UnsupportedVersion, FrameLimit | Reject the entire frame. Do not echo parser input. Require a supported complete frame. |
| Fault::DocumentLimit | Reject oversized initial state. |
| rejected body with code and revision | helloRequired, alreadyNegotiated or incompatible require handshake review. staleRevision, invalidRevision, invalidRange, documentLimit, revisionExhausted, idReused and replayExpired preserve the document. Keep drafts editable and offer review. |

## Remaining gates

The ten integration tests exercise the byte entry point, including truncation, malformed Unicode, escaped data, foreign leases, competing writers, partial delivery simulated by a lost ack, count and byte eviction, and a 400-step offset oracle. The limits bound payloads, not total RSS. Core edit inverse construction, rope storage, JSON decoding and hashing have temporary costs. Add adapter backpressure and resource measurements before exposure.

M4.1 still needs a real trusted host and authentication lifecycle. M4.2 needs durable reconnect policy, safe paths, process isolation and SSH guidance. M4.3 needs speculative reconciliation, keyboard, clipboard and IME UX. M4.4 needs TLS, origin and CSRF enforcement, actual transport fragmentation, browser isolation and end-to-end latency tests. Do not expose this preview as a service.
