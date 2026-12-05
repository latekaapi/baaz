//! docs/90 4.4: `skills_add` and the link sheet, end to end over a folder
//! (an agent's own call takes web links only, docs/90 12.5, so the sheet is
//! opened past that check here: a test reads nothing from the web).
//! Tests keep the "home" inside their own state dir: nothing here can write
//! the person's `~/.agents`.

use super::checkpoints::{cleanup, folder, session_with};
use super::undo::{pane_call, recording_factory_numbered, reply};
use super::*;
use crate::skills_link::LinkSheet;
use crate::skills_page::SkillsDialog;

fn sheet(baaz: &gpui::Entity<Harness>, vc: &mut gpui::VisualTestContext) -> Option<(Vec<String>, Vec<String>)> {
    vc.update(|_, cx| match &baaz.read(cx).skills_page.read(cx).dialog {
        SkillsDialog::Link(LinkSheet::Pick { pack, ticked }) => Some((pack.skills.iter().map(|skill| skill.name.clone()).collect(), ticked.clone())),
        _ => None,
    })
}

/// An ask for the folder `source`, as `skills_add` opens it for a link.
fn folder_ask(baaz: &gpui::Entity<Harness>, vc: &mut gpui::VisualTestContext, session: &str, root: &std::path::Path, source: &str) -> std::sync::mpsc::Receiver<String> {
    let (reply, rx) = std::sync::mpsc::channel();
    let call = crate::terminal::service::PaneCall { tool: "skills_add".into(), session: session.into(), root: root.to_path_buf(), params: serde_json::json!({}), id: serde_json::json!(1), reply };
    vc.update(|_, cx| baaz.update(cx, |harness, cx| harness.open_link_ask(call, source.to_owned(), cx)));
    vc.run_until_parked();
    rx
}

/// The agent's call opens the sheet over its session and waits; nothing is
/// written before the person ticks and adds; then the call answers what was
/// added, the skill is in the shared folder, and the page goes back. Closing
/// the sheet answers "declined"; a session nobody is looking at gets no
/// sheet; a source that is none is refused.
#[gpui::test]
fn an_agents_skills_add_waits_for_the_persons_ticks(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("skills-add");
    let root = folder(&state.2, true);
    let (factory, _sent) = recording_factory_numbered(true);
    let (baaz, vc, lead) = session_with(cx, &root, factory);
    let pack = state.2.join("pack");
    for (name, body) in [("alpha", "one"), ("beta", "two")] {
        std::fs::create_dir_all(pack.join(name)).expect("dir");
        std::fs::write(pack.join(name).join("SKILL.md"), format!("---\nname: {name}\ndescription: The {name} skill\n---\n{body}\n")).expect("skill");
    }
    let shared = crate::store::support_dir().join("home/.agents/skills");
    let source = pack.to_string_lossy().into_owned();

    let refused = reply(&pane_call(&baaz, vc, &lead, &root, "skills_add", serde_json::json!({"source": "just words here"})));
    assert_eq!(refused["ok"], false, "{refused}");

    // docs/90 12.5: a folder on this Mac is the person's to name.
    for here in [source.clone(), "~/skills".to_owned(), format!("file://{source}")] {
        let refused = reply(&pane_call(&baaz, vc, &lead, &root, "skills_add", serde_json::json!({"source": here})));
        assert!(refused["ok"] == false && refused.to_string().contains("not a folder on this Mac"), "{refused}");
    }
    assert!(!vc.update(|_, cx| baaz.read(cx).skills_open(cx)), "nothing opened for them");

    let waiting = folder_ask(&baaz, vc, &lead, &root, &source);
    for _ in 0..200 {
        if sheet(&baaz, vc).is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
        vc.run_until_parked();
    }
    let names = || vec!["alpha".to_owned(), "beta".to_owned()];
    assert_eq!(sheet(&baaz, vc), Some((names(), names())), "both are offered, ticked");
    assert!(vc.update(|_, cx| baaz.read(cx).skills_open(cx)), "over the session it was asked from");
    assert!(waiting.try_recv().is_err() && !shared.exists(), "it waits, and nothing is written");
    let page = vc.update(|_, cx| baaz.read(cx).skills_page.clone());
    vc.update(|_, cx| page.update(cx, |page, cx| {
        page.toggle_link_skill("alpha", cx);
        page.toggle_link_skill("beta", cx);
        assert!(page.add_ticked(cx).is_err(), "nothing ticked adds nothing");
        page.toggle_link_skill("beta", cx);
        page.add_ticked(cx).expect("added");
    }));
    let mut answer = None;
    for _ in 0..200 {
        vc.run_until_parked();
        answer = waiting.try_recv().ok();
        if answer.is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let answer: serde_json::Value = serde_json::from_str(&answer.expect("answered")).expect("json");
    assert_eq!(answer["result"]["added"], serde_json::json!(["beta"]), "{answer}");
    vc.run_until_parked();
    assert!(shared.join("beta/SKILL.md").is_file() && !shared.join("alpha").exists());
    assert!(!vc.update(|_, cx| baaz.read(cx).skills_open(cx)), "back on the session");

    // Closed without adding.
    let waiting = folder_ask(&baaz, vc, &lead, &root, &source);
    vc.update(|_, cx| page.update(cx, |page, cx| page.close_skills_dialog(cx)));
    assert_eq!(reply(&waiting)["result"]["declined"], true);
    vc.run_until_parked();
    assert!(!vc.update(|_, cx| baaz.read(cx).skills_open(cx)), "back on the session (F-311)");
    // Another session's agent never takes the screen.
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.leave_skills(cx)));
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "session_new", serde_json::json!({"prompt": "Work", "title": "other"})));
    let other = out["result"]["session"].as_str().expect("a session").to_owned();
    vc.run_until_parked();
    let refused = reply(&pane_call(&baaz, vc, &other, &root, "skills_add", serde_json::json!({"source": "acme/skills"})));
    assert_eq!(refused["ok"], false, "{refused}");
    assert!(sheet(&baaz, vc).is_none() && !vc.update(|_, cx| baaz.read(cx).skills_open(cx)));
    cleanup(&root, state);
}

