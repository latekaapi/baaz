//! A session an agent starts has a link the
//! transcript opens (`session_new` and `session_list` hand out
//! `baaz://session/<id>`; a click on it opens that session here), and
//! Continue in… opens its destination in the source's approval mode.
//! Scripted provider only.

use super::checkpoints::{cleanup, folder, session_with, turn};
use super::undo::{pane_call, recording_factory_numbered, reply};
use super::*;

#[gpui::test]
fn a_session_an_agent_starts_has_a_link_that_opens_it(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("session-links");
    let root = folder(&state.2, true);
    let (factory, _sent) = recording_factory_numbered(true);
    let (baaz, vc, lead) = session_with(cx, &root, factory);
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "session_new", serde_json::json!({"prompt": "Look into the export bug", "title": "Export bug follow-up"})));
    let opened = out["result"]["session"].as_str().expect("an id").to_owned();
    let link = out["result"]["link"].as_str().expect("a link").to_owned();
    assert_eq!(link, format!("baaz://session/{opened}"));
    vc.run_until_parked();
    // session_list names the same link for each row.
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.session_list.update(cx, |list, _| list.provider_sessions.get_mut(&opened).expect("the record").turns = 1)));
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.merge_provider_rows(cx)));
    let listed = reply(&pane_call(&baaz, vc, &lead, &root, "session_list", serde_json::json!({"scope": "all"})));
    let row = listed["result"]["sessions"].as_array().expect("rows").iter().find(|r| r["session"] == opened.as_str()).cloned().expect("the new session listed");
    assert_eq!(row["link"].as_str(), Some(link.as_str()));
    // The agent writes it as a markdown link; the markdown hands a
    // non-http destination over as a path. A click opens the session here.
    assert_eq!(vc.update(|_, cx| baaz.read(cx).active_id(cx)).as_deref(), Some(lead.as_str()), "setup: the caller is open");
    vc.update(|_, cx| {
        let view = baaz.read(cx).active.clone().expect("open");
        view.update(cx, |view, cx| view.handle_link(aui::transcript::LinkTarget::Path(link.clone()), false, cx));
    });
    vc.run_until_parked();
    assert_eq!(vc.update(|_, cx| baaz.read(cx).active_id(cx)), Some(opened), "the link opened the session");
    cleanup(&root, state);
}

#[gpui::test]
fn continue_in_opens_the_destination_in_the_sources_mode(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("handoff-mode");
    let root = folder(&state.2, true);
    let (factory, _sent) = recording_factory_numbered(true);
    let (baaz, vc, source) = session_with(cx, &root, factory);
    turn(&baaz, vc, &source, "h-1", || {});
    // The person runs the source in Full access; Claude Code's last pick in
    // this project is the default.
    let runtime = vc.update(|_, cx| baaz.read(cx).active.clone().expect("open").read(cx).runtime().clone());
    vc.update(|_, cx| {
        runtime.update(cx, |rt, cx| rt.test_provider_event(provider::ProviderEvent::ApprovalModeChanged { session_id: source.clone(), mode: aui_protocol::PermissionMode::AllowAll }, cx))
    });
    vc.run_until_parked();
    assert_eq!(vc.update(|_, cx| runtime.read(cx).mode()), aui_protocol::PermissionMode::AllowAll, "setup: the source's mode");
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.start_handoff(source.clone(), ProviderId::ClaudeCode, window, cx)));
    vc.run_until_parked();
    let (dest, mode) = vc.update(|_, cx| {
        let view = baaz.read(cx).active.clone().expect("the destination opened");
        let rt = view.read(cx).rt(cx);
        (rt.session_id.clone(), rt.mode())
    });
    assert_ne!(dest, source, "the destination is open");
    assert_eq!(mode, aui_protocol::PermissionMode::AllowAll, "the hand-off keeps the source's mode");
    cleanup(&root, state);
}

/// A-067: "Continue in…" dropped the session's pages — the destination's
/// Page read "No page yet". The source's pages go across with it.
#[gpui::test]
fn continue_in_carries_the_sessions_pages(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("handoff-pages");
    let root = folder(&state.2, true);
    let (factory, _sent) = recording_factory_numbered(true);
    let (baaz, vc, source) = session_with(cx, &root, factory);
    turn(&baaz, vc, &source, "h-1", || {});
    let tab = vc.update(|_, cx| baaz.update(cx, |h, cx| {
        h.ensure_tabs_loaded(cx);
        let space = h.browser.read(cx).browse_space();
        let tab = h.browser.update(cx, |b, _| b.tabs.open(space, crate::browser::Owner::Session(source.clone()), "https://example.com/rates", None));
        h.browser.update(cx, |b, cx| b.tabs_changed(cx));
        tab
    }));
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.start_handoff(source.clone(), ProviderId::ClaudeCode, window, cx)));
    vc.run_until_parked();
    let dest = vc.update(|_, cx| baaz.read(cx).active_id(cx)).expect("the destination opened");
    assert_ne!(dest, source);
    let owner = vc.update(|_, cx| baaz.read(cx).browser.read(cx).tabs.get(tab).map(|t| t.owner.clone()));
    assert_eq!(owner, Some(crate::browser::Owner::Session(dest.clone())), "the page went across");
    assert_eq!(vc.update(|_, cx| baaz.read(cx).active_page_count(cx)), 1, "the destination shows \"1 page\"");
    cleanup(&root, state);
}
