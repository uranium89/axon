# Rust highlighting in the terminal

Open a local Rust file with `cargo run --locked -p axon-cli -- example.rs`.
Lowercase .rs paths enable the bundled grammar. Text appears immediately.
Keywords gain bold, comments gain italics and supported terminals also show
colors for keywords, types, functions, numbers and strings. Selection and
the hardware cursor remain independent. Other extensions retain plain text.

## Worker and fallback

One lazy native worker accepts a structurally shared rope clone. A one-slot
input queue and a one-slot result queue keep the UI nonblocking. A saturated
input is retried on the next frame. Results require matching document ID,
revision and rope identity because a reopened editor can reuse numeric IDs.
No grammar, query or executable is loaded from the workspace.

For a newer revision, compare the last parsed text to the snapshot by
Unicode scalar prefix and suffix. This yields a single replacement even
when revisions were skipped. Tree-sitter receives byte offsets and points
with LF-counted rows and byte columns. The edited tree supports incremental
reparsing. Snapshot flattening, diffing and the highlight query still scan
the document on the worker. Styling covers only visible rows and uses the
viewport's tab stops, clipping, control sanitization and grapheme widths.

The worker skips files above 512 KiB. Parse and query share a cooperative
200 ms budget per snapshot, with 256 simultaneous query matches and 32,768
stored spans as limits. Exhaustion, startup failure or pending results leave
plain text. This budget is a fallback policy, not a measured latency guarantee.
Malformed Rust can still yield partial captures. Captures use the first
recognized non-overlapping range. No semantic analysis or injected languages.

## Native dependency review

The pinned Rust grammar supplies its parser and highlighting query. A regex
lexer would lose incremental syntax context. Tree-sitter 0.26.13 (MIT) accepts
the tree-sitter-rust 0.24.2 (MIT) grammar ABI 15, verified in tests.
Streaming-iterator 0.1.9 (MIT OR Apache-2.0) exposes the capture stream.
The native build needs a C compiler. The web dependency tree is unchanged.

New transitive licenses from the resolved crate manifests follow.

- MIT — tree-sitter-language 0.1.9, zmij 1.0.23
- Unlicense OR MIT — aho-corasick 1.1.5, memchr 2.8.4
- MIT or Apache-2.0 — cc 1.16.0, find-msvc-tools 0.1.18, indexmap 2.15.0,
  regex 1.13.2, regex-automata 0.4.19, regex-syntax 0.8.12,
  serde_json 1.0.157, shlex 2.0.1

The highest newly declared Rust minimum is 1.90. The grammar declares no
minimum and builds with the workspace pin 1.101.0. No independent advisory
scan was run. Recheck grammar ABI, query compilation and licenses on upgrades.

## Verification

Run `cargo test --locked -p axon-syntax -p axon-tui`. To exercise the real
terminal, open a disposable Rust file starting with `fn main() {}`, type
`//`, wait for comment styling, undo once with Ctrl+Z, then press Ctrl+Q
and D to discard. Check that the original file is intact and terminal modes
are restored. The same text in a .txt file stays plain.
