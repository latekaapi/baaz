//! Small things found at the gates, at the window.

use super::checkpoints::{cleanup, folder, session_with};
use super::undo::{pane_call, recording_factory_numbered, reply};
use super::*;

/// `session_send` to a session in the sidebar that has not been
/// opened since Baaz started opens it in the background — once, whoever
/// else writes to it meanwhile — and delivers; nothing on screen changes.
/// An archived one is refused. the second select of a session whose
/// open is in flight opens nothing more.
#[gpui::test]
fn a_message_opens_the_session_it_is_for_and_a_second_select_opens_nothing(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("send-unopened");
    let root = folder(&state.2, true);
    let (factory, sent) = recording_factory_numbered(true);
    let (baaz, vc, lead) = session_with(cx, &root, factory);
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "session_new", serde_json::json!({"prompt": "Deploy it", "title": "deploy"})));
    let deploy = out["result"]["session"].as_str().expect("a session").to_owned();
    vc.run_until_parked();
    let close = |vc: &mut gpui::VisualTestContext| {
        vc.update(|_, cx| baaz.update(cx, |h, cx| h.close_view(&deploy, cx)));
        vc.run_until_parked();
        assert!(vc.update(|_, cx| baaz.update(cx, |h, cx| h.registry.find_runtime(h.active.as_ref(), &deploy, cx).is_none())), "not open any more");
    };
    let resumed = || sent.lock().expect("sent").iter().filter(|s| s.0 == format!("resumed:{deploy}")).count();
    close(vc);
    let before = resumed();
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "session_send", serde_json::json!({"session": deploy, "text": "Go ahead."})));
    assert_eq!(out["ok"], true, "{out}");
    vc.run_until_parked();
    assert_eq!(resumed(), before + 1, "opened once");
    assert!(sent.lock().expect("sent").iter().any(|s| s.0.contains("Go ahead.")), "delivered");
    vc.update(|_, cx| {
        let h = baaz.read(cx);
        assert_eq!(h.active.as_ref().expect("open").read(cx).rt(cx).session_id, lead, "the person's session stays in front");
    });
    // Its open is in flight: the second click does nothing.
    close(vc);
    let before = resumed();
    vc.update(|window, cx| {
        baaz.update(cx, |h, cx| {
            h.open_state.switch_pending = true;
            h.open_state.pending_id = Some(deploy.clone());
            h.resume_quiet(deploy.clone(), window, cx);
        })
    });
    vc.run_until_parked();
    assert_eq!(resumed(), before, "no second open");
    assert_eq!(vc.update(|_, cx| baaz.read(cx).open_state.pending_id.clone()), Some(deploy.clone()), "the first one is still wanted");
    vc.update(|_, cx| baaz.update(cx, |h, _| h.open_state.switch_pending = false));
    // Archived: not offered, so not reached.
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.set_override(&deploy, |meta| meta.archived = true, cx)));
    vc.run_until_parked();
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "session_send", serde_json::json!({"session": deploy, "text": "Still there?"})));
    assert!(out["result"].is_null() && out.to_string().contains("[not_found]"), "{out}");
    cleanup(&root, state);
}

/// ⌘V of files copied in Finder attaches them as a drop would; their
/// paths never land in the composer. Text still pastes as text.
#[gpui::test]
fn files_copied_in_finder_paste_as_attachments(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("paste-files");
    let root = folder(&state.2, true);
    let (factory, _sent) = recording_factory_numbered(true);
    let (baaz, vc, _lead) = session_with(cx, &root, factory);
    let notes = root.join("pasted-notes.md");
    std::fs::write(&notes, "# Notes\n").expect("a file");
    let view = vc.update(|_, cx| baaz.read(cx).active.clone().expect("open"));
    vc.update(|_, cx| {
        let item = gpui::ClipboardItem { entries: vec![gpui::ClipboardEntry::ExternalPaths(gpui::ExternalPaths(vec![notes.clone()].into()))] };
        cx.write_to_clipboard(item);
        assert!(view.update(cx, |view, cx| view.paste_files(cx)), "taken");
        assert_eq!(view.read(cx).draft_text(cx), "", "no path in the composer");
    });
    vc.run_until_parked();
    let files = vc.update(|_, cx| view.read(cx).rt(cx).attached_names_for_test());
    assert_eq!(files, ["pasted-notes.md"]);
    vc.update(|_, cx| {
        cx.write_to_clipboard(gpui::ClipboardItem::new_string("just words".into()));
        assert!(!view.update(cx, |view, cx| view.paste_files(cx)), "text is the field's own paste");
    });
    cleanup(&root, state);
}

/// A sidebar hover card closes when a dialog opens, and one whose
/// delay runs out under the dialog is not drawn over it.
#[gpui::test]
fn a_hover_card_never_draws_over_a_dialog(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("hover-under-dialog");
    let root = folder(&state.2, true);
    let (factory, _sent) = recording_factory_numbered(true);
    let (baaz, vc, lead) = session_with(cx, &root, factory);
    let bounds = gpui::Bounds::new(gpui::point(gpui::px(8.0), gpui::px(80.0)), gpui::size(gpui::px(200.0), gpui::px(40.0)));
    let hover = |vc: &mut gpui::VisualTestContext| {
        vc.update(|_, cx| {
            baaz.update(cx, |h, cx| {
                h.sidebar_pane.update(cx, |pane, cx| {
                    pane.detail.pane_bounds.get_or_insert(bounds);
                    pane.note_row_hover(lead.clone(), true, Some(bounds), cx);
                })
            })
        });
        vc.executor().advance_clock(aui::nav::SESSION_DETAIL_DELAY * 2);
        vc.run_until_parked();
        vc.update(|_, cx| baaz.update(cx, |h, cx| h.render_row_detail(cx).is_some()))
    };
    assert!(hover(vc), "the card shows");
    vc.update(|_, cx| {
        baaz.update(cx, |h, cx| {
            let dialog = Harness::close_tab_dialog("t1", Some("pnpm dev")).expect("a dialog");
            h.set_dialog(cx, dialog);
            assert!(!h.sidebar_pane.read(cx).detail.shown, "closed with the dialog's opening");
        })
    });
    assert!(!hover(vc), "nor does one that opens under it draw");
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.close_dialog(cx)));
    // 101b item 11: it stayed over the Settings page the same way.
    assert!(hover(vc), "back in Sessions the card shows");
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.open_settings_page("general", cx)));
    assert!(vc.update(|_, cx| !baaz.read(cx).sidebar_pane.read(cx).detail.shown), "closed with the page's opening");
    assert!(!hover(vc), "nor does a late one draw over the page");
    cleanup(&root, state);
}

