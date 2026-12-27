//! Read-only, local context projection. No target/profile/session/prompt/grant
//! exists here; there is deliberately no send or approve action.
use crate::viewport::{expand_and_clip_line, DocumentSession};
use axon_agent::context::{ContextError, Entry, Selection};
use std::path::{Component, Path};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

pub struct LocalContextPreview {
    entry: Entry,
    rows: Vec<String>,
    top: usize,
    left: usize,
    max_width: usize,
}

impl LocalContextPreview {
    pub fn capture(session: &DocumentSession, workspace: &Path) -> Result<Self, &'static str> {
        let document = session
            .editor
            .document(session.document)
            .map_err(|_| "No document")?;
        let view = session
            .editor
            .view(session.view)
            .map_err(|_| "No document view")?;
        let selections = view.selections.as_slice();
        if selections.len() != 1 || selections[0].is_empty() {
            return Err("Select one nonempty range to preview context");
        }
        let path = logical_label(Path::new(&session.saved.path), workspace)?;
        let entry = Entry::preview(&Selection {
            document,
            logical_path: &path,
            range: selections[0].range(),
        })
        .map_err(|error| match error {
            ContextError::Limit => "Context exceeds 64 KiB; select less",
            ContextError::InvalidPath => "Invalid workspace-relative context label",
            _ => "Invalid context selection",
        })?;
        let mut rows = vec![
            format!("File: {}", entry.path()),
            format!(
                "Bytes {}..{} ({} B), rev {}",
                entry.range().start,
                entry.range().end,
                entry.content().len(),
                entry.revision().get()
            ),
            format!("SHA-256: {}", entry.hash()),
            "Escaped text (byte offsets; CR/LF/tab, backslash and hidden chars escaped):".into(),
        ];
        rows.extend(escaped_rows(entry.content(), entry.range().start));
        let max_width = rows.iter().map(|row| row.width()).max().unwrap_or(0);
        Ok(Self {
            entry,
            rows,
            top: 0,
            left: 0,
            max_width,
        })
    }

    /// A preview is tied to exactly the current in-memory selection/revision.
    pub fn is_current(&self, session: &DocumentSession, workspace: &Path) -> bool {
        let (Ok(document), Ok(view), Ok(path)) = (
            session.editor.document(session.document),
            session.editor.view(session.view),
            logical_label(Path::new(&session.saved.path), workspace),
        ) else {
            return false;
        };
        self.entry.id() == document.id()
            && self.entry.revision() == document.revision()
            && self.entry.path() == path
            && view.selections.as_slice().len() == 1
            && view.selections.primary().range() == self.entry.range()
    }

    pub fn scroll_up(&mut self, count: usize) {
        self.top = self.top.saturating_sub(count);
    }

    pub fn scroll_down(&mut self, count: usize) {
        self.top = self
            .top
            .saturating_add(count)
            .min(self.rows.len().saturating_sub(1));
    }

    pub fn home(&mut self) {
        self.top = 0;
        self.left = 0;
    }

    pub fn end(&mut self) {
        self.top = self.rows.len().saturating_sub(1);
    }

    pub fn horizontal(&mut self, right: bool, count: usize, cols: usize) {
        if right {
            self.left = self
                .left
                .saturating_add(count)
                .min(self.max_width.saturating_sub(cols.max(1)));
        } else {
            self.left = self.left.saturating_sub(count);
        }
    }

    pub fn rows(&self, cols: usize, height: usize) -> Vec<String> {
        let available = height.saturating_sub(2);
        if available == 0 || cols < 12 {
            return vec!["Resize / Esc".into()];
        }
        // Clamp on resize without mutating scroll state, so restoring the
        // previous width restores the previous horizontal position.
        let left = self.left.min(self.max_width.saturating_sub(cols));
        self.rows
            .iter()
            .skip(self.top)
            .take(available)
            .map(|row| expand_and_clip_line(row, left, cols, 4).0)
            .collect()
    }

    pub fn position(&self, cols: usize) -> (usize, usize, usize) {
        (
            self.top + 1,
            self.rows.len(),
            self.left.min(self.max_width.saturating_sub(cols)),
        )
    }
}

/// Only a logical relative display label, never a security boundary on disk.
/// Absolute conversion is lexical; no file read, canonicalize or symlink lookup.
pub(crate) fn logical_label(path: &Path, workspace: &Path) -> Result<String, &'static str> {
    let path = std::path::absolute(path).map_err(|_| "Invalid context path")?;
    let root = std::path::absolute(workspace).map_err(|_| "Invalid workspace label")?;
    let relative = path
        .strip_prefix(root)
        .map_err(|_| "File is outside the workspace label")?;
    let mut parts = Vec::new();
    for component in relative.components() {
        if let Component::Normal(part) = component {
            parts.push(part.to_str().ok_or("Invalid UTF-8 context path")?);
        } else {
            return Err("Invalid workspace-relative context path");
        }
    }
    if parts.is_empty() {
        return Err("No workspace-relative filename");
    }
    Ok(parts.join("/"))
}

fn visible(ch: char) -> String {
    if ch == '\\'
        || ch.is_control()
        || ch.width().unwrap_or(0) == 0
        || matches!(
            ch,
            '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
        )
    {
        ch.escape_default().to_string()
    } else {
        ch.to_string()
    }
}

