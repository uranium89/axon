//! Project byte spans onto the existing clipped cells without changing their text.
use crate::viewport::{sanitize_control_chars, DocumentSession, ViewportFrame};
use axon_syntax::{Role, Span, Worker, MAX_BYTES};
use ratatui::{
    style::{Color, Modifier, Style},
    Frame,
};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

fn style(role: Role) -> Style {
    match role {
        Role::Keyword => Style::default()
            .fg(Color::Magenta)
            .add_modifier(Modifier::BOLD),
        Role::Function => Style::default().fg(Color::Cyan),
        Role::Type => Style::default().fg(Color::LightBlue),
        Role::Number => Style::default().fg(Color::Yellow),
        Role::String => Style::default().fg(Color::Green),
        Role::Comment => Style::default().add_modifier(Modifier::ITALIC),
    }
}

pub(crate) fn update<'a>(worker: &'a mut Option<Worker>, session: &DocumentSession) -> &'a [Span] {
    if !session.saved.path.ends_with(".rs") {
        return &[];
    }
    let Ok(doc) = session.editor.document(session.document) else {
        return &[];
    };
    if doc.buffer().len_bytes() > MAX_BYTES {
        return &[];
    }
    if worker.is_none() {
        *worker = Worker::start().ok();
    }
    match worker {
        Some(w) => w.poll(doc.id().0, doc.revision().get(), doc.buffer()),
        None => &[],
    }
}

pub(crate) fn paint(
    frame: &mut Frame<'_>,
    session: &DocumentSession,
    view: &ViewportFrame,
    spans: &[Span],
) {
    if spans.is_empty() {
        return;
    }
    let Ok(doc) = session.editor.document(session.document) else {
        return;
    };
    let area = frame.area();
    let left = session.viewport.left_col;
    let right = left.saturating_add(usize::from(area.width));
    let tab = session.viewport.tab_width;
    for (y, row) in view
        .rows
        .iter()
        .take(usize::from(area.height.saturating_sub(1)))
        .enumerate()
    {
        let Some(index) = row.line_index else {
            continue;
        };
        let Ok(range) = doc.buffer().line_byte_range(index) else {
            continue;
        };
        let mut next = spans.partition_point(|s| s.bytes.end <= range.start);
        if spans.get(next).is_none_or(|s| s.bytes.start >= range.end) {
            continue;
        }
        let Ok(content) = doc.buffer().line_without_eol(index) else {
            continue;
        };
        let mut col = 0;
        for (offset, g) in content.to_string().grapheme_indices(true) {
            let byte = range.start + offset;
            while spans.get(next).is_some_and(|s| s.bytes.end <= byte) {
                next += 1;
            }
            let Some(span) = spans.get(next) else { break };
            if col >= right || span.bytes.start >= range.end {
                break;
            }
            let width = if g == "\t" {
                if tab == 0 {
                    0
                } else {
                    tab - col % tab
                }
            } else {
                sanitize_control_chars(g).width()
            };
            let end = col + width;
            if span.bytes.contains(&byte) && col >= left && end <= right {
                for x in col..end {
                    frame.buffer_mut()[(area.x + (x - left) as u16, area.y + y as u16)]
                        .set_style(style(span.role));
                }
            }
            col = end;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ratatui_view::{render_frame, Theme};
    use axon_core::HistoryLimits;
    use axon_platform::memory::MemoryFileSystem;
    use ratatui::{backend::TestBackend, Terminal};

    #[test]
    fn wide_tabs_and_selection_keep_their_cells() {
        let mut fs = MemoryFileSystem::new();
        let line = "界\te\u{301} fn\r\n";
        fs.seed_file("test.txt", line.as_bytes().to_vec());
        let mut session = DocumentSession::open_from_fs(
            &fs,
            "test.txt",
            None,
            HistoryLimits::default(),
            20,
            4,
            true,
        )
        .unwrap();
        let mut worker = None;
        assert!(update(&mut worker, &session).is_empty());
        assert!(worker.is_none());
        session.viewport.left_col = 2;
        session.viewport.tab_width = 4;
        let mut view = session.frame().unwrap();
        view.rows[0].selected_cols.push(4..6);
        let mut terminal = Terminal::new(TestBackend::new(20, 4)).unwrap();
        let start = line.find("fn").unwrap();
        terminal
            .draw(|f| {
                render_frame(f, &view, &Theme::default());
                paint(
                    f,
                    &session,
                    &view,
                    &[Span {
                        bytes: start..start + 2,
                        role: Role::Keyword,
                    }],
                );
            })
            .unwrap();
        let buf = terminal.backend().buffer();
        assert_eq!(buf[(4, 0)].symbol(), "f");
        assert_eq!(buf[(4, 0)].fg, Color::Magenta);
        assert!(buf[(4, 0)]
            .modifier
            .contains(Modifier::REVERSED | Modifier::BOLD));
        assert_ne!(buf[(3, 0)].fg, Color::Magenta);
    }
}
