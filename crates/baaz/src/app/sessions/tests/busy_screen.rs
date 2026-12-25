//! Plan 101 F12: the window while work goes on. A card keeps its place while
//! the turn grows, Send stays Send, Stop says what goes on, a queue folds to
//! its count, and a link written against another folder still opens.

use super::checkpoints::{cleanup, folder, session_with};
use super::*;
use crate::overlays::DialogAction;
use aui_protocol::{Block, Delta, QuestionOption, Turn, TurnMeta};

type Runtime = gpui::Entity<crate::session::SessionRuntime>;

fn runtime(baaz: &gpui::Entity<Harness>, vc: &mut gpui::VisualTestContext) -> Runtime {
    vc.update(|_, cx| baaz.read(cx).active.clone().expect("open").read(cx).runtime().clone())
}

fn fold(runtime: &Runtime, vc: &mut gpui::VisualTestContext, id: &str, deltas: Vec<Delta>) {
    let event = provider::ProviderEvent::Deltas { session_id: Some(id.to_owned()), deltas };
    vc.update(|_, cx| runtime.update(cx, |rt, cx| rt.fold_provider_events(vec![event], cx)));
    for _ in 0..3 {
        vc.run_until_parked();
        vc.update(|window, _| window.refresh());
    }
    vc.run_until_parked();
}

/// A turn that runs, with a long reply already in it.
fn running_turn(runtime: &Runtime, vc: &mut gpui::VisualTestContext, id: &str) {
    vc.update(|_, cx| {
        let event = provider::ProviderEvent::TurnRunning { session_id: id.to_owned(), turn_id: "t-1".into() };
        runtime.update(cx, |rt, cx| rt.fold_provider_events(vec![event], cx));
    });
    let start = Delta::TurnStarted { turn: Turn::Assistant { id: "t-1".into(), blocks: Vec::new(), meta: TurnMeta::default(), timestamp: None } };
    fold(runtime, vc, id, vec![start]);
    for _ in 0..6 {
        fold(runtime, vc, id, vec![text(4)]);
    }
}

fn text(paragraphs: usize) -> Delta {
    let words = ("A press is a frame, a bed and a screw, and the rest is patience. ".repeat(8) + "\n\n").repeat(paragraphs);
    Delta::BlockAdded { turn_id: "t-1".into(), block: Block::Text { text: words, streaming: false } }
}

fn question() -> Delta {
    let option = |label: &str, key: &str| QuestionOption { label: label.into(), description: String::new(), key: key.into(), preview: None };
    let block = Block::Question {
        id: "ask-1".into(),
        header: "Tamil".into(),
        prompt: "Keep the approved wording?".into(),
        subtitle: String::new(),
        options: vec![option("Keep it", "1"), option("Revert it", "2"), option("Ask later", "3")],
        multi: false,
        allow_other: false,
        answer: None,
        timeout_ms: None,
    };
    Delta::BlockAdded { turn_id: "t-1".into(), block }
}

fn centre(vc: &mut gpui::VisualTestContext, selector: &'static str) -> gpui::Point<gpui::Pixels> {
    vc.debug_bounds(selector).unwrap_or_else(|| panic!("{selector} is drawn")).center()
}

