//! Deterministic fake-server integration regressions for `LspController` (#11).

#![cfg(unix)]

use axon_core::{Command, HistoryLimits, Selection};
use axon_platform::memory::MemoryFileSystem;
use axon_tui::{DocumentSession, LspConfig, LspController, LspStatus};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

fn temp_workspace(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("axon_lsp_fake_{tag}_{nanos}"));
    fs::create_dir_all(&dir).expect("mkdir");
    dir
}

fn write_executable(path: &PathBuf, script: &str) {
    fs::write(path, script).expect("write script");
    let mut perms = fs::metadata(path).expect("meta").permissions();
    perms.set_mode(0o755);
    fs::set_permissions(path, perms).expect("chmod");
}

#[test]
fn hung_server_stop_and_restart_never_block_event_thread() {
    let ws = temp_workspace("hung");
    let root = ws.join("workspace");
    fs::create_dir(&root).unwrap();
    let doc_path = root.join("main.rs");
    fs::write(&doc_path, "fn main() {}\n").expect("write doc");
    let fake_bin = ws.join("hung_lsp.sh");
    write_executable(&fake_bin, "#!/bin/sh\nexec sleep 30\n");

    let mut fs_mem = MemoryFileSystem::new();
    let doc_str = doc_path.to_string_lossy().to_string();
    fs_mem.seed_file(&doc_str, b"fn main() {}\n".to_vec());
    let mut session = DocumentSession::open_from_fs(
        &fs_mem,
        &doc_str,
        None,
        HistoryLimits::default(),
        80,
        24,
        false,
    )
    .expect("open");

    let cfg = LspConfig::validated(fake_bin, root, Duration::from_secs(10)).expect("cfg");
    let mut lsp = LspController::new(Some(cfg));

    let t0 = Instant::now();
    lsp.start(&mut session);
    assert!(matches!(lsp.status, LspStatus::Starting));
    thread::sleep(Duration::from_millis(80));
    lsp.restart(&mut session);
    lsp.poll(&mut session);
    assert!(matches!(lsp.status, LspStatus::Starting));
    thread::sleep(Duration::from_millis(80));
    lsp.stop();
    assert_eq!(lsp.status, LspStatus::Off);
    assert!(
        t0.elapsed() < Duration::from_secs(2),
        "event thread blocked too long: {:?}",
        t0.elapsed()
    );

    drop(lsp);
    let _ = fs::remove_dir_all(&ws);
}

