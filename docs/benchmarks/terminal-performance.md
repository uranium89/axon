# Repeated actual terminal benchmark · #130

The Linux release benchmark launches a fresh Axon process for each
observation through a disposable PTY (36 rows × 120 columns). It creates
an exact 0, 1, 10 and 100 MiB synthetic UTF-8/CRLF fixture with short lines
and combining/wide characters. One file per size is reused; cache is
uncontrolled and often warm. The fixture bytes and SHA-256 are recorded,
and every trial verifies unchanged source after visible edit, one undo,
explicit dirty-discard and terminal restoration.

Run on a chosen Linux reference machine with the reviewed exact revision,
pinned toolchain and cached locked dependencies:

```sh
cargo build --release --locked -p axon-cli
python3 -B scripts/terminal_performance.py --binary target/release/axon-cli --samples 30
```

An optional `--fixture-dir` points to an existing directory on the desired
filesystem; the script creates and removes only its own temporary data.
Use `--sizes 0,1,10,100` (default) and 1–100 fresh launches per size.
Use the same binary hash, fixture shape, viewport, hardware and cache policy
for meaningful comparisons. The JSON records checkout commit (not
independently binary provenance), binary SHA-256, CPU model/count, kernel,
architecture, filesystem type, Python, fixture checksum and all raw
observations. CI builds the binary from its checked-out PR head.

Metrics:

- First frame: host-side PTY setup and process startup to a complete
  observed editor frame/status and cursor position. This includes setup
  and observation overhead rather than a purely internal startup phase.
- Edit/undo: terminal input to visible changed/restored body. These are
  observed UI latencies, not headless core transaction durations.
- RSS from the child process's actual Linux /proc status: first frame,
  after a defined 100 ms quiet interval, after undo, and peak through undo.
  Excludes subprocesses; not GPU memory. Zero-byte fixture represents
  empty-editor memory under this specific observation window.
- Nearest-rank p50, p95 and p99 with min/max for each measure; disclose
  sample count. A p99 from 30 observations is the observed maximum,
  not an independently precise tail estimate.

The dedicated [terminal performance workflow](../../.github/workflows/terminal-performance.yml)
runs manually or on PRs changing the benchmark harness/workflow only;
regular CLI PRs retain the cheaper functional single-sample 100 MiB
smoke. All inputs are synthetic; raw observations appear in CI logs,
not uploaded packages or artifacts. Compare with the PRD budgets as
observations, not as proof of disk-cold native SSD performance. The
filesystem type does not prove underlying hardware. No global cache
flush, device control, macOS/Windows interactive benchmark, actual GPU
shaping or release approval is implied. #15 remains open until the
reference-machine cold-start and shaping evidence is satisfied.
