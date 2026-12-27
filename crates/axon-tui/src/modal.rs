//! Opt-in, minimal keyboard navigation mode. Ordinary editing is the default;
//! overlays retain ownership of their input before this state is consulted.
use crate::viewport::EditorAction;
use axon_core::Movement;
use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModalNavigation {
    Disabled,
    Navigate,
    Insert,
}

impl ModalNavigation {
    pub fn from_env() -> Self {
        Self::from_setting(std::env::var("AXON_MODAL_NAV").ok().as_deref())
    }

    pub fn from_setting(setting: Option<&str>) -> Self {
        if setting == Some("1") {
            Self::Navigate
        } else {
            Self::Disabled
        }
    }

    pub fn badge(self) -> Option<&'static str> {
        match self {
            Self::Disabled => None,
            Self::Navigate => Some("[NAV]"),
            Self::Insert => Some("[INSERT]"),
        }
    }

    pub fn reset_for_document(&mut self) {
        if *self != Self::Disabled {
            *self = Self::Navigate;
        }
    }

    /// Return Some only when modal navigation owns this event. Ctrl/Alt
    /// shortcuts and overlays are not intercepted. i/Esc transitions
    /// are intentional; navigation never inserts ordinary text.
    pub fn handle(&mut self, event: &Event, readonly: bool) -> Option<EditorAction> {
        if *self == Self::Disabled {
            return None;
        }
        if let Event::Key(key) = event {
            if key.kind == KeyEventKind::Release {
                return None;
            }
            let shortcut = key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
            if *self == Self::Insert {
                if key.code == KeyCode::Esc && key.kind == KeyEventKind::Press && !shortcut {
                    *self = Self::Navigate;
                    return Some(EditorAction::None);
                }
                return None;
            }
            if shortcut {
                // The ordinary mapper handles these physical edit keys even
                // with modifiers; in NAV only explicit configured commands
                // are permitted to mutate.
                return if matches!(
                    key.code,
                    KeyCode::Enter
                        | KeyCode::Tab
                        | KeyCode::BackTab
                        | KeyCode::Backspace
                        | KeyCode::Delete
                ) {
                    Some(EditorAction::None)
                } else {
                    None
                };
            }
            let movement = match key.code {
                KeyCode::Char('h') if key.modifiers.is_empty() => Some(Movement::Left),
                KeyCode::Char('j') if key.modifiers.is_empty() => Some(Movement::Down),
                KeyCode::Char('k') if key.modifiers.is_empty() => Some(Movement::Up),
                KeyCode::Char('l') if key.modifiers.is_empty() => Some(Movement::Right),
                KeyCode::Char('0') if key.modifiers.is_empty() => Some(Movement::LineStart),
                KeyCode::Char('$') => Some(Movement::LineEnd),
                _ => None,
            };
            if let Some(move_to) = movement {
                return Some(EditorAction::Move(move_to));
            }
            return match key.code {
                KeyCode::Char('i')
                    if key.modifiers.is_empty() && key.kind == KeyEventKind::Press =>
                {
                    if !readonly {
                        *self = Self::Insert;
                    }
                    Some(EditorAction::None)
                }
                KeyCode::Char('q') if readonly && key.modifiers.is_empty() => None,
                KeyCode::Char(_)
                | KeyCode::Enter
                | KeyCode::Tab
                | KeyCode::BackTab
                | KeyCode::Backspace
                | KeyCode::Delete
                | KeyCode::Esc => Some(EditorAction::None),
                _ => None,
            };
        }
        if *self == Self::Navigate && matches!(event, Event::Paste(_)) {
            return Some(EditorAction::None);
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyEvent;

    fn key(c: KeyCode, m: KeyModifiers) -> Event {
        Event::Key(KeyEvent::new(c, m))
    }

    #[test]
    fn default_and_modal_navigation_dispatch_preserve_shortcuts() {
        let mut mode = ModalNavigation::from_setting(None);
        let i = key(KeyCode::Char('i'), KeyModifiers::NONE);
        assert_eq!(mode.handle(&i, false), None);
        assert_eq!(
            ModalNavigation::from_setting(Some("true")),
            ModalNavigation::Disabled
        );
        mode = ModalNavigation::from_setting(Some("1"));
        assert_eq!(
            mode.handle(&key(KeyCode::Char('l'), KeyModifiers::NONE), false),
            Some(EditorAction::Move(Movement::Right))
        );
        assert_eq!(
            mode.handle(&key(KeyCode::Char('q'), KeyModifiers::NONE), false),
            Some(EditorAction::None)
        );
        assert_eq!(
            mode.handle(&Event::Paste("text".into()), false),
            Some(EditorAction::None)
        );
        assert_eq!(
            mode.handle(&key(KeyCode::Delete, KeyModifiers::NONE), false),
            Some(EditorAction::None)
        );
        assert_eq!(
            mode.handle(&key(KeyCode::Delete, KeyModifiers::CONTROL), false),
            Some(EditorAction::None)
        );
        assert_eq!(
            mode.handle(&key(KeyCode::Char('s'), KeyModifiers::CONTROL), false),
            None
        );
        assert_eq!(mode.handle(&i, true), Some(EditorAction::None));
        assert_eq!(mode, ModalNavigation::Navigate);
        assert_eq!(
            mode.handle(&key(KeyCode::Char('q'), KeyModifiers::NONE), true),
            None
        );
        assert_eq!(mode.handle(&i, false), Some(EditorAction::None));
        assert_eq!(mode, ModalNavigation::Insert);
        assert_eq!(mode.handle(&Event::Paste("text".into()), false), None);
        assert_eq!(
            mode.handle(&key(KeyCode::Esc, KeyModifiers::NONE), false),
            Some(EditorAction::None)
        );
        assert_eq!(mode, ModalNavigation::Navigate);
        mode.handle(&i, false);
        mode.reset_for_document();
        assert_eq!(mode, ModalNavigation::Navigate);
    }
}
