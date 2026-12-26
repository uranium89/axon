# Axon — Implementation roadmap
Version 0.1 | 2026-12-26 | proposal

Release order: feasibility -> core -> terminal MVP -> desktop preview -> remote/web + AI preview. Estimates are person-weeks for one experienced Rust engineer with coding-agent assistance; not commitments and exclude substantial design/release compliance. Work can be parallelized only after core contract is stable.

| Milestone | Estimate | Deliverable | Dependencies |
|---|---:|---|---|
| M0 feasibility | 1–2 weeks | licenses/toolchain/GPUI WASM and core viability | none |
| M1 headless engine | 3–5 weeks | tested core and save adapter | M0 |
| M2 terminal MVP 0.1 | 4–6 weeks | usable CLI/TUI + syntax/LSP | M1 |
| M3 desktop 0.2 | 4–7 weeks | GPUI editor with command parity | M2 |
| M4 remote/web 0.3 preview | 4–7 weeks | safe remote host + browser client | M1,M3,M0 web decision |
| M5 AI 0.3 preview | 3–5 weeks | ACP + approved isolated changes | M1,M2; M4 for remote AI |
| M6 hardening | 2–4 weeks | verified release candidate | M2–M5 |
Total sequential estimate 21–36 person-weeks; uncertainty high, particularly text rendering/IME and sandboxing. Ship 0.1 after M2 gates rather than waiting for all platforms.

## M0 — feasibility and setup
- Choose original product license with owner, check brand/CLI and repository availability; audit exact dependencies and bundled assets.
- Scaffold Cargo workspace with core/buffer/platform/TUI/CLI, pinned toolchain/lock, formatting/lint/tests, CI skeleton, ADRs.
- Spike GPUI native viewport and upstream web gallery (pinned revision) using official instructions in architecture; capture browser/renderer, accessibility/IME and build results.
- Build portable core minimal edit on wasm target plus browser harness. Investigate Tree-sitter grammar pipeline; choose server syntax for initial browser integration.
- Spike cold startup and text shaping with representative Unicode/wide text; record baseline.
**Gate:** native and wasm core feasibility demonstrated; licenses known or excluded; GPU desktop demo; GPUI Web status recorded pass/conditional/fail with fallback ADR. Do not block terminal MVP on web-specific failure.

## M1 — headless editor engine (E02–E04,E10)
- M1.1 buffer wrapper and offset/grapheme conversions; UTF-8/EOL policy.
- M1.2 transactions, cursor/selection, commands, history and versioned snapshots.
- M1.3 search/replace + cancellation, fake/platform FS, safe native save, reload conflict and recovery.
- M1.4 property/fuzz tests, Unicode/large fixture benchmarks, history budgets.
**Gate:** deterministic test traces, all transaction validation/undo/save tests pass; measured 10 MiB edit p95 ≤1 ms and native 100 MiB plain-text ready ≤2 s or document blocked release with plan. No frontend framework in core dependency tree.

## M2 — terminal 0.1 (E01–E10)
- M2.1 CLI argument parsing, open/quit, minimal TUI viewport/status, input mapping, resize/terminal guards.
- M2.2 file picker, configurable shortcuts, command palette, search and large-file feedback.
- M2.3 incremental Tree-sitter languages after grammar license/ABI review, worker effects and plain fallback.
- M2.4 rust-analyzer LSP configuration; diagnostics, definition, completion, failure recovery.
- M2.5 Linux/macOS pilot, Windows smoke, PTY tests, docs and package artifacts.
**Gate:** all P0 acceptance tests; no critical defects/data loss; p95 startup ≤150 ms (stretch 100), input ≤25 ms, memory budgets; five pilot workflow tests; license/notice and release approval. AI/network disabled by default. Release notes include unsupported platforms.

## M3 — GPUI desktop 0.2 (D01,D02)
- M3.1 original window layout, viewport rendering, selection and input bridge, syntax spans.
- M3.2 multi-tab and vertical split, file picker, clipboard, HiDPI, keyboard focus/theme/font.
- M3.3 IME and accessibility, GPU reset/fallback handling, core conformance suite.
- M3.4 native platform tests and packaged preview; Windows preview only after GPU and input smoke.
**Gate:** P0 parity where applicable, D01 checks, document D02 accessibility status, no unresolved critical barriers for public release, startup/latency/RSS metrics per architecture. No assumption that desktop GPUI automatically ports to browser.

