//! Minimal `axon` CLI entrypoint opening a document in a read-only Ratatui
//! viewport (issue #7 / M2.1).
//!
//! Argument parsing and document loading happen strictly before entering raw
//! mode or alternate screen so open errors print actionable diagnostics without
//! corrupting the user's terminal.

use axon_cli::args::{parse_args, CliAction, USAGE};
use axon_core::{HistoryLimits, PersistenceError};
use axon_platform::native::NativeFileSystem;
use axon_platform::LoadError;
use axon_tui::{run_viewer, DocumentSession};
use std::process::ExitCode;

fn main() -> ExitCode {
    let action = match parse_args(std::env::args_os().skip(1)) {
        Ok(action) => action,
        Err(err) => {
            eprintln!("axon: {err}");
            return ExitCode::from(2);
        }
    };

    match action {
        CliAction::Help => {
            print!("{USAGE}");
            ExitCode::SUCCESS
        }
        CliAction::Version => {
            println!("axon {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        CliAction::Open { path, readonly } => open_and_run(&path, readonly),
    }
}

fn open_and_run(path: &str, _requested_readonly: bool) -> ExitCode {
    let fs = NativeFileSystem::new();
    // M2.1 (#7) is a read-only viewer (no editing/save yet), so always display
    // explicit `[RO]` mode and allow `q`/`Ctrl+Q` quit. `_requested_readonly`
    // is preserved in `axon_cli::args` for M2.2 (#8) editing mode.
    let effective_readonly = true;
    let mut session = match DocumentSession::open_from_fs(
        &fs,
        path,
        None,
        HistoryLimits::default(),
        80,
        24,
        effective_readonly,
    ) {
        Ok(session) => session,
        Err(err) => {
            eprintln!("axon: failed to open '{path}': {}", format_open_error(&err));
            return ExitCode::FAILURE;
        }
    };

    if let Err(err) = run_viewer(&mut session) {
        eprintln!("axon: terminal error: {err}");
        return ExitCode::FAILURE;
    }

    ExitCode::SUCCESS
}

fn format_open_error(err: &PersistenceError) -> String {
    match err {
        PersistenceError::Load(LoadError::NotFound) => {
            "file not found (check the path and try again)".to_string()
        }
        PersistenceError::Load(LoadError::IsDirectory) => {
            "path is a directory (pass a regular UTF-8 file)".to_string()
        }
        PersistenceError::Load(LoadError::PermissionDenied(msg)) => {
            format!("permission denied: {msg}")
        }
        PersistenceError::Load(LoadError::Binary) => {
            "file appears to be binary (Axon opens UTF-8 text files only)".to_string()
        }
        PersistenceError::Load(LoadError::InvalidUtf8 { valid_up_to }) => {
            format!("file is not valid UTF-8 (first invalid byte at offset {valid_up_to})")
        }
        PersistenceError::Load(LoadError::TooLarge { len, limit }) => {
            format!("file size {len} bytes exceeds configured limit {limit} bytes")
        }
        other => format!("{other:?}"),
    }
}
