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
    let stdout = child.stdout.take().ok_or("missing fixture stdout")?;
    let stdin = child.stdin.take().ok_or("missing fixture stdin")?;
    let mut connection = StdioClient::new(stdout, stdin);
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
    if let Err(error) = result {
        // Kill only the attached Docker CLI; outer supervisor kills the
        // exact fixture container and confirms it is stopped.
        let _ = child.kill();
        let _ = child.wait();
        return Err(error.into());
    }
    if !child.wait()?.success() {
        return Err("OpenCode attachment did not exit cleanly after EOF".into());
    }
    println!("PASS: ACP stdin closure returned a clean exit");
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn main() {
    // Keep cross-target build/clippy valid; the executable is not usable here.
    eprintln!("offline fixture requires disposable GitHub-hosted Linux CI");
    std::process::exit(1);
}
