//! docs/90 Stage 12: what an agent may start, wake and run without the
//! person, at the window.

use super::checkpoints::{cleanup, folder, session_with};
use super::undo::{pane_call, recording_factory_numbered, reply};
use super::*;
use crate::terminal::service::{AskKind, TerminalAsk};

type Typed = std::sync::mpsc::Receiver<Result<Option<futures::channel::oneshot::Sender<i32>>, String>>;

fn runtime_of(baaz: &Entity<Harness>, vc: &mut gpui::VisualTestContext, id: &str) -> Entity<crate::session::runtime::SessionRuntime> {
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.registry.find_runtime(h.active.as_ref(), id, cx))).expect("open")
}

/// docs/90 12.1 (A-01): a worker's first terminal command in Auto waits on a
/// card of its own, which marks its row Needs you; once the person allows
/// its lead's terminal, the worker's commands go through, its pushes do not.
#[gpui::test]
fn a_workers_terminal_command_follows_its_leads_answer(cx: &mut gpui::TestAppContext) {
    use aui_protocol::PermissionMode;
    let state = lane_state("terminal-ask");
    let root = folder(&state.2, true);
    let (factory, _sent) = recording_factory_numbered(true);
    let (baaz, vc, lead) = session_with(cx, &root, factory);
    vc.update(|_, cx| baaz.read(cx).active.clone().expect("open").update(cx, |view, cx| view.runtime().clone().update(cx, |rt, _| rt.set_mode_for_test(PermissionMode::OnRequest))));
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "delegate", serde_json::json!({"task": "Build it", "provider": "codex"})));
    assert_eq!(out["ok"], true, "{out}");
    vc.run_until_parked();
    let worker = vc.update(|_, cx| baaz.read(cx).registry.orchestra.workers.keys().next().cloned()).expect("a worker");
    let ask = |vc: &mut gpui::VisualTestContext, session: &str, kind: AskKind| -> Typed {
        let (tx, rx) = std::sync::mpsc::channel();
        let reply = Box::new(move |answer| drop(tx.send(answer)));
        vc.update(|_, cx| baaz.update(cx, |h, cx| h.terminal_ask(TerminalAsk { session: session.to_owned(), kind, command: "npm test".into(), reply }, cx)));
        vc.run_until_parked();
        rx
    };
    let pending = |vc: &mut gpui::VisualTestContext, id: &str| {
        let runtime = runtime_of(&baaz, vc, id);
        vc.update(|_, cx| runtime.read(cx).pending_external_approvals().iter().map(|ask| ask.0.clone()).collect::<Vec<_>>())
    };
    let waits = ask(vc, &worker, AskKind::Command);
    assert!(waits.try_recv().is_err(), "the worker's own card");
    assert_eq!((pending(vc, &worker).len(), pending(vc, &lead).len()), (1, 0), "asked where it was sent from");
    let needs = vc.update(|_, cx| baaz.read(cx).session_list.read(cx).sessions.iter().find(|row| row.id == worker).map(|row| row.session_state()));
    assert!(matches!(needs, Some(baaz_core::sidebar::SessionState::NeedsYou(_))), "{needs:?}");
    // The person allows the lead's terminal.
    let led = ask(vc, &lead, AskKind::Command);
    let id = pending(vc, &lead)[0].clone();
    let runtime = runtime_of(&baaz, vc, &lead);
    vc.update(|_, cx| runtime.update(cx, |rt, cx| rt.decide_approval(id, "session".into(), None, cx)));
    assert!(matches!(led.try_recv(), Ok(Ok(Some(_)))));
    assert!(matches!(ask(vc, &worker, AskKind::Command).try_recv(), Ok(Ok(None))), "the lead's answer covers it");
    assert!(ask(vc, &worker, AskKind::Push(provider::shell_guard::Push::Plain)).try_recv().is_err(), "a push is still asked about");
    // A session Baaz does not have open: refused, nothing typed.
    assert!(matches!(ask(vc, "s-nowhere", AskKind::Command).try_recv(), Ok(Err(_))));
    cleanup(&root, state);
}

fn refusal(out: &serde_json::Value) -> String {
    assert_eq!(out["ok"], false, "refused: {out}");
    out["error"]["error"].as_str().unwrap_or_default().to_owned()
}

