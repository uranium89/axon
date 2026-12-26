# Linux TUI startup to first complete PTY frame

On 2026-12-26, 50 fresh launches of the release editor on Codex Cloud
produced **p95 217.446 ms**, above the initial 150 ms target and the
100 ms stretch target. Five launches exceeded 150 ms. All 50 rendered
the expected content and exited cleanly. Keep the slow samples in the
[raw results](m0-tui-startup.json). This shared host has no matched prior
TUI baseline, so the spread alone cannot establish a regression or its cause.

| Min | p50 | p95 | p99 | Max | Population standard deviation |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 15.220 ms | 36.393 ms | 217.446 ms | 614.328 ms | 614.328 ms | 115.122 ms |

Percentiles use nearest rank. With 50 launches p99 equals the maximum.
The JSON records elapsed nanoseconds in launch order and the fixture SHA-256.

## Measurement boundary

Each sample starts immediately before Python launches the real axon-cli
with the document path in a new 80×24 Linux PTY (TERM=xterm-256color).
The monotonic clock stops on receipt of the first Ratatui draw's show-cursor
and home sequence. This includes process creation, document loading, terminal
initialization, layout, drawing, PTY delivery and reader scheduling.

The harness checks that the first frame contains all 23 rows of Unicode
content and the file status on row 24. Setup escapes alone cannot pass.
It sends Ctrl+Q after timing and requires a clean exit. A timeout or bad
frame aborts the run. Recheck the detector if the rendering backend changes.

The generator repeats one fixed line to 1,048,626 bytes with CJK, fullwidth
Latin, a decomposed accent, a skin-tone ZWJ emoji, a flag and a crab emoji.
The file is written once before sampling. Each process starts cold, with
the OS page cache left warm or uncontrolled. No samples were discarded.
This measures observable terminal output. Terminal emulator pixel presentation,
disk-cold startup, GPU rendering, glyph shaping and bidi remain unmeasured.
The [earlier headless probe](m0-startup-shaping-baseline.md) timed a different
executable path and workload.

## Reproduce

- Editor source at 4b32ee7fea85ad828cb7c254e361b2fe6eff1832.
- Linux 6.18.64 x86_64, AMD EPYC 7763, four CPU equivalents by cgroup quota,
  16 GiB memory limit, Python 3.12.14. Use Linux and Python 3.11 or newer.
- Explicit Rust 1.101.0 (4fe83d837) and Cargo 1.101.0 (6b5fa4792) on PATH.
  The source revision still pinned 1.88.0. Select the measurement toolchain
  locally without changing the global default. Use the locked dependency cache.
- Release executable SHA-256 2e98634c4e8bad299204444d959750d9f87da29caae6662fc4fcd3934d064db6.

Run from the repository root with the benchmark scripts present.

```sh
rustc --version
cargo --version
cargo build --release --locked --offline -p axon-cli
python3 -B -m unittest discover -s scripts
python3 -B scripts/tui_startup.py --samples 50 > /tmp/axon-startup.json
```
