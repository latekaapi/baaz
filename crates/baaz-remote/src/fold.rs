//! Fold a provider's recording into a session, the way `--replay` opens one:
//! the provider's own `replay()` (through baaz-core's registrations) folded
//! into a [`SessionStore`]. What the sim serves and the tests read.

use aui_protocol::{Provider, Session};
use provider::ProviderEvent;
use session_store::SessionStore;

/// The session a recording folds to, or `None` when no registered provider
/// reads it. Host→CLI envelope lines (the fixtures' `"_dir"` lines: what the
/// host sent, not what the CLI said) are read without.
pub fn fold_recording(sid: &str, text: &str) -> Option<Session> {
    let cli: String = text.lines().filter(|line| !line.contains("\"_dir\"")).map(|line| format!("{line}\n")).collect();
    let (_, replay) = baaz_core::providers::replay(&cli)?;
    let mut store = SessionStore::new(sid, Provider::Claude, "");
    store.ensure_live(Provider::Claude, "", "");
    for event in replay.events {
        if let ProviderEvent::Deltas { deltas, .. } = event {
            store.apply_deltas(deltas);
        }
    }
    store.session().cloned()
}
