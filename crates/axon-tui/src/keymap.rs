//! Configurable keyboard shortcut definitions for Axon TUI (issue #9).

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

/// Named command actions bound in [`ShortcutConfig`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoundCommand {
    Save,
    Quit,
    Undo,
    Redo,
    CopyLocal,
    CutLocal,
    PasteLocal,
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

    /// Return `true` for reserved/ambiguous terminal control chords that would
    /// collide with Enter, Tab, Backspace, the protected Ctrl+C copy/modal
    /// cancel, or the bare F2–F12 feature keys.
    pub fn is_reserved(&self) -> bool {
        if self.modifiers.is_empty() && matches!(self.code, KeyCode::F(2..=12)) {
            return true;
        }
        if self.modifiers == KeyModifiers::CONTROL {
            matches!(self.code, KeyCode::Char('c' | 'h' | 'i' | 'j' | 'm' | '['))
        } else {
            false
        }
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
    ///
    /// Rejects bare printable characters (including `"f"`/`"F"`), Shift-only
    /// printable bindings (which would hijack uppercase typing), and reserved
    /// terminal control chords (`Ctrl+C`, `Ctrl+H`, `Ctrl+I`, `Ctrl+J`,
    /// `Ctrl+M`, `Ctrl+[`) and bare F2–F12 feature keys.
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
            if rest.is_empty() {
                // Single letter 'f'/'F' — never bypass bare/Shift-only protection.
                if !modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) {
                    return None;
                }
                KeyCode::Char('f')
            } else if let Ok(n) = rest.parse::<u8>() {
                if (1..=12).contains(&n) {
                    KeyCode::F(n)
                } else {
                    return None;
                }
            } else {
                return None;
            }
        } else if k.chars().count() == 1 {
            let ch = k.chars().next()?;
            if ch.is_control() {
                return None;
            }
            // Require Ctrl or Alt so bare and Shift-only printable keys always type.
            if !modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) {
                return None;
            }
            KeyCode::Char(ch)
        } else {
            return None;
        };

        let chord = Self::new(code, modifiers);
        if chord.is_reserved() {
            return None;
        }
        Some(chord)
    }
}

