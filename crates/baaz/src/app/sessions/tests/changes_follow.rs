//! docs/90 10.7 (F-158): the diff on screen is the file on disk. An edit that
//! leaves a file's `+N −M` as it was is still an edit, and "Commit" commits
//! only what was drawn. Git runs in temp repos only.

use super::checkpoints::{cleanup, folder, git, session_with, turn};
use super::*;
use crate::right_scopes::ChangesScope;

/// The added lines drawn under `path`'s row.
fn added(pane: &gpui::Entity<crate::right_pane::RightPane>, vc: &mut gpui::VisualTestContext, path: &str) -> Vec<String> {
    vc.update(|_, cx| {
        let diff = pane.read(cx).cache.drawn_diff(path).unwrap_or_else(|| panic!("{path}'s diff is drawn"));
        diff.hunks.iter().flat_map(|h| h.lines.iter()).filter(|l| l.kind == aui::protocol::DiffKind::Add).map(|l| l.text.clone()).collect()
    })
}

fn reread(pane: &gpui::Entity<crate::right_pane::RightPane>, vc: &mut gpui::VisualTestContext) {
    vc.update(|_, cx| pane.update(cx, |pane, cx| pane.refresh_now(cx)));
    vc.run_until_parked();
}

/// An untracked and a tracked file, edited again with the same counts: the
/// open rows draw the new lines, in All changes and in This session; the
/// folded and reopened row too.
#[gpui::test]
fn an_open_diff_follows_an_edit_that_keeps_the_counts(cx: &mut gpui::TestAppContext) {
    let state = lane_state("diff-follows");
    let root = folder(&state.2, true);
    let (baaz, vc, id) = session_with(cx, &root, scripted_factory());
    let edit = |word: &str| {
        std::fs::write(root.join("greet.ts"), format!("a\n{word}\n")).expect("untracked");
        std::fs::write(root.join("a.txt"), format!("one\n{word}\n")).expect("tracked");
    };
    turn(&baaz, vc, &id, "a-1", || edit("Hello"));
    let pane = vc.update(|_, cx| baaz.read(cx).right_pane.clone());
    let files = vec![root.join("greet.ts").to_string_lossy().into_owned(), root.join("a.txt").to_string_lossy().into_owned()];
    vc.update(|_, cx| baaz.update(cx, |harness, cx| harness.open_turn_changes("a-1", files.clone(), cx)));
    vc.run_until_parked();
    for (scope, word) in [(ChangesScope::All, "Hi, A"), (ChangesScope::Session, "Hi, S")] {
        edit("Hello");
        reread(&pane, vc);
        vc.update(|_, cx| pane.update(cx, |pane, cx| pane.set_scope(&root, scope.clone(), cx))).expect("the scope answers");
        vc.run_until_parked();
        vc.update(|_, cx| pane.update(cx, |pane, cx| pane.open_turn_files(&root, &files, cx)));
        vc.run_until_parked();
        assert_eq!(added(&pane, vc, "greet.ts"), ["a", "Hello"], "{scope:?}");
        let counts = |vc: &mut gpui::VisualTestContext| {
            vc.update(|_, cx| pane.update(cx, |pane, _| ["greet.ts", "a.txt"].map(|p| pane.shown_change(&root, p).map(|c| (c.added, c.removed)))))
        };
        let before = counts(vc);
        edit(word);
        reread(&pane, vc);
        assert_eq!(counts(vc), before, "the counts say nothing");
        assert_eq!(added(&pane, vc, "greet.ts"), ["a", word], "{scope:?}: the untracked file as it is on disk");
        assert_eq!(added(&pane, vc, "a.txt"), [word], "{scope:?}: the tracked file as it is on disk");
    }
    // Folded, edited, opened again.
    vc.update(|_, cx| pane.update(cx, |pane, cx| pane.set_scope(&root, ChangesScope::All, cx))).expect("All changes");
    let toggle = |vc: &mut gpui::VisualTestContext| {
        vc.update(|_, cx| pane.update(cx, |pane, cx| {
            let change = pane.shown_change(&root, "greet.ts").expect("listed");
            pane.toggle_change_row(&root, &change, cx);
        }));
        vc.run_until_parked();
    };
    toggle(vc);
    toggle(vc);
    edit("Folded");
    toggle(vc);
    assert_eq!(added(&pane, vc, "greet.ts"), ["a", "Folded"], "opening a row reads the tree again, with no event and no poll");
    cleanup(&root, state);
}

/// The person's Commit takes only what is drawn: a ticked file that moved
/// since is not committed but read again, and the next Commit takes it.
#[gpui::test]
fn commit_takes_only_what_was_drawn(cx: &mut gpui::TestAppContext) {
    let state = lane_state("commit-drawn");
    let root = folder(&state.2, true);
    let (baaz, vc, _) = session_with(cx, &root, scripted_factory());
    std::fs::write(root.join("greet.ts"), "Hello\n").expect("untracked");
    vc.update(|_, cx| baaz.update(cx, |harness, cx| harness.select_right(crate::layout::RightKind::Changes, cx)));
    vc.run_until_parked();
    let pane = vc.update(|_, cx| baaz.read(cx).right_pane.clone());
    reread(&pane, vc);
    vc.update(|_, cx| pane.update(cx, |pane, cx| {
        let change = pane.shown_change(&root, "greet.ts").expect("listed");
        pane.toggle_change_row(&root, &change, cx);
        pane.changes_ui(&root).message = "Greet".into();
        pane.changes_ui(&root).message_edited = true;
    }));
    vc.run_until_parked();
    assert_eq!(added(&pane, vc, "greet.ts"), ["Hello"]);
    // The agent writes; nothing has told the pane.
    std::fs::write(root.join("greet.ts"), "Other\n").expect("the same counts");
    let commit = |vc: &mut gpui::VisualTestContext| {
        vc.update(|_, cx| pane.update(cx, |pane, cx| pane.commit_changes(&root, cx)));
        vc.run_until_parked();
    };
    commit(vc);
    assert_eq!(git(&root, &["log", "--format=%s"]), "first", "nothing nobody saw was committed");
    assert_eq!(added(&pane, vc, "greet.ts"), ["Other"], "and it is drawn as it is now");
    vc.update(|_, cx| assert_eq!(pane.read(cx).cache.changes.message, "Greet", "the message stays for the next Commit"));
    commit(vc);
    assert_eq!(git(&root, &["show", "HEAD:greet.ts"]), "Other");
    cleanup(&root, state);
}
