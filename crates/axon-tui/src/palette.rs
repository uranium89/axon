//! Minimal command palette definitions and filtering (issue #9).

/// Actionable command exposed through the command palette.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaletteCommand {
    OpenFilePicker,
    OpenSearch,
    OpenReplace,
    Save,
    Undo,
    Redo,
    Quit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PaletteEntry {
    pub command: PaletteCommand,
    pub label: &'static str,
    pub shortcut: &'static str,
}

/// Built-in commands listed in the palette.
pub const PALETTE_ENTRIES: &[PaletteEntry] = &[
    PaletteEntry {
        command: PaletteCommand::OpenFilePicker,
        label: "Open file...",
        shortcut: "Ctrl+P",
    },
    PaletteEntry {
        command: PaletteCommand::OpenSearch,
        label: "Search in file...",
        shortcut: "Ctrl+F",
    },
    PaletteEntry {
        command: PaletteCommand::OpenReplace,
        label: "Replace in file...",
        shortcut: "Ctrl+R",
    },
    PaletteEntry {
        command: PaletteCommand::Save,
        label: "Save document",
        shortcut: "Ctrl+S",
    },
    PaletteEntry {
        command: PaletteCommand::Undo,
        label: "Undo",
        shortcut: "Ctrl+Z",
    },
    PaletteEntry {
        command: PaletteCommand::Redo,
        label: "Redo",
        shortcut: "Ctrl+Y",
    },
    PaletteEntry {
        command: PaletteCommand::Quit,
        label: "Quit",
        shortcut: "Ctrl+Q",
    },
];

/// Filter palette commands by ASCII case-insensitive substring.
pub fn filter_palette(query: &str) -> Vec<&'static PaletteEntry> {
    if query.is_empty() {
        return PALETTE_ENTRIES.iter().collect();
    }
    let q = query.to_ascii_lowercase();
    PALETTE_ENTRIES
        .iter()
        .filter(|e| {
            e.label.to_ascii_lowercase().contains(&q)
                || e.shortcut.to_ascii_lowercase().contains(&q)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_palette_deterministically() {
        assert_eq!(filter_palette("").len(), PALETTE_ENTRIES.len());
        let search = filter_palette("search");
        assert_eq!(search.len(), 1);
        assert_eq!(search[0].command, PaletteCommand::OpenSearch);
        assert!(filter_palette("nonexistent-xyz").is_empty());
    }
}
