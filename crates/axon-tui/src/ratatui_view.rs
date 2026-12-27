//! Real Ratatui viewport rendering, Crossterm terminal session guard, and
//! M2.1 interactive editor/viewer event loop (issue #8).
//!
//! Renders structured [`ViewportFrame`] data composed directly from
//! `axon_core::Editor` / `axon_core::ViewSnapshot` with no duplicate
//! authoritative buffer. Follows `docs/ux-guidelines.md` (TasteKit).

use crate::guard::{TerminalGuard, TerminalSession};
use crate::keymap::{BoundCommand, ShortcutConfig};
use crate::modal::ModalNavigation;
use crate::overlay::{OverlayController, OverlayKind, OverlayView};
use crate::palette::filter_palette_with_config;
use crate::picker::{filter_picker_entries, PickerScanState};
use crate::viewport::{DocumentSession, EditorAction, UiMode, ViewportFrame};
use axon_core::Movement;
use axon_platform::FileSystem;
use crossterm::cursor::{Hide, Show};
use crossterm::event::{
    self, DisableBracketedPaste, EnableBracketedPaste, Event, KeyCode, KeyEventKind, KeyModifiers,
};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, size as terminal_size, EnterAlternateScreen,
    LeaveAlternateScreen,
};
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Layout, Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::Paragraph;
use ratatui::{Frame, Terminal};
use std::io::{self, Write};
use std::path::Path;
use std::time::Duration;

/// Semantic style roles for the M2.1 terminal editor/viewer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Theme {
    pub surface: Style,
    pub text: Style,
    pub selection: Style,
    pub empty_hint: Style,
    pub status_bar: Style,
    pub prompt_bar: Style,
}

impl Default for Theme {
    fn default() -> Self {
        Self {
            surface: Style::default(),
            text: Style::default(),
            // Non-color-only indicator so selection remains legible on monochrome terminals.
            selection: Style::default().add_modifier(Modifier::REVERSED | Modifier::UNDERLINED),
            empty_hint: Style::default().add_modifier(Modifier::DIM),
            status_bar: Style::default()
                .fg(Color::Black)
                .bg(Color::Gray)
                .add_modifier(Modifier::BOLD),
            prompt_bar: Style::default()
                .fg(Color::Black)
                .bg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        }
    }
}

/// Render a composed [`ViewportFrame`] into a real Ratatui [`Frame`].
///
/// Positions the hardware cursor at `view.caret_screen` when on the normal
/// editor surface, and switches the bottom bar to the semantic prompt style
/// while [`UiMode::ConfirmQuit`] is topmost.
pub fn render_frame(frame: &mut Frame<'_>, view: &ViewportFrame, theme: &Theme) {
    let area = frame.area();
    if area.width == 0 || area.height == 0 {
        return;
    }

    let (doc_area, status_area) = if area.height == 1 {
        (None, Some(area))
    } else {
        let chunks = Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).split(area);
        (Some(chunks[0]), Some(chunks[1]))
    };

    if let Some(area) = doc_area {
        let lines: Vec<Line<'_>> = view
            .rows
            .iter()
            .take(usize::from(area.height))
            .map(|row| {
                if row.line_index.is_some() {
                    Line::styled(row.text.as_str(), theme.text)
                } else {
                    Line::styled("~", theme.empty_hint)
                }
            })
            .collect();
        frame.render_widget(Paragraph::new(lines).style(theme.surface), area);

        if let Some((cx, cy)) = view.caret_screen {
            if cx < area.width && cy < area.height {
                frame.set_cursor_position(Position::new(area.x + cx, area.y + cy));
            }
        }

        // Apply semantic selection modifiers directly on rendered cells so wide
        // glyphs, combining marks, tabs, and trailing newline indicators align
        // accurately with display columns.
        let buf = frame.buffer_mut();
        for (y_off, row) in view.rows.iter().take(usize::from(area.height)).enumerate() {
            if row.selected_cols.is_empty() {
                continue;
            }
            let y = area.y + y_off as u16;
            for range in &row.selected_cols {
                let start_x = range.start.min(usize::from(area.width)) as u16;
                let end_x = range.end.min(usize::from(area.width)) as u16;
                for x in start_x..end_x {
                    buf[(area.x + x, y)].set_style(theme.selection);
                }
            }
        }
    }

    if let (Some(area), Some(status)) = (status_area, view.status.as_deref()) {
        let style = match view.ui_mode {
            UiMode::ConfirmQuit { .. } => theme.prompt_bar,
            UiMode::Normal => theme.status_bar,
        };
        render_status_bar(frame, area, status, style);
    }
}

fn render_status_bar(frame: &mut Frame<'_>, area: Rect, text: &str, style: Style) {
    let widget = Paragraph::new(Line::styled(text, style)).style(style);
    frame.render_widget(widget, area);
}

/// Translate a Crossterm [`Event`] into a semantic [`EditorAction`], honoring
/// modal focus (`ConfirmQuit` topmost) and read-only single-letter scoping.
pub fn map_crossterm_event(
    ev: Event,
    ui_mode: UiMode,
    readonly: bool,
    page_rows: usize,
) -> EditorAction {
    map_crossterm_event_with_keymap(ev, ui_mode, readonly, page_rows, &ShortcutConfig::default())
}