/// 101b item 29: the transcript grew under a card, and the press meant for
/// the first option took the second. Rows added while the card waits move
/// nothing; the press lands on the option it was aimed at. Answered, the
/// list follows its end again.
#[gpui::test]
fn a_card_option_press_survives_transcript_growth(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("card-growth");
    let root = folder(&state.2, true);
    let (baaz, vc, id) = session_with(cx, &root, scripted_factory());
    vc.simulate_resize(gpui::size(gpui::px(1200.0), gpui::px(800.0)));
    let rt = runtime(&baaz, vc);
    running_turn(&rt, vc, &id);
    fold(&rt, vc, &id, vec![question()]);
    let aimed = centre(vc, "question-option-0");
    let band = vc.debug_bounds("composer-band").expect("the band").top();
    assert!(aimed.y < band, "the list went to the card when it came: {aimed:?} under {band:?}");
    for paragraphs in [1, 4, 6] {
        fold(&rt, vc, &id, vec![text(paragraphs)]);
        assert_eq!(centre(vc, "question-option-0"), aimed, "rows under the card never move it");
    }
    // Nor does what comes to stand over the composer.
    vc.update(|_, cx| rt.update(cx, |rt, cx| rt.hold_for_test("one", cx)));
    fold(&rt, vc, &id, vec![]);
    assert_eq!(centre(vc, "question-option-0"), aimed, "a queued message never moves it");
    vc.simulate_click(aimed, gpui::Modifiers::none());
    let picked = vc.update(|_, cx| baaz.read(cx).active.clone().expect("open").read(cx).picked_for_test("ask-1"));
    assert_eq!(picked, Some(vec![0]), "the press took the option it was aimed at");
    let Delta::BlockAdded { block: Block::Question { id: card, header, prompt, subtitle, options, multi, allow_other, timeout_ms, .. }, .. } = question() else { unreachable!() };
    let answer = Some(aui_protocol::Answer { selected: vec![0], other: None });
    let answered = Block::Question { id: card, header, prompt, subtitle, options, multi, allow_other, answer, timeout_ms };
    fold(&rt, vc, &id, vec![Delta::BlockUpdated { turn_id: "t-1".into(), block_index: 6, block: answered }, text(1)]);
    assert!(vc.update(|_, cx| baaz.read(cx).active.clone().expect("open").read(cx).at_transcript_end()), "nothing waits: the end is followed again");
    cleanup(&root, state);
}

/// A worker's question stands where it is when the lead's turn ends and its
/// steps fold away above it, and when what stood over the composer goes.
#[gpui::test]
fn a_held_card_stays_when_the_turn_folds_and_the_queue_goes(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("card-fold");
    let root = folder(&state.2, true);
    let (baaz, vc, id) = session_with(cx, &root, scripted_factory());
    vc.simulate_resize(gpui::size(gpui::px(1200.0), gpui::px(800.0)));
    let rt = runtime(&baaz, vc);
    // An earlier answer, so there is something above once this turn folds.
    let Delta::BlockAdded { block, .. } = text(12) else { unreachable!() };
    let before = Turn::Assistant { id: "t-0".into(), blocks: vec![block], meta: TurnMeta::default(), timestamp: None };
    fold(&rt, vc, &id, vec![Delta::TurnStarted { turn: before }, Delta::TurnFinished { turn_id: "t-0".into(), meta: TurnMeta::default() }]);
    running_turn(&rt, vc, &id);
    let command = Block::ToolCall {
        id: "call-1".into(),
        kind: aui_protocol::ToolKind::Shell,
        verb: "Ran".into(),
        target: "npm test".into(),
        status: aui_protocol::ToolStatus::Success,
        duration_ms: Some(900),
        body: aui_protocol::ToolBody::Shell { output_lines: Vec::new(), exit_code: Some(0), live: false },
        diff_stat: None,
    };
    fold(&rt, vc, &id, vec![Delta::BlockAdded { turn_id: "t-1".into(), block: command }, text(2)]);
    vc.update(|_, cx| rt.update(cx, |rt, cx| ["one", "two", "three"].into_iter().for_each(|words| rt.hold_for_test(words, cx))));
    vc.update(|_, cx| rt.update(cx, |rt, cx| rt.post_escalation("esc-1", "task-1", "Audit", "Which palette is it?", vec!["Warm".into(), "Cool".into()], cx)));
    fold(&rt, vc, &id, vec![]);
    let aimed = centre(vc, "question-option-0");
    let stays = |vc: &mut gpui::VisualTestContext, when: &str| {
        let now = centre(vc, "question-option-0");
        assert!(f32::from(now.y - aimed.y).abs() < 1.5, "{when}: it stood at {aimed:?} and is at {now:?}");
    };
    vc.update(|_, cx| rt.update(cx, |rt, cx| rt.drop_held_for_test(cx)));
    fold(&rt, vc, &id, vec![]);
    stays(vc, "the queue went");
    fold(&rt, vc, &id, vec![Delta::TurnFinished { turn_id: "t-1".into(), meta: TurnMeta::default() }]);
    stays(vc, "the turn ended and folded");
    cleanup(&root, state);
}

