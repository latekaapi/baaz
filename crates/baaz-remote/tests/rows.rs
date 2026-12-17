//! Row projection (spec §1.1): hidden, archived and side rows never reach the
//! phone, and the row's state and need follow the sidebar's one state rule.

use baaz_core::sidebar::{local_started_row, SessionEntry};
use baaz_remote::rows::{browse_row, project_row, with_asks};
use baaz_remote::wire::{Ask, AskKind};
use baaz_remote::wire::{Need, RowState};
use chrono::{Local, TimeZone};
use provider::facts::Attention;

fn entry(id: &str) -> SessionEntry {
    let at = Local.timestamp_millis_opt(1_765_800_000_000).unwrap();
    let mut row = local_started_row(id, format!("Session {id}"), Some("p-1".into()), Some("/work/app".into()), at);
    row.running = false;
    row
}

#[test]
fn hidden_and_side_rows_absent() {
    let mut hidden = entry("h");
    hidden.hidden = true;
    let mut archived = entry("a");
    archived.archived = true;
    let mut side = entry("s");
    side.side_marker = true;
    for row in [hidden, archived, side] {
        assert_eq!(project_row(&row), None, "{} must not be sent", row.id);
    }
    let shown = project_row(&entry("v")).expect("a plain row is sent");
    assert_eq!(shown.id, "v");
    assert_eq!(shown.title, "Session v");
    assert_eq!(shown.project_id.as_deref(), Some("p-1"));
    assert_eq!(shown.updated, 1_765_800_000_000);
    assert_eq!(shown.state, RowState::Idle);
    assert_eq!(shown.need, None);
}

#[test]
fn needs_you_approval_maps() {
    let mut row = entry("n");
    row.running = true;
    row.approval_command = Some("cargo test".into());
    row.last_ask = Some("Fix the test".into());
    let wire = project_row(&row).unwrap();
    assert_eq!((wire.state, wire.need), (RowState::NeedsYou, Some(Need::Approval)));
    assert_eq!(wire.last_ask.as_deref(), Some("Fix the test"));

    let mut asked = entry("q");
    asked.attention = vec![Attention::InputPending];
    assert_eq!(project_row(&asked).map(|r| (r.state, r.need)), Some((RowState::NeedsYou, Some(Need::Question))));
}

#[test]
fn every_state_maps() {
    let mut working = entry("w");
    working.running = true;
    let mut failed = entry("f");
    failed.last_error = Some("exit 1".into());
    let mut unread = entry("u");
    unread.unread = true;
    let states: Vec<RowState> = [working, failed, unread].iter().map(|r| project_row(r).unwrap().state).collect();
    assert_eq!(states, [RowState::Working, RowState::Failed, RowState::DoneUnread]);
    let provider = project_row(&entry("p")).unwrap().provider;
    assert!(!provider.is_empty(), "the provider key is sent");
}

#[test]
fn pending_plan_makes_the_row_need_you() {
    let plan = Ask { id: "p".into(), kind: AskKind::Plan, ..Ask::default() };
    let row = with_asks(project_row(&entry("p")).unwrap(), std::slice::from_ref(&plan));
    assert_eq!((row.state, row.need), (RowState::NeedsYou, Some(Need::Plan)));
    // An approval already waiting keeps its own need.
    let mut waiting = entry("w");
    waiting.approval_command = Some("ls".into());
    let row = with_asks(project_row(&waiting).unwrap(), &[plan]);
    assert_eq!(row.need, Some(Need::Approval));
}

/// A browsed row: archived ones come too (marked), hidden and side ones
/// never; the row carries its branch, turns and unread mark.
#[test]
fn browse_rows_carry_archived_branch_turns_and_unread() {
    let mut archived = entry("a");
    archived.archived = true;
    archived.branch = Some("fix/login".into());
    archived.turns = 12;
    archived.unread = true;
    let row = browse_row(&archived).expect("an archived row can be browsed for");
    assert!(row.archived);
    assert_eq!(row.branch.as_deref(), Some("fix/login"));
    assert_eq!(row.turns, 12);
    assert!(row.unread && row.readable);
    let mut hidden = entry("h");
    hidden.hidden = true;
    let mut side = entry("s");
    side.side_marker = true;
    assert_eq!(browse_row(&hidden), None);
    assert_eq!(browse_row(&side), None);
    let mut blank = entry("b");
    blank.branch = Some(String::new());
    assert_eq!(browse_row(&blank).expect("row").branch, None, "an empty branch is no branch");
}
