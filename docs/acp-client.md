# ACP v1 mock lifecycle (#58, part of #18)

The original `axon-agent` headless client state machine returns JSON-RPC
bytes and consumes complete peer messages. It does not start an agent,
contact a provider, access a file, open a socket, authenticate a user, or
apply changes. The bounded caller-owned stdio framing is described below;
actual external execution is still not integrated. Nothing in this crate
alone makes a real agent safe to run.
There is no model ID, credential storage, UI, provider cost, or new external
dependency. Serde and serde_json already exist in the locked workspace.

## Lifecycle

1. A fresh client sends `initialize` for ACP v1 with no optional client
   capabilities; filesystem, terminals, elicitation and subagents are not
   advertised. It requires the chosen v1 version and validates supported
   capability types, retaining a bounded set of advertised protocol-driven
   authentication method IDs only. Agent capabilities are metadata, not
   automatically enabled features.
2. `new_session` accepts an explicit virtual absolute POSIX fixture path
   and an empty MCP list, not a real workspace binding. The mock peer returns
   an opaque bounded session ID. If a corresponding reply reports the
   authentication-required code `-32000`, expose that state. Explicit
   `authenticate` can generate a request only for an advertised agent method;
   it never collects credentials, launches arbitrary login commands or
   automatically retries a previous request. A successful mock response
   restores the previous session-ready or initialized state.
3. In Ready, only an explicit caller-provided bounded text prompt is
   supported. No file discovery, context extraction, image, resource,
   shell, MCP configuration or session loading occurs. There is one
   outstanding request, with monotonically increasing numeric IDs. Matching
   session messages append only visible agent text to the output buffer.
   Thoughts, tool arguments, tools, unfamiliar update variants and non-text
   content are not recorded. Treat returned text as untrusted display
   data; a renderer must escape terminal control sequences.
4. `cancel` emits the standard session notification and waits for the
   original prompt response. No operation is declared stopped until that
   response; a raced normal completion remains a normal completion.
   Permission callbacks are always answered with the cancelled outcome,
   immediately, including during cancellation. A callback for another
   session receives invalid-params; file/terminal or other requests receive
   method-not-found. There is no pending approval or grant path.
5. Consume a correlated terminal stop reason or sanitized numeric RPC
   error. Duplicate/stale IDs and foreign session updates cannot change
   the current output or complete a turn. The adapter must preserve
   ordered delivery within the connection: v1 update notifications carry
   a session ID but do not necessarily carry a prompt request ID. Do not
   reassign old messages to a newly created connection.
6. On disconnect, correlated deadline expiry, malformed response or
   resource cap, mark failed, invalidate the session and retain partial
   output as incomplete evidence only. A stale timer cannot cancel a
   later request. Restart requires a fresh Client and explicit input;
   the crate neither resends prompts nor starts/terminates processes.

## Bounds and verification

One complete object per message, no batch, duplicate keys or extra envelope
members. Payload size ≤ 1 MiB, ID/method string ≤ 128 UTF-8 bytes, virtual path
≤ 4 KiB, prompt ≤ 64 KiB, output ≤ 256 KiB, current turn callbacks/updates ≤
4,096, advertised auth methods ≤ 16. The serde recursion guard remains enabled.
Never include arbitrary error payloads, method descriptions or credential-like
metadata in diagnostics; only fixed local fault categories and numeric RPC
codes are retained. Serialized response IDs are echoed only to their peer.

These caps bound protocol inputs and retained output, not exact memory or CPU.
A future adapter must cap bytes **before** buffering, bound queues and writes,
enforce deadlines and rate limits for all traffic, fence old connections,
close transport on a failed state, and verify actual process termination.
No automatic process-isolation or cancellation guarantee is implied.

```sh
cargo test -p axon-agent --locked
cargo clippy -p axon-agent --all-targets --locked -- -D warnings
cargo check -p axon-agent --target wasm32-unknown-unknown --locked
```

Mock tests use explicit JSON-RPC request/result transcripts, including
negotiation, unknown/malformed messages, nested duplicate keys, every truncation
of a UTF-8 message, caps, session/ID correlation, cancellation, negative
permission callbacks, stale timeouts, authentication-required and all stop
reasons. No real OpenCode connection or provider calls were made.

