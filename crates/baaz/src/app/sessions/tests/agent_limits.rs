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
