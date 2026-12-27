# Axon
**One engine. Every interface.**

Axon is a proposed terminal-first, GPU-accelerated, AI-native code editor built in Rust. It is designed for developers who work locally, through SSH, on a desktop or in a browser. The editor remains useful with AI completely disabled.

**Status:** Private terminal pilot candidate. Open an existing UTF-8 file with the native editor. See the [pilot guide](docs/terminal-pilot.md) and [acceptance report](docs/terminal-pilot-report.md).

## Design
- Rust headless editor core and shared commands
- Ratatui + Crossterm terminal frontend
- GPUI native desktop and gated WebAssembly frontend
- Ropey text buffer, Tree-sitter incremental parsing, Language Server Protocol
- Optional external OpenCode agent through Agent Client Protocol
- Local-first operation; authenticated remote execution; reversible, user-approved changes

## Try the terminal editor
From a checkout with the pinned Rust toolchain, open an existing file read-only.

```sh
cargo run --locked --release -p axon-cli -- --readonly README.md
```

Press q to exit. Omit `--readonly` to edit. Directory startup, graphical, web and remote CLI modes remain planned.

## Documentation
| File | Purpose |
|---|---|
| [PRD.md](PRD.md) | Product vision, personas, scope, requirements and acceptance criteria |
| [ARCHITECTURE.md](ARCHITECTURE.md) | Design, data model, dependency and license research, WASM gate, benchmark methodology |
| [docs/lsp-client.md](docs/lsp-client.md) | Opt-in native LSP trust model, safe defaults, and limitations |
| [AGENTS.md](AGENTS.md) | Coding-agent instructions, engineering constraints and verification |
| [GitHub Milestones](https://github.com/uranium89/axon/milestones) | Release sequence and acceptance gates |
| [GitHub Issues](https://github.com/uranium89/axon/issues) | Work items, dependencies, risks and verification results |

## Start contributing
With rustup installed, run `cargo test --workspace --locked`. See [ADR 001](ADR-001.md) for the prototype scope and WASM checks.

## License and brand
Axon is licensed under the [Apache License 2.0](LICENSE). Dependency licenses are separately reviewed in ARCHITECTURE.md. Axon is a working name; check trademarks, repository, binary and package conflicts before distribution. The initial tagline avoids adopting the existing Zed tagline. No affiliation with Zed, Helix, Ratatui or OpenCode is implied.

### Offline agent review preview (Linux, opt-in)

The default terminal editor remains agent-free. A trusted local owner can
explicitly configure an already-local content-addressed image with
`axon --offline-agent-config PROFILE PATH`. Select one nonempty editor range,
press **F8** to compose, **Enter** to start local review, then inspect every
review page and press **F9** to approve that exact selection. **Esc** refuses
or cancels and waits for verified sandbox cleanup. After a clean completed
turn, **F10** reviews a recognized structured patch and **F11** separately
confirms the exact reviewed patch in memory (Ctrl+Z undoes it). No automatic patch/save,
provider authentication, registry pull or network access. See
[offline profile and keyboard workflow](docs/ux-guidelines.md#opt-in-offline-agent-review-in-the-tui-98).

### Opt-in crash recovery (Linux preview)

`axon --recovery-dir /trusted/private/state /path/to/file.txt` enables a
single-document local recovery journal, with background checkpoints and a
separate confirmation before reopening recovered edits. The source is not
automatically saved. Changed-on-disk conflicts retain both versions. See
[recovery limitations and workflow](docs/recovery-journal.md).

### Keyboard navigation

Ordinary editing is the default. Set `AXON_MODAL_NAV=1` for optional
modal navigation (h/j/k/l, 0/$; i enters INSERT, Esc returns to NAV).
The status names the active mode; the command palette and
`axon --help` show the configured bindings.

### Workspace and empty document

`axon .` opens the bounded workspace picker at that directory. A clean
non-editable placeholder has no save target until a file is selected. Use
`axon --new /existing/parent/new.txt` to open an empty unsaved document;
Ctrl+S creates the file with atomic no-clobber publication. Existing files,
symlinks and missing parent directories are refused. Ordinary missing paths
still produce an error; no implicit file creation.

For large UTF-8 files, open the path directly: the terminal loader accepts
up to 128 MiB, while the picker excludes files above 8 MiB and fully inspected binary or
invalid UTF-8 inputs under a bounded 32 MiB background scan. Selected
files are revalidated before loading. Files
above the syntax capacity (512 KiB) display in plain text. Input lines above
1 MiB are explicitly refused on initial open because the renderer currently
materializes complete visible lines. These are input bounds, not a claim
that every edit, file shape or workload meets a latency target.

Search (Ctrl+F) and Replace (Ctrl+R) support literal and bounded regex
modes (F3). Regex capture replacement always previews before a distinct
Y confirmation; Ctrl+Z undoes the whole operation. See
[regex behavior and limits](docs/ux-guidelines.md#regex-search-and-replacement-e03).

Ctrl+C, Ctrl+X and Ctrl+V copy, cut and paste exact text in Axon's private
session-local clipboard (1 MiB, one selection). It stays within the running
editor across file switches and is discarded on exit; no OS clipboard access
or automatic transmission. Ctrl+Q quits. Terminal-emulator bracketed paste
remains a separate input path.
