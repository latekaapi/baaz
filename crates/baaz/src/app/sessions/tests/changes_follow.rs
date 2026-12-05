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
    let state = hermetic_state("diff-follows");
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
    let state = hermetic_state("commit-drawn");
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

/// A page that counts its reloads.
struct CountingPage(std::rc::Rc<std::cell::Cell<usize>>);

impl aui_webview::WebBackend for CountingPage {
    fn navigate(&mut self, _url: &str) {}
    fn back(&mut self) {}
    fn forward(&mut self) {}
    fn reload(&mut self) {
        self.0.set(self.0.get() + 1);
    }
    fn eval(&mut self, _js: &str) {}
    fn set_annotate(&mut self, _on: bool) {}
    fn poll_events(&mut self) -> Vec<aui_webview::WebEvent> {
        Vec::new()
    }
}

/// docs/90 10.10 (F-159): with no file event at all (a test starts no
/// watcher) a `file://` page, a file's preview and an opened diff follow the
/// disk on the slow look; a page under unsent notes waits for them; a closed
/// pane looks at nothing.
#[gpui::test]
fn the_files_on_screen_follow_the_disk_without_any_watcher_event(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("unwatched");
    let root = folder(&state.2, true);
    let (baaz, vc, _) = session_with(cx, &root, scripted_factory());
    let pane = vc.update(|_, cx| baaz.read(cx).right_pane.clone());
    let wait = |vc: &mut gpui::VisualTestContext| {
        // Past the look and the settle after it.
        for _ in 0..4 {
            vc.executor().advance_clock(crate::right_pane::RightPane::LOOK_INTERVAL);
            vc.run_until_parked();
        }
    };
    // An opened diff and a preview.
    std::fs::write(root.join("greet.ts"), "Hello\n").expect("untracked");
    vc.update(|_, cx| baaz.update(cx, |harness, cx| harness.select_right(crate::layout::RightKind::Changes, cx)));
    reread(&pane, vc);
    vc.update(|_, cx| pane.update(cx, |pane, cx| {
        let change = pane.shown_change(&root, "greet.ts").expect("listed");
        pane.toggle_change_row(&root, &change, cx);
        pane.sync_page_watch(cx);
    }));
    vc.run_until_parked();
    std::fs::write(root.join("greet.ts"), "Other\n").expect("the same counts");
    wait(vc);
    assert_eq!(added(&pane, vc, "greet.ts"), ["Other"], "an opened diff");
    vc.update(|_, cx| baaz.update(cx, |harness, cx| harness.select_right(crate::layout::RightKind::Files, cx)));
    vc.update(|_, cx| pane.update(cx, |pane, cx| {
        pane.open_file_entry(&root, "a.txt", cx);
        pane.sync_page_watch(cx);
    }));
    vc.run_until_parked();
    std::fs::write(root.join("a.txt"), "from outside\n").expect("an outside editor");
    wait(vc);
    let preview = vc.update(|_, cx| format!("{:?}", pane.read(cx).cache.preview_for(&root).map(|p| p.content)));
    assert!(preview.contains("from outside"), "a preview: {preview}");

    // The page: its own file, then a stylesheet it names.
    let html = root.join("page.html");
    std::fs::write(&html, "<link rel=stylesheet href=page.css><h1>one</h1>").expect("page");
    std::fs::write(root.join("page.css"), "h1{}").expect("css");
    let reloads = std::rc::Rc::new(std::cell::Cell::new(0));
    let page = vc.update(|_, cx| cx.new(|cx| aui_webview::WebviewState::new(Box::new(CountingPage(reloads.clone())), cx)));
    vc.update(|_, cx| baaz.update(cx, |harness, cx| harness.select_right(crate::layout::RightKind::Browser, cx)));
    vc.run_until_parked();
    let show = |vc: &mut gpui::VisualTestContext| {
        vc.update(|_, cx| {
            page.update(cx, |page, _| page.navigate(&crate::right::file_url(&html)));
            pane.update(cx, |pane, cx| {
                pane.facts.page = Some(page.clone());
                pane.sync_page_watch(cx);
            });
        });
    };
    show(vc);
    wait(vc);
    assert_eq!(reloads.get(), 0, "nothing was written");
    for (file, text) in [("page.html", "<link rel=stylesheet href=page.css><h1>two</h1>"), ("page.css", "h1{color:red}")] {
        let before = reloads.get();
        std::fs::write(root.join(file), text).expect("write");
        wait(vc);
        assert_eq!(reloads.get(), before + 1, "{file}: one reload");
    }
    // Closed: no look at all.
    vc.update(|_, cx| <crate::layout::Layout as crate::layout::LayoutGlobal>::stage(cx, |layout| layout.right_open = false));
    vc.run_until_parked();
    vc.update(|_, cx| pane.update(cx, |pane, cx| {
        pane.sync_page_watch(cx);
        assert!(!pane.looks_at_files(), "a closed pane does no work");
    }));
    cleanup(&root, state);
}

