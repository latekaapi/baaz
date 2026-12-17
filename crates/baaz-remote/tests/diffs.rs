//! A session's diffs from its own turns: one entry per path with its lines
//! summed, a turn's alone when asked, an approval's change counted once
//! with the edit that carried it out, and every reply bounded.

use aui_protocol::{ApprovalScope, ApprovalState, Block, Diff, DiffKind, DiffLine, Hunk, Session, ToolBody, ToolCall, ToolKind, ToolStatus, Turn, TurnMeta};
use baaz_remote::diffs::{file, files, FILES_CAP, LINE_TEXT_CAP};
use baaz_remote::project::FRAME_CAP;
use baaz_remote::wire::{DiffEntry, DIFF_LINE_CAP};

fn diff(path: &str, adds: usize, dels: usize, text: &str) -> Diff {
    let mut lines: Vec<DiffLine> = (0..dels).map(|n| DiffLine { kind: DiffKind::Del, old_no: Some(n as u32), new_no: None, text: format!("{text} old {n}") }).collect();
    lines.extend((0..adds).map(|n| DiffLine { kind: DiffKind::Add, old_no: None, new_no: Some(n as u32), text: format!("{text} new {n}") }));
    Diff { path: path.into(), hunks: vec![Hunk { header: "@@ -1 +1 @@".into(), lines }], added: adds as u32, removed: dels as u32 }
}

fn edit(id: &str, diff: Diff, status: ToolStatus) -> Block {
    Block::tool_call(ToolCall { id: id.into(), kind: ToolKind::Edit, verb: "Edit".into(), target: diff.path.clone(), status, duration_ms: None, body: ToolBody::Edit { diff }, diff_stat: None })
}

fn turn(id: &str, blocks: Vec<Block>) -> Turn {
    Turn::Assistant { id: id.into(), blocks, meta: TurnMeta::default(), timestamp: None }
}

fn session(turns: Vec<Turn>) -> Session {
    let mut session = Session::new("s-1", aui_protocol::Provider::Codex, "", "/tmp/app");
    session.turns = turns;
    session
}

#[test]
fn two_edits_to_one_path_are_one_entry_with_summed_lines() {
    let s = session(vec![
        turn("t1", vec![edit("e1", diff("src/a.rs", 3, 1, "a"), ToolStatus::Success), edit("e2", diff("src/b.rs", 1, 0, "b"), ToolStatus::Success)]),
        turn("t2", vec![edit("e3", diff("src/a.rs", 2, 2, "a2"), ToolStatus::Success), edit("e4", diff("src/c.rs", 9, 9, "failed"), ToolStatus::Error)]),
    ]);
    let entry = |path: &str, plus, minus| DiffEntry { path: path.into(), kind: "modified".into(), plus, minus };
    assert_eq!(files(&s, None), vec![entry("src/a.rs", 5, 3), entry("src/b.rs", 1, 0)], "a failed edit changed nothing");
    assert_eq!(files(&s, Some("t2")), vec![entry("src/a.rs", 2, 2)]);
    assert_eq!(files(&s, Some("t-none")), vec![]);
    let hunks = file(&s, None, "src/a.rs");
    assert_eq!(hunks.len(), 2, "both edits' hunks, in order");
    assert_eq!(hunks[0].lines[0].k, "-");
    assert_eq!(hunks[1].lines.last().map(|l| l.text.as_str()), Some("a2 new 1"));
}

#[test]
fn an_approved_change_counts_once_with_its_edit() {
    let mut ask = Block::approval("a1", "Edit", "edit src/a.rs", "", "/tmp/app", vec![], ApprovalScope::ThisCommand, ApprovalState::AllowedOnce { exit_code: 0, duration_ms: 1 }, None);
    let mut pending = Block::approval("a2", "Edit", "edit src/d.rs", "", "/tmp/app", vec![], ApprovalScope::ThisCommand, ApprovalState::Pending, None);
    if let (Block::Approval { changes, .. }, Block::Approval { changes: waiting, .. }) = (&mut ask, &mut pending) {
        changes.push(diff("src/a.rs", 3, 1, "a"));
        waiting.push(diff("src/d.rs", 4, 0, "d"));
    }
    let s = session(vec![turn("t1", vec![ask, edit("e1", diff("src/a.rs", 3, 1, "a"), ToolStatus::Success), pending])]);
    let got: Vec<(String, u32, u32)> = files(&s, None).into_iter().map(|f| (f.path, f.plus, f.minus)).collect();
    assert_eq!(got, vec![("src/a.rs".into(), 3, 1), ("src/d.rs".into(), 4, 0)]);
    assert_eq!(file(&s, None, "src/a.rs").len(), 1, "the edit's hunk, not the approval's copy too");
}

#[test]
fn a_huge_diff_stops_at_the_line_cap_and_the_frame() {
    let s = session(vec![turn("t1", vec![edit("e1", diff("big.txt", 5000, 0, "x"), ToolStatus::Success)])]);
    let lines: usize = file(&s, None, "big.txt").iter().map(|h| h.lines.len()).sum();
    assert_eq!(lines, DIFF_LINE_CAP);
    // Long lines: the frame, not the line count, stops it, and each is cut.
    let long = "é".repeat(4000);
    let s = session(vec![turn("t1", vec![edit("e1", diff("min.js", 1500, 0, &long), ToolStatus::Success)])]);
    let hunks = file(&s, None, "min.js");
    assert!(hunks[0].lines.iter().all(|l| l.text.len() <= LINE_TEXT_CAP));
    let bytes = serde_json::to_vec(&baaz_remote::wire::MacMsg::DiffFile(baaz_remote::wire::DiffFile { req: "r".repeat(64), path: "min.js".into(), hunks })).unwrap().len();
    assert!(bytes <= FRAME_CAP, "{bytes}");
}

#[test]
fn a_session_touching_thousands_of_paths_lists_a_bounded_page() {
    let blocks = (0..3000).map(|n| edit(&format!("e{n}"), diff(&format!("src/{}/file-{n}.rs", "deep/".repeat(20)), 1, 0, "x"), ToolStatus::Success)).collect();
    let s = session(vec![turn("t1", blocks)]);
    let listed = files(&s, None);
    assert!(!listed.is_empty() && listed.len() <= FILES_CAP);
    let bytes = serde_json::to_vec(&baaz_remote::wire::MacMsg::DiffFiles(baaz_remote::wire::DiffFiles { req: "r".repeat(64), files: listed })).unwrap().len();
    assert!(bytes <= FRAME_CAP, "{bytes}");
}
