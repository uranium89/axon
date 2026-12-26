//! M2.1 pre-Ratatui terminal viewport model and RAII terminal-mode guard
//! (issue #7).
//!
//! Renders structured [`ViewportFrame`] data straight from
//! `axon_core::Editor` / `axon_core::ViewSnapshot` with no duplicate
//! authoritative buffer and no ANSI-only renderer substitute. Wiring the real
//! `ratatui::Terminal` + `CrosstermBackend` event loop is pending owner
//! approval of the `ratatui` / `crossterm` dependencies.

pub mod guard;
pub mod viewport;

pub use guard::{TerminalGuard, TerminalSession};
pub use viewport::{
    compose_frame, expand_and_clip_line, format_status, DocumentSession, InputEvent, Viewport,
    ViewportFrame, VisualLine,
};
