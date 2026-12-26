# Axon — Product requirements
**Version:** 0.1 draft | **Date:** 2026-12-26 | **Status:** proposed, not implemented

## 1. Vision
Axon is a terminal-first, GPU-accelerated, AI-native code editor. One engine, every interface. Edit locally or on a remote development host, switch interfaces without learning another editing model, and delegate work to agents without losing control of the workspace.

**Principles:** keyboard-first; instant feedback; offline-first editing; original visual identity; local ownership of files; predictable, reversible changes; optional AI. GPU acceleration applies to graphical frontends, not the terminal renderer. The web client must not require a SaaS account.

## 2. Users and jobs
| Persona | Job | Success scenario |
|---|---|---|
| DevOps / SRE | Edit YAML, Terraform, scripts over SSH | Open, change, search, save and exit without graphics or AI |
| Software engineer | Navigate and refactor a repository | Diagnostics and definitions are available while typing; same commands in TUI and desktop |
| AI-assisted engineer | Review an agent's proposed changes | Inspect exact diffs against buffer revisions, approve selectively, run authorized tests, undo |
| Remote developer | Work from a browser against an isolated host | Reconnect without losing committed edits; no host access outside authorized workspace |

Initial audience: experienced keyboard-oriented developers. Newcomers can use conventional editing shortcuts; modal mode is opt-in.

## 3. Scope and delivery
- **0.1 terminal MVP:** P0 requirements below. Linux/macOS first, Windows terminal smoke test. Works without network, GPU, LSP, AI or daemon. No promises of complete Vim compatibility.
- **0.2 desktop preview:** P0 parity for core commands using the GPUI adapter; native macOS/Linux initially, Windows preview gated by tests.
- **0.3 web + AI preview:** authenticated remote workspace, GPUI WASM client after feasibility gate, and one ACP agent adapter shared across frontends. This completes the initial multi-interface product vision, not the first terminal MVP.
- **Later:** full Vim emulation, DAP, semantic indexing, integrated PTY UI, extension marketplace, collaboration/CRDT, hosted workspaces, multi-agent scheduling, mobile, themes marketplace. Not MVP promises.

## 4. Requirements and acceptance
| ID / Priority | Requirement | Acceptance |
|---|---|---|
| E01 P0 | CLI open file/directory, empty buffer, close and quit | axon ., axon file.rs, missing path errors, dirty quit confirmation; --help works |
| E02 P0 | UTF-8 buffer, selection, cursor, insert/delete, copy/cut/paste, undo/redo | Unicode combining marks, emoji, wide characters, CRLF/LF, trailing newline and multi-step undo fixtures; reject unsupported encodings without overwriting |
| E03 P0 | Search/replace | Literal and regex; preview replace-all; cancellable; single undo group |
| E04 P0 | Save and conflict handling | Preserve line-ending policy and permissions; atomic replace where supported; external modification detected; no silent overwrite; failed save retains changes |
| E05 P0 | File picker and workspace | Respect ignore rules, bounded traversal, open by relative path, exclude binary or oversized files with clear status |
| E06 P0 | Keyboard and command palette | Shared command IDs, configurable bindings, standard shortcuts, minimal optional modal navigation; help lists active bindings |
| E07 P0 | Syntax highlighting | Incremental Tree-sitter for Rust, TypeScript, JSON and YAML (grammar license/ABI checked); plain-text fallback; stale results discarded |
| E08 P0 | LSP baseline | One installed server (rust-analyzer) via stdio; open/change/close/save, diagnostics, definition, basic completion; failure never blocks editing |
| E09 P0 | TUI robustness | Resize, scroll, horizontal navigation, mouse optional, terminal restore after normal exit/error/panic where possible; no mandatory clipboard dependency |
| E10 P0 | Large-file mode | Open a 100 MiB valid UTF-8 fixture with bounded parsing and undo; offer plain text; cancellation and explicit size limits |
| D01 P1 | GPUI desktop | Shared command conformance suite; multi-document tabs, vertical split, file picker, keyboard/mouse selections, IME and HiDPI tests |
| D02 P1 | Accessible graphical interaction | Visible focus, high contrast theme, scalable text, keyboard-only workflows; document screen reader limitations and block public release for unresolved critical barriers |
| W01 P1 | Remote workspace | Authenticated single-user session, revision-aware edits, reconnect/replay, bounded messages, safe path resolution, reject stale writes |
| W02 P1 | Browser client | Run editor core on wasm32; GPUI single-threaded initial path; keyboard, selection, clipboard and IME smoke tests in Chrome/Firefox/Safari where supported; clear unsupported-browser message |
| A01 P1 | Agent integration | Start explicitly configured OpenCode ACP; negotiate capabilities; stream prompt events; cancel; survive crash; no model IDs hardcoded |
| A02 P1 | Safe agent edits | Agent runs in isolated worktree/container with scoped access; diff review against current revisions; approve/reject per file; transaction + rollback; reject dirty/stale conflicts; denied writes and commands stay denied |
| A03 P1 | Privacy/control | No implicit context upload, keys in OS credential store or agent config, redact logs, show provider and files shared; edit without credentials |

