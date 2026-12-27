use axon_agent::*;
use serde_json::{json, Value};

struct Mock {
    client: Client,
}

impl Mock {
    fn new() -> Self {
        Self {
            client: Client::new(),
        }
    }

    fn request(&mut self, bytes: &[u8], method: &str, params: Value, result: Value) {
        let request: Value = serde_json::from_slice(bytes).unwrap();
        assert_eq!(request["jsonrpc"], "2.0");
        assert_eq!(request["method"], method);
        assert_eq!(request["params"], params);
        assert!(matches!(
            self.client.receive(&reply(&request["id"], result)),
            Ok(Receive::Updated)
        ));
    }

    fn initialized() -> Self {
        let mut mock = Self::new();
        let init = mock.client.initialize().unwrap();
        mock.request(
            &init,
            "initialize",
            json!({
                "protocolVersion":1,
                "clientCapabilities":{},
                "clientInfo":{"name":"axon","version":"0.0.0"}
            }),
            json!({
                "protocolVersion":1,
                "agentCapabilities":{"loadSession":true, "promptCapabilities":{"image":true}},
                "authMethods":[
                    {"id":"login","name":"Login"},
                    {"id":"terminal-login","name":"Terminal","type":"terminal","args":["bad"]},
                    {"id":"future","name":"Unknown","type":"future"}
                ]
            }),
        );
        assert_eq!(mock.client.state(), State::Initialized);
        assert_eq!(mock.client.agent_auth_methods(), ["login"]);
        assert!(mock.client.capabilities().load_session);
        assert!(mock.client.capabilities().image);
        assert!(!mock.client.capabilities().audio);
        mock
    }

    fn ready() -> Self {
        let mut mock = Self::initialized();
        let session = mock.client.new_session("/mock/workspace").unwrap();
        mock.request(
            &session,
            "session/new",
            json!({"cwd":"/mock/workspace","mcpServers":[]}),
            json!({"sessionId":"mock-session"}),
        );
        assert_eq!(mock.client.state(), State::Ready);
        mock
    }

    fn running() -> (Self, Value) {
        let mut mock = Self::ready();
        let bytes = mock.client.prompt("Review the fixture.").unwrap();
        let request: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(request["method"], "session/prompt");
        assert_eq!(
            request["params"],
            json!({"sessionId":"mock-session","prompt":[{"type":"text","text":"Review the fixture."}]})
        );
        assert_eq!(mock.client.state(), State::Running);
        (mock, request["id"].clone())
    }
}

fn wire(v: Value) -> Vec<u8> {
    serde_json::to_vec(&v).unwrap()
}

fn reply(id: &Value, result: Value) -> Vec<u8> {
    wire(json!({"jsonrpc":"2.0","id":id,"result":result}))
}

fn error(id: &Value, code: i32) -> Vec<u8> {
    wire(json!({
        "jsonrpc":"2.0","id":id,
        "error":{"code":code,"message":"DO NOT RETAIN","data":{"secret":"fixture"}}
    }))
}

fn update(session: &str, content: Value) -> Vec<u8> {
    wire(json!({"jsonrpc":"2.0","method":"session/update",
        "params":{"sessionId":session,"update":content}}))
}

fn chunk(session: &str, text: &str) -> Vec<u8> {
    update(
        session,
        json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":text}}),
    )
}

#[test]
fn lifecycle_stream_and_next_turn() {
    let (mut mock, id) = Mock::running();
    assert!(matches!(
        mock.client.receive(&chunk("mock-session", "界🦀")),
        Ok(Receive::Updated)
    ));
    assert!(matches!(
        mock.client.receive(&chunk("mock-session", "\r\nnext")),
        Ok(Receive::Updated)
    ));
    let thought = update(
        "mock-session",
        json!({"sessionUpdate":"agent_thought_chunk","content":{"type":"text","text":"internal"}}),
    );
    assert!(matches!(
        mock.client.receive(&thought),
        Ok(Receive::Ignored)
    ));
    assert_eq!(mock.client.output(), "界🦀\r\nnext");
    assert!(matches!(
        mock.client
            .receive(&reply(&id, json!({"stopReason":"end_turn"}))),
        Ok(Receive::Updated)
    ));
    assert_eq!(mock.client.end(), Some(End::Stopped(Stop::EndTurn)));
    assert_eq!(mock.client.state(), State::Ready);
    let next = mock.client.prompt("Next").unwrap();
    let next: Value = serde_json::from_slice(&next).unwrap();
    assert_ne!(next["id"], id);
    assert_eq!(mock.client.output(), "");
    assert!(mock.client.end().is_none());
    assert!(matches!(
        mock.client
            .receive(&reply(&id, json!({"stopReason":"cancelled"}))),
        Err(Fault::Uncorrelated)
    ));
    assert_eq!(mock.client.state(), State::Running);
}

