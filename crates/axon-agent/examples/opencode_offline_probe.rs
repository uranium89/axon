//! Test-only host-side ACP handshake with an already-created offline Docker
//! fixture. No model prompt, authentication, credentials or agent selection.
#[cfg(target_os = "linux")]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use axon_agent::stdio::{Event, StdioClient};
    use axon_agent::State;
    use std::path::Path;
    use std::process::{Command, Stdio};

    if std::env::var("RUNNER_ENVIRONMENT").as_deref() != Ok("github-hosted")
        || std::env::var("GITHUB_ACTIONS").as_deref() != Ok("true")
    {
        return Err("disposable GitHub Linux CI only".into());
    }
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args.len() != 3
        || !matches!(
            args[0].as_str(),
            "/usr/bin/docker" | "/usr/local/bin/docker"
        )
        || !Path::new(&args[1])
            .parent()
            .and_then(Path::file_name)
            .and_then(|part| part.to_str())
            .is_some_and(|part| part.starts_with("axon-opencode-offline-"))
        || Path::new(&args[1])
            .file_name()
            .and_then(|part| part.to_str())
            != Some("docker-config")
        || args[2].len() != 64
        || !args[2]
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err("invalid trusted fixture arguments".into());
    }

    let mut child = Command::new(&args[0])
        .args([
            "--config",
            &args[1],
            "--host",
            "unix:///var/run/docker.sock",
            "container",
            "start",
            "--attach",
            "--interactive",
            &args[2],
        ])
        .env_clear()
        .env("PATH", "/usr/local/bin:/usr/bin:/bin")
        .env("HOME", &args[1])
        .env("LANG", "C")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;

    // The Python host supervisor independently bounds the wall clock and
    // terminates the exact fixture container on any failure. This adapter
    // never logs raw peer text, auth descriptors, stderr or credentials.
    let mut stdout = child.stdout.take().ok_or("missing fixture stdout")?;
    let stdin = child.stdin.take().ok_or("missing fixture stdin")?;
    // Borrow output instead of giving the adapter sole ownership: close its
    // stdin to signal the agent, but retain the reader for a bounded drain
    // while Docker relays final output/exit. No peer bytes are logged.
    let mut connection = StdioClient::new(&mut stdout, stdin);
    let result = (|| -> Result<(), String> {
        connection
            .initialize()
            .map_err(|e| format!("initialize send: {e:?}"))?;
        for _ in 0..64 {
            if connection.client().state() != State::Initializing {
                break;
            }
            if connection
                .receive_one()
                .map_err(|e| format!("initialize receive: {e:?}"))?
                == Event::Disconnected
            {
                return Err("initialize disconnected".into());
            }
        }
        if connection.client().state() != State::Initialized {
            return Err(format!(
                "initialize failed: {:?}, {:?}",
                connection.client().state(),
                connection.client().end()
            ));
        }
        println!("PASS: Axon StdioClient negotiated ACP v1 with OpenCode");
        connection
            .new_session("/workspace")
            .map_err(|e| format!("session/new send: {e:?}"))?;
        for _ in 0..64 {
            if connection.client().state() != State::CreatingSession {
                break;
            }
            if connection
                .receive_one()
                .map_err(|e| format!("session/new receive: {e:?}"))?
                == Event::Disconnected
            {
                return Err("session/new disconnected".into());
            }
        }
        match connection.client().state() {
            State::Ready => println!("PASS: session/new returned an opaque session ID offline"),
            State::AuthRequired => {
                println!(
                    "LIMIT: session/new explicitly requires authentication; no login attempted"
                )
            }
            state => {
                return Err(format!(
                    "session/new failed: {state:?}, {:?}",
                    connection.client().end()
                ));
            }
        }
        Ok(())
    })();
    connection.close();
    drop(connection);
    if let Err(error) = result {
        // Kill only the attached Docker CLI; outer supervisor kills the
        // exact fixture container and confirms it is stopped.
        let _ = child.kill();
        let _ = child.wait();
        return Err(error.into());
    }
    if let Err(error) = drain_tail(&mut stdout) {
        let _ = child.kill();
        let _ = child.wait();
        return Err(format!("bounded shutdown drain failed: {error}").into());
    }
    let status = child.wait()?;
    if !status.success() {
        return Err(format!(
            "OpenCode attachment exited nonzero after EOF: {:?}",
            status.code()
        )
        .into());
    }
    println!("PASS: ACP stdin closure, bounded stdout drain and clean attachment exit");
    Ok(())
}

#[cfg(target_os = "linux")]
fn drain_tail(reader: &mut impl std::io::Read) -> std::io::Result<usize> {
    let mut chunk = [0_u8; 8192];
    let mut total = 0_usize;
    // A separate small shutdown budget, no accumulation, no peer output.
    loop {
        let remaining = axon_agent::MAX_FRAME.saturating_sub(total);
        let limit = chunk.len().min(remaining.saturating_add(1));
        match reader.read(&mut chunk[..limit]) {
            Ok(0) => return Ok(total),
            Ok(n) if n <= remaining => total += n,
            Ok(_) => return Err(std::io::Error::other("shutdown output limit exceeded")),
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::drain_tail;
    use std::io::{repeat, Cursor};

    #[test]
    fn drains_without_retaining_and_rejects_excess() {
        assert_eq!(drain_tail(&mut Cursor::new(b"")).unwrap(), 0);
        assert_eq!(drain_tail(&mut Cursor::new(b"last output")).unwrap(), 11);
        assert!(drain_tail(&mut repeat(b'x')).is_err());
    }
}

#[cfg(not(target_os = "linux"))]
fn main() {
    // Keep cross-target build/clippy valid; the executable is not usable here.
    eprintln!("offline fixture requires disposable GitHub-hosted Linux CI");
    std::process::exit(1);
}
