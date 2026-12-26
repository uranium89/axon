//! Configurable keyboard shortcut definitions for Axon TUI (issue #9).

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

/// Named command actions bound in [`ShortcutConfig`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoundCommand {
    Save,
    Quit,
    Undo,
    Redo,
    OpenFilePicker,
    OpenCommandPalette,
    OpenSearch,
    OpenReplace,
}

/// A single key chord binding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyChord {
    pub code: KeyCode,
    pub modifiers: KeyModifiers,
}

impl KeyChord {
    pub const fn new(code: KeyCode, modifiers: KeyModifiers) -> Self {
        Self { code, modifiers }
    }

    pub fn matches(&self, key: &KeyEvent) -> bool {
        key.code == self.code && key.modifiers == self.modifiers
    }
}

/// Configurable shortcut table keeping plain typing safe from interception.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShortcutConfig {
    pub save: KeyChord,
    pub quit: KeyChord,
    pub undo: KeyChord,
    pub redo: KeyChord,
    pub file_picker: KeyChord,
    pub command_palette: KeyChord,
    pub search: KeyChord,
    pub replace: KeyChord,
}

impl Default for ShortcutConfig {
    fn default() -> Self {
        Self {
            save: KeyChord::new(KeyCode::Char('s'), KeyModifiers::CONTROL),
            quit: KeyChord::new(KeyCode::Char('q'), KeyModifiers::CONTROL),
            undo: KeyChord::new(KeyCode::Char('z'), KeyModifiers::CONTROL),
            redo: KeyChord::new(KeyCode::Char('y'), KeyModifiers::CONTROL),
            file_picker: KeyChord::new(KeyCode::Char('p'), KeyModifiers::CONTROL),
            command_palette: KeyChord::new(KeyCode::F(1), KeyModifiers::NONE),
            search: KeyChord::new(KeyCode::Char('f'), KeyModifiers::CONTROL),
            replace: KeyChord::new(KeyCode::Char('r'), KeyModifiers::CONTROL),
        }
    }
}

impl ShortcutConfig {
    /// Resolve `key` against configured chords.
    pub fn lookup(&self, key: &KeyEvent) -> Option<BoundCommand> {
        if self.save.matches(key) {
            Some(BoundCommand::Save)
        } else if self.quit.matches(key) {
            Some(BoundCommand::Quit)
        } else if self.undo.matches(key) {
            Some(BoundCommand::Undo)
        } else if self.redo.matches(key) {
            Some(BoundCommand::Redo)
        } else if self.file_picker.matches(key) {
            Some(BoundCommand::OpenFilePicker)
        } else if self.command_palette.matches(key) {
            Some(BoundCommand::OpenCommandPalette)
        } else if self.search.matches(key) {
            Some(BoundCommand::OpenSearch)
        } else if self.replace.matches(key) {
            Some(BoundCommand::OpenReplace)
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_and_custom_bindings_resolve_cleanly() {
        let mut cfg = ShortcutConfig::default();
        assert_eq!(
            cfg.lookup(&KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL)),
            Some(BoundCommand::OpenFilePicker)
        );
        assert_eq!(
            cfg.lookup(&KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL)),
            Some(BoundCommand::OpenSearch)
        );
        assert_eq!(
            cfg.lookup(&KeyEvent::new(KeyCode::F(1), KeyModifiers::NONE)),
            Some(BoundCommand::OpenCommandPalette)
        );
        // Plain letters never collide with commands.
        assert_eq!(
            cfg.lookup(&KeyEvent::new(KeyCode::Char('p'), KeyModifiers::NONE)),
            None
        );

        // Rebind file picker to Ctrl+O.
        cfg.file_picker = KeyChord::new(KeyCode::Char('o'), KeyModifiers::CONTROL);
        assert_eq!(
            cfg.lookup(&KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL)),
            Some(BoundCommand::OpenFilePicker)
        );
        assert_eq!(
            cfg.lookup(&KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL)),
            None
        );
    }
}