#[test]
fn auth_required_explicit_method_only_and_no_auto_prompt() {
    let mut mock = Mock::initialized();
    let bytes = mock.client.new_session("/mock/workspace").unwrap();
    let request: Value = serde_json::from_slice(&bytes).unwrap();
    assert!(matches!(
        mock.client.receive(&error(&request["id"], -32000)),
        Ok(Receive::Updated)
    ));
    assert_eq!(mock.client.state(), State::AuthRequired);
    assert_eq!(mock.client.end(), Some(End::AuthRequired));
    assert_eq!(
        mock.client.authenticate("terminal-login"),
        Err(Fault::UnsupportedAuth)
    );
    assert_eq!(
        mock.client.authenticate("future"),
        Err(Fault::UnsupportedAuth)
    );
    let auth = mock.client.authenticate("login").unwrap();
    mock.request(
        &auth,
        "authenticate",
        json!({"methodId":"login"}),
        json!({}),
    );
    assert_eq!(mock.client.state(), State::Initialized);
    assert!(mock.client.pending_request_id().is_none());
    assert_eq!(mock.client.prompt("no session"), Err(Fault::State));
    let new = mock.client.new_session("/mock/workspace").unwrap();
    mock.request(
        &new,
        "session/new",
        json!({"cwd":"/mock/workspace","mcpServers":[]}),
        json!({"sessionId":"new-session"}),
    );
    let prompt = mock.client.prompt("new").unwrap();
    let request: Value = serde_json::from_slice(&prompt).unwrap();
    assert!(matches!(
        mock.client.receive(&error(&request["id"], -32000)),
        Ok(Receive::Updated)
    ));
    assert_eq!(mock.client.state(), State::AuthRequired);
    let auth = mock.client.authenticate("login").unwrap();
    mock.request(
        &auth,
        "authenticate",
        json!({"methodId":"login"}),
        json!({}),
    );
    assert_eq!(mock.client.state(), State::Ready);
    assert!(mock.client.pending_request_id().is_none());
}

#[test]
fn cancellation_does_not_confirm_until_original_response() {
    let (mut mock, id) = Mock::running();
    let bytes = mock.client.cancel().unwrap();
    let cancel: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(
        cancel,
        json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":"mock-session"}})
    );
    assert_eq!(mock.client.state(), State::Cancelling);
    assert_eq!(mock.client.cancel(), Err(Fault::State));
    assert_eq!(mock.client.prompt("no"), Err(Fault::State));
    assert!(matches!(
        mock.client.receive(&chunk("mock-session", "tail")),
        Ok(Receive::Updated)
    ));
    assert_eq!(mock.client.output(), "tail");
    assert!(matches!(
        mock.client
            .receive(&reply(&id, json!({"stopReason":"cancelled"}))),
        Ok(Receive::Updated)
    ));
    assert_eq!(mock.client.state(), State::Ready);
    assert_eq!(mock.client.end(), Some(End::Stopped(Stop::Cancelled)));
}

#[test]
fn callbacks_cancel_permissions_and_deny_execution_even_if_peer_offers_allow() {
    let (mut mock, _) = Mock::running();
    let request = |id: Value, method: &str, params: Value| {
        wire(json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))
    };
    let permission = json!({
        "sessionId":"mock-session",
        "toolCall":{"toolCallId":"a","title":"write"},
        "options":[{"optionId":"any","name":"Allow always","kind":"allow_always"}]
    });
    for method in [
        "session/request_permission",
        "fs/read_text_file",
        "fs/write_text_file",
        "terminal/create",
        "terminal/kill",
        "authenticate",
        "unknown",
    ] {
        let incoming = request(json!("peer-id"), method, permission.clone());
        let Ok(Receive::Respond(bytes)) = mock.client.receive(&incoming) else {
            panic!("missing denial");
        };
        let response: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(response["id"], "peer-id");
        if method == "session/request_permission" {
            assert_eq!(
                response["result"],
                json!({"outcome":{"outcome":"cancelled"}})
            );
        } else {
            assert_eq!(response["error"]["code"], -32601);
        }
    }
    let foreign = request(
        json!(99),
        "session/request_permission",
        json!({"sessionId":"different"}),
    );
    let Ok(Receive::Respond(bytes)) = mock.client.receive(&foreign) else {
        panic!("missing denial");
    };
    assert_eq!(
        serde_json::from_slice::<Value>(&bytes).unwrap()["error"]["code"],
        -32602
    );
    assert_eq!(mock.client.state(), State::Running);
    assert!(mock.client.output().is_empty());
}

