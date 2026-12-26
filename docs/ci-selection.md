# CI impact selection & two-tier OS policy (#28, #31)

`.github/workflows/check.yml` uses `.github/scripts/select_ci.py` (Python 3 standard library only) together with `cargo metadata --no-deps --format-version 1 --locked` and source-level portability scanning to select only the crates, targets, and operating systems required for a change.

## Rationale (two-tier policy)

GitHub-hosted `macos-latest` runners on private repositories frequently experience 6–15+ minute queue stalls while `ubuntu-latest`, `windows-latest`, and `wasm` complete in ~20–35s. Running `macos-latest` on pure-portable edits adds queue latency without proportional risk reduction. The two-tier policy removes that bottleneck **without** weakening OS-specific, release, or nightly coverage.

## Triggers and deduplication

- **Pull requests to `main`**: runs once per PR head; superseded runs for the same PR are cancelled via `concurrency`.
- **Pushes to `main`**: runs impact-selected CI (no duplicate full CI for portable merges); never cancelled in progress.
- **Release candidates / tags (`v*`, `rc*`, `*-rc*`)**: always runs **full** 3-OS + `wasm` + `browser.mjs` verification (**no publication**).
- **Nightly schedule (`0 3 * * *` UTC)**: runs **full** 3-OS + `wasm` + `browser.mjs` verification on `main`.
- **Manual `workflow_dispatch`**: defaults to `full: true` to force a full cross-platform run.

## Selection rules

| Change type | Mode / Tier | Jobs executed |
|---|---|---|
| Nightly `schedule`, release tag (`refs/tags/*`), `workflow_dispatch` (`full: true`) | `full` / `full` | All 3 native OSes (`--workspace`) + `wasm` + `browser.mjs` |
| Shared config / workflow / toolchain (`Cargo.toml`, `Cargo.lock`, `rust-toolchain.toml`, `.github/**`, `.cargo/**`, `crates/*/Cargo.toml`) | `full` / `full` | All 3 native OSes (`--workspace`) + `wasm` + `browser.mjs` |
| Unknown path, new crate, failed/empty diff, or ambiguous history | `full` / `full` | Fail-safe full verification |
| Docs-only (`docs/**`, `LICENSE`, `README.md`, `AGENTS.md`, `PRD.md`, `ARCHITECTURE.md`, top-level `*.md`) | `docs-only` / `docs-only` | `changes` + `ci-summary` only |
| OS-specific crates (`axon-platform`, `axon-tui`, `axon-host`, `axon-lsp`, `axon-agent`, `axon-server`, `axon-gpui`), deleted/unreadable source files, or source files containing OS/target/FFI constructs (`target_os`, `target_family`, `target_env`, `target_vendor`, `target_endian`, `cfg(unix/windows/macos/linux/...)`, `std::os::`, `std::process::`, `std::fs::`, `extern "C"`, `#[link(...)]`, `unsafe`) | `scoped` / `os-specific` | `fmt` + all 3 native OSes for affected reverse transitive dependents; `wasm` if `axon-core`/`axon-web` affected |
| Demonstrably portable crates/sources only (e.g., `axon-buffer`, `axon-core`, `axon-web`, pure-portable files) | `scoped` / `portable` | `fmt` + `ubuntu-latest` for affected reverse transitive dependents; `wasm` + `browser.mjs` if `axon-core`/`axon-web` affected (**skips `macos-latest`**) |

## Post-merge regression handling

If the nightly `schedule` run on `main` fails on `macos-latest` or `windows-latest`:
1. File/reopen a bug issue with the exact failing commit SHA, job ID, and log snippet.
2. Fix forward (or revert if urgent) in a dedicated PR—which automatically gets full 3-OS verification when it touches OS-specific code or config.
3. Add a regression test covering the OS-specific behavior.

## Aggregate gate (`ci-summary`)

The `ci-summary` job runs with `if: always()` after `changes`, `native`, and `wasm` with no `continue-on-error`. It fails if `changes` did not succeed, any selected job failed/cancelled/abandoned/unexpectedly skipped, or any unselected job failed.

## Running tests locally

```sh
python3 .github/scripts/test_select_ci.py -v
```
