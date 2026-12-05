//! docs/90 6.9 (F-140): a session waiting on a question card carries the
//! needs-you mark and counts in "Needs you" from the moment the card is
//! asked until it is answered or its turn ends — live it showed nothing
//! while it waited, then turned amber after the answer and stayed so. A
//! peer's message to a session the person is not reading shows on the
//! default one-line row as the unread dot. Scripted provider only.

use super::checkpoints::{cleanup, folder, session_with};
use super::undo::{pane_call, recording_factory_numbered, reply};
use super::*;
use crate::sidebar::{NeedKind, SessionState};

/// The row's state, whether it draws the unread dot, and how many rows
/// the sidebar's "Needs you" counts.
fn row_of(baaz: &Entity<Harness>, vc: &mut gpui::VisualTestContext, id: &str) -> (SessionState, bool, usize) {
    vc.update(|_, cx| {
        let h = baaz.read(cx);
        let visible = h.visible_sessions(cx);
        let row = visible.iter().find(|r| r.id == id).cloned().expect("a visible row");
        let summary = crate::sidebar::SessionRow::summary(&row, baaz_core::clock::now_local());
        (row.session_state(), summary.unread, crate::attention::waiting(visible.iter()).len())
    })
}

fn event(vc: &mut gpui::VisualTestContext, runtime: &Entity<crate::session::SessionRuntime>, event: provider::ProviderEvent) {
    vc.update(|_, cx| runtime.update(cx, |rt, cx| rt.test_provider_event(event, cx)));
    vc.run_until_parked();
}

fn deltas(id: &str, deltas: Vec<aui::protocol::Delta>) -> provider::ProviderEvent {
    provider::ProviderEvent::Deltas { session_id: Some(id.to_owned()), deltas }
}

fn question(id: &str, answer: Option<aui::protocol::Answer>) -> aui::protocol::Block {
    aui::protocol::Block::Question {
        id: id.to_owned(),
        header: "Deploy".into(),
        prompt: "No deployment target is configured. How do you want to proceed?".into(),
        subtitle: String::new(),
        options: Vec::new(),
        multi: false,
        allow_other: true,
        answer,
        timeout_ms: None,
    }
}