pub(super) fn set_mode(baaz: &Entity<Harness>, vc: &mut gpui::VisualTestContext, id: &str, mode: aui_protocol::PermissionMode) {
    let runtime = runtime_of(baaz, vc, id);
    vc.update(|_, cx| runtime.update(cx, |rt, _| rt.set_mode_for_test(mode)));
}

/// docs/90 12.3 (A-03): a session an agent opened — with `session_new` or as
/// a worker, before this launch too — opens none of its own; one session
/// opens at most five an hour, each said in words the agent can act on.
#[gpui::test]
fn an_agent_opens_five_sessions_an_hour_and_they_open_none(cx: &mut gpui::TestAppContext) {
    let state = lane_state("session-fan-out");
    let root = folder(&state.2, true);
    let (factory, _sent) = recording_factory_numbered(true);
    let (baaz, vc, lead) = session_with(cx, &root, factory);
    let open = |vc: &mut gpui::VisualTestContext, by: &str, n: usize| {
        let out = reply(&pane_call(&baaz, vc, by, &root, "session_new", serde_json::json!({"prompt": format!("Part {n}"), "title": format!("part {n}")})));
        vc.run_until_parked();
        out
    };
    let child = open(vc, &lead, 1)["result"]["session"].as_str().expect("a session").to_owned();
    let why = refusal(&open(vc, &child, 1));
    assert!(why.starts_with("[too_deep]") && why.contains("do the work here"), "{why}");
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "delegate", serde_json::json!({"task": "Build it", "provider": "codex"})));
    assert_eq!(out["ok"], true, "{out}");
    vc.run_until_parked();
    let worker = vc.update(|_, cx| baaz.read(cx).registry.orchestra.workers.keys().next().cloned()).expect("a worker");
    assert!(refusal(&open(vc, &worker, 1)).starts_with("[too_deep]"));
    // Its task over, it is still a session an agent opened.
    vc.update(|_, cx| baaz.update(cx, |h, _| h.registry.orchestra.workers.clear()));
    assert!(refusal(&open(vc, &worker, 1)).starts_with("[too_deep]"));
    // A relaunch reads both from the database.
    vc.update(|_, cx| baaz.update(cx, |h, cx| {
        h.registry.orchestra.agent_opened.clear();
        h.load_branches(cx);
    }));
    super::orchestra::settle(vc);
    for opened in [&child, &worker] {
        assert!(refusal(&open(vc, opened, 1)).starts_with("[too_deep]"), "after a relaunch");
    }
    for n in 2..=crate::orchestra::OPENS_AN_HOUR {
        assert_eq!(open(vc, &lead, n)["ok"], true, "{n}");
    }
    let before = vc.update(|_, cx| baaz.read(cx).session_list.read(cx).sessions.len());
    let why = refusal(&open(vc, &lead, 6));
    assert!(why.starts_with("[wrong_state]") && why.contains("ask the person"), "{why}");
    assert_eq!(vc.update(|_, cx| baaz.read(cx).session_list.read(cx).sessions.len()), before, "nothing opened");
    cleanup(&root, state);
}

