#![cfg(target_os = "linux")]
use axon_lsp::Client;
use lsp_types::CompletionResponse;
use std::{
    fs,
    path::PathBuf,
    process::{Command, Stdio},
    time::Duration,
};

#[test]
#[ignore = "explicit trusted Rust 1.101.0 toolchain directory required"]
fn isolated_analyzer() {
    let bin = PathBuf::from(std::env::var_os("AXON_TRUSTED_RUST_BIN").unwrap());
    assert!(bin.is_absolute());
    let dir = PathBuf::from(format!("/tmp/axon-smoke-{}", std::process::id()));
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
    let file = dir.join("main.rs");
    let text = "fn apple() -> i32 { 1 }\nfn main() { let _ = apple(); app }\n";
    fs::write(&file, text).unwrap();
    let project = dir.join("rust-project.json");
    fs::write(
        &project,
        r#"{"crates":[{"is_workspace_member":true,"root_module":"main.rs","edition":"2021","deps":[],"cfg":[]}]} "#,
    )
    .unwrap();
    let child = Command::new(bin.join("rust-analyzer"))
        .env_clear()
        .env("HOME", &dir)
        .env("PATH", &bin)
        .env("CARGO_NET_OFFLINE", "true")
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut client = Client::attach(
        child,
        Duration::from_secs(8),
        format!("file://{}", dir.display()).parse().unwrap(),
    )
    .unwrap();
    client
        .open(
            format!("file://{}", file.display()).parse().unwrap(),
            text.into(),
            10,
        )
        .unwrap();
    let mut found = false;
    let mut complete = false;
    let start = std::time::Instant::now();
    while start.elapsed() < Duration::from_secs(10) {
        let result = client.definition(10, text.rfind("apple").unwrap() + 1, || false);
        if let Ok(Some(value)) = result {
            let data = serde_json::to_value(value).unwrap();
            found = data.to_string().contains("main.rs") && data.to_string().contains("\"line\":0");
        }
        if let Ok(Some(value)) = client.completion(10, text.rfind("app").unwrap() + 3, || false) {
            let items = match value {
                CompletionResponse::Array(a) => a,
                CompletionResponse::List(list) => list.items,
            };
            complete = items.iter().any(|item| item.label.starts_with("apple"));
        }
        if found && complete {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    client.change("fn main() { let x = \n".into(), 11).unwrap();
    let start = std::time::Instant::now();
    while start.elapsed() < Duration::from_secs(4) {
        client.poll().unwrap();
        client.pull_diagnostics(11, || false).unwrap();
        if client.diagnostics(11).is_some_and(|v| !v.is_empty()) {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        client.diagnostics(11).is_some(),
        "missing full diagnostic report"
    );
    let count = client.diagnostics(11).map_or(0, |v| v.len());
    eprintln!("definition={found} completion={complete} diagnostics={count}");
    client.change("fn main() {}\n".into(), 12).unwrap();
    assert!(client.diagnostics(11).is_none());
    client.shutdown().unwrap();
    fs::remove_file(file).unwrap();
    fs::remove_file(project).unwrap();
    fs::remove_dir(&dir).unwrap();
    assert!(found && complete);
}
