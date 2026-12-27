# Atomic batch fix (#63) — edit timing check

Date: 2026-12-27, Dot Linux cloud, x86_64, pinned Rust 1.101.0,
release profile, locked existing dependencies, same host. The correctness
fix validates original coordinates and stages multi-edit batches on a
structurally shared rope; ordinary one-edit application remains direct.
Undo/redo keeps a history group intact until every step can be applied.

Harness: `cargo run -p axon-core --release --locked --example atomic_batch_bench`.
Deterministic exact 10/100 MiB ASCII/mixed-CRLF fixture; one or two separate
single-character insertions at validated quarter/three-quarter positions,
1,000 apply/undo/redo samples per combination per run. Checks each size and
exact final text. Timings exclude fixture creation, initial document open,
transaction construction, and result verification. This is a narrow
in-memory microbenchmark, not disk-cold, TUI, rendering or user latency.

A = parent `5fe11c126a670121829ed80f583cc65a36580c12`, B = candidate source
for this fix. Identical harness copied into both worktrees. Separate Cargo
release target directories, copied executable hashes:

- A: `69683b32d9d32afbc8c886ff0973fc7750f260da324540575156e1c6ac38d664`
- B: `c274819e243662d7abe8f152d28f7c6afeabc0bd5ac3fcb38e85687736a9dbcc`

An initial shared-target build reused A for B (identical binary hashes);
that run was discarded and is not part of the comparison. Rebuilt B in
a separate target directory, confirmed unequal hashes, ran A/B/B/A.
All sample batches passed restoration assertions. Host load was uncontrolled;
do not treat differences as precise causal speedups.

Single-edit median apply: A 10 MiB 1.382–1.412 µs, B 1.363–1.392 µs;
A 100 MiB 1.293–1.312 µs, B 1.313–1.343 µs. Two-edit median apply:
A 10 MiB 2.554–2.564 µs, B 4.098–4.108 µs;
A 100 MiB 2.505–2.535 µs, B 4.499–4.549 µs.
Two-edit staging adds a few microseconds for atomicity. Single-edit median
is similar; tail timing varies. No claim of unchanged multi-edit performance.
Per-run summaries including outliers follow (all times ns).

## A: runs 1 and 4
```
10MiB 1edit apply n=1000 p50_ns=1412 p95_ns=2184 max_ns=279854
10MiB 1edit undo n=1000 p50_ns=1433 p95_ns=2214 max_ns=197710
10MiB 1edit redo n=1000 p50_ns=1373 p95_ns=2215 max_ns=95499
10MiB 2edit apply n=1000 p50_ns=2564 p95_ns=3617 max_ns=347951
10MiB 2edit undo n=1000 p50_ns=2645 p95_ns=4448 max_ns=974916
10MiB 2edit redo n=1000 p50_ns=2525 p95_ns=3447 max_ns=322084
100MiB 1edit apply n=1000 p50_ns=1312 p95_ns=1413 max_ns=177843
100MiB 1edit undo n=1000 p50_ns=1343 p95_ns=1493 max_ns=113493
100MiB 1edit redo n=1000 p50_ns=1262 p95_ns=1473 max_ns=98515
100MiB 2edit apply n=1000 p50_ns=2535 p95_ns=4088 max_ns=287048
100MiB 2edit undo n=1000 p50_ns=2615 p95_ns=3597 max_ns=286637
100MiB 2edit redo n=1000 p50_ns=2495 p95_ns=3898 max_ns=359413
10MiB 1edit apply n=1000 p50_ns=1382 p95_ns=2014 max_ns=241353
10MiB 1edit undo n=1000 p50_ns=1412 p95_ns=2224 max_ns=201378
10MiB 1edit redo n=1000 p50_ns=1352 p95_ns=1943 max_ns=80571
10MiB 2edit apply n=1000 p50_ns=2554 p95_ns=3878 max_ns=407773
10MiB 2edit undo n=1000 p50_ns=2635 p95_ns=4017 max_ns=498273
10MiB 2edit redo n=1000 p50_ns=2545 p95_ns=3376 max_ns=188433
100MiB 1edit apply n=1000 p50_ns=1293 p95_ns=1703 max_ns=274645
100MiB 1edit undo n=1000 p50_ns=1362 p95_ns=1553 max_ns=1723017
100MiB 1edit redo n=1000 p50_ns=1273 p95_ns=1793 max_ns=79008
100MiB 2edit apply n=1000 p50_ns=2505 p95_ns=3237 max_ns=254787
100MiB 2edit undo n=1000 p50_ns=2655 p95_ns=3126 max_ns=909824
100MiB 2edit redo n=1000 p50_ns=2495 p95_ns=2775 max_ns=99446
```

## B: runs 2 and 3
```
10MiB 1edit apply n=1000 p50_ns=1392 p95_ns=2514 max_ns=1436881
10MiB 1edit undo n=1000 p50_ns=1442 p95_ns=2645 max_ns=572613
10MiB 1edit redo n=1000 p50_ns=1452 p95_ns=2615 max_ns=905897
10MiB 2edit apply n=1000 p50_ns=4108 p95_ns=7064 max_ns=215734
10MiB 2edit undo n=1000 p50_ns=4067 p95_ns=6743 max_ns=1281050
10MiB 2edit redo n=1000 p50_ns=4127 p95_ns=7584 max_ns=421680
100MiB 1edit apply n=1000 p50_ns=1343 p95_ns=2214 max_ns=182082
100MiB 1edit undo n=1000 p50_ns=1393 p95_ns=2234 max_ns=360957
100MiB 1edit redo n=1000 p50_ns=1353 p95_ns=2225 max_ns=166252
100MiB 2edit apply n=1000 p50_ns=4549 p95_ns=5731 max_ns=626072
100MiB 2edit undo n=1000 p50_ns=4368 p95_ns=5430 max_ns=286607
100MiB 2edit redo n=1000 p50_ns=4568 p95_ns=5761 max_ns=751247
10MiB 1edit apply n=1000 p50_ns=1363 p95_ns=1503 max_ns=113132
10MiB 1edit undo n=1000 p50_ns=1433 p95_ns=1543 max_ns=175138
10MiB 1edit redo n=1000 p50_ns=1412 p95_ns=1543 max_ns=182131
10MiB 2edit apply n=1000 p50_ns=4098 p95_ns=7384 max_ns=590125
10MiB 2edit undo n=1000 p50_ns=4108 p95_ns=8175 max_ns=1092504
10MiB 2edit redo n=1000 p50_ns=4118 p95_ns=7504 max_ns=584514
100MiB 1edit apply n=1000 p50_ns=1313 p95_ns=2265 max_ns=309029
100MiB 1edit undo n=1000 p50_ns=1412 p95_ns=2485 max_ns=731030
100MiB 1edit redo n=1000 p50_ns=1353 p95_ns=2435 max_ns=288862
100MiB 2edit apply n=1000 p50_ns=4499 p95_ns=5220 max_ns=1278755
100MiB 2edit undo n=1000 p50_ns=4489 p95_ns=5219 max_ns=531986
100MiB 2edit redo n=1000 p50_ns=4519 p95_ns=5440 max_ns=382336
```
