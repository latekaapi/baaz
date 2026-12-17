//! The phone companion on a real window: a paired test phone talks to the
//! bridge the window booted, over sealed frames, with the scripted provider
//! behind every session. No relay, no network, no real CLI.

use super::checkpoints::{cleanup, folder, session_with};
use super::orchestra::settle;
use super::undo::{recording_factory_numbered, Sent};
use super::*;
use crate::remote::bridge::tests::{hello, TestPhone};
use crate::remote::bridge::RemoteBridge;
use baaz_remote::wire::{Cmd, ErrorCode, ListOp, MacMsg, Op, PhoneMsg, Subscribe};

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// Boot the window's bridge with a relay set, and pair a phone that said hello.
pub(super) fn paired(baaz: &gpui::Entity<Harness>, vc: &mut gpui::VisualTestContext) -> (gpui::Entity<RemoteBridge>, TestPhone) {
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.boot_remote(cx)));
    let bridge = vc.update(|_, cx| RemoteBridge::global(cx)).expect("booted");
    vc.update(|_, cx| bridge.update(cx, |b, cx| b.set_relay(Some("wss://relay.test".into()), None, None, cx).expect("kept")));
    let mut phone = TestPhone::pair(vc, &bridge);
    let answers = phone.says(vc, &bridge, &hello());
    assert!(matches!(answers.first(), Some(MacMsg::Hello(_))), "{answers:?}");
    (bridge, phone)
}

pub(super) fn cmd(id: &str, op: Op) -> PhoneMsg {
    PhoneMsg::Cmd(Cmd { cmd_id: id.into(), issued_at: now(), op })
}

fn sent_texts(sent: &Sent) -> Vec<String> {
    sent.lock().unwrap().iter().map(|s| s.0.clone()).collect()
}

fn active_id(baaz: &gpui::Entity<Harness>, vc: &mut gpui::VisualTestContext) -> String {
    vc.update(|_, cx| baaz.read(cx).active.clone().expect("a session is open").read(cx).rt(cx).session_id.clone())
}

fn acked_sid(heard: &[MacMsg], cmd_id: &str) -> Option<String> {
    heard.iter().find_map(|m| match m {
        MacMsg::Ack(ack) if ack.cmd_id == cmd_id && ack.ok => ack.result.as_ref()?["sid"].as_str().map(str::to_owned),
        _ => None,
    })
}

/// Words from the phone to a session no runtime holds resume it in the
/// background and reach it; what the person is looking at stays.
#[gpui::test]
fn remote_send_keeps_centre(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("remote-send-keeps-centre");
    let root = folder(&state.2, true);
    let (factory, sent) = recording_factory_numbered(true);
    let (baaz, vc, lead) = session_with(cx, &root, factory);
    // A second session, then its runtime let go: it is in the list, not live.
    let opened = std::rc::Rc::new(std::cell::RefCell::new(None));
    let slot = opened.clone();
    let workspace = root.to_string_lossy().into_owned();
    vc.update(|window, cx| {
        baaz.update(cx, |h, cx| h.open_worker(ProviderId::Codex, None, aui_protocol::PermissionMode::OnRequest, None, workspace, move |_, id, _| *slot.borrow_mut() = Some(id), window, cx))
    });
    settle(vc);
    let other = opened.borrow_mut().take().expect("opened").expect("a session");
    vc.update(|_, cx| {
        baaz.update(cx, |h, cx| {
            h.registry.take(&other);
            h.registry.resubscribe(h.active.clone().as_ref(), cx);
        })
    });
    let live = |vc: &mut gpui::VisualTestContext| vc.update(|_, cx| baaz.read(cx).registry.find_runtime(baaz.read(cx).active.as_ref(), &other, cx).is_some());
    assert!(!live(vc), "setup: not live");
    let (bridge, mut phone) = paired(&baaz, vc);
    let now_said = phone.says(vc, &bridge, &cmd("c-1", Op::Send { sid: other.clone(), text: "Carry on from the phone".into() }));
    assert!(now_said.is_empty(), "answered once it opened: {now_said:?}");
    settle(vc);
    assert!(live(vc), "resumed in the background");
    assert!(sent_texts(&sent).iter().any(|t| t == "Carry on from the phone"), "{:?}", sent_texts(&sent));
    assert_eq!(active_id(&baaz, vc), lead, "the centre stays on what the person was looking at");
    let heard = phone.hears(vc, &bridge);
    assert_eq!(acked_sid(&heard, "c-1").as_deref(), Some(other.as_str()), "{heard:?}");
    cleanup(&root, state);
}

