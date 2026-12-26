# Native LSP client checkpoint (#11)

Use axon-lsp only on a dedicated worker. Attach an already trusted child with piped stdin/stdout, drained or discarded stderr and a trusted root URI. The library never resolves commands, launches tools, applies edits or opens server-returned URIs. The CLI has no LSP startup path yet.

One client owns one Rust document. Pass LF-normalized text up to 1 MiB and monotonically increasing core revisions. For incremental servers a change replaces the previous full range in the negotiated encoding. Call saved only after persistence. Poll between requests for versioned diagnostics. The caller supplies a cancellation predicate and must recheck revision before presenting results. Discard a failed session and reopen on a new client. Drop kills and reaps the direct child. No process-tree sandbox or automatic restart is provided.

The transport caps headers at 8 KiB, bodies at 2 MiB and each channel at eight messages. Backpressure returns WouldBlock for outbound traffic. Timeouts send best-effort cancellation. Server requests receive method-not-found. Treat all results as untrusted.

## Verification

Run deterministic tests with `cargo test --locked -p axon-lsp`. On Linux, explicitly choose a trusted absolute toolchain bin directory for the optional test.

```sh
AXON_TRUSTED_RUST_BIN=/tmp/axon-rust/bin cargo test --locked --offline -p axon-lsp --test analyzer -- --ignored --nocapture
```

The test generates a private standalone rust-project.json and Rust file, clears inherited environment, points HOME at the fixture and disables build scripts, procedural macros and check-on-save. No user workspace is opened. The fixture sets both sysroot and sysroot_src from the explicitly trusted toolchain. Without those paths, rust-analyzer 1.101.0 returned empty reports even for malformed text. The smoke test requires a resolved definition, a matching completion and nonempty diagnostics after an invalid edit. It then checks invalidation on the next revision. Cold indexing can exceed eight seconds, so this opt-in test allows 30 seconds per request.

## Dependency review

Native-only exact lsp-types 0.97.0 (MIT) supplies protocol types and serde_json 1.0.157 (MIT OR Apache-2.0) handles JSON. This avoids a custom JSON parser and a new async runtime. Added transitives from the lockfile and packaged licenses are bitflags 1.3.2 (MIT OR Apache-2.0), fluent-uri 0.1.4 (MIT), memchr 2.8.4 (Unlicense OR MIT), serde_repr 0.1.21 (MIT OR Apache-2.0) and zmij 1.0.23 (MIT). Existing versions are unchanged. No independent advisory scan was run. Neither core nor web depends on this crate.
