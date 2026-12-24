//! Window tests for what an agent can start, wake or run without approval.

use super::checkpoints::{cleanup, folder, session_with};
use super::undo::{pane_call, recording_factory_numbered, reply};
use super::*;
use crate::terminal::service::{AskKind, Runs, TerminalAsk};

type Typed = std::sync::mpsc::Receiver<Result<(), String>>;

/// A worker's first terminal command in Auto waits on a
/// card of its own, which marks its row Needs you; once the person allows
/// its lead's terminal, the worker's commands go through, its pushes do not.
#[gpui::test]
fn a_workers_terminal_command_follows_its_leads_answer(cx: &mut gpui::TestAppContext) {
    use aui_protocol::PermissionMode;
    let state = hermetic_state("terminal-ask");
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
        vc.update(|_, cx| baaz.update(cx, |h, cx| h.terminal_ask(TerminalAsk { session: session.to_owned(), kind, command: "npm test".into(), runs: Runs::Terminal, reply }, cx)));
        vc.run_until_parked();
        rx
    };
    let pending = |vc: &mut gpui::VisualTestContext, id: &str| {
        let runtime = runtime_by_id(&baaz, vc, id);
        vc.update(|_, cx| runtime.read(cx).asks.pending_external_approvals().iter().map(|ask| ask.0.clone()).collect::<Vec<_>>())
    };
    let waits = ask(vc, &worker, AskKind::Command);
    assert!(waits.try_recv().is_err(), "the worker's own card");
    assert_eq!((pending(vc, &worker).len(), pending(vc, &lead).len()), (1, 0), "asked where it was sent from");
    let needs = vc.update(|_, cx| baaz.read(cx).session_list.read(cx).sessions.iter().find(|row| row.id == worker).map(|row| row.session_state()));
    assert!(matches!(needs, Some(baaz_core::sidebar::SessionState::NeedsYou(_))), "{needs:?}");
    // The person allows the lead's terminal.
    let led = ask(vc, &lead, AskKind::Command);
    let id = pending(vc, &lead)[0].clone();
    let runtime = runtime_by_id(&baaz, vc, &lead);
    vc.update(|_, cx| runtime.update(cx, |rt, cx| rt.decide(id, "session".into(), None, cx)));
    assert!(matches!(led.try_recv(), Ok(Ok(()))));
    assert!(matches!(ask(vc, &worker, AskKind::Command).try_recv(), Ok(Ok(()))), "the lead's answer covers it");
    assert!(ask(vc, &worker, AskKind::Push(provider::shell_guard::Push::Plain)).try_recv().is_err(), "a push is still asked about");
    // A session Baaz does not have open: refused, nothing typed.
    assert!(matches!(ask(vc, "s-nowhere", AskKind::Command).try_recv(), Ok(Err(_))));
    cleanup(&root, state);
}

/// A lead is not put away from over a worker at work.
#[gpui::test]
fn a_lead_is_not_archived_or_deleted_while_its_worker_works(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("archive-lead");
    let root = folder(&state.2, true);
    let (factory, _sent) = recording_factory_numbered(true);
    let (baaz, vc, lead) = session_with(cx, &root, factory);
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "delegate", serde_json::json!({"task": "Build it", "provider": "codex"})));
    assert_eq!(out["ok"], true, "{out}");
    vc.run_until_parked();
    let worker = vc.update(|_, cx| baaz.read(cx).registry.orchestra.workers.keys().next().cloned()).expect("a worker");
    let runtime = runtime_by_id(&baaz, vc, &worker);
    assert!(vc.update(|_, cx| runtime.read(cx).turn.busy()), "its brief runs");
    let archived = |vc: &mut gpui::VisualTestContext| {
        vc.update(|_, cx| {
            baaz.update(cx, |h, cx| h.archive_session(lead.clone(), None, cx));
            baaz.read(cx).session_list.read(cx).overrides.get(&lead).is_some_and(|meta| meta.archived)
        })
    };
    assert!(!archived(vc), "held, with a word");
    assert!(vc.update(|_, cx| baaz.read(cx).overlays.read(cx).toasts.iter().any(|toast| toast.title.contains("worker is still working"))));
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.confirm_delete_dialog(Some(lead.clone()), window, cx)));
    assert!(vc.update(|_, cx| baaz.read(cx).session_list.read(cx).provider_sessions.contains_key(&lead)), "nor deleted");
    let done = provider::ProviderEvent::TurnSettled { session_id: worker.clone(), turn_id: "t-1".into(), outcome: provider::facts::TurnOutcome::Completed };
    vc.update(|_, cx| runtime.update(cx, |rt, cx| rt.fold_provider_events(vec![done], cx)));
    assert!(archived(vc), "once it is done");
    cleanup(&root, state);
}

