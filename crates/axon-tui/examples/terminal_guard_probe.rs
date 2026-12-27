//! Synthetic PTY-only failure probe exercising the same real Crossterm backend
//! and guard as the viewer. Never used by the shipped CLI.
use axon_tui::{CrosstermSession, TerminalGuard};
use std::io::{self, Write};

// Flush real stdout first, then simulate one I/O error. This proves that
// a failed mode transition may already have reached the terminal.
struct FailFlush {
    stdout: io::Stdout,
    count: usize,
    fail_at: usize,
}

impl Write for FailFlush {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.stdout.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.stdout.flush()?;
        self.count += 1;
        if self.count == self.fail_at {
            Err(io::Error::other("injected flush after actual escape"))
        } else {
            Ok(())
        }
    }
}

fn probe(mode: &str) -> io::Result<()> {
    let fail_at = match mode {
        "partial-alt" => 1,
        "partial-paste" => 2,
        "partial-cursor" => 3,
        "restore-retry" => 4,
        _ => 0,
    };
    let writer = FailFlush {
        stdout: io::stdout(),
        count: 0,
        fail_at,
    };
    let result = TerminalGuard::enter(CrosstermSession::new(writer));
    let mut guard = match result {
        Ok(guard) => guard,
        Err((err, _)) if matches!(mode, "partial-alt" | "partial-paste" | "partial-cursor") => {
            return Err(err);
        }
        Err((err, _)) => return Err(err),
    };
    match mode {
        "normal" => guard
            .restore()
            .map_err(|_| io::Error::other("restore failed")),
        "io-error" => Err(io::Error::other("synthetic viewer I/O return")),
        "panic" => panic!("synthetic viewer panic unwind"),
        "restore-retry" => {
            assert!(guard.restore().is_err(), "injected restore failure");
            // Drop retries the failed cursor restore, even though raw mode
            // and the other controls were already restored.
            Err(io::Error::other("synthetic restoration error"))
        }
        _ => Err(io::Error::other("expected partial setup error")),
    }
}

fn main() -> io::Result<()> {
    let mode = std::env::args().nth(1).expect("probe mode");
    probe(&mode)
}
