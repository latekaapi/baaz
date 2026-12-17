//! The scripted ACP agent launches the real stdio bridge passed in session/new.
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::time::Duration;

use provider::{Ack, Capability, CapabilityState, Command, ConnectInfo, McpServer, Provider, ProviderEvent, SubmissionPart};
use provider_acp::AcpAdapter;
use serde_json::{Value, json};

#[test]
fn acp_agent_calls_the_stdio_bridge_with_its_session_token() {
    let (request_id, scratch, request) = relay_one_call("bridge-call", json!({"tabs": []}));
    assert_eq!(request["tool"], "terminal_list");
    assert_eq!(request["session"], request_id);
    assert_eq!(request["token"], provider::bridge_token::token_for(&request_id));
    std::fs::remove_dir_all(scratch).unwrap();
}

/// An ACP agent sees every desktop tool in the session's bridge and its
/// call reaches Baaz's socket like any other.
#[test]
fn acp_agent_lists_and_calls_the_desktop_tools() {
    let (request_id, scratch, request) = relay_one_call("bridge-desktop", json!([]));
    assert_eq!(request["tool"], "desktop_apps");
    assert_eq!(request["session"], request_id);
    let listed: Vec<String> = serde_json::from_str(&std::fs::read_to_string(scratch.join("tools.json")).unwrap()).unwrap();
    for name in mcp_bridge::names::DESKTOP_TOOL_NAMES {
        assert!(listed.iter().any(|tool| tool == name), "{name} missing from {listed:?}");
    }
    std::fs::remove_dir_all(scratch).unwrap();
}

/// Runs one scripted ACP turn in `mode` against a stand-in relay socket that
/// answers the bridge's one call with `result`: the session's request id,
/// its scratch folder (its workspace), and the request the relay received.
fn relay_one_call(mode: &str, result: Value) -> (String, PathBuf, Value) {
    let request_id = provider::new_request_id();
    let scratch = PathBuf::from(format!("/tmp/baaz-mcp-{request_id}"));
    std::fs::create_dir(&scratch).unwrap();
    let socket = scratch.join("relay");
    let listener = UnixListener::bind(&socket).unwrap();
    listener.set_nonblocking(true).unwrap();
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let agent = root.join("crates/provider-acp/tests/fixtures/acp_agent.py");
    let plan = format!("{}#{mode}", root.join("fixtures/acp/answer.jsonl").display());
    let args = [
        "python3".into(), agent.to_string_lossy().into_owned(),
        "--state".into(), scratch.to_string_lossy().into_owned(), "--plan".into(), plan,
    ];
    let adapter = AcpAdapter::new("/usr/bin/env", &args);
    adapter.set_terminal_relay(McpServer { command: env!("CARGO_BIN_EXE_mcp-bridge").into(), socket });
    let mut provider = Provider::new(adapter);
    provider.connect(&ConnectInfo::new("baaz", "0.0.0-test")).unwrap();
    let ack = provider.send(Command::OpenSession {
        request_id: request_id.clone(), workspace: Some(scratch.to_string_lossy().into_owned()),
        model: None, model_provider: None, mode: None, env: Vec::new(),
    }).unwrap();
    let Ack::Session { session_id, .. } = ack else { panic!("expected a session, got {ack:?}") };
    assert_eq!(provider.capabilities().state(Capability::ClientTools), &CapabilityState::Native);
    let events = provider.events();
    provider.send(Command::SubmitInput {
        request_id: provider::new_request_id(), session_id,
        parts: vec![SubmissionPart::Text("Use one of Baaz's tools.".into())], display_text: None, effort: None,
    }).unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let mut stream = loop {
        match listener.accept() {
            Ok((stream, _)) => break stream,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock && std::time::Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(error) => panic!("the bridge did not call the relay: {error}"),
        }
    };
    stream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    let mut line = String::new();
    BufReader::new(&stream).read_line(&mut line).unwrap();
    let request: Value = serde_json::from_str(&line).unwrap();
    writeln!(stream, "{}", json!({"id": request["id"], "ok": true, "result": result})).unwrap();
    loop {
        match events.recv_deadline(deadline).expect("the scripted turn finishes once it receives the tool result") {
            ProviderEvent::TurnSettled { outcome, .. } => {
                assert_eq!(outcome, provider::facts::TurnOutcome::Completed);
                break;
            }
            ProviderEvent::ConnectionLost { reason } => panic!("{reason}"),
            _ => {}
        }
    }
    provider.shutdown();
    (request_id, scratch, request)
}