/// The workers' row came over a card that waited and hid its buttons, with a
/// banner saying to jump to it (live, 25 Dec): the card moves up clear of it.
#[gpui::test]
fn a_card_covered_from_below_moves_clear(cx: &mut gpui::TestAppContext) {
    use aui::transcript::{WorkerRow, WorkerState};
    let state = hermetic_state("card-covered");
    let root = folder(&state.2, true);
    let (baaz, vc, id) = session_with(cx, &root, scripted_factory());
    vc.simulate_resize(gpui::size(gpui::px(1200.0), gpui::px(800.0)));
    vc.update(|_, cx| cx.set_reduce_motion(true));
    let rt = runtime(&baaz, vc);
    let Delta::BlockAdded { block, .. } = text(12) else { unreachable!() };
    let before = Turn::Assistant { id: "t-0".into(), blocks: vec![block], meta: TurnMeta::default(), timestamp: None };
    fold(&rt, vc, &id, vec![Delta::TurnStarted { turn: before }, Delta::TurnFinished { turn_id: "t-0".into(), meta: TurnMeta::default() }]);
    running_turn(&rt, vc, &id);
    fold(&rt, vc, &id, vec![text(6)]);
    vc.update(|_, cx| rt.update(cx, |rt, cx| rt.post_escalation("esc-1", "task-1", "Audit", "Which palette is it?", vec!["Warm".into(), "Cool".into()], cx)));
    fold(&rt, vc, &id, vec![]);
    // The turn that asked ends and folds: the list stands on the card now,
    // not on its end, so nothing under it moves it.
    fold(&rt, vc, &id, vec![Delta::TurnFinished { turn_id: "t-1".into(), meta: TurnMeta::default() }]);
    fold(&rt, vc, &id, vec![]);
    let last = |vc: &mut gpui::VisualTestContext| vc.debug_bounds("question-option-1").expect("drawn").bottom();
    let band = |vc: &mut gpui::VisualTestContext| vc.debug_bounds("composer-band").expect("the band").top();
    let (stood, clear) = (last(vc), band(vc) - last(vc));
    let row = WorkerRow { id: "w0".into(), title: "Audit".into(), provider: "Codex".into(), state: WorkerState::Running, note: "".into(), elapsed: "4m".into(), tasks: Vec::new() };
    vc.update(|_, cx| rt.update(cx, |rt, cx| {
        rt.set_workers(vec![row], Vec::new(), cx);
        ["one", "two", "three"].into_iter().for_each(|words| rt.hold_for_test(words, cx));
    }));
    fold(&rt, vc, &id, vec![]);
    fold(&rt, vc, &id, vec![]);
    assert!(last(vc) < stood, "it stood at {stood:?} and is at {:?}", last(vc));
    assert!(band(vc) - last(vc) >= clear - gpui::px(1.5), "its foot is clear of what came: {:?} of {clear:?}", band(vc) - last(vc));
    let view = vc.update(|_, cx| baaz.read(cx).active.clone().expect("open"));
    assert_eq!(vc.update(|_, cx| view.update(cx, |view, cx| view.needs_you_words(cx))), None, "in front, so no banner");
    // A reader who scrolls it out of view is left where they went.
    vc.update(|_, cx| view.update(cx, |view, cx| view.jump_list(crate::session::ListJump::Row(0), cx)));
    fold(&rt, vc, &id, vec![]);
    assert!(vc.update(|_, cx| view.update(cx, |view, cx| view.needs_you_words(cx))).is_some());
    cleanup(&root, state);
}