#[test]
fn fake_server_burst_sync_definition_and_external_uri_rejection() {
    let ws = temp_workspace("proto");
    let root = ws.join("workspace");
    fs::create_dir(&root).unwrap();
    let doc_path = root.join("main.rs");
    let initial = "fn alpha() {}\nfn main() { alpha(); }\n";
    fs::write(&doc_path, initial).expect("write doc");
    let fake_bin = ws.join("fake_lsp.py");
    write_executable(
        &fake_bin,
        r#"#!/usr/bin/env python3
import json, sys

def read_msg():
    length = None
    while True:
        line = sys.stdin.buffer.readline()
        if not line:
            return None
        if line in (b"\r\n", b"\n"):
            break
        if line.lower().startswith(b"content-length:"):
            length = int(line.split(b":", 1)[1].strip())
    if length is None:
        return None
    return json.loads(sys.stdin.buffer.read(length).decode("utf-8"))

def send_msg(obj):
    body = json.dumps(obj).encode("utf-8")
    sys.stdout.buffer.write(f"Content-Length: {len(body)}\r\n\r\n".encode("ascii") + body)
    sys.stdout.buffer.flush()

doc_uri = None
while True:
    msg = read_msg()
    if msg is None:
        break
    method = msg.get("method")
    mid = msg.get("id")
    if method == "initialize":
        send_msg({
            "jsonrpc": "2.0",
            "id": mid,
            "result": {
                "capabilities": {
                    "positionEncoding": "utf-8",
                    "textDocumentSync": {"openClose": True, "change": 1},
                    "definitionProvider": True,
                    "completionProvider": {},
                    "diagnosticProvider": {"interFileDependencies": False, "workspaceDiagnostics": False},
                }
            },
        })
    elif method == "textDocument/didOpen":
        doc_uri = msg["params"]["textDocument"]["uri"]
    elif method == "textDocument/diagnostic":
        send_msg({"jsonrpc": "2.0", "id": mid, "result": {"kind": "full", "items": []}})
    elif method == "textDocument/definition":
        # Return an external URI to verify client rejects it safely.
        send_msg({
            "jsonrpc": "2.0",
            "id": mid,
            "result": {
                "uri": "file:///etc/passwd",
                "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 1}},
            },
        })
    elif method == "shutdown":
        send_msg({"jsonrpc": "2.0", "id": mid, "result": None})
    elif method == "exit":
        break
"#,
    );

    let mut fs_mem = MemoryFileSystem::new();
    let doc_str = doc_path.to_string_lossy().to_string();
    fs_mem.seed_file(&doc_str, initial.as_bytes().to_vec());
    let mut session = DocumentSession::open_from_fs(
        &fs_mem,
        &doc_str,
        None,
        HistoryLimits::default(),
        80,
        24,
        false,
    )
    .expect("open");

    let cfg = LspConfig::validated(fake_bin, root, Duration::from_secs(5)).expect("cfg");
    let mut lsp = LspController::new(Some(cfg));
    lsp.start(&mut session);

    let deadline = Instant::now() + Duration::from_secs(5);
    while lsp.current_pid().is_none() && Instant::now() < deadline {
        lsp.poll(&mut session);
        thread::sleep(Duration::from_millis(15));
    }
    assert!(
        lsp.current_pid().is_some(),
        "fake server never became ready"
    );

    // Place caret on `alpha` call and request definition; external URI MUST be rejected.
    let call_pos = initial.rfind("alpha").expect("call");
    session
        .editor
        .dispatch(
            session.view,
            Command::SetSelection(Selection::new(call_pos, call_pos)),
        )
        .expect("move");
    lsp.request_definition(&mut session);
    let def_deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < def_deadline {
        lsp.poll(&mut session);
        if session
            .status_message
            .as_deref()
            .is_some_and(|m| m.contains("no same-file definition"))
        {
            break;
        }
        thread::sleep(Duration::from_millis(15));
    }
    assert!(session
        .status_message
        .as_deref()
        .unwrap_or("")
        .contains("no same-file definition"));
    let caret_after = session
        .editor
        .view(session.view)
        .unwrap()
        .selections
        .primary()
        .head;
    assert_eq!(caret_after, call_pos, "caret must not move on external URI");

    lsp.stop();
    drop(lsp);
    let _ = fs::remove_dir_all(&ws);
}

