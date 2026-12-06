//! The tap must fail loudly, never silently.
//!
//! `tap_for` (`src/lib.rs`) drops an UNKNOWN server-request method silently
//! — deliberate, the card still arrives through the fold. But a KNOWN method
//! (`approval/request`, `userInput/request`) whose params fail to decode
//! used to vanish the same way: the person lost the prompt while the card
//! still appeared, so the app looked like it was waiting on nothing. That
//! case must surface as an error the caller can see.
//!
//! The puppet's `--emit-bad-tap` sends two server requests for session
//! `s-1` on the first `model/list`, before answering it: an unknown `frobnicate/request` (must stay silent) and a
//! malformed `approval/request` (must surface). Both travel the real reader
//! thread, pump and fold. Like the arms test, this proves the adapter's
//! behavior, not a real server's — nothing here talks to one.

use std::path::PathBuf;
use std::time::Duration;

use provider_muse::client::{MuseClient, MuseConfig};
use provider::{Command, ConnectInfo, Provider, ProviderEvent};
use provider_muse::MuseHub;

fn puppet() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/model_list_puppet.py")
}

#[test]
fn malformed_approval_tap_surfaces_a_visible_error() {
    let script = puppet();
    assert!(script.exists(), "fake server script missing: {}", script.display());

    let client = MuseClient::spawn(&MuseConfig {
        program: script,
        trust_workspace: false,
        no_session_log: false,
        extra_args: vec!["--emit-bad-tap".to_owned()],
    })
    .expect("fake server spawns — is python3 on PATH?");
    let hub = MuseHub::from_client(client);
    let mut adapter = Provider::new(hub.lane());
    adapter.connect(&ConnectInfo::new("baaz", "0.1.0")).expect("handshake");
    // The lane follows `s-1`, as the app's lane for that session does, so
    // what the session's frames produce reaches it live.
    adapter
        .send(Command::ResumeSession {
            fork: None,
            request_id: "cmd-resume".into(),
            session_id: "s-1".into(),
            cursor: None,
            metadata_only: true,
            mode: None,
            workspace: None,
            env: Vec::new(),
        })
        .expect("resume lands");
    // The bad frames come before this answer.
    adapter.send(Command::ListModels { session: None }).expect("list-models");

    // The unknown `frobnicate/request` must produce nothing at all — no tap,
    // no error — so the first event on the channel has to be the malformed
    // approval surfacing. The fold yields no deltas for either frame.
    let rx = adapter.events();
    let mut saw_deltas = false;
    let reason = loop {
        match rx.recv_timeout(Duration::from_secs(5)) {
            Ok(ProviderEvent::ConnectionLost { reason }) => break reason,
            Ok(ProviderEvent::Deltas { .. }) => {
                saw_deltas = true;
                continue;
            }
            // The facts beside the transcript the fold now holds for the
            // session: not a tap, not transcript.
            Ok(ProviderEvent::HeaderChanged { .. } | ProviderEvent::SessionFacts { .. } | ProviderEvent::ApprovalModeChanged { .. }) => {
                continue
            }
            Ok(other) => panic!("the bad tap must surface as an error, not {other:?}"),
            Err(_) => panic!("timed out waiting for the malformed tap to surface"),
        }
    };
    assert!(
        reason.contains("approval/request"),
        "the error must name the method whose params failed, got: {reason}"
    );
    assert!(
        !saw_deltas,
        "a tap nobody can decode must not fold transcript deltas either"
    );

    // One bad prompt must not end the session: the pump keeps running and
    // still answers, and quitting reports the hang-up exactly once.
    adapter.send(Command::ListModels { session: None }).expect("the pump still answers after the bad tap");
    hub.shutdown();
    adapter.shutdown();
    loop {
        match rx.recv_timeout(Duration::from_secs(5)) {
            Ok(ProviderEvent::ConnectionLost { reason }) => {
                assert!(reason.contains("exited"), "exit notice must describe the exit: {reason}");
                break;
            }
            Ok(ProviderEvent::HeaderChanged { .. } | ProviderEvent::SessionFacts { .. } | ProviderEvent::ApprovalModeChanged { .. }) => {}
            other => panic!("expected the exit notice after shutdown, got {other:?}"),
        }
    }
}
