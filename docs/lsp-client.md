# Opt-in Native LSP Client (`axon-lsp` + `axon-tui`)

Axon's terminal editor integrates an optional, single-document native LSP client (issue #11 / AX-010). It is **disabled by default** and never spawns a language server automatically when opening a file.

## Opt-in trust requirements
To enable LSP for a session, you must explicitly provide **both**:
1. `AXON_LSP_BIN`: path to a trusted language server executable (validated as an existing regular file, e.g., the pinned `rust-analyzer` binary).
2. `AXON_LSP_ROOT`: path to a trusted workspace root directory (validated as an existing directory that canonically contains the opened document).

Files outside `AXON_LSP_ROOT` are refused. Inside the editor, LSP only starts after an explicit keypress:

| Key | Action |
|---|---|
| `F6` | Start LSP (when off/disconnected) or stop LSP (when running) |
| `F7` | Restart LSP with a **new child PID**, preserving dirty buffer, cursor, selection, undo history, and terminal state |
| `F12` | Go to same-document definition at caret |
| `F2` | Request plain-text completion candidates at caret |
| `Esc` | Dismiss completion overlay and invalidate any in-flight completion request |

## Safe default `rust-analyzer` initialization
`axon-lsp` initializes servers with conservative defaults so opening or editing a file never triggers arbitrary workspace build commands or macro execution:
- `cargo.buildScripts.enable`: `false`
- `cargo.offline`: `true`
- `procMacro.enable`: `false`
- `checkOnSave`: `false`
- `diagnostics.enable`: `true`

No extra crates or tools are downloaded by Axon.

## Validation & security boundaries
- **Same-document definitions only:** external URIs and out-of-bounds positions are rejected.
- **Strict plain-text completions:** `InsertTextFormat::SNIPPET`, untagged `$` snippet `insert_text`, items carrying a server `command` or `additional_text_edits`, `InsertAndReplace` edits, C0/DEL control bytes in inserted text, oversized payloads (`> 240` bytes), and out-of-bounds `textEdit` ranges are **rejected** (never silently truncated or transformed).
- **Prefix / `textEdit` replacement:** accepting a completion replaces the validated `textEdit` range or contiguous identifier prefix before the caret (`app` → `apple`) as one revision-checked undo transaction. Read-only documents and stale cursor/selection/revision states are refused.
- **Bounded async lifecycle:** dedicated worker thread with bounded channels (`CMD_CAPACITY = 16`, `EVT_CAPACITY = 32`), burst `Sync` coalescing without dropping queued `Definition`/`Completion` commands, `WouldBlock` retry, cancellable `initialize`/requests, and non-blocking off-loop teardown so `F6`/`F7`/exit stay responsive even on a hung server. On restart, the new worker waits for the previous worker to finish killing/reaping its child before spawning a new PID (no overlapping analyzers or orphans).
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
  python3 crates/axon-tui/tests/lsp_pty_smoke.py --bin target/debug/axon-cli
  ```
