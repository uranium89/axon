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

## Replica preview (#56)

The transport-neutral `Replica` has an independently editable draft and a
read-only confirmed snapshot (session, revision, UTF-8 text). Its states are
disconnected, negotiating, snapshot, ready, awaiting edit, retry available, and
explicit conflict. The trusted adapter supplies the connection binding; it
must fence delivery across connections and enforce deadlines and bounded input
before buffering. Nothing in the replica authenticates the peer.

- `hello` proposes limits, then `next_page` requests one contiguous page at a
  time until the full revision and SHA-256 verify. Partial, malformed, changed,
  oversized or split-CRLF snapshots never replace the confirmed baseline.
- `set_draft` stores bounded local text, even while waiting. `edit` verifies
  that one replacement of the confirmed text produces the current draft,
  retains its exact frame, and waits for one correlated ACK. The draft may
  continue to change while an edit is in flight. An ACK advances only the
  confirmed text and revision; it cannot replace later typing.
- After loss, call `disconnect`, reconnect and finish a full verified snapshot.
  An exact retry is offered only for the same binding, compatible frame limit,
  and an unchanged base or the precise expected post-edit snapshot with the
  matching high-water mark. A higher high-water mark, changed authority,
  incompatible size, rejected retry, or divergent snapshot requires explicit
  review. Retry returns the original bytes and ID; it is never automatic.
- Conflict review is available only with a full verified snapshot. Choose
  `KeepDraft` to retain the text for a new explicit edit, or `UseConfirmed` to
  discard it intentionally. Neither action sends a frame. A correlated
  malformed/rejected response requires reconnect before any further edit.
  A late reply with unrelated routing/ID is ignored with an error.
- This preview keeps bounded complete strings (baseline, draft, speculative
  prediction, partial snapshot) and one serialized request. Peak allocation
  is therefore several times the 20 MiB document cap; draft replacement is
  not a per-keystroke performance promise. Transport cancellation, durable
  recovery, actual browser UI and authentication remain open under #17.

Verification: `cargo test --locked -p axon-protocol --test replica`, including
real in-memory Authority interactions, reconnect with both delivered and lost
requests, exact retry, later typing, malformed pages, replay eviction and
session replacement. WASM compilation is not a browser transport test.

## Candidate transport approval (not implemented)

Reviewed 2026-12-27. Prefer a native-only adapter crate using a maintained
HTTP/WebSocket stack, not a new wire parser or a home-grown credential system.
The portable protocol/replica remains unchanged and must stay WASM-compatible.

