# Axon — Architecture
**Version 0.1 | 2026-12-26 | proposed architecture**

## 1. Decision summary
Build a small original Rust editing engine on proven libraries. A headless engine is not necessarily a separate process: embed it for native local use to avoid RPC latency. The remote server runs the same engine authoritatively, while the browser uses a local instance for speculative interaction. Frontends own rendering and input translation only. Native GPU UI is GPUI, terminal is Ratatui. Web uses GPUI WASM only after an explicit engineering gate.

```mermaid
flowchart TD
  T[TUI: Ratatui] --> C[Shared command and view API]
  D[Desktop: GPUI] --> C
  W[Browser: GPUI WASM] --> C
  C --> E[Headless Rust editor core]
  E --> B[Rope buffer, selections, history]
  E --> S[Syntax and diagnostics snapshots]
  E --> P[Platform port interfaces]
  P --> N[Native host adapters]
  P --> R[Remote workspace adapter]
  R -->|Authenticated WebSocket| H[Workspace server: same core]
  H --> N
  N --> FS[Filesystem / process / LSP / ACP]
```

## 2. Cargo workspace (planned)
```text
axon/
  Cargo.toml / Cargo.lock / rust-toolchain.toml
  crates/
    axon-buffer/        # rope wrapper, position conversions, EOL policy
    axon-core/          # document, cursor, undo, transactions, commands
    axon-syntax/        # parser abstraction, native tree-sitter
    axon-protocol/      # versioned messages, serialization, limits
    axon-platform/      # trait definitions and in-memory fake
    axon-host/          # native filesystem/process/watch, Tokio
    axon-lsp/          # native LSP client, position encoding
    axon-agent/        # ACP client, policy, isolated change staging
    axon-server/       # session/auth/transport/bounded queues
    axon-tui/          # Ratatui + Crossterm
    axon-web/          # WASM entry, browser adapters, transport
    axon-cli/          # binary axon, target-gated CLI entrypoints
  desktop/           # axon-gpui standalone native workspace and lock
  tests/fixtures/
  benches/
  docs/adr/
```
Start with buffer/core/platform/TUI/CLI only; introduce adjacent crates when milestone requires them. Dependency direction: CLI -> frontends/host -> core -> buffer/platform contracts, never reverse. Protocol uses core DTOs or neutral primitive types, no framework-specific types. Core has no OS/process/socket/GPU/UI dependencies, no Tokio requirement, no provider credentials. Native and wasm dependencies are target-gated; avoid all-features across mutually exclusive platform features. The owner-prioritized native GPUI preview uses its own desktop workspace and dependency inventory so CLI-only builds never resolve GPUI; affected shared core/platform changes select a separate fail-closed Linux desktop runner.

## 3. Document and editing model
- DocumentId, ViewId, WorkspaceId are opaque IDs. Revision is monotonic u64 serialized as decimal string where JS interoperability matters. A saved revision and saved content hash are tracked independently.
- Rope-backed UTF-8 text. Public ranges are half-open UTF-8 byte offsets on valid scalar boundaries. Ropey char-index conversions live in axon-buffer; offsets never directly index rope chars. Cursor movement/deletion use grapheme boundaries; display column calculation accounts for tab, wide glyph, combining mark and terminal width differences. LSP uses negotiated UTF-8/UTF-16/UTF-32 with mandatory UTF-16 default when negotiation is absent.
- Preserve UTF-8 BOM, LF/CRLF/mixed endings on untouched text. Insert defaults to detected dominant EOL (user configurable). Invalid UTF-8 opens read-only/error until explicit encoding conversion. Binary detected by NUL and validation heuristics; never silently truncate.
- Editor owns documents; views own selection sets, preferred column, viewport, wrap and focus. Multiple selections normalized, sorted, non-overlapping with deterministic tie-break.
- Each transaction carries document ID, expected revision, ordered non-overlapping edits in original coordinates, origin (user/LSP/agent/remote), undo group. Validate entire batch, apply from highest offset downward, record inverse edits and selections, increment revision once, emit changed ranges. Undo/redo creates new revisions, never decrements revision. New user edit clears redo. Test randomized against reference String implementation.
- Multi-file changes validate all revisions and policy first; stage and apply in a coordinated workspace transaction with rollback on partial in-memory failure. Disk persistence is explicitly separate; cross-file disk atomicity is not promised, report per-file save status.
- History budget by bytes and count (initial 32 MiB/1,000 groups per document, configurable), report when older history drops. Large-file mode disables full parse/indexing, caps history and long-line layout, keeps edits local and explicit.

