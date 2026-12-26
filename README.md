# Axon
**One engine. Every interface.**

Axon is a proposed terminal-first, GPU-accelerated, AI-native code editor built in Rust. It is designed for developers who work locally, through SSH, on a desktop or in a browser. The editor remains useful with AI completely disabled.

**Status:** project specification v0.1 (2026-12-26). No executable, release, measured benchmark or published repository is included.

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
| [AGENTS.md](AGENTS.md) | Coding-agent instructions, engineering constraints and verification |
| [ROADMAP.md](ROADMAP.md) | Implementation milestones, dependencies, release gates and risks |

## Start contributing
Read the documents in the order above. Begin with M0 in the roadmap; establish a Cargo workspace and verify actual pinned dependencies before writing production integrations. Build an original editor, not a clone of any commercial editor. Until the workspace exists the Cargo commands in AGENTS.md are proposed validation commands, not runnable setup.

## License and brand
Project license is not yet selected; proposed MIT OR Apache-2.0. Dependency licenses are separately reviewed in ARCHITECTURE.md. Axon is a working name; check trademarks, repository, binary and package conflicts before distribution. The initial tagline avoids adopting the existing Zed tagline. No affiliation with Zed, Helix, Ratatui or OpenCode is implied.
