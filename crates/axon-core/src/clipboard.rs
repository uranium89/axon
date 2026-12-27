//! Portable in-process clipboard. No system clipboard, terminal escape,
//! storage, network or provider APIs. The frontend owns this value for its
//! authorized editor session and must enforce view/read-only permissions.
use crate::{Command, Editor, EditorError, ViewId};

pub const MAX_LOCAL_CLIPBOARD_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipboardError {
    EmptySelection,
    MultipleSelections,
    Limit,
    EmptyClipboard,
    Editor(EditorError),
}

/// One bounded UTF-8 selection. Deliberately not Debug/Serialize/Clone:
/// source text must not accidentally appear in diagnostics or persistence.
#[derive(Default)]
pub struct LocalClipboard {
    text: Option<String>,
}

impl LocalClipboard {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn len(&self) -> usize {
        self.text.as_ref().map_or(0, String::len)
    }
    pub fn is_empty(&self) -> bool {
        self.text.is_none()
    }
    pub(crate) fn selected(editor: &Editor, view: ViewId) -> Result<String, ClipboardError> {
        let view = editor.view(view).map_err(ClipboardError::Editor)?;
        if view.selections.as_slice().len() != 1 {
            return Err(ClipboardError::MultipleSelections);
        }
        let range = view.selections.primary().range();
        if range.is_empty() {
            return Err(ClipboardError::EmptySelection);
        }
        if range.len() > MAX_LOCAL_CLIPBOARD_BYTES {
            return Err(ClipboardError::Limit);
        }
        let doc = editor
            .document(view.document)
            .map_err(ClipboardError::Editor)?;
        let text = doc
            .buffer()
            .slice(&range)
            .map_err(|e| ClipboardError::Editor(crate::EditError::InvalidRange(e).into()))?
            .to_string();
        Ok(text)
    }
    /// Read exact selected bytes, without modifying the document or history.
    /// A refused copy leaves the preceding clipboard intact.
    pub fn copy(&mut self, editor: &Editor, view: ViewId) -> Result<usize, ClipboardError> {
        let text = Self::selected(editor, view)?;
        let len = text.len();
        self.text = Some(text);
        Ok(len)
    }
    /// Cut as one normal user edit. Capture first; only replace the clipboard
    /// after successful revision-checked removal.
    pub fn cut(&mut self, editor: &mut Editor, view: ViewId) -> Result<usize, ClipboardError> {
        let text = Self::selected(editor, view)?;
        let len = text.len();
        editor
            .dispatch(view, Command::DeleteBackward)
            .map_err(ClipboardError::Editor)?
            .ok_or(ClipboardError::EmptySelection)?;
        self.text = Some(text);
        Ok(len)
    }
    /// Paste exact local bytes into a single current selection/caret using a
    /// normal user transaction. Clipboard is not consumed or rewritten.
    pub fn paste(&self, editor: &mut Editor, view: ViewId) -> Result<usize, ClipboardError> {
        let text = self.text.as_ref().ok_or(ClipboardError::EmptyClipboard)?;
        let target = editor.view(view).map_err(ClipboardError::Editor)?;
        if target.selections.as_slice().len() != 1 {
            return Err(ClipboardError::MultipleSelections);
        }
        editor
            .dispatch(view, Command::Insert(text.clone()))
            .map_err(ClipboardError::Editor)?;
        Ok(text.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{HistoryLimits, Selection, SelectionSet};
    #[test]
    fn exact_unicode_crlf_cut_and_paste_are_independent_undo_groups() {
        let mut editor = Editor::new();
        let source = "pre|界\r\n🦀|suffix";
        let doc = editor.open_document(source.into(), HistoryLimits::default());
        let view = editor.open_view(doc).unwrap();
        let mut clipboard = LocalClipboard::new();
        assert_eq!(
            clipboard.paste(&mut editor, view),
            Err(ClipboardError::EmptyClipboard)
        );
        editor
            .dispatch(view, Command::SetSelection(Selection::new(4, 13)))
            .unwrap();
        let rev = editor.document(doc).unwrap().revision();
        assert_eq!(clipboard.copy(&editor, view), Ok(9));
        assert_eq!(editor.document(doc).unwrap().revision(), rev);
        assert_eq!(clipboard.cut(&mut editor, view), Ok(9));
        assert_eq!(editor.document(doc).unwrap().text(), "pre||suffix");
        assert_eq!(editor.document(doc).unwrap().history_stats().undo_groups, 1);
        editor.dispatch(view, Command::Undo).unwrap();
        assert_eq!(editor.document(doc).unwrap().text(), source);
        assert_eq!(
            editor.view(view).unwrap().selections.primary().range(),
            4..13
        );
        let other = editor.open_document("tail".into(), HistoryLimits::default());
        let target = editor.open_view(other).unwrap();
        assert_eq!(clipboard.paste(&mut editor, target), Ok(9));
        assert_eq!(editor.document(other).unwrap().text(), "界\r\n🦀tail");
        editor.dispatch(target, Command::Undo).unwrap();
        assert_eq!(editor.document(other).unwrap().text(), "tail");
        assert_eq!(clipboard.len(), 9);
    }
    #[test]
    fn refused_empty_multiple_or_huge_selection_keeps_prior_clipboard() {
        let mut editor = Editor::new();
        let doc = editor.open_document(
            format!("a{}", "z".repeat(MAX_LOCAL_CLIPBOARD_BYTES)),
            HistoryLimits::default(),
        );
        let view = editor.open_view(doc).unwrap();
        let mut clipboard = LocalClipboard::new();
        editor
            .dispatch(view, Command::SetSelection(Selection::new(0, 1)))
            .unwrap();
        clipboard.copy(&editor, view).unwrap();
        editor
            .dispatch(view, Command::SetSelection(Selection::caret(0)))
            .unwrap();
        assert_eq!(
            clipboard.cut(&mut editor, view),
            Err(ClipboardError::EmptySelection)
        );
        editor
            .dispatch(
                view,
                Command::SetSelections(SelectionSet::normalized(
                    vec![Selection::new(0, 1), Selection::new(2, 3)],
                    0,
                )),
            )
            .unwrap();
        assert_eq!(
            clipboard.copy(&editor, view),
            Err(ClipboardError::MultipleSelections)
        );
        assert_eq!(
            clipboard.cut(&mut editor, view),
            Err(ClipboardError::MultipleSelections)
        );
        assert_eq!(
            clipboard.paste(&mut editor, view),
            Err(ClipboardError::MultipleSelections)
        );
        editor
            .dispatch(
                view,
                Command::SetSelection(Selection::new(0, MAX_LOCAL_CLIPBOARD_BYTES + 1)),
            )
            .unwrap();
        assert_eq!(clipboard.copy(&editor, view), Err(ClipboardError::Limit));
        assert_eq!(clipboard.cut(&mut editor, view), Err(ClipboardError::Limit));
        assert_eq!(clipboard.len(), 1);
        assert_eq!(editor.document(doc).unwrap().revision().get(), 0);
        let other = editor.open_document(String::new(), HistoryLimits::default());
        let v = editor.open_view(other).unwrap();
        clipboard.paste(&mut editor, v).unwrap();
        assert_eq!(editor.document(other).unwrap().text(), "a");
    }
}
