//! RAII terminal-mode guard ensuring raw mode, alternate screen, bracketed
//! paste, and cursor visibility are always restored on normal exit, error
//! return, or panic.

use std::io;

/// Low-level terminal mode operations wrapped by [`TerminalGuard`].
pub trait TerminalSession {
    fn enter_raw_mode(&mut self) -> io::Result<()>;
    fn leave_raw_mode(&mut self) -> io::Result<()>;
    fn enter_alt_screen(&mut self) -> io::Result<()>;
    fn leave_alt_screen(&mut self) -> io::Result<()>;
    fn enable_bracketed_paste(&mut self) -> io::Result<()> {
        Ok(())
    }
    fn disable_bracketed_paste(&mut self) -> io::Result<()> {
        Ok(())
    }
    fn hide_cursor(&mut self) -> io::Result<()>;
    fn show_cursor(&mut self) -> io::Result<()>;
}

/// Owned guard that enters terminal modes in order and restores them in
/// reverse order on explicit [`TerminalGuard::restore`] or [`Drop`].
pub struct TerminalGuard<S: TerminalSession> {
    session: S,
    raw_mode_active: bool,
    alt_screen_active: bool,
    bracketed_paste_active: bool,
    cursor_hidden: bool,
}

impl<S: TerminalSession> TerminalGuard<S> {
    /// Enter raw mode, alternate screen, bracketed paste, and hide the cursor.
    ///
    /// If any step fails, roll back that step too: control bytes might have
    /// reached the terminal before a write/flush error. All prior modes are
    /// also restored best-effort before returning the error and session.
    pub fn enter(mut session: S) -> Result<Self, (io::Error, S)> {
        if let Err(err) = session.enter_raw_mode() {
            let _ = session.leave_raw_mode();
            return Err((err, session));
        }

        if let Err(err) = session.enter_alt_screen() {
            let _ = session.leave_alt_screen();
            let _ = session.leave_raw_mode();
            return Err((err, session));
        }

        if let Err(err) = session.enable_bracketed_paste() {
            let _ = session.disable_bracketed_paste();
            let _ = session.leave_alt_screen();
            let _ = session.leave_raw_mode();
            return Err((err, session));
        }

        if let Err(err) = session.hide_cursor() {
            let _ = session.show_cursor();
            let _ = session.disable_bracketed_paste();
            let _ = session.leave_alt_screen();
            let _ = session.leave_raw_mode();
            return Err((err, session));
        }

        Ok(Self {
            session,
            raw_mode_active: true,
            alt_screen_active: true,
            bracketed_paste_active: true,
            cursor_hidden: true,
        })
    }

    /// Borrow the underlying session immutably.
    pub fn session(&self) -> &S {
        &self.session
    }

    /// Borrow the underlying session mutably.
    pub fn session_mut(&mut self) -> &mut S {
        &mut self.session
    }

    /// Idempotently restore all active terminal modes in reverse order.
    ///
    /// Every active restoration step is attempted even if an earlier step
    /// returns an I/O error. A failed step stays active so an explicit retry
    /// or Drop can make one more best-effort restoration attempt.
    pub fn restore(&mut self) -> Result<(), Vec<io::Error>> {
        let mut errors = Vec::new();

        if self.cursor_hidden {
            match self.session.show_cursor() {
                Ok(()) => self.cursor_hidden = false,
                Err(err) => errors.push(err),
            }
        }

        if self.bracketed_paste_active {
            match self.session.disable_bracketed_paste() {
                Ok(()) => self.bracketed_paste_active = false,
                Err(err) => errors.push(err),
            }
        }

        if self.alt_screen_active {
            match self.session.leave_alt_screen() {
                Ok(()) => self.alt_screen_active = false,
                Err(err) => errors.push(err),
            }
        }

        if self.raw_mode_active {
            match self.session.leave_raw_mode() {
                Ok(()) => self.raw_mode_active = false,
                Err(err) => errors.push(err),
            }
        }

        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors)
        }
    }
}