## M4 — authenticated remote + web (W01,W02)
- M4.1 host authority, auth/session lifecycle, protocol v1 handshake, snapshot/edit/ack and bounds.
- M4.2 revision conflict, replay/dedup/reconnect, remote path and process isolation; SSH tunnel docs.
- M4.3 GPUI WASM viewport + shared core, speculative reconciliation; server-provided syntax and LSP; keyboard/IME/clipboard/device compatibility.
- M4.4 browser E2E, TLS/origin checks, cross-origin isolation for optional threads, network latency and payload tests.
**Gate:** no unauthorized access or duplicate/lost edits in fault tests; unsupported browser messaging; single-writer enforcement; browser budgets or explicit documented block. If GPUI fails critical compatibility, follow fallback ADR and label renderer honestly. Default private loopback; do not expose publicly.

## M5 — AI-native integration (A01–A03)
- M5.1 ACP mock and OpenCode compatibility, auth/capability negotiation, event streams, cancel and error handling.
- M5.2 explicit context manifest, provider selection via external config, permission UI.
- M5.3 isolated worktree + enforceable OS sandbox, process/resource controls, diff staging/review and revision-safe application.
- M5.4 shared agent command/view state, TUI/desktop UI, web remote adapter after M4, fake and opt-in live agent tests.
**Gate:** denied commands/writes cannot escape sandbox; stale conflicts rejected; cancellation and undo verified; no implicit context upload or credential leakage; no dependence on AI for editing. If enforceable sandbox not available, release read-only/no-exec integration only and document missing AI write scope.

## M6 — release hardening
- Run cross-platform matrices, corruption/recovery and fuzz tests, threat model review, dependency advisories, SPDX/SBOM/notices.
- Fixed reference-machine benchmark recordings; investigate >10% regressions; verify UX pilot in each supported interface.
- Versioned config/protocol and migration notes, signed artifacts/install docs, explicit unsupported cases and maintainer approval.
- Prioritize post-preview PTY/DAP, Git UI, plugin API, more languages and remote workflows based on pilot feedback.

## Initial backlog (ordered)
| Task | Acceptance | Dependency |
|---|---|---|
| AX-001 | Record dependency/license and GPUI build ADR with exact pins | none |
| AX-002 | Cargo workspace + CI test skeleton with wasm core check | AX-001 |
| AX-003 | Rope wrapper passes Unicode/CRLF position conversion tests | AX-002 |
| AX-004 | Revision-checked insert/delete/undo/redo with String oracle | AX-003 |
| AX-005 | Save conflict/failure tests; native and memory platform ports | AX-004 |
| AX-006 | CLI opens document in minimal Ratatui viewport | AX-004 |
| AX-007 | Input mapping, scroll, save, quit and terminal restoration | AX-005,006 |
| AX-008 | File picker and search/replace; bounded scan | AX-007 |
| AX-009 | Incremental syntax with stale-result tests | AX-004 |
| AX-010 | LSP fake server then rust-analyzer smoke | AX-007 |
| AX-011 | Benchmark harness + 100 MiB fixture | AX-004 |
| AX-012 | Terminal MVP packaging and pilot report | AX-008–011 |

## Risk register
| Risk | Impact | Mitigation / trigger |
|---|---|---|
| GPUI API/pre-release churn | high | pin revision, small adapter, avoid reliance on undocumented internals; revisit on build break |
| WASM native crate assumptions | high | compile from M0; separate native dependencies; remote syntax/FS/process |
| GPU, IME, accessibility | high | validate real devices; block public graphical release for critical gaps; original DOM fallback |
| Unicode/data loss | critical | grapheme tests, String oracle, transactional edits, conflict saves, recovery; stop release |
| License contamination | high | no editor forks by default; exact SPDX/asset review, notices and owner signoff |
| Agent privilege escape | critical | OS isolation, not just ACP consent; default no automatic exec/writes; threat fixtures |
| Remote authentication/replay | critical | origin/auth, one writer, revision/hash/dedup, no public bind, adversarial tests |
| Performance target unrealistic | high | measure early, tune against budget; record approved target changes only |
| Scope creep | high | 0.1 terminal first, defer full IDE parity, freeze P0 before adding extras |
| Brand conflict | medium | working name only; check trademarks and package names before release |

## Release reporting
For each milestone publish a review note: requirement IDs done/not done, exact git SHA/toolchain/dependency pins, CI checks, raw benchmark paths, OS/browser coverage, known defects, license evidence, security review and owner decision. All dates and metrics provisional until measured.
