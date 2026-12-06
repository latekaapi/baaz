//! docs/90 6.5 (F-075, F-089): an open session on a provider that does not
//! load `MEMORY.md` itself is told the project's notes after its first
//! message, and again after a later one only when the index changed since;
//! archiving clears its mark. Scripted provider only.

use super::checkpoints::{cleanup, folder, session_with};
use super::undo::{recording_factory, Sent};
use super::*;

fn send_and_settle(vc: &mut gpui::VisualTestContext, runtime: &gpui::Entity<crate::session::SessionRuntime>, id: &str, text: &str, turn_id: &str) {
    vc.update(|_, cx| runtime.update(cx, |rt, cx| rt.send_or_queue(text.to_owned(), cx)));
    vc.run_until_parked();
    vc.update(|_, cx| {
        runtime.update(cx, |rt, cx| {
            let assistant = aui::protocol::Turn::Assistant { id: turn_id.to_owned(), blocks: Vec::new(), meta: aui::protocol::TurnMeta::default(), timestamp: None };
            rt.test_provider_event(provider::ProviderEvent::TurnRunning { session_id: id.to_owned(), turn_id: turn_id.to_owned() }, cx);
            rt.test_provider_event(
                provider::ProviderEvent::Deltas {
                    session_id: Some(id.to_owned()),
                    deltas: vec![
                        aui::protocol::Delta::TurnStarted { turn: assistant },
                        aui::protocol::Delta::TurnFinished { turn_id: turn_id.to_owned(), meta: aui::protocol::TurnMeta::default() },
                    ],
                },
                cx,
            )
        })
    });
    vc.run_until_parked();
}

fn last_sent(sent: &Sent, starting: &str) -> String {
    sent.lock().unwrap().iter().rev().find(|s| s.0.starts_with(starting)).map(|s| s.0.clone()).unwrap_or_else(|| panic!("`{starting}` was sent: {:?}", sent.lock().unwrap()))
}

#[gpui::test]
fn an_open_codex_session_hears_of_a_memory_change_on_its_next_message(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("memory-notice");
    let root = folder(&state.2, true);
    let notes = baaz_core::memory::project_dir(&root);
    let _ = std::fs::remove_dir_all(&notes);
    let note = |title: &str| baaz_core::memory::Note { title: title.into(), description: format!("{title}, decided"), kind: "project".into(), body: "Why: asked.".into() };
    baaz_core::memory::save(&notes, &note("Dates as YYYY-MM-DD")).expect("a note");
    let (factory, sent) = recording_factory();
    let (baaz, vc, id) = session_with(cx, &root, factory);
    let runtime = vc.update(|_, cx| baaz.read(cx).active.clone().unwrap().read(cx).runtime().clone());
    // The scripted id is every test's: a mark another run left goes first.
    baaz_core::memory::forget_marks(&crate::store::support_dir(), std::slice::from_ref(&id));

    send_and_settle(vc, &runtime, &id, "first", "t-1");
    let first = last_sent(&sent, "first");
    assert!(first.contains("<baaz-notice>") && first.contains("Dates as YYYY-MM-DD"), "the first message carries the index: {first}");

    send_and_settle(vc, &runtime, &id, "second", "t-2");
    assert_eq!(last_sent(&sent, "second"), "second", "nothing changed: no notice");

    // Another session (or Claude's own auto-memory) adds a note.
    baaz_core::memory::save(&notes, &note("Never say utilize")).expect("another note");
    send_and_settle(vc, &runtime, &id, "third", "t-3");
    let third = last_sent(&sent, "third");
    assert!(third.contains("Project memory changed since you last saw it.") && third.contains("Never say utilize"), "{third}");
    send_and_settle(vc, &runtime, &id, "fourth", "t-4");
    assert_eq!(last_sent(&sent, "fourth"), "fourth", "told once");

    // Archived, its mark goes (rule 10).
    let support = crate::store::support_dir();
    assert!(baaz_core::memory::mark(&support, &id).is_some(), "the session holds a mark");
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.archive_session(id.clone(), Some(window), cx)));
    vc.run_until_parked();
    assert_eq!(baaz_core::memory::mark(&support, &id), None, "archive clears the mark");
    let _ = std::fs::remove_dir_all(&notes);
    cleanup(&root, state);
}