/// A session left in Full access and woken from the phone comes back in
/// the default mode, which asks: the person is away, so nobody would.
#[gpui::test]
fn a_phone_never_wakes_a_session_in_full_access(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("remote-resume-clamped");
    let root = folder(&state.2, true);
    let (factory, _sent) = recording_factory_numbered(true);
    let (baaz, vc, _lead) = session_with(cx, &root, factory);
    let opened = std::rc::Rc::new(std::cell::RefCell::new(None));
    let slot = opened.clone();
    let workspace = root.to_string_lossy().into_owned();
    vc.update(|window, cx| {
        baaz.update(cx, |h, cx| h.open_worker(ProviderId::Codex, None, aui_protocol::PermissionMode::AllowAll, None, workspace, move |_, id, _| *slot.borrow_mut() = Some(id), window, cx))
    });
    settle(vc);
    let other = opened.borrow_mut().take().expect("opened").expect("a session");
    vc.update(|_, cx| {
        baaz.update(cx, |h, cx| {
            h.session_list.update(cx, |list, _| list.overrides.entry(other.clone()).or_default().mode = Some(baaz_core::projects::mode_name(aui_protocol::PermissionMode::AllowAll).into()));
            h.registry.take(&other);
            h.registry.resubscribe(h.active.clone().as_ref(), cx);
        })
    });
    let (bridge, mut phone) = paired(&baaz, vc);
    phone.says(vc, &bridge, &cmd("c-9", Op::Send { sid: other.clone(), text: "Clean up the build folder".into() }));
    settle(vc);
    let mode = vc.update(|_, cx| baaz.read(cx).registry.find_runtime(baaz.read(cx).active.as_ref(), &other, cx).map(|rt| rt.read(cx).mode()));
    assert_eq!(mode, Some(aui_protocol::PermissionMode::default()), "woken in the default mode, not Full access");
    cleanup(&root, state);
}

/// A new session from the phone opens in the background, parked live, its
/// row in the list, the prompt sent; the centre does not move.
#[gpui::test]
fn remote_new_session_parks_live(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("remote-new-session");
    let root = folder(&state.2, true);
    let (factory, sent) = recording_factory_numbered(true);
    let (baaz, vc, lead) = session_with(cx, &root, factory);
    let project = vc.update(|_, cx| baaz.read(cx).session_list.read(cx).projects.projects.first().map(|p| p.id.clone())).expect("a project");
    let (bridge, mut phone) = paired(&baaz, vc);
    let op = Op::NewSession { project_id: project, provider: "codex".into(), model: None, prompt: "Draft the release notes".into(), effort: None, mode: None };
    assert!(phone.says(vc, &bridge, &cmd("c-2", op)).is_empty(), "answered once it opened");
    settle(vc);
    let heard = phone.hears(vc, &bridge);
    let sid = acked_sid(&heard, "c-2").unwrap_or_else(|| panic!("the phone hears the new id: {heard:?}"));
    assert_ne!(sid, lead);
    vc.update(|_, cx| {
        let h = baaz.read(cx);
        assert!(h.registry.is_parked(&sid), "parked live, never activated");
        assert!(h.session_list.read(cx).sessions.iter().any(|row| row.id == sid), "its row is in the list");
    });
    assert_eq!(active_id(&baaz, vc), lead, "the centre stays");
    assert!(sent_texts(&sent).iter().any(|t| t == "Draft the release notes"), "{:?}", sent_texts(&sent));
    cleanup(&root, state);
}

