# M0 baseline: headless startup and Unicode cell-layout spike (issue #15)

Recorded on **2026-12-26** from branch `antigravity/15-startup-shaping-baseline` (base `main` at `1e5f412`).

> **Scope disclosure:** These numbers are a **std-only, headless baseline** for subprocess spawn overhead and scalar-level display-width scanning. They do **not** measure real TUI first paint, GPU/GPUI rendering, cold disk page-cache eviction, HarfBuzz/CoreText/DirectWrite glyph shaping, bidi reordering, or grapheme-cluster ZWJ shaping.

## Environment and flags

- **Host OS:** Linux `6.18.65` `x86_64`
- **CPU:** Intel(R) Xeon(R) Platinum 8581C CPU @ 2.10GHz (4 vCPUs)
- **Memory:** 15 GiB RAM (15 GiB available), 8.0 GiB swap
- **Toolchain (pre-installed):** `/opt/rustup/toolchains/stable-x86_64-unknown-linux-gnu` (`rustc 1.100.0 (0ef1bc386 2026-11-09)`, `cargo 1.100.0 (3acc79c0c 2026-11-05)`), invoked directly with `PATH` excluding `/opt/cargo/bin` and `--offline --locked`
- **Third-party crates:** none (`Cargo.lock` unchanged)
- **Build profile:** `release` (`[optimized]`)
- **Command:** `cargo run -p axon-cli --release --offline --locked --example m0_startup_shaping`

## Fixture identity (generated from seed, not checked in)

- **Seed:** `0x41584f4e00000015`
- **Bytes:** `1048615` (~1 MiB)
- **FNV-1a 64-bit checksum:** `0x069a539ee96fbcc4`
- **Contents:** UTF-8 BOM, ASCII code with tabs, combining diacritics, CJK wide text and fullwidth punctuation, Hangul, emoji/ZWJ/skin-tone/flag sequences, RTL/bidi samples (`مرحبا`, `שלום`), mixed CRLF/LF endings
- **Counts:** `scalars=694811`, `lines=26275`, `wide=135160`, `zero_width=56353`, `crlf=11318`, `lf=14957`, `max_line_width=37`

## Measured results

| Benchmark | Samples | Min (ms) | p50 (ms) | p95 (ms) | p99 (ms) | Max (ms) | Notes |
|---|---:|---:|---:|---:|---:|---:|---|
| Minimal subprocess startup (`--startup-probe`) | 30 | 1.413 | 1.626 | 1.832 | 3.244 | 3.244 | Warm OS page cache; spawn -> read `ready\n` -> exit 0; no TUI/GPU init |
| Full 1 MiB Unicode layout scan (`analyze_layout`) | 30 | 3.756 | 3.811 | 3.981 | 4.261 | 4.261 | Scalar-level width estimator + EOL/tab stats; no HarfBuzz/bidi |

## Reference targets (from PRD.md / ARCHITECTURE.md — not yet validated)

- TUI cold startup to first usable frame: p95 ≤ 150 ms initial (≤ 100 ms stretch)
- GPUI desktop startup: p95 ≤ 500 ms
- Core insert/delete on 10 MiB text: p95 ≤ 1 ms
- TUI input-to-visible-update: p95 ≤ 25 ms

## Follow-up gaps for #15 / later milestones

1. Measure disk-cold startup separately. See the [Linux PTY first-frame results](m0-tui-startup.md) for fresh processes with uncontrolled page cache.
2. Preserve the scalar estimate as a historical comparison. The production buffer and TUI now use `unicode-segmentation` 1.14.0 and `unicode-width` 0.2.3 for graphemes and terminal cells.
3. Measure real **glyph shaping** (HarfBuzz / CoreText / DirectWrite) on a GPU-capable host when GPUI desktop (#2 / M3) is evaluated.
4. Use the repository toolchain pin (`1.101.0` after #46) for future runs. Record macOS and Windows results separately when suitable hosts and harnesses are available.
