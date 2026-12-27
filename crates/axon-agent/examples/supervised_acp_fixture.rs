//! Disposable GitHub-hosted Linux fixture only. No arbitrary images, provider
//! calls, credentials, downloads or real workspace. The Python factory has
//! already enforced and inspected the sandbox's full policy.
#[cfg(target_os = "linux")]
fn main() -> Result<(), String> {
    use axon_agent::supervisor::{DockerLease, Failure};
    use axon_agent::State;
    use std::path::Path;
    use std::time::Duration;

    if std::env::var("GITHUB_ACTIONS").as_deref() != Ok("true")
        || std::env::var("RUNNER_ENVIRONMENT").as_deref() != Ok("github-hosted")
        || std::env::var("RUNNER_OS").as_deref() != Ok("Linux")
    {
        return Err("disposable Linux CI only".into());
    }
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args.len() != 5
        || !Path::new(&args[1])
            .parent()
            .and_then(Path::file_name)
            .and_then(|s| s.to_str())
            .is_some_and(|s| s.starts_with("axon-isolation-"))
        || !matches!(args[4].as_str(), "normal" | "hang")
    {
        return Err("invalid fixture arguments".into());
    }
    let lease =
        DockerLease::from_inspected(Path::new(&args[0]), Path::new(&args[1]), &args[2], &args[3])
            .map_err(|e| format!("lease: {e:?}"))?;
    let hang = args[4] == "hang";
    let result = lease.run(
        Duration::from_secs(if hang { 8 } else { 15 }),
        |mut client| {
            client.initialize().map_err(|_| Failure::Worker)?;
            client.receive_one().map_err(|_| Failure::Worker)?;
            if client.client().state() != State::Initialized {
                return Err(Failure::Worker);
            }
            client
                .new_session("/workspace")
                .map_err(|_| Failure::Worker)?;
            client.receive_one().map_err(|_| Failure::Worker)?;
            if client.client().state() != State::Ready {
                return Err(Failure::Worker);
            }
            Ok(())
        },
    );
    if hang && result == Err(Failure::TimedOut) {
        println!("PASS: independent ACP deadline; lease removed, attach reaped, worker joined");
    } else if !hang && result == Ok(()) {
        println!("PASS: ACP handshake; EOF drain and both exits verified");
    } else {
        return Err(format!("unexpected supervisor outcome: {result:?}"));
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("disposable Linux fixture only");
    std::process::exit(1);
}