/// Wrap escaped projection on scalar boundaries, with exact source byte
/// offsets. Literal backslash and hidden characters are distinguishable.
/// The entry is bounded to 64 KiB; no whole-buffer clone or redraw-time scan.
fn escaped_rows(text: &str, start: usize) -> Vec<String> {
    let mut rows = Vec::new();
    let mut offset = start;
    let mut row = String::new();
    let mut width = 0;
    for (index, ch) in text.char_indices() {
        let token = visible(ch);
        let w = token.width();
        if !row.is_empty() && width + w > 56 {
            rows.push(format!("{offset:08x}: {row}"));
            row.clear();
            width = 0;
            offset = start + index;
        }
        row.push_str(&token);
        width += w;
        if ch == '\n' {
            rows.push(format!("{offset:08x}: {row}"));
            row.clear();
            width = 0;
            offset = start + index + ch.len_utf8();
        }
    }
    if !row.is_empty() {
        rows.push(format!("{offset:08x}: {row}"));
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use axon_core::{Command, HistoryLimits, Selection as EditorSelection, SelectionSet};
    use axon_platform::memory::MemoryFileSystem;

    fn session(text: &str) -> DocumentSession {
        let mut fs = MemoryFileSystem::new();
        fs.seed_file("work/example.rs", text.as_bytes().to_vec());
        DocumentSession::open_from_fs(
            &fs,
            "work/example.rs",
            None,
            HistoryLimits::default(),
            80,
            24,
            false,
        )
        .unwrap()
    }

    fn select(session: &mut DocumentSession, start: usize, end: usize) {
        session
            .editor
            .dispatch(
                session.view,
                Command::SetSelection(EditorSelection::new(end, start)),
            )
            .unwrap();
    }

    #[test]
    fn exact_reversed_unicode_selection_with_hidden_bytes_visible() {
        let body = "Chào\\\t\r\n\u{202e}\u{200d}\u{1b}X";
        let text = format!("NOT SELECTED {body} NOT SELECTED");
        let mut session = session(&text);
        let start = "NOT SELECTED ".len();
        select(&mut session, start, start + body.len());
        let preview = LocalContextPreview::capture(&session, Path::new("work")).unwrap();
        assert_eq!(preview.entry.content(), body);
        assert_eq!(preview.entry.path(), "example.rs");
        assert_eq!(preview.entry.range(), start..start + body.len());
        assert_eq!(
            preview.entry.hash(),
            axon_platform::ContentHash::compute(body.as_bytes())
        );
        let all = preview.rows.join("\n");
        assert!(!all.contains("NOT SELECTED"));
        assert!(all.contains("Chào"));
        for escaped in [
            "\\\\",
            "\\t",
            "\\r",
            "\\n",
            "\\u{202e}",
            "\\u{200d}",
            "\\u{1b}",
        ] {
            assert!(all.contains(escaped), "missing escape: {escaped:?}");
        }
        assert!(!all.contains('\u{202e}') && !all.contains('\u{1b}'));
        assert!(!session.is_dirty());
        assert!(preview.is_current(&session, Path::new("work")));
    }

    #[test]
    fn refuses_empty_multiple_oversize_and_outside_label() {
        let mut session = session(&"x".repeat(65537));
        assert!(LocalContextPreview::capture(&session, Path::new("work")).is_err());
        session
            .editor
            .dispatch(
                session.view,
                Command::SetSelections(SelectionSet::normalized(
                    vec![EditorSelection::new(0, 1), EditorSelection::new(3, 4)],
                    0,
                )),
            )
            .unwrap();
        assert!(LocalContextPreview::capture(&session, Path::new("work")).is_err());
        select(&mut session, 0, 65537);
        assert_eq!(
            LocalContextPreview::capture(&session, Path::new("work")).err(),
            Some("Context exceeds 64 KiB; select less")
        );
        select(&mut session, 0, 1);
        assert!(LocalContextPreview::capture(&session, Path::new("other")).is_err());
        let preview = LocalContextPreview::capture(&session, Path::new("work")).unwrap();
        select(&mut session, 1, 2);
        assert!(!preview.is_current(&session, Path::new("work")));
    }

    #[test]
    fn scroll_and_resize_do_not_modify_entry() {
        let mut session = session(&format!("{}\nend", "界".repeat(50)));
        let len = session
            .editor
            .document(session.document)
            .unwrap()
            .buffer()
            .len_bytes();
        select(&mut session, 0, len);
        let mut preview = LocalContextPreview::capture(&session, Path::new("work")).unwrap();
        let hash = preview.entry.hash();
        preview.scroll_down(3);
        preview.horizontal(true, 8, 20);
        assert_eq!(preview.position(20).0, 4);
        for (w, h) in [(0, 0), (1, 1), (30, 3), (80, 24)] {
            let _ = preview.rows(w, h);
        }
        preview.home();
        assert_eq!(preview.position(20).0, 1);
        preview.end();
        assert_eq!(preview.position(20).0, preview.position(20).1);
        assert_eq!(preview.entry.hash(), hash);
    }
}
