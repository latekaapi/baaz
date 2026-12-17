//! Change detection by turn hash (spec §1.2): the bridge never calls the
//! view's `take_dirty`; it re-projects the last turns (plus any turn holding a
//! pending card) and emits upserts only for turns whose projection changed.
//! One tick over a 300-turn session stays within 2 ms.

use std::time::{Duration, Instant};

use aui_protocol::{
    ActivityState, ApprovalScope, ApprovalState, Block, PermissionMode, Provider, Session, ToolBody, ToolCall,
    ToolKind, ToolStatus, Turn, TurnMeta,
};
use baaz_remote::changes::{TurnTracker, QUICK_TAIL, TICK_BUDGET};
use baaz_remote::wire::SessOp;

const PARAGRAPHS: [&str; 4] = [
    "Address validation now branches per country, with the CA and GB rules covered by focused tests.",
    "The checkout form keeps its layout: the toolbar stays above the turn and never shifts it.",
    "Shell output folds after six lines, with the overflow count on the fold row.",
    "Backfill pages oldest-first through `view/page`, which is the contiguous, ordered, bounded path.",
];

fn bash(id: String, i: usize) -> ToolCall {
    ToolCall {
        id,
        kind: ToolKind::Shell,
        verb: "Run".into(),
        target: "cargo test --workspace".into(),
        status: ToolStatus::Success,
        duration_ms: Some(1200),
        body: ToolBody::Shell { output_lines: (0..40).map(|l| format!("test case_{i}_{l} ... ok")).collect(), exit_code: Some(0), live: false },
        diff_stat: None,
    }
}

/// The shape of `fixtures/msp/make-stress-300.py`: 300 turns, user and
/// assistant alternating, paragraphs of text, every 10th assistant turn a
/// group of three shell calls.
fn stress(turns: usize) -> Session {
    let mut session = Session::new("stress", Provider::Codex, "gpt", "/tmp/synthetic");
    session.mode = PermissionMode::OnRequest;
    for i in 0..turns {
        let turn = if i % 2 == 0 {
            Turn::User { id: format!("u{i}"), text: PARAGRAPHS[i % 4].into(), attachments: vec![], mentions: vec![], timestamp: Some(i as u64) }
        } else {
            let mut blocks = vec![Block::text(PARAGRAPHS.iter().map(|p| p.to_string()).collect::<Vec<_>>().join("\n\n"))];
            if i % 20 == 1 {
                blocks.insert(0, Block::ToolGroup {
                    calls: (0..3).map(|k| bash(format!("c{i}-{k}"), i)).collect(),
                    summary: "Ran 3 commands".into(),
                    state: ActivityState::Done,
                });
            }
            Turn::Assistant { id: format!("a{i}"), blocks, meta: TurnMeta::default(), timestamp: Some(i as u64) }
        };
        session.turns.push(turn);
    }
    session
}

fn upserted(ops: &[SessOp]) -> Vec<String> {
    ops.iter()
        .filter_map(|op| match op {
            SessOp::TurnUpsert { turn, .. } => Some(turn.id.clone()),
            _ => None,
        })
        .collect()
}

fn edit_text(session: &mut Session, index: usize, text: &str) {
    if let Turn::Assistant { blocks, .. } = &mut session.turns[index] {
        blocks.push(Block::text(text));
    }
}

#[test]
fn only_changed_turns_upserted() {
    let mut session = stress(40);
    let mut tracker = TurnTracker::default();
    assert_eq!(tracker.seed(&session).len(), 40);
    assert_eq!(tracker.tick(&session, false), vec![], "nothing changed: nothing sent");

    edit_text(&mut session, 37, "more");
    assert_eq!(upserted(&tracker.tick(&session, false)), ["a37"]);
    assert_eq!(tracker.tick(&session, false), vec![], "sent once");

    session.turns.push(Turn::User { id: "u40".into(), text: "next".into(), attachments: vec![], mentions: vec![], timestamp: None });
    assert_eq!(upserted(&tracker.tick(&session, false)), ["u40"]);

    // An old turn changing is not seen by a quick tick, only by a full pass.
    edit_text(&mut session, 3, "late");
    assert_eq!(tracker.tick(&session, false), vec![]);
    assert_eq!(upserted(&tracker.tick(&session, true)), ["a3"]);

    // A removed turn is told on a full pass.
    session.turns.remove(5);
    assert_eq!(tracker.tick(&session, true), vec![SessOp::TurnRemoved { id: "a5".into() }]);
}

