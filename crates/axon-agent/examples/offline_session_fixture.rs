//! Actual synthetic GitHub-hosted Linux offline session worker fixture only.
#[cfg(target_os = "linux")]
fn main() -> Result<(), String> {
    use axon_agent::{
        context::{capture_entries, Selection},
        offline_session::{OfflineSession, SessionPhase},
        supervisor::{FactoryError, Failure, OfflineFactory},
        End, Stop,
    };
    use axon_core::{Document, DocumentId, HistoryLimits};
    use axon_platform::ContentHash;
    use std::{
        io::{BufRead, Read, Write},
        path::Path,
        thread,
        time::{Duration, Instant},
    };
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
        || !matches!(
            args[3].as_str(),
            "normal" | "stale" | "refuse" | "digest" | "auth" | "cancel"
        )
    {
        return Err("invalid fixture arguments".into());
    }
    let command = vec![
        format!("session-{}", args[3]),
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
    .map_err(|e| format!("factory: {e:?}"))?;
    let make_doc =
        |text: &str| Document::with_id(DocumentId(7), text.into(), HistoryLimits::default());
    let doc = make_doc("PRIVATE_PREFIX|界\r\n🦀|PRIVATE_SUFFIX");
    let entries = |doc: &Document| {
        capture_entries(&[Selection {
            document: doc,
            logical_path: "fixture.txt",
            range: 15..24,
        }])
        .unwrap()
    };
    let mut worker = OfflineSession::start(
        factory,
        "offline-preview".into(),
        1,
        1,
        "Explain selected".into(),
        entries(&doc),
        Duration::from_secs(25),
    )
    .map_err(|e| format!("start: {e:?}"))?;
    let deadline = Instant::now() + Duration::from_secs(22);
    if args[3] != "auth" {
        let view = loop {
            let view = worker.view().ok_or("view unavailable")?;
            if view.phase == SessionPhase::Reviewing {
                break view;
            }
            if view.phase == SessionPhase::Failed {
                return Err(format!("review failed: {:?}", view.error));
            }
            if Instant::now() >= deadline {
                return Err("review deadline".into());
            }
            thread::sleep(Duration::from_millis(10));
        };
        let review = view.review.ok_or("review missing")?;
        if !review.target.contains("offline-preview")
            || !review.target.contains("session synthetic")
            || review.prompt != "Explain selected"
            || review.context.len() != 1
            || !review.context[0].contains("bytes 15..24")
            || !review.context[0].contains("界\\r\\n🦀")
            || review.context[0].contains("PRIVATE_")
        {
            return Err("review mismatch".into());
        }
        match args[3].as_str() {
            "refuse" => {
                if !worker.refuse() {
                    return Err("refuse action".into());
                }
            }
            "stale" => {
                let changed = make_doc("PRIVATE_PREFIX|中\r\n🦀|PRIVATE_SUFFIX");
                if !worker.approve(review.digest, entries(&changed)) {
                    return Err("stale action".into());
                }
            }
            "digest" => {
                if worker.approve(ContentHash::compute(b"wrong"), entries(&doc)) {
                    return Err("wrong digest accepted".into());
                }
            }
            _ => {
                if !worker.approve(review.digest, entries(&doc)) {
                    return Err("approve action".into());
                }
            }
        }
        if args[3] == "cancel" {
            loop {
                let view = worker.view().ok_or("view unavailable")?;
                if view.phase == SessionPhase::Running && view.output == "partial" {
                    break;
                }
                if view.phase == SessionPhase::Failed || Instant::now() >= deadline {
                    return Err(format!("partial output failed: {:?}", view.error));
                }
                thread::sleep(Duration::from_millis(10));
            }
            println!("READY: approved prompt reached blocked worker");
            std::io::stdout().flush().map_err(|_| "marker flush")?;
            let mut line = String::new();
            std::io::stdin()
                .lock()
                .take(16)
                .read_line(&mut line)
                .map_err(|_| "cancel input")?;
            if line != "cancel\n" {
                return Err("cancel command missing".into());
            }
            worker.cancel();
        }
    }
    let result = loop {
        if let Some(result) = worker.try_finish() {
            break result;
        }
        if Instant::now() >= deadline {
            return Err("finish deadline".into());
        }
        thread::sleep(Duration::from_millis(10));
    };
    let view = worker.view().ok_or("final view")?;
    match (args[3].as_str(), result) {
        ("normal", Ok(done))
            if done.phase == SessionPhase::Ended
                && done.end == Some(End::Stopped(Stop::EndTurn))
                && done.released.as_ref().is_some_and(|b| {
                    b.entries().len() == 1 && b.entries()[0].content() == "界\r\n🦀"
                })
                && view.output == "chunk\\u{1b}界"
                && view.review.is_none() =>
        {
            println!("PASS: reviewed exact selected prompt; permission denied; escaped stream and end verified after cleanup");
        }
        ("stale" | "refuse" | "digest", Ok(done))
            if done.phase == SessionPhase::Refused
                && done.released.is_none()
                && view.review.is_none() =>
        {
            println!("PASS: explicit refusal or stale review emitted no prompt; clean removal");
        }
        ("auth", Ok(done))
            if done.phase == SessionPhase::AuthRequired
                && done.end == Some(End::AuthRequired)
                && done.released.is_none() =>
        {
            println!("PASS: auth required, no credentials or prompt; clean removal");
        }
        ("cancel", Err(FactoryError::Supervision(Failure::Cancelled)))
            if view.phase == SessionPhase::Cancelled && view.output == "partial" =>
        {
            println!("PASS: explicit hard cancellation joined worker and retained partial output");
        }
        (_, Err(error)) => return Err(format!("unexpected worker error: {error:?}")),
        (_, Ok(done)) => {
            return Err(format!(
                "unexpected worker finish: {:?}, end {:?}",
                done.phase, done.end
            ))
        }
    }
    Ok(())
}
#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("disposable Linux fixture only");
    std::process::exit(1);
}