### API sketch (not frozen)
```rust
struct Edit { start_byte: u64, end_byte: u64, replacement: String }
struct Transaction {
    document: DocumentId, expected_revision: Revision,
    edits: Vec<Edit>, origin: Origin, undo_group: UndoGroupId,
}
enum Command { Insert(String), DeleteBackward, Move(Movement),
    SetSelection(Selection), Undo, Redo, Save, Open(DocumentId) }
trait Editor {
    fn dispatch(&mut self, view: ViewId, command: Command)
        -> Result<Vec<Effect>, EditorError>;
    fn apply(&mut self, transaction: Transaction)
        -> Result<ChangeSet, EditorError>;
    fn view_snapshot(&self, id: ViewId, range: VisibleRange)
        -> Result<ViewSnapshot, EditorError>;
}
```
Represent filesystem/process/network work as effects or platform port calls outside deterministic transactions. Snapshot only visible lines, style spans, caret/selection, diagnostics and dirty bits, plus a revision. Avoid full-buffer cloning on keystrokes.

## 4. Concurrency and rendering
One logical writer per document/workspace session. Worker tasks receive cheap rope snapshots, revision, cancellation token and budget. Native host uses Tokio for I/O and bounded queues; CPU parse/search in worker pool. Browser uses message/event loop and worker where supported, cooperative chunks otherwise. Ignore stale results; coalesce highlighting; never synchronously wait for LSP, agent, filesystem or network in frame loop. Render visible range + small overscan; cache shaped lines by revision-range/font/theme/scale, invalidate affected ranges, cap cache bytes. TUI draws cell diffs at terminal cadence and restores terminal modes via guard; GUI handles shaping, GPU/device-loss recovery, focus and IME. Measure input-to-present independently of core speed.

## 5. Platform services
| Port | Local native | Browser |
|---|---|---|
| Files and watch | Canonical workspace paths, async read, atomic temp+replace, watch/reconcile | Remote server API; no assumption of direct filesystem permission |
| Processes | Spawn allowlisted configured server/agent; bounded stdout/stderr; process group cancellation | Remote only; no arbitrary shell on browser |
| Clipboard | System clipboard optional, terminal capabilities/OSC52 opt-in | Browser clipboard permissions; graceful denial |
| Clock/storage | Host scheduler; config TOML, recovery journal | JS monotonic clock, IndexedDB for non-secret preferences and optional recovery |
| Transport | Embedded calls or authenticated WS/SSH tunnel | WSS same origin; browser auth |
| Syntax | Native Tree-sitter grammar binaries | Server syntax spans first; optional web-tree-sitter worker after ABI/bridge tests |

File save checks last observed metadata and hash, detects symlink/rename/permission conflicts, writes temp in same directory, flushes and replaces existing files atomically where supported; creation of a new file uses no-clobber hard-link publication (unsupported filesystems fail closed, no rename fallback). Fsync durability policy explicit. Do not silently follow symlink targets; reject or require explicit user-approved policy. Remote path traversal and TOCTOU require OS-level containment, not only string prefix checks. Recovery journal opt-in local to workspace state directory with restricted permissions; atomically checkpoint, never transmit automatically; clear on successful save/explicit discard.

## 6. Language services
LSP client runs external trusted server per language/workspace by stdio JSON-RPC, content-length framing, initialize/initialized/shutdown/exit; versioned didOpen/change/save/close. Keep a mapping from LSP integer versions to core revisions; reject or flag stale responses. Apply workspace edits using validated transaction; ask before file create/delete/rename. Debounce requests, cancel superseded work, timeout, restart with backoff; show server status and log redacted metadata. Rust-analyzer first; no auto-download or execute project-defined tooling without approval. Tree-sitter parsing is revisioned with old tree edit ranges in byte/point coordinates; highlighting intersects visible region; malformed parse falls back to text. Grammar ABI and license independent.