/// Configurable shortcut table keeping plain typing safe from interception.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShortcutConfig {
    pub save: KeyChord,
    pub quit: KeyChord,
    pub undo: KeyChord,
    pub redo: KeyChord,
    pub copy: KeyChord,
    pub cut: KeyChord,
    pub paste: KeyChord,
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
            copy: KeyChord::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
            cut: KeyChord::new(KeyCode::Char('x'), KeyModifiers::CONTROL),
            paste: KeyChord::new(KeyCode::Char('v'), KeyModifiers::CONTROL),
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
    /// falling back safely to defaults on unset, invalid, reserved, or
    /// duplicate chords.
    pub fn from_env() -> Self {
        let env_pairs = [
            ("AXON_KEY_SAVE", std::env::var("AXON_KEY_SAVE").ok()),
            ("AXON_KEY_QUIT", std::env::var("AXON_KEY_QUIT").ok()),
            ("AXON_KEY_UNDO", std::env::var("AXON_KEY_UNDO").ok()),
            ("AXON_KEY_REDO", std::env::var("AXON_KEY_REDO").ok()),
            ("AXON_KEY_COPY", std::env::var("AXON_KEY_COPY").ok()),
            ("AXON_KEY_CUT", std::env::var("AXON_KEY_CUT").ok()),
            ("AXON_KEY_PASTE", std::env::var("AXON_KEY_PASTE").ok()),
            ("AXON_KEY_PICKER", std::env::var("AXON_KEY_PICKER").ok()),
            ("AXON_KEY_PALETTE", std::env::var("AXON_KEY_PALETTE").ok()),
            ("AXON_KEY_SEARCH", std::env::var("AXON_KEY_SEARCH").ok()),
            ("AXON_KEY_REPLACE", std::env::var("AXON_KEY_REPLACE").ok()),
        ];
        Self::from_overrides(
            env_pairs
                .iter()
                .map(|(k, v)| (*k, v.as_deref()))
                .collect::<Vec<_>>()
                .as_slice(),
        )
    }

    /// Apply `(env_name, value)` overrides while rejecting invalid, reserved,
    /// or duplicate chords so every command keeps a unique safe binding.
    pub fn from_overrides(overrides: &[(&str, Option<&str>)]) -> Self {
        let mut cfg = Self::default();
        for &(name, value) in overrides {
            let Some(raw) = value else {
                continue;
            };
            let Some(parsed) = KeyChord::parse(raw) else {
                continue;
            };
            let all = [
                cfg.save,
                cfg.quit,
                cfg.undo,
                cfg.redo,
                cfg.copy,
                cfg.cut,
                cfg.paste,
                cfg.file_picker,
                cfg.command_palette,
                cfg.search,
                cfg.replace,
            ];
            let slot = match name {
                "AXON_KEY_SAVE" => &mut cfg.save,
                "AXON_KEY_QUIT" => &mut cfg.quit,
                "AXON_KEY_UNDO" => &mut cfg.undo,
                "AXON_KEY_REDO" => &mut cfg.redo,
                "AXON_KEY_COPY" => &mut cfg.copy,
                "AXON_KEY_CUT" => &mut cfg.cut,
                "AXON_KEY_PASTE" => &mut cfg.paste,
                "AXON_KEY_PICKER" => &mut cfg.file_picker,
                "AXON_KEY_PALETTE" => &mut cfg.command_palette,
                "AXON_KEY_SEARCH" => &mut cfg.search,
                "AXON_KEY_REPLACE" => &mut cfg.replace,
                _ => continue,
            };
            if *slot == parsed {
                continue;
            }
            // Reject duplicate chords so two actions never silently shadow each other.
            if !all.contains(&parsed) {
                *slot = parsed;
            }
        }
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
        } else if self.copy.matches(key) {
            Some(BoundCommand::CopyLocal)
        } else if self.cut.matches(key) {
            Some(BoundCommand::CutLocal)
        } else if self.paste.matches(key) {
            Some(BoundCommand::PasteLocal)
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
            BoundCommand::CopyLocal => self.copy.display(),
            BoundCommand::CutLocal => self.cut.display(),
            BoundCommand::PasteLocal => self.paste.display(),
            BoundCommand::OpenFilePicker => self.file_picker.display(),
            BoundCommand::OpenCommandPalette => self.command_palette.display(),
            BoundCommand::OpenSearch => self.search.display(),
            BoundCommand::OpenReplace => self.replace.display(),
        }
    }

    /// CLI help from the same command IDs used by dispatch and the palette.
    pub fn active_help(&self) -> String {
        use BoundCommand::*;
        let actions = [
            (Save, "Save document"),
            (Quit, "Quit (prompts when dirty)"),
            (Undo, "Undo"),
            (Redo, "Redo"),
            (CopyLocal, "Copy selection (local)"),
            (CutLocal, "Cut selection (local)"),
            (PasteLocal, "Paste local clipboard"),
            (OpenFilePicker, "Open file picker"),
            (OpenCommandPalette, "Open command palette"),
            (OpenSearch, "Search"),
            (OpenReplace, "Replace"),
        ];
        actions
            .iter()
            .map(|(cmd, title)| format!("  {:<19} {title}\n", self.label_for(*cmd)))
            .collect()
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clipboard_defaults_are_distinct_and_reserved_copy_cannot_be_stolen() {
        let cfg = ShortcutConfig::default();
        for (ch, command) in [
            ('c', BoundCommand::CopyLocal),
            ('x', BoundCommand::CutLocal),
            ('v', BoundCommand::PasteLocal),
        ] {
            assert_eq!(
                cfg.lookup(&KeyEvent::new(KeyCode::Char(ch), KeyModifiers::CONTROL)),
                Some(command)
            );
        }
        let cfg = ShortcutConfig::from_overrides(&[
            ("AXON_KEY_SAVE", Some("Ctrl+V")),
            ("AXON_KEY_QUIT", Some("Ctrl+C")),
            ("AXON_KEY_COPY", Some("Alt+C")),
        ]);
        assert_eq!(cfg.save, ShortcutConfig::default().save);
        assert_eq!(cfg.quit, ShortcutConfig::default().quit);
        assert_eq!(cfg.label_for(BoundCommand::CopyLocal), "Alt+C");
    }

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

        // Reject bare keys (including 'f'/'F'), Shift-only printable keys, and reserved chords.
        for rejected in [
            "q",
            "f",
            "F",
            "Shift+A",
            "Shift+F",
            "Ctrl+C",
            "Ctrl+H",
            "Ctrl+I",
            "Ctrl+J",
            "Ctrl+M",
            "F2",
            "F6",
            "F12",
            "Alt+\u{1b}",
        ] {
            assert_eq!(KeyChord::parse(rejected), None, "should reject {rejected}");
        }
        assert_eq!(
            KeyChord::parse("F1"),
            Some(KeyChord::new(KeyCode::F(1), KeyModifiers::NONE))
        );
        assert_eq!(
            KeyChord::parse("Ctrl+F"),
            Some(KeyChord::new(KeyCode::Char('f'), KeyModifiers::CONTROL))
        );
        assert!(KeyChord::parse("Ctrl+F6").is_some());
        assert!(cfg
            .active_help()
            .contains("Ctrl+W              Save document"));
        assert_eq!(
            KeyChord::parse("Alt+F"),
            Some(KeyChord::new(KeyCode::Char('f'), KeyModifiers::ALT))
        );
    }

    #[test]
    fn duplicate_and_reserved_overrides_fall_back_safely() {
        let cfg = ShortcutConfig::from_overrides(&[
            ("AXON_KEY_SAVE", Some("Ctrl+Q")),     // duplicates default Quit!
            ("AXON_KEY_QUIT", Some("Ctrl+C")),     // reserved!
            ("AXON_KEY_SEARCH", Some("f")),        // bare printable!
            ("AXON_KEY_REPLACE", Some("Shift+R")), // Shift-only printable!
            ("AXON_KEY_PICKER", Some("Ctrl+O")),   // valid unique override!
        ]);
        assert_eq!(cfg.save, ShortcutConfig::default().save);
        assert_eq!(cfg.quit, ShortcutConfig::default().quit);
        assert_eq!(cfg.search, ShortcutConfig::default().search);
        assert_eq!(cfg.replace, ShortcutConfig::default().replace);
        assert_eq!(
            cfg.file_picker,
            KeyChord::new(KeyCode::Char('o'), KeyModifiers::CONTROL)
        );
    }
}