/// The waiting banner opens the card it speaks of, wherever the transcript
/// has grown to, and says what is asked.
#[gpui::test]
fn the_waiting_banner_goes_to_its_card(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("banner-card");
    let root = folder(&state.2, true);
    let (baaz, vc, id) = session_with(cx, &root, scripted_factory());
    vc.simulate_resize(gpui::size(gpui::px(1200.0), gpui::px(800.0)));
    let rt = runtime(&baaz, vc);
    running_turn(&rt, vc, &id);
    fold(&rt, vc, &id, vec![question()]);
    fold(&rt, vc, &id, vec![text(20)]);
    let view = vc.update(|_, cx| baaz.read(cx).active.clone().expect("open"));
    vc.update(|_, cx| view.update(cx, |view, cx| view.jump_list(crate::session::ListJump::Tail, cx)));
    fold(&rt, vc, &id, vec![]);
    let banner = |vc: &mut gpui::VisualTestContext| vc.update(|_, cx| view.update(cx, |view, cx| view.needs_you_words(cx)));
    assert_eq!(banner(vc).as_deref(), Some("It asks: Keep the approved wording?"));
    vc.update(|_, cx| view.update(cx, |view, cx| view.go_to_waiting_card(cx)));
    fold(&rt, vc, &id, vec![]);
    let band = vc.debug_bounds("composer-band").expect("the band").top();
    assert!(centre(vc, "question-option-2").y < band, "the whole card is in view");
    assert_eq!(banner(vc), None, "the card is in front of the reader");
    assert!(vc.debug_bounds("question-option-0").is_some());
    // They were at the end before the banner took them to the card: once it
    // is answered they are again.
    let Delta::BlockAdded { block: Block::Question { id: card, header, prompt, subtitle, options, multi, allow_other, timeout_ms, .. }, .. } = question() else { unreachable!() };
    let answer = Some(aui_protocol::Answer { selected: vec![1], other: None });
    let answered = Block::Question { id: card, header, prompt, subtitle, options, multi, allow_other, answer, timeout_ms };
    fold(&rt, vc, &id, vec![Delta::BlockUpdated { turn_id: "t-1".into(), block_index: 6, block: answered }]);
    assert!(vc.update(|_, cx| view.read(cx).at_transcript_end()), "back at the end");
    cleanup(&root, state);
}

/// A worker's question waits in its lead's conversation for as long as the
/// lead's own turn goes on, or after it: out of view, the banner speaks of
/// it and goes to it, and the workers' own list gives it the room.
#[gpui::test]
fn a_workers_question_out_of_view_has_a_banner(cx: &mut gpui::TestAppContext) {
    use aui::transcript::{WorkerRow, WorkerState};
    let state = hermetic_state("banner-worker");
    let root = folder(&state.2, true);
    let (baaz, vc, id) = session_with(cx, &root, scripted_factory());
    vc.simulate_resize(gpui::size(gpui::px(1200.0), gpui::px(800.0)));
    // The fold's motion runs on the wall clock: reduced motion lands it at once.
    vc.update(|_, cx| cx.set_reduce_motion(true));
    let rt = runtime(&baaz, vc);
    running_turn(&rt, vc, &id);
    let view = vc.update(|_, cx| baaz.read(cx).active.clone().expect("open"));
    let rows = (0..6).map(|n| WorkerRow { id: format!("w{n}").into(), title: "Audit".into(), provider: "Codex".into(), state: WorkerState::Running, note: "".into(), elapsed: "4m".into(), tasks: Vec::new() }).collect();
    vc.update(|_, cx| rt.update(cx, |rt, cx| rt.set_workers(rows, Vec::new(), cx)));
    fold(&rt, vc, &id, vec![]);
    let foot = |vc: &mut gpui::VisualTestContext| f32::from(vc.debug_bounds("workers-foot").expect("the workers").size.height);
    let open = foot(vc);
    vc.update(|_, cx| rt.update(cx, |rt, cx| rt.post_escalation("esc-1", "task-1", "Audit", "Which palette is it?", vec!["Warm".into(), "Cool".into()], cx)));
    fold(&rt, vc, &id, vec![]);
    assert!(foot(vc) < open / 2.0, "one line while the card waits: {} of {open}", foot(vc));
    let banner = |vc: &mut gpui::VisualTestContext| vc.update(|_, cx| view.update(cx, |view, cx| view.needs_you_words(cx)));
    assert_eq!(banner(vc), None, "it came into view");
    fold(&rt, vc, &id, vec![text(20)]);
    vc.update(|_, cx| view.update(cx, |view, cx| view.jump_list(crate::session::ListJump::Row(0), cx)));
    fold(&rt, vc, &id, vec![]);
    assert_eq!(banner(vc).as_deref(), Some("It asks: Which palette is it?"));
    cleanup(&root, state);
}

