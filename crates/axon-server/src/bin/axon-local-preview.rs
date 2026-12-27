#[cfg(target_os = "linux")]
fn main() -> std::process::ExitCode {
    use axon_server::{
        owner_file::OwnerFile,
        preview::{ExportError, Preview, MAX_WASM},
        workspace::CopyError,
    };
    use rustix::fs::{Mode, OFlags};
    use std::{
        io::{IsTerminal, Read, Write},
        process::ExitCode,
    };
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        eprintln!("A private interactive terminal is required.");
        return ExitCode::FAILURE;
    }
    let mut args = std::env::args_os().skip(1);
    let Some(path) = args.next() else {
        eprintln!("Usage: axon-local-preview <trusted-built-wasm> [--file <trusted-root> <relative-source> <new-copy-name>]");
        return ExitCode::FAILURE;
    };
    let owner_file = match args.next() {
        None => None,
        Some(flag) if flag == "--file" => {
            let (Some(root), Some(source), Some(output), None) =
                (args.next(), args.next(), args.next(), args.next())
            else {
                eprintln!("File mode requires a trusted root, relative source, and new copy name.");
                return ExitCode::FAILURE;
            };
            let (Some(source), Some(output)) = (source.to_str(), output.to_str()) else {
                eprintln!("UTF-8 paths required.");
                return ExitCode::FAILURE;
            };
            let Ok(fd) = rustix::fs::open(
                root,
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
            ) else {
                eprintln!("Cannot open trusted directory.");
                return ExitCode::FAILURE;
            };
            // Owner supplied directory and source, never a browser path.
            match OwnerFile::open(std::fs::File::from(fd), source, output) {
                Ok(file) => Some(file),
                Err(error) => {
                    eprintln!("Owner file refused: {error:?}");
                    return ExitCode::FAILURE;
                }
            }
        }
        Some(_) => {
            eprintln!("Unrecognized arguments.");
            return ExitCode::FAILURE;
        }
    };
    let mut wasm = Vec::new();
    let Ok(fd) = rustix::fs::open(
        path,
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK | OFlags::NOFOLLOW,
        Mode::empty(),
    ) else {
        eprintln!("Cannot open trusted WASM artifact.");
        return ExitCode::FAILURE;
    };
    let file = std::fs::File::from(fd);
    if !file
        .metadata()
        .is_ok_and(|m| m.is_file() && m.len() <= MAX_WASM as u64)
        || file
            .take(MAX_WASM as u64 + 1)
            .read_to_end(&mut wasm)
            .is_err()
        || wasm.len() > MAX_WASM
    {
        eprintln!("Invalid WASM artifact.");
        return ExitCode::FAILURE;
    }
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return ExitCode::FAILURE;
    };
    runtime.block_on(async {
        let is_file = owner_file.is_some();
        let started = match owner_file {
            Some(file) => Preview::start_file(wasm, file).await,
            None => Preview::start(wasm).await,
        };
        let Ok(mut preview) = started else {
            eprintln!("Private preview unavailable.");
            return ExitCode::FAILURE;
        };
        println!(
            "Private {} RAM preview: http://{}",
            if is_file { "owner-selected" } else { "synthetic" },
            preview.address()
        );
        println!("No automatic save. Expires in 10 minutes. Do not forward or share.");
        if is_file {
            println!("Enter: fresh ticket · review: review confirmed copy · confirm: export reviewed copy · cancel: discard review · quit: stop");
        } else {
            println!("Enter: fresh ticket · quit: stop");
        }
        let (send, mut receive) = tokio::sync::mpsc::channel(1);
        std::thread::spawn(move || {
            let mut input = std::io::stdin().lock();
            let mut byte = [0u8; 1];
            let mut line = Vec::new();
            let mut overflow = false;
            loop {
                if input.read_exact(&mut byte).is_err() { break; }
                if byte[0] == b'\n' {
                    let command = if overflow {
                        None
                    } else {
                        String::from_utf8(std::mem::take(&mut line)).ok()
                    };
                    line.clear();
                    overflow = false;
                    if send.blocking_send(command).is_err() { break; }
                } else if line.len() < 32 {
                    line.push(byte[0]);
                } else {
                    overflow = true;
                }
            }
        });
        fn offer(preview: &Preview) -> bool {
            let Ok(ticket) = preview.ticket() else { return false; };
            let mut out = std::io::stdout().lock();
            out.write_all(b"One-use ticket (paste only into this local page): ")
                .and_then(|()| out.write_all(ticket.as_bytes()))
                .and_then(|()| out.write_all(b"\n"))
                .and_then(|()| out.flush())
                .is_ok()
        }
        if !offer(&preview) { return ExitCode::FAILURE; }
        loop {
            let command = tokio::select! {
                () = preview.finished() => break,
                command = receive.recv() => command,
            };
            let Some(command) = command else { break; };
            match command.as_deref() {
                Some("") => {
                    preview.cancel_export();
                    if !offer(&preview) { break; }
                }
                Some("review") if is_file => match preview.review_export() {
                    Ok(review) => println!(
                        "Confirmed revision {} · {} bytes · SHA-256 {} · new copy {}. Type confirm to export exactly this revision, or cancel. Unsent browser draft is NOT included.",
                        review.revision, review.byte_count, review.hash.to_hex(), review.name.escape_default()
                    ),
                    Err(error) => eprintln!("Review refused: {error:?}"),
                },
                Some("confirm") if is_file => match preview.confirm_export().await {
                    Ok(review) => println!("Exported new copy {} at revision {}. Source unchanged.", review.name.escape_default(), review.revision),
                    Err(ExportError::Storage(CopyError::DurabilityUncertain)) => eprintln!("Copy linked, but directory sync failed. Check copy; it was not retried."),
                    Err(error) => eprintln!("Export refused: {error:?}. Confirmed memory retained."),
                },
                Some("cancel") => {
                    preview.cancel_export();
                    println!("Review cancelled.");
                }
                Some("quit") => break,
                _ => {
                    preview.cancel_export();
                    eprintln!("Unknown command; review cancelled.");
                }
            }
        }
        println!("Preview stopped; memory-only changes discarded.");
        ExitCode::SUCCESS
    })
}
#[cfg(not(target_os = "linux"))]
fn main() -> std::process::ExitCode {
    eprintln!("The private local preview is currently Linux-only.");
    std::process::ExitCode::FAILURE
}