## 7. Remote protocol and web
Single-user sessions; one writable client per workspace in preview, read-only observers deferred. Native server maintains source-of-truth buffers and save policy, binds loopback by default. Remote access through verified SSH tunnel or TLS reverse proxy with explicit authentication and origin checks. No unauthenticated LAN mode. Short-lived session credentials, CSRF protection for cookie flows, WS origin validation, no credentials in query strings/logs. Isolated OS user/container for untrusted workspace. No arbitrary host mounts.

Wire envelopes (JSON v1, illustrative):
```json
{"v":1,"type":"edit","id":"req-17","session":"s1","doc":"d1","baseRev":"42","edits":[{"start":12,"end":12,"text":"x"}]}
```
Handshake negotiates protocol and feature set, maximum frame and snapshot sizes. Snapshot contains revision/hash and text chunks bounded by size; subscribe to changes, acknowledgements include resulting revision plus request ID. Dedup by session/client/request ID in bounded replay window. Browser keeps confirmed baseline + ordered local pending operations; one in-flight edit per document initially. ACK advances baseline; on disconnect retry only known IDs within replay window, compare server hash/revision; ambiguous or stale edits produce recovery/conflict review (no automatic overwrite or blind replay). Server rejects base mismatch; save only confirmed revision. Flow control: 1 MiB max message, paged/chunked snapshots, capped queue and pending edits, timeout/cancel. Large file browser cap 20 MiB initially, with plain-text or remote-only fallback; 100 MiB target applies native. No CRDT or offline multi-user merge in MVP.

### GPUI Web feasibility
Upstream docs confirm browser WASM through WebGPU or WebGL2; the default threaded setup requires nightly and cross-origin isolation, while a stable single-thread alternative exists. This is proof of framework capability, not proof Axon will compile or meet UX budgets.
- M0: pin exact GPUI revision; build upstream hello_web gallery with documented lockfile script/Trunk. Record compiler, browser, renderer and device.
- M0/M3: compile axon-core/buffer/protocol to wasm32-unknown-unknown, test Unicode/edit/undo via browser harness; no native PTY/process/tree-sitter C assumptions. Start single-threaded; assess input latency and UI responsiveness.
- M4: prototype editor viewport, IME composition, focus, clipboard rejection, resize, text shaping, accessibility, browser worker and reconnect. Test Chromium, Firefox, Safari on actual supported versions. Record GPU and fallback outcomes; do not advertise unsupported browser combinations.
- Threaded optimization requires HTTPS (localhost development exception), COOP same-origin and COEP require-corp; check crossOriginIsolated and resource CORS/CORP. Same-origin assets simplify deployment. If policy blocks resources or workers, keep single-thread build.
- Fallback decision: if GPUI cannot meet accessibility/IME/compatibility with reasonable effort, maintain shared Rust core WASM and use an original DOM view through wasm-bindgen (or thin CodeMirror adapter only after proving command ownership; no second authoritative buffer). Desktop GPUI remains. Record ADR and user-impact; never claim fallback is GPU-rendered.

## 8. AI agent model
Use ACP client on native host, not an in-browser provider SDK. OpenCode documents `opencode acp` and existing credential flow. Negotiate protocol v1 and capabilities (v2 preview is not assumed); handle authentication, session/new, prompt streaming, permission request, cancellation, error and restart. No vendor-specific model IDs. ACP is editor–agent protocol; MCP is agent–tool protocol, not interchangeable. Use mock transport in tests.

Default read-only context until consent, no automatic full workspace upload. To provide enforceable editing isolation, use supervised process in an isolated worktree/container/OS sandbox with restricted filesystem, network policy and explicit execution allowlist; a git worktree alone is not a security boundary. ACP permission events are necessary UI signals, **not sufficient enforcement** against an agent with direct OS access. If isolation unavailable, disable automated writes/commands and clearly label any explicitly trusted agent mode. Do not mount secrets, SSH agent, Docker socket or host home by default. Session state machine: idle -> running -> awaiting approval -> running -> completed/cancelled/failed; staging diff separate from application. Record tool/approval metadata without prompt or secret content by default. Compare patch base hash/revision, review hunks, validate file paths, apply accepted changes using core transaction, permit undo. New/deleted files require explicit separate approval. Terminate agent children on cancel/timeout; bounded output and resource limits. No autonomous public deployment, commits, pushes or destructive actions.