fn tool_block(id: &str, kind: aui::protocol::ToolKind, target: &str, status: aui::protocol::ToolStatus) -> aui::protocol::Block {
    aui::protocol::Block::tool_call(aui::protocol::ToolCall {
        id: id.to_owned(),
        kind,
        verb: "Bash".to_owned(),
        target: target.to_owned(),
        status,
        duration_ms: None,
        body: aui::protocol::ToolBody::None,
        diff_stat: None,
    })
}

/// The memory rows Baaz added to the transcript: each one's note path.
fn memory_rows(vc: &mut gpui::VisualTestContext, runtime: &gpui::Entity<crate::session::SessionRuntime>) -> Vec<String> {
    vc.update(|_, cx| {
        runtime.read(cx).session().map(|session| {
            session.turns.iter().filter(|turn| turn.id().starts_with("memory-")).flat_map(|turn| turn.blocks().iter().filter_map(aui::protocol::Block::as_tool_call).map(|call| call.target)).collect()
        }).unwrap_or_default()
    })
}

/// docs/90 6.11 (F-142): a note changed in the memory folder by a shell
/// command (live: Claude updated a note with `cd …/memory && …`) is a
/// memory event like a Write: logged, indexed, and the transcript's memory
/// row; Baaz's own memory_save is not counted twice; and the index the
/// notice carries names memory_read, never the folder's path.
#[gpui::test]
fn a_note_changed_by_a_shell_command_is_a_memory_event(cx: &mut gpui::TestAppContext) {
    use aui::protocol::{Delta, ToolKind, ToolStatus, Turn, TurnMeta};
    let state = hermetic_state("memory-any-tool");
    let root = folder(&state.2, true);
    let notes = baaz_core::memory::project_dir(&root);
    let _ = std::fs::remove_dir_all(&notes);
    baaz_core::memory::save(&notes, &baaz_core::memory::Note { title: "Package manager".into(), description: "npm or pnpm".into(), kind: "project".into(), body: "Use npm.".into() }).expect("a note");
    let (factory, sent) = recording_factory();
    let (baaz, vc, id) = session_with(cx, &root, factory);
    let runtime = vc.update(|_, cx| baaz.read(cx).active.clone().unwrap().read(cx).runtime().clone());
    baaz_core::memory::forget_marks(&crate::store::support_dir(), std::slice::from_ref(&id));
    let fold = |vc: &mut gpui::VisualTestContext, deltas: Vec<Delta>| {
        vc.update(|_, cx| runtime.update(cx, |rt, cx| rt.test_provider_event(provider::ProviderEvent::Deltas { session_id: Some(id.clone()), deltas }, cx)));
        vc.run_until_parked();
    };
    vc.update(|_, cx| runtime.update(cx, |rt, cx| rt.test_provider_event(provider::ProviderEvent::TurnRunning { session_id: id.clone(), turn_id: "t-1".into() }, cx)));
    let shell = format!("cd {} && sed -i '' s/npm/pnpm/ package-manager.md", notes.display());
    vc.update(|_, cx| runtime.update(cx, |rt, cx| rt.test_provider_event(provider::ProviderEvent::Deltas {
        session_id: Some(id.clone()),
        deltas: vec![
            Delta::TurnStarted { turn: Turn::Assistant { id: "t-1".into(), blocks: Vec::new(), meta: TurnMeta::default(), timestamp: None } },
            Delta::BlockAdded { turn_id: "t-1".into(), block: tool_block("c-1", ToolKind::Shell, &shell, ToolStatus::Running) },
        ],
    }, cx)));
    // A fast command finishes the edit before the executor next runs.
    std::fs::write(notes.join("package-manager.md"), "---\nname: package-manager\ndescription: \"pnpm, never npm\"\nmetadata:\n  type: project\n---\n\nUse pnpm, never npm.\n").unwrap();
    fold(vc, vec![Delta::BlockUpdated { turn_id: "t-1".into(), block_index: 0, block: tool_block("c-1", ToolKind::Shell, &shell, ToolStatus::Success) }]);
    let log = std::fs::read_to_string(notes.join(baaz_core::memory::LOG)).unwrap_or_default();
    assert!(log.contains("· changed · Package manager"), "the shell's change is logged:\n{log}");
    assert_eq!(memory_rows(vc, &runtime), [notes.join("package-manager.md").to_string_lossy().into_owned()], "and drawn as the memory row");

    // A new note by the shell is indexed too; a call that changed nothing adds nothing.
    fold(vc, vec![Delta::BlockAdded { turn_id: "t-1".into(), block: tool_block("c-2", ToolKind::Shell, "cat > release-day.md", ToolStatus::Running) }]);
    std::fs::write(notes.join("release-day.md"), "Releases go out on Thursdays.\n").unwrap();
    fold(vc, vec![Delta::BlockUpdated { turn_id: "t-1".into(), block_index: 1, block: tool_block("c-2", ToolKind::Shell, "cat > release-day.md", ToolStatus::Success) }]);
    assert!(baaz_core::memory::list(&notes).iter().any(|(_, file, _)| file == "release-day.md"), "indexed");
    fold(vc, vec![Delta::BlockAdded { turn_id: "t-1".into(), block: tool_block("c-3", ToolKind::Shell, "ls", ToolStatus::Success) }]);
    assert_eq!(memory_rows(vc, &runtime).len(), 2, "two changes, two rows");

    // Baaz's own memory_save logs and draws itself: no second entry.
    let before = std::fs::read_to_string(notes.join(baaz_core::memory::LOG)).unwrap().matches("## ").count();
    baaz_core::memory::save(&notes, &baaz_core::memory::Note { title: "Dates".into(), description: "ISO".into(), kind: "project".into(), body: "YYYY-MM-DD.".into() }).unwrap();
    let save_call = aui::protocol::Block::tool_call(aui::protocol::ToolCall {
        id: "c-4".into(),
        kind: ToolKind::Mcp { server: "baaz".into(), tool: "mcp__baaz__memory_save".into() },
        verb: "memory_save".into(),
        target: String::new(),
        status: ToolStatus::Success,
        duration_ms: None,
        body: aui::protocol::ToolBody::None,
        diff_stat: None,
    });
    fold(vc, vec![Delta::BlockAdded { turn_id: "t-1".into(), block: save_call }]);
    assert_eq!(std::fs::read_to_string(notes.join(baaz_core::memory::LOG)).unwrap().matches("## ").count(), before + 1, "memory_save's own entry only");
    assert_eq!(memory_rows(vc, &runtime).len(), 2);

    // The notice to a provider that does not load the index itself names
    // memory_read and no path under the person's home.
    send_and_settle(vc, &runtime, &id, "next", "t-2");
    let next = last_sent(&sent, "next");
    assert!(next.contains("read one with memory_read") && !next.contains(&notes.display().to_string()), "{next}");
    let _ = std::fs::remove_dir_all(&notes);
    cleanup(&root, state);
}