| Candidate pin | Purpose and scope | Declared license / minimum Rust |
|---|---|---|
| [axum 0.8.9](https://docs.rs/crate/axum/0.8.9) | HTTP/1 and WebSocket upgrade; disable defaults and select `http1`, `tokio`, `ws` | MIT / 1.80 |
| [Tokio 1.55.0](https://docs.rs/crate/tokio/1.55.0) | Native listener, one bounded task/queue per authorized connection, timeouts; `rt`, `net`, `sync`, `time`, `macros` | MIT / 1.85 |
| [rustls 0.23.49](https://github.com/rustls/rustls/tree/v/0.23.49) | Optional later native TLS, not required if an approved TLS terminator supplies it | Apache-2.0 OR ISC OR MIT / 1.71 |

Versions were checked against the non-yanked stable records in the official
crates.io sparse index ([axum](https://index.crates.io/ax/um/axum),
[Tokio](https://index.crates.io/to/ki/tokio),
[rustls](https://index.crates.io/ru/st/rustls)); licenses against tagged upstream
manifests. All three declared MSRVs fit Axon's pinned compiler. These are
candidate pins, not a resolved dependency graph or security clearance.

Expected axum/Tokio transitive scope includes axum-core, hyper/hyper-util,
http/http-body, tower/tower-service, futures-util, tokio-tungstenite/tungstenite,
bytes, mio, socket2, target-specific libc/Windows support and WebSocket
handshake primitives. No native TLS/crypto provider, compression, full Tokio
feature set, OAuth/OIDC client or extra JSON stack should be pulled in without
separate scope review. If in-process TLS is chosen, audit its actual selected
crypto backend and build dependencies; the rustls default is not blanket
approval. Resolve a candidate lockfile and compare exact target-specific
transitives, checksums, licenses, MSRVs, advisories and WASM exclusions before
any dependency approval/merge. No candidate crates were downloaded or added
to the workspace in this PR.

Security boundary: bind only to loopback (or owner-controlled local IPC), use
a separately approved, configured authenticated SSH tunnel or TLS reverse
proxy with established identity/session middleware, verify the principal and
document grant before upgrade, and enforce strict same-origin policy for
browsers. SSH encryption alone does not establish the browser origin. Untrusted
client forwarding headers must not confer identity; a protected proxy-to-host
boundary and explicit revocation/expiry are mandatory. Do not design a custom
token signing or password scheme. Choose the actual identity provider and
validate its session lifecycle before enabling a listener. The
[WebSocketUpgrade API](https://docs.rs/axum/0.8.9/axum/extract/ws/struct.WebSocketUpgrade.html)
provides configurable message/frame and write-buffer bounds; set explicit
limits before accepting any payload rather than relying on its larger defaults.
Test fragmentation, oversized messages, backpressure, invalid origin,
unauthorized/expired/revoked sessions, disconnect/lease fencing, and TLS
configuration on a private host. No unauthenticated listener or public
deployment is authorized here.

## Private WebSocket transport test harness (#68)

Owner approved Axum 0.8.9, Tokio 1.55.0 and necessary crates.io dependencies
for private transport tests on 2026-12-27. The new `axon-server` crate is
**test-only**: native target dev-dependencies, no public router, executable,
CLI listener or production connection API. Unit tests create an ephemeral
IPv4 loopback listener; they never bind a wildcard or public address.
The mock peer uses the same resolved WebSocket stack (tokio-tungstenite
0.29.0, futures-util 0.3.34), without TLS or provider features.

The fixture itself supplies a synthetic `TrustedAdapter` grant; matching
Origin, Host and the single exact `axon.v1` subprotocol are independent
upgrade requirements, not authentication. Missing/wrong grants and
wrong/duplicate Origin, Host or protocol are refused before document data.
The authority's one-live-writer lease is obtained before upgrading. A
second writer gets a fixed denial. The WebSocket library caps frame and
reassembled message size at 1 MiB, with mask validation and a bounded
write buffer (1 MiB + 4 KiB). The negotiated smaller protocol cap is
enforced by Authority before application JSON decode; global WebSocket
reassembly, not dynamically negotiated allocation, remains capped at 1 MiB.
One text/binary message is dispatched serially, then its bounded JSON
reply is sent; there is no application message queue. Control frames,
malformed messages and transport failures have no edit capability. Each
connection has bounded message count (256 in test harness), idle/send
deadlines and a total lifetime. Disconnect explicitly fences the lease;
dropping it also releases the writer. The fixture uses small documents,
not a production worker/resource benchmark.

Actual native loopback tests exercise same-session replay with exact bytes
and later draft retention, invalid grant/missing/foreign origin, Host
and protocol denials and competing writers, library-managed fragmentation
before dispatch, global frame and message limits, negotiated caps and
worst-case escaped JSON reply, malformed/foreign requests, idle deadlines,
bounded dispatch count, and listener shutdown. Tests simulate a lost ACK
by receiving but deliberately not delivering it to Replica. No real
credentials are used. Running this harness does not authenticate a human,
establish trusted proxy identity, demonstrate TLS or enforce host
filesystem/process isolation. The whole adapter is compiled only for
native tests, not as an unauthenticated service ready for deployment.

### Dependency evidence

`Cargo.lock` adds 49 registry packages, all from crates.io; previously
locked external package versions and checksums remain unchanged. Direct
pins as approved; tokio-tungstenite and futures-util are already mandatory
transitives reused by the client tests, pinned to their resolved versions.
No Rustls or TLS backend. The WebSocket SHA-1 dependency is for the
protocol upgrade handshake, not identity authentication.

All 49 new archive SHA-256 values matched the official Cargo.lock
checksums. Declared MSRV for 35 of the new packages is ≤ 1.101.0 (14 do
not declare MSRV; compilation is actual evidence on the selected target).
All new license declarations reviewed, generally MIT/Apache-2.0 permissive
options, including matchit MIT AND BSD-3-Clause and zerocopy BSD-2-Clause
OR Apache-2.0 OR MIT. Target-only r-efi has MIT OR Apache-2.0 OR
LGPL-2.1-or-later declaration but no bundled license text; it is absent
from the Linux/MSVC test, Linux CLI and WASM web graphs and remains
manifest-only, not distribution clearance. No GPL-only or LGPL-only
dependency was selected. [OSV](https://osv.dev/) batch query on 2026-12-27
(`POST https://api.osv.dev/v1/querybatch`, package ecosystem `crates.io`,
name and exact version for each of the 49) returned no advisories; this
is a point-in-time check, not a security guarantee. Exact per-package
checksum, SPDX, MSRV declaration, selected target flags and advisory
result are recorded in [transport-dependencies.csv](transport-dependencies.csv).

The lock/license inventory and notices were regenerated from cached
archives, adding Linux and Windows/MSVC server-test columns; previously
manifest-only entries with verified archives were upgraded. Current
161 external entries: 158 checksum/notice-verified, 3 target-only
manifest-only gaps (r-efi and two winapi GNU architecture packages).
All selected Linux CLI/WASM web/Linux and MSVC harness graphs have
archive evidence; server deps do not enter the browser web graph.
These remain draft compliance notices, not legal or release clearance.
Real authentication, private host/proxy boundary, TLS, browser runtime,
process/filesystem containment and resource measurements remain open
under #17. No public deployment, access changes or extra provider
credentials were initiated.

## Linux workspace read boundary (#70)

The read capability in `axon-server::workspace` is a Linux-only host
primitive, not wired to the WebSocket harness or a public API endpoint.
The **trusted supervisor** supplies a directory descriptor (not a client
pathname), after selecting a workspace in a private mount/user namespace.
The descriptor pins the workspace identity; renaming/replacing its original
pathname cannot redirect reads. Logical paths must be relative UTF-8,
bounded to 1024 bytes, with no empty, dot or dot-dot components, controls,
backslashes or drive/stream colon syntax. Unicode names are supported.

For each request the Linux kernel's `openat2` resolves the entire path
beneath that descriptor with BENEATH, NO_SYMLINKS, NO_MAGICLINKS and
NO_XDEV. This excludes symlink and mount traversal, even in intermediate
components. No canonicalize/prefix check or fallback is allowed if the
kernel lacks support (Linux >=5.6 required). An O_PATH descriptor first
permits metadata inspection without opening a device or FIFO for I/O.
Only singly-linked regular files pass. A second lookup of the original name
would race, so the host opens the exact pinned inode through its own numeric
descriptor in a pinned, filesystem-type-checked procfs descriptor directory.
That procfs lookup is host-derived, not client input. It rechecks identity,
size, link count and modification/change times before reading and after.
Reads are bounded by the requested limit and an absolute 1 MiB cap; invalid
UTF-8/NUL-containing binary data is rejected. Returned text preserves BOM
and EOL and includes a hash. Errors do not expose host paths or OS messages.

The supervisor must control the mount namespace, procfs, root selection,
user permissions and workspace creation. Link-count checks reject common
hard-link escapes but cannot prove a file's prior provenance, nor detect
every hostile concurrent link mutation. Size/time checks detect observed
changes, not a transactional disk snapshot against adversarial writers.
A root moved after authorization still denotes that originally selected
directory. Use an isolated, sanitized workspace with no host secret mounts,
untrusted device nodes, outside hard links or untrusted mount control.
No host sandbox, authenticated routing, filesystem writes, disk atomicity,
save/recovery adapter, remote process launch, filesystem deadline, Windows
or macOS implementation is provided. Blocking read must be dispatched off
the UI/network event loop and separately supervised before integration.
Unsupported platforms have no workspace capability; never substitute the
ordinary terminal NativeFileSystem for this boundary.

Actual Linux temporary-fixture tests cover valid nested Unicode/BOM/CRLF,
empty files, invalid root/path/missing files, all symlinks (including those
inside the workspace), hard links, directory/FIFO, byte limits and binary/
invalid UTF-8, pinned-root replacement, and 400 symlink/regular swaps
against 2,000 concurrent reads, plus 300 intermediate directory/symlink
swaps against 1,500 reads. Snapshot Debug output redacts file bytes/hash.
The outside file is a synthetic canary;
no real host secrets or privileges are used. Bind-mount/device creation
is not exercised because those require privileged fixtures; the kernel
resolution flags and O_PATH checks are enforced regardless. Failed kernel
support is a failing Linux test, not a skipped green check.
See the versioned rustix [openat2 source](https://docs.rs/rustix/1.1.7/rustix/fs/fn.openat2.html).

Dependency decision: reuse rustix =1.1.7 with only std/fs features already
in the audited lock and a workspace-local axon-platform edge. The safe
rustix wrapper avoids app unsafe code; std path canonicalization cannot
provide kernel-enforced containment, and a new sandbox crate is not needed
for this limited read primitive. No new registry package/version/checksum,
downloads or license text. Rustix offers Apache-2.0 WITH LLVM-exception
OR Apache-2.0 OR MIT; existing third-party notices are retained. The direct
edge is Linux-only; selected Linux server graph inventory updated.
Rustix declares Rust 1.65 MSRV, below the pinned 1.101.0. On 2026-12-27 the
OSV exact-version batch for the three existing packages newly reachable
in the Linux server graph (rustix 1.1.7, linux-raw-sys 0.12.1, bitflags
2.13.2) returned no advisories. Cached archive checksums and notices were
rechecked offline. Windows server and WASM graphs did not change.

## Linux one-use local connection ticket (#84)

A trusted local host can now mint a **one-use opaque 256-bit** connection
ticket with Linux kernel CSPRNG (`rustix::rand::getrandom`, nonblocking and
bounded reads; no timestamp or other fallback). This is a scoped local
capability, not human identity, password storage, token signing, remote
authorization or TLS. The host must choose the correct authority and deliver
the secret out of band to the explicitly authorized local client. No mint
endpoint exists. Ticket life ≤120 seconds, connection grant life ≤600 seconds;
monotonic time, eight wrong/malformed attempts at most, server stores the
SHA-256 digest rather than plaintext and compares all digest bytes (not a
verified timing-side-channel guarantee). Valid admission consumes the ticket.
Minting a new one or revoking invalidates the prior grant. Grants are opaque,
non-clone connection-local objects and cannot move between gate instances.

The private loopback **test-only** WebSocket adapter can use this gate:
require the same exact Origin, Host and `axon.v1` subprotocol before upgrade;
one pending unauthenticated connection at a time with 3-second deadline;
first complete application message is the exact 64 ASCII ticket bytes
(text or binary). No cookie, URL, query string (any query is refused before upgrade), header,
reflected secret or protocol reply before admission. The portable Authority's binding comes
only from trusted local state; peer fields cannot assign a grant. Admit once,
connect the single authorized writer, then check the live grant immediately
before every Authority operation while holding the auth lock through the
mutation. Revocation/expiry prevents subsequent operations; data already
authorized and queued on a socket cannot be recalled. A denied peer receives
only connection close. Global reassembly remains capped at 1 MiB (including
the single pre-auth connection), not a dynamic 64-byte transport allocation.
An idle revoked connection closes on message/idle timeout; no automatic
refresh/reconnect or unauthenticated routing. Local owner issuance remains
outside this test listener.

Real native loopback tests exercise invalid origin, unauthenticated protocol
traffic, one pending auth slot and deadline, ticket replay, expiry and
rotation with an actual authorized connection, stale edit refusal and fresh
owner-ticket reconnect to unchanged state. Deterministic gate tests cover
wire validation, attempts, exact expiry, collision separation across gate
instances and revocation. No new registry package or lockfile change:
enable only the `rand` feature of the existing audited Linux rustix 1.1.7,
not a new dependency. Browser UX and trusted remote identity/TLS/proxy
remain separate gates; do not expose this test adapter as a service.

## Browser WASM replica preview (#86)

`axon-web` imports the existing portable `axon-protocol` Replica as one
workspace-local dependency, with previously locked serde/JSON transitive
packages now selected for WASM (updated audited target inventory, no new
registry package/version). The single-threaded JS/WASM bridge provides
bounded initialized input storage (≤1 MiB) and copied output (≤20 MiB),
no Rust raw pointer dereference, no retained JS memory view across calls.
The trusted JS adapter supplies binding and one-use ticket out of band.
A loopback-only test fixture serves static original HTML/JS + built WASM,
never the ticket or workspace in the HTTP response. Browser WebSocket
sends the ticket as the first application frame, then negotiates and
verifies paged snapshot via the same Replica. Exact replacement is derived
in Rust from confirmed UTF-8 bytes, preserving untouched CRLF; invalid
ranges fail, retained dirty draft is distinct from confirmed ACK. Explicit
UI byte-range form and keyboard focus are a limited DOM fallback, not GPUI.

The ignored native integration test runs in the existing WASM CI job only
when that target is selected. It launches preinstalled Chrome with its
sandbox enabled and a new temporary profile, uses a private DevTools pipe
(no debug TCP port), and hands the synthetic one-use ticket via stdin into
the browser's trusted runtime, not URL, header, HTML, cookie or logs. Actual
browser WebSocket denies unauthenticated and replayed tickets, obtains a
verified snapshot, dispatches a keyboard Enter on the focused Apply button,
and confirms exact Unicode/CRLF/revision. A fresh trusted local ticket and
native Replica independently re-read the actual server authority. Only
fixed outcome/stage is logged; no real files, user credentials, public
listener or deployment. Full editor input, browser reconnect/conflict UX,
cross-device performance, remote identity/TLS and GPU renderer remain open.

## Browser reconnect and lost ACK preview (#88)

The original DOM preview retains the same portable WASM Replica on a lost
connection; callbacks from any superseded WebSocket are fenced by the exact
socket identity. An out-of-band trusted local offer of a fresh ticket enables
an explicit Reconnect action only after closure, for the same configured
binding. No credential endpoint/URL/log/storage or automatic reconnect.
The new hello and full verified snapshot decide between RetryAvailable
(existing original immutable frame and ID) and Conflict. The UI exposes
separate keyboard Retry, Keep Draft and Use Confirmed actions; the last
requires explicit discard confirmation with Cancel initially focused. A
retained dirty draft is not a new edit or an automatic rebase. No disk save.

The real existing Chrome test suite additionally runs a synthetic native
fixture that drops exactly one successful edit ACK *after Authority has
committed*. Browser sees old confirmed bytes and dirty predicted draft,
requests no replay automatically, and only after actual close the trusted
test host issues a new ticket over the private runner stdin channel. The
browser must use the focused Reconnect button, verify the snapshot and
remain RetryAvailable, then activate the focused Retry button. The fixture independently compares the complete original and retransmitted
frames at Authority's boundary. Server replays the exact original ACK, and
an independent authorized native replica must re-read the exact Unicode/CRLF
result at revision 1, never 2.
The deterministic WASM bridge smoke covers exact retained frame bytes,
conflict refusal, Keep Draft, explicit local discard and Use Confirmed.
This is a limited same-authority preview, not full merge editing, secure
remote identity, TLS or public deployment.

## Owner-launched Linux localhost preview (#90)

This is a **synthetic memory-only document**, not a released editor, remote
workspace or identity service. Build and run on Linux from a trusted checkout:

```sh
cargo build -p axon-web --release --target wasm32-unknown-unknown --locked
cargo run -p axon-server --locked --bin axon-local-preview -- target/wasm32-unknown-unknown/release/axon_web.wasm
```

Use an interactive private terminal (no recording, redirection or sharing).
Open the printed numeric `http://127.0.0.1:<ephemeral-port>` locally; paste the
one-use ticket from the terminal into the password input and activate Connect.
The page clears the input, sends only the first WebSocket message, and never
stores a ticket in a URL, cookie, HTTP header, application log or browser
storage. Terminal scrollback and clipboard are outside the app's control.
Disconnect preserves the in-page draft; press Enter in the owner terminal for
a new one-use ticket, enter it and deliberately activate Reconnect. Existing
retry/conflict actions are unchanged. Ctrl-C, terminal EOF or ten-minute expiry
stops the preview; authority is RAM only and discarded. No disk save.

The runtime is Linux-target-gated, existing approved Axum/Tokio with already
locked Hyper/Hyper-util direct edges (explicit HTTP/1 header limits). It
accepts only IPv4 loopback on an OS-selected port; no arbitrary bind, host
forward, TLS, CORS, reverse proxy or externally accessible listener.
Strict exact Host, Origin when present and mandatory for WS, no query,
GET-only, no body, exact subprotocol. Only fixed original HTML/JS and a trusted
explicit regular WASM artifact capped at 8 MiB are served. No token endpoint,
file paths, workspace reads, or user data. CSP, nosniff, no-store and no-referrer
on accepted HTTP responses. Eight HTTP tasks max, 32 headers, 16 KiB parser
buffer, 3s header deadline, 8s total HTTP deadline, no keepalive. One combined
upgrade/preauth/writer slot; 3s first ticket and write deadline, 60s idle,
10min absolute preview lifetime, max 8192 messages and 16 MiB aggregate
application bytes per connection, 1 MiB frame/reassembly cap. Owner grant
revocation serializes with authority edits. The runtime authority has a
128 KiB document cap to bound synchronous snapshots/editing. No actual
human identity, malicious local-user isolation, secure remote transport, GPU
editor, persistent recovery, public deployment, or production file access.

Each runtime launch chooses a fresh kernel-random session identifier and
embeds only that public decimal binding in the fixed HTML. A stale page from
an older authority cannot reuse its pending request against a new authority.
The host document cap is enforced by the authoritative protocol, not just UI.

## Owner-selected file and explicit new-copy export (#92)

Linux trusted local mount namespace only; no remote filesystem API. From a
private interactive terminal, the owner can explicitly choose one small source:

```sh
cargo run -p axon-server --locked --bin axon-local-preview -- \
  target/wasm32-unknown-unknown/release/axon_web.wasm \
  --file /trusted/local/folder relative/source.txt new-copy.txt
```

Root is a pinned directory capability; source must be a bounded regular
singly-linked valid UTF-8 file, no symlink, mount crossing, or escape. No
source pathname/content in static HTML, URLs, logs, or credential handoff.
Browser edits change only RAM. Enter in owner terminal issues fresh ticket.
Type `review` to see confirmed revision, exact byte size and SHA-256 of the
new copy (not unsent browser draft); type `confirm` deliberately to export
that one reviewed revision, or `cancel` to discard approval. Any changed
revision/hash refuses without publishing. Output is a single distinct
basename in the pinned root, never overwrite source/existing file/symlink.
Stage exact bytes (including BOM and CRLF) in a private mode-0600 anonymous
Linux O_TMPFILE inode, sync it, revalidate under authority mutation lock,
atomically link the exact inode via verified procfs with no-clobber semantics.
No named temp or unsafe fallback where unsupported. A directory-sync failure
after link reports already-published uncertainty, not a retry. Source and
in-memory edits are retained on refusal. Export is a copy, not original
save, persistent draft recovery, or cross-device auth.

The native server participates in the actual Chrome transport test even though
the browser has no Cargo dependency on that server. The CI impact selector
therefore selects the browser gate for server-only changes as well; CLI-only
and unrelated crates retain their existing scoped paths.

## Browser payload and configured network profile (M4.4)

The separate actual Chrome performance case uses the existing authenticated
loopback fixture and isolated private DevTools pipe. CDP disables HTTP
cache and configures one global network rule with 60 ms latency,
1,250,000 B/s download and 625,000 B/s upload. The test checks that
DevTools reports that exact rule applied to each required same-origin
HTTP asset (document, original JS module, built WASM). Resource Timing
must report positive encoded, decoded and transfer sizes for all three;
the decoded sum is independently checked against the static bytes served
by the native fixture, and the encoded sum must be at most 10 MiB.

The elapsed navigation-to-verified-initial-snapshot time includes the
synthetic trusted ticket handoff and observed status polling (40 ms);
the keyboard edit-to-ACK time includes input dispatch and observation.
The performance case omits the separate intentionally denied entry
probe, which remains in the normal/reconnect/owner tests, and still checks
consumed-ticket denial and independent native authority re-read. Only
fixed numeric metrics and PASS stages are printed; request IDs, URLs,
credentials, document content and raw DevTools frames are not logged.
Reference: [CDP network conditions](https://chromedevtools.github.io/devtools-protocol/tot/Network/).

This test supplies an actual controlled **browser** profile on loopback,
not physical remote RTT/TLS, nor p95 or a fixed-machine release budget.
The three HTTP encoded/transfer measurements do not count WebSocket
frames or external assets; no HTTP compression is assumed. There are
no public listeners, external model calls or installed tools added.
The existing selected WASM CI job runs the ignored actual browser test.
Firefox/Safari, actual IME/accessibility, GPUI and secure remote identity
remain separate gates.

## Keyboard-selected exact range (M4.3 DOM fallback)

When a verified confirmed document is at most 128 KiB, a read-only
selection textarea permits ordinary browser keyboard/pointer selection.
HTML textarea values normalize CRLF and lone CR to LF; selection
positions are UTF-16 offsets. The portable WASM bridge maps those
positions against the raw confirmed UTF-8 bytes (including BOM,
CRLF and surrogate boundaries), refuses scalar interiors, oversized
documents, stale view, dirty/conflict/disconnected state, and maps a
zero-width selection to an insertion boundary. A selection action
fills visible byte start/end and focuses the replacement field.
It sends **nothing**; the existing distinct Apply action is still
required. A changed verified revision resets the selection. Larger
documents retain the explicit byte-range form. No new asset, permission,
OS clipboard hook, automatic input transmission or reconnect is added.

The ordinary actual Chrome scenario focuses confirmed text, uses physical
CDP ArrowRight and Shift+ArrowRight events to select the CJK character
following CRLF, activates Use selected range with Enter, and enters a
replacement through CDP text insertion before activating Apply. It
checks mapped bytes 9..12, explicit nothing-sent status, resulting
Unicode/CRLF and revision against independent authority re-read. The
WASM bridge smoke and native tests cover CRLF, lone CR, BOM, surrogate
interior refusals and bounds. CDP text insertion is not evidence of
native OS IME preedit/candidate handling. This is a bounded, deliberate
selection-and-replacement UX, not a full graphical code editor or
browser accessibility/clipboard permission certification.

Unpaired UTF-16 replacement input is refused rather than silently encoded as U+FFFD.

## Local editable browser draft and explicit reviewed send (M4.3)

The bounded DOM fallback also provides an editable draft for a verified
document of at most 128 KiB. Input updates the local WASM replica only
(opcode 12), including when a connection is unavailable or an edit awaits
acknowledgment. It does not initiate a network edit. The normalized
textarea shadow uses LF; the previous raw draft's unchanged common
prefix/suffix retain their exact UTF-8 and line endings. Inserted LF uses
CRLF in a purely CRLF draft, LF otherwise. Ambiguous mixed/lone-CR multiline
changes, invalid Unicode, NUL and over-limit drafts are refused, not
silently normalized. The user's unsynchronized text stays in the textarea
until adjusted or explicitly reset; the exact byte-range form remains
available after resetting/discarding the local draft. No persistence
across page reload or browser process termination is claimed.

Review (opcode 13) computes one scalar-aligned raw byte replacement,
expanding boundaries around CRLF pairs. The UI displays the confirmed
revision, exact removed and inserted content with JSON-style escaping,
and byte range. Cancel is focused by default and sends nothing (15).
The explicit Send reviewed edit action (14) consumes the review only
if confirmed revision, baseline bytes and draft bytes still match;
new input, changes in connection or incoming messages invalidate it.
Typing later while awaiting ACK is retained as a new local draft and
requires a fresh review. The existing conflict/retry choices remain
explicit. Composition events suppress review and sending while active;
this is not certification of native OS IME or clipboard permissions.

The native bridge tests and actual WASM Node smoke cover exact CRLF,
stale/cancelled review refusal, and later local typing through ACK.
The separate Chrome case uses keyboard activation and CDP text insertion
to demonstrate typing without sending, exact raw diff inspection,
cancellation with retained draft, explicit reviewed send, and independent
native authority verification. This is still a bounded loopback fallback,
not a full graphical editor, secure WAN transport or desktop renderer.

The combined draft-reconnect Chrome scenario deliberately loses the first
reviewed edit's ACK **after** authority commit, continues local typing
while disconnected, and supplies a new scoped ticket only after the
connection closes. It checks that reconnect reconciles the verified
snapshot without auto-retrying; explicit retry must send the identical
retained original bytes without promoting later typing. A second separate
review/send is required for the later text. The fixture compares the
original and retried frame byte-for-byte and independently re-reads the
authority at revision 2 with exact CRLF/Unicode. These remain synthetic
loopback tests, not a claim of saved edits across browser reload or WAN.

Draft review text is reversible JSON-style display. Beyond ordinary JSON
escaping, Unicode default-ignorable, control and format code points and
non-ASCII whitespace appear as explicit UTF-16 escapes, including surrogate
pairs for astral controls/variation selectors. Normal visible glyphs and
ASCII spaces remain readable. Chrome's standalone draft scenario inserts
then removes synthetic bidi/invisible/C1 characters, astral variation
selector, quotes and backslashes, requires the preview to parse back to the
exact raw text in both directions, and confirms independent final revision
3 without altering the underlying UTF-8.

## Native authenticated edit/replay stress

The real native WebSocket fixture exercises 500 deterministic small
insert/delete/replace transactions using a separate String oracle, including
CRLF, combining scalars, supplementary-plane/ZWJ text and a stable suffix.
Five committed application ACKs (every 100th starting at edit 50) are
deliberately dropped. A fresh scoped ticket and verified snapshot precede
each explicit byte-identical retry; further local-only typing stays dirty,
then the synthetic suffix is explicitly discarded before the next oracle
edit. Every raw result and revision is checked, and a newly authenticated
independent replica must read revision 500 and exact final bytes. The test
prints 495 normal application ACK samples (p50/p95/p99) and five recovery
samples (min/max), and workload elapsed time, without logging text/tickets.
It is an unshaped local loopback functional stress test, **not** a WAN,
TLS, 1% IP packet-loss, or fixed reference-machine latency benchmark.

## Repeated configured cold-browser benchmark

A separate opt-in workflow runs 30 new sandboxed Chrome processes with
fresh user-data directories, HTTP cache disabled and an exact CDP rule
(40 ms configured latency, 6,250,000 B/s in both directions, equivalent
to 50 Mbps). Each sample verifies the rule was applied to all three
required HTTP assets, measures encoded/decoded/transfer bytes and time
from navigation to verified initial snapshot, makes an actual keyboard
edit and independently re-reads authority revision 1. Raw numbered
measurements and p50/p95/p99, maximum route payload, tool/host metadata,
commit and WASM hash appear in the job log. The measured configured
loopback gates are ready p95 ≤3 s and encoded route ≤10 MiB.

Run the "Repeated browser performance" workflow manually; it is also
run when the workflow definition changes in a PR, not for unrelated
code changes. The standard scoped CI retains one 60 ms/10 Mbps sample
and the functional Chrome tests. Fresh browser/cache does not imply
cold SSD, fixed hardware, real WAN/TLS RTT, WebSocket packet-loss
shaping, compressed HTTP delivery or GPU rendering. No artifact is
published.

## Opt-in controlled remote application-delay benchmark

The same 500-edit real authenticated WebSocket stress has an isolated
test-only delay mode: 20/50/100 ms before authority dispatch and before
reply, corresponding to 40/100/200 ms configured round-trip application
delay. It exercises 167/167/166 edit transactions per profile and 2/1/2
deliberately dropped **committed application ACKs**, preserving original
frame retries and later local-only typing. Deliberate fresh-ticket
reconnects every 20 edits and profile changes respect the existing
10-second connection deadline. All 500 revisions and exact raw text
are checked against the independent oracle, then independently re-read.

The manual "Controlled remote application-delay benchmark" workflow
builds and runs the optimized Rust test, records host/tool/source,
numeric raw vectors and per-profile native local preparation p95,
normal ACK p50/p95/p99, and recovery min/max. The ordinary fast
no-delay functional stress remains in scoped native CI. The application
delay's observable median is verified; it is not a network speed gate.
This is **not** WAN, TLS, IP packet-loss, kernel traffic shaping, or
browser/GPU input-to-present evidence. No external connections, admin
network changes, dependencies or public artifacts are involved.
