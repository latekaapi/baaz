//! Seeds a scratch Baaz state for the phone companion's real-Mac suite
//! (`npm run e2e:mac`): two projects, a 400-turn stored session, an
//! archived one and a short one, written through the stores' own APIs.
//!
//!     BAAZ_STATE_DIR=<scratch> cargo run -p baaz-core --example phone_seed -- <projects root>
//!
//! Refuses the person's own store: `BAAZ_STATE_DIR` must name another
//! folder. Prints one JSON line naming what it wrote, for the suite.

use std::path::PathBuf;

use aui_protocol::{Block, Turn, TurnMeta};
use baaz_core::provider_sessions::ProviderSessionRecord;
use baaz_core::sessions::SessionMeta;

/// Turns in the long stored session.
const LONG_TURNS: usize = 400;
/// The stored sessions' provider: a stand-in answers for it in the suite.
const PROVIDER: &str = "codex";

fn main() {
    let state = baaz_core::store::support_dir();
    if !baaz_core::runtime::scratch_state() {
        eprintln!("phone_seed: set BAAZ_STATE_DIR to a scratch folder; the person's own store is never seeded");
        std::process::exit(2);
    }
    let Some(root) = std::env::args().nth(1).map(PathBuf::from) else {
        eprintln!("phone_seed: <projects root>");
        std::process::exit(2);
    };
    std::fs::create_dir_all(&state).expect("state");

    let mut projects = baaz_core::projects::read();
    let mut ids = Vec::new();
    for name in ["phone-alpha", "phone-beta"] {
        let dir = root.join(name);
        std::fs::create_dir_all(&dir).expect("project folder");
        ids.push(projects.add(&dir).id.clone());
    }
    baaz_core::projects::write(&projects);

    let now = 1_797_000_000_000_i64;
    let sessions = [
        ("01b00000-0000-7000-8000-00000000a400", "Read the whole history", &ids[0], LONG_TURNS, false),
        ("01b00000-0000-7000-8000-00000000a0a1", "An old archived task", &ids[0], 4, true),
        ("01b00000-0000-7000-8000-00000000b001", "Tidy the beta notes", &ids[1], 6, false),
    ];
    let mut overrides = baaz_core::sessions::read();
    let mut store = baaz_core::provider_sessions::read();
    for (n, (sid, title, project, turns, archived)) in sessions.iter().enumerate() {
        let folder = projects.find_available(project).map(|p| p.root.clone()).expect("project");
        let history = (0..*turns)
            .map(|i| {
                if i % 2 == 0 {
                    Turn::User { id: format!("u{i}"), text: format!("Turn {i} of {title}"), attachments: vec![], mentions: vec![], timestamp: Some((now - 1000 * (*turns - i) as i64) as u64) }
                } else {
                    Turn::Assistant { id: format!("a{i}"), blocks: vec![Block::text(format!("Turn {i} of {title}: answered."))], meta: TurnMeta::default(), timestamp: None }
                }
            })
            .collect::<Vec<_>>();
        baaz_core::transcripts::record_settled(&state, PROVIDER, sid, None, 0, &history);
        let updated = now - 60_000 * n as i64;
        store.insert(
            (*sid).to_owned(),
            ProviderSessionRecord {
                provider: PROVIDER.to_owned(),
                session_id: (*sid).to_owned(),
                workspace: Some(folder.to_string_lossy().into_owned()),
                created_ms: updated - 3_600_000,
                updated_ms: updated,
                turns: *turns as u64,
                origin: None,
            },
        );
        overrides.insert(
            (*sid).to_owned(),
            SessionMeta { name: Some((*title).to_owned()), project: Some((*project).clone()), archived: *archived, ..SessionMeta::default() },
        );
    }
    baaz_core::provider_sessions::write(&store);
    baaz_core::sessions::write(&overrides);
    baaz_core::provider_sessions::flush();
    baaz_core::sessions::flush();
    baaz_core::store::flush_all();

    let out = serde_json::json!({
        "projects": ids,
        "long": sessions[0].0,
        "archived": sessions[1].0,
        "beta": sessions[2].0,
        "long_turns": LONG_TURNS,
    });
    println!("{out}");
}
