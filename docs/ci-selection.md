# CI impact selection & temporary macOS opt-in policy (#28, #31, #35)

`.github/workflows/check.yml` uses `.github/scripts/select_ci.py` (Python 3 standard library only) together with `cargo metadata --no-deps --format-version 1 --locked` and source-level portability scanning to select only the crates, targets, and operating systems required for a change.

Protocol-only Rust changes check both `axon-protocol` and `axon-core` on wasm32 without a browser job. Core or web changes still run the web build and browser smoke.

## Temporary macOS policy (#35)

> **Important:** Automated `macos-latest` CI is **temporarily skipped by default** across **all** automatic CI runs (portable, OS-specific, full, nightly `schedule`, release/RC tags, and default `workflow_dispatch`) due to repeated 15-minute GitHub-hosted macOS runner queue timeouts when the repository was private.
>
> **macOS support is NOT automatically revalidated by default CI.** Vinh personally tests macOS locally on release. Skipped macOS runs are **never** reported as passed.

To manually run `macos-latest` (or easily restore it later), trigger **`workflow_dispatch`** on `Rust checks` with:
- `full: true`
- `include_macos: true`

## Triggers and deduplication

- **Pull requests to `main`**: runs once per PR head; superseded runs for the same PR are cancelled via `concurrency`.
- **Pushes to `main`**: runs impact-selected CI (never cancelled in progress).
- **Release candidates / tags (`v*`, `rc*`, `*-rc*`)**: runs **full** (`ubuntu-latest`, `windows-latest`, `wasm` + `browser.mjs`; no publication; `macos-latest` skipped unless opted in manually).
- **Nightly schedule (`0 3 * * *` UTC)**: runs **full** (`ubuntu-latest`, `windows-latest`, `wasm` + `browser.mjs`).
- **Manual `workflow_dispatch`**: defaults to `full: true`, `include_macos: false`.

## Selection rules

| Change type | Mode / Tier | Default Jobs Executed | With `include_macos: true` |
|---|---|---|---|
| Nightly `schedule`, release tag (`refs/tags/*`), `workflow_dispatch` (`full: true`) | `full` / `full` | `ubuntu-latest`, `windows-latest` (`--workspace`), `wasm` + `browser.mjs` | adds `macos-latest` |
| Shared config / workflow / toolchain (`Cargo.toml`, `Cargo.lock`, `rust-toolchain.toml`, `.github/**`, `.cargo/**`, `crates/*/Cargo.toml`) | `full` / `full` | `ubuntu-latest`, `windows-latest` (`--workspace`), `wasm` + `browser.mjs` | adds `macos-latest` |
| Unknown path, new crate, failed/empty diff, or ambiguous history | `full` / `full` | Fail-safe `ubuntu-latest`, `windows-latest`, `wasm` + `browser.mjs` | adds `macos-latest` |
| Docs-only (`docs/**`, `LICENSE`, `README.md`, `AGENTS.md`, `PRD.md`, `ARCHITECTURE.md`, top-level `*.md`) | `docs-only` / `docs-only` | `changes` + `ci-summary` only | same |
| OS-specific crates (`axon-platform`, `axon-tui`, `axon-host`, `axon-lsp`, `axon-agent`, `axon-server`, `axon-gpui`), deleted/unreadable source files, or changed `.rs` files with OS/target/process/fs/FFI/`unsafe` constructs | `scoped` / `os-specific` | `fmt` + `ubuntu-latest`, `windows-latest` for reverse transitive dependents; `wasm` if `axon-core`/`axon-web` affected | adds `macos-latest` |
| Demonstrably portable crates/sources only (`axon-buffer`, `axon-core`, `axon-web`, pure-portable files) | `scoped` / `portable` | `fmt` + `ubuntu-latest` for reverse transitive dependents; `wasm` + `browser.mjs` if `axon-core`/`axon-web` affected | unchanged (portable) |

## Aggregate gate (`ci-summary`)

The `ci-summary` job runs with `if: always()` after `changes`, `native`, and `wasm` with no `continue-on-error`. It fails if `changes` did not succeed, any selected job failed/cancelled/abandoned/unexpectedly skipped, or any unselected job failed.

## Running tests locally

```sh
python3 .github/scripts/test_select_ci.py -v
```
