# M2.5 private pilot report · #13

**Decision pending; not release-ready.** No public release or package
distribution is authorized. This evidence review is based on main
`81ebc0d097f58c7dd70c6daf243ac5ca5e0f85f5` (2026-12-27, Rust 1.101.0).
The rows below aggregate earlier independently tested PR heads; they do
not claim one complete acceptance run on the packaging candidate.

## Private packaging and verification

The [Private terminal pilot workflow](../.github/workflows/terminal-pilot.yml)
runs on same-repository packaging PRs or manual dispatch. It builds the exact
candidate SHA with locked dependencies, verifies all members including
BUILD.json and the third-party notices, and exercises the extracted binary.
Linux adds actual PTY edit/quit/save/restoration; Windows checks native
executable smoke (not interactive ConPTY). The new candidate's PR CI logs
record its exact tested SHA, canonical Git Cargo.lock SHA-256, the actual
checkout lock SHA-256, and ZIP SHA-256. Checkout line-ending conversion
can change the latter lock digest without changing the parsed package graph. Never substitute the squash
merge SHA for the tested candidate, or assume a previous candidate's hash
matches a new checkout.

Packages stay on disposable runners; they are never uploaded. Job summaries
contain hashes as build evidence, **not download links**. Rebuild locally
from the reviewed exact SHA using [the pilot guide](terminal-pilot.md).
macOS CI remains off by owner decision; the owner will test on their Mac
after an approved release. No macOS packaging, signing, or native test
is claimed. A successful private ZIP smoke is not public release approval.

## P0 acceptance evidence

