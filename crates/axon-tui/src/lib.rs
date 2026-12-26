//! M2.1 Ratatui terminal viewport, RAII terminal-mode guard, and Crossterm
//! viewer loop (issue #7).
//!
//! Renders structured [`ViewportFrame`] data straight from
//! `axon_core::Editor` / `axon_core::ViewSnapshot` with no duplicate
//! authoritative buffer.

pub mod guard;
pub mod ratatui_view;
pub mod viewport;

pub use guard::{TerminalGuard, TerminalSession};
pub use ratatui_view::{map_crossterm_event, render_frame, run_viewer, CrosstermSession, Theme};
pub use viewport::{
    compose_frame, expand_and_clip_line, format_status, format_status_for_width, DocumentSession,
    InputEvent, Viewport, ViewportFrame, VisualLine,
};