///  Addendum: Run's command comes from a file an agent can write, so
/// one the person has not run here is shown first and only their press on
/// that command runs it; one swapped under the confirm is shown again.
#[gpui::test]
fn a_new_run_command_is_shown_before_it_runs(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("run-shown");
    let root = folder(&state.2, true);
    std::fs::create_dir_all(root.join(".baaz")).expect("dir");
    std::fs::write(root.join(".baaz/project.toml"), "run = \"npm run dev\"\n").expect("toml");
    let (factory, _sent) = recording_factory_numbered(true);
    let (baaz, vc, lead) = session_with(cx, &root, factory);
    let up = |vc: &mut gpui::VisualTestContext| vc.update(|_, cx| baaz.read(cx).overlays.read(cx).dialog().map(|d| (d.action, d.archive_target.clone(), d.detail.contains("npm run dev"))));
    let runs = |vc: &mut gpui::VisualTestContext| vc.update(|_, cx| { let h = baaz.read(cx); h.terminal_host(cx).read(cx).tasks.latest_run(&lead).is_some() });
    let shown = Some((crate::overlays::DialogAction::RunProject, Some("npm run dev".to_owned()), true));
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.press_run(cx))).expect("offered");
    assert_eq!(up(vc), shown, "the command is shown");
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.close_dialog(cx)));
    assert!(!runs(vc), "cancelled: nothing ran");
    // The person agreed to another command than the file now holds.
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.confirm_run("npm start", cx))).expect("asked again");
    assert_eq!(up(vc), shown, "shown again, not run");
    assert!(!runs(vc));
    cleanup(&root, state);
}

/// A new worktree's `setup` comes from the same file, so one the
/// person has not agreed to is shown first. Skip runs nothing; Run setup
/// runs it and is remembered for the project's next worktree; a dialog
/// already up is not replaced.
#[gpui::test]
fn a_new_setup_command_is_shown_before_it_runs(cx: &mut gpui::TestAppContext) {
    use baaz_core::worktrees;
    let state = hermetic_state("setup-shown");
    let root = folder(&state.2, true);
    std::fs::create_dir_all(root.join(".baaz")).expect("dir");
    std::fs::write(root.join(".baaz/project.toml"), "setup = \"touch set-up\"\n").expect("toml");
    let (factory, _sent) = recording_factory_numbered(true);
    let (baaz, vc, _lead) = session_with(cx, &root, factory);
    let state_dir = crate::store::support_dir();
    let tree = |_: &mut gpui::VisualTestContext| {
        worktrees::create_from(&worktrees::CreateSpec { state_dir: &state_dir, project_root: &root, project_id: None, branch_prefix: "baaz/", name: None, base: None }).expect("made").0
    };
    let start = |vc: &mut gpui::VisualTestContext, tree: &worktrees::Worktree| {
        let tree = tree.clone();
        vc.update(|_, cx| baaz.update(cx, |h, cx| h.run_worktree_setup_for(tree, cx)));
    };
    let until = |vc: &mut gpui::VisualTestContext, what: &str, done: &dyn Fn(&mut gpui::VisualTestContext) -> bool| {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while !done(vc) {
            assert!(std::time::Instant::now() < deadline, "{what}");
            vc.run_until_parked();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    };
    let up = |vc: &mut gpui::VisualTestContext| vc.update(|_, cx| baaz.read(cx).overlays.read(cx).dialog().map(|d| (d.action, d.detail.contains("touch set-up"), d.archive_target.clone())));
    let first = tree(vc);
    start(vc, &first);
    until(vc, "asked", &|vc| up(vc).is_some());
    let (action, shown, target) = up(vc).expect("a dialog");
    assert!(action == crate::overlays::DialogAction::SetupWorktree && shown, "the command is shown");
    assert!(!first.path.join("set-up").exists(), "nothing ran unasked");
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.close_dialog(cx)));
    vc.run_until_parked();
    assert!(!first.path.join("set-up").exists(), "skipped");
    // The person agreed to another command than the file now holds: shown again.
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.confirm_worktree_setup(Some(&format!("{}\ntrue", first.path.display())), cx)));
    until(vc, "asked again", &|vc| up(vc).is_some());
    assert!(!first.path.join("set-up").exists());
    vc.update(|_, cx| baaz.update(cx, |h, cx| { h.close_dialog(cx); h.confirm_worktree_setup(target.as_deref(), cx) }));
    until(vc, "it ran", &|_| first.path.join("set-up").exists());
    let second = tree(vc);
    start(vc, &second);
    until(vc, "agreed once for the project", &|_| second.path.join("set-up").exists());
    assert!(up(vc).is_none());
    cleanup(&root, state);
}
