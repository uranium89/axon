use super::*;
use std::sync::mpsc::{sync_channel, Receiver, SyncSender};

const URI: &str = "file:///demo.rs";
struct Server {
    input: Receiver<Vec<u8>>,
    output: SyncSender<io::Result<Value>>,
}
impl Server {
    fn sent(&self, method: &str) -> Value {
        let frame = self.input.try_recv().unwrap();
        let msg = wire::read(&mut frame.as_slice()).unwrap();
        assert_eq!(msg["method"], method);
        msg
    }
    fn reply(&self, id: u64, result: Value) {
        self.output
            .try_send(Ok(json!({"jsonrpc":"2.0","id":id,"result":result})))
            .unwrap();
    }
    fn publish(&self, version: Value, uri: &str) {
        self.output
            .try_send(Ok(
                json!({"jsonrpc":"2.0","method":"textDocument/publishDiagnostics",
            "params":{"uri":uri,"version":version,"diagnostics":[{"message":"problem","range":{
                "start":{"line":0,"character":0},"end":{"line":0,"character":1}}}]}}),
            ))
            .unwrap();
    }
}
fn pair() -> (Transport, Server) {
    let (tx, input) = sync_channel(8);
    let (output, rx) = sync_channel(8);
    (
        Transport {
            tx,
            rx,
            child: None,
        },
        Server { input, output },
    )
}
fn session() -> (Client, Server) {
    let (transport, server) = pair();
    server.reply(1,json!({"capabilities":{"textDocumentSync":{"openClose":true,"change":2,"save":{"includeText":true}},
        "definitionProvider":true,"completionProvider":{}}}));
    let mut client = Client::initialize(transport, Duration::from_secs(2), None).unwrap();
    server.sent("initialize");
    server.sent("initialized");
    client
        .open(URI.parse().unwrap(), "a🦀".into(), 100)
        .unwrap();
    assert_eq!(
        server.sent("textDocument/didOpen")["params"]["textDocument"]["version"],
        1
    );
    (client, server)
}

#[test]
fn lifecycle_and_stale_results() {
    let (mut client, server) = session();
    assert_eq!(client.encoding, Encoding::Utf16);
    server.publish(json!(1), URI);
    server.reply(2, json!([{"label":"abc"}]));
    assert!(client.completion(100, 5, || false).unwrap().is_some());
    assert_eq!(
        server.sent("textDocument/completion")["params"]["position"]["character"],
        3
    );
    assert_eq!(client.diagnostics(100).unwrap().len(), 1);
    assert!(client.diagnostics(101).is_none());
    client.change("界".into(), 103).unwrap();
    let update = server.sent("textDocument/didChange");
    assert_eq!(
        update["params"]["contentChanges"][0]["range"]["end"]["character"],
        3
    );
    assert_eq!(update["params"]["textDocument"]["version"], 2);
    assert!(client.change("old".into(), 100).is_err());
    assert!(client.definition(100, 0, || false).is_err());
    server.publish(json!(1), URI);
    server.publish(Value::Null, URI);
    server.publish(json!(2), "file:///other.rs");
    server.reply(2, json!({"unexpected":true}));
    server.reply(3, Value::Null);
    assert!(client.definition(103, 0, || false).unwrap().is_none());
    server.sent("textDocument/definition");
    assert!(client.diagnostics(103).is_none());
    client.saved(103).unwrap();
    assert_eq!(server.sent("textDocument/didSave")["params"]["text"], "界");
    server.reply(4, Value::Null);
    client.shutdown().unwrap();
    for method in ["textDocument/didClose", "shutdown", "exit"] {
        server.sent(method);
    }
}

#[test]
fn cancellation_timeout_and_disconnect() {
    let (mut client, server) = session();
    assert_eq!(
        client.definition(100, 0, || true).unwrap_err().kind(),
        io::ErrorKind::Interrupted
    );
    server.sent("textDocument/definition");
    assert_eq!(server.sent("$/cancelRequest")["params"]["id"], 2);
    client.timeout = Duration::ZERO;
    assert_eq!(
        client.definition(100, 0, || false).unwrap_err().kind(),
        io::ErrorKind::TimedOut
    );
    server.sent("textDocument/definition");
    assert_eq!(server.sent("$/cancelRequest")["params"]["id"], 3);
    client.timeout = Duration::from_secs(1);
    drop(server.output);
    assert_eq!(
        client.completion(100, 0, || false).unwrap_err().kind(),
        io::ErrorKind::BrokenPipe
    );
}

#[test]
fn bounded_writer_and_negotiation() {
    let (transport, server) = pair();
    server.reply(1, json!({"capabilities":{"positionEncoding":"utf-8"}}));
    let client = Client::initialize(transport, Duration::from_secs(1), None).unwrap();
    assert_eq!(client.encoding, Encoding::Utf8);
    for _ in 0..6 {
        client.notify("test", json!({})).unwrap();
    }
    assert_eq!(
        client.notify("test", json!({})).unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    let (transport, server) = pair();
    server.reply(1, json!({"capabilities":{"positionEncoding":"utf-7"}}));
    assert!(Client::initialize(transport, Duration::from_secs(1), None).is_err());
}

#[test]
fn pull_diagnostics_and_late_cancellation() {
    let (mut client, server) = session();
    client.capabilities["diagnosticProvider"] = json!({"identifier":"demo"});
    server.reply(2, json!({"kind":"full","items":[]}));
    client.pull_diagnostics(100, || false).unwrap();
    assert_eq!(
        server.sent("textDocument/diagnostic")["params"]["identifier"],
        "demo"
    );
    assert!(client.diagnostics(100).unwrap().is_empty());
    server.reply(3, json!([]));
    let mut calls = 0;
    assert_eq!(
        client
            .completion(100, 0, || {
                calls += 1;
                calls > 1
            })
            .unwrap_err()
            .kind(),
        io::ErrorKind::Interrupted
    );
    server.publish(json!(1), URI);
    client.poll().unwrap();
    assert_eq!(client.diagnostics(100).unwrap().len(), 1);
}

#[test]
fn deadline_crossed_during_response_validation() {
    let (mut client, server) = session();
    client.timeout = Duration::from_millis(10);
    server.reply(2, json!([]));
    let mut checks = 0;
    let result = client.completion(100, 0, || {
        checks += 1;
        if checks == 2 {
            // The queued reply was received. Simulate a scheduler pause before delivery.
            std::thread::sleep(Duration::from_millis(15));
        }
        false
    });
    assert_eq!(result.unwrap_err().kind(), io::ErrorKind::TimedOut);
}
