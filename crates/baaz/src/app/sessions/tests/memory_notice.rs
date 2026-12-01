//! docs/90 6.5 (F-075, F-089): an open session on a provider that does not
//! load `MEMORY.md` itself is told the project's notes after its first
//! message, and again after a later one only when the index changed since;
//! archiving clears its mark. Scripted provider only.

use super::checkpoints::{cleanup, folder, session_with};
use super::undo::{recording_factory, Sent};
use super::*;

fn send_and_settle(vc: &mut gpui::VisualTestContext, runtime: &gpui::Entity<crate::session::SessionRuntime>, id: &str, text: &str, turn_id: &str) {
    vc.update(|_, cx| runtime.update(cx, |rt, cx| rt.send_or_queue(text.to_owned(), cx)));
    vc.run_until_parked();
    vc.update(|_, cx| {
        runtime.update(cx, |rt, cx| {
            let assistant = aui::protocol::Turn::Assistant { id: turn_id.to_owned(), blocks: Vec::new(), meta: aui::protocol::TurnMeta::default(), timestamp: None };
            rt.test_provider_event(provider::ProviderEvent::TurnRunning { session_id: id.to_owned(), turn_id: turn_id.to_owned() }, cx);
            rt.test_provider_event(
                provider::ProviderEvent::Deltas {
                    session_id: Some(id.to_owned()),
                    deltas: vec![
                        aui::protocol::Delta::TurnStarted { turn: assistant },
                        aui::protocol::Delta::TurnFinished { turn_id: turn_id.to_owned(), meta: aui::protocol::TurnMeta::default() },
                    ],
                },
                cx,
            )
        })
    });
    vc.run_until_parked();
}

fn last_sent(sent: &Sent, starting: &str) -> String {
    sent.lock().unwrap().iter().rev().find(|s| s.0.starts_with(starting)).map(|s| s.0.clone()).unwrap_or_else(|| panic!("`{starting}` was sent: {:?}", sent.lock().unwrap()))
}

#[gpui::test]
fn an_open_codex_session_hears_of_a_memory_change_on_its_next_message(cx: &mut gpui::TestAppContext) {
    let state = lane_state("memory-notice");
    let root = folder(&state.2, true);
    let notes = baaz_core::memory::project_dir(&root);
    let _ = std::fs::remove_dir_all(&notes);
    let note = |title: &str| baaz_core::memory::Note { title: title.into(), description: format!("{title}, decided"), kind: "project".into(), body: "Why: asked.".into() };
    baaz_core::memory::save(&notes, &note("Dates as YYYY-MM-DD")).expect("a note");
    let (factory, sent) = recording_factory();
    let (baaz, vc, id) = session_with(cx, &root, factory);
    let runtime = vc.update(|_, cx| baaz.read(cx).active.clone().unwrap().read(cx).runtime().clone());
    // The scripted id is every test's: a mark another run left goes first.
    baaz_core::memory::forget_marks(&crate::store::support_dir(), std::slice::from_ref(&id));

    send_and_settle(vc, &runtime, &id, "first", "t-1");
    let first = last_sent(&sent, "first");
    assert!(first.contains("<baaz-notice>") && first.contains("Dates as YYYY-MM-DD"), "the first message carries the index: {first}");

    send_and_settle(vc, &runtime, &id, "second", "t-2");
    assert_eq!(last_sent(&sent, "second"), "second", "nothing changed: no notice");

    // Another session (or Claude's own auto-memory) adds a note.
    baaz_core::memory::save(&notes, &note("Never say utilize")).expect("another note");
    send_and_settle(vc, &runtime, &id, "third", "t-3");
    let third = last_sent(&sent, "third");
    assert!(third.contains("Project memory changed since you last saw it.") && third.contains("Never say utilize"), "{third}");
    send_and_settle(vc, &runtime, &id, "fourth", "t-4");
    assert_eq!(last_sent(&sent, "fourth"), "fourth", "told once");

    // Archived, its mark goes (rule 10).
    let support = crate::store::support_dir();
    assert!(baaz_core::memory::mark(&support, &id).is_some(), "the session holds a mark");
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.archive_session(id.clone(), Some(window), cx)));
    vc.run_until_parked();
    assert_eq!(baaz_core::memory::mark(&support, &id), None, "archive clears the mark");
    let _ = std::fs::remove_dir_all(&notes);
    cleanup(&root, state);
}