#[gpui::test]
fn a_waiting_question_marks_its_row_until_answered_or_its_turn_ends(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("needs-you-question");
    let root = folder(&state.2, true);
    let (factory, _sent) = recording_factory_numbered(true);
    let (baaz, vc, lead) = session_with(cx, &root, factory);
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "session_new", serde_json::json!({"prompt": "Deploy the tally app", "title": "deploy"})));
    let deploy = out["result"]["session"].as_str().unwrap().to_owned();
    vc.run_until_parked();
    let runtime = vc.update(|_, cx| {
        let h = baaz.read(cx);
        h.registry.find_runtime(h.active.as_ref(), &deploy, cx).expect("deploy runs here")
    });
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.session_list.update(cx, |list, _| list.provider_sessions.get_mut(&deploy).expect("the record").turns = 1)));
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.merge_provider_rows(cx)));

    // A peer's message to a session nobody reads: the one-line row's dot.
    event(vc, &runtime, deltas(&deploy, vec![
        aui::protocol::Delta::TurnStarted { turn: aui::protocol::Turn::Assistant { id: "t-0".into(), blocks: Vec::new(), meta: aui::protocol::TurnMeta::default(), timestamp: None } },
        aui::protocol::Delta::TurnFinished { turn_id: "t-0".into(), meta: aui::protocol::TurnMeta::default() },
    ]));
    vc.update(|_, cx| baaz.update(cx, |h, cx| {
        h.session_list.update(cx, |list, _| list.sessions.iter_mut().filter(|r| r.id == deploy).for_each(|r| { r.running = false; r.unread = false; }));
        h.invalidate_list(cx);
    }));
    assert_eq!(row_of(&baaz, vc, &deploy), (SessionState::Idle, false, 0), "setup: an idle, read row");
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "session_send", serde_json::json!({"session": deploy, "text": "Committed bf35af7; deploy from there."})));
    assert_eq!(out["ok"], true, "{out}");
    vc.update(|_, cx| baaz.update(cx, |h, cx| {
        h.session_list.update(cx, |list, _| list.sessions.iter_mut().filter(|r| r.id == deploy).for_each(|r| r.running = false));
        h.invalidate_list(cx);
    }));
    let (_, dot, _) = row_of(&baaz, vc, &deploy);
    assert!(dot, "a peer's unread message draws the unread dot on the one-line row");

    // A question card is asked mid-turn: the row stands on it at once.
    event(vc, &runtime, provider::ProviderEvent::TurnRunning { session_id: deploy.clone(), turn_id: "t-1".into() });
    event(vc, &runtime, deltas(&deploy, vec![
        aui::protocol::Delta::TurnStarted { turn: aui::protocol::Turn::Assistant { id: "t-1".into(), blocks: Vec::new(), meta: aui::protocol::TurnMeta::default(), timestamp: None } },
        aui::protocol::Delta::BlockAdded { turn_id: "t-1".into(), block: question("ask-r1-0", None) },
    ]));
    event(vc, &runtime, provider::ProviderEvent::QuestionRaised { session_id: deploy.clone(), question_id: "ask-r1-0".into(), headline: "No deployment target is configured. How do you want to proceed?".into() });
    let (state_now, _, count) = row_of(&baaz, vc, &deploy);
    assert_eq!(state_now, SessionState::NeedsYou(NeedKind::Question), "the row needs you while the card waits");
    assert_eq!(count, 1, "and Needs you counts it");

    // Answered (the provider's echo settles the card): the mark goes while
    // the turn runs on — it is not left standing for the turn's end.
    event(vc, &runtime, deltas(&deploy, vec![aui::protocol::Delta::BlockUpdated {
        turn_id: "t-1".into(),
        block_index: 0,
        block: question("ask-r1-0", Some(aui::protocol::Answer { selected: Vec::new(), other: Some("Nothing for now".into()) })),
    }]));
    let (state_now, _, count) = row_of(&baaz, vc, &deploy);
    assert_eq!((state_now, count), (SessionState::Working, 0), "answered: working again, nothing waits");
    event(vc, &runtime, deltas(&deploy, vec![aui::protocol::Delta::TurnFinished { turn_id: "t-1".into(), meta: aui::protocol::TurnMeta::default() }]));
    let (state_now, _, count) = row_of(&baaz, vc, &deploy);
    assert!(!matches!(state_now, SessionState::NeedsYou(_)) && count == 0, "the finished turn leaves no mark: {state_now:?}");

    // A tap only (no card in the fold yet), then the turn ends unanswered:
    // the mark goes with the turn.
    event(vc, &runtime, provider::ProviderEvent::TurnRunning { session_id: deploy.clone(), turn_id: "t-2".into() });
    event(vc, &runtime, deltas(&deploy, vec![aui::protocol::Delta::TurnStarted { turn: aui::protocol::Turn::Assistant { id: "t-2".into(), blocks: Vec::new(), meta: aui::protocol::TurnMeta::default(), timestamp: None } }]));
    event(vc, &runtime, provider::ProviderEvent::QuestionRaised { session_id: deploy.clone(), question_id: "q-2".into(), headline: "Which region?".into() });
    assert_eq!(row_of(&baaz, vc, &deploy).0, SessionState::NeedsYou(NeedKind::Question));
    event(vc, &runtime, deltas(&deploy, vec![aui::protocol::Delta::TurnFinished { turn_id: "t-2".into(), meta: aui::protocol::TurnMeta::default() }]));
    let (state_now, _, count) = row_of(&baaz, vc, &deploy);
    assert!(!matches!(state_now, SessionState::NeedsYou(_)) && count == 0, "the turn ended: nothing waits any more: {state_now:?}");

    // F-338: a turn that ends on cards still waits on them, as one prompt of
    // two steps; a stopped one waits for nothing.
    for (turn, stopped) in [("t-3", false), ("t-4", true)] {
        event(vc, &runtime, provider::ProviderEvent::TurnRunning { session_id: deploy.clone(), turn_id: turn.into() });
        let mut blocks = vec![question(&format!("{turn}-a"), None), question(&format!("{turn}-b"), None)];
        if stopped {
            blocks.push(aui::protocol::Block::Marker { kind: aui::protocol::MarkerKind::TurnCancelled, text: "Stopped".into() });
        }
        let mut all = vec![aui::protocol::Delta::TurnStarted { turn: aui::protocol::Turn::Assistant { id: turn.into(), blocks: Vec::new(), meta: aui::protocol::TurnMeta::default(), timestamp: None } }];
        all.extend(blocks.into_iter().map(|block| aui::protocol::Delta::BlockAdded { turn_id: turn.into(), block }));
        all.push(aui::protocol::Delta::TurnFinished { turn_id: turn.into(), meta: aui::protocol::TurnMeta::default() });
        event(vc, &runtime, deltas(&deploy, all));
        let (state_now, _, count) = row_of(&baaz, vc, &deploy);
        assert_eq!((matches!(state_now, SessionState::NeedsYou(NeedKind::Question)), count), (!stopped, usize::from(!stopped)), "{turn}: {state_now:?}");
        let steps = vc.update(|_, cx| runtime.read(cx).wizards().len());
        assert_eq!(steps, if stopped { 0 } else { 2 }, "{turn}");
    }
    cleanup(&root, state);
}

/// F-339: a worker's command opened the terminal dock under its lead's
/// chat, empty, since the worker's tabs are its own folder's. The dock
/// opens for the chat in front only.
#[gpui::test]
fn the_terminal_opens_only_for_the_chat_in_front(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("terminal-front");
    let root = folder(&state.2, true);
    let (factory, _sent) = recording_factory_numbered(true);
    let (baaz, vc, lead) = session_with(cx, &root, factory);
    let open = |vc: &mut gpui::VisualTestContext, id: &str| {
        vc.update(|_, cx| {
            crate::layout::Layout::update(cx, |layout| layout.terminal_open = false);
            baaz.update(cx, |h, cx| h.reveal_terminal_for_agent(Some(id), cx));
            crate::layout::Layout::get(cx).terminal_open
        })
    };
    assert!(!open(vc, "a-worker"), "another session's run leaves this chat's dock shut");
    assert!(open(vc, &lead), "the chat in front shows its own");
}