/// F-195: the sheet's field takes the keys as it opens, and Enter reads the
/// typed link.
#[gpui::test]
fn the_link_sheet_takes_typing_and_enter_continues(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("skills-link-keys");
    let root = folder(&state.2, true);
    let (factory, _sent) = recording_factory_numbered(true);
    let (baaz, vc, _lead) = session_with(cx, &root, factory);
    let pack = state.2.join("pack");
    std::fs::create_dir_all(pack.join("alpha")).expect("dir");
    std::fs::write(pack.join("alpha/SKILL.md"), "---\nname: alpha\ndescription: A\n---\none\n").expect("skill");
    vc.update(|window, cx| baaz.update(cx, |harness, cx| {
        harness.open_skills(cx);
        harness.skills_page.update(cx, |page, cx| page.open_link_sheet(window, cx));
    }));
    vc.run_until_parked();
    vc.simulate_input(&pack.to_string_lossy());
    vc.simulate_keystrokes("enter");
    for _ in 0..200 {
        if sheet(&baaz, vc).is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
        vc.run_until_parked();
    }
    assert_eq!(sheet(&baaz, vc).map(|(names, _)| names), Some(vec!["alpha".to_owned()]));
    cleanup(&root, state);
}

/// F-218: spaces and arrows typed in a sheet are the sheet's. The list
/// behind it took them, and a space flipped the selected skill's switch.
#[gpui::test]
fn a_sheet_keeps_the_keys_typed_in_it(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("skills-sheet-keys");
    let root = folder(&state.2, true);
    let (factory, _sent) = recording_factory_numbered(true);
    let (baaz, vc, _lead) = session_with(cx, &root, factory);
    vc.update(|window, cx| baaz.update(cx, |harness, cx| {
        harness.open_skills(cx);
        harness.skills_page.update(cx, |page, cx| page.open_new_dialog(window, cx));
    }));
    vc.run_until_parked();
    vc.simulate_input("zebra");
    vc.simulate_keystrokes("tab");
    for word in ["Use", "when", "asked"] {
        vc.simulate_input(word);
        vc.simulate_keystrokes("space");
    }
    let typed = vc.update(|_, cx| {
        let page = baaz.read(cx).skills_page.read(cx);
        (page.new_name.read(cx).value().to_string(), page.new_desc.read(cx).value().to_string())
    });
    assert_eq!(typed, ("zebra".to_owned(), "Use when asked ".to_owned()));
    cleanup(&root, state);
}