/// Same as [`map_crossterm_event`], dispatching Save/Quit/Undo/Redo through the
/// active [`ShortcutConfig`].
pub fn map_crossterm_event_with_keymap(
    ev: Event,
    ui_mode: UiMode,
    readonly: bool,
    page_rows: usize,
    shortcuts: &ShortcutConfig,
) -> EditorAction {
    match ev {
        Event::Resize(width, height) => EditorAction::Resize { width, height },
        Event::Paste(text) => {
            if matches!(ui_mode, UiMode::ConfirmQuit { .. }) {
                EditorAction::None
            } else {
                EditorAction::Paste(text)
            }
        }
        Event::Key(key) if key.kind != KeyEventKind::Release => {
            let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
            let alt = key.modifiers.contains(KeyModifiers::ALT);
            let shift = key.modifiers.contains(KeyModifiers::SHIFT);

            if matches!(ui_mode, UiMode::ConfirmQuit { .. }) {
                return match key.code {
                    KeyCode::Esc => EditorAction::PromptKeepEditing,
                    KeyCode::Char('c') if ctrl => EditorAction::PromptKeepEditing,
                    KeyCode::Left | KeyCode::BackTab => EditorAction::PromptPrev,
                    KeyCode::Right | KeyCode::Tab => EditorAction::PromptNext,
                    KeyCode::Enter => EditorAction::PromptConfirm,
                    KeyCode::Char('s' | 'S') if !ctrl && !alt => EditorAction::PromptSave,
                    KeyCode::Char('k' | 'K') if !ctrl && !alt => EditorAction::PromptKeepEditing,
                    KeyCode::Char('d' | 'D') if !ctrl && !alt => EditorAction::PromptDiscard,
                    _ => EditorAction::None,
                };
            }

            if let Some(cmd) = shortcuts.lookup(&key) {
                match cmd {
                    BoundCommand::Save => return EditorAction::Save,
                    BoundCommand::Quit => return EditorAction::Quit,
                    BoundCommand::Undo => return EditorAction::Undo,
                    BoundCommand::Redo => return EditorAction::Redo,
                    BoundCommand::CopyLocal => return EditorAction::CopyLocal,
                    BoundCommand::CutLocal => return EditorAction::CutLocal,
                    BoundCommand::PasteLocal => return EditorAction::PasteLocal,
                    _ => {}
                }
            }

            match key.code {
                KeyCode::Char('q') if readonly && key.modifiers.is_empty() => EditorAction::Quit,
                KeyCode::Char(ch) if !ctrl && !alt => EditorAction::Insert(ch.to_string()),
                KeyCode::Enter => EditorAction::Newline,
                KeyCode::Tab => EditorAction::Insert("\t".to_string()),
                KeyCode::Backspace => EditorAction::Backspace,
                KeyCode::Delete => EditorAction::Delete,
                KeyCode::Left => move_or_select(Movement::Left, shift),
                KeyCode::Right => move_or_select(Movement::Right, shift),
                KeyCode::Up => move_or_select(Movement::Up, shift),
                KeyCode::Down => move_or_select(Movement::Down, shift),
                KeyCode::Home => move_or_select(Movement::LineStart, shift),
                KeyCode::End => move_or_select(Movement::LineEnd, shift),
                KeyCode::PageUp => EditorAction::ScrollUp(page_rows.max(1)),
                KeyCode::PageDown => EditorAction::ScrollDown(page_rows.max(1)),
                KeyCode::Esc => EditorAction::Escape,
                _ => EditorAction::None,
            }
        }
        _ => EditorAction::None,
    }
}

fn move_or_select(movement: Movement, shift: bool) -> EditorAction {
    if shift {
        EditorAction::SelectMove(movement)
    } else {
        EditorAction::Move(movement)
    }
}

/// Real Crossterm implementation of [`TerminalSession`] wrapping an output stream.
pub struct CrosstermSession<W: Write> {
    out: W,
}

impl<W: Write> CrosstermSession<W> {
    pub fn new(out: W) -> Self {
        Self { out }
    }

    pub fn writer_mut(&mut self) -> &mut W {
        &mut self.out
    }
}

impl<W: Write> TerminalSession for CrosstermSession<W> {
    fn enter_raw_mode(&mut self) -> io::Result<()> {
        enable_raw_mode()
    }

    fn leave_raw_mode(&mut self) -> io::Result<()> {
        disable_raw_mode()
    }

    fn enter_alt_screen(&mut self) -> io::Result<()> {
        execute!(self.out, EnterAlternateScreen)
    }

    fn leave_alt_screen(&mut self) -> io::Result<()> {
        execute!(self.out, LeaveAlternateScreen)
    }

    fn enable_bracketed_paste(&mut self) -> io::Result<()> {
        execute!(self.out, EnableBracketedPaste)
    }

    fn disable_bracketed_paste(&mut self) -> io::Result<()> {
        execute!(self.out, DisableBracketedPaste)
    }

    fn hide_cursor(&mut self) -> io::Result<()> {
        execute!(self.out, Hide)
    }

    fn show_cursor(&mut self) -> io::Result<()> {
        execute!(self.out, Show)
    }
}

/// Enter raw mode, alternate screen, and bracketed paste via [`TerminalGuard`],
/// run the Ratatui [`Terminal`] loop against `session` and `fs`, and always
/// restore terminal modes on normal exit, I/O error, or panic unwind.
pub fn run_viewer(session: &mut DocumentSession, fs: &mut dyn FileSystem) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        run_viewer_impl(
            session,
            fs,
            crate::offline_agent::AgentPanel::new(None),
            None,
        )
    }
    #[cfg(not(target_os = "linux"))]
    {
        run_viewer_impl(session, fs)
    }
}

#[cfg(target_os = "linux")]
pub fn run_viewer_with_offline_agent(
    session: &mut DocumentSession,
    fs: &mut dyn FileSystem,
    profile: crate::OfflineProfile,
) -> io::Result<()> {
    run_viewer_impl(
        session,
        fs,
        crate::offline_agent::AgentPanel::new(Some(profile)),
        None,
    )
}

#[cfg(target_os = "linux")]
pub fn run_viewer_with_recovery(
    session: &mut DocumentSession,
    fs: &mut dyn FileSystem,
    journal: axon_platform::native::NativeRecoveryJournal,
    key: String,
    restored: bool,
) -> io::Result<()> {
    let recovery = crate::recovery_ui::RecoveryController::new(journal, key, session, restored)?;
    run_viewer_impl(
        session,
        fs,
        crate::offline_agent::AgentPanel::new(None),
        Some(recovery),
    )
}

fn run_viewer_impl(
    session: &mut DocumentSession,
    fs: &mut dyn FileSystem,
    #[cfg(target_os = "linux")] mut agent: crate::offline_agent::AgentPanel,
    #[cfg(target_os = "linux")] mut recovery: Option<crate::recovery_ui::RecoveryController>,
) -> io::Result<()> {
    let (width, height) = terminal_size()?;
    let total_lines = session
        .editor
        .document(session.document)
        .map(|d| d.buffer().len_lines())
        .unwrap_or(0);
    session.viewport.resize(width, height, total_lines);
    session.sync_caret_viewport();

    let guard =
        TerminalGuard::enter(CrosstermSession::new(io::stdout())).map_err(|(err, _session)| err)?;
    let theme = Theme::default();

    let root = if session.workspace_start {
        Path::new(&session.saved.path).to_path_buf()
    } else {
        Path::new(&session.saved.path)
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .unwrap_or_else(|| Path::new(".").to_path_buf())
    };
    let mut overlays = OverlayController::new(root);
    overlays.shortcuts = ShortcutConfig::from_env();
    if session.workspace_start {
        session.status_message = Some(format!(
            "Workspace: choose a file ({}) or quit; no document open",
            overlays.shortcuts.label_for(BoundCommand::OpenFilePicker)
        ));
        overlays.open_file_picker();
    } else if session.saved.base == axon_core::BaseVersion::NewFile {
        session.status_message = Some(format!(
            "New unsaved document; {} creates the file",
            overlays.shortcuts.label_for(BoundCommand::Save)
        ));
    }
    #[cfg(target_os = "linux")]
    if recovery.is_some() {
        overlays.allow_file_switch = false;
    }

    // Keep the final worker join outside the terminal scope, including I/O errors.
    let mut lsp = crate::lsp_ui::LspController::from_env();
    #[cfg(target_os = "linux")]
    {
        let result = run_loop(
            session,
            fs,
            &mut overlays,
            guard,
            &theme,
            &mut lsp,
            (&mut agent, recovery.as_mut()),
        );
        let cleanup = agent.shutdown();
        let recovered = if let Some(controller) = recovery.as_mut() {
            controller.finish(result.is_ok() && session.viewport.should_quit)
        } else {
            Ok(())
        };
        cleanup?;
        recovered?;
        result
    }
    #[cfg(not(target_os = "linux"))]
    run_loop(session, fs, &mut overlays, guard, &theme, &mut lsp)
}

