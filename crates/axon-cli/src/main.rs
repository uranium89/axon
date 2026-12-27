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
            print!(
                "{USAGE}\nActive shortcuts:\n{}",
                axon_tui::ShortcutConfig::from_env().active_help()
            );
            let mode = axon_tui::ModalNavigation::from_env()
                .badge()
                .unwrap_or("ordinary editing");
            println!("Initial navigation mode: {mode}");
            ExitCode::SUCCESS
        }
        CliAction::Version => {
            println!("axon {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        CliAction::Open { path, readonly } => open_and_run(&path, readonly, None),
        CliAction::New { path } => open_new(&path),
        CliAction::OpenWithRecovery { path, directory } => open_recovery(&path, &directory),
        CliAction::RecoveryList { directory } => recovery_list(&directory),
        CliAction::RecoveryCopy {
            directory,
            key,
            destination,
            legacy,
        } => recovery_copy(&directory, &key, &destination, legacy),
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
    let is_dir = std::fs::metadata(path).is_ok_and(|m| m.is_dir());
    let opened = if is_dir {
        if offline_config.is_some() {
            eprintln!("axon: choose a document path for offline agent mode");
            return ExitCode::FAILURE;
        }
        match std::fs::canonicalize(path) {
            Ok(root) => match root.to_str() {
                Some(text) => {
                    DocumentSession::open_workspace(text.into(), 80, 24, requested_readonly)
                }
                None => {
                    eprintln!("axon: workspace path is not UTF-8");
                    return ExitCode::FAILURE;
                }
            },
            Err(error) => {
                eprintln!(
                    "axon: cannot resolve workspace: {}",
                    sanitize_control_chars(&error.to_string())
                );
                return ExitCode::FAILURE;
            }
        }
    } else {
        DocumentSession::open_from_fs(
            &fs,
            path,
            None,
            HistoryLimits::default(),
            80,
            24,
            requested_readonly,
        )
    };
    let mut session = match opened {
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

/// Explicit new file: no implicit creation when an ordinary open is missing.
fn open_new(path: &str) -> ExitCode {
    let result = (|| -> Result<(), String> {
        use std::path::Path;
        let target = Path::new(path);
        let name = target
            .file_name()
            .ok_or("new document requires a filename")?;
        let parent = target
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let parent = std::fs::canonicalize(parent).map_err(|_| "new document parent must exist")?;
        if !parent.is_dir() {
            return Err("new document parent must be a directory".into());
        }
        let absolute = parent.join(name);
        match std::fs::symlink_metadata(&absolute) {
            Ok(_) => return Err("new document target already exists; use ordinary open".into()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.to_string()),
        }
        let path = absolute
            .to_str()
            .ok_or("new document path is not UTF-8")?
            .to_owned();
        let mut session = DocumentSession::new_unsaved(path, HistoryLimits::default(), 80, 24)
            .map_err(|e| format_open_error(&e))?;
        let mut fs = NativeFileSystem::new();
        run_viewer(&mut session, &mut fs).map_err(|e| e.to_string())
    })();
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("axon: new document: {}", sanitize_control_chars(&e));
            ExitCode::FAILURE
        }
    }
}

#[cfg(not(target_os = "linux"))]
fn recovery_list(_directory: &str) -> ExitCode {
    eprintln!("axon: secure recovery preview is currently Linux-only");
    ExitCode::FAILURE
}
#[cfg(not(target_os = "linux"))]
fn recovery_copy(_directory: &str, _key: &str, _destination: &str, _legacy: bool) -> ExitCode {
    eprintln!("axon: secure recovery preview is currently Linux-only");
    ExitCode::FAILURE
}

#[cfg(target_os = "linux")]
fn recovery_action_result(result: Result<(), String>) -> ExitCode {
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("axon: recovery: {}", sanitize_control_chars(&error));
            ExitCode::FAILURE
        }
    }
}
#[cfg(target_os = "linux")]
fn existing_journal(
    directory: &str,
) -> Result<axon_platform::native::NativeRecoveryJournal, String> {
    // Copy/list should never create a new empty directory for a typo.
    let meta = std::fs::symlink_metadata(directory).map_err(|e| e.to_string())?;
    if !meta.is_dir() || meta.file_type().is_symlink() {
        return Err("select an existing private recovery directory".into());
    }
    let journal = axon_platform::native::NativeRecoveryJournal::open(directory)
        .map_err(|e| format!("{e:?}"))?;
    journal
        .lock_terminal_session()
        .map_err(|e| format!("{e:?}"))?;
    Ok(journal)
}
#[cfg(target_os = "linux")]
fn recovery_list(directory: &str) -> ExitCode {
    use axon_platform::RecoveryJournal;
    recovery_action_result((|| {
        let journal = existing_journal(directory)?;
        for key in journal.list_keys().map_err(|e| format!("{e:?}"))? {
            println!("{key}");
        }
        Ok(())
    })())
}
#[cfg(target_os = "linux")]
fn recovery_copy(directory: &str, key: &str, destination: &str, legacy: bool) -> ExitCode {
    use axon_platform::native::RecoveryCopyError;
    use std::{
        io::{self, BufRead, IsTerminal, Read, Write},
        path::Path,
    };
    recovery_action_result((|| {
        if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
            return Err("copy requires an interactive terminal".into());
        }
        let journal = existing_journal(directory)?;
        let plan = journal
            .prepare_recovery_copy(key, Path::new(destination), legacy)
            .map_err(|e| format!("{e:?}"))?;
        println!(
            "Recovery copy review · key: {}",
            sanitize_control_chars(key)
        );
        if plan.legacy() {
            println!("Legacy payload-only salvage: target and base metadata are unverified and not used.");
        } else if let Some(source) = plan.source() {
            println!("Recorded original (not opened or changed): {source:?}");
        }
        println!("New destination: {:?}", plan.destination());
        println!(
            "Payload: {} bytes · SHA-256 {}",
            plan.len(),
            plan.payload_hash()
        );
        println!(
            "Record SHA-256: {}\nReview SHA-256: {}",
            plan.record_hash(),
            plan.digest()
        );
        print!("Type EXPORT to create only the new copy, or Enter to cancel: ");
        io::stdout().flush().map_err(|e| e.to_string())?;
        let mut answer = String::new();
        io::stdin()
            .lock()
            .take(64)
            .read_line(&mut answer)
            .map_err(|e| e.to_string())?;
        if answer.trim_end_matches(['\r', '\n']) != "EXPORT" {
            println!("Export cancelled; checkpoint unchanged.");
            return Ok(());
        }
        let digest = plan.digest();
        match plan.publish(digest) {
            Ok(())=>{println!("Copy published; checkpoint retained.");Ok(())},
            Err(RecoveryCopyError::PublishedUnverified)=>Err("Copy was published but durability/location could not be verified; inspect before retrying. Checkpoint retained.".into()),
            Err(e)=>Err(format!("No copy published: {e:?}; checkpoint retained")),
        }
    })())
}

