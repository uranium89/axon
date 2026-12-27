//! `axon` CLI entrypoint opening a document in the Ratatui editor/viewer
//! (issue #8 / M2.1).
//!
//! Argument parsing and document loading happen strictly before entering raw
//! mode or alternate screen so open errors print actionable, control-sanitized
//! diagnostics without corrupting the user's terminal.

use axon_cli::args::{parse_args, CliAction, USAGE};
use axon_core::{HistoryLimits, PersistenceError};
use axon_platform::native::NativeFileSystem;
use axon_platform::LoadError;
use axon_tui::{run_viewer, sanitize_control_chars, DocumentSession};
use std::process::ExitCode;

fn main() -> ExitCode {
    let action = match parse_args(std::env::args_os().skip(1)) {
        Ok(action) => action,
        Err(err) => {
            eprintln!("axon: {}", sanitize_control_chars(&err.to_string()));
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
        CliAction::Open { path, readonly } => open_and_run(&path, readonly, None),
        CliAction::OpenWithOfflineAgent {
            path,
            readonly,
            config,
        } => open_and_run(&path, readonly, Some(&config)),
    }
}

fn open_and_run(path: &str, requested_readonly: bool, offline_config: Option<&str>) -> ExitCode {
    #[cfg(not(target_os = "linux"))]
    if offline_config.is_some() {
        eprintln!("axon: offline agent preview is currently Linux-only");
        return ExitCode::FAILURE;
    }
    #[cfg(target_os = "linux")]
    let profile = match offline_config {
        Some(path) => match axon_tui::OfflineProfile::load(std::path::Path::new(path)) {
            Ok(profile) => Some(profile),
            Err(error) => {
                eprintln!("axon: explicit offline profile refused: {error:?}");
                return ExitCode::FAILURE;
            }
        },
        None => None,
    };
    let mut fs = NativeFileSystem::new();
    let mut session = match DocumentSession::open_from_fs(
        &fs,
        path,
        None,
        HistoryLimits::default(),
        80,
        24,
        requested_readonly,
    ) {
        Ok(session) => session,
        Err(err) => {
            let safe_path = sanitize_control_chars(path);
            let safe_err = sanitize_control_chars(&format_open_error(&err));
            eprintln!("axon: failed to open '{safe_path}': {safe_err}");
            return ExitCode::FAILURE;
        }
    };

    #[cfg(target_os = "linux")]
    let result = match profile {
        Some(profile) => axon_tui::run_viewer_with_offline_agent(&mut session, &mut fs, profile),
        None => run_viewer(&mut session, &mut fs),
    };
    #[cfg(not(target_os = "linux"))]
    let result = run_viewer(&mut session, &mut fs);
    if let Err(err) = result {
        eprintln!(
            "axon: terminal error: {}",
            sanitize_control_chars(&err.to_string())
        );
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