/// While a turn runs Send queues what is typed; Stop is its own button.
#[gpui::test]
fn send_while_busy_queues_and_never_stops(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("busy-send");
    let root = folder(&state.2, true);
    let (baaz, vc, id) = session_with(cx, &root, scripted_factory());
    vc.simulate_resize(gpui::size(gpui::px(1200.0), gpui::px(800.0)));
    let rt = runtime(&baaz, vc);
    running_turn(&rt, vc, &id);
    let view = vc.update(|_, cx| baaz.read(cx).active.clone().expect("open"));
    vc.update(|window, cx| view.update(cx, |view, cx| view.set_draft("and run the slow tests".into(), window, cx)));
    vc.run_until_parked();
    let send = centre(vc, "composer-send");
    vc.simulate_click(send, gpui::Modifiers::none());
    vc.run_until_parked();
    vc.update(|_, cx| {
        assert!(rt.read(cx).turn.busy(), "the turn goes on");
    });
    // The stand-in takes no words into a running turn and says so: they were sent.
    let said = vc.update(|_, cx| rt.read(cx).notices.banner_text().map(|text| text.to_string()));
    assert_eq!(said, Some(crate::providers::not_available(ProviderId::Codex)), "the press sent the words");
    assert_eq!(vc.update(|_, cx| rt.read(cx).person_stop_for_test()), None, "and stopped nothing");
    assert!(vc.debug_bounds("composer-stop").is_some(), "Stop stands beside it");
    cleanup(&root, state);
}

/// Stop on a lead whose workers still run asks first and says they go on;
/// Cancel stops nothing, and with none running Stop stops at once.
#[gpui::test]
fn stop_with_running_workers_asks_first(cx: &mut gpui::TestAppContext) {
    use aui::transcript::{WorkerRow, WorkerState};
    let state = hermetic_state("busy-stop");
    let root = folder(&state.2, true);
    let (baaz, vc, id) = session_with(cx, &root, scripted_factory());
    vc.simulate_resize(gpui::size(gpui::px(1200.0), gpui::px(800.0)));
    let rt = runtime(&baaz, vc);
    running_turn(&rt, vc, &id);
    let worker = |n: usize, state| WorkerRow { id: format!("w{n}").into(), title: "Audit".into(), provider: "Codex".into(), state, note: "".into(), elapsed: "4m".into(), tasks: Vec::new() };
    let rows = vec![worker(0, WorkerState::Running), worker(1, WorkerState::Passed), worker(2, WorkerState::Waiting)];
    vc.update(|_, cx| rt.update(cx, |rt, cx| rt.set_workers(rows, Vec::new(), cx)));
    vc.run_until_parked();
    let stop = centre(vc, "composer-stop");
    vc.simulate_click(stop, gpui::Modifiers::none());
    vc.run_until_parked();
    let dialog = |vc: &mut gpui::VisualTestContext| vc.update(|_, cx| baaz.read(cx).overlays.read(cx).dialog().map(|d| (d.action, d.detail.clone(), d.archive_target.clone())));
    let (action, detail, target) = dialog(vc).expect("it asks");
    assert_eq!(action, DialogAction::StopTurn);
    assert_eq!(detail, "Its 2 workers keep running and report when they finish.");
    assert!(vc.update(|_, cx| rt.read(cx).turn.busy()), "nothing stopped yet");
    vc.update(|_, cx| baaz.update(cx, |harness, cx| harness.close_dialog(cx)));
    vc.run_until_parked();
    assert_eq!(vc.update(|_, cx| rt.read(cx).person_stop_for_test()), None, "Cancel stops nothing");
    vc.update(|_, cx| baaz.update(cx, |harness, cx| harness.confirm_stop_dialog(Some(format!("{id}\nt-0")), cx)));
    vc.run_until_parked();
    assert_eq!(vc.update(|_, cx| rt.read(cx).person_stop_for_test()), None, "a turn that ended is not the one running now");
    vc.update(|_, cx| baaz.update(cx, |harness, cx| harness.confirm_stop_dialog(target, cx)));
    vc.run_until_parked();
    assert_eq!(vc.update(|_, cx| rt.read(cx).person_stop_for_test()).as_deref(), Some("t-1"), "its Stop is the person's");
    cleanup(&root, state);
}

