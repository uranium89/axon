//! M2.1 Ratatui terminal editor/viewer, RAII terminal-mode guard, and
//! Crossterm event loop (issue #8).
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
    compose_frame, expand_and_clip_line, format_quit_prompt, format_save_error, format_status,
    format_status_for_width, sanitize_control_chars, CaretPosition, DocumentSession, EditorAction,
    InputEvent, QuitChoice, UiMode, Viewport, ViewportFrame, VisualLine, MIN_VISIBLE_DISCARD_COLS,
};