fn refusal(out: &serde_json::Value) -> String {
    assert_eq!(out["ok"], false, "refused: {out}");
    out["error"]["error"].as_str().unwrap_or_default().to_owned()
}

pub(super) fn set_mode(baaz: &Entity<Harness>, vc: &mut gpui::VisualTestContext, id: &str, mode: aui_protocol::PermissionMode) {
    let runtime = runtime_by_id(baaz, vc, id);
    vc.update(|_, cx| runtime.update(cx, |rt, _| rt.set_mode_for_test(mode)));
}

/// A session an agent opened — with `session_new` or as
/// a worker, before this launch too — opens none of its own; one session
/// opens at most five an hour, each said in words the agent can act on.
#[gpui::test]
fn an_agent_opens_five_sessions_an_hour_and_they_open_none(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("session-fan-out");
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

/// Two sessions that answer each other, with new words
/// each time and every turn settled, stop at ten each way; so do two that
/// watch each other. What the person sends is never counted.
#[gpui::test]
fn two_sessions_answering_each_other_stop(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("session-loop");
    let root = folder(&state.2, true);
    let (factory, _sent) = recording_factory_numbered(true);
    let (baaz, vc, lead) = session_with(cx, &root, factory);
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "session_new", serde_json::json!({"prompt": "Deploy it", "title": "deploy"})));
    let other = out["result"]["session"].as_str().expect("a session").to_owned();
    vc.run_until_parked();
    // The person writes there as often as they like.
    let runtime = runtime_by_id(&baaz, vc, &other);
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

/// An agent wakes by itself only a session of its own
/// project that may do no more than it may. Anything else waits on a card in
/// the sending session — Deny sends nothing, Once sends this one, This
/// session the later ones to that session in that mode — and never becomes
/// its task.
#[gpui::test]
fn a_more_permitted_session_or_another_projects_is_the_persons_to_wake(cx: &mut gpui::TestAppContext) {
    use aui_protocol::PermissionMode::{AllowAll, DenyUnmatched, OnRequest, PromptUnmatched};
    let state = hermetic_state("session-wake");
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
        let runtime = runtime_by_id(&baaz, vc, &lead);
        vc.update(|_, cx| runtime.read(cx).asks.pending_external_approvals().first().map(|ask| ask.0.clone()))
    };
    let press = |vc: &mut gpui::VisualTestContext, choice: &str| {
        let id = card(vc).expect("a card in the sending session");
        let runtime = runtime_by_id(&baaz, vc, &lead);
        vc.update(|_, cx| runtime.update(cx, |rt, cx| rt.decide(id, choice.into(), None, cx)));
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
    let runtime = runtime_by_id(&baaz, vc, &lead);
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

/// The budget a lead names is at most what a task may have on that billing.
#[gpui::test]
fn a_delegated_budget_stops_at_the_goal_ceiling(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("delegate-budget");
    let root = folder(&state.2, true);
    let (factory, _sent) = recording_factory_numbered(true);
    let (baaz, vc, lead) = session_with(cx, &root, factory);
    let most = [provider::BillingMode::PerToken, provider::BillingMode::Subscription].map(baaz_core::tasks::Budget::most);
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "delegate", serde_json::json!({"task": "Read it", "provider": "codex", "role": "helper", "budget": {"tokens": 900_000_000_u64, "minutes": 4_294_967_400_u64}})));
    assert_eq!(out["ok"], true, "{out}");
    let task = super::orchestra::status_of(out["result"]["task"].as_str().expect("a task"));
    assert!(most.iter().any(|most| (most.tokens, most.minutes) == (task.budget.tokens, task.budget.minutes)), "{:?}", task.budget);
    assert_eq!(out["result"]["budget"]["tokens"], task.budget.tokens, "the lead is told: {out}");
    cleanup(&root, state);
}