#[test]
fn stale_id_wrong_session_and_unknown_notifications_are_inert() {
    let (mut mock, id) = Mock::running();
    assert!(matches!(
        mock.client.receive(&chunk("foreign", "must not show")),
        Err(Fault::UnknownSession)
    ));
    assert!(matches!(
        mock.client
            .receive(&reply(&json!(999), json!({"stopReason":"end_turn"}))),
        Err(Fault::Uncorrelated)
    ));
    assert!(matches!(
        mock.client.receive(&wire(
            json!({"jsonrpc":"2.0","method":"fs/write_text_file","params":{}})
        )),
        Ok(Receive::Ignored)
    ));
    assert_eq!(mock.client.output(), "");
    assert_eq!(mock.client.state(), State::Running);
    assert_eq!(
        mock.client.pending_request_id(),
        id.as_u64().map(|id| id as u32)
    );
}

#[test]
fn malformed_duplicate_and_oversized_messages_fail_closed() {
    let cases: Vec<Vec<u8>> = vec![
        br#"{"jsonrpc":"2.0","id":2,"result":{"stopReason":"end_turn"},"error":{"code":1,"message":"x"}}"#.to_vec(),
        br#"{"jsonrpc":"2.0","id":2,"id":3,"result":{}}"#.to_vec(),
        br#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"other","sessionId":"mock-session","update":{}}}"#.to_vec(),
        br#"{"jsonrpc":"2.0","method":"session/update","params":{"#.to_vec(),
        br#"{"jsonrpc":"1.0","id":2,"result":{}}"#.to_vec(),
        br#"{"jsonrpc":"2.0","id":null,"method":"session/request_permission","params":{}}"#.to_vec(),
        b"[]".to_vec(),
        vec![0xff],
    ];
    for bytes in cases {
        let (mut mock, _) = Mock::running();
        assert!(matches!(mock.client.receive(&bytes), Err(Fault::Malformed)));
        assert_eq!(mock.client.state(), State::Failed);
        assert_eq!(mock.client.end(), Some(End::Protocol(Fault::Malformed)));
        assert!(mock.client.session_id().is_none());
    }
    let (mut mock, _) = Mock::running();
    assert!(matches!(
        mock.client.receive(&vec![b' '; MAX_FRAME + 1]),
        Err(Fault::FrameLimit)
    ));
    assert_eq!(mock.client.state(), State::Failed);
}

#[test]
fn output_and_event_budgets_are_enforced_without_truncated_success() {
    let (mut mock, _) = Mock::running();
    let large = "a".repeat(MAX_OUTPUT);
    assert!(matches!(
        mock.client.receive(&chunk("mock-session", &large)),
        Ok(Receive::Updated)
    ));
    assert!(matches!(
        mock.client.receive(&chunk("mock-session", "extra")),
        Err(Fault::OutputLimit)
    ));
    assert_eq!(mock.client.output(), large);
    assert_eq!(mock.client.state(), State::Failed);
    let (mut mock, _) = Mock::running();
    let message = chunk("mock-session", "");
    for _ in 0..MAX_EVENTS {
        assert!(matches!(
            mock.client.receive(&message),
            Ok(Receive::Updated)
        ));
    }
    assert!(matches!(
        mock.client.receive(&message),
        Err(Fault::OutputLimit)
    ));
    assert_eq!(mock.client.end(), Some(End::Protocol(Fault::OutputLimit)));
}