### Reviewed ACP dispatch boundary (#80)

The native worker can bind an already READY stdio connection to immutable
symbolic profile/workspace generations and its negotiated session ID. The
controller allocates a fresh process-local monotonic review turn (including
across connections with colliding remote IDs), holds at most one local plan,
and consumes it on any submit attempt. The exact displayed digest and current
authoritative selections must agree before any prompt write. Replacement,
dismissal and disconnect invalidate the plan. The trusted caller must serialize
approval with a stable editor snapshot, close the controller on configuration
or workspace changes, and never share its raw writer.

The outgoing ACP text contains one deterministic JSON envelope with the
reviewed instruction and ordered selected snippets (logical label, byte
range, revision, hash, text); no implicit file reads, externally supplied
target, filesystem grant, or hidden routing metadata. The existing 64 KiB
text-prompt cap includes envelope escaping and metadata; overflow refuses
before showing approval. The envelope separates data structurally but does
not prevent model prompt injection. The released bundle is retained locally
for subsequent patch review; it is not evidence of provider authorization.
No provider or subprocess is launched by the controller. The UI must escape
raw streamed text, show partial/cancelled/error outcomes, and route actual
worker deadlines to a supervised process; no automatic retransmission or
reconnect. A live provider and production sandbox supervisor remain separate
gates.


## 9. Reuse and evidence
Research date: 2026-12-26. Upstream documentation/repository pages consulted; no exact commits pinned or builds performed. Licenses below are upstream-reported, not legal clearance; verify exact pinned crate/file and transitive graph before use. Avoid copying proprietary UI/branding or source without satisfying license.

