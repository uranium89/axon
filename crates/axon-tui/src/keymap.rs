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

    /// Human-readable label for status bars, help text, and the command palette.
    pub fn display(&self) -> String {
        let mut parts = Vec::new();
        if self.modifiers.contains(KeyModifiers::CONTROL) {
            parts.push("Ctrl".to_string());
        }
        if self.modifiers.contains(KeyModifiers::ALT) {
            parts.push("Alt".to_string());
        }
        if self.modifiers.contains(KeyModifiers::SHIFT) {
            parts.push("Shift".to_string());
        }
        let key = match self.code {
            KeyCode::Char(c) => c.to_ascii_uppercase().to_string(),
            KeyCode::F(n) => format!("F{n}"),
            KeyCode::Enter => "Enter".to_string(),
            KeyCode::Esc => "Esc".to_string(),
            KeyCode::Tab => "Tab".to_string(),
            other => format!("{other:?}"),
        };
        parts.push(key);
        parts.join("+")
    }

    /// Parse a simple chord string such as `"Ctrl+O"`, `"Alt+F"`, or `"F1"`.
    pub fn parse(spec: &str) -> Option<Self> {
        let trimmed = spec.trim();
        if trimmed.is_empty() {
            return None;
        }
        let mut modifiers = KeyModifiers::NONE;
        let parts: Vec<&str> = trimmed.split('+').map(str::trim).collect();
        let (key_part, mod_parts) = parts.split_last()?;
        for m in mod_parts {
            match m.to_ascii_lowercase().as_str() {
                "ctrl" | "control" => modifiers |= KeyModifiers::CONTROL,
                "alt" => modifiers |= KeyModifiers::ALT,
                "shift" => modifiers |= KeyModifiers::SHIFT,
                _ => return None,
            }
        }
        let k = key_part.to_ascii_lowercase();
        let code = if let Some(rest) = k.strip_prefix('f') {
            if let Ok(n) = rest.parse::<u8>() {
                if (1..=12).contains(&n) {
                    KeyCode::F(n)
                } else {
                    return None;
                }
            } else if k.len() == 1 {
                KeyCode::Char('f')
            } else {
                return None;
            }
        } else if k.chars().count() == 1 {
            let ch = k.chars().next()?;
            // Avoid accidentally binding bare printable typing characters to commands.
            if modifiers.is_empty() {
                return None;
            }
            KeyCode::Char(ch)
        } else {
            return None;
        };
        Some(Self::new(code, modifiers))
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
            // Avoid Ctrl+H (0x08), which collides with Backspace on legacy POSIX PTYs.
            replace: KeyChord::new(KeyCode::Char('r'), KeyModifiers::CONTROL),
        }
    }
}

impl ShortcutConfig {
    /// Load optional user overrides from `AXON_KEY_*` environment variables,
    /// falling back safely to defaults on unset or invalid values.
    pub fn from_env() -> Self {
        let mut cfg = Self::default();
        apply_env(&mut cfg.save, "AXON_KEY_SAVE");
        apply_env(&mut cfg.quit, "AXON_KEY_QUIT");
        apply_env(&mut cfg.undo, "AXON_KEY_UNDO");
        apply_env(&mut cfg.redo, "AXON_KEY_REDO");
        apply_env(&mut cfg.file_picker, "AXON_KEY_PICKER");
        apply_env(&mut cfg.command_palette, "AXON_KEY_PALETTE");
        apply_env(&mut cfg.search, "AXON_KEY_SEARCH");
        apply_env(&mut cfg.replace, "AXON_KEY_REPLACE");
        cfg
    }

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

    /// Return the visible shortcut label for a command.
    pub fn label_for(&self, cmd: BoundCommand) -> String {
        match cmd {
            BoundCommand::Save => self.save.display(),
            BoundCommand::Quit => self.quit.display(),
            BoundCommand::Undo => self.undo.display(),
            BoundCommand::Redo => self.redo.display(),
            BoundCommand::OpenFilePicker => self.file_picker.display(),
            BoundCommand::OpenCommandPalette => self.command_palette.display(),
            BoundCommand::OpenSearch => self.search.display(),
            BoundCommand::OpenReplace => self.replace.display(),
        }
    }

    /// Status-bar hint string derived directly from the active bindings.
    pub fn status_hint(&self, readonly: bool) -> String {
        if readonly {
            format!("q/{} quit", self.quit.display())
        } else {
            format!(
                "{} save | {} quit",
                self.save.display(),
                self.quit.display()
            )
        }
    }
}

fn apply_env(target: &mut KeyChord, name: &str) {
    if let Ok(val) = std::env::var(name) {
        if let Some(parsed) = KeyChord::parse(&val) {
            *target = parsed;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_and_custom_bindings_resolve_and_format_consistently() {
        let mut cfg = ShortcutConfig::default();
        assert_eq!(
            cfg.lookup(&KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL)),
            Some(BoundCommand::OpenFilePicker)
        );
        assert_eq!(
            cfg.lookup(&KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL)),
            Some(BoundCommand::OpenReplace)
        );
        assert_eq!(
            cfg.lookup(&KeyEvent::new(KeyCode::F(1), KeyModifiers::NONE)),
            Some(BoundCommand::OpenCommandPalette)
        );
        assert_eq!(
            cfg.lookup(&KeyEvent::new(KeyCode::Char('p'), KeyModifiers::NONE)),
            None
        );
        assert_eq!(cfg.status_hint(false), "Ctrl+S save | Ctrl+Q quit");
        assert_eq!(cfg.status_hint(true), "q/Ctrl+Q quit");

        // Rebind save/quit/picker and verify both dispatch and labels update.
        cfg.save = KeyChord::parse("Ctrl+W").expect("parse Ctrl+W");
        cfg.quit = KeyChord::parse("Ctrl+E").expect("parse Ctrl+E");
        cfg.file_picker = KeyChord::parse("Ctrl+O").expect("parse Ctrl+O");
        assert_eq!(
            cfg.lookup(&KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL)),
            Some(BoundCommand::Save)
        );
        assert_eq!(
            cfg.lookup(&KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL)),
            None
        );
        assert_eq!(cfg.status_hint(false), "Ctrl+W save | Ctrl+E quit");
        assert_eq!(cfg.label_for(BoundCommand::OpenFilePicker), "Ctrl+O");

        // Bare single letter rejected so typing is never hijacked.
        assert_eq!(KeyChord::parse("q"), None);
        assert_eq!(
            KeyChord::parse("F1"),
            Some(KeyChord::new(KeyCode::F(1), KeyModifiers::NONE))
        );
        assert_eq!(
            KeyChord::parse("Ctrl+F"),
            Some(KeyChord::new(KeyCode::Char('f'), KeyModifiers::CONTROL))
        );
    }
}