/// Render an active M2.2 overlay panel above the bottom status bar.
///
/// Degrades gracefully on short/narrow terminals (`0×0`, `1×1`, `30×3`) without
/// panic or underflow.
pub fn render_overlay(frame: &mut Frame<'_>, overlay: &OverlayView, theme: &Theme) {
    let area = frame.area();
    if area.width == 0 || area.height < 2 {
        return;
    }
    let available = usize::from(area.height.saturating_sub(1));
    let needed = overlay.rows.len().saturating_add(1); // title + rows
    let panel_h = needed.min(available) as u16;
    if panel_h == 0 {
        return;
    }
    let start_y = area.y + area.height - 1 - panel_h;
    let panel = Rect::new(area.x, start_y, area.width, panel_h);

    let mut lines = Vec::with_capacity(usize::from(panel_h));
    lines.push(Line::styled(overlay.title.as_str(), theme.prompt_bar));
    for (idx, row) in overlay
        .rows
        .iter()
        .take(usize::from(panel_h.saturating_sub(1)))
        .enumerate()
    {
        let style = if overlay.selected_row == Some(idx) {
            theme.selection
        } else {
            theme.status_bar
        };
        lines.push(Line::styled(row.as_str(), style));
    }
    frame.render_widget(ratatui::widgets::Clear, panel);
    frame.render_widget(Paragraph::new(lines).style(theme.status_bar), panel);
}

