# Linux terminal startup and Unicode cursor evidence · #15

**2026-12-27.** On one shared Linux host, both locked release binaries stayed under the 150 ms first-frame target at p95. The median difference was small. The candidate was faster in 32 of 60 adjacent pairs, with median paired change −0.236 ms (candidate minus baseline). These samples do not establish a speedup or explain earlier slow launches. Keep #15 open for disk-cold measurement and actual glyph shaping.

| Fresh processes, milliseconds | n | p50 | p95 | p99 |
|---|---:|---:|---:|---:|
| [#47 original](m0-tui-startup.json) | 50 | 36.393 | 217.446 | 614.328 |
| [#51 pilot](pilot-startup-b19ca2.json) | 50 | 15.813 | 26.122 | 30.240 |
| [A · rebuilt #47 source](pair-startup.json) | 60 | 14.015 | 33.454 | 122.555 |
| [B · main after #52](pair-startup.json) | 60 | 14.071 | 22.988 | 55.606 |

The historical rows are separate host sessions. Do not pool them. #47 retains all five observations over 150 ms. The pilot series is an exact copy of [#51 raw evidence](https://github.com/uranium89/axon/pull/51#issuecomment-8107287165) for b19ca2f6be3439ad3d30c679dc0dd240da144c93, extracted Linux executable SHA-256 `6fbe18c47adb10179f28f09c43cf5ae11e02f727c3ee58aa71e6c74eb71fb958`. Its explicit target build differs from the native host build here.

## Matched experiment

A is 4b32ee7fea85ad828cb7c254e361b2fe6eff1832, the **measured revision** recorded by #47. Its rebuilt executable matches the [historical hash](m0-tui-startup.md). B is 76a09bafd413033562d036c838e505b364f97124. Each JSON records source, executable and lockfile hashes, timestamps, load averages, CPU quota and cgroup counters. Linux 6.18.64 x86-64, AMD EPYC 7763, 4 CPU quota, 16 GiB memory limit, Python 3.12.14, Rust/Cargo 1.101.0. Host one-minute load was 2.55 at both startup boundaries. Cgroup throttled time did not increase during startup. This does not exclude scheduling effects.

Each mode used 30 ABBA blocks, switching the first binary on alternate pairs. Each launch opened the same freshly written 1,048,626-byte fixture within that mode. Executable hashes were read before timing. No cache eviction, privileged operations, warmup exclusion or outlier removal. Treat filesystem caches as warm or uncontrolled. The original harness times from immediately before spawning to PTY receipt of the cursor marker for the first frame. It validates 23 Unicode rows and a status row in an 80×24 terminal and requires a clean quit. No source instrumentation in the startup or navigation binaries. Percentiles use nearest rank, so startup p99 is the maximum.

## Navigation and width

[Separate navigation run](pair-cursor.json) after first-frame validation, 60 processes per binary, 23 successive Right keys each. Time from immediately before writing the arrow sequence to reading the expected row-one cursor marker. Wait for each response before sending the next key. All 2,760 expected positions arrived. These are repeated inputs within processes, not independent launches.

| PTY cursor update, milliseconds | n | p50 | p95 | p99 |
|---|---:|---:|---:|---:|
| A | 1,380 | 0.341 | 0.808 | 2.546 |
| B | 1,380 | 0.344 | 0.867 | 2.410 |

One-based column 1 advanced to 29 in 23 grapheme moves. 界, Ａ, 👩🏽‍💻, 🇻🇳 and 🦀 each advanced two cells. Decomposed e + U+0301 advanced one. Both builds met 25 ms at p95 for this narrow navigation workload. This excludes insertion latency, terminal pixel presentation, font fallback, glyph shaping, bidi, IME and GPU rendering.

## Separate phase probe

[Diagnostic builds](pair-phases.json) used temporary source copies. Five child timestamps bracket document open, viewer setup, frame preparation and Ratatui draw. Only after draw does the probe write timestamps to a separate stderr pipe. This series omits spawn and work before document open. It cannot be subtracted from the uninstrumented series. Separate p95s are not additive.

| Phase, in raw array order | A p50 / p95 ms | B p50 / p95 ms |
|---|---:|---:|
| DocumentSession::open_from_fs, including editor setup | 10.518 / 17.833 | 10.788 / 17.634 |
| Viewer and terminal setup to first loop | 0.170 / 0.373 | 0.198 / 0.454 |
| Frame preparation including snapshot, clipping and overlays | 0.111 / 0.228 | 0.116 / 0.249 |
| Draw including layout, diff and terminal writes | 0.260 / 0.563 | 0.282 / 0.757 |
| Signed parent observation minus child draw return | 0.018 / 0.131 | 0.018 / 0.122 |

The diagnostic uses the shared system wall clock for cross-process timestamps, subject to clock adjustment. The parent stamps immediately after detecting the final cursor sequence. Writes may be visible before draw returns. One A sample was −0.038424 ms and is retained. The signed gap includes scheduling and detection and cannot isolate transport latency. Main startup and input timing use a monotonic clock. Document opening was the largest measured child phase on this fixture. Profile that path before considering an optimization.

## Reproduce

Use Linux with cgroup v2 and Python 3.11+. Run from the checkout containing these scripts. Select the same Rust 1.101.0 toolchain in this shell for both source trees, including the older baseline whose original pin differs. Use an existing locked dependency cache and default Axon keybindings. The harness reads Git HEAD for metadata and expects clean, freshly built trees. Do not point it at stale binaries.

```sh
set -e
work=$(mktemp -d)
git worktree add --detach "$work/A" 4b32ee7fea85ad828cb7c254e361b2fe6eff1832
git worktree add --detach "$work/B" 76a09bafd413033562d036c838e505b364f97124
export RUSTUP_TOOLCHAIN=1.101.0
unset CARGO_TARGET_DIR
for tree in "$work/A" "$work/B"; do
  (cd "$tree" && rustc -V && cargo build --release --locked --offline -p axon-cli)
done
python3 -B scripts/startup_pair.py "$work/A" "$work/B" > "$work/startup.json"
python3 -B scripts/startup_pair.py "$work/A" "$work/B" --mode cursor > "$work/cursor.json"
python3 -B scripts/startup_probe.py "$work/A" "$work/B"
python3 -B scripts/startup_pair.py "$work/A" "$work/B" --mode phases > "$work/phases.json"
python3 -B -m unittest discover -s scripts -p test_tui_startup.py -v
```

Each runs_ns entry is a label and an array of nanoseconds in launch order. Startup has one interval per launch, cursor has one per successive column in columns, and phases has the five intervals above. summary_ms gives per-index distributions, pooled_ms combines the 23 cursor steps. Diagnostics require the two known source layouts. The probe refuses missing or ambiguous anchors and writes binaries under target/probe only. No raw cache control, real GPU, IME or 100 MiB memory test was attempted here.
