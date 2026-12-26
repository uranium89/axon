//! Real Ratatui viewport rendering, Crossterm terminal session guard, and
//! minimal M2.1 read-only event loop (issue #7).
//!
//! Renders structured [`ViewportFrame`] data composed directly from
//! `axon_core::Editor` / `axon_core::ViewSnapshot` with no duplicate
//! authoritative buffer. Follows `docs/ux-guidelines.md` (TasteKit):
//! - Minimal hierarchy: document viewport + single status bar, no clutter.
//! - Semantic style roles rather than hardcoded ornamental styling.
//! - Explicit state labels (`*`, `[RO]`, EOL, `BOM`) and visible `Ctrl+Q quit`.
//! - Topmost surface owns `Escape`; single-letter `q` quit is scoped strictly
//!   to read-only mode so typing is never accidentally intercepted.

use crate::guard::{TerminalGuard, TerminalSession};
use crate::viewport::{DocumentSession, InputEvent, ViewportFrame};
use crossterm::cursor::{Hide, Show};
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, size as terminal_size, EnterAlternateScreen,
    LeaveAlternateScreen,
};
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::Paragraph;
use ratatui::{Frame, Terminal};
use std::io::{self, Write};
use std::time::Duration;

/// Semantic style roles for the minimal M2.1 terminal viewport.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Theme {
    pub surface: Style,
    pub text: Style,
    pub empty_hint: Style,
    pub status_bar: Style,
}

impl Default for Theme {
    fn default() -> Self {
        Self {
            surface: Style::default(),
            text: Style::default(),
            empty_hint: Style::default().add_modifier(Modifier::DIM),
            status_bar: Style::default()
                .fg(Color::Black)
                .bg(Color::Gray)
                .add_modifier(Modifier::BOLD),
        }
    }
}

/// Render a composed [`ViewportFrame`] into a real Ratatui [`Frame`].
///
/// Handles `0×0`, `1×1`, `80×1`, and larger terminals cleanly without panic or
/// underflow.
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
    }

    if let (Some(area), Some(status)) = (status_area, view.status.as_deref()) {
        render_status_bar(frame, area, status, theme.status_bar);
    }
}

fn render_status_bar(frame: &mut Frame<'_>, area: Rect, text: &str, style: Style) {
    let widget = Paragraph::new(Line::styled(text, style)).style(style);
    frame.render_widget(widget, area);
}

/// Translate a Crossterm [`Event`] into a minimal M2.1 [`InputEvent`].
///
/// Single-letter `q` only triggers quit when `readonly` is `true`, keeping
/// editable surfaces free from accidental shortcut interception. `Escape` is a
/// no-op on the bare viewport (topmost active surface owns `Escape`).
pub fn map_crossterm_event(ev: Event, readonly: bool, page_rows: usize) -> InputEvent {
    match ev {
        Event::Resize(width, height) => InputEvent::Resize { width, height },
        Event::Key(key) if key.kind != KeyEventKind::Release => {
            let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
            match key.code {
                KeyCode::Char('q') if ctrl => InputEvent::Quit,
                KeyCode::Char('c') if ctrl => InputEvent::Quit,
                KeyCode::Char('q') if readonly && key.modifiers.is_empty() => InputEvent::Quit,
                KeyCode::Up => InputEvent::ScrollUp(1),
                KeyCode::Down => InputEvent::ScrollDown(1),
                KeyCode::PageUp => InputEvent::ScrollUp(page_rows.max(1)),
                KeyCode::PageDown => InputEvent::ScrollDown(page_rows.max(1)),
                KeyCode::Esc => InputEvent::None,
                _ => InputEvent::None,
            }
        }
        _ => InputEvent::None,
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

    fn hide_cursor(&mut self) -> io::Result<()> {
        execute!(self.out, Hide)
    }

    fn show_cursor(&mut self) -> io::Result<()> {
        execute!(self.out, Show)
    }
}

/// Enter the alternate screen + raw mode via [`TerminalGuard`], render the
/// document in a real Ratatui [`Terminal`], and loop until quit.
///
/// Always restores raw mode, alternate screen, and cursor visibility on exit,
/// I/O error, or panic unwind.
pub fn run_viewer(session: &mut DocumentSession) -> io::Result<()> {
    let (width, height) = terminal_size()?;
    let total_lines = session
        .editor
        .document(session.document)
        .map(|d| d.buffer().len_lines())
        .unwrap_or(0);
    session.viewport.resize(width, height, total_lines);

    let guard =
        TerminalGuard::enter(CrosstermSession::new(io::stdout())).map_err(|(err, _session)| err)?;
    let theme = Theme::default();

    run_loop(session, guard, &theme)
}

fn run_loop(
    session: &mut DocumentSession,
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
            let total_lines = session
                .editor
                .document(session.document)
                .map(|d| d.buffer().len_lines())
                .unwrap_or(0);
            let mapped =
                map_crossterm_event(ev, session.viewport.readonly, session.viewport.text_rows());
            session.viewport.apply_input(mapped, total_lines);
        }
    }

    // Explicitly restore terminal modes and report any restoration error.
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
    use axon_core::{Command, HistoryLimits};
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
    fn test_backend_renders_document_and_status_with_labels() {
        let mut fs = MemoryFileSystem::new();
        fs.seed_file(
            "notes.txt",
            "\u{feff}hello\t界e\u{0301}\r\nsecond\r\n"
                .as_bytes()
                .to_vec(),
        );
        let mut session = DocumentSession::open_from_fs(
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

        // Dirty indicator updates immediately from authoritative Editor state.
        session
            .editor
            .dispatch(session.view, Command::Insert("!".to_string()))
            .expect("insert");
        let frame_data2 = session.frame().expect("frame2");
        terminal
            .draw(|f| render_frame(f, &frame_data2, &theme))
            .expect("draw2");
        let status2 = buffer_row_text(terminal.backend().buffer(), 4);
        assert!(status2.contains("notes.txt*"), "status2={status2:?}");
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
    fn key_mapping_scopes_single_letter_quit_to_readonly() {
        let q_plain = Event::Key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE));
        assert_eq!(
            map_crossterm_event(q_plain.clone(), true, 10),
            InputEvent::Quit
        );
        assert_eq!(map_crossterm_event(q_plain, false, 10), InputEvent::None);

        let ctrl_q = Event::Key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::CONTROL));
        assert_eq!(map_crossterm_event(ctrl_q, false, 10), InputEvent::Quit);

        let release_q = Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char('q'),
            KeyModifiers::CONTROL,
            KeyEventKind::Release,
        ));
        assert_eq!(map_crossterm_event(release_q, true, 10), InputEvent::None);

        let esc = Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert_eq!(map_crossterm_event(esc, true, 10), InputEvent::None);

        assert_eq!(
            map_crossterm_event(Event::Resize(120, 40), true, 10),
            InputEvent::Resize {
                width: 120,
                height: 40,
            }
        );
    }
}
