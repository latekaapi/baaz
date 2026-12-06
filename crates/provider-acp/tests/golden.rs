//! Replay each ACP recording, including cancel and child exit, into the same
//! transcript recorder as the other adapters.

#[path = "../../provider/tests/support/golden.rs"]
mod golden;

use std::path::Path;

use aui_protocol::Provider;
use golden::{Mask, Recorder};
use provider::ProviderEvent;

#[test]
fn every_acp_recording_folds_to_its_golden_session() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    for fixture in golden::fixtures(&root.join("../../fixtures/acp")) {
        let text = std::fs::read_to_string(&fixture).expect("fixture reads");
        let replay = provider_acp::replay::fold_recording(&text).expect("ACP recording");
        // The replay uses the live fold's clock for its turn footers.
        let mut recorder = Recorder::new(Provider::Acp, Mask::Live);
        for (step, event) in replay.events.into_iter().enumerate() {
            if let ProviderEvent::Deltas { session_id: Some(session), deltas } = event {
                recorder.apply(&session, deltas);
                recorder.step(step + 1);
            }
        }
        if let Some(failure) = recorder.check(&golden::golden_path(&root.join("tests/golden"), &fixture)) {
            panic!("{failure}");
        }
    }
}