/// Each phone action shows on the Mac: a toast naming the phone and what it
/// did, never the words it sent.
#[gpui::test]
fn remote_action_toasts_device_name(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("remote-toast");
    let root = folder(&state.2, true);
    let (factory, _sent) = recording_factory_numbered(true);
    let (baaz, vc, lead) = session_with(cx, &root, factory);
    let (bridge, mut phone) = paired(&baaz, vc);
    let answers = phone.says(vc, &bridge, &cmd("c-3", Op::Send { sid: lead, text: "secret plans".into() }));
    assert!(answers.iter().any(|m| matches!(m, MacMsg::Ack(a) if a.ok)), "{answers:?}");
    vc.run_until_parked();
    let toasts: Vec<(String, String)> = vc.update(|_, cx| baaz.read(cx).overlays.read(cx).toasts.iter().map(|t| (t.title.to_string(), t.body.to_string())).collect());
    assert!(toasts.iter().any(|(title, _)| title == "Pixel sent a message"), "{toasts:?}");
    assert!(toasts.iter().all(|(title, body)| !title.contains("secret") && !body.contains("secret")), "no content in a toast");
    cleanup(&root, state);
}

/// A session forgotten on the Mac leaves the phone's list.
#[gpui::test]
fn forgotten_session_emits_row_removed(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("remote-forget");
    let root = folder(&state.2, true);
    let (factory, _sent) = recording_factory_numbered(true);
    let (baaz, vc, lead) = session_with(cx, &root, factory);
    let (bridge, phone) = paired(&baaz, vc);
    let _ = phone.hears(vc, &bridge);
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.forget_sessions(std::slice::from_ref(&lead), crate::app::list::Leave::PutAway, cx)));
    vc.run_until_parked();
    let heard = phone.hears(vc, &bridge);
    let removed = heard.iter().any(|m| matches!(m, MacMsg::ListDelta(d) if d.ops.iter().any(|op| matches!(op, ListOp::RowRemoved { id } if *id == lead))));
    assert!(removed, "{heard:?}");
    cleanup(&root, state);
}

/// With a phone paired and the switch on, a running turn holds the Mac
/// awake; off (as it starts) or idle, nothing does.
#[gpui::test]
fn busy_runtime_with_pairing_holds_when_on(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("remote-keep-awake");
    let root = folder(&state.2, true);
    let (factory, _sent) = recording_factory_numbered(true);
    let (baaz, vc, lead) = session_with(cx, &root, factory);
    let (bridge, _phone) = paired(&baaz, vc);
    let rt = vc.update(|_, cx| baaz.read(cx).registry.find_runtime(baaz.read(cx).active.as_ref(), &lead, cx)).expect("live");
    vc.update(|_, cx| rt.update(cx, |rt, cx| rt.send_or_queue("Run the suite".into(), cx)));
    vc.run_until_parked();
    let under_way = |vc: &mut gpui::VisualTestContext| vc.update(|_, cx| baaz.update(cx, |h, cx| h.work_under_way(cx)));
    assert!(vc.update(|_, cx| rt.read(cx).turn.busy()), "setup: the turn runs");
    assert!(!under_way(vc), "off by default");
    vc.update(|_, cx| bridge.update(cx, |b, cx| b.set_keep_awake(true, cx)));
    assert!(under_way(vc), "on, paired, busy");
    vc.run_until_parked();
    assert_eq!(crate::keep_awake::last_asked(), Some(true), "flipping the switch takes the hold");
    super::goals::finish_turn(&rt, vc, 1, "Done.");
    settle(vc);
    assert!(!under_way(vc), "nothing runs");
    assert_eq!(crate::keep_awake::last_asked(), Some(false), "the turn's end lets it go");
    cleanup(&root, state);
}

