# M2.5 private pilot report · #13

**Decision pending.** No public release. Baseline 8c210ca18f08e60510087d67044db9975726b8cb, Rust 1.101.0, locked Cargo dependencies. The PR evidence records the exact candidate SHA, CI links and measured package hashes. Each package carries BUILD.json. Never substitute the merge SHA for the tested candidate.

## Automation and coverage

The Private terminal pilot workflow runs on same-repository packaging PRs or manual dispatch. Packages remain on disposable runners and are never uploaded. Job summaries contain SHA-256 values only as build evidence. They do not provide private download links. Rebuild locally from the exact checkout with [the pilot guide](terminal-pilot.md). Each build tests ZIP integrity, help/version and argument/open failures from an extracted executable. Linux adds a PTY edit, dirty-quit cancellation, UTF-8/CRLF save and terminal restoration. Windows CLI smoke leaves interactive ConPTY behavior unverified. macOS packaging, signing and testing remain pending. Browser checks are separate from native packaging.

| Requirement | Evidence and remaining work |
|---|---|
| E01, E02, E04, E09 | Linux smoke covers a single existing document and normal restoration. Directory/empty startup, conflict recovery, clipboard, panic and resize require separate verification. |
| E03, E05, E06 | Exercise search/replace, picker, remapping and palette manually. No full acceptance claim. |
| E07, E08 | Rust highlighting and opt-in same-file LSP only. Other grammars, save notification and full workflow acceptance remain open. |
| E10 | No 100 MiB acceptance measurement in this run. |

The [prior startup sample](benchmarks/m0-tui-startup.json) measured p95 217.446 ms above the 150 ms target. See [conditions](benchmarks/m0-tui-startup.md) and #15. Remeasure startup, input p95 and memory on the candidate before sign-off. No fresh performance claim.

## Human gates

Zero of five independent pilot users recorded here. Use clean copies and no assistance. Each participant should open/edit/save, search and replace then undo, navigate via picker and palette, resize and check Unicode, cancel dirty quit, attempt a conflicting save and verify recovery. Preserve both versions. Stop and file a private blocker for data loss, a silent overwrite or broken terminal state.

| Participant | OS, terminal, CPU, commit and ZIP hash | Tasks completed unaided | Recovery, feedback and issue links |
|---|---|---|---|
| 1 | Pending | — | — |
| 2 | Pending | — | — |
| 3 | Pending | — | — |
| 4 | Pending | — | — |
| 5 | Pending | — | — |

Include Linux and Vinh's macOS pilot after approval. Use anonymous notes with no source text or credentials. No telemetry. Record any unsupported terminals. The ZIP includes the project's Apache-2.0 LICENSE. Dependency notices and brand clearance (#2), security and release risk review (#20), critical defect triage, performance budgets and explicit owner approval remain outstanding. The pilot uses read-only repository access in CI, no release step and no automatic analyzer startup.