/// docs/90 10.9 (F-157): a comment on diff lines and one on source lines land
/// in the composer with their path, lines and note, as a rendered file's do;
/// a diff under an open comment stays as it is, and is read again after.
#[gpui::test]
fn a_comment_on_lines_lands_with_its_path_lines_and_note(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("line-comment");
    let root = folder(&state.2, true);
    let (baaz, vc, _) = session_with(cx, &root, scripted_factory());
    let rt = vc.update(|_, cx| baaz.read(cx).active.clone().expect("open").read(cx).runtime().clone());
    let pane = vc.update(|_, cx| baaz.read(cx).right_pane.clone());
    let quotes = |vc: &mut gpui::VisualTestContext| {
        vc.run_until_parked();
        vc.update(|_, cx| rt.read(cx).waiting_quotes().iter().map(|q| (q.location.as_ref().expect("a place").label(), q.text.clone(), q.note.clone().unwrap_or_default())).collect::<Vec<_>>())
    };
    std::fs::write(root.join("greet.ts"), "one\nHello\nthree\n").expect("untracked");
    vc.update(|_, cx| baaz.update(cx, |harness, cx| harness.select_right(crate::layout::RightKind::Changes, cx)));
    reread(&pane, vc);
    vc.update(|_, cx| pane.update(cx, |pane, cx| {
        let change = pane.shown_change(&root, "greet.ts").expect("listed");
        pane.toggle_change_row(&root, &change, cx);
    }));
    vc.run_until_parked();
    let target = crate::right_quote::diff_target(&root, "greet.ts");
    let hold = |vc: &mut gpui::VisualTestContext, target: crate::right_quote::LineTarget, lines: std::ops::Range<usize>| {
        vc.update(|window, cx| pane.update(cx, |pane, cx| {
            pane.hold_lines(Some((target, lines)), cx);
            pane.open_comment(window, cx);
            let input = pane.cache.line_select.note.clone().expect("the note box opens over lines");
            input.update(cx, |input, cx| input.set_value("Say hi instead.", window, cx));
        }));
    };
    let save = |vc: &mut gpui::VisualTestContext| {
        vc.update(|_, cx| pane.update(cx, |pane, cx| {
            let note = pane.cache.line_select.note.clone().map(|input| input.read(cx).value().to_string());
            pane.quote_held(note, cx).expect("a session takes it");
            assert!(pane.cache.line_select.note.is_none() && pane.cache.line_select.held.is_none(), "the selection and its box are gone");
        }));
    };
    hold(vc, target, 1..2);
    // The agent edits the file under the comment.
    std::fs::write(root.join("greet.ts"), "one\nOther\nthree\n").expect("the same counts");
    reread(&pane, vc);
    assert_eq!(added(&pane, vc, "greet.ts"), ["one", "Hello", "three"], "the lines under the comment stand still");
    save(vc);
    assert_eq!(quotes(vc), [("greet.ts:2".to_owned(), "+Hello".to_owned(), "Say hi instead.".to_owned())]);
    assert_eq!(added(&pane, vc, "greet.ts"), ["one", "Other", "three"], "and are read again once it is sent");

    // Lines of a source view.
    vc.update(|_, cx| baaz.update(cx, |harness, cx| harness.select_right(crate::layout::RightKind::Files, cx)));
    vc.update(|_, cx| pane.update(cx, |pane, cx| pane.open_file_entry(&root, "a.txt", cx)));
    vc.run_until_parked();
    hold(vc, crate::right_quote::LineTarget::Preview { root: root.clone(), path: "a.txt".into() }, 0..2);
    save(vc);
    let last = quotes(vc).pop().expect("a second chip");
    assert_eq!((last.0.as_str(), last.2.as_str()), ("a.txt:1\u{2013}2", "Say hi instead."));
    cleanup(&root, state);
}

/// What stands in the commit box is the project's (F-300): another
/// project's session shown and left again finds the person's words, and a
/// message already written for the same files is not asked for twice.
#[gpui::test]
fn the_commit_box_survives_a_look_at_another_project(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("commit-box-kept");
    let root = folder(&state.2, true);
    let (baaz, vc, _) = session_with(cx, &root, scripted_factory());
    let pane = vc.update(|_, cx| baaz.read(cx).right_pane.clone());
    let other = state.2.join("other-project");
    vc.update(|_, cx| pane.update(cx, |pane, _| {
        let ui = pane.changes_ui(&root);
        ui.message = "My own words".into();
        ui.message_edited = true;
        assert!(pane.changes_ui(&other).message.is_empty(), "another project has its own box");
        assert_eq!(pane.changes_ui(&root).message, "My own words");
        // A draft in flight lands for its set and is kept.
        let ui = pane.changes_ui(&root);
        ui.message.clear();
        ui.message_edited = false;
        ui.drafted_for = Some(7);
        ui.asked_for = Some(7);
        ui.drafting = true;
    }));
    vc.update(|_, cx| pane.update(cx, |pane, cx| {
        pane.land_draft(&root, crate::right_changes::DraftKind::Commit, Some("Greet people".into()), cx);
        let ui = pane.changes_ui(&root);
        assert_eq!(ui.message, "Greet people");
        assert_eq!(ui.drafts.get(&7).map(String::as_str), Some("Greet people"));
    }));
    cleanup(&root, state);
}