### Key workflows
1. **Terminal:** open repo → picker → edit → diagnostics → save → quit. All state operations occur in the shared engine.
2. **Desktop:** same repo → split → navigate definition → edit → undo. Same core outcomes as TUI.
3. **Remote:** connect through authenticated transport → snapshot/revision → local speculative editing → server acknowledgement → reconnect with reconciliation. MVP supports one writable client per session; no simultaneous collaboration.
4. **Agent:** choose agent and workspace → approve context/permissions → run in sandbox → show proposed diff → approve selected changes → revision check → undoable transaction → optional explicitly authorized tests.

## 5. UX design
Graphite background, restrained mint accent; legible monospace configurable font; original panel layout (workspace list, editor, status, optional agent drawer). Avoid copying any existing editor's proprietary artwork or interface. TUI defaults to plain, readable 80x24 and degrades gracefully without truecolor. No decorative chrome, mandatory onboarding, or hidden agent actions.

CLI design (planned):
```sh
axon .
axon main.rs
axon . --gui
axon . --web --port 8080  # loopback only by default
axon serve                # authenticated server; loopback by default
axon connect ssh://dev-host
```
Remote SSH connection is a preview target; no automatic SSH trust or public bind.

## 6. Performance and quality goals
All are proposed budgets, **not measured results**. See [benchmark protocol](ARCHITECTURE.md#benchmark-protocol).
| Metric | Release target |
|---|---|
| TUI ready to first usable frame | p95 ≤ 100 ms (stretch; 150 ms initial gate) |
| GPUI desktop startup | p95 ≤ 500 ms |
| TUI input-to-visible-update | p95 ≤ 25 ms |
| Desktop input-to-present | p95 ≤ 16.7 ms; 120 Hz stretch on supported displays |
| Small edit in 10 MiB text | p95 ≤ 1 ms core transaction |
| 100 MiB file ready in plain-text mode | p95 ≤ 2 s native SSD |
| TUI idle/10 MiB file RSS | ≤ 50/120 MiB, excludes child processes |
| Desktop idle RSS | ≤ 200 MiB, report GPU memory separately |
| Web first interactive | p95 ≤ 3 s under specified network profile |
| Browser payload | ≤ 10 MiB compressed initial route, stretch ≤ 5 MiB |
| Data integrity | Zero known reproducible data-loss bugs or unapproved agent writes |

Core commands must behave identically across clients on identical event traces, excluding display-dependent movement. No performance comparisons against other editors until measured under matched workloads.

## 7. Product metrics and launch gates
- P0 conformance 100%; no known critical/high security defects; no known corruption.
- Every benchmark run records machine, revision, platform, versions, dataset, sample count and p50/p95/p99; no fabricated results.
- Five pilot users can complete open/edit/save, search/replace, navigation and recovery without assistance; qualitative feedback tracked, not telemetry by default.
- Desktop/web preview assets and dependencies have documented licenses. No public release without maintainer approval, product license choice and brand clearance.
- Risks are tracked in [issue #20](https://github.com/uranium89/axon/issues/20) and release gates in [GitHub Milestones](https://github.com/uranium89/axon/milestones).

## 8. Open decisions
Distribution naming/CLI conflicts; target operating systems and browsers; terminal clipboard policy; GPU/IME access requirements; agent sandbox technology and remote authentication. No repository creation or implementation is implied by this specification.