#[test]
fn version_caps_bounds_and_invalid_requests() {
    for bad in [
        json!({"protocolVersion":2,"agentCapabilities":{}}),
        json!({"protocolVersion":1,"agentCapabilities":[]}),
        json!({"protocolVersion":1,"agentCapabilities":{"loadSession":"bad"}}),
        json!({"protocolVersion":1,"agentCapabilities":{},"authMethods":[{"id":"same"},{"id":"same"}]}),
    ] {
        let mut client = Client::new();
        assert_eq!(client.prompt("before init"), Err(Fault::State));
        client.initialize().unwrap();
        assert!(client.receive(&reply(&json!(0), bad)).is_err());
        assert_eq!(client.state(), State::Failed);
    }
    let mut mock = Mock::initialized();
    for cwd in ["relative", "/../outside", "/./fixture", "/\0bad"] {
        assert_eq!(mock.client.new_session(cwd), Err(Fault::InputLimit));
    }
    let mut mock = Mock::ready();
    assert_eq!(mock.client.prompt(""), Err(Fault::InputLimit));
    assert_eq!(
        mock.client.prompt(&"a".repeat(MAX_PROMPT + 1)),
        Err(Fault::InputLimit)
    );
    assert_eq!(mock.client.state(), State::Ready);
}

#[test]
fn disconnect_and_correlated_timeout_preserve_partial_output() {
    for timeout in [false, true] {
        let (mut mock, id) = Mock::running();
        assert!(matches!(
            mock.client.receive(&chunk("mock-session", "partial")),
            Ok(Receive::Updated)
        ));
        if timeout {
            assert_eq!(mock.client.timeout(0), Err(Fault::Uncorrelated));
            assert_eq!(mock.client.state(), State::Running);
            mock.client.timeout(id.as_u64().unwrap() as u32).unwrap();
            assert_eq!(mock.client.end(), Some(End::TimedOut));
        } else {
            mock.client.disconnect();
            assert_eq!(mock.client.end(), Some(End::Disconnected));
        }
        assert_eq!(mock.client.state(), State::Failed);
        assert_eq!(mock.client.output(), "partial");
        assert!(mock.client.session_id().is_none());
        assert_eq!(mock.client.prompt("no auto retry"), Err(Fault::State));
    }
}

#[test]
fn stop_reasons_and_rpc_errors_are_distinct() {
    for (reason, expected) in [
        ("end_turn", Stop::EndTurn),
        ("max_tokens", Stop::MaxTokens),
        ("max_turn_requests", Stop::MaxTurnRequests),
        ("refusal", Stop::Refusal),
        ("cancelled", Stop::Cancelled),
    ] {
        let (mut mock, id) = Mock::running();
        assert!(matches!(
            mock.client
                .receive(&reply(&id, json!({"stopReason":reason}))),
            Ok(Receive::Updated)
        ));
        assert_eq!(mock.client.end(), Some(End::Stopped(expected)));
    }
    let (mut mock, id) = Mock::running();
    assert!(matches!(
        mock.client.receive(&error(&id, -32603)),
        Ok(Receive::Updated)
    ));
    assert_eq!(mock.client.end(), Some(End::RemoteError(-32603)));
    assert_eq!(mock.client.output(), "");
    assert_eq!(mock.client.state(), State::Ready);
}

#[test]
fn permission_during_cancellation_cannot_grant_anything() {
    let (mut mock, id) = Mock::running();
    mock.client.cancel().unwrap();
    let permission = wire(json!({
        "jsonrpc":"2.0","id":"permission-2","method":"session/request_permission",
        "params":{"sessionId":"mock-session","options":[{"optionId":"x","kind":"allow_once","name":"Allow"}]}
    }));
    let Ok(Receive::Respond(bytes)) = mock.client.receive(&permission) else {
        panic!("missing cancellation");
    };
    let response: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(
        response["result"],
        json!({"outcome":{"outcome":"cancelled"}})
    );
    assert_eq!(mock.client.state(), State::Cancelling);
    assert!(matches!(
        mock.client
            .receive(&reply(&id, json!({"stopReason":"cancelled"}))),
        Ok(Receive::Updated)
    ));
}

#[test]
fn every_truncation_of_a_message_fails_without_publishing_partial_text() {
    let bytes = chunk("mock-session", "text 🦀");
    for cut in 0..bytes.len() {
        let (mut mock, _) = Mock::running();
        assert!(matches!(
            mock.client.receive(&bytes[..cut]),
            Err(Fault::Malformed)
        ));
        assert_eq!(mock.client.output(), "");
        assert_eq!(mock.client.state(), State::Failed);
    }
}