#[test]
fn an_old_turn_with_a_pending_card_is_watched() {
    let mut session = stress(40);
    if let Turn::Assistant { blocks, .. } = &mut session.turns[3] {
        blocks.push(Block::approval("ap", "Bash", "rm -rf build", "", "/tmp", vec![], ApprovalScope::ThisCommand, ApprovalState::Pending, None));
    }
    let mut tracker = TurnTracker::default();
    tracker.seed(&session);
    // The card settles: a quick tick sees it although the turn is old.
    if let Turn::Assistant { blocks, .. } = &mut session.turns[3] {
        if let Some(Block::Approval { state, .. }) = blocks.last_mut() {
            *state = ApprovalState::Denied;
        }
    }
    const { assert!(3 < 40 - QUICK_TAIL) };
    assert_eq!(upserted(&tracker.tick(&session, false)), ["a3"]);
}

#[test]
fn tick_budget_300_turns() {
    let mut session = stress(300);
    let mut tracker = TurnTracker::default();
    tracker.seed(&session);
    let mut times: Vec<Duration> = (0..50)
        .map(|n| {
            edit_text(&mut session, 299, &format!("streamed {n}"));
            let start = Instant::now();
            let ops = tracker.tick(&session, false);
            let took = start.elapsed();
            assert_eq!(upserted(&ops), ["a299"]);
            took
        })
        .collect();
    times.sort();
    let median = times[times.len() / 2];
    eprintln!("tick over 300 turns: median {median:?}, max {:?}", times.last().unwrap());
    assert!(median <= TICK_BUDGET, "median tick {median:?} over the {TICK_BUDGET:?} budget");
}

/// A sent message is drawn first under the Mac's own id, then under the
/// provider's: the quick tick tells the phone the first one went, or the
/// phone shows the message twice.
#[test]
fn a_renamed_turn_leaves_on_a_quick_tick() {
    let mut session = stress(4);
    let mut tracker = TurnTracker::default();
    tracker.tick(&session, true);
    session.turns.push(Turn::User { id: "local-1".into(), text: "Now reply DONE".into(), attachments: vec![], mentions: vec![], timestamp: Some(9) });
    tracker.tick(&session, false);
    if let Some(Turn::User { id, .. }) = session.turns.last_mut() {
        *id = "u-provider".into();
    }
    let ops = tracker.tick(&session, false);
    assert!(ops.iter().any(|op| matches!(op, SessOp::TurnRemoved { id } if id == "local-1")), "{ops:?}");
    assert_eq!(upserted(&ops), ["u-provider"]);
}

/// A session started from the phone: its prompt is renamed after the reply
/// began. The phone appends ids it has not seen, so everything from the
/// renamed turn on is sent again, in order, after it is taken away.
#[test]
fn a_renamed_turn_keeps_its_place() {
    let mut session = stress(2);
    session.turns.insert(0, Turn::User { id: "local-1".into(), text: "Make a file".into(), attachments: vec![], mentions: vec![], timestamp: Some(0) });
    let mut tracker = TurnTracker::default();
    tracker.tick(&session, true);
    if let Some(Turn::User { id, .. }) = session.turns.first_mut() {
        *id = "u-provider".into();
    }
    let ops = tracker.tick(&session, false);
    let order: Vec<String> = ops
        .iter()
        .map(|op| match op {
            SessOp::TurnRemoved { id } => format!("-{id}"),
            SessOp::TurnUpsert { turn, .. } => format!("+{}", turn.id),
            other => format!("{other:?}"),
        })
        .collect();
    assert_eq!(order, ["-local-1", "-u0", "-a1", "+u-provider", "+u0", "+a1"]);
}

/// A turn drawn ahead of turns the phone already has (nothing left): it is
/// sent in its place, not appended after them.
#[test]
fn an_inserted_turn_keeps_its_place() {
    let mut session = stress(2);
    let mut tracker = TurnTracker::default();
    tracker.tick(&session, true);
    session.turns.insert(1, Turn::User { id: "x".into(), text: "Drawn between".into(), attachments: vec![], mentions: vec![], timestamp: Some(0) });
    let ops = tracker.tick(&session, false);
    let order: Vec<String> = ops
        .iter()
        .map(|op| match op {
            SessOp::TurnRemoved { id } => format!("-{id}"),
            SessOp::TurnUpsert { turn, .. } => format!("+{}", turn.id),
            other => format!("{other:?}"),
        })
        .collect();
    assert_eq!(order, ["-a1", "+x", "+a1"]);
}
