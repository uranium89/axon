//! Real Ratatui viewport rendering, Crossterm terminal session guard, and
//! M2.1 interactive editor/viewer event loop (issue #8).
//!
//! Renders structured [`ViewportFrame`] data composed directly from
//! `axon_core::Editor` / `axon_core::ViewSnapshot` with no duplicate
//! authoritative buffer. Follows `docs/ux-guidelines.md` (TasteKit).

use crate::guard::{TerminalGuard, TerminalSession};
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

            match key.code {
                KeyCode::Char('s') if ctrl && !alt => EditorAction::Save,
                KeyCode::Char('q') if ctrl && !alt => EditorAction::Quit,
                KeyCode::Char('c') if ctrl && !alt => EditorAction::Quit,
                KeyCode::Char('z') if ctrl && !alt => EditorAction::Undo,
                KeyCode::Char('y') if ctrl && !alt => EditorAction::Redo,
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

    run_loop(session, fs, guard, &theme)
}

fn run_loop(
    session: &mut DocumentSession,
    fs: &mut dyn FileSystem,
    mut guard: TerminalGuard<CrosstermSession<io::Stdout>>,
    theme: &Theme,
) -> io::Result<()> {
    let mut terminal = Terminal::new(CrosstermBackend::new(guard.session_mut().writer_mut()))?;

    while !session.viewport.should_quit {
        let frame_data = session
            .frame()
            .map_err(|err| io::Error::other(format!("editor snapshot error: {err:?}")))?;
        terminal.draw(|f| render_frame(f, &frame_data, theme))?;

        if event::poll(Duration::from_millis(250))? {
            let ev = event::read()?;
            let action = map_crossterm_event(
                ev,
                session.ui_mode,
                session.viewport.readonly,
                session.viewport.text_rows(),
            );
            session.apply_action(action, fs);
        }
    }

    drop(terminal);
    if let Err(errs) = guard.restore() {
        if let Some(first) = errs.into_iter().next() {
            return Err(first);
        }
    }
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
}