/// Several queued messages are one line until the person opens it.
#[gpui::test]
fn a_queue_of_several_folds_to_its_count(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("busy-queue");
    let root = folder(&state.2, true);
    let (baaz, vc, id) = session_with(cx, &root, scripted_factory());
    vc.simulate_resize(gpui::size(gpui::px(1200.0), gpui::px(800.0)));
    let rt = runtime(&baaz, vc);
    running_turn(&rt, vc, &id);
    let stack = |vc: &mut gpui::VisualTestContext| f32::from(vc.debug_bounds("session-stack").expect("the stack").size.height);
    vc.update(|_, cx| rt.update(cx, |rt, cx| rt.hold_for_test("one", cx)));
    fold(&rt, vc, &id, vec![]);
    assert!(vc.debug_bounds("queue-count").is_none(), "one message shows itself");
    let one = stack(vc);
    vc.update(|_, cx| rt.update(cx, |rt, cx| ["two", "three", "four"].into_iter().for_each(|words| rt.hold_for_test(words, cx))));
    fold(&rt, vc, &id, vec![]);
    let count = centre(vc, "queue-count");
    assert!(stack(vc) <= one + 8.0, "four take the room of one: {} against {one}", stack(vc));
    vc.simulate_click(count, gpui::Modifiers::none());
    fold(&rt, vc, &id, vec![]);
    assert!(stack(vc) > one * 3.0, "opened, each has its row");
    cleanup(&root, state);
}

