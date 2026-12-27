//! Minimal command palette definitions and filtering (issue #9).

use crate::keymap::{BoundCommand, ShortcutConfig};

/// Actionable command exposed through the command palette.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaletteCommand {
    OpenFilePicker,
    OpenSearch,
    OpenReplace,
    PreviewAgentContext,
    Save,
    Undo,
    Redo,
    CopyLocal,
    CutLocal,
    PasteLocal,
    Quit,
}

impl PaletteCommand {
    /// Corresponding configurable shortcut action.
    pub const fn bound_command(self) -> Option<BoundCommand> {
        match self {
            Self::OpenFilePicker => Some(BoundCommand::OpenFilePicker),
            Self::OpenSearch => Some(BoundCommand::OpenSearch),
            Self::OpenReplace => Some(BoundCommand::OpenReplace),
            Self::PreviewAgentContext => None,
            Self::Save => Some(BoundCommand::Save),
            Self::Undo => Some(BoundCommand::Undo),
            Self::Redo => Some(BoundCommand::Redo),
            Self::CopyLocal => Some(BoundCommand::CopyLocal),
            Self::CutLocal => Some(BoundCommand::CutLocal),
            Self::PasteLocal => Some(BoundCommand::PasteLocal),
            Self::Quit => Some(BoundCommand::Quit),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PaletteEntry {
    pub command: PaletteCommand,
    pub label: &'static str,
}

impl PaletteEntry {
    /// Return the human-readable shortcut derived from the active [`ShortcutConfig`].
    pub fn shortcut_label(&self, cfg: &ShortcutConfig) -> String {
        self.command
            .bound_command()
            .map(|command| cfg.label_for(command))
            .unwrap_or_default()
    }
}

/// Built-in commands listed in the palette.
pub const PALETTE_ENTRIES: &[PaletteEntry] = &[
    PaletteEntry {
        command: PaletteCommand::OpenFilePicker,
        label: "Open file...",
    },
    PaletteEntry {
        command: PaletteCommand::OpenSearch,
        label: "Search in file...",
    },
    PaletteEntry {
        command: PaletteCommand::OpenReplace,
        label: "Replace in file...",
    },
    PaletteEntry {
        command: PaletteCommand::PreviewAgentContext,
        label: "Preview agent context (local)...",
    },
    PaletteEntry {
        command: PaletteCommand::Save,
        label: "Save document",
    },
    PaletteEntry {
        command: PaletteCommand::Undo,
        label: "Undo",
    },
    PaletteEntry {
        command: PaletteCommand::Redo,
        label: "Redo",
    },
    PaletteEntry {
        command: PaletteCommand::CopyLocal,
        label: "Copy selection (local)",
    },
    PaletteEntry {
        command: PaletteCommand::CutLocal,
        label: "Cut selection (local)",
    },
    PaletteEntry {
        command: PaletteCommand::PasteLocal,
        label: "Paste local clipboard",
    },
    PaletteEntry {
        command: PaletteCommand::Quit,
        label: "Quit",
    },
];

/// Filter palette commands by ASCII case-insensitive substring using default shortcuts.
pub fn filter_palette(query: &str) -> Vec<&'static PaletteEntry> {
    filter_palette_with_config(query, &ShortcutConfig::default())
}

/// Filter palette commands by ASCII case-insensitive substring against the
/// active [`ShortcutConfig`] labels.
pub fn filter_palette_with_config(query: &str, cfg: &ShortcutConfig) -> Vec<&'static PaletteEntry> {
    if query.is_empty() {
        return PALETTE_ENTRIES.iter().collect();
    }
    let q = query.to_ascii_lowercase();
    PALETTE_ENTRIES
        .iter()
        .filter(|e| {
            e.label.to_ascii_lowercase().contains(&q)
                || e.shortcut_label(cfg).to_ascii_lowercase().contains(&q)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keymap::KeyChord;

    #[test]
    fn filters_palette_deterministically_with_custom_shortcuts() {
        assert_eq!(filter_palette("").len(), PALETTE_ENTRIES.len());
        let search = filter_palette("search");
        assert_eq!(search.len(), 1);
        assert_eq!(search[0].command, PaletteCommand::OpenSearch);
        assert!(filter_palette("nonexistent-xyz").is_empty());

        let cfg = ShortcutConfig {
            save: KeyChord::parse("Ctrl+W").expect("parse"),
            ..ShortcutConfig::default()
        };
        let by_custom = filter_palette_with_config("ctrl+w", &cfg);
        assert_eq!(by_custom.len(), 1);
        assert_eq!(by_custom[0].command, PaletteCommand::Save);
    }
}
