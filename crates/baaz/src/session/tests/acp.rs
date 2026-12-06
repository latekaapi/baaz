use gpui::AppContext as _;
use provider::{Ack, Capability, Command, Provider, ProviderFactory as _};

use super::SessionRuntime;

const SCRIPT: &str = r#"
import json
import os
import sys

assert sys.argv[1] == "keep this argument together"
supports_load = os.environ["STAND_IN_LOAD"] == "yes"
for line in sys.stdin:
    request = json.loads(line)
    method = request["method"]
    if method == "initialize":
        result = {"protocolVersion": 1, "agentCapabilities": {
            "loadSession": supports_load, "promptCapabilities": {"image": supports_load}}}
    elif method == "session/new":
        result = {"sessionId": "same/wire/id"}
    elif method == "session/load":
        assert supports_load and request["params"]["sessionId"] == "same/wire/id"
        result = {}
    else:
        raise AssertionError(method)
    print(json.dumps({"jsonrpc": "2.0", "id": request["id"], "result": result}), flush=True)
"#;

fn connect(id: &str, supports_load: bool) -> Provider {
    let mut spawn = provider::SessionSpawn::new(crate::conn::connect_info(), std::env::temp_dir());
    spawn.program = Some("/usr/bin/env".into());
    spawn.configured_agent = Some(provider::registry::ConfiguredAgent {
        id: id.into(),
        command: "stand-in".into(),
        state: Default::default(),
        args: ["python3", "-c", SCRIPT, "keep this argument together"].map(str::to_owned).into(),
        env: vec![("STAND_IN_LOAD".into(), if supports_load { "yes" } else { "no" }.into())],
    });
    provider_acp::registry::AcpFactory.open(&spawn).expect("stand-in connects")
}

fn open(id: &str, supports_load: bool) -> (Provider, String) {
    let provider = connect(id, supports_load);
    let ack = provider.send(Command::OpenSession {
        request_id: provider::new_request_id(),
        workspace: Some("/tmp".into()),
        model: None,
        model_provider: None,
        mode: None,
        env: Vec::new(),
    }).expect("stand-in opens");
    let Ack::Session { session_id, .. } = ack else { panic!("expected session, got {ack:?}") };
    (provider, session_id)
}

fn resume(session_id: &str) -> Command {
    Command::ResumeSession {
        session_id: session_id.into(),
        workspace: Some("/tmp".into()),
        mode: None,
        env: Vec::new(),
        request_id: provider::new_request_id(),
        fork: None,
        cursor: None,
        metadata_only: false,
    }
}

#[gpui::test]
fn lane_controls_were_shared_by_two_acp_agents_with_different_handshakes(cx: &mut gpui::TestAppContext) {
    let (loading, loading_id) = open("11111111-1111-4111-8111-111111111111", true);
    let (fresh_only, fresh_id) = open("22222222-2222-4222-8222-222222222222", false);
    assert_ne!(loading_id, fresh_id, "agent-local session IDs cannot collide");
    assert!(loading.send(resume(&loading_id)).is_ok(), "the first agent loads");
    assert!(fresh_only.send(resume(&fresh_id)).unwrap_err().is_unsupported(), "the second agent cannot load");
    assert!(loading.send(resume(&fresh_id)).is_err(), "another agent's session cannot load");

    cx.update(|cx| {
        let (loading, events) = crate::conn::gate_sync(loading);
        let loading = cx.new(|cx| SessionRuntime::on_provider(loading_id, loading, events, "acp".into(), "/tmp".into(), cx));
        let (fresh_only, events) = crate::conn::gate_sync(fresh_only);
        let fresh_only = cx.new(|cx| SessionRuntime::on_provider(fresh_id, fresh_only, events, "acp".into(), "/tmp".into(), cx));
        assert!(!fresh_only.read(cx).offers(Capability::ImageInput), "the text-only lane hides the image control");
        assert!(loading.read(cx).offers(Capability::ImageInput), "the image-capable lane offers its image control");
        assert_eq!(crate::providers::capability_state(crate::providers::ProviderId::Acp, Capability::ImageInput),
            provider::CapabilityState::Unverified, "the registry cannot report another lane's handshake");
    });
}

#[test]
fn resume_was_refused_using_the_handshake_of_a_retired_child() {
    let agent_id = "11111111-1111-4111-8111-111111111111";
    let (mut earlier, id) = open(agent_id, false);
    earlier.shutdown();
    let provider = connect(agent_id, false);
    let mut command = resume(&id);
    if let Command::ResumeSession { env, .. } = &mut command {
        env.push(("STAND_IN_LOAD".into(), "yes".into()));
    }
    assert!(provider.send(command).is_ok(), "the replacement child advertises loadSession");
}