/// An hour is the last sixty minutes, and what did not happen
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

pub(super) fn cards(baaz: &Entity<Harness>, vc: &mut gpui::VisualTestContext, id: &str) -> Vec<(String, String)> {
    let runtime = runtime_by_id(baaz, vc, id);
    vc.update(|_, cx| runtime.read(cx).asks.pending_external_approvals().iter().map(|ask| (ask.0.clone(), ask.1.clone())).collect())
}

pub(super) fn answer(baaz: &Entity<Harness>, vc: &mut gpui::VisualTestContext, id: &str, choice: &str) {
    let card = cards(baaz, vc, id).first().cloned().expect("a card").0;
    let runtime = runtime_by_id(baaz, vc, id);
    vc.update(|_, cx| runtime.update(cx, |rt, cx| rt.decide(card, choice.into(), None, cx)));
    vc.run_until_parked();
}

/// A check an agent supplies is asked about where it was
/// supplied, before any task is made — and the call says so at once, the
/// agent hearing the rest once they answer (plan 101 F3) — as a terminal command is, so a push in
/// it has a push's card, an install is refused, and "This session" is one
/// answer for both — and runs for that task without asking again. Full
/// access asks nothing, and a check nobody runs is not asked about.
#[gpui::test]
fn a_check_an_agent_supplies_asks_like_a_terminal_command(cx: &mut gpui::TestAppContext) {
    use aui_protocol::PermissionMode::{AllowAll, OnRequest};
    let state = hermetic_state("agent-check");
    let root = folder(&state.2, true);
    let (factory, sent) = recording_factory_numbered(true);
    let (baaz, vc, lead) = session_with(cx, &root, factory);
    set_mode(&baaz, vc, &lead, OnRequest);
    let marker = state.2.join("check-ran");
    let check = format!("echo x >> '{}'", marker.display());
    let delegate = |vc: &mut gpui::VisualTestContext, check: &str, role: &str| {
        let waits = pane_call(&baaz, vc, &lead, &root, "delegate", serde_json::json!({"task": "Build it", "provider": "codex", "role": role, "check": check}));
        vc.run_until_parked();
        waits
    };
    let tasks = || crate::db::call(crate::db::path(), |db| crate::db::tasks::load_all(&db.conn).unwrap().len()).unwrap();
    // What the call says while the card is up, then what the agent is told.
    let asked = |out: serde_json::Value| assert!(out["result"]["waiting_for_you"].as_str().unwrap_or_default().contains("agree to the check"), "{out}");
    let told = |vc: &mut gpui::VisualTestContext, tool: &str| {
        super::orchestra::settle(vc);
        let sent = sent.lock().unwrap();
        let last = sent.iter().rev().map(|s| s.0.clone()).find(|t| t.contains(&format!("The {tool} that waited for the person")));
        last.unwrap_or_else(|| panic!("{tool}: nothing told: {sent:#?}"))
    };
    asked(reply(&delegate(vc, &check, "writer")));
    assert_eq!((cards(&baaz, vc, &lead).len(), tasks()), (1, 0), "asked before anything is made");
    super::orchestra::end_turn(&baaz, vc, &lead);
    assert_eq!(cards(&baaz, vc, &lead).len(), 1, "the card outlives the turn that asked");
    answer(&baaz, vc, &lead, "deny");
    let why = told(vc, "delegate");
    assert!(why.contains("said no") && why.contains("no task was made"), "{why}");
    assert_eq!(tasks(), 0);
    // Installs: refused, nobody asked.
    let why = refusal(&reply(&delegate(vc, "true && claude --debug plugin install x", "writer")));
    assert!(why.contains("skills_add") && cards(&baaz, vc, &lead).is_empty(), "{why}");
    // A reviewer's is never run.
    assert_eq!(reply(&delegate(vc, &check, "reviewer"))["ok"], true);
    // Once: for this task, however often it runs.
    asked(reply(&delegate(vc, &check, "writer")));
    answer(&baaz, vc, &lead, "once");
    let out = told(vc, "delegate");
    assert!(!marker.exists(), "agreed to, not run yet");
    let task = serde_json::from_str::<serde_json::Value>(&out[out.find('{').expect("its answer")..]).unwrap()["task"].as_str().expect("a task").to_owned();
    let worker = super::orchestra::worker_of(&baaz, vc, &task);
    super::orchestra::commit_in(super::orchestra::status_of(&task).worktree.as_deref().expect("a worktree"), "a.txt", "a");
    let out = reply(&pane_call(&baaz, vc, &worker, &root, "report", serde_json::json!({"result": "done"})));
    assert_eq!(out["ok"], true, "{out}");
    super::orchestra::settle(vc);
    assert_eq!(super::orchestra::status_of(&task).status, baaz_core::tasks::Status::Passed);
    assert!(marker.exists() && cards(&baaz, vc, &lead).is_empty(), "run, unasked");
    // Once was that task's; another asks, by session_watch too.
    asked(reply(&delegate(vc, &check, "writer")));
    assert_eq!(cards(&baaz, vc, &lead).len(), 1);
    answer(&baaz, vc, &lead, "deny");
    assert!(told(vc, "delegate").contains("said no"));
    let peer = reply(&pane_call(&baaz, vc, &lead, &root, "session_new", serde_json::json!({"prompt": "Look", "title": "peer"})))["result"]["session"].as_str().expect("a session").to_owned();
    vc.run_until_parked();
    let before = tasks();
    let watch = |vc: &mut gpui::VisualTestContext, check: &str| {
        let waits = pane_call(&baaz, vc, &lead, &root, "session_watch", serde_json::json!({"sessions": [peer], "check": check}));
        vc.run_until_parked();
        waits
    };
    asked(reply(&watch(vc, "make check")));
    assert_eq!((cards(&baaz, vc, &lead).len(), tasks()), (1, before));
    // This session is the terminal's too, and frees no push.
    answer(&baaz, vc, &lead, "session");
    assert!(told(vc, "session_watch").contains("\"watching\""));
    let runtime = runtime_by_id(&baaz, vc, &lead);
    assert!(vc.update(|_, cx| runtime.read(cx).asks.allows_terminal()));
    asked(reply(&watch(vc, "make check && git push --force")));
    assert!(cards(&baaz, vc, &lead)[0].1.contains("remote"), "a push's card: {:?}", cards(&baaz, vc, &lead));
    answer(&baaz, vc, &lead, "deny");
    assert!(told(vc, "session_watch").contains("said no"));
    // Full access.
    set_mode(&baaz, vc, &lead, AllowAll);
    assert_eq!(reply(&watch(vc, "git push"))["ok"], true, "asks nothing");
    cleanup(&root, state);
}

