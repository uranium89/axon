#[cfg(target_os = "linux")]
fn main() -> std::process::ExitCode {
    use axon_server::preview::{Preview, MAX_WASM};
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
        eprintln!("Usage: axon-local-preview <trusted-built-wasm>");
        return ExitCode::FAILURE;
    };
    if args.next().is_some() {
        eprintln!("Exactly one trusted WASM artifact is required.");
        return ExitCode::FAILURE;
    }
    let mut wasm = Vec::new();
    let Ok(fd) = rustix::fs::open(
        path,
        rustix::fs::OFlags::RDONLY
            | rustix::fs::OFlags::CLOEXEC
            | rustix::fs::OFlags::NONBLOCK
            | rustix::fs::OFlags::NOFOLLOW,
        rustix::fs::Mode::empty(),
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
        let Ok(mut preview) = Preview::start(wasm).await else {
            eprintln!("Private preview unavailable.");
            return ExitCode::FAILURE;
        };
        println!(
            "Private synthetic RAM preview: http://{}",
            preview.address()
        );
        println!("No disk save. Expires in 10 minutes. Do not forward or share.");
        let (send, mut receive) = tokio::sync::mpsc::channel(1);
        // Terminal only; no shell commands or credential input. The OS
        // process owns this thread, which need not delay preview expiry.
        std::thread::spawn(move || {
            let mut input = std::io::stdin().lock();
            let mut byte = [0u8; 1];
            loop {
                if input.read_exact(&mut byte).is_err() {
                    break;
                }
                if byte[0] == b'\n' && send.blocking_send(()).is_err() {
                    break;
                }
            }
        });
        while let Ok(ticket) = preview.ticket() {
            let mut out = std::io::stdout().lock();
            if out
                .write_all(b"One-use ticket (paste only into this local page): ")
                .and_then(|()| out.write_all(ticket.as_bytes()))
                .and_then(|()| {
                    out.write_all(
                        b"\nPress Enter for a fresh ticket; Ctrl-C or terminal EOF to stop.\n",
                    )
                })
                .and_then(|()| out.flush())
                .is_err()
            {
                return ExitCode::FAILURE;
            }
            drop(out);
            drop(ticket);
            tokio::select! {
                () = preview.finished() => break,
                command = receive.recv() => if command.is_none() {break;},
            }
        }
        println!("Preview stopped; memory-only document discarded.");
        ExitCode::SUCCESS
    })
}
#[cfg(not(target_os = "linux"))]
fn main() -> std::process::ExitCode {
    eprintln!("The private local preview is currently Linux-only.");
    std::process::ExitCode::FAILURE
}