#[cfg(not(target_os = "linux"))]
fn open_recovery(_path: &str, _directory: &str) -> ExitCode {
    eprintln!("axon: secure recovery preview is currently Linux-only");
    ExitCode::FAILURE
}

#[cfg(target_os = "linux")]
fn open_recovery(path: &str, directory: &str) -> ExitCode {
    if let Err(error) = recovery_session(path, directory) {
        eprintln!("axon: recovery: {}", sanitize_control_chars(&error));
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

#[cfg(target_os = "linux")]
fn recovery_session(path: &str, directory: &str) -> Result<(), String> {
    use axon_core::{BaseVersion, Editor, SavedState};
    use axon_platform::{native::NativeRecoveryJournal, ContentHash, FileVersion, RecoveryJournal};
    use std::io::{self, BufRead, IsTerminal, Read, Write};
    use std::path::Path;
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Err("recovery mode requires an interactive terminal".into());
    }
    let metadata = std::fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err("recovery source must be an existing regular file (no final symlink)".into());
    }
    let absolute = std::fs::canonicalize(path).map_err(|e| e.to_string())?;
    let absolute_text = absolute.to_str().ok_or("non-UTF8 canonical source path")?;
    let mut fs = NativeFileSystem::new();
    let mut session = DocumentSession::open_from_fs(
        &fs,
        absolute_text,
        Some(axon_platform::native::MAX_RECOVERY_BYTES as u64),
        HistoryLimits::default(),
        80,
        24,
        false,
    )
    .map_err(|e| format_open_error(&e))?;
    if session.viewport.readonly {
        return Err("read-only source; recovery mode refused".into());
    }
    // The journal does not accept symlinks or unsafe directory modes, and the
    // terminal process holds an exclusive cooperative lease before reading.
    let journal =
        NativeRecoveryJournal::open(Path::new(directory)).map_err(|e| format!("{e:?}"))?;
    journal
        .lock_terminal_session()
        .map_err(|e| format!("{e:?}"))?;
    let journal_dir = std::fs::canonicalize(directory).map_err(|e| e.to_string())?;
    if absolute.starts_with(&journal_dir) {
        return Err("source must be outside the recovery directory".into());
    }
    let key = format!("doc-{}", ContentHash::compute(absolute_text.as_bytes()));
    let mut restored = false;
    if let Some(entry) = journal
        .load(&key)
        .map_err(|e| format!("{e:?}; checkpoint retained"))?
    {
        if entry.target_path != absolute_text {
            return Err("checkpoint target mismatch; retained without restore".into());
        }
        let (Some(hash), Some(len)) = (entry.base_hash, entry.base_len) else {
            return Err(
                "checkpoint lacks full original base metadata; retained without restore".into(),
            );
        };
        let disk = session
            .saved
            .version()
            .ok_or("missing current disk version")?;
        let matches_base = disk.hash == hash && disk.len == len;
        println!(
            "Recovery checkpoint for {}",
            sanitize_control_chars(absolute_text)
        );
        println!(
            "Unsaved bytes: {} | SHA-256: {}",
            entry.bytes.len(),
            ContentHash::compute(&entry.bytes)
        );
        println!("Original base: {len} bytes / {hash}");
        println!("Current disk: {} bytes / {}", disk.len, disk.hash);
        if matches_base {
            println!("Current disk matches the saved base. Restore opens an unsaved buffer; nothing is written.");
        } else {
            println!("CONFLICT: disk changed since checkpoint. Restore opens unsaved RAM only; ordinary save will refuse unless original base matches.");
        }
        print!(
            "Type RESTORE to open the recovered buffer, or Enter to leave checkpoint unchanged: "
        );
        io::stdout().flush().map_err(|e| e.to_string())?;
        let mut answer = String::new();
        io::stdin()
            .lock()
            .take(64)
            .read_line(&mut answer)
            .map_err(|e| e.to_string())?;
        if answer.trim_end_matches(['\r', '\n']) != "RESTORE" {
            println!("Recovery cancelled; checkpoint and source unchanged.");
            return Ok(());
        }
        // Restore only from the exact already validated bytes and keep the
        // original base identity: a new external disk version is never adopted.
        // Lock prevents other cooperating editors from replacing the journal.
        let recovered = String::from_utf8(entry.bytes).map_err(|_| "invalid recovered text")?;
        let mut editor = Editor::new();
        let document = editor.open_document(recovered, HistoryLimits::default());
        let view = editor.open_view(document).map_err(|e| format!("{e:?}"))?;
        session.editor = editor;
        session.document = document;
        session.view = view;
        session.saved = SavedState {
            path: absolute_text.into(),
            base: BaseVersion::Known(FileVersion {
                hash,
                len,
                readonly: false,
                modified_ns: None,
            }),
            saved_revision: None,
        };
        session.status_message = Some(if matches_base {
            "Recovered unsaved buffer; Ctrl+S saves after conflict check".into()
        } else {
            "Recovered unsaved buffer; disk conflict, source not overwritten".into()
        });
        restored = true;
    }
    axon_tui::run_viewer_with_recovery(&mut session, &mut fs, journal, key, restored)
        .map_err(|e| e.to_string())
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