| Requirement | Verified automated slice | Remaining gate |
|---|---|---|
| E01 | [#109](https://github.com/uranium89/axon/pull/109): directory picker, clean placeholder, explicit `--new`, exact no-clobber save and refusal in Linux PTY. | Independent human pilot on intended OS/terminal. |
| E02 | [#114](https://github.com/uranium89/axon/pull/114): session-local Unicode/CRLF clipboard, cut/paste, undo, read-only and file switches. Core/buffer Unicode tests also run. | No OS clipboard dependency or interoperability claim; human pilot. |
| E03 | [#111](https://github.com/uranium89/axon/pull/111): literal/regex, bounded background work, strict capture preview, confirmation and one undo, actual Linux PTY. | Human pilot, regex bounds and unsupported matches documented. |
| E04 | [#105](https://github.com/uranium89/axon/pull/105), [#107](https://github.com/uranium89/axon/pull/107): Linux opt-in checkpoint/crash/restart, conflict refusal, explicit reviewed copy and no-clobber export. Existing regular-file saves preserve edits on conflict. | Existing compare-then-rename can race an uncooperative external writer in its narrow documented interval; no guarantee of cross-process CAS. Windows/macOS journal UX and human workflows not established. |
| E05 | [#109](https://github.com/uranium89/axon/pull/109), [#125](https://github.com/uranium89/axon/pull/125): actual picker excludes oversized, invalid UTF-8, late NUL and symlink candidates upfront; bounded full-file/aggregate scan, skipped/partial status and revalidation. Unix scoped no-follow reads; prior session retained on refusal. | [#121](https://github.com/uranium89/axon/issues/121): complete .gitignore semantics pending dependency approval; human and Windows concurrent-parent-race gates remain. |
| E06 | [#123](https://github.com/uranium89/axon/pull/123): actual default/modal typing, navigation, active remaps/help/palette, overlay focus, read-only, undo and reset on file switch. | Human keyboard-only pilot; not full Vim emulation. |
| E07 | [#49](https://github.com/uranium89/axon/pull/49): Rust Tree-sitter highlighting and stale result discard, plain text fallback. | [#113](https://github.com/uranium89/axon/issues/113): TypeScript/TSX, JSON, YAML grammars and license/ABI/CI pending approval. |
| E08 | [#50](https://github.com/uranium89/axon/pull/50): opt-in rust-analyzer actual same-file diagnostics/definition/completion/lifecycle work; [#116](https://github.com/uranium89/axon/pull/116): actual terminal Save / Save+quit wire tests against negotiated fake LSP with exact LF shadow. | Fresh full live analyzer workflow on the current candidate, cross-file/project behavior beyond documented scope, human pilot. No automatic startup. |
| E09 | [#120](https://github.com/uranium89/axon/pull/120): actual Linux PTY normal, I/O error, panic unwind, partial mode entry and retry, permission/UTF-8/binary/missing errors before setup, actual resize/dirty/caret and save. | SIGKILL/panic-abort or an inaccessible device cannot guarantee immediate restore; interactive Windows/macOS smoke pending. |
| E10 | [#118](https://github.com/uranium89/axon/pull/118), [#125](https://github.com/uranium89/axon/pull/125), [#131](https://github.com/uranium89/axon/pull/131): exact 100 MiB release CLI UTF-8/CRLF, plain text, visible edit/undo, unchanged hash, restoration, input limits, 30 fresh processes per fixture. | Repeated hosted measurements are not the cold native-SSD/fixed-hardware p95 gate; initially oversized lines refused, subsequently edited very long lines still a limit. |

## Performance evidence and gates

Actual Linux hosted release smoke for exactly 104,857,600 bytes, with
synthetic multiline UTF-8/CRLF and uncontrolled filesystem cache:

| Exact tested PR head / run | First frame | Edit | Undo | RSS at first frame | Peak through first frame |
|---|---:|---:|---:|---:|---:|
| `62a5e672cea726be549af0033422ba92217787c0` / [run 52084620786](https://github.com/uranium89/axon/actions/runs/52084620786) | 757.39 ms | 0.65 ms | 0.54 ms | 123168 KiB | 223944 KiB |
| `5905641022d5f4193d8ae619e03066607343934a` / [run 52086836708](https://github.com/uranium89/axon/actions/runs/52086836708) | 830.34 ms | 0.66 ms | 0.58 ms | 122988 KiB | 223816 KiB |

Each run is one observation on a hosted x86_64 Ubuntu runner, not a percentile
or controlled regression benchmark. The [earlier startup sample](benchmarks/m0-tui-startup.json)
had p95 217.446 ms above the 150 ms initial gate. The later
[paired TUI measurement](benchmarks/startup-pair.md) uses a different warm/uncontrolled
fixture and does not establish disk-cold or actual GPU shaping performance.
The [repeated terminal benchmark #131](https://github.com/uranium89/axon/pull/131)
used 30 fresh release processes per size (120 total) on a hosted AMD EPYC
7763, four available CPUs, 36×120 terminal, uncontrolled filesystem cache.
[Run 52092465994](https://github.com/uranium89/axon/actions/runs/52092465994)
tested merge-ref tree equal to PR head
`7635f218d121af09a8f23c05e1eb7080c13a615e`, and recorded raw samples,
host and binary hash. Observed nearest-rank p95:

| Fixture | First usable frame | Edit-to-visible | Undo-to-visible | Idle RSS | Peak through undo |
|---|---:|---:|---:|---:|---:|
| 0 MiB | 2.19 ms | 0.78 ms | 0.40 ms | 5124 KiB | 5300 KiB |
| 1 MiB | 12.28 ms | 1.74 ms | 0.82 ms | 6424 KiB | 6528 KiB |
| 10 MiB | 93.25 ms | 1.80 ms | 0.78 ms | 17060 KiB | 25616 KiB |
| 100 MiB | 907.25 ms | 1.58 ms | 1.00 ms | 123244 KiB | 224020 KiB |

These observed process/frame results are not the core-only edit budget,
cold page-cache result, fixed reference machine, or actual GPU benchmark.
Do not infer performance of unrelated candidates/platforms. Keep
[#15](https://github.com/uranium89/axon/issues/15) open for matched hardware,
cold SSD and real shaping/renderer validation.

## Human gates

Zero of five independent pilot users are recorded. Automated PTY/browser
fixtures are not human pilots. Use clean disposable copies, no assistance.
Each participant should open/edit/save, search and replace then undo,
navigate via picker and palette, resize and check Unicode, cancel dirty
quit, attempt a conflicting save and verify recovery. Preserve both
versions. Stop and privately triage any data loss, silent overwrite or
broken terminal state.

| Participant | OS, terminal, CPU, commit and ZIP hash | Tasks completed unaided | Recovery, feedback and issue links |
|---|---|---|---|
| 1 | Pending | — | — |
| 2 | Pending | — | — |
| 3 | Pending | — | — |
| 4 | Pending | — | — |
| 5 | Pending | — | — |

Use anonymous notes with no source text or credentials. No telemetry.
Record unsupported terminals. Dependency notices are included in the ZIP;
[brand clearance and GPUI feasibility #2](https://github.com/uranium89/axon/issues/2),
[release hardening #19](https://github.com/uranium89/axon/issues/19),
[risk review #20](https://github.com/uranium89/axon/issues/20), critical defect
triage, performance gates, human pilots and explicit maintainer approval
remain outstanding. M2 stays open until its actual acceptance gates are met.
