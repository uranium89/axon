//! M2.1/M2.2 Ratatui terminal editor/viewer, RAII terminal-mode guard,
//! Crossterm event loop, configurable keymap, file picker, command palette,
//! and cancellable search/replace (issues #8, #9).
//!
//! Renders structured [`ViewportFrame`] data straight from
//! `axon_core::Editor` / `axon_core::ViewSnapshot` with no duplicate
//! authoritative buffer.

pub mod agent_preview;
#[cfg(target_os = "linux")]
mod offline_agent;
#[cfg(target_os = "linux")]
pub use axon_agent::offline_profile::OfflineProfile;
#[cfg(target_os = "linux")]
pub use ratatui_view::run_viewer_with_offline_agent;
pub mod guard;
pub mod keymap;
pub mod lsp_ui;
pub mod modal;
pub mod overlay;
pub mod palette;
pub mod picker;
pub mod ratatui_view;
pub mod search_ui;
mod syntax;
pub mod viewport;

pub use guard::{TerminalGuard, TerminalSession};
pub use keymap::{BoundCommand, KeyChord, ShortcutConfig};
pub use lsp_ui::{
    doc_byte_to_lf, lf_byte_to_doc, to_lf_shadow, LspConfig, LspController, LspStatus, LspUiEffect,
};
pub use modal::ModalNavigation;
pub use overlay::{OverlayController, OverlayKind, OverlayView};
pub use palette::{
    filter_palette, filter_palette_with_config, PaletteCommand, PaletteEntry, PALETTE_ENTRIES,
};
pub use picker::{
    filter_picker_entries, scan_workspace_bounded, validate_picker_open_path, PickerEntry,
    PickerPolicy, PickerScanState,
};
pub use ratatui_view::{
    map_crossterm_event, map_crossterm_event_with_keymap, render_frame, render_overlay, run_viewer,
    CrosstermSession, Theme,
};
pub use search_ui::{
    apply_frozen_replace_plan, apply_replace_all_single_tx, plan_replace_bounded,
    FrozenReplacePlan, SearchState, SearchStatus, DEFAULT_MAX_REPLACE_MATCHES,
    DEFAULT_MAX_SEARCH_MATCHES, REPLACE_CONFIRM_THRESHOLD,
};
pub use viewport::{
    compose_frame, compose_frame_with_hint, expand_and_clip_line, format_quit_prompt,
    format_save_error, format_status, format_status_for_width, format_status_for_width_with_hint,
    sanitize_control_chars, CaretPosition, DocumentSession, EditorAction, InputEvent, QuitChoice,
    UiMode, Viewport, ViewportFrame, VisualLine, MIN_VISIBLE_DISCARD_COLS,
};

#[cfg(target_os = "linux")]
mod recovery_ui;
#[cfg(target_os = "linux")]
pub use ratatui_view::run_viewer_with_recovery;