/// A path written against a folder the session worked in opens there; a
/// path no such folder holds opens the one file that ends in it, and two
/// such files are no answer.
#[test]
fn a_relative_link_resolves_against_a_folder_the_session_touched() {
    use crate::session::render::find_named;
    let dir = std::env::temp_dir().join(format!("baaz-touched-link-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    for file in ["docs/evidence/notes.md", "docs/evidence/shots/before.png", "app/shots/after.png", "a/same.md", "b/same.md"] {
        let path = dir.join(file);
        std::fs::create_dir_all(path.parent().expect("a folder")).expect("folder");
        std::fs::write(path, "x").expect("file");
    }
    let touched = ["docs/evidence/notes.md".to_owned()];
    let listed: Vec<String> = ["app/shots/after.png", "a/same.md", "b/same.md"].map(str::to_owned).into();
    let find = |link: &str| find_named(&dir, &dir.join(link), &touched, &listed);
    assert_eq!(find("shots/before.png"), Some(dir.join("docs/evidence/shots/before.png")));
    assert_eq!(find("after.png"), Some(dir.join("app/shots/after.png")));
    assert_eq!(find("same.md"), None, "two files end in it");
    assert_eq!(find("gone.md"), None);
    assert_eq!(find_named(&dir, std::path::Path::new("/elsewhere/notes.md"), &touched, &listed), None, "an outside path is its own");
    let _ = std::fs::remove_dir_all(&dir);
}

/// 101b item 4: "9 needs you" in the block, 3 on the sidebar's Needs you.
/// The Workers block, the sidebar's rows and its Needs you, the folded
/// lead's own words and the Dock badge read one state of each task.
#[gpui::test]
fn every_surface_shows_the_same_counts(cx: &mut gpui::TestAppContext) {
    use baaz_core::tasks::{Status, Task};
    let state = hermetic_state("one-count");
    let root = folder(&state.2, true);
    let (baaz, vc, lead) = session_with(cx, &root, scripted_factory());
    let task = |n: usize, status: Status| Task {
        id: format!("t{n}"),
        lead_session: lead.clone(),
        worker_session: Some(format!("w{n}")),
        title: format!("Task {n}"),
        status,
        verdict: match status {
            Status::NeedsYou => Some(serde_json::json!({"needs_you": "the worker went quiet"})),
            Status::Passed => Some(serde_json::json!({"passed": true, "criteria": []})),
            _ => None,
        },
        ..Task::blank()
    };
    let tasks: Vec<Task> = [Status::NeedsYou, Status::NeedsYou, Status::Running, Status::Passed].into_iter().enumerate().map(|(n, s)| task(n, s)).collect();
    let (rows, _) = crate::orchestra::workers_view(&tasks, 0, &Default::default(), &Default::default());
    assert_eq!(aui::transcript::workers_headline(&rows), "2 needs you · 1 working · 1 finished, not checked");
    vc.update(|_, cx| {
        baaz.update(cx, |h, cx| {
            h.session_list.update(cx, |list, cx| {
                // One nobody wrote in is not listed yet.
                list.sessions.retain(|row| row.id != lead);
                let mut row = crate::sidebar::local_started_row(&lead, "The lead".into(), None, None, crate::clock::now_local());
                (row.running, row.turns) = (false, 1);
                list.sessions.push(row);
                for task in &tasks {
                    let id = task.worker_session.clone().unwrap();
                    let mut row = crate::sidebar::local_started_row(&id, task.title.clone(), None, None, crate::clock::now_local());
                    // Every worker's own turn is over: only its task speaks.
                    row.running = false;
                    row.turns = 1;
                    list.sessions.push(row);
                    list.set_worker_lead(&id, &lead, cx);
                }
                list.set_task_marks(&lead, crate::orchestra::task_marks(&tasks), cx);
            });
            h.check_attention(cx);
        });
        assert_eq!(crate::attention::Notifier::badge(cx), Some(2), "the Dock badge");
        let h = baaz.read(cx);
        let facts = h.list_facts(cx);
        let list = h.session_list.read(cx);
        let visible = list.visible(&facts, cx);
        assert_eq!(crate::attention::waiting(visible.iter()).len(), 2, "the sidebar's Needs you");
        let grouping = list.grouping(&facts, cx);
        let rows: Vec<&aui::nav::SessionSummary> = match grouping.as_ref() {
            crate::sidebar::Grouping::Project(groups) => groups.iter().flat_map(|g| &g.sessions).collect(),
            crate::sidebar::Grouping::Date(groups) => groups.iter().flat_map(|g| &g.sessions).collect(),
            crate::sidebar::Grouping::Status(groups) => groups.iter().flat_map(|g| &g.sessions).collect(),
        };
        let fold = rows.iter().find(|row| row.id.as_ref() == lead).and_then(|row| row.fold).expect("the lead's row");
        assert_eq!((fold.needs_you, fold.running), (2, 1), "the lead's row");
    });
    // The person opens a worker that waits: it leads nothing itself, and
    // the count stands.
    vc.update(|_, cx| {
        baaz.update(cx, |h, cx| {
            h.session_list.update(cx, |list, cx| list.set_task_marks("w0", crate::orchestra::task_marks(&[]), cx));
            h.check_attention(cx);
        });
        assert_eq!(crate::attention::Notifier::badge(cx), Some(2), "the Dock badge, with a worker open");
    });
    // 101b item 26: what the person folds or opens holds for how the
    // workers stood then, and never outlives it.
    let mut press = |open: bool| {
        vc.update(|_, cx| {
            baaz.update(cx, |h, cx| h.fold_lead(lead.clone(), open, cx));
            let layout = crate::layout::Layout::get(cx);
            (layout.folded_leads.len(), layout.opened_leads.len())
        })
    };
    assert_eq!((press(false), press(true), press(false)), ((1, 0), (0, 0), (1, 0)), "while they work: folded, as it was, folded");
    vc.update(|_, cx| {
        let done: Vec<Task> = tasks.iter().map(|one| Task { status: Status::Passed, verdict: None, ..one.clone() }).collect();
        baaz.update(cx, |h, cx| h.session_list.update(cx, |list, cx| list.set_task_marks(&lead, crate::orchestra::task_marks(&done), cx)));
    });
    let mut press = |open: bool| {
        vc.update(|_, cx| {
            baaz.update(cx, |h, cx| h.fold_lead(lead.clone(), open, cx));
            let layout = crate::layout::Layout::get(cx);
            (layout.folded_leads.len(), layout.opened_leads.len())
        })
    };
    assert_eq!((press(true), press(false), press(true)), ((0, 1), (0, 0), (0, 1)), "once they settled the fold is over: opened, as it was, opened");
    vc.update(|_, cx| {
        baaz.update(cx, |h, cx| h.session_list.update(cx, |list, cx| list.set_task_marks(&lead, crate::orchestra::task_marks(&tasks), cx)));
        let layout = crate::layout::Layout::get(cx);
        assert_eq!((layout.folded_leads.len(), layout.opened_leads.len()), (0, 0), "a second batch starts afresh");
    });
    cleanup(&root, state);
}

/// 101b item 7, drawn: the card stands on the worker's own screen, its
/// link goes to the lead, and a question that waits keeps the room.
#[gpui::test]
fn the_own_task_card_is_drawn_and_leads_back(cx: &mut gpui::TestAppContext) {
    use baaz_core::tasks::{Status, Task};
    let state = hermetic_state("busy-own-task");
    let root = folder(&state.2, true);
    let (baaz, vc, id) = session_with(cx, &root, scripted_factory());
    vc.simulate_resize(gpui::size(gpui::px(1200.0), gpui::px(800.0)));
    // The card's motion runs on the wall clock: reduced motion lands it at once.
    vc.update(|_, cx| cx.set_reduce_motion(true));
    let rt = runtime(&baaz, vc);
    running_turn(&rt, vc, &id);
    assert!(vc.debug_bounds("workers-foot").is_none(), "no task, no card");
    let went = std::rc::Rc::new(std::cell::RefCell::new(None));
    vc.update(|_, cx| {
        let view = baaz.read(cx).active.clone().expect("the open session");
        let went = went.clone();
        cx.subscribe(&view, move |_, event: &crate::session::SessionEvent, _| {
            if let crate::session::SessionEvent::HandoffOpenSession { destination } = event {
                *went.borrow_mut() = Some(destination.clone());
            }
        })
        .detach();
        let task = Task { prompt: "Fold the trip commands. ".repeat(60), status: Status::Running, started_at: Some(0), ..Task::blank() };
        rt.update(cx, |rt, cx| {
            rt.delegation.own_task_open = true;
            rt.set_own_task("the-lead".into(), crate::orchestra::own_task(&task, "its lead".into(), 60_000), cx);
        });
    });
    vc.run_until_parked();
    let foot = |vc: &mut gpui::VisualTestContext| f32::from(vc.debug_bounds("workers-foot").expect("the card").size.height);
    assert!(foot(vc) > 200.0, "opened, it shows what was asked: {}", foot(vc));
    let give = |vc: &mut gpui::VisualTestContext, prompt: String| {
        let task = Task { prompt, ..Task::blank() };
        vc.update(|_, cx| rt.update(cx, |rt, cx| rt.set_own_task("the-lead".into(), crate::orchestra::own_task(&task, "its lead".into(), 0), cx)));
        vc.run_until_parked();
    };
    fold(&rt, vc, &id, vec![question()]);
    assert!(foot(vc) <= 200.0, "a question waits: {}", foot(vc));
    // Short, all of it fits there still.
    give(vc, "Fold them.".into());
    // The shorter card stands in its place a frame later.
    fold(&rt, vc, &id, vec![]);
    let link = centre(vc, "own-task-lead");
    vc.simulate_click(link, gpui::Modifiers::none());
    vc.run_until_parked();
    assert_eq!(went.borrow().as_deref(), Some("the-lead"));
    cleanup(&root, state);
}

/// 101b item 7: a worker's own screen showed its title and branch only. It
/// says who asked for what, how much of the budget is used, what decides
/// whether it passes, and why it stands still.
#[test]
fn a_workers_own_screen_shows_its_task() {
    use baaz_core::tasks::{Budget, Criterion, Proof, Status, Task};
    let mut task = Task {
        prompt: "Fold the trip commands.".into(),
        criteria: vec![Criterion { text: "The tests pass".into(), proof: Proof::NotProven }],
        scope: vec!["src/trip".into()],
        status: Status::Running,
        budget: Budget { tokens: 2_000_000, minutes: 120 },
        used_tokens: 340_000,
        started_at: Some(0),
        ..Task::blank()
    };
    let notes = |own: &aui::transcript::OwnTask| own.notes.iter().map(|(name, words)| format!("{name}: {words}")).collect::<Vec<_>>();
    let own = crate::orchestra::own_task(&task, "\u{201c}Calm\u{201d}".into(), 31 * 60_000);
    assert_eq!(own.used, "340k of 2M tokens, 31 of 120 minutes");
    assert_eq!(notes(&own), ["What it was asked: Fold the trip commands.", "What done looks like: The tests pass", "The files it may change: src/trip"]);
    // Baaz stopped it: that comes first, and its clock stands.
    task.status = Status::NeedsYou;
    task.updated_at = 40 * 60_000;
    task.verdict = Some(serde_json::json!({"needs_you": "the worker went quiet", "judged": {"commits": 1, "criteria": [{"criterion": "The tests pass", "state": "met", "by": "the check"}]}}));
    let own = crate::orchestra::own_task(&task, "its lead".into(), 900 * 60_000);
    assert_eq!(own.used, "340k of 2M tokens, 40 of 120 minutes");
    assert_eq!(notes(&own)[0], "Why it stands still: the worker went quiet \u{b7} 1 commit");
    assert_eq!((own.lines.len(), own.lines[0].state), (1, aui::transcript::CriterionState::Met));
}
