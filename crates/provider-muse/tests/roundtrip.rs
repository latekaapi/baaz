//! The muse lane against the puppet: a [`MuseHub`] over a client spawned
//! on `tests/fixtures/model_list_puppet.py` — the same fake-server seam
//! `provider_muse::client`'s own tests use — round-trips `ListModels` to the
//! `model/list` call. No real `muse` process, no prompt, no spent turn.

use std::path::PathBuf;
use std::time::Duration;

use provider_muse::client::{MuseClient, MuseConfig};
use provider::{Ack, Command, ConnectInfo, Provider};
use provider_muse::MuseHub;

fn puppet() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/model_list_puppet.py")
}

#[test]
fn muse_lane_round_trips_list_models_to_the_model_list_call() {
    let script = puppet();
    assert!(script.exists(), "fake server script missing: {}", script.display());

    let client = MuseClient::spawn(&MuseConfig {
        program: script,
        trust_workspace: false,
        no_session_log: false,
        extra_args: Vec::new(),
    })
    .expect("fake server spawns — is python3 on PATH?");
    let hub = MuseHub::from_client(client);
    let mut adapter = Provider::new(hub.lane());
    assert_eq!(adapter.id(), aui_protocol::Provider::Muse);

    let handshake = adapter.connect(&ConnectInfo::new("baaz", "0.1.0")).expect("handshake");
    assert_eq!(handshake.provider, aui_protocol::Provider::Muse);
    assert_eq!(handshake.agent_name, "fake-muse");

    // The puppet answers `model/list`: this ack proves the command reached
    // the right `provider_muse::client` call with its payload intact.
    match adapter.send(Command::ListModels { session: None }).expect("list-models") {
        Ack::ModelCatalog { models, provider } => {
            assert_eq!(provider, "fake");
            assert_eq!(models.len(), 1);
            assert_eq!(models[0].id, "fake-pro");
            assert_eq!(models[0].label, "Fake Pro");
            assert!(!models[0].active);
        }
        other => panic!("list-models must ack a catalog, not {other:?}"),
    }

    // A lane hears the connection's loss once it follows a session, as
    // every lane the app opens does: open one, and take the facts its bind
    // hands over before quitting.
    adapter
        .send(Command::OpenSession {
            request_id: "cmd-open".into(),
            workspace: Some("/tmp/w".into()),
            model: None,
            model_provider: None,
            mode: None,
            env: Vec::new(),
        })
        .expect("open lands");
    let rx = adapter.events();
    let _bound: Vec<_> = rx.try_iter().collect();

    // Quit hangs the shared child up, then the lane lets its session go.
    hub.shutdown();
    adapter.shutdown();
    // The hub reports the hang-up as one connection notice, then nothing.
    // Anything else here would mean the adapter invents traffic.
    let mut notices = 0;
    while let Ok(event) = rx.recv_timeout(Duration::from_secs(5)) {
        match event {
            provider::ProviderEvent::ConnectionLost { .. } => notices += 1,
            other => panic!("unexpected adapter traffic after shutdown: {other:?}"),
        }
    }
    assert_eq!(notices, 1, "the adapter must report the disconnect exactly once");
}