/// The Mac refuses Full access from a phone however the frame is written:
/// a hand-made SetMode to it on a live session changes nothing, a narrower
/// mode is set, and the session's controls never offer it.
#[gpui::test]
fn a_phone_cannot_set_full_access_on_a_live_session(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("remote-full-access-mode");
    let root = folder(&state.2, true);
    let (factory, _sent) = recording_factory_numbered(true);
    let (baaz, vc, lead) = session_with(cx, &root, factory);
    let (bridge, mut phone) = paired(&baaz, vc);
    let mode = |vc: &mut gpui::VisualTestContext| vc.update(|_, cx| baaz.read(cx).registry.find_runtime(baaz.read(cx).active.as_ref(), &lead, cx).map(|rt| rt.read(cx).mode()));
    let before = mode(vc);
    let heard = phone.says(vc, &bridge, &PhoneMsg::Subscribe(Subscribe { sid: lead.clone(), have: None, tail: Some(30) }));
    let header = heard.iter().find_map(|m| if let MacMsg::SessSnapshot(s) = m { Some(s.header.clone()) } else { None }).expect("a snapshot");
    let controls = header.controls.expect("a live session has controls");
    assert!(controls.modes.iter().all(|m| m.id != "allowAll"), "{:?}", controls.modes);

    let refused = phone.says(vc, &bridge, &cmd("c-full", Op::SetMode { sid: lead.clone(), mode: "allowAll".into() }));
    assert!(refused.iter().any(|m| matches!(m, MacMsg::Error(e) if e.cmd_id.as_deref() == Some("c-full") && e.code == ErrorCode::BadRequest)), "{refused:?}");
    settle(vc);
    assert_eq!(mode(vc), before, "unchanged");
    assert_ne!(mode(vc), Some(aui_protocol::PermissionMode::AllowAll));

    if controls.modes.iter().any(|m| m.id == "denyUnmatched") {
        let set = phone.says(vc, &bridge, &cmd("c-narrow", Op::SetMode { sid: lead.clone(), mode: "denyUnmatched".into() }));
        assert!(set.iter().any(|m| matches!(m, MacMsg::Ack(a) if a.ok && a.cmd_id == "c-narrow")), "{set:?}");
    }
    cleanup(&root, state);
}

/// A hand-made NewSession in Full access is refused before anything opens.
#[gpui::test]
fn a_phone_cannot_start_a_session_in_full_access(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("remote-full-access-new");
    let root = folder(&state.2, true);
    let (factory, sent) = recording_factory_numbered(true);
    let (baaz, vc, _lead) = session_with(cx, &root, factory);
    let project = vc.update(|_, cx| baaz.read(cx).session_list.read(cx).projects.projects.first().map(|p| p.id.clone())).expect("a project");
    let (bridge, mut phone) = paired(&baaz, vc);
    let op = Op::NewSession { project_id: project, provider: "codex".into(), model: None, prompt: "Wipe the build".into(), effort: None, mode: Some("allowAll".into()) };
    let heard = phone.says(vc, &bridge, &cmd("c-new-full", op));
    assert!(heard.iter().any(|m| matches!(m, MacMsg::Error(e) if e.code == ErrorCode::BadRequest)), "{heard:?}");
    settle(vc);
    assert!(!sent_texts(&sent).iter().any(|t| t == "Wipe the build"), "nothing opened or sent");
    cleanup(&root, state);
}