/// docs/90 12.3 (A-03): two sessions that answer each other, with new words
/// each time and every turn settled, stop at ten each way; so do two that
/// watch each other. What the person sends is never counted.
#[gpui::test]
fn two_sessions_answering_each_other_stop(cx: &mut gpui::TestAppContext) {
    let state = lane_state("session-loop");
    let root = folder(&state.2, true);
    let (factory, _sent) = recording_factory_numbered(true);
    let (baaz, vc, lead) = session_with(cx, &root, factory);
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "session_new", serde_json::json!({"prompt": "Deploy it", "title": "deploy"})));
    let other = out["result"]["session"].as_str().expect("a session").to_owned();
    vc.run_until_parked();
    // The person writes there as often as they like.
    let runtime = runtime_of(&baaz, vc, &other);
    for n in 0..20 {
        vc.update(|_, cx| runtime.update(cx, |rt, cx| rt.send_or_queue(format!("Mine {n}"), cx)));
    }
    let mut delivered = [0, 0];
    'talk: for round in 0..50 {
        for (side, (from, to)) in [(&lead, &other), (&other, &lead)].into_iter().enumerate() {
            let out = reply(&pane_call(&baaz, vc, from, &root, "session_send", serde_json::json!({"session": to, "text": format!("Round {round}, over to you.")})));
            vc.run_until_parked();
            if out["ok"] != true {
                let why = refusal(&out);
                assert!(why.contains("tell the person"), "{why}");
                break 'talk;
            }
            delivered[side] += 1;
            vc.update(|_, cx| baaz.update(cx, |h, cx| h.session_turn_settled(to, cx)));
        }
    }
    assert_eq!(delivered, [crate::orchestra::MESSAGES_AN_HOUR; 2]);
    // The same by watching: a notice wakes as a message does.
    vc.update(|_, cx| baaz.update(cx, |h, _| h.registry.orchestra.wakes.forget(|_| true)));
    let mut told = 0;
    for _ in 0..50 {
        let out = reply(&pane_call(&baaz, vc, &lead, &root, "session_watch", serde_json::json!({"sessions": [other], "notify": true})));
        if out["ok"] != true {
            break;
        }
        vc.update(|_, cx| baaz.update(cx, |h, cx| h.session_turn_settled(&other, cx)));
        told += 1;
    }
    assert_eq!(told, crate::orchestra::MESSAGES_AN_HOUR);
    cleanup(&root, state);
}

/// docs/90 12.3 (A-03): an agent wakes by itself only a session of its own
/// project that may do no more than it may. Anything else waits on a card in
/// the sending session — Deny sends nothing, Once sends this one, This
/// session the later ones to that session in that mode — and never becomes
/// its task.
#[gpui::test]
fn a_more_permitted_session_or_another_projects_is_the_persons_to_wake(cx: &mut gpui::TestAppContext) {
    use aui_protocol::PermissionMode::{AllowAll, DenyUnmatched, OnRequest, PromptUnmatched};
    let state = lane_state("session-wake");
    let root = folder(&state.2, true);
    let (factory, sent) = recording_factory_numbered(true);
    let (baaz, vc, lead) = session_with(cx, &root, factory);
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "session_new", serde_json::json!({"prompt": "Deploy it", "title": "deploy"})));
    let other = out["result"]["session"].as_str().expect("a session").to_owned();
    vc.run_until_parked();
    let got = |words: &str| sent.lock().expect("sent").iter().any(|s| s.0.contains(words));
    let ask = |vc: &mut gpui::VisualTestContext, words: &str| {
        let waits = pane_call(&baaz, vc, &lead, &root, "session_send", serde_json::json!({"session": other, "text": words}));
        vc.run_until_parked();
        waits
    };
    let card = |vc: &mut gpui::VisualTestContext| {
        let runtime = runtime_of(&baaz, vc, &lead);
        vc.update(|_, cx| runtime.read(cx).pending_external_approvals().first().map(|ask| ask.0.clone()))
    };
    let press = |vc: &mut gpui::VisualTestContext, choice: &str| {
        let id = card(vc).expect("a card in the sending session");
        let runtime = runtime_of(&baaz, vc, &lead);
        vc.update(|_, cx| runtime.update(cx, |rt, cx| rt.decide_approval(id, choice.into(), None, cx)));
        vc.run_until_parked();
    };
    set_mode(&baaz, vc, &lead, OnRequest);
    for mode in [OnRequest, PromptUnmatched, DenyUnmatched] {
        set_mode(&baaz, vc, &other, mode);
        assert_eq!(reply(&ask(vc, &format!("As you are, {mode:?}")))["ok"], true, "{mode:?}");
    }
    set_mode(&baaz, vc, &other, AllowAll);
    let waits = ask(vc, "Wipe the bucket");
    assert!(!got("Wipe the bucket"), "nothing before the person says so");
    press(vc, "deny");
    let why = refusal(&reply(&waits));
    assert!(why.starts_with("[more_permitted]") && why.contains("said no") && why.contains("nothing was sent"), "{why}");
    assert!(!got("Wipe the bucket"));
    let waits = ask(vc, "Ship it");
    press(vc, "once");
    assert_eq!(reply(&waits)["ok"], true);
    assert!(got("Ship it"));
    let waits = ask(vc, "And again");
    assert!(card(vc).is_some(), "Once is one message");
    press(vc, "session");
    assert_eq!(reply(&waits)["ok"], true);
    assert_eq!(reply(&ask(vc, "A third"))["ok"], true, "This session covers the next");
    // As a task it would take its lead's word.
    let why = refusal(&reply(&pane_call(&baaz, vc, &lead, &root, "session_watch", serde_json::json!({"sessions": [other]}))));
    assert!(why.starts_with("[more_permitted]"), "{why}");
    // Another project, whatever its mode, and whatever was allowed before.
    set_mode(&baaz, vc, &other, OnRequest);
    let away = state.2.join("away");
    std::fs::create_dir_all(&away).expect("a folder");
    let project = vc.update(|_, cx| baaz.update(cx, |h, cx| {
        let id = h.session_list.update(cx, |list, _| list.projects.add(&away).id.clone());
        h.set_override(&other, |meta| meta.project = Some(id.clone()), cx);
        id
    }));
    vc.run_until_parked();
    assert!(!project.is_empty());
    let waits = ask(vc, "Over there");
    assert!(card(vc).is_some() && !got("Over there"), "another project");
    // The turn ends first: the agent hears so, nothing is sent.
    let runtime = runtime_of(&baaz, vc, &lead);
    vc.update(|_, cx| runtime.update(cx, |rt, cx| rt.withdraw_turn_taps(cx)));
    vc.run_until_parked();
    assert!(refusal(&reply(&waits)).contains("nothing was sent"));
    assert!(!got("Over there"));
    // Closed, its stored mode and project decide.
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.close_view(&other, cx)));
    vc.run_until_parked();
    let _waits = ask(vc, "While you sleep");
    assert!(card(vc).is_some() && !got("While you sleep"), "a closed one is asked about before it is opened");
    cleanup(&root, state);
}

