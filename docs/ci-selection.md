# CI impact selection rules (issue #28)

`.github/workflows/check.yml` uses `.github/scripts/select_ci.py` (Python 3 standard library only) together with `cargo metadata --no-deps --format-version 1 --locked` to run only the crates and targets affected by a change.

## Triggers and deduplication

- **Pull requests to `main`**: runs once per PR head; superseded runs for the same PR are cancelled via `concurrency`.
- **Pushes to `main`**: runs on merge commits to `main` (never cancelled in progress). Feature-branch pushes no longer trigger duplicate CI alongside PR workflows.
- **Manual `workflow_dispatch`**: defaults to `full: true` to force a full workspace run across all OSes and WASM.

## Selection rules

| Change type | Mode | Jobs executed |
|---|---|---|
| Shared config / workflow / toolchain (`Cargo.toml`, `Cargo.lock`, `rust-toolchain.toml`, `.github/**`, `.cargo/**`, `crates/*/Cargo.toml`) | `full` | All 3 native OSes (`ubuntu-latest`, `macos-latest`, `windows-latest`, `--workspace`) + `wasm` + `browser.mjs` |
| Unknown path, new crate, failed/empty diff, ambiguous history, or `full: true` | `full` | Same fail-safe full verification |
| Docs-only (`docs/**`, `LICENSE`, `README.md`, `AGENTS.md`, `PRD.md`, `ARCHITECTURE.md`, top-level `*.md`) | `docs-only` | `changes` + `ci-summary` only (no Rust/WASM builds) |
| Crate source changes (including renames — both old and new paths — and deletions) | `scoped` | `fmt` + reverse transitive path dependents on native OSes; `wasm` runs when `axon-core` or `axon-web` is in the closure |

Examples on the current workspace graph (`axon-web` → `axon-core` → `axon-buffer`):
- `crates/axon-cli/**` → `axon-cli` only on native OSes; **skips** `wasm` and unrelated crates.
- `crates/axon-platform/**` → `axon-platform` only on native OSes; **skips** `wasm`.
- `crates/axon-web/**` → `axon-web` on `ubuntu-latest` + `wasm` + `browser.mjs` (skips `macos-latest`/`windows-latest` native matrix).
- `crates/axon-buffer/**` → `axon-buffer`, `axon-core`, `axon-web` on all 3 native OSes + `wasm` core check + `axon-web` release/smoke/browser.
- `crates/axon-core/**` → `axon-core`, `axon-web` on all 3 native OSes + `wasm` core check + `axon-web` release/smoke/browser.

## Aggregate gate (`ci-summary`)

The `ci-summary` job runs with `if: always()` after `changes`, `native`, and `wasm`. It fails if:
- `changes` did not succeed,
- any selected job (`native` or `wasm`) did not succeed (including `failure`, `cancelled`, or unexpected `skipped`), or
- any unselected job failed.

Note: On GitHub Free private repositories, branch-protection/ruleset APIs return HTTP 403 (`Upgrade to GitHub Pro or make this repository public to enable this feature`). No repository settings were modified.

## Tradeoffs

- `cargo fmt --all -- --check` still checks formatting across the workspace on any scoped code change (very fast, catches cross-file style issues).
- Native desktop GUI jobs do not exist yet in Axon; this workflow covers workspace native crates plus the existing `axon-core`/`axon-web` WASM and headless Chrome checks.
- Crate `Cargo.toml` changes intentionally fail safe to `full` because they can alter features, dependencies, or crate targets.

## Running tests locally

```sh
python3 .github/scripts/test_select_ci.py -v
```
