# Axon
**One engine. Every interface.**

Axon is a proposed terminal-first, GPU-accelerated, AI-native code editor built in Rust. It is designed for developers who work locally, through SSH, on a desktop or in a browser. The editor remains useful with AI completely disabled.

**Status:** M0 feasibility prototype. The Rust workspace tests UTF-8 edits on native and WebAssembly targets. CLI, TUI and platform crates are placeholders.

## Design
- Rust headless editor core and shared commands
- Ratatui + Crossterm terminal frontend
- GPUI native desktop and gated WebAssembly frontend
- Ropey text buffer, Tree-sitter incremental parsing, Language Server Protocol
- Optional external OpenCode agent through Agent Client Protocol
- Local-first operation; authenticated remote execution; reversible, user-approved changes

## Planned usage
```sh
axon .
axon main.rs
axon . --gui
axon . --web --port 8080
axon serve
axon connect ssh://dev-host
```
These are planned commands, not installation instructions. The initial release is terminal-only; graphical and agent capabilities follow the roadmap.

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