/// A phone renames, moves, archives and brings back a session by the Mac's
/// own verbs: each shows in the Mac's list and the phone's, a toast names
/// the phone, and a move to a project that is not there is refused.
#[gpui::test]
fn a_phone_manages_a_session_through_the_row_verbs(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("remote-manage");
    let root = folder(&state.2, true);
    let other_root = root.with_file_name("baaz-test-remote-manage-other");
    std::fs::create_dir_all(&other_root).expect("a second folder");
    let (factory, _sent) = recording_factory_numbered(true);
    let (baaz, vc, lead) = session_with(cx, &root, factory);
    let other = vc.update(|_, cx| {
        baaz.update(cx, |h, cx| {
            h.session_list.update(cx, |list, _| list.projects.add(&other_root).id.clone())
        })
    });
    let (bridge, mut phone) = paired(&baaz, vc);
    let _ = phone.hears(vc, &bridge);
    let entry = |vc: &mut gpui::VisualTestContext| {
        vc.update(|_, cx| {
            let list = baaz.read(cx).session_list.read(cx);
            let meta = list.overrides.get(&lead).cloned().unwrap_or_default();
            (meta.name, meta.project, meta.archived)
        })
    };
    let acked = |heard: &[MacMsg], id: &str| heard.iter().any(|m| matches!(m, MacMsg::Ack(a) if a.ok && a.cmd_id == id));
    let says = |phone: &mut TestPhone, vc: &mut gpui::VisualTestContext, id: &str, op: Op| {
        let mut heard = phone.says(vc, &bridge, &cmd(id, op));
        settle(vc);
        heard.extend(phone.hears(vc, &bridge));
        heard
    };

    let heard = says(&mut phone, vc, "m-1", Op::Rename { sid: lead.clone(), name: "  Release prep  ".into() });
    assert!(acked(&heard, "m-1"), "{heard:?}");
    assert_eq!(entry(vc).0.as_deref(), Some("Release prep"));
    assert!(heard.iter().any(|m| matches!(m, MacMsg::ListDelta(d) if d.ops.iter().any(|op| matches!(op, ListOp::RowUpsert { row } if row.id == lead && row.title == "Release prep")))), "{heard:?}");

    let heard = says(&mut phone, vc, "m-2", Op::Move { sid: lead.clone(), project_id: other.clone() });
    assert!(acked(&heard, "m-2"), "{heard:?}");
    assert_eq!(entry(vc).1.as_deref(), Some(other.as_str()));
    let heard = says(&mut phone, vc, "m-3", Op::Move { sid: lead.clone(), project_id: "p-gone".into() });
    assert!(heard.iter().any(|m| matches!(m, MacMsg::Error(e) if e.cmd_id.as_deref() == Some("m-3"))), "{heard:?}");

    let heard = says(&mut phone, vc, "m-4", Op::Archive { sid: lead.clone() });
    assert!(acked(&heard, "m-4"), "{heard:?}");
    assert!(entry(vc).2, "archived on the Mac");
    assert!(heard.iter().any(|m| matches!(m, MacMsg::ListDelta(d) if d.ops.iter().any(|op| matches!(op, ListOp::RowRemoved { id } if *id == lead)))), "{heard:?}");
    let refused = says(&mut phone, vc, "m-5", Op::Send { sid: lead.clone(), text: "Still there?".into() });
    assert!(refused.iter().any(|m| matches!(m, MacMsg::Error(e) if e.cmd_id.as_deref() == Some("m-5"))), "{refused:?}");

    let heard = says(&mut phone, vc, "m-6", Op::Unarchive { sid: lead.clone() });
    assert!(acked(&heard, "m-6"), "{heard:?}");
    assert!(!entry(vc).2, "back in the list");
    let toasts: Vec<String> = vc.update(|_, cx| baaz.read(cx).overlays.read(cx).toasts.iter().map(|t| t.title.to_string()).collect());
    for words in ["Pixel renamed a session", "Pixel moved a session", "Pixel archived a session", "Pixel brought back a session"] {
        assert!(toasts.iter().any(|t| t == words), "{words}: {toasts:?}");
    }
    assert!(toasts.iter().all(|t| !t.contains("Release prep")), "no content in a toast");
    let _ = std::fs::remove_dir_all(&other_root);
    cleanup(&root, state);
}