fn handle_overlay_event(
    ev: &Event,
    overlays: &mut OverlayController,
    session: &mut DocumentSession,
    fs: &mut dyn FileSystem,
) -> bool {
    if !overlays.is_active() {
        if session.ui_mode == UiMode::Normal {
            if let Event::Key(key) = ev {
                if key.kind != KeyEventKind::Release {
                    match overlays.shortcuts.lookup(key) {
                        Some(BoundCommand::OpenFilePicker) => {
                            overlays.open_file_picker();
                            return true;
                        }
                        Some(BoundCommand::OpenCommandPalette) => {
                            overlays.open_palette();
                            return true;
                        }
                        Some(BoundCommand::OpenSearch) => {
                            overlays.open_search();
                            overlays.spawn_search(session);
                            return true;
                        }
                        Some(BoundCommand::OpenReplace) => {
                            overlays.open_replace();
                            overlays.spawn_search(session);
                            return true;
                        }
                        _ => {}
                    }
                }
            }
        }
        return false;
    }

    match ev {
        Event::Resize(w, h) => {
            session.apply_action(
                EditorAction::Resize {
                    width: *w,
                    height: *h,
                },
                fs,
            );
            true
        }
        Event::Key(key) if key.kind != KeyEventKind::Release => {
            if key.code == KeyCode::Esc
                || (key.code == KeyCode::Char('c') && key.modifiers == KeyModifiers::CONTROL)
            {
                if overlays.kind == OverlayKind::AgentContextPreview {
                    session.status_message = Some("Context preview closed — nothing sent".into());
                }
                overlays.close();
                return true;
            }
            if key.kind == KeyEventKind::Press
                && key.code == KeyCode::F(3)
                && key.modifiers == KeyModifiers::NONE
                && matches!(
                    overlays.kind,
                    OverlayKind::Search | OverlayKind::ReplaceQuery | OverlayKind::ReplaceWith
                )
            {
                overlays.search.regex = !overlays.search.regex;
                overlays.search.selected = 0;
                overlays.spawn_search(session);
                return true;
            }
            match overlays.kind {
                OverlayKind::FilePicker => match key.code {
                    KeyCode::Enter => {
                        let w = usize::from(session.viewport.width);
                        let h = usize::from(session.viewport.height.saturating_sub(1));
                        if overlays.can_confirm_overlay(w, h) {
                            overlays.open_selected_picker_entry(session, fs);
                        } else {
                            session.status_message =
                                Some("Resize terminal to select file".to_string());
                        }
                    }
                    KeyCode::Up => {
                        overlays.picker_selected = overlays.picker_selected.saturating_sub(1);
                    }
                    KeyCode::Down => {
                        if let PickerScanState::Entries { items, .. } = &overlays.picker_state {
                            let len = filter_picker_entries(items, &overlays.picker_query).len();
                            if overlays.picker_selected + 1 < len {
                                overlays.picker_selected += 1;
                            }
                        }
                    }
                    KeyCode::Backspace => {
                        overlays.picker_query.pop();
                        overlays.picker_selected = 0;
                    }
                    KeyCode::Char(ch)
                        if !key.modifiers.contains(KeyModifiers::CONTROL)
                            && !key.modifiers.contains(KeyModifiers::ALT) =>
                    {
                        overlays.picker_query.push(ch);
                        overlays.picker_selected = 0;
                    }
                    _ => {}
                },
                OverlayKind::CommandPalette => match key.code {
                    KeyCode::Enter => {
                        let w = usize::from(session.viewport.width);
                        let h = usize::from(session.viewport.height.saturating_sub(1));
                        if overlays.can_confirm_overlay(w, h) {
                            overlays.run_selected_palette_command(session, fs);
                        } else {
                            session.status_message =
                                Some("Resize terminal to run command".to_string());
                        }
                    }
                    KeyCode::Up => {
                        overlays.palette_selected = overlays.palette_selected.saturating_sub(1);
                    }
                    KeyCode::Down => {
                        let len = filter_palette_with_config(
                            &overlays.palette_query,
                            &overlays.shortcuts,
                        )
                        .len();
                        if overlays.palette_selected + 1 < len {
                            overlays.palette_selected += 1;
                        }
                    }
                    KeyCode::Backspace => {
                        overlays.palette_query.pop();
                        overlays.palette_selected = 0;
                    }
                    KeyCode::Char(ch)
                        if !key.modifiers.contains(KeyModifiers::CONTROL)
                            && !key.modifiers.contains(KeyModifiers::ALT) =>
                    {
                        overlays.palette_query.push(ch);
                        overlays.palette_selected = 0;
                    }
                    _ => {}
                },
                OverlayKind::AgentContextPreview => {
                    if let Some(preview) = overlays.agent_preview.as_mut() {
                        let cols = usize::from(session.viewport.width);
                        let page = usize::from(session.viewport.height.saturating_sub(3)).max(1);
                        match key.code {
                            KeyCode::Up => preview.scroll_up(1),
                            KeyCode::Down => preview.scroll_down(1),
                            KeyCode::PageUp => preview.scroll_up(page),
                            KeyCode::PageDown => preview.scroll_down(page),
                            KeyCode::Home => preview.home(),
                            KeyCode::End => preview.end(),
                            KeyCode::Left => preview.horizontal(false, 8, cols),
                            KeyCode::Right => preview.horizontal(true, 8, cols),
                            _ => {} // In particular, no Enter, typing, paste or send action.
                        }
                    }
                }
                OverlayKind::Search => match key.code {
                    KeyCode::Enter => {
                        overlays.jump_to_selected_match(session);
                    }
                    KeyCode::Backspace => {
                        overlays.search.query.pop();
                        overlays.search.selected = 0;
                        overlays.spawn_search(session);
                    }
                    KeyCode::Char(ch)
                        if !key.modifiers.contains(KeyModifiers::CONTROL)
                            && !key.modifiers.contains(KeyModifiers::ALT) =>
                    {
                        overlays.search.query.push(ch);
                        overlays.search.selected = 0;
                        overlays.spawn_search(session);
                    }
                    _ => {}
                },
                OverlayKind::ReplaceQuery => match key.code {
                    KeyCode::Tab => overlays.kind = OverlayKind::ReplaceWith,
                    KeyCode::Enter => {
                        let w = usize::from(session.viewport.width);
                        let h = usize::from(session.viewport.height.saturating_sub(1));
                        if overlays.can_confirm_overlay(w, h) {
                            overlays.spawn_replace_plan(session);
                        } else {
                            session.status_message = Some(
                                "Resize terminal to run replace — document unchanged".to_string(),
                            );
                        }
                    }
                    KeyCode::Backspace => {
                        overlays.search.query.pop();
                        overlays.search.selected = 0;
                        overlays.spawn_search(session);
                    }
                    KeyCode::Char(ch)
                        if !key.modifiers.contains(KeyModifiers::CONTROL)
                            && !key.modifiers.contains(KeyModifiers::ALT) =>
                    {
                        overlays.search.query.push(ch);
                        overlays.search.selected = 0;
                        overlays.spawn_search(session);
                    }
                    _ => {}
                },
                OverlayKind::ReplaceWith => match key.code {
                    KeyCode::Tab | KeyCode::BackTab => overlays.kind = OverlayKind::ReplaceQuery,
                    KeyCode::Enter => {
                        let w = usize::from(session.viewport.width);
                        let h = usize::from(session.viewport.height.saturating_sub(1));
                        if overlays.can_confirm_overlay(w, h) {
                            overlays.spawn_replace_plan(session);
                        } else {
                            session.status_message = Some(
                                "Resize terminal to run replace — document unchanged".to_string(),
                            );
                        }
                    }
                    KeyCode::Backspace => {
                        overlays.search.replacement.pop();
                    }
                    KeyCode::Char(ch)
                        if !key.modifiers.contains(KeyModifiers::CONTROL)
                            && !key.modifiers.contains(KeyModifiers::ALT) =>
                    {
                        overlays.search.replacement.push(ch);
                    }
                    _ => {}
                },
                OverlayKind::PlanningReplace => {}
                OverlayKind::ConfirmReplaceAll { .. } => {
                    // Ignore key repeat so a held Enter/Y cannot auto-confirm bulk replace.
                    if key.kind == KeyEventKind::Press {
                        match key.code {
                            KeyCode::Enter if overlays.regex_confirmation() => {}
                            KeyCode::Enter | KeyCode::Char('y' | 'Y') => {
                                let w = usize::from(session.viewport.width);
                                let h = usize::from(session.viewport.height.saturating_sub(1));
                                if overlays.can_confirm_overlay(w, h) {
                                    overlays.confirm_pending_replace(session);
                                } else {
                                    session.status_message = Some(
                                        "Resize terminal to confirm replace — document unchanged"
                                            .to_string(),
                                    );
                                }
                            }
                            KeyCode::Char('n' | 'N') => overlays.close(),
                            _ => {}
                        }
                    }
                }
                OverlayKind::None => {}
            }
            true
        }
        _ => true,
    }
}