/// A check `.baaz/project.toml` declares where the
/// work is — the worker could have written it — is shown to the person once,
/// in the lead, in any mode; unagreed it does not run and the task says why;
/// agreed it runs unasked until it changes.
#[gpui::test]
fn a_declared_check_is_agreed_to_once_and_again_when_it_changes(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("declared-check");
    let root = folder(&state.2, true);
    let (factory, _sent) = recording_factory_numbered(true);
    let (baaz, vc, lead) = session_with(cx, &root, factory);
    set_mode(&baaz, vc, &lead, aui_protocol::PermissionMode::AllowAll);
    let marker = state.2.join("declared-ran");
    let runs = || std::fs::read_to_string(&marker).unwrap_or_default().lines().map(str::to_owned).collect::<Vec<_>>();
    // A worker that writes `says` as the project's check and reports.
    let work = |vc: &mut gpui::VisualTestContext, says: &str| {
        let out = reply(&pane_call(&baaz, vc, &lead, &root, "delegate", serde_json::json!({"task": "Build it", "provider": "codex"})));
        let task = out["result"]["task"].as_str().expect("a task").to_owned();
        super::orchestra::settle(vc);
        let folder = super::orchestra::status_of(&task).worktree.expect("a worktree");
        std::fs::create_dir_all(std::path::Path::new(&folder).join(".baaz")).expect("a folder");
        super::orchestra::commit_in(&folder, ".baaz/project.toml", &format!("check = \"echo {says} >> '{}'\"\n", marker.display()));
        let worker = super::orchestra::worker_of(&baaz, vc, &task);
        assert_eq!(reply(&pane_call(&baaz, vc, &worker, &root, "report", serde_json::json!({"result": "done"})))["ok"], true);
        super::orchestra::settle(vc);
        task
    };
    use baaz_core::tasks::Status;
    let first = work(vc, "one");
    assert_eq!(cards(&baaz, vc, &lead).len(), 1, "asked in the lead, in Full access too");
    let runtime = runtime_by_id(&baaz, vc, &lead);
    let answers = vc.update(|_, cx| runtime.read(cx).asks.pending_answers());
    assert_eq!(answers, [provider::ApprovalAnswer::AlwaysHere, provider::ApprovalAnswer::Deny], "a yes that is kept is not called Once");
    answer(&baaz, vc, &lead, "deny");
    super::orchestra::settle(vc);
    let task = super::orchestra::status_of(&first);
    assert_eq!(task.status, Status::NeedsYou);
    assert!(task.verdict.expect("a verdict")["environment"].as_str().unwrap_or_default().contains("has not agreed"));
    assert!(runs().is_empty());
    let second = work(vc, "one");
    answer(&baaz, vc, &lead, "once");
    super::orchestra::settle(vc);
    assert_eq!((super::orchestra::status_of(&second).status, runs()), (Status::Passed, vec!["one".to_owned()]));
    let third = work(vc, "one");
    assert_eq!((super::orchestra::status_of(&third).status, runs().len(), cards(&baaz, vc, &lead).len()), (Status::Passed, 2, 0), "agreed to");
    work(vc, "two");
    assert_eq!((runs().len(), cards(&baaz, vc, &lead).len()), (2, 1), "changed: asked again");
    cleanup(&root, state);
}