#[test]
fn did_save_barrier_exact_shadow_only_after_success_and_negotiated() {
    use axon_tui::EditorAction;
    for supports_save in [true, false] {
        let ws = temp_workspace("save");
        let root = ws.join("workspace");
        fs::create_dir(&root).unwrap();
        let path = root.join("main.rs");
        let initial = "fn main() {}\r\n";
        fs::write(&path, initial).unwrap();
        let log = root.join("wire.jsonl");
        let peer = ws.join("save_peer.py");
        let script=r#"#!/usr/bin/env python3
import json,sys
def read():
    n=None
    while True:
        line=sys.stdin.buffer.readline()
        if not line:return None
        if line in (b'\r\n',b'\n'):break
        if line.lower().startswith(b'content-length:'):n=int(line.split(b':',1)[1])
    return json.loads(sys.stdin.buffer.read(n)) if n is not None else None
def send(obj):
    b=json.dumps(obj).encode()
    sys.stdout.buffer.write(('Content-Length: %d\r\n\r\n'%len(b)).encode()+b)
    sys.stdout.buffer.flush()
while True:
    msg=read()
    if msg is None:break
    m=msg.get('method')
    mid=msg.get('id')
    if m=='initialize':
        sync={'openClose':True,'change':1}
        if SUPPORTS_SAVE:sync['save']={'includeText':True}
        send({'jsonrpc':'2.0','id':mid,'result':{'capabilities':{'positionEncoding':'utf-8','textDocumentSync':sync}}})
    elif m in ('textDocument/didOpen','textDocument/didChange','textDocument/didSave'):
        with open('wire.jsonl','a',encoding='utf-8') as f:
            f.write(json.dumps(msg,ensure_ascii=False)+'\n')
            f.flush()
    elif m=='shutdown':
        send({'jsonrpc':'2.0','id':mid,'result':None})
    elif m=='exit':break
"#.replace("SUPPORTS_SAVE",if supports_save{"True"}else{"False"});
        write_executable(&peer, &script);
        let doc_str = path.to_str().unwrap().to_owned();
        let mut mem = MemoryFileSystem::new();
        mem.seed_file(&doc_str, initial.as_bytes().to_vec());
        let mut session = DocumentSession::open_from_fs(
            &mem,
            &doc_str,
            None,
            HistoryLimits::default(),
            80,
            24,
            false,
        )
        .unwrap();
        let config = LspConfig::validated(peer, root, Duration::from_secs(3)).unwrap();
        let mut lsp = LspController::new(Some(config));
        lsp.start(&mut session);
        let deadline = Instant::now() + Duration::from_secs(3);
        while !matches!(lsp.status, LspStatus::Ready { .. }) {
            lsp.poll(&mut session);
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(10));
        }
        let read_events = || -> Vec<serde_json::Value> {
            fs::read_to_string(&log)
                .unwrap_or_default()
                .lines()
                .filter_map(|line| serde_json::from_str(line).ok())
                .collect()
        };
        // The initial clean buffer does not synthesize a save.
        assert_eq!(
            read_events()
                .iter()
                .filter(|m| m["method"] == "textDocument/didSave")
                .count(),
            0
        );
        session
            .editor
            .dispatch(session.view, Command::Insert("界".into()))
            .unwrap();
        lsp.sync_if_changed(&session);
        session.apply_action(EditorAction::Save, &mut mem);
        assert!(!session.is_dirty());
        lsp.sync_if_changed(&session);
        // New edits immediately after the first save may not cross its barrier.
        session
            .editor
            .dispatch(session.view, Command::Insert("🦀".into()))
            .unwrap();
        lsp.sync_if_changed(&session);
        session.apply_action(EditorAction::Save, &mut mem);
        assert!(!session.is_dirty());
        lsp.sync_if_changed(&session);
        // Same-revision explicit save is still a real successful save.
        session.apply_action(EditorAction::Save, &mut mem);
        lsp.sync_if_changed(&session);
        // External change + dirty edit: disk conflict, no didSave.
        mem.seed_file(&doc_str, b"external\n".to_vec());
        session
            .editor
            .dispatch(session.view, Command::Insert("Z".into()))
            .unwrap();
        assert!(session.save(&mut mem).is_err());
        lsp.sync_if_changed(&session);
        let deadline = Instant::now() + Duration::from_secs(4);
        let events = loop {
            lsp.poll(&mut session);
            lsp.sync_if_changed(&session);
            let events = read_events();
            if events.iter().any(|m| {
                m["method"] == "textDocument/didChange"
                    && m["params"]["contentChanges"][0]["text"] == "界🦀Zfn main() {}\n"
            }) {
                break events;
            }
            assert!(Instant::now() < deadline, "wire events: {events:?}");
            thread::sleep(Duration::from_millis(10));
        };
        let saves: Vec<_> = events
            .iter()
            .filter(|m| m["method"] == "textDocument/didSave")
            .collect();
        if supports_save {
            assert_eq!(saves.len(), 3, "{events:?}");
            assert_eq!(saves[0]["params"]["text"], "界fn main() {}\n");
            assert_eq!(saves[1]["params"]["text"], "界🦀fn main() {}\n");
            assert_eq!(saves[2]["params"]["text"], "界🦀fn main() {}\n");
            let first = events
                .iter()
                .position(|m| m["method"] == "textDocument/didSave")
                .unwrap();
            let later = events
                .iter()
                .position(|m| {
                    m["method"] == "textDocument/didChange"
                        && m["params"]["contentChanges"][0]["text"] == "界🦀fn main() {}\n"
                })
                .unwrap();
            assert!(first < later, "save ordering barrier");
            for save in saves {
                assert_eq!(
                    save["params"]["textDocument"]["uri"],
                    events[0]["params"]["textDocument"]["uri"]
                );
            }
        } else {
            assert!(
                saves.is_empty(),
                "unsupported capability never receives save"
            );
        }
        // An edit crossing the raw 1 MiB fence stops the worker before
        // constructing or sending a large shadow.
        session
            .editor
            .dispatch(session.view, Command::Insert("x".repeat(1024 * 1024 + 1)))
            .unwrap();
        lsp.sync_if_changed(&session);
        assert!(matches!(lsp.status, LspStatus::Disconnected(_)));
        assert!(lsp.current_pid().is_none());
        lsp.stop();
        drop(lsp);
        let _ = fs::remove_dir_all(&ws);
    }
}
