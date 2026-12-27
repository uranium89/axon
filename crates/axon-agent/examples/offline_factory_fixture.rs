//! Actual synthetic GitHub-hosted Linux factory gate. No real agent/provider.
#[cfg(target_os = "linux")]
fn main() -> Result<(), String> {
    use axon_agent::{
        supervisor::{FactoryError, Failure, OfflineFactory},
        State,
    };
    use std::{path::Path, time::Duration};
    if std::env::var("GITHUB_ACTIONS").as_deref() != Ok("true")
        || std::env::var("RUNNER_ENVIRONMENT").as_deref() != Ok("github-hosted")
        || std::env::var("RUNNER_OS").as_deref() != Ok("Linux")
    {
        return Err("disposable Linux CI only".into());
    }
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args.len() != 8
        || !Path::new(&args[1])
            .parent()
            .and_then(Path::file_name)
            .and_then(|s| s.to_str())
            .is_some_and(|s| s.starts_with("axon-isolation-"))
        || !matches!(args[3].as_str(), "normal" | "hang" | "reject")
    {
        return Err("invalid fixture arguments".into());
    }
    let mode = if args[3] == "hang" {
        "factory-hang"
    } else {
        "factory-normal"
    };
    let command = vec![
        mode.into(),
        args[4].clone(),
        args[5].clone(),
        args[6].clone(),
        args[7].clone(),
    ];
    let factory = OfflineFactory::new(
        Path::new(&args[0]),
        Path::new(&args[1]),
        &args[2],
        "/probe",
        &command,
    )
    .map_err(|e| format!("factory setup: {e:?}"))?;
    let result = factory.run(
        Duration::from_secs(if args[3] == "hang" { 8 } else { 15 }),
        |mut client| {
            client.initialize().map_err(|_| Failure::Worker)?;
            client.receive_one().map_err(|_| Failure::Worker)?;
            if client.client().state() != State::Initialized {
                return Err(Failure::Worker);
            }
            client.new_session("/tmp").map_err(|_| Failure::Worker)?;
            client.receive_one().map_err(|_| Failure::Worker)?;
            if client.client().state() != State::Ready {
                return Err(Failure::Worker);
            }
            Ok(())
        },
    );
    match (args[3].as_str(), result) {
        ("normal", Ok(())) => {
            println!("PASS: factory created verified offline sandbox; ACP handshake; clean removal")
        }
        ("hang", Err(FactoryError::Supervision(Failure::TimedOut))) => {
            println!("PASS: factory deadline removed sandbox and joined worker")
        }
        ("reject", Err(FactoryError::ImageRejected)) => {
            println!("PASS: factory refused inherited image env/volume before creation")
        }
        (_, other) => return Err(format!("unexpected factory outcome: {other:?}")),
    }
    Ok(())
}
#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("disposable Linux fixture only");
    std::process::exit(1);
}