/// Plan 100 §8: a writer's worktree's setup runs to its end before its
/// worker opens. One the person has not agreed to is asked on the lead's
/// card (never a dialog another dialog can skip); agreed once, the next
/// worktree runs it unasked. A no starts the worker without it, and the
/// task says why, for its verdict.
#[gpui::test]
fn a_worker_opens_only_after_its_worktrees_setup(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("setup-before-worker");
    let root = folder(&state.2, true);
    let declare = |setup: &str| {
        std::fs::create_dir_all(root.join(".baaz")).expect("a folder");
        std::fs::write(root.join(".baaz/project.toml"), format!("setup = \"{setup}\"\n")).expect("toml");
        super::checkpoints::git(&root, &["add", "-A"]);
        super::checkpoints::git(&root, &["commit", "-qm", "setup"]);
    };
    declare("sleep 0.3; touch set-up");
    let (factory, _sent) = recording_factory_numbered(true);
    let (baaz, vc, lead) = session_with(cx, &root, factory);
    let worker = |vc: &mut gpui::VisualTestContext, task: &str| {
        vc.update(|_, cx| baaz.read(cx).registry.orchestra.workers.iter().find(|(_, t)| t.as_str() == task).map(|(w, _)| w.clone()))
    };
    let delegate = |vc: &mut gpui::VisualTestContext| {
        let out = reply(&pane_call(&baaz, vc, &lead, &root, "delegate", serde_json::json!({"task": "Build it", "provider": "codex"})));
        out["result"]["task"].as_str().expect("a task").to_owned()
    };
    // Waits for the worker, and says whether its setup had run by then.
    let opened = |vc: &mut gpui::VisualTestContext, task: &str| -> bool {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while worker(vc, task).is_none() {
            assert!(std::time::Instant::now() < deadline, "the worker of {task} never opened");
            vc.run_until_parked();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let folder = super::orchestra::status_of(task).worktree.expect("a worktree");
        std::path::Path::new(&folder).join("set-up").exists()
    };
    let first = delegate(vc);
    super::orchestra::settle(vc);
    assert_eq!(cards(&baaz, vc, &lead).len(), 1, "asked on the lead's card");
    assert!(worker(vc, &first).is_none(), "the worker waits for the answer");
    answer(&baaz, vc, &lead, "once");
    assert!(opened(vc, &first), "setup had run when the worker opened");
    assert_eq!(super::orchestra::status_of(&first).setup_problem, None);
    let second = delegate(vc);
    assert!(opened(vc, &second), "agreed once for the project: it ran, unasked, before the worker");
    assert!(cards(&baaz, vc, &lead).is_empty());
    declare("touch other");
    let third = delegate(vc);
    super::orchestra::settle(vc);
    assert_eq!(cards(&baaz, vc, &lead).len(), 1, "changed: asked again");
    answer(&baaz, vc, &lead, "deny");
    assert!(!opened(vc, &third), "a no starts the worker without its setup");
    let problem = super::orchestra::status_of(&third).setup_problem.unwrap_or_default();
    assert!(problem.contains("did not agree") && problem.contains("touch other"), "{problem}");
    cleanup(&root, state);
}

/// A session an agent opened opens another in a turn the
/// person's own message started there, and in no other: not a wake, another
/// session's message, a goal's turn, or one the provider started itself,
/// whatever joins it later. The hour's limit counts them.
#[gpui::test]
fn an_opened_session_opens_another_when_the_person_asks_there(cx: &mut gpui::TestAppContext) {
    use aui_protocol::{Delta, Turn, TurnMeta};
    let state = hermetic_state("person-asks-there");
    let root = folder(&state.2, true);
    let (factory, _sent) = recording_factory_numbered(true);
    let (baaz, vc, lead) = session_with(cx, &root, factory);
    let child = reply(&pane_call(&baaz, vc, &lead, &root, "session_new", serde_json::json!({"prompt": "Look", "title": "child"})))["result"]["session"].as_str().expect("a session").to_owned();
    vc.run_until_parked();
    let runtime = runtime_by_id(&baaz, vc, &child);
    let fold = |vc: &mut gpui::VisualTestContext, deltas: Vec<Delta>| {
        let session_id = Some(child.clone());
        vc.update(|_, cx| runtime.update(cx, |rt, cx| rt.fold_provider_events(vec![provider::ProviderEvent::Deltas { session_id, deltas }], cx)));
        vc.run_until_parked();
    };
    let user = |id: &str, text: &str| Delta::TurnStarted { turn: Turn::User { id: id.into(), text: text.into(), attachments: Vec::new(), mentions: Vec::new(), timestamp: None } };
    let agent = |id: &str| Delta::TurnStarted { turn: Turn::Assistant { id: id.into(), blocks: Vec::new(), meta: TurnMeta::default(), timestamp: None } };
    let open = |vc: &mut gpui::VisualTestContext| {
        let out = reply(&pane_call(&baaz, vc, &child, &root, "session_new", serde_json::json!({"prompt": "Part", "title": "part"})));
        vc.run_until_parked();
        out
    };
    let session = baaz_core::origin::from_session("lead", &lead, "Open three more.");
    // The turn its prompt started, echoed and over.
    fold(vc, vec![user("echo", &session), agent("turn-echo"), Delta::TurnFinished { turn_id: "turn-echo".into(), meta: TurnMeta::default() }]);
    let starts: Vec<(&str, Option<String>, bool)> = vec![
        ("the person", Some("Open a session for the docs.".into()), true),
        ("another session", Some(session.clone()), false),
        ("its lead", Some(baaz_core::origin::from_lead(&lead, "Open three more.")), false),
        ("a watch's notice", Some(baaz_core::origin::from_baaz("\"x\" finished.")), false),
        ("a goal", Some("Keep going until the goal is met: all done".into()), false),
        ("the provider itself", None, false),
        ("the person again", Some("And one for the tests.".into()), true),
    ];
    for (n, (who, text, may)) in starts.into_iter().enumerate() {
        let id = format!("turn-{n}");
        let mut deltas: Vec<Delta> = text.iter().map(|text| user(&format!("user-{n}"), text)).collect();
        deltas.push(agent(&id));
        deltas.push(Delta::BlockAdded { turn_id: id.clone(), block: aui_protocol::Block::Text { text: "Right.".into(), streaming: false } });
        fold(vc, deltas);
        // Someone else joins it: whose turn it is stays.
        fold(vc, vec![user(&format!("joined-{n}"), if may { &session } else { "Yes, go on." })]);
        let out = open(vc);
        assert_eq!(out["ok"], may, "{who}: {out}");
        fold(vc, vec![agent(&format!("{id}-after")), Delta::TurnFinished { turn_id: format!("{id}-after"), meta: TurnMeta::default() }, Delta::TurnFinished { turn_id: id, meta: TurnMeta::default() }]);
        assert_eq!(open(vc)["ok"], false, "{who}: no turn runs");
    }
    // The hour counts them.
    fold(vc, vec![user("user-x", "Open many."), agent("turn-x")]);
    let opened = (0..10).take_while(|_| open(vc)["ok"] == true).count();
    assert_eq!(opened, crate::orchestra::OPENS_AN_HOUR - 2);
    assert!(refusal(&open(vc)).contains("in the last hour"));
    cleanup(&root, state);
}

/// A session an agent starts cannot push without the card its parent's
/// push would need: from a Codex lead in Auto (where a push asks), a Muse
/// session or worker (whose Auto pushes unasked) starts in Muse's Ask, and
/// one in Full access stays Full access.
#[gpui::test]
fn an_agent_started_session_pushes_only_as_its_parent_could(cx: &mut gpui::TestAppContext) {
    use aui_protocol::PermissionMode::{AllowAll, OnRequest, PromptUnmatched};
    let state = hermetic_state("push-guard");
    let root = folder(&state.2, true);
    let (factory, _sent) = recording_factory_numbered(true);
    let (baaz, vc, lead) = session_with(cx, &root, factory);
    let mode_of = |vc: &mut gpui::VisualTestContext, id: &str| {
        let runtime = runtime_by_id(&baaz, vc, id);
        vc.update(|_, cx| runtime.read(cx).mode())
    };
    set_mode(&baaz, vc, &lead, OnRequest);
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "session_new", serde_json::json!({"prompt": "Push the branch", "title": "pusher", "provider": "muse"})));
    let opened = out["result"]["session"].as_str().unwrap_or_else(|| panic!("a session: {out}")).to_owned();
    vc.run_until_parked();
    assert_eq!(mode_of(vc, &opened), PromptUnmatched, "Muse's Auto pushes unasked: it starts in Ask");
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "delegate", serde_json::json!({"task": "Push the branch", "provider": "muse", "role": "writer"})));
    assert_eq!(out["ok"], true, "{out}");
    vc.run_until_parked();
    let worker = vc.update(|_, cx| baaz.read(cx).registry.orchestra.workers.keys().next().cloned()).expect("a worker");
    assert_eq!(mode_of(vc, &worker), PromptUnmatched, "the worker too");
    // A lead in Full access pushes unasked itself: nothing to guard.
    set_mode(&baaz, vc, &lead, AllowAll);
    vc.update(|_, cx| baaz.update(cx, |h, _| h.registry.orchestra.opens.forget(|_| true)));
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "session_new", serde_json::json!({"prompt": "Push it", "title": "free", "provider": "muse"})));
    let free = out["result"]["session"].as_str().unwrap_or_else(|| panic!("a session: {out}")).to_owned();
    vc.run_until_parked();
    assert_eq!(mode_of(vc, &free), AllowAll);
    cleanup(&root, state);
}
