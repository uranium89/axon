# Opt-in Native LSP Client (`axon-lsp` + `axon-tui`)

Axon's terminal editor integrates an optional, single-document native LSP client (issue #11 / AX-010). It is **disabled by default** and never spawns a language server automatically when opening a file.

## Opt-in trust requirements
To enable LSP for a session, you must explicitly provide **both**:
1. `AXON_LSP_BIN`: absolute path to a trusted language server executable outside the workspace (validated as an existing regular file, e.g., the pinned `rust-analyzer` binary).
2. `AXON_LSP_ROOT`: absolute path to a trusted workspace root directory (validated as an existing directory that canonically contains the opened document).

Axon resolves symlinks before checking both paths. Files outside `AXON_LSP_ROOT` are refused. Opening a file through the picker stops the previous session, even when reopening the same path. Inside the editor, LSP only starts after an explicit keypress:

| Key | Action |
|---|---|
| `F6` | Start LSP (when off/disconnected) or stop LSP (when running) |
| `F7` | Restart LSP with a **new child PID**, preserving dirty buffer, cursor, selection, undo history, and terminal state |
| `F12` | Go to same-document definition at caret |
| `F2` | Request plain-text completion candidates at caret |
| `Esc` | Dismiss completion overlay and invalidate any in-flight completion request |

## Safe default `rust-analyzer` initialization
`axon-lsp` initializes servers with conservative defaults to reduce workspace code execution. These options are requests to the server. The server runs with your privileges and environment, so only use a trusted binary and workspace.
- `cargo.buildScripts.enable`: `false`
- `cargo.offline`: `true`
- `procMacro.enable`: `false`
- `checkOnSave`: `false`
- `diagnostics.enable`: `true`

Axon does not install language servers or dependencies.

## Validation & security boundaries
- **Same-document definitions only:** external URIs and out-of-bounds positions are rejected.
- **Strict plain-text completions:** `InsertTextFormat::SNIPPET`, untagged `$` snippet `insert_text`, items carrying a server `command` or `additional_text_edits`, `InsertAndReplace` edits, C0/DEL control bytes in inserted text, oversized payloads (`> 240` bytes), and `textEdit` ranges outside the document, across lines or away from the request caret are **rejected** (never silently truncated or transformed).
- **Prefix / `textEdit` replacement:** labels matching the typed identifier come first, preserving server order within each group. Accepting a completion replaces the validated `textEdit` range or contiguous identifier prefix before the caret (`app` → `apple`) as one revision-checked undo transaction. Read-only documents and stale cursor/selection/revision states are refused.
- **Bounded async lifecycle:** dedicated worker thread with bounded channels (`CMD_CAPACITY = 16`, `EVT_CAPACITY = 32`), burst `Sync` coalescing without dropping queued `Definition`/`Completion` commands, `WouldBlock` retry, cancellable `initialize`/requests, and non-blocking off-loop teardown so `F6`/`F7`/exit stay responsive even on a hung server. The controller keeps one stopping worker across F6, F7 and disconnect. Repeated starts coalesce until the old direct child has been reaped. On exit Axon restores the terminal before joining the worker. An initialized server gets up to 250 ms for shutdown and exit. On timeout Axon kills and waits for its own direct child. The grace period excludes OS scheduling and the final process wait. Axon does not manage descendant process trees.
- **CRLF preservation:** sends an LF-normalized shadow copy to `axon-lsp` with bidirectional byte offset mapping so authoritative CRLF buffers are never mutated.
- **Control-character sanitization:** diagnostic messages and display labels neutralize C0/DEL/ESC/CR/LF bytes before rendering.

## Known limitations
- Single-document scope only: cross-file definitions and multi-file workspace edits are not applied.
- Configuration is currently via `AXON_LSP_BIN`/`AXON_LSP_ROOT` environment variables (no interactive workspace trust prompt dialog yet).
- `rust-analyzer` with `buildScripts` and `procMacro` disabled provides syntax and core type diagnostics without proc-macro expansion.
- Automated `macos-latest` CI is temporarily skipped by default per #35 and is not claimed as verified.

## Reproducible verification harnesses
- Fake-server unit & integration tests: `cargo test -p axon-lsp --locked` and `cargo test -p axon-tui --locked`
- Real Linux PTY smoke harness (supports both isolated `rust-analyzer` and hung fake server):
  ```sh
  cargo build --locked -p axon-cli
  python3 crates/axon-tui/tests/lsp_pty_smoke.py --bin target/debug/axon-cli
  ```

The Linux harness uses procfs and Python pidfds. Pass `--hung-only` to run the direct-child PID checks without rust-analyzer. They cover hung initialization, rapid off/on, disconnect, repeated restart, a server ignoring shutdown, terminal restoration and child absence at process exit. For the full run, use the pinned toolchain including rust-src. Pass `--rust-analyzer /absolute/toolchain/bin/rust-analyzer` for a standalone toolchain. The isolated fixture verifies the saved completion text and targets only a verified direct analyzer child for the disconnect test.

### Save notification and size fence (#115)

The terminal tracks a save epoch only after the actual filesystem save
succeeds (even when explicitly saving the same revision). It sends a
bounded exact LF-shadow save snapshot as a queue barrier: flush/sync that
revision before negotiated `textDocument/didSave`, then allow newer edits.
No synthetic notification on open, dirty edit, failed/conflicting save,
or read-only action. A server that does not advertise save support receives
no didSave. If transport backpressure fills the queue, retain the latest
unsent exact saved snapshot and do not advance past its barrier; requests
can report busy. On graceful exit, after terminal restoration, allow up to
500 ms for the queued save notification before ordinary bounded teardown.
A local save is never conditioned on LSP success.
Before creating an owned text shadow or requesting features, reject documents
larger than 1 MiB in raw bytes. Existing explicit trust, offline single-file
mode, normalized LF mapping, and `checkOnSave: false` remain unchanged.

Actual Linux PTY `scripts/lsp_save_pty.py` uses an original synthetic
protocol peer, verifies keyboard Save and Save-and-quit ordering and exact
LF/disk CRLF text. Existing hung-only real process lifecycle test also
checks restoration and direct-child reaping. No new rust-analyzer binary or
rust-src was installed for this change; it does not claim a fresh live
rust-analyzer run beyond the prior pinned-toolchain evidence.

## Opt-in actual pinned analyzer CI

The separate **Live pinned Rust LSP smoke** workflow runs on a disposable
Linux runner when manually dispatched or its workflow definition changes
in a PR. It uses only the previously approved official Rust 1.101.0
rust-analyzer and rust-src components, builds the locked release CLI,
records exact commit/compiler/analyzer and binary hashes, and invokes
the existing actual PTY harness with the direct pinned analyzer binary.
The fixture supplies synthetic rust-project.json/sysroot source, an
isolated temporary HOME, direct toolchain PATH and CARGO_NET_OFFLINE=true.
No provider, user source, external model, Cargo build-script or proc-macro
execution is part of the synthetic analyzer workload. The normal scoped
CI retains its fast hung/fake-server checks rather than installing live
LSP components in every unrelated build.

The actual gate checks F6 off-by-default, same-file definition, completion
prefix replacement, nonzero diagnostics, verified-child disconnect and
restart, current dirty-buffer diagnostics, saved text, child reaping and
terminal restoration. This is a same-file Linux fixture, not broader
arbitrary-project, macOS, Windows interactive, or independent human
pilot acceptance. No package/artifact is uploaded.