#[gpui::test]
fn memory_baseline_is_ready_before_a_tool_can_edit(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("memory-open-baseline");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let executor = vc.executor().clone();
    baaz_core::memory::set_read_check(Some(Box::new(move || {
        assert!(!executor.is_main_thread(), "memory baseline IO ran on the foreground executor");
    })));
    let before = baaz_core::memory::manifest_reads_here();
    let rt = vc.update(|_, cx| cx.new(|cx| SessionRuntime::new("baseline".into(), "codex".into(), state.2.to_string_lossy().into_owned(), cx)));
    vc.run_until_parked();
    baaz_core::memory::set_read_check(None);
    assert_eq!(baaz_core::memory::manifest_reads_here() - before, 1, "the baseline precedes the first tool");
    drop(rt);
    restore_state(state);
}

/// A tool group re-sent on every call's status change reads the memory
/// folder once per call that newly ended, never once per update, and never
/// on the UI thread: the event handler queues the read and the memory row
/// lands after it.
#[gpui::test]
fn tool_updates_read_the_memory_folder_once_per_ended_call_off_the_ui_thread(cx: &mut gpui::TestAppContext) {
    use aui::protocol::{ActivityState, Block, Delta, ToolCall, ToolKind, ToolStatus, Turn, TurnMeta};
    let state = hermetic_state("memory-per-call");
    let root = folder(&state.2, true);
    let notes = baaz_core::memory::project_dir(&root);
    let _ = std::fs::remove_dir_all(&notes);
    baaz_core::memory::save(&notes, &baaz_core::memory::Note { title: "Package manager".into(), description: "npm or pnpm".into(), kind: "project".into(), body: "Use npm.".into() }).expect("a note");
    let (factory, _sent) = recording_factory();
    let (baaz, vc, id) = session_with(cx, &root, factory);
    let runtime = vc.update(|_, cx| baaz.read(cx).active.clone().unwrap().read(cx).runtime().clone());
    let call = |id: &str, status: ToolStatus| ToolCall { id: id.into(), kind: ToolKind::Shell, verb: "Bash".into(), target: "sed -i '' s/npm/pnpm/ package-manager.md".into(), status, duration_ms: None, body: aui::protocol::ToolBody::None, diff_stat: None };
    let group = |calls: Vec<ToolCall>| Block::ToolGroup { calls, summary: "Edited notes".into(), state: ActivityState::Working };
    // Folds `deltas` and says how many folder reads the handler made on
    // the UI thread, and how many happened in all once it settled.
    let fold = |vc: &mut gpui::VisualTestContext, deltas: Vec<Delta>| -> (u64, u64) {
        let executor = vc.update(|_, cx| cx.background_executor().clone());
        baaz_core::memory::set_read_check(Some(Box::new(move || {
            assert!(!executor.is_main_thread(), "the foreground executor touched the memory folder");
        })));
        let before = baaz_core::memory::manifest_reads_here();
        let on_ui = vc.update(|_, cx| {
            let start = baaz_core::memory::manifest_reads_here();
            runtime.update(cx, |rt, cx| rt.test_provider_event(provider::ProviderEvent::Deltas { session_id: Some(id.clone()), deltas }, cx));
            baaz_core::memory::manifest_reads_here() - start
        });
        vc.run_until_parked();
        baaz_core::memory::set_read_check(None);
        (on_ui, baaz_core::memory::manifest_reads_here() - before)
    };
    vc.update(|_, cx| runtime.update(cx, |rt, cx| rt.test_provider_event(provider::ProviderEvent::TurnRunning { session_id: id.clone(), turn_id: "t-1".into() }, cx)));
    let (on_ui, all) = fold(vc, vec![
        Delta::TurnStarted { turn: Turn::Assistant { id: "t-1".into(), blocks: Vec::new(), meta: TurnMeta::default(), timestamp: None } },
        Delta::BlockAdded { turn_id: "t-1".into(), block: group(vec![call("c-1", ToolStatus::Running), call("c-2", ToolStatus::Running)]) },
    ]);
    assert_eq!((on_ui, all), (0, 0), "tool start reuses the baseline gathered at open");
    std::fs::write(notes.join("package-manager.md"), "---\nname: package-manager\ndescription: \"pnpm, never npm\"\nmetadata:\n  type: project\n---\n\nUse pnpm, never npm.\n").unwrap();
    let ended = || group(vec![call("c-1", ToolStatus::Success), call("c-2", ToolStatus::Running)]);
    let (on_ui, all) = fold(vc, vec![Delta::BlockUpdated { turn_id: "t-1".into(), block_index: 0, block: ended() }]);
    assert_eq!((on_ui, all), (0, 1), "c-1 ended: one read, off the UI thread");
    assert_eq!(memory_rows(vc, &runtime), [notes.join("package-manager.md").to_string_lossy().into_owned()], "the change's row landed");
    for _ in 0..5 {
        let (on_ui, all) = fold(vc, vec![Delta::BlockUpdated { turn_id: "t-1".into(), block_index: 0, block: ended() }]);
        assert_eq!((on_ui, all), (0, 0), "the same ended call re-sent reads nothing");
    }
    let (_, all) = fold(vc, vec![Delta::BlockUpdated { turn_id: "t-1".into(), block_index: 0, block: group(vec![call("c-1", ToolStatus::Success), call("c-2", ToolStatus::Success)]) }]);
    assert_eq!(all, 1, "c-2 ending reads once more");
    assert_eq!(memory_rows(vc, &runtime).len(), 1, "nothing else changed");
    let _ = std::fs::remove_dir_all(&notes);
    cleanup(&root, state);
}