/// docs/90 12.3: the budget a lead names is at most a goal's own ceiling.
#[gpui::test]
fn a_delegated_budget_stops_at_the_goal_ceiling(cx: &mut gpui::TestAppContext) {
    let state = lane_state("delegate-budget");
    let root = folder(&state.2, true);
    let (factory, _sent) = recording_factory_numbered(true);
    let (baaz, vc, lead) = session_with(cx, &root, factory);
    let most = [provider::BillingMode::PerToken, provider::BillingMode::Subscription].map(baaz_core::goals::limits_for);
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "delegate", serde_json::json!({"task": "Read it", "provider": "codex", "role": "helper", "budget": {"tokens": 900_000_000_u64, "minutes": 4_294_967_400_u64}})));
    assert_eq!(out["ok"], true, "{out}");
    let task = super::orchestra::status_of(out["result"]["task"].as_str().expect("a task"));
    assert!(most.iter().any(|most| (most.tokens, most.minutes) == (task.budget.tokens, task.budget.minutes)), "{:?}", task.budget);
    assert_eq!(out["result"]["budget"]["tokens"], task.budget.tokens, "the lead is told: {out}");
    cleanup(&root, state);
}

/// docs/90 12.3: an hour is the last sixty minutes, and what did not happen
/// is not counted.
#[test]
fn an_hour_moves_with_the_clock() {
    let mut hourly = crate::orchestra::Hourly::<String>::default();
    let key = "s".to_owned();
    let minute = 60_000;
    for n in 0..3 {
        hourly.note(key.clone(), n * 10 * minute);
    }
    assert_eq!(hourly.room(&key, 3, 30 * minute), Err(30), "the first leaves in half an hour");
    assert_eq!(hourly.room(&key, 4, 30 * minute), Ok(()));
    assert_eq!(hourly.room(&key, 3, 60 * minute), Ok(()));
    assert_eq!(hourly.room(&key, 2, 60 * minute), Err(10));
    hourly.take_back(&key, 20 * minute);
    assert_eq!(hourly.room(&key, 2, 60 * minute), Ok(()));
    assert_eq!(hourly.room(&"another".to_owned(), 1, 0), Ok(()));
    hourly.forget(|key| key == "s");
    assert_eq!(hourly.room(&key, 1, 60 * minute), Ok(()));
}