| Candidate | License evidence | Decision / compatibility |
|---|---|---|
| [GPUI](https://github.com/zed-industries/gpui) | Apache-2.0; bundled assets may differ | Adopt standalone framework; native + documented browser backend; pin git revision, test platform matrix |
| [Ratatui](https://github.com/ratatui/ratatui) | MIT | Adopt terminal widget library; native Crossterm backend only in Axon |
| [Ropey](https://github.com/cessen/ropey) | MIT | Adopt with wrapper; byte/char mapping; try disabling SIMD on wasm if needed, compile/test exact features |
| [Tree-sitter](https://github.com/tree-sitter/tree-sitter) | MIT | Adopt native runtime; grammar licenses separate. [Web binding](https://github.com/tree-sitter/tree-sitter/blob/master/lib/binding_web/README.md) supports WASM grammar modules; not evidence native Rust+C crate works unchanged in browser |
| [Helix](https://github.com/helix-editor/helix) | MPL-2.0 | Study modular editing and LSP; no import in MVP. MPL file-level obligations for covered code upon distribution; evaluate explicit reuse separately |
| [Zed](https://github.com/zed-industries/zed/blob/main/README.md) | Primarily GPL-3.0-or-later; marked Apache components | Architecture reference, not editor source dependency. Standalone GPUI is separately licensed; inspect any extracted crate/file before reuse |
| [Lapce](https://github.com/lapce/lapce) | Apache-2.0 | Study remote proxy and editor design; potential isolated reusable modules after license/feature review; not a fork; WASI plugins do not establish browser compatibility |
| [Neovim](https://github.com/neovim/neovim) | Apache-2.0 for newer contributions; Vim-derived portions separate | Study headless UI/RPC model; no embedding in MVP, mixed license/native runtime |
| [OpenCode](https://github.com/anomalyco/opencode) | MIT | External ACP subprocess, not bundled or forked initially; browser uses remote host |
| [Crossterm](https://github.com/crossterm-rs/crossterm), [Tokio](https://github.com/tokio-rs/tokio), [serde](https://github.com/serde-rs/serde), [unicode-segmentation](https://github.com/unicode-rs/unicode-segmentation) | Candidate dependencies; exact licenses/features to verify at M0 | Native I/O, serialization and Unicode; core must not import native-only features |
| Optional later: portable-pty, gix, DAP library, SQLite | Not yet audited/selected | Keep out of P0; native adapters only unless proven portable |

Primary references:
- [GPUI web build and isolation](https://github.com/zed-industries/gpui/blob/main/docs/src/platforms/web.md)
- [Ropey feature manifest](https://github.com/cessen/ropey/blob/master/Cargo.toml)
- [LSP 3.17 specification](https://microsoft.github.io/language-server-protocol/specifications/lsp/3.17/specification/)
- [ACP v1 session setup](https://agentclientprotocol.com/protocol/v1/session-setup)
- [OpenCode ACP documentation](https://opencode.ai/docs/cli/acp/)

Decision: Axon uses Apache-2.0. Record SPDX for every dependency and asset/grammar/font, review notices, use cargo-deny and cargo-about (or equivalent), locked builds, vulnerability scans and SBOM. Deny unknown/copyleft imports pending decision; protocol interoperability is preferred over copying editor engines. Source page license labels do not verify all transitive dependencies.

## 10. Benchmark protocol
Use release builds; reference proposed machine: 4+ physical CPU cores, 16 GiB RAM, SSD, integrated GPU, 60 Hz and optional 120 Hz display. Record exact model, OS, power mode, GPU/driver, terminal emulator, compiler, commit, feature flags. Use fixed generated fixture seeds and hashes: 1 MiB source, 10 MiB UTF-8 mixed-width text, 100 MiB text, 1 MiB single line, 10k-file repo; include CRLF/emoji. Benchmark baseline from M1; no extrapolation.
| Case | Method | Gate |
|---|---|---|
| Cold startup | 30+ fresh processes to first usable painted frame; distinguish cold page cache vs warm; measure externally | TUI p95 ≤150 ms initial, ≤100 ms stretch; desktop ≤500 ms |
| Core insert/delete | 1,000+ iterations, random and coherent positions, 10 MiB fixture, undo measured separately | p95 ≤1 ms |
| Input latency | Script 500+ key events, timestamps event-to-frame-present/terminal completion; disclose proxy limits | TUI ≤25 ms p95; desktop ≤16.7 ms |
| Scrolling | 10s continuous scroll, report frame-time p95/p99, dropped frames; target 8.33 ms at 120 Hz stretch | p95 ≤16.7 ms on 60 Hz |
| Large open | 30 runs reading local SSD 100 MiB valid UTF-8, plain-text mode to interactive | p95 ≤2 s |
| Memory | Sample RSS peak and idle after 30 s, child processes and GPU memory separately | TUI idle ≤50 MiB / 10 MiB doc ≤120 MiB; desktop idle ≤200 MiB |
| Browser startup | 30 cold-cache navigation runs, 50 Mbps/40 ms RTT, record compressed initial payload, time to first edit | p95 ≤3 s, payload ≤10 MiB; stretch ≤5 MiB |
| Remote | 40/100/200 ms RTT and 1% packet loss simulation, 500 edits/disconnect/retry; report ACK p95 and speculative input latency | no duplicate/lost edits; local input p95 ≤25 ms; no claim low RTT |
| Agent | Mock ACP, denied requests, writes outside sandbox, stale edits, cancel/timeout | all policy tests pass |

Record p50/p95/p99, sample size, variance, raw JSON/CSV, failures and workload; compare against last accepted baseline on same host. CI runs functional and microbench smoke; dedicated runner for performance release gates. Investigate >10% regression on matched hardware; never silently relax target. Benchmark targets remain unvalidated until actual implementation.

## 11. Test and release architecture
Unit tests for offsets/transactions, property tests for randomized edits and undo, golden traces shared by TUI/desktop/web, fuzz decode/rope conversions, terminal pseudo-TTY tests, GPUI rendering/event tests, wasm-bindgen browser tests and browser E2E. Fake LSP/ACP servers for malformed frames, timeout and cancellation; remote integration tests for auth, traversal, symlinks, replay and conflicts; crash recovery and external file modified tests. CI on Linux/macOS/Windows; wasm build isolated job and browser matrix after gate. Artifacts signed when release infrastructure exists; include platform dependencies/notices, SBOM, reproducible fixture hashes. See [GitHub Milestones](https://github.com/uranium89/axon/milestones) for sequence.