## Sources and remaining work

Reviewed against the official ACP v1
[initialization](https://agentclientprotocol.com/protocol/v1/initialization),
[session setup](https://agentclientprotocol.com/protocol/v1/session-setup),
[authentication](https://agentclientprotocol.com/protocol/v1/authentication),
and [prompt lifecycle](https://agentclientprotocol.com/protocol/v1/prompt-turn)
specifications on 2026-12-27. [OpenCode's ACP guide](https://opencode.ai/docs/cli/acp/)
describes the external `opencode acp` invocation and its existing provider
authentication. This mock validates the shared v1 message shape, not a claim of
live interoperability or support for every ACP capability. Use an explicitly
approved pinned OpenCode build and evaluate the official ACP SDK for the
production adapter rather than silently extending the mock into a custom full
protocol implementation.

M5.1 still needs real opt-in OpenCode compatibility, transport framing and
authenticated session lifecycle tests without exposing credentials. M5.2 needs
an approved, revision-tagged context manifest and real permission UI. M5.3
needs an enforceable OS sandbox/process controls and reviewable revision-safe
diff application; ACLs, worktrees and ACP permission callbacks alone do not
enforce host isolation. M5.4 needs shared UI/command integration and remote
adapter after M4. Keep those gates open and do not attach this mock to a real
provider, process or user workspace until the safety boundary is approved and
verified.

## Explicit document context review (#60)

The `context` module is a separate in-memory review gate for M5.2 and does
not alter the mock ACP client's default-deny callback behavior.

- The trusted editor selects an already-open authoritative `Document` and one
  nonempty half-open byte range per document. Core range validation rejects
  out-of-bounds, split UTF-8 scalar and split CRLF boundaries. No file search,
  read or path resolution occurs. Preview copies only the selected bytes.
- `Target` binds a symbolic external provider profile identifier and its
  generation, workspace generation, agent session ID and local intended
  turn ID. The caller must allocate fresh nonzero generations when mappings
  or configurations change. No model names, executable selection, API keys,
  endpoints or actual provider configuration are accepted by this module.
- `ReviewPlan::prepare` provides exact prompt text, target and ordered
  selected snippets including logical relative path, document ID, revision,
  range and SHA-256 of the selected bytes. Its domain-separated length-prefixed
  digest binds all these fields. The UI must display the exact reviewed text,
  quoting untrusted content rather than interpreting it as commands.
- The trusted local UI calls `approve` only after an explicit user action
  covering that exact displayed digest. The digest is a consistency check,
  not a credential or cryptographic proof that the user approved. The
  resulting `Grant` is neither serializable nor clonable. Dropping it
  refuses/withdraws approval; an attempted release consumes it even on error.
  Ownership makes this grant one-shot, not a global replay registry. The
  trusted UI must not synthesize another grant from a cached digest, and
  must allocate and track unique turn IDs at the eventual dispatch boundary.
- On `release`, supply the same intended target and prompt plus the current
  ordered authoritative selections from a stable editor snapshot. All
  document IDs, revisions, paths, ranges and exact selected bytes must
  match; edits (even followed by undo), renamed/omitted/reordered selections
  and target changes fail closed. Only after every entry passes is the
  reviewed local bundle returned. No partial result, silent rebase,
  new context lookup, or automatic resend.
- A bundle contains only the immutable selected snippets, exact prompt
  and relevant metadata in local memory. It is not wired into ACP prompt
  sending: future trusted adapter work must recheck actual identity and
  provider/profile generation at dispatch and enforce authorization itself.
  The grant cannot authorize an agent callback, file write, terminal,
  network request, or provider call. It does not prevent a recipient from
  copying bytes after a legitimate disclosure.

Bounds: at most 16 unique documents and 64 KiB combined selected UTF-8
bytes, 64 KiB prompt, 1 KiB per logical path. Reject absolute/traversal/
backslash/drive/stream/control/bidi and conservative ambiguous Windows
names; reject duplicate document IDs and ASCII-case-equivalent paths.
Logical paths are labels, not filesystem containment; no claim about
symlinks, Unicode normalization or actual OS canonicalization. A
workspace generation must also change when document identities are recycled.
Revision checks plus selected-byte hashes are for context consistency, not
a whole-document filesystem hash. Selection validation and hashing should
be scheduled off render threads. No persistent audit record or real
permission UI is implemented.

Verify via `cargo test -p axon-agent --locked`, including compile-fail
one-shot ownership example, revision/undo and substituted bytes, target
and prompt changes, Unicode/CRLF, path/identity rejection and exact caps.
Remaining #18 gates: integrate a trusted review UI and external provider
configuration, verify actual runtime authorization, enforceable process
sandbox and permission UX; no provider integration yet.

## Staged single-document patch review (#62)

An approved context bundle only permits disclosure of reviewed text. It is
not a write grant. For this mock-only M5.3 slice, the trusted editor can
stage one proposed patch targeting an existing document in that bundle:

1. The target/profile/workspace/session/turn and logical path must match
   the released bundle, including current document ID, revision and exact
   selected bytes. Accept only nonoverlapping original-coordinate
   replacements fully contained in the selected byte range. Insertion at
   either boundary is explicit; invalid scalar/CRLF boundaries, duplicate
   starts (including two insertions at the same offset), empty/no-op
   proposals and unselected documents are refused. The bounded proposal
   contains at most 64 hunks and 64 KiB combined removed/inserted bytes.
2. `PatchPlan` shows the exact ordered hunks (range, before and after) and
   full before/after of the authorized selection, target, prompt, path
   and revision. Its separate length-prefixed digest binds these exact
   values. Staging never mutates the editor. The trusted local UI must
   independently obtain the user's explicit write approval for this
   preview; the digest is a consistency check, not authorization itself.
3. `ApprovedPatch` is a move-only nonserializable in-process grant.
   Dropping it refuses the patch; an apply attempt consumes it even on
   mismatch. There is no auto-approval, implicit context rebase, or
   automatic retry. Under exclusive editor access, recheck the intended
   target, exact prompt, path, revision and selected bytes before passing
   the approved hunks to the authoritative core.
4. `Editor::apply_agent_edits_undoable` stages a clone of the document and
   history, uses a fresh independent `Origin::Agent` undo group (including
   avoiding raw history group-ID collision), and checks the group was
   retained within the configured history budget. A disposable inverse
   probe must immediately undo back to the exact original rope. Revision
   exhaustion, core range failure or unavailable inverse rejects the
   entire patch without mutating original text, revision, history or views.
   On success publish the staged state once and map all attached views
   through the original core ChangeSet. Normal history budget policy can
   still evict older groups. No changes are saved to disk.
5. Historical raw core issue [#63](https://github.com/uranium89/axon/issues/63):
   a valid adjacent edit batch previously could create a transient CRLF
   during reverse application and partially mutate raw core before returning
   an error. The separate atomic-batch fix validates original coordinates,
   stages intermediate edits privately and verifies exact undo/redo.
   The agent regression now requires the reviewed batch to succeed with
   exact text and undo; staged protection remains in place for other errors.

Verification: scoped agent/core/protocol tests, exact Unicode/CRLF and view
mapping, single undo/redo, stale edits even after undo, wrong/reordered/outside
context, context-only versus separate write review, digest mismatch, byte/hunk
bounds, invalid/ambiguous edits, existing group collision, zero/tiny history
budget, and rollback on adjacent CRLF application failure. The compile-fail
example checks one-shot ownership. The staging and inverse probes clone
history and are intentionally not a per-frame/render-thread operation.

This only applies one existing in-memory document; a user must separately
approve each document. No multi-document atomicity, worktree diff parsing,
host filesystem change, new/deleted file, actual OS sandbox, provider call,
permission UI or save conflict proof is provided. These remain open under
#18. Real adapters also need a safe path binding and persisted external
version/dirty checks before file operations are permitted. Do not wire a live
agent to the editor until those boundaries are implemented and tested.

## Atomic in-memory multi-document patch review (#66)

Extends the single-document #62 path after the batch atomicity fix #63.
A released context bundle now retains its exact review digest; every staged
`PatchPlan` includes that digest in its own independent write-review digest.

- `BatchPlan::prepare` consumes two to eight staged document plans, not
  single-document approvals. All must belong to the same complete ordered
  released context manifest, provider/workspace generations, session, turn
  and prompt. Reject repeated document IDs, mixed manifests, and aggregate
  limits above 128 hunks or 128 KiB combined before/after hunk bytes.
- Show the exact individual before/after previews and their ordered batch
  digest. The trusted UI must obtain explicit approval of each displayed
  document and the entire ordered set; `approve` checks both the ordered
  individual digests and the batch digest. Missing, extra, reordered or
  stale displayed digests cannot authorize a different set. The result is
  move-only, nonserializable and consumed by a single apply attempt.
- `ApprovedBatch::apply` rechecks each current path in that order, the
  exact target and prompt, document revision and selected bytes before
  handing any approved edits to the editor. Then
  `Editor::apply_agent_batch_undoable` requires unique existing targets
  and stages each change independently on cloned authoritative documents
  with fresh retained agent undo groups and exact inverse verification.
  The core publishes all staged documents and maps their views only after
  *every* validation succeeds, under one exclusive editor borrow.
  A later stale target, invalid core edit, unknown document or insufficient
  undo budget cannot publish an earlier staged file. Unreviewed documents
  and unselected text are not edited.
- Undo/redo remains **per document**, each with its own retained transaction.
  There is no global across-document undo, disk-level atomic persistence,
  file creation/deletion, path containment, live ACP context transmission,
  provider authentication, OS process/sandbox or actual permission UI here.
  The editor's core API trusts its caller; digests and move-only values are
  consistency/ownership checks, not cryptographic evidence of a human
  action. Review the set again after any failure; no automatic resend.

Staging up to eight document histories and inverse probes is intentionally
bounded in count but not a fixed total RSS guarantee, because each
document's configured undo budget varies. Perform this work away from
render threads; production integration needs explicit memory/backpressure
budgets and real isolated file-level conflict checks. Tests cover exact
two-document commit/view mapping and independent undo/redo, insufficient
undo budget on the later target (preserve every original), stale later
user edit, unknown/invalid/duplicate raw core target, mixed manifests,
changed paths/target/prompt, per-document and batch review ordering, and
all batch limits. #18 remains open for the unimplemented gates.

## Bounded newline stream adapter (#74)

The ACP v1 [transport specification](https://agentclientprotocol.com/protocol/v1/transports)
and [OpenCode ACP guide](https://opencode.ai/docs/cli/acp/) use
newline-delimited UTF-8 JSON-RPC over stdio. `axon_agent::stdio` now
accepts caller-owned `Read`/`Write` endpoints: `LineReader`,
`LineWriter` and `StdioClient`. No executable is selected or launched.
No provider is contacted. The existing Client remains the sole protocol
state machine; the host must select and authorize a real isolated
process separately.

The reader uses a fixed 8 KiB prefetch buffer and amortized, capped
payload growth rather than an unbounded line reader. One LF ends a
single frame; the delimiter is removed, a preceding CR remains JSON
whitespace and is counted. Exactly 1 MiB of payload fits; additional
bytes are refused before allocating them. Empty, invalid UTF-8,
unterminated EOF and I/O errors poison the line reader, without scanning
for a later message or delivering a partial payload. The strict existing
JSON decoder still validates the envelope and duplicate keys after
framing. The writer validates UTF-8, nonempty size and no raw LF before
writing; escaped newline text is supported. It writes all payload bytes
and delimiter and flushes, treating any partial/zero write or flush
failure as terminal, never retrying the frame.

`StdioClient` owns a fresh Client and both endpoints. There is no
application queue, no arbitrary transport send exposed, and one
`receive_one` per call. Each direction has a lifetime cap of 8,192
frames and 16 MiB including delimiters, even for ignored/foreign traffic
or callback responses; the remaining byte budget narrows the read
limit before buffering. Exhaustion seals the connection, even if a
peer would next send EOF. Local input/state validation that has not
generated a frame does not damage an otherwise usable connection.
A successfully generated request followed by failed write cannot be
retried on that connection. Stale/foreign responses are consumed and
ignored, and the existing fixed callback denial is sent immediately.
Malformed/fatal protocol errors preserve their terminal classification.
EOF, fatal framing/traffic failure, explicit close and correlated
timeout drop both owned endpoints and fence session/requests. Stale
timeouts cannot affect current state; partial output is retained only
as incomplete evidence on failure. No automatic reconnect, replay,
authentication, filesystem permission, provider or command execution.

These APIs are synchronous blocking worker primitives, not async UI
calls. The process/worker supervisor must independently enforce real
wall-clock deadlines, cancellation, bounded stderr, rate limits and
child termination; borrowing this adapter cannot interrupt a blocked
system call. Ownership of actual pipe ends (not borrowed/shared
handles) is necessary for close to signal EOF. A transport shutdown is
not a guarantee that an arbitrary subprocess exited. #72 tested a
synthetic isolated process separately, not a real OpenCode runtime.
No production launcher, real auth/session, real provider or user
credential is included here.

Native anonymous OS pipe tests use an in-process synthetic peer with
fragmented UTF-8 writes through actual pipes; initialize/session,
stale/foreign replies, streamed text, permission denial, cancellation
acknowledgement and peer EOF are exercised. Other tests cover exact
boundary/infinite oversized stream, empty/truncated/invalid UTF-8,
read errors, short/zero/partial writes, flush errors, raw delimiter
injection, fatal duplicate keys, frame/byte limits, stale deadlines and
endpoint drop, and interrupted partial output. Native tests require no
external process or network. The generic adapter compiles on WASM
(the native pipe test is cfg-excluded there); compile does not prove
a browser transport. No new dependency or Cargo.lock change.

## Frontend-ready offline reviewed turn (#96)

Linux `OfflineSession` starts one trusted owner-configured `OfflineFactory`
worker. The editor captures only selected in-memory `Entry` snapshots with
`capture_entries`; no whole-document clone, file path lookup, background data
collection or provider credentials. Initialize and negotiate an actual ACP
session inside the verified offline sandbox. The worker presents escaped
profile/generation/session/turn, exact prompt and ordered selected ranges,
revisions, path labels, SHA-256 and text, plus the reviewed digest. The UI
must show the complete review and do nothing until explicit approval.
On approval, capture the current entries again under the editor's stable
revision and freeze editing until dispatch acknowledges Running or a terminal
phase. Wrong digest/invalid snapshot consumes the decision as refusal,
same-revision changed selected text refuses, no prompt goes out. The
released bundle is move-only; no automatic patch application or permissions.
A bounded one-item decision channel and bounded current output view avoid
unbounded UI queues. Review/agent text escapes terminal controls and
directional/zero-width formatting; never render peer output as terminal code.

The phases distinguish Starting, Reviewing, Submitting, Running, Finishing
(remote stop before sandbox cleanup), Refused, AuthRequired, Cancelled,
Ended and Failed. Inspect the actual stop reason; logical stop is not always
success. No auth request or provider login is made. Owner cancel is a
hard-stop token polled independently by the supervisor: block or deadline
removes the exact owned container, reaps attach and joins worker, wakes a
waiting review and preserves partial escaped output. There is no retry or
auto replay. UI must poll `try_finish` to verified completion before exiting,
including on cancel; dropping the handle signals cancellation but does not
guarantee cleanup before the entire host process exits. CleanupUnverified is
explicit recovery, not success. This worker is the backend for a future
integrated TUI review screen, not yet a shipped frontend/provider integration.

CI uses only the original synthetic scratch peer in a disposable Linux
sandbox: exact byte-for-byte selected-only ACP prompt, permission callback
denial, escaped streamed text and stop, refusal/stale digest/stale selected
bytes send no prompt, auth required without credentials, actual explicit
cancel after approved prompt with independently observed parent/descendant
gone. No registered provider, user files or model invocation.

The review additionally identifies the exact owner-selected offline image and
literal container executable/argv (not host config paths). The worker never
includes this local routing metadata in the ACP prompt. Output is escaped
incrementally, rather than rescanning the complete transcript for every
streamed event. A released bundle for subsequent patch review is available
only after a clean EndTurn; unsuccessful turns retain escaped output but no
released patch context. The supervisor's bounded wall includes the time spent
waiting for explicit approval.