fn run_loop(
    session: &mut DocumentSession,
    fs: &mut dyn FileSystem,
    overlays: &mut OverlayController,
    mut guard: TerminalGuard<CrosstermSession<io::Stdout>>,
    theme: &Theme,
    lsp: &mut crate::lsp_ui::LspController,
    #[cfg(target_os = "linux")] controllers: (
        &mut crate::offline_agent::AgentPanel,
        Option<&mut crate::recovery_ui::RecoveryController>,
    ),
) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    let (agent, mut recovery) = controllers;
    let mut terminal = Terminal::new(CrosstermBackend::new(guard.session_mut().writer_mut()))?;

    let mut syntax_worker = None;

    let mut lsp_completion_open = false;
    let mut modal = ModalNavigation::from_env();

    while !session.viewport.should_quit {
        overlays.poll_background(session);
        #[cfg(target_os = "linux")]
        agent.poll();
        #[cfg(target_os = "linux")]
        if let Some(controller) = recovery.as_deref_mut() {
            controller.tick(session);
        }
        lsp.sync_if_changed(session);
        if matches!(
            lsp.poll(session),
            Some(crate::lsp_ui::LspUiEffect::ShowCompletions)
        ) {
            lsp_completion_open = true;
        }
        let current_rev = session
            .editor
            .document(session.document)
            .map(|d| d.revision())
            .unwrap_or_else(|_| axon_core::Revision::new(0));
        let base_hint = overlays.shortcuts.status_hint(session.viewport.readonly);
        let base_hint = match (session.workspace_start, modal) {
            (false, ModalNavigation::Navigate) if !session.viewport.readonly => {
                format!("[NAV] i insert | {base_hint}")
            }
            (false, ModalNavigation::Navigate) => format!("[NAV] | {base_hint}"),
            (false, ModalNavigation::Insert) => format!("[INSERT] Esc nav | {base_hint}"),
            _ => base_hint,
        };
        #[cfg(target_os = "linux")]
        let base_hint = if agent.configured() {
            format!("F8 Agent | {base_hint}")
        } else {
            base_hint
        };
        lsp_completion_open &= !lsp.completions.is_empty();
        #[cfg(target_os = "linux")]
        let base_hint = if let Some(controller) = recovery.as_deref() {
            format!("{} | {base_hint}", controller.badge())
        } else {
            base_hint
        };
        let hint = match lsp.status_badge(current_rev) {
            Some(badge) => format!("{base_hint} | {badge}"),
            None => base_hint,
        };
        let mut frame_data = session
            .frame_with_hint(&hint)
            .map_err(|err| io::Error::other(format!("editor snapshot error: {err:?}")))?;
        if let (Some(badge), Some(status), UiMode::Normal) = (
            lsp.status_badge(current_rev),
            frame_data.status.as_mut(),
            frame_data.ui_mode,
        ) {
            if !status.contains("LSP[") {
                let with_badge = format!("{status} | {badge}");
                *status = crate::viewport::expand_and_clip_line(
                    &with_badge,
                    0,
                    usize::from(frame_data.width),
                    session.viewport.tab_width,
                )
                .0;
            }
        }
        #[cfg(target_os = "linux")]
        if let (Some(controller), Some(status), UiMode::Normal) = (
            recovery.as_deref(),
            frame_data.status.as_mut(),
            frame_data.ui_mode,
        ) {
            let badge = controller.badge();
            if !status.contains(&badge) {
                *status = crate::viewport::expand_and_clip_line(
                    &format!("{badge} | {status}"),
                    0,
                    usize::from(frame_data.width),
                    session.viewport.tab_width,
                )
                .0;
            }
        }
        if !session.workspace_start && session.ui_mode == UiMode::Normal {
            if let (Some(badge), Some(status)) = (modal.badge(), frame_data.status.as_mut()) {
                if !status.contains(badge) {
                    *status = crate::viewport::expand_and_clip_line(
                        &format!("{badge} | {status}"),
                        0,
                        usize::from(frame_data.width),
                        session.viewport.tab_width,
                    )
                    .0;
                }
            }
        }
        let max_cols = usize::from(frame_data.width);
        let max_rows = usize::from(frame_data.height.saturating_sub(1));
        let overlay_view = if lsp_completion_open {
            lsp.build_completion_overlay(max_cols, max_rows)
        } else {
            overlays.build_view_for_size(max_cols, max_rows)
        };
        #[cfg(target_os = "linux")]
        let overlay_view = agent.build_view(max_cols, max_rows).or(overlay_view);
        let spans = crate::syntax::update(&mut syntax_worker, session);
        terminal.draw(|f| {
            render_frame(f, &frame_data, theme);
            crate::syntax::paint(f, session, &frame_data, spans);
            if let Some(ov) = &overlay_view {
                render_overlay(f, ov, theme);
            }
        })?;

        if event::poll(Duration::from_millis(50))? {
            let ev = event::read()?;
            #[cfg(target_os = "linux")]
            {
                if let Some(controller) = recovery.as_deref_mut() {
                    let normal = !overlays.is_active()
                        && !lsp_completion_open
                        && session.ui_mode == UiMode::Normal;
                    if controller.handle_keep_quit(&ev, session, normal) {
                        continue;
                    }
                }
                if agent.active() {
                    agent.handle(
                        &ev,
                        session,
                        fs,
                        &overlays.workspace_root,
                        overlays.session_epoch.saturating_add(1),
                    );
                    continue;
                }
                if agent.configured()
                    && !overlays.is_active()
                    && !lsp_completion_open
                    && session.ui_mode == UiMode::Normal
                {
                    if let Event::Key(key) = &ev {
                        if key.kind == KeyEventKind::Press
                            && key.code == KeyCode::F(8)
                            && key.modifiers == KeyModifiers::NONE
                        {
                            agent.open(session, &overlays.workspace_root);
                            continue;
                        }
                    }
                }
            }
            if lsp_completion_open {
                match ev {
                    Event::Resize(w, h) => {
                        session.apply_action(
                            EditorAction::Resize {
                                width: w,
                                height: h,
                            },
                            fs,
                        );
                    }
                    Event::Key(key) if key.kind == KeyEventKind::Press => match key.code {
                        KeyCode::Esc => {
                            lsp_completion_open = false;
                            lsp.invalidate_completions();
                        }
                        KeyCode::Up => {
                            lsp.completions_selected = lsp.completions_selected.saturating_sub(1);
                        }
                        KeyCode::Down => {
                            if lsp.completions_selected + 1 < lsp.completions.len() {
                                lsp.completions_selected += 1;
                            }
                        }
                        KeyCode::Enter => {
                            let w = usize::from(session.viewport.width);
                            let h = usize::from(session.viewport.height.saturating_sub(1));
                            if w >= 6 && h >= 2 {
                                lsp.apply_selected_completion(session);
                                lsp_completion_open = false;
                            }
                        }
                        _ => {}
                    },
                    _ => {}
                }
                continue;
            }
            if !session.workspace_start
                && !overlays.is_active()
                && session.ui_mode == UiMode::Normal
            {
                if let Event::Key(key) = &ev {
                    if key.kind == KeyEventKind::Press && key.modifiers.is_empty() {
                        match key.code {
                            KeyCode::F(6) => {
                                lsp.toggle(session);
                                continue;
                            }
                            KeyCode::F(7) => {
                                lsp.restart(session);
                                continue;
                            }
                            KeyCode::F(12) => {
                                lsp.request_definition(session);
                                continue;
                            }
                            KeyCode::F(2) => {
                                lsp.request_completion(session);
                                continue;
                            }
                            _ => {}
                        }
                    }
                }
            }
            let epoch = overlays.session_epoch;
            if !handle_overlay_event(&ev, overlays, session, fs) {
                if session.ui_mode == UiMode::Normal && !session.workspace_start {
                    let prior = modal;
                    if let Some(action) = modal.handle(&ev, session.viewport.readonly) {
                        if prior != modal {
                            session.status_message = None;
                        } else if prior == ModalNavigation::Navigate
                            && matches!(ev, Event::Paste(_))
                        {
                            session.status_message = Some(if session.viewport.readonly {
                                "Read-only: terminal paste disabled".into()
                            } else {
                                "NAV: terminal paste ignored; press i to insert".into()
                            });
                        }
                        session.apply_action(action, fs);
                        continue;
                    }
                }
                let action = map_crossterm_event_with_keymap(
                    ev,
                    session.ui_mode,
                    session.viewport.readonly,
                    session.viewport.text_rows(),
                    &overlays.shortcuts,
                );
                session.apply_action(action, fs);
            } else if overlays.session_epoch != epoch {
                // New editors can reuse both document and revision IDs.
                lsp.stop();
                syntax_worker = None;
                modal.reset_for_document();
            }
        }
    }

    overlays.close();
    drop(terminal);
    if let Err(errs) = guard.restore() {
        if let Some(first) = errs.into_iter().next() {
            return Err(first);
        }
    }
    if !lsp.finish_saved(session) {
        eprintln!("axon: LSP save notification not confirmed before exit; local save unchanged");
    }
    lsp.stop();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::viewport::QuitChoice;
    use axon_core::HistoryLimits;
    use axon_platform::memory::MemoryFileSystem;
    use crossterm::event::KeyEvent;
    use ratatui::backend::TestBackend;

    fn buffer_row_text(buf: &ratatui::buffer::Buffer, y: u16) -> String {
        let mut s = String::new();
        for x in 0..buf.area.width {
            s.push_str(buf[(x, y)].symbol());
        }
        s
    }

    #[test]
    fn test_backend_renders_document_caret_and_status_labels() {
        let mut fs = MemoryFileSystem::new();
        fs.seed_file(
            "notes.txt",
            "\u{feff}hello\t界e\u{0301}\r\nsecond\r\n"
                .as_bytes()
                .to_vec(),
        );
        let session = DocumentSession::open_from_fs(
            &fs,
            "notes.txt",
            None,
            HistoryLimits::default(),
            60,
            5,
            true,
        )
        .expect("open");

        let backend = TestBackend::new(60, 5);
        let mut terminal = Terminal::new(backend).expect("terminal");
        let theme = Theme::default();
        let frame_data = session.frame().expect("frame");
        terminal
            .draw(|f| render_frame(f, &frame_data, &theme))
            .expect("draw");

        let buf = terminal.backend().buffer();
        let row0 = buffer_row_text(buf, 0);
        let row1 = buffer_row_text(buf, 1);
        let row2 = buffer_row_text(buf, 2);
        let row3 = buffer_row_text(buf, 3);
        let status = buffer_row_text(buf, 4);

        assert!(row0.starts_with("hello   界 e\u{0301}"), "row0={row0:?}");
        assert_eq!(buf[(8, 0)].symbol(), "界");
        assert!(row1.starts_with("second"), "row1={row1:?}");
        assert!(row2.trim().is_empty(), "row2={row2:?}");
        assert!(row3.starts_with('~'), "row3={row3:?}");
        assert!(status.contains("notes.txt"), "status={status:?}");
        assert!(status.contains("[RO]"), "status={status:?}");
        assert!(status.contains("CRLF BOM"), "status={status:?}");
        assert!(status.contains("q/Ctrl+Q quit"), "status={status:?}");
    }

    #[test]
    fn test_backend_renders_dirty_quit_prompt_and_editable_hints() {
        let mut fs = MemoryFileSystem::new();
        fs.seed_file("edit.txt", b"hi\n".to_vec());
        let mut session = DocumentSession::open_from_fs(
            &fs,
            "edit.txt",
            None,
            HistoryLimits::default(),
            60,
            4,
            false,
        )
        .expect("open");

        let backend = TestBackend::new(60, 4);
        let mut terminal = Terminal::new(backend).expect("terminal");
        let theme = Theme::default();

        // Typing 'q' in edit mode inserts 'q', never quits!
        let act = map_crossterm_event(
            Event::Key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE)),
            session.ui_mode,
            session.viewport.readonly,
            session.viewport.text_rows(),
        );
        session.apply_action(act, &mut fs);
        assert!(!session.viewport.should_quit);
        assert!(session.is_dirty());

        let f1 = session.frame().expect("f1");
        terminal.draw(|f| render_frame(f, &f1, &theme)).expect("d1");
        let status = buffer_row_text(terminal.backend().buffer(), 3);
        assert!(status.contains("edit.txt*"), "status={status:?}");
        assert!(
            status.contains("Ctrl+S save | Ctrl+Q quit"),
            "status={status:?}"
        );

        // Request quit while dirty -> ConfirmQuit modal bar rendered.
        session.apply_action(EditorAction::Quit, &mut fs);
        let f2 = session.frame().expect("f2");
        terminal.draw(|f| render_frame(f, &f2, &theme)).expect("d2");
        let prompt = buffer_row_text(terminal.backend().buffer(), 3);
        assert!(prompt.contains("[>Keep editing<]"), "prompt={prompt:?}");
        assert!(prompt.contains("[S]ave"), "prompt={prompt:?}");
        assert!(prompt.contains("[D]iscard"), "prompt={prompt:?}");
    }

    #[test]
    fn key_mapping_respects_modal_layering_and_readonly_scoping() {
        // Read-only single-letter 'q' quits; editable 'q' inserts 'q'.
        let q_plain = Event::Key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE));
        assert_eq!(
            map_crossterm_event(q_plain.clone(), UiMode::Normal, true, 10),
            EditorAction::Quit
        );
        assert_eq!(
            map_crossterm_event(q_plain, UiMode::Normal, false, 10),
            EditorAction::Insert("q".to_string())
        );

        // Conventional copy/cut/paste are local editor actions; Ctrl+C
        // cannot implicitly exit the editor now.
        for (ch, expected) in [
            ('c', EditorAction::CopyLocal),
            ('x', EditorAction::CutLocal),
            ('v', EditorAction::PasteLocal),
        ] {
            assert_eq!(
                map_crossterm_event(
                    Event::Key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::CONTROL)),
                    UiMode::Normal,
                    false,
                    10
                ),
                expected
            );
        }
        // Ctrl+S / Ctrl+Z / Ctrl+Y / Ctrl+Q / Paste.
        assert_eq!(
            map_crossterm_event(
                Event::Key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL)),
                UiMode::Normal,
                false,
                10
            ),
            EditorAction::Save
        );
        assert_eq!(
            map_crossterm_event(Event::Paste("abc".to_string()), UiMode::Normal, false, 10),
            EditorAction::Paste("abc".to_string())
        );

        // Topmost ConfirmQuit intercepts Escape/S/D and ignores Paste.
        let modal = UiMode::ConfirmQuit {
            selected: QuitChoice::KeepEditing,
        };
        assert_eq!(
            map_crossterm_event(
                Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
                modal,
                false,
                10
            ),
            EditorAction::PromptKeepEditing
        );
        assert_eq!(
            map_crossterm_event(Event::Paste("ignored".to_string()), modal, false, 10),
            EditorAction::None
        );

        // Release events are ignored.
        let release_q = Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char('q'),
            KeyModifiers::CONTROL,
            KeyEventKind::Release,
        ));
        assert_eq!(
            map_crossterm_event(release_q, UiMode::Normal, true, 10),
            EditorAction::None
        );
    }

    #[test]
    fn test_backend_handles_empty_and_short_terminals() {
        let mut fs = MemoryFileSystem::new();
        fs.seed_file("empty.txt", Vec::new());

        for (w, h) in [(0, 0), (1, 1), (80, 1), (80, 2)] {
            let session = DocumentSession::open_from_fs(
                &fs,
                "empty.txt",
                None,
                HistoryLimits::default(),
                w,
                h,
                false,
            )
            .expect("open");
            let backend = TestBackend::new(w, h);
            let mut terminal = Terminal::new(backend).expect("terminal");
            let frame_data = session.frame().expect("frame");
            let theme = Theme::default();
            terminal
                .draw(|f| render_frame(f, &frame_data, &theme))
                .expect("draw");
            assert_eq!(terminal.backend().buffer().area.width, w);
            assert_eq!(terminal.backend().buffer().area.height, h);
        }
    }

    #[test]
    fn test_backend_renders_selection_modifiers_and_replace_undo() {
        let mut fs = MemoryFileSystem::new();
        fs.seed_file("sel.txt", "a\t界\nxyz\n".as_bytes().to_vec());
        let mut session = DocumentSession::open_from_fs(
            &fs,
            "sel.txt",
            None,
            HistoryLimits::default(),
            20,
            4,
            false,
        )
        .expect("open");

        // Reversed multi-line selection spanning from "x" on line 1 back to tab after "a" on line 0.
        let original = "a\t界\nxyz\n";
        let start = 1; // byte offset of '\t'
        let end = "a\t界\nx".len();
        session
            .editor
            .dispatch(
                session.view,
                axon_core::Command::SetSelection(axon_core::Selection::new(end, start)),
            )
            .expect("set reversed multiline selection");

        let backend = TestBackend::new(20, 4);
        let mut terminal = Terminal::new(backend).expect("terminal");
        let theme = Theme::default();
        let f = session.frame().expect("frame");
        terminal
            .draw(|fr| render_frame(fr, &f, &theme))
            .expect("draw");
        let buf = terminal.backend().buffer();

        let sel_mod = Modifier::REVERSED | Modifier::UNDERLINED;
        // 'a' at (0,0) is NOT selected; tab cols 1..4 and wide '界' lead cell 4 ARE selected.
        assert!(!buf[(0, 0)].modifier.contains(sel_mod));
        for x in 1..5 {
            assert!(
                buf[(x, 0)].modifier.contains(sel_mod),
                "expected selected modifier at ({x}, 0), got {:?}",
                buf[(x, 0)]
            );
        }
        assert_eq!(buf[(4, 0)].symbol(), "界");
        // 'x' at (0,1) IS selected; 'y' at (1,1) is NOT selected.
        assert!(buf[(0, 1)].modifier.contains(sel_mod));
        assert!(!buf[(1, 1)].modifier.contains(sel_mod));

        // Replace selection and Undo back to exact original text.
        session.apply_action(EditorAction::Insert("Q".to_string()), &mut fs);
        assert_eq!(
            session
                .editor
                .document(session.document)
                .expect("doc")
                .text(),
            "aQyz\n"
        );
        session.apply_action(EditorAction::Undo, &mut fs);
        assert_eq!(
            session
                .editor
                .document(session.document)
                .expect("doc")
                .text(),
            original
        );
    }

    #[test]
    fn test_backend_renders_overlays_and_short_terminals() {
        let mut fs = MemoryFileSystem::new();
        fs.seed_file("doc.txt", b"hello world hello\n".to_vec());
        let mut session = DocumentSession::open_from_fs(
            &fs,
            "doc.txt",
            None,
            HistoryLimits::default(),
            60,
            10,
            false,
        )
        .expect("open");
        let mut overlays = OverlayController::new(std::path::PathBuf::from("."));
        let theme = Theme::default();

        // Command palette overlay renders cleanly.
        overlays.open_palette();
        let backend = TestBackend::new(60, 10);
        let mut terminal = Terminal::new(backend).expect("term");
        let f = session.frame().expect("frame");
        let ov = overlays.build_view(60).expect("ov");
        terminal
            .draw(|fr| {
                render_frame(fr, &f, &theme);
                render_overlay(fr, &ov, &theme);
            })
            .expect("draw");
        let mut saw_palette = false;
        for y in 0..10 {
            if buffer_row_text(terminal.backend().buffer(), y).contains("Command palette") {
                saw_palette = true;
            }
        }
        assert!(saw_palette);

        // Short/zero terminals render Search overlay without panicking.
        overlays.open_search();
        overlays.search.query = "hello".to_string();
        for (w, h) in [(0, 0), (1, 1), (30, 3)] {
            session.viewport.resize(w, h, 1);
            let b = TestBackend::new(w, h);
            let mut t = Terminal::new(b).expect("term");
            let fd = session.frame().expect("frame");
            let ov2 = overlays.build_view(usize::from(w));
            t.draw(|fr| {
                render_frame(fr, &fd, &theme);
                if let Some(o) = &ov2 {
                    render_overlay(fr, o, &theme);
                }
            })
            .expect("draw");
        }
    }

    #[test]
    fn agent_context_palette_keyboard_preview_preserves_dirty_state_and_focus() {
        let mut fs = MemoryFileSystem::new();
        fs.seed_file("doc.txt", "hello 界\r\nnext".as_bytes().to_vec());
        let mut session = DocumentSession::open_from_fs(
            &fs,
            "doc.txt",
            None,
            HistoryLimits::default(),
            80,
            18,
            false,
        )
        .expect("open");
        session.apply_action(EditorAction::Insert("dirty ".into()), &mut fs);
        session
            .editor
            .dispatch(
                session.view,
                axon_core::Command::SetSelection(axon_core::Selection::new(6, 0)),
            )
            .unwrap();
        let before = session.editor.document(session.document).unwrap().text();
        let selection = session
            .editor
            .view(session.view)
            .unwrap()
            .selections
            .clone();
        let revision = session
            .editor
            .document(session.document)
            .unwrap()
            .revision();
        let mut overlays = OverlayController::new(std::path::PathBuf::from("."));
        let key = |code| Event::Key(KeyEvent::new(code, KeyModifiers::NONE));
        assert!(handle_overlay_event(
            &key(KeyCode::F(1)),
            &mut overlays,
            &mut session,
            &mut fs
        ));
        for ch in "preview agent".chars() {
            assert!(handle_overlay_event(
                &key(KeyCode::Char(ch)),
                &mut overlays,
                &mut session,
                &mut fs
            ));
        }
        assert!(handle_overlay_event(
            &key(KeyCode::Enter),
            &mut overlays,
            &mut session,
            &mut fs
        ));
        assert_eq!(overlays.kind, OverlayKind::AgentContextPreview);
        let theme = Theme::default();
        let mut terminal = Terminal::new(TestBackend::new(80, 18)).unwrap();
        let frame = session.frame().unwrap();
        let overlay = overlays.build_view_for_size(80, 17).unwrap();
        terminal
            .draw(|fr| {
                render_frame(fr, &frame, &theme);
                render_overlay(fr, &overlay, &theme);
            })
            .unwrap();
        let output = (0..18)
            .map(|row| buffer_row_text(terminal.backend().buffer(), row))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(output.contains("Context preview") && output.contains("nothing sent"));
        assert!(overlay
            .rows
            .iter()
            .any(|row| row.contains("00000000: dirty")));
        assert!(!overlay.rows.iter().any(|row| row.contains("hello")));
        // Enter, typing, and scroll cannot dispatch or change document;
        // Escape closes the topmost surface and normal editing resumes.
        for code in [
            KeyCode::Enter,
            KeyCode::Char('x'),
            KeyCode::PageDown,
            KeyCode::Left,
            KeyCode::Home,
        ] {
            assert!(handle_overlay_event(
                &key(code),
                &mut overlays,
                &mut session,
                &mut fs
            ));
        }
        for (width, height) in [(0, 0), (1, 1), (30, 3), (80, 18)] {
            assert!(handle_overlay_event(
                &Event::Resize(width, height),
                &mut overlays,
                &mut session,
                &mut fs
            ));
            let mut small = Terminal::new(TestBackend::new(width, height)).unwrap();
            let frame = session.frame().unwrap();
            let view = overlays
                .build_view_for_size(usize::from(width), usize::from(height.saturating_sub(1)));
            small
                .draw(|fr| {
                    render_frame(fr, &frame, &theme);
                    if let Some(view) = &view {
                        render_overlay(fr, view, &theme);
                    }
                })
                .unwrap();
        }
        assert!(handle_overlay_event(
            &key(KeyCode::Esc),
            &mut overlays,
            &mut session,
            &mut fs
        ));
        assert_eq!(overlays.kind, OverlayKind::None);
        assert!(overlays.agent_preview.is_none());
        assert_eq!(
            session.editor.document(session.document).unwrap().text(),
            before
        );
        assert_eq!(
            session
                .editor
                .document(session.document)
                .unwrap()
                .revision(),
            revision
        );
        assert_eq!(
            session.editor.view(session.view).unwrap().selections,
            selection
        );
        assert!(session.is_dirty());
        assert!(!handle_overlay_event(
            &key(KeyCode::Char('x')),
            &mut overlays,
            &mut session,
            &mut fs
        ));
    }

    #[test]
    fn tiny_replace_and_repeat_key_confirm_are_blocked() {
        let mut fs = MemoryFileSystem::new();
        fs.seed_file("r.txt", b"a a a a a a\n".to_vec());
        let mut session = DocumentSession::open_from_fs(
            &fs,
            "r.txt",
            None,
            HistoryLimits::default(),
            3,
            2,
            false,
        )
        .expect("open");
        let mut overlays = OverlayController::new(std::path::PathBuf::from("."));
        overlays.open_replace();
        overlays.search.query = "a".to_string();
        overlays.search.replacement = "Z".to_string();

        // Tiny terminal blocks Enter on ReplaceQuery (does not enter PlanningReplace).
        let enter_press = Event::Key(KeyEvent::new_with_kind(
            KeyCode::Enter,
            KeyModifiers::NONE,
            KeyEventKind::Press,
        ));
        handle_overlay_event(&enter_press, &mut overlays, &mut session, &mut fs);
        assert_eq!(overlays.kind, OverlayKind::ReplaceQuery);
        assert!(session
            .status_message
            .as_deref()
            .unwrap_or("")
            .contains("Resize terminal"));

        // Height 3 (max_rows = 2: title + single field) hides the other input row,
        // so even 1-4 match replace must be blocked and leave document unchanged.
        session.viewport.resize(40, 3, 1);
        for kind in [OverlayKind::ReplaceQuery, OverlayKind::ReplaceWith] {
            overlays.kind = kind;
            overlays.search.query = "a".to_string();
            overlays.search.replacement = "Z".to_string();
            handle_overlay_event(&enter_press, &mut overlays, &mut session, &mut fs);
            assert_eq!(overlays.kind, kind);
            assert_eq!(
                session
                    .editor
                    .document(session.document)
                    .expect("doc")
                    .text(),
                "a a a a a a\n"
            );
        }

        // Narrow terminal with height 3 also blocks 2-match replace without mutation.
        let mut small_fs = MemoryFileSystem::new();
        small_fs.seed_file("s.txt", b"a a\n".to_vec());
        let mut small_session = DocumentSession::open_from_fs(
            &small_fs,
            "s.txt",
            None,
            HistoryLimits::default(),
            40,
            3,
            false,
        )
        .expect("open small");
        overlays.kind = OverlayKind::ReplaceWith;
        handle_overlay_event(
            &enter_press,
            &mut overlays,
            &mut small_session,
            &mut small_fs,
        );
        assert_eq!(overlays.kind, OverlayKind::ReplaceWith);
        assert_eq!(
            small_session
                .editor
                .document(small_session.document)
                .expect("doc")
                .text(),
            "a a\n"
        );

        // Repeat Enter must NOT auto-confirm ConfirmReplaceAll even on a full-size terminal.
        session.viewport.resize(80, 24, 1);
        overlays.kind = OverlayKind::ConfirmReplaceAll { count: 6 };
        let enter_repeat = Event::Key(KeyEvent::new_with_kind(
            KeyCode::Enter,
            KeyModifiers::NONE,
            KeyEventKind::Repeat,
        ));
        handle_overlay_event(&enter_repeat, &mut overlays, &mut session, &mut fs);
        assert_eq!(overlays.kind, OverlayKind::ConfirmReplaceAll { count: 6 });
    }
}
