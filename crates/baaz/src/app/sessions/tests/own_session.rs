//! docs/90 6.4 (F-047, F-078): the agent renames, compacts, archives and
//! hands off its own session (and a session it opened) through the paths
//! `/name`, `/compact`, `/archive` and `/continue` run; a compact or an
//! archive asked from inside the running turn waits for it to end; any
//! other session is refused. Scripted provider only.

use super::checkpoints::{cleanup, folder, session_with, turn};
use super::undo::{pane_call, recording_factory_numbered, reply};
use super::*;

fn error_text(out: &serde_json::Value) -> String {
    assert_eq!(out["ok"], false, "refused: {out}");
    out["error"]["error"].as_str().unwrap_or_default().to_owned()
}

fn running(vc: &mut gpui::VisualTestContext, runtime: &gpui::Entity<crate::session::SessionRuntime>, id: &str, turn_id: &str) {
    vc.update(|_, cx| {
        runtime.update(cx, |rt, cx| rt.test_provider_event(provider::ProviderEvent::TurnRunning { session_id: id.to_owned(), turn_id: turn_id.to_owned() }, cx))
    });
    vc.run_until_parked();
}

fn finished(vc: &mut gpui::VisualTestContext, runtime: &gpui::Entity<crate::session::SessionRuntime>, id: &str, turn_id: &str) {
    vc.update(|_, cx| {
        runtime.update(cx, |rt, cx| {
            let assistant = aui::protocol::Turn::Assistant { id: turn_id.to_owned(), blocks: Vec::new(), meta: aui::protocol::TurnMeta::default(), timestamp: None };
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

#[gpui::test]
fn the_agent_renames_compacts_archives_and_hands_off_its_own_session(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("own-session");
    let root = folder(&state.2, true);
    let (factory, sent) = recording_factory_numbered(true);
    let (baaz, vc, lead) = session_with(cx, &root, factory);
    turn(&baaz, vc, &lead, "h-1", || {});
    let runtime = vc.update(|_, cx| baaz.read(cx).active.clone().unwrap().read(cx).runtime().clone());

    // Rename: the override /name writes; an empty name is refused.
    assert!(error_text(&reply(&pane_call(&baaz, vc, &lead, &root, "session_rename", serde_json::json!({"name": "  "})))).starts_with("[bad_argument]"));
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "session_rename", serde_json::json!({"name": "export bug"})));
    assert_eq!(out["ok"], true, "{out}");
    let name = vc.update(|_, cx| baaz.read(cx).session_list.read(cx).overrides.get(&lead).and_then(|m| m.name.clone()));
    assert_eq!(name.as_deref(), Some("export bug"));

    // Another session is refused unless the caller opened it.
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "session_new", serde_json::json!({"prompt": "Look into the export bug", "draft": true})));
    let opened = out["result"]["session"].as_str().unwrap().to_owned();
    vc.run_until_parked();
    assert!(error_text(&reply(&pane_call(&baaz, vc, &opened, &root, "session_rename", serde_json::json!({"name": "x", "session": lead})))).starts_with("[not_yours]"));
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "session_rename", serde_json::json!({"name": "Export bug digging", "session": opened})));
    assert_eq!(out["ok"], true, "a session it opened: {out}");

    // Compact, asked from inside the running turn, waits for it to end.
    running(vc, &runtime, &lead, "h-2");
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "session_compact", serde_json::json!({"focus": "the export bug"})));
    assert_eq!(out["ok"], true, "{out}");
    assert!(out["result"]["state"].as_str().unwrap().contains("when this turn ends"), "{out}");
    let compacts = |sent: &super::undo::Sent| sent.lock().unwrap().iter().filter(|s| s.0.starts_with("compact:")).map(|s| s.0.clone()).collect::<Vec<_>>();
    vc.executor().advance_clock(std::time::Duration::from_secs(1));
    vc.run_until_parked();
    assert!(compacts(&sent).is_empty(), "nothing while the turn runs");
    finished(vc, &runtime, &lead, "h-2");
    vc.executor().advance_clock(std::time::Duration::from_secs(1));
    vc.run_until_parked();
    assert_eq!(compacts(&sent), ["compact:the export bug"], "then /compact's path, once");

    // Continue in…: the confirm for the person, on another provider only.
    assert!(error_text(&reply(&pane_call(&baaz, vc, &lead, &root, "session_continue_in", serde_json::json!({"provider": "codex"})))).starts_with("[bad_argument]"));
    assert!(error_text(&reply(&pane_call(&baaz, vc, &lead, &root, "session_continue_in", serde_json::json!({"provider": "nobody"})))).starts_with("[bad_argument]"));
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "session_continue_in", serde_json::json!({"provider": "claude-code"})));
    assert_eq!(out["ok"], true, "{out}");
    let confirm = vc.update(|_, cx| baaz.read(cx).handoff_state.confirm.as_ref().map(|c| (c.source_session.clone(), c.to)));
    assert_eq!(confirm, Some((lead.clone(), ProviderId::ClaudeCode)), "the Continue in… confirm is up for the person");
    vc.update(|_, cx| baaz.update(cx, |h, cx| {
        h.handoff_state.confirm = None;
        h.close_dialog(cx);
    }));

    // Archive: a session it opened at once; its own, as /archive does.
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "session_archive", serde_json::json!({"session": opened})));
    assert_eq!(out["ok"], true, "{out}");
    assert!(out["result"]["state"].as_str().unwrap().starts_with("archived now"), "an idle session: {out}");
    vc.run_until_parked();
    let archived = |vc: &mut gpui::VisualTestContext, id: &str| vc.update(|_, cx| baaz.read(cx).session_list.read(cx).overrides.get(id).is_some_and(|m| m.archived));
    assert!(archived(vc, &opened));
    assert!(!archived(vc, &lead));
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "session_archive", serde_json::json!({})));
    assert_eq!(out["ok"], true, "{out}");
    vc.run_until_parked();
    assert!(archived(vc, &lead), "its own session, archived");
    cleanup(&root, state);
}