impl<S: TerminalSession> Drop for TerminalGuard<S> {
    fn drop(&mut self) {
        let _ = self.restore();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    #[derive(Debug, Default)]
    struct Trace {
        calls: Vec<&'static str>,
        fail_on: Option<&'static str>,
    }

    #[derive(Debug)]
    struct FakeSession {
        trace: Rc<RefCell<Trace>>,
    }

    impl FakeSession {
        fn record(&mut self, name: &'static str) -> io::Result<()> {
            let mut t = self.trace.borrow_mut();
            t.calls.push(name);
            if t.fail_on == Some(name) {
                Err(io::Error::other(format!("injected failure in {name}")))
            } else {
                Ok(())
            }
        }
    }

    impl TerminalSession for FakeSession {
        fn enter_raw_mode(&mut self) -> io::Result<()> {
            self.record("enter_raw_mode")
        }
        fn leave_raw_mode(&mut self) -> io::Result<()> {
            self.record("leave_raw_mode")
        }
        fn enter_alt_screen(&mut self) -> io::Result<()> {
            self.record("enter_alt_screen")
        }
        fn leave_alt_screen(&mut self) -> io::Result<()> {
            self.record("leave_alt_screen")
        }
        fn enable_bracketed_paste(&mut self) -> io::Result<()> {
            self.record("enable_bracketed_paste")
        }
        fn disable_bracketed_paste(&mut self) -> io::Result<()> {
            self.record("disable_bracketed_paste")
        }
        fn hide_cursor(&mut self) -> io::Result<()> {
            self.record("hide_cursor")
        }
        fn show_cursor(&mut self) -> io::Result<()> {
            self.record("show_cursor")
        }
    }

    #[test]
    fn enters_and_restores_in_lifo_order() {
        let trace = Rc::new(RefCell::new(Trace::default()));
        {
            let _guard = TerminalGuard::enter(FakeSession {
                trace: Rc::clone(&trace),
            })
            .expect("enter succeeds");
        }
        assert_eq!(
            trace.borrow().calls,
            vec![
                "enter_raw_mode",
                "enter_alt_screen",
                "enable_bracketed_paste",
                "hide_cursor",
                "show_cursor",
                "disable_bracketed_paste",
                "leave_alt_screen",
                "leave_raw_mode",
            ]
        );
    }

    #[test]
    fn attempts_raw_rollback_if_entry_reports_failure() {
        let trace = Rc::new(RefCell::new(Trace {
            calls: Vec::new(),
            fail_on: Some("enter_raw_mode"),
        }));
        let result = TerminalGuard::enter(FakeSession {
            trace: Rc::clone(&trace),
        });
        assert!(result.is_err());
        assert_eq!(
            trace.borrow().calls,
            vec!["enter_raw_mode", "leave_raw_mode"]
        );
    }

    #[test]
    fn rolls_back_raw_mode_if_alt_screen_fails() {
        let trace = Rc::new(RefCell::new(Trace {
            calls: Vec::new(),
            fail_on: Some("enter_alt_screen"),
        }));
        let res = TerminalGuard::enter(FakeSession {
            trace: Rc::clone(&trace),
        });
        assert!(res.is_err());
        assert_eq!(
            trace.borrow().calls,
            vec![
                "enter_raw_mode",
                "enter_alt_screen",
                "leave_alt_screen",
                "leave_raw_mode"
            ]
        );
    }

    #[test]
    fn rolls_back_on_bracketed_paste_failure() {
        let trace = Rc::new(RefCell::new(Trace {
            calls: Vec::new(),
            fail_on: Some("enable_bracketed_paste"),
        }));
        let res = TerminalGuard::enter(FakeSession {
            trace: Rc::clone(&trace),
        });
        assert!(res.is_err());
        assert_eq!(
            trace.borrow().calls,
            vec![
                "enter_raw_mode",
                "enter_alt_screen",
                "enable_bracketed_paste",
                "disable_bracketed_paste",
                "leave_alt_screen",
                "leave_raw_mode",
            ]
        );
    }

    #[test]
    fn rolls_back_all_if_hide_cursor_fails() {
        let trace = Rc::new(RefCell::new(Trace {
            calls: Vec::new(),
            fail_on: Some("hide_cursor"),
        }));
        let res = TerminalGuard::enter(FakeSession {
            trace: Rc::clone(&trace),
        });
        assert!(res.is_err());
        assert_eq!(
            trace.borrow().calls,
            vec![
                "enter_raw_mode",
                "enter_alt_screen",
                "enable_bracketed_paste",
                "hide_cursor",
                "show_cursor",
                "disable_bracketed_paste",
                "leave_alt_screen",
                "leave_raw_mode",
            ]
        );
    }

    #[test]
    fn restores_on_error_return_and_is_idempotent() {
        let trace = Rc::new(RefCell::new(Trace::default()));
        let mut guard = TerminalGuard::enter(FakeSession {
            trace: Rc::clone(&trace),
        })
        .expect("enter succeeds");
        assert!(guard.restore().is_ok());
        assert!(guard.restore().is_ok());
        drop(guard);
        assert_eq!(
            trace.borrow().calls,
            vec![
                "enter_raw_mode",
                "enter_alt_screen",
                "enable_bracketed_paste",
                "hide_cursor",
                "show_cursor",
                "disable_bracketed_paste",
                "leave_alt_screen",
                "leave_raw_mode",
            ]
        );
    }

    #[test]
    fn restores_on_panic_unwind() {
        let trace = Rc::new(RefCell::new(Trace::default()));
        let trace_in_panic = Rc::clone(&trace);
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            let _guard = TerminalGuard::enter(FakeSession {
                trace: trace_in_panic,
            })
            .expect("enter succeeds");
            panic!("simulated render failure");
        }));
        assert!(outcome.is_err());
        assert_eq!(
            trace.borrow().calls,
            vec![
                "enter_raw_mode",
                "enter_alt_screen",
                "enable_bracketed_paste",
                "hide_cursor",
                "show_cursor",
                "disable_bracketed_paste",
                "leave_alt_screen",
                "leave_raw_mode",
            ]
        );
    }

    #[test]
    fn restore_continues_after_error_and_drop_does_not_panic() {
        let trace = Rc::new(RefCell::new(Trace {
            calls: Vec::new(),
            fail_on: Some("show_cursor"),
        }));
        let mut guard = TerminalGuard::enter(FakeSession {
            trace: Rc::clone(&trace),
        })
        .expect("enter succeeds");
        let errs = guard.restore().expect_err("show_cursor failed");
        assert_eq!(errs.len(), 1);
        drop(guard);
        assert_eq!(
            trace.borrow().calls,
            vec![
                "enter_raw_mode",
                "enter_alt_screen",
                "enable_bracketed_paste",
                "hide_cursor",
                "show_cursor",
                "disable_bracketed_paste",
                "leave_alt_screen",
                "leave_raw_mode",
                "show_cursor",
            ]
        );
    }
}
