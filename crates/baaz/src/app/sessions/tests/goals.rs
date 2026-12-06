//! Goals over the scripted provider (docs/85 Stage 15): a message sets a
//! goal, Baaz runs the project's check after each goal turn and sends the
//! failing tail once, the ceiling pauses it with one progress note, the
//! offer chip sets nothing by itself, a usage wait resumes by itself, and a
//! relaunch resends once. The check runs in a temp folder; no real CLI.

use super::checkpoints::{cleanup, folder, session_with};
use super::undo::recording_factory_numbered;
use super::*;
use baaz_core::goals::GoalState;

fn goal_of(rt: &gpui::Entity<SessionRuntime>, vc: &mut gpui::VisualTestContext) -> baaz_core::goals::Goal {
    vc.update(|_, cx| rt.read(cx).goal.clone().expect("a goal"))
}

/// A turn of the session finishes, as the provider would fold it (the
/// scripted lane here pumps no events of its own).
pub(super) fn finish_turn(rt: &gpui::Entity<SessionRuntime>, vc: &mut gpui::VisualTestContext, n: u32, text: &str) {
    use aui_protocol::{Block, Turn, TurnMeta};
    use provider::Delta;
    let session = vc.update(|_, cx| rt.read(cx).session_id.clone());
    let id = format!("goal-turn-{n}");
    let deltas = vec![
        Delta::TurnStarted { turn: Turn::Assistant { id: id.clone(), blocks: Vec::new(), meta: TurnMeta::default(), timestamp: None } },
        Delta::BlockAdded { turn_id: id.clone(), block: Block::Text { text: text.to_owned(), streaming: false } },
        Delta::TurnFinished { turn_id: id, meta: TurnMeta { tokens_in: 1_000, tokens_out: 200, ..TurnMeta::default() } },
    ];
    vc.update(|_, cx| rt.update(cx, |rt, cx| rt.fold_provider_events(vec![provider::ProviderEvent::Deltas { session_id: Some(session), deltas }], cx)));
    vc.run_until_parked();
}

fn with_check(root: &std::path::Path, command: &str) {
    std::fs::create_dir_all(root.join(".baaz")).unwrap();
    std::fs::write(root.join(".baaz/project.toml"), format!("check = \"{command}\"\n")).unwrap();
    crate::project_run::Declared::Check.agree(root, command).unwrap();
}

/// 15.1 + 15.3: "until" sets a native goal naming the check; the first
/// turn's check fails, so Baaz sends its tail once; the second passes and
/// the goal is met, recorded in baaz.db.
#[gpui::test]
fn a_goal_from_the_message_runs_the_check_and_ends_met(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("goal-met");
    let root = folder(&state.2, true);
    // Fails once (and leaves the file), then passes.
    with_check(&root, "test -f done.txt || (touch done.txt; echo not yet; false)");
    let (factory, sent) = recording_factory_numbered(true);
    let (baaz, vc, session) = session_with(cx, &root, factory);
    let rt = runtime_of(&baaz, vc);
    vc.update(|_, cx| rt.update(cx, |rt, cx| rt.send_with_goal("Fix the date parser and keep going until the tests pass.".into(), cx)));
    vc.run_until_parked();
    finish_turn(&rt, vc, 1, "I changed the parser.");
    assert_eq!(goal_of(&rt, vc).state, GoalState::Running, "the check failed once");
    // The provider holds the goal (Codex): Baaz waits for it to carry on by
    // itself, and sends the failing tail only once the grace passed with no
    // turn of its own.
    assert!(!sent.lock().unwrap().iter().any(|s| s.0.starts_with("Baaz ran")), "not before the grace");
    vc.executor().advance_clock(crate::goals::NATIVE_CONTINUE_GRACE + std::time::Duration::from_secs(1));
    vc.run_until_parked();
    finish_turn(&rt, vc, 2, "Fixed the last case.");
    let seen: Vec<String> = sent.lock().unwrap().iter().map(|s| s.0.clone()).collect();
    assert!(seen.iter().any(|s| s == "goal:the tests pass"), "the native goal is the condition as typed: {seen:#?}");
    assert!(seen.iter().any(|s| s == "Fix the date parser and keep going until the tests pass."), "{seen:#?}");
    let continued: Vec<&String> = seen.iter().filter(|s| baaz_core::origin::words(s).starts_with("Baaz ran `test -f done.txt")).collect();
    assert_eq!(continued.len(), 1, "one message with the failing tail: {seen:#?}");
    assert!(continued[0].contains("not yet") && continued[0].ends_with("Keep going until the goal is met: the tests pass"));
    let goal = goal_of(&rt, vc);
    assert_eq!(goal.state, GoalState::Met, "{goal:?}");
    assert_eq!(goal.turns, 2);
    assert!(goal.last_check.as_deref().unwrap().ends_with(": passed"));
    assert!(seen.iter().any(|s| s == "goal:clear"), "the provider's own goal is cleared once met: {seen:#?}");
    let stored = crate::db::call(crate::db::path(), move |opened| baaz_core::db::goals::load(&opened.conn, &session).unwrap()).flatten().expect("stored");
    assert_eq!(stored.state, GoalState::Met);
    cleanup(&root, state);
}

/// Gate 15 live: a provider that carries on by itself (Codex's native goal)
/// gets no failing-check message when it started its own next turn within
/// the grace.
#[gpui::test]
fn a_native_goal_that_carries_on_by_itself_gets_no_message(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("goal-native-continues");
    let root = folder(&state.2, true);
    with_check(&root, "test -f done.txt || (touch done.txt; false)");
    let (factory, sent) = recording_factory_numbered(true);
    let (baaz, vc, _) = session_with(cx, &root, factory);
    let rt = runtime_of(&baaz, vc);
    vc.update(|_, cx| rt.update(cx, |rt, cx| rt.send_with_goal("Keep going until the tests pass".into(), cx)));
    vc.run_until_parked();
    finish_turn(&rt, vc, 1, "Half done.");
    // Codex starts (and finishes) its own next turn inside the grace.
    finish_turn(&rt, vc, 2, "All done.");
    vc.executor().advance_clock(crate::goals::NATIVE_CONTINUE_GRACE + std::time::Duration::from_secs(1));
    vc.run_until_parked();
    assert_eq!(goal_of(&rt, vc).state, GoalState::Met);
    assert!(!sent.lock().unwrap().iter().any(|s| s.0.starts_with("Baaz ran")), "the provider carried on by itself");
    cleanup(&root, state);
}

/// Gate 15 live: an agent that will not move the failing check (it held to
/// an earlier "change only add()") is not sent the same failure forever:
/// the third identical failure blocks the goal and asks the person.
#[gpui::test]
fn the_same_failure_three_turns_running_blocks_the_goal(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("goal-stuck");
    let root = folder(&state.2, true);
    with_check(&root, "echo F test_mul; false");
    let (factory, sent) = recording_factory_numbered(true);
    let (baaz, vc, _) = session_with(cx, &root, factory);
    let rt = runtime_of(&baaz, vc);
    vc.update(|_, cx| rt.update(cx, |rt, cx| rt.send_with_goal("Keep going until the tests pass".into(), cx)));
    vc.run_until_parked();
    for n in 1..=4 {
        finish_turn(&rt, vc, n, "Blocked: I may only change add().");
        vc.executor().advance_clock(crate::goals::NATIVE_CONTINUE_GRACE + std::time::Duration::from_secs(1));
        vc.run_until_parked();
    }
    let goal = goal_of(&rt, vc);
    assert_eq!(goal.state, GoalState::Blocked, "{goal:?}");
    assert!(goal.reason.as_deref().unwrap().contains("failed the same way 3 turns running"));
    let messages = sent.lock().unwrap().iter().filter(|s| baaz_core::origin::words(&s.0).starts_with("Baaz ran")).count();
    assert_eq!(messages, 2, "the first two failures are sent; the third blocks");
    cleanup(&root, state);
}

/// docs/87 18.10: the agent's own "blocked" (Codex's `thread/goal/updated`)
/// blocks a running goal at once, with nothing sent; "complete" changes
/// nothing (Baaz's own check decides met); another session's status is
/// not this goal's.
#[gpui::test]
fn the_agent_saying_blocked_blocks_the_goal_at_once(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("goal-provider-blocked");
    let root = folder(&state.2, true);
    with_check(&root, "false");
    let (factory, sent) = recording_factory_numbered(true);
    let (baaz, vc, _) = session_with(cx, &root, factory);
    let rt = runtime_of(&baaz, vc);
    vc.update(|_, cx| rt.update(cx, |rt, cx| rt.send_with_goal("Keep going until the tests pass".into(), cx)));
    vc.run_until_parked();
    let session = vc.update(|_, cx| rt.read(cx).session_id.clone());
    let status = |vc: &mut gpui::VisualTestContext, session_id: &str, status: &str| {
        let event = provider::ProviderEvent::GoalStatus { session_id: session_id.to_owned(), status: status.to_owned() };
        vc.update(|_, cx| rt.update(cx, |rt, cx| rt.test_provider_event(event, cx)));
        vc.run_until_parked();
    };
    status(vc, &session, "complete");
    status(vc, "s-another", "blocked");
    assert_eq!(goal_of(&rt, vc).state, GoalState::Running, "complete, or another session's word, changes nothing");
    let before = sent.lock().unwrap().len();
    status(vc, &session, "blocked");
    let goal = goal_of(&rt, vc);
    assert_eq!(goal.state, GoalState::Blocked, "{goal:?}");
    assert!(goal.reason.as_deref().unwrap().contains("says it is blocked"));
    assert_eq!(sent.lock().unwrap().len(), before, "nothing is sent");
    cleanup(&root, state);
}

/// 15.4 + 15.7: over its ceiling the goal pauses and says why in one line;
/// the progress note is written once and replaced, never duplicated.
#[gpui::test]
fn the_ceiling_pauses_the_goal_and_the_progress_note_is_replaced(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("goal-ceiling");
    let root = folder(&state.2, true);
    with_check(&root, "true");
    let (factory, sent) = recording_factory_numbered(true);
    let (baaz, vc, session) = session_with(cx, &root, factory);
    let rt = runtime_of(&baaz, vc);
    let workspace = vc.update(|_, cx| baaz.read(cx).session_workspace(&session, cx));
    let notes = baaz_core::memory::project_dir(std::path::Path::new(&workspace));
    let count_notes = || std::fs::read_dir(&notes).map(|d| d.filter_map(Result::ok).filter(|e| e.file_name().to_string_lossy().starts_with("goal-progress")).count()).unwrap_or(0);
    for round in 0..2 {
        vc.update(|_, cx| {
            rt.update(cx, |rt, _| {
                let mut g = baaz_core::goals::Goal::new(&session, "codex", "all 15 imported", Some("true".into()), true, baaz_core::goals::Limits { minutes: 0, tokens: 1 }, 0);
                g.turns = round;
                rt.goal = Some(g);
            })
        });
        vc.update(|_, cx| baaz.update(cx, |h, cx| h.goal_turn_ended(rt.clone(), cx)));
        vc.run_until_parked();
        let goal = goal_of(&rt, vc);
        assert_eq!(goal.state, GoalState::BudgetReached);
        assert!(goal.reason.as_deref().unwrap().starts_with("Reached ") && goal.reason.as_deref().unwrap().ends_with("Resume to keep going."), "{goal:?}");
        assert_eq!(count_notes(), 1, "one note, replaced (round {round})");
    }
    let body = std::fs::read_dir(&notes).unwrap().filter_map(Result::ok).find(|e| e.file_name().to_string_lossy().starts_with("goal-progress")).map(|e| std::fs::read_to_string(e.path()).unwrap()).unwrap();
    assert!(body.contains("Goal: all 15 imported") && body.contains("How to check: `true` exits 0"), "{body}");
    assert!(!sent.lock().unwrap().iter().any(|s| s.0.starts_with("Keep going")), "a paused goal sends nothing");
    // Resume starts the ceiling over; the provider's own goal, active
    // again, starts its next turn.
    vc.update(|_, cx| rt.update(cx, |rt, cx| {
        if let Some(g) = rt.goal.as_mut() {
            g.limits = baaz_core::goals::Limits { minutes: 60, tokens: 1_000_000 };
        }
        rt.resume_goal(cx)
    }));
    vc.run_until_parked();
    // (This scripted lane opens on its first send.)
    vc.update(|_, cx| rt.update(cx, |rt, cx| rt.send_with_goal("Carry on with the import".into(), cx)));
    vc.run_until_parked();
    finish_turn(&rt, vc, 9, "Carried on.");
    assert_eq!(goal_of(&rt, vc).state, GoalState::Met, "resumed, its check passed");
    cleanup(&root, state);
}

/// 15.1: a possible end only offers the chip; accepting sets the goal,
/// and a typed `/goal clear` stops it.
#[gpui::test]
fn a_possible_goal_offers_a_chip_and_a_typed_goal_clears(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("goal-offer");
    let root = folder(&state.2, true);
    with_check(&root, "false");
    let (factory, sent) = recording_factory_numbered(true);
    let (baaz, vc, _) = session_with(cx, &root, factory);
    let rt = runtime_of(&baaz, vc);
    vc.update(|_, cx| rt.update(cx, |rt, cx| rt.send_with_goal("Make the login test pass".into(), cx)));
    vc.run_until_parked();
    let (goal, offer) = vc.update(|_, cx| (rt.read(cx).goal.clone(), rt.read(cx).goal_offer.clone()));
    assert!(goal.is_none(), "an offer sets nothing by itself");
    assert_eq!(offer.as_deref(), Some("Make the login test pass"));
    // The chip's dismiss: nothing is set.
    vc.update(|_, cx| rt.update(cx, |rt, cx| rt.dismiss_goal_offer(cx)));
    assert!(vc.update(|_, cx| rt.read(cx).goal_offer.is_none()));
    // Offered again and accepted: the goal is set, and its first turn is
    // the work toward it.
    vc.update(|_, cx| rt.update(cx, |rt, cx| rt.send_with_goal("Make the login test pass".into(), cx)));
    vc.update(|_, cx| rt.update(cx, |rt, cx| rt.accept_goal_offer(cx)));
    assert_eq!(goal_of(&rt, vc).condition, "Make the login test pass");
    vc.update(|_, cx| rt.update(cx, |rt, cx| rt.stop_goal(cx)));
    // A typed goal, then its clear (the check fails, so it would go on:
    // the ceiling below stops the loop after the first judgement).
    vc.update(|_, cx| rt.update(cx, |rt, cx| rt.send_with_goal("/goal the login test passes".into(), cx)));
    vc.update(|_, cx| rt.update(cx, |rt, cx| rt.send_with_goal("/goal clear".into(), cx)));
    vc.run_until_parked();
    assert_eq!(goal_of(&rt, vc).state, GoalState::Stopped);
    let seen: Vec<String> = sent.lock().unwrap().iter().map(|s| s.0.clone()).collect();
    // Codex wakes its own goal turn (docs/90 2.11): no first words of Baaz's.
    assert!(seen.iter().any(|s| s == "goal:the login test passes"), "{seen:#?}");
    assert!(!seen.iter().any(|s| s.starts_with("Work toward this goal")), "{seen:#?}");
    assert!(seen.iter().any(|s| s == "goal:clear"), "{seen:#?}");
    cleanup(&root, state);
}

/// 15.4: a usage limit makes the goal wait; the tick past the reset
/// resumes it by itself.
#[gpui::test]
fn a_usage_limit_waits_and_resumes_by_itself(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("goal-usage");
    let root = folder(&state.2, true);
    let (factory, sent) = recording_factory_numbered(true);
    let (baaz, vc, session) = session_with(cx, &root, factory);
    let rt = runtime_of(&baaz, vc);
    vc.update(|_, cx| rt.update(cx, |rt, _| {
        rt.goal = Some(baaz_core::goals::Goal::new(&session, "codex", "all 15 imported", Some("true".into()), true, baaz_core::goals::limits_for(provider::BillingMode::Subscription), baaz_core::clock::now_ms() as i64));
    }));
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.goal_turn_failed(rt.clone(), Some("You've hit your usage limit."), cx)));
    let goal = goal_of(&rt, vc);
    assert_eq!(goal.state, GoalState::UsageWait);
    let at = goal.resume_at.expect("a resume time");
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.goal_tick(at - 1, cx)));
    assert_eq!(goal_of(&rt, vc).state, GoalState::UsageWait, "not yet");
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.goal_tick(at, cx)));
    vc.run_until_parked();
    // Codex holds the goal: set again (which wakes its turn), no words of
    // Baaz's to queue behind it (docs/90 3.10).
    let seen = sent_texts(&sent);
    assert!(seen.iter().any(|s| s == "goal:all 15 imported"), "resumed by itself: {seen:#?}");
    assert!(!seen.iter().any(|s| s.starts_with("Keep going")), "{seen:#?}");
    cleanup(&root, state);
}

/// 15.6: a goal the last run left running is carried on once, never with
/// its first message, and only once: "Continue from where you stopped" on
/// a provider Baaz carries the goal for (ACP); on one that holds the goal
/// (Codex), its goal set again and no words (docs/90 3.10).
#[gpui::test]
fn a_relaunch_resends_a_running_goal_once(cx: &mut gpui::TestAppContext) {
    for (provider, native) in [(acp(), false), (ProviderId::Codex, true)] {
        let state = hermetic_state(&format!("goal-resend-{}", provider.as_str()));
        let root = folder(&state.2, true);
        with_check(&root, "true");
        let (factory, sent) = recording_factory_numbered(true);
        let (baaz, vc, session) = super::checkpoints::session_on(cx, &root, factory, provider);
        // Left by an earlier run: last changed before this one began.
        let goal = baaz_core::goals::Goal::new(&session, provider.as_str(), "all 15 imported", Some("true".into()), native, baaz_core::goals::limits_for(provider::BillingMode::Subscription), 1);
        crate::db::call(crate::db::path(), move |opened| baaz_core::db::goals::save(&opened.conn, &goal).unwrap());
        // And one this run set (another session's): never resent.
        let mut own = baaz_core::goals::Goal::new("s-this-run", provider.as_str(), "x", None, native, baaz_core::goals::limits_for(provider::BillingMode::Subscription), baaz_core::clock::now_ms() as i64);
        own.updated_at = baaz_core::clock::now_ms() as i64 + 1;
        crate::db::call(crate::db::path(), move |opened| baaz_core::db::goals::save(&opened.conn, &own).unwrap());
        for _ in 0..2 {
            vc.update(|_, cx| baaz.update(cx, |h, cx| h.resume_goals_on_open(cx)));
            vc.run_until_parked();
            vc.executor().advance_clock(std::time::Duration::from_secs(3));
            vc.run_until_parked();
        }
        let count = |text: &str| sent.lock().unwrap().iter().filter(|s| s.0 == text).count();
        let (continues, sets) = (count(crate::orchestra::CONTINUE_TEXT), count("goal:all 15 imported"));
        assert_eq!((continues, sets), if native { (0, 1) } else { (1, 0) }, "{provider:?}: once");
        let id = session.clone();
        let stored = crate::db::call(crate::db::path(), move |opened| baaz_core::db::goals::load(&opened.conn, &id).unwrap()).flatten().unwrap();
        assert!(stored.resent);
        cleanup(&root, state);
    }
}

/// A turn of the session starts and keeps running.
fn start_turn(rt: &gpui::Entity<SessionRuntime>, vc: &mut gpui::VisualTestContext, n: u32) {
    use aui_protocol::{Turn, TurnMeta};
    let session = vc.update(|_, cx| rt.read(cx).session_id.clone());
    let deltas = vec![provider::Delta::TurnStarted { turn: Turn::Assistant { id: format!("goal-turn-{n}"), blocks: Vec::new(), meta: TurnMeta::default(), timestamp: None } }];
    vc.update(|_, cx| rt.update(cx, |rt, cx| rt.fold_provider_events(vec![provider::ProviderEvent::Deltas { session_id: Some(session), deltas }], cx)));
    vc.run_until_parked();
    assert!(vc.update(|_, cx| rt.read(cx).turn_running()), "the turn runs");
}

/// The ACP provider: a goal of its own it has not, nor a side model.
fn acp() -> ProviderId {
    ProviderId::parse_known("acp").expect("registered")
}

fn sent_texts(sent: &super::undo::Sent) -> Vec<String> {
    sent.lock().unwrap().iter().map(|s| s.0.clone()).collect()
}

/// Whether the transcript holds the goal's "Goal stopped" row.
fn has_stopped_row(rt: &gpui::Entity<SessionRuntime>, vc: &mut gpui::VisualTestContext) -> bool {
    vc.update(|_, cx| {
        rt.read(cx).session().is_some_and(|session| {
            session.turns.iter().any(|turn| match turn {
                aui_protocol::Turn::Assistant { blocks, .. } => blocks.iter().any(|block| {
                    matches!(block, aui_protocol::Block::Marker { text, .. } if text.starts_with(crate::session::goals::GOAL_STOPPED_PREFIX))
                }),
                _ => false,
            })
        })
    })
}

/// docs/90 3.2 (F-035, F-076): Stop on the pill during the person's own
/// turn ends the goal and nothing else — no interrupt, the provider's goal
/// cleared, a row says so — and the person's next message (once) tells
/// the agent it is over (F-078).
#[gpui::test]
fn stop_on_the_pill_ends_the_goal_and_never_the_turn(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("goal-stop-codex");
    let root = folder(&state.2, true);
    with_check(&root, "false");
    let (factory, sent) = recording_factory_numbered(true);
    let (baaz, vc, _) = session_with(cx, &root, factory);
    let rt = runtime_of(&baaz, vc);
    vc.update(|_, cx| rt.update(cx, |rt, cx| rt.send_with_goal("Fix the parser and keep going until the tests pass".into(), cx)));
    vc.run_until_parked();
    start_turn(&rt, vc, 1);
    vc.update(|_, cx| rt.update(cx, |rt, cx| rt.stop_goal(cx)));
    vc.run_until_parked();
    let seen = sent_texts(&sent);
    assert!(!seen.iter().any(|s| s.starts_with("interrupt:")), "the person's turn runs on: {seen:#?}");
    assert!(vc.update(|_, cx| rt.read(cx).turn_running()), "still running");
    assert!(seen.iter().any(|s| s == "goal:clear"), "Codex's own goal is cleared: {seen:#?}");
    assert_eq!(goal_of(&rt, vc).state, GoalState::Stopped);
    assert!(has_stopped_row(&rt, vc), "a row says the goal stopped");
    finish_turn(&rt, vc, 1, "Done with the parser.");
    vc.update(|_, cx| rt.update(cx, |rt, cx| rt.send_with_goal("Now tidy the README".into(), cx)));
    vc.update(|_, cx| rt.update(cx, |rt, cx| rt.send_with_goal("And the changelog".into(), cx)));
    vc.run_until_parked();
    let seen = sent_texts(&sent);
    let tidy = seen.iter().find(|s| s.starts_with("Now tidy the README")).expect("sent");
    assert!(tidy.contains("the person stopped the goal \"the tests pass\""), "{tidy}");
    let changelog = seen.iter().find(|s| s.starts_with("And the changelog")).expect("sent");
    assert!(!changelog.contains("stopped the goal"), "told once: {changelog}");
    cleanup(&root, state);
}

/// docs/90 3.2, 12.8 on Claude Code, whose own goal loop Stop does end: with
/// the goal already held by the provider and the person's own message being
/// answered, Stop ends the goal and that turn runs on.
#[gpui::test]
fn stopping_a_claude_goal_never_stops_the_persons_own_turn(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("goal-stop-claude-own");
    let root = folder(&state.2, true);
    with_check(&root, "false");
    let (factory, sent) = recording_factory_numbered(true);
    let (baaz, vc, _) = super::checkpoints::session_on(cx, &root, factory, ProviderId::ClaudeCode);
    let rt = runtime_of(&baaz, vc);
    vc.update(|_, cx| rt.update(cx, |rt, cx| rt.send_with_goal("Write the notes and keep going until the tests pass".into(), cx)));
    vc.run_until_parked();
    finish_turn(&rt, vc, 1, "Wrote three.");
    assert!(sent_texts(&sent).iter().any(|s| s.starts_with("/goal the tests pass")), "the provider holds the goal");
    finish_turn(&rt, vc, 2, "Still failing.");
    vc.update(|_, cx| rt.update(cx, |rt, cx| rt.send_with_goal("What does the second note say?".into(), cx)));
    vc.run_until_parked();
    start_turn(&rt, vc, 3);
    assert_eq!(goal_of(&rt, vc).state, GoalState::Running);
    vc.update(|_, cx| rt.update(cx, |rt, cx| rt.stop_goal(cx)));
    vc.run_until_parked();
    let seen = sent_texts(&sent);
    assert!(!seen.iter().any(|s| s.starts_with("interrupt:")), "the person's turn runs on: {seen:#?}");
    assert!(vc.update(|_, cx| rt.read(cx).turn_running()), "still running");
    assert_eq!(seen.iter().filter(|s| *s == "/goal clear").count(), 1, "and the provider's goal is cleared: {seen:#?}");
    assert_eq!(goal_of(&rt, vc).state, GoalState::Stopped);
    cleanup(&root, state);
}

/// docs/90 3.2 on Claude Code: the provider's `/goal` waits for the
/// person's message, so a Stop during it drops the `/goal` (nothing to
/// clear, no interrupt). A goal whose `/goal` turn runs — Claude's own
/// goal loop, the goal itself — is stopped without a retract and cleared
/// with `/goal clear` after it; a typed `/goal clear` takes the same path.
#[gpui::test]
fn a_claude_goal_stop_drops_the_held_goal_or_clears_it_after_the_turn(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("goal-stop-claude");
    let root = folder(&state.2, true);
    with_check(&root, "false");
    let (factory, sent) = recording_factory_numbered(true);
    let (baaz, vc, _) = super::checkpoints::session_on(cx, &root, factory, ProviderId::ClaudeCode);
    let rt = runtime_of(&baaz, vc);
    vc.update(|_, cx| rt.update(cx, |rt, cx| rt.send_with_goal("Write the notes and keep going until the tests pass".into(), cx)));
    vc.run_until_parked();
    start_turn(&rt, vc, 1);
    assert!(!sent_texts(&sent).iter().any(|s| s.starts_with("/goal")), "held until the message finishes");
    vc.update(|_, cx| rt.update(cx, |rt, cx| rt.stop_goal(cx)));
    finish_turn(&rt, vc, 1, "Wrote three.");
    let seen = sent_texts(&sent);
    assert!(!seen.iter().any(|s| s.starts_with("/goal") || s.starts_with("interrupt:")), "the held /goal is dropped, the turn untouched: {seen:#?}");
    // Again, past the person's turn: the `/goal` goes, its loop runs.
    vc.update(|_, cx| rt.update(cx, |rt, cx| rt.send_with_goal("Write the notes and keep going until the tests pass".into(), cx)));
    vc.run_until_parked();
    finish_turn(&rt, vc, 2, "Wrote three.");
    assert!(sent_texts(&sent).iter().any(|s| s.starts_with("/goal the tests pass")), "sent once the message finished");
    start_turn(&rt, vc, 3);
    vc.update(|_, cx| rt.update(cx, |rt, cx| rt.send_with_goal("/goal clear".into(), cx)));
    vc.run_until_parked();
    let seen = sent_texts(&sent);
    assert!(seen.iter().any(|s| s == "interrupt:false"), "the goal's own loop ends, without a retract: {seen:#?}");
    assert!(!seen.iter().any(|s| s == "interrupt:true"), "{seen:#?}");
    assert_eq!(seen.iter().filter(|s| *s == "/goal clear").count(), 1, "{seen:#?}");
    assert_eq!(goal_of(&rt, vc).state, GoalState::Stopped);
    cleanup(&root, state);
}

/// A turn of the session finishes with `blocks`.
fn finish_turn_with(rt: &gpui::Entity<SessionRuntime>, vc: &mut gpui::VisualTestContext, n: u32, blocks: Vec<aui_protocol::Block>) {
    use aui_protocol::{Turn, TurnMeta};
    let session = vc.update(|_, cx| rt.read(cx).session_id.clone());
    let id = format!("goal-turn-{n}");
    let mut deltas = vec![provider::Delta::TurnStarted { turn: Turn::Assistant { id: id.clone(), blocks: Vec::new(), meta: TurnMeta::default(), timestamp: None } }];
    deltas.extend(blocks.into_iter().map(|block| provider::Delta::BlockAdded { turn_id: id.clone(), block }));
    deltas.push(provider::Delta::TurnFinished { turn_id: id, meta: TurnMeta { tokens_in: 100, tokens_out: 20, ..TurnMeta::default() } });
    vc.update(|_, cx| rt.update(cx, |rt, cx| rt.fold_provider_events(vec![provider::ProviderEvent::Deltas { session_id: Some(session), deltas }], cx)));
    vc.run_until_parked();
}

/// docs/90 3.3 (F-035 part 2): on a provider whose goal Baaz carries
/// (an ACP agent; Muse until 3.8), a turn that asks the person — a question card left open, or a
/// prompt the provider holds — is never answered for them: the goal waits,
/// nothing is sent. Their next message carries it on. A reply that merely
/// ends in "?" is not an ask: the goal's next message goes.
#[gpui::test]
fn the_goal_loop_waits_for_the_person_and_never_answers_for_them(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("goal-waits");
    let root = folder(&state.2, true);
    let (factory, sent) = recording_factory_numbered(true);
    let (baaz, vc, _) = super::checkpoints::session_on(cx, &root, factory, acp());
    let rt = runtime_of(&baaz, vc);
    let continues = |sent: &super::undo::Sent| sent_texts(sent).iter().filter(|s| baaz_core::origin::words(s).starts_with("Keep going until the goal is met")).count();
    vc.update(|_, cx| rt.update(cx, |rt, cx| rt.send_with_goal("Write the glossary and keep going until all 12 terms are in".into(), cx)));
    vc.run_until_parked();
    // 1. A question card left open.
    let card = aui_protocol::Block::Question {
        id: "q-1".into(),
        header: String::new(),
        prompt: "Which spelling should I use?".into(),
        subtitle: String::new(),
        options: Vec::new(),
        multi: false,
        allow_other: true,
        answer: None,
        timeout_ms: None,
    };
    finish_turn_with(&rt, vc, 1, vec![aui_protocol::Block::text("Before I go on:"), card]);
    let goal = goal_of(&rt, vc);
    assert_eq!(goal.state, GoalState::WaitingForYou, "{goal:?}");
    assert_eq!(continues(&sent), 0, "nothing is sent for the person");
    // Their answer carries it on.
    vc.update(|_, cx| rt.update(cx, |rt, cx| rt.send_with_goal("British spelling".into(), cx)));
    assert_eq!(goal_of(&rt, vc).state, GoalState::Running);
    // 2. A reply that merely ends in "?": the goal goes on.
    finish_turn(&rt, vc, 2, "Added three terms. Shall I carry on with the next three?");
    assert_eq!(goal_of(&rt, vc).state, GoalState::Running);
    assert_eq!(continues(&sent), 1, "a question mark is not an ask: {:#?}", sent_texts(&sent));
    // 3. A prompt the provider holds open (its needs-input status).
    let session = vc.update(|_, cx| rt.read(cx).session_id.clone());
    let mut side = provider::facts::SessionSide::default();
    side.pending_prompts.insert("p-1".into(), provider::facts::PendingPrompt { questions: Vec::new(), auto_resolve_ms: None });
    vc.update(|_, cx| rt.update(cx, |rt, cx| rt.fold_provider_events(vec![provider::ProviderEvent::SessionFacts { session_id: session, side }], cx)));
    finish_turn(&rt, vc, 3, "Three more added.");
    assert_eq!(goal_of(&rt, vc).state, GoalState::WaitingForYou);
    assert_eq!(continues(&sent), 1, "still nothing sent for the person");
    cleanup(&root, state);
}

/// docs/90 3.4 (F-063, F-066): a goal gets a check only when its condition
/// names one, and the words sent as the goal are the condition as typed —
/// on Codex (`SetGoal`) and on Claude Code (`/goal`). The folder's own test
/// command is not attached to a goal that does not name it.
#[gpui::test]
fn a_goal_is_checked_only_by_what_its_condition_names(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("goal-named-check");
    let root = folder(&state.2, true);
    with_check(&root, "npm run unit");
    let (factory, sent) = recording_factory_numbered(true);
    let (baaz, vc, _) = session_with(cx, &root, factory);
    let rt = runtime_of(&baaz, vc);
    vc.update(|_, cx| rt.update(cx, |rt, cx| rt.send_with_goal("Tune the pages and keep going until lighthouse scores 100".into(), cx)));
    vc.run_until_parked();
    let goal = goal_of(&rt, vc);
    assert_eq!(goal.check, None, "a Lighthouse goal is not judged by the unit tests");
    assert!(sent_texts(&sent).iter().any(|s| s == "goal:lighthouse scores 100"), "{:#?}", sent_texts(&sent));
    let pill = crate::session::goals::pill_model(&goal, goal.started_at, 0).expect("a pill");
    assert_eq!(pill.check.as_deref(), Some("Judged by the agent's goal status"));
    vc.update(|_, cx| rt.update(cx, |rt, cx| rt.stop_goal(cx)));
    vc.update(|_, cx| rt.update(cx, |rt, cx| rt.send_with_goal("/goal `npm test` passes with at least 30 tests".into(), cx)));
    vc.run_until_parked();
    let goal = goal_of(&rt, vc);
    assert_eq!(goal.check.as_deref(), Some("npm test"), "the command the condition names, not the folder's");
    assert!(sent_texts(&sent).iter().any(|s| s == "goal:`npm test` passes with at least 30 tests"), "{:#?}", sent_texts(&sent));
    let pill = crate::session::goals::pill_model(&goal, goal.started_at, 0).expect("a pill");
    assert_eq!(pill.check.as_deref(), Some("Check: npm test"));
    cleanup(&root, state);
    // Claude Code: the `/goal` line is the condition as typed (H2).
    let state = hermetic_state("goal-named-check-claude");
    let root = folder(&state.2, true);
    with_check(&root, "npm test");
    let (factory, sent) = recording_factory_numbered(true);
    let (baaz, vc, _) = super::checkpoints::session_on(cx, &root, factory, ProviderId::ClaudeCode);
    let rt = runtime_of(&baaz, vc);
    vc.update(|_, cx| rt.update(cx, |rt, cx| rt.send_with_goal("/goal make the lighthouse score 100 on all pages".into(), cx)));
    vc.run_until_parked();
    let seen = sent_texts(&sent);
    assert!(seen.iter().any(|s| s == "/goal make the lighthouse score 100 on all pages"), "{seen:#?}");
    assert!(!seen.iter().any(|s| s.contains("verified by")), "{seen:#?}");
    assert_eq!(goal_of(&rt, vc).check, None);
    cleanup(&root, state);
}

/// docs/90 3.5 (F-062): a goal whose condition names the project's tests
/// is judged by the test command found when judging, so a script the
/// agent adds mid-goal is used; with none yet, a native (Codex) goal is
/// not met by a turn's end, only by its own `complete`.
#[gpui::test]
fn a_goal_is_judged_by_the_check_found_when_judging_or_the_providers_word(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("goal-judge-codex");
    let root = folder(&state.2, true);
    let (factory, _sent) = recording_factory_numbered(true);
    let (baaz, vc, _) = session_with(cx, &root, factory);
    let rt = runtime_of(&baaz, vc);
    vc.update(|_, cx| rt.update(cx, |rt, cx| rt.send_with_goal("Write tests and keep going until the tests pass".into(), cx)));
    vc.run_until_parked();
    assert_eq!(goal_of(&rt, vc).check, None, "no test command in the folder yet");
    finish_turn(&rt, vc, 1, "Wrote the first tests.");
    assert_eq!(goal_of(&rt, vc).state, GoalState::Running, "a turn's end is not the goal met");
    // The agent added the test script during the goal.
    with_check(&root, "true");
    finish_turn(&rt, vc, 2, "Added the test script.");
    let goal = goal_of(&rt, vc);
    assert_eq!((goal.state, goal.check.as_deref(), goal.last_check.as_deref()), (GoalState::Met, Some("true"), Some("true: passed")), "{goal:?}");
    cleanup(&root, state);
    // No check named: Codex's own `complete` is the only judge.
    let state = hermetic_state("goal-judge-codex-native");
    let root = folder(&state.2, true);
    with_check(&root, "true");
    let (factory, _sent) = recording_factory_numbered(true);
    let (baaz, vc, session) = session_with(cx, &root, factory);
    let rt = runtime_of(&baaz, vc);
    vc.update(|_, cx| rt.update(cx, |rt, cx| rt.send_with_goal("Tune the pages and keep going until lighthouse scores 100".into(), cx)));
    vc.run_until_parked();
    finish_turn(&rt, vc, 1, "All pages tuned.");
    assert_eq!(goal_of(&rt, vc).state, GoalState::Running, "no turn end meets it, and the folder's check is not its judge");
    // F-347: it says so inside the turn that did the work, which counts.
    start_turn(&rt, vc, 2);
    let event = provider::ProviderEvent::GoalStatus { session_id: session.clone(), status: "complete".into() };
    vc.update(|_, cx| rt.update(cx, |rt, cx| rt.test_provider_event(event, cx)));
    vc.run_until_parked();
    let goal = goal_of(&rt, vc);
    assert_eq!((goal.state, goal.last_check.as_deref()), (GoalState::Met, Some("met, by the agent's goal status")));
    assert_eq!(goal.turns, 2, "{goal:?}");
    finish_turn(&rt, vc, 2, "All at 100.");
    assert_eq!(goal_of(&rt, vc).turns, 2, "counted once");
    cleanup(&root, state);
}

/// docs/90 3.5 on Claude Code: with no check, its own `goal_status`
/// record in the CLI's session file judges the goal (probed); no record at
/// all means no signal, so the person does.
#[gpui::test]
fn a_claude_goal_is_judged_by_its_own_goal_status(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("goal-judge-claude");
    let root = folder(&state.2, true);
    let (factory, _sent) = recording_factory_numbered(true);
    let (baaz, vc, session) = super::checkpoints::session_on(cx, &root, factory, ProviderId::ClaudeCode);
    let rt = runtime_of(&baaz, vc);
    let file = provider::child_env::state_dir().join("claude-home/projects/-goal-judge").join(format!("{session}.jsonl"));
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    let record = |condition: &str, verdict: &str| format!(r#"{{"type":"attachment","attachment":{{"type":"goal_status",{verdict},"condition":"{condition}","reason":"checked"}}}}"#);
    // No record yet: no signal, the person judges it.
    vc.update(|_, cx| rt.update(cx, |rt, cx| rt.send_with_goal("/goal the glossary has 12 terms".into(), cx)));
    vc.run_until_parked();
    finish_turn(&rt, vc, 1, "Six terms in.");
    let goal = goal_of(&rt, vc);
    assert_eq!(goal.state, GoalState::Running);
    let pill = crate::session::goals::pill_model(&goal, goal.started_at, 0).expect("a pill");
    assert_eq!(pill.check.as_deref(), Some("Stop it when you are satisfied"));
    // Checked, not met: still working.
    std::fs::write(&file, [record("the glossary has 12 terms", r#""met":false,"sentinel":true"#), record("the glossary has 12 terms", r#""met":false"#)].join("\n")).unwrap();
    finish_turn(&rt, vc, 2, "Nine terms in.");
    assert_eq!(goal_of(&rt, vc).state, GoalState::Running);
    // Met.
    std::fs::write(&file, [record("the glossary has 12 terms", r#""met":false"#), record("the glossary has 12 terms", r#""met":true"#)].join("\n")).unwrap();
    finish_turn(&rt, vc, 3, "Twelve terms in.");
    let goal = goal_of(&rt, vc);
    assert_eq!((goal.state, goal.last_check.as_deref()), (GoalState::Met, Some("met, by the agent's goal status")), "{goal:?}");
    // A goal the CLI's check calls impossible is blocked with its reason.
    vc.update(|_, cx| rt.update(cx, |rt, cx| rt.send_with_goal("/goal 7 is even".into(), cx)));
    vc.run_until_parked();
    std::fs::write(&file, record("7 is even", r#""met":false,"failed":true"#)).unwrap();
    finish_turn(&rt, vc, 4, "7 is odd.");
    let goal = goal_of(&rt, vc);
    assert_eq!(goal.state, GoalState::Blocked, "{goal:?}");
    assert!(goal.reason.as_deref().unwrap().contains("cannot be met: checked"));
    cleanup(&root, state);
}

/// docs/90 3.5: a provider with no goal of its own and no evaluator to ask
/// (an ACP agent: no side completions; rule 27 off a subscription) is
/// judged by the person: it works on, the pill says so, and its ceiling
/// still stops it. (Muse holds its own goal since 3.8, so no registered
/// provider reaches the evaluator today.)
#[gpui::test]
fn a_goal_nothing_can_judge_works_on_until_the_person_stops_it(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("goal-judge-person");
    let root = folder(&state.2, true);
    let (factory, sent) = recording_factory_numbered(true);
    let (baaz, vc, _) = super::checkpoints::session_on(cx, &root, factory, acp());
    let rt = runtime_of(&baaz, vc);
    vc.update(|_, cx| rt.update(cx, |rt, cx| rt.send_with_goal("Write the glossary and keep going until it has 12 terms".into(), cx)));
    vc.run_until_parked();
    finish_turn(&rt, vc, 1, "Three terms in.");
    let goal = goal_of(&rt, vc);
    assert_eq!(goal.state, GoalState::Running, "no evaluator: it works on");
    assert!(goal.judged_by_person);
    let pill = crate::session::goals::pill_model(&goal, goal.started_at, 0).expect("a pill");
    assert_eq!(pill.check.as_deref(), Some("Stop it when you are satisfied"));
    assert_eq!(sent_texts(&sent).iter().filter(|s| baaz_core::origin::words(s).starts_with("Keep going until the goal is met")).count(), 1);
    // Its ceiling still stops it.
    vc.update(|_, cx| rt.update(cx, |rt, _| rt.goal.as_mut().unwrap().limits = baaz_core::goals::Limits { minutes: 600, tokens: 1 }));
    finish_turn(&rt, vc, 2, "Six terms in.");
    assert_eq!(goal_of(&rt, vc).state, GoalState::BudgetReached);
    cleanup(&root, state);
}

/// docs/90 3.8 (F-065, "two goals"): Baaz drives Muse's own goal — set,
/// paused, resumed, cleared through its goal verbs — and sends no words of
/// its own toward it; Muse's own `complete` meets a goal with no check.
#[gpui::test]
fn a_muse_goal_is_muses_own(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("goal-muse-native");
    let root = folder(&state.2, true);
    let (factory, sent) = recording_factory_numbered(true);
    let (baaz, vc, session) = super::checkpoints::session_on(cx, &root, factory, ProviderId::Muse);
    let rt = runtime_of(&baaz, vc);
    vc.update(|_, cx| rt.update(cx, |rt, cx| rt.send_with_goal("/goal the glossary has 12 terms".into(), cx)));
    vc.run_until_parked();
    finish_turn(&rt, vc, 1, "Three terms in.");
    vc.update(|_, cx| rt.update(cx, |rt, cx| rt.pause_goal(Some("Paused by you.".into()), cx)));
    vc.run_until_parked();
    vc.update(|_, cx| rt.update(cx, |rt, cx| rt.resume_goal(cx)));
    vc.run_until_parked();
    let seen = sent_texts(&sent);
    let goal_lines: Vec<&String> = seen.iter().filter(|s| s.starts_with("goal")).collect();
    assert_eq!(goal_lines, vec!["goal:the glossary has 12 terms", "goal-paused:the glossary has 12 terms", "goal:the glossary has 12 terms"], "{seen:#?}");
    // F-346: what was typed is the person's message, so the chat has words
    // and a name.
    assert_eq!(seen.iter().filter(|s| s.starts_with("the glossary has 12 terms")).count(), 1, "{seen:#?}");
    assert_eq!(vc.update(|_, cx| rt.read(cx).first_user_title()).as_deref(), Some("the glossary has 12 terms"));
    assert!(!seen.iter().any(|s| s.starts_with("Work toward this goal") || baaz_core::origin::words(s).starts_with("Keep going until the goal is met")), "Muse wakes its own turns: {seen:#?}");
    assert_eq!(goal_of(&rt, vc).state, GoalState::Running, "a turn's end is not Muse's verdict");
    let event = provider::ProviderEvent::GoalStatus { session_id: session.clone(), status: "complete".into() };
    vc.update(|_, cx| rt.update(cx, |rt, cx| rt.test_provider_event(event, cx)));
    let goal = goal_of(&rt, vc);
    assert_eq!((goal.state, goal.last_check.as_deref()), (GoalState::Met, Some("met, by the agent's goal status")));
    cleanup(&root, state);
}

/// docs/90 3.6 (F-062, rule 36): the pill's numbers move while one long
/// goal turn works — Codex's own token ticks, Muse's running total — and
/// its time is counted from the start, at a frozen `now`.
#[gpui::test]
fn the_goal_pill_moves_while_the_goal_works(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("goal-live-codex");
    let root = folder(&state.2, true);
    let (factory, _sent) = recording_factory_numbered(true);
    let (baaz, vc, session) = session_with(cx, &root, factory);
    let rt = runtime_of(&baaz, vc);
    vc.update(|_, cx| rt.update(cx, |rt, cx| rt.send_with_goal("Tune it and keep going until lighthouse scores 100".into(), cx)));
    vc.run_until_parked();
    start_turn(&rt, vc, 1);
    let pill = |vc: &mut gpui::VisualTestContext, minutes: i64| {
        vc.update(|_, cx| {
            let rt = rt.read(cx);
            let goal = rt.goal.clone().expect("a goal");
            let model = crate::session::goals::pill_model(&goal, goal.started_at + minutes * 60_000, rt.store_totals()).expect("a pill");
            (model.elapsed.to_string(), model.tokens.to_string())
        })
    };
    assert_eq!(pill(vc, 0), ("0m".to_owned(), "0".to_owned()));
    for (tokens, minutes, words) in [(4_247u64, 3i64, "4k"), (212_400, 14, "212k"), (1_400_000, 75, "1.4M")] {
        let event = provider::ProviderEvent::GoalProgress { session_id: session.clone(), tokens_used: tokens };
        vc.update(|_, cx| rt.update(cx, |rt, cx| rt.test_provider_event(event, cx)));
        let (elapsed, shown) = pill(vc, minutes);
        assert_eq!(shown, words, "the tick shows at once, before the turn ends");
        assert_eq!(elapsed, if minutes < 60 { format!("{minutes}m") } else { "1h 15m".to_owned() });
    }
    assert!(vc.update(|_, cx| rt.read(cx).turn_running()), "all inside one turn");
    // This window lives on beside the next one, which opens a session of
    // the same scripted id: a save of this goal landing later must not
    // read there as a goal to restore.
    vc.update(|_, cx| rt.update(cx, |rt, cx| rt.stop_goal(cx)));
    vc.run_until_parked();
    cleanup(&root, state);
    // Muse: the running turn's share of its session total.
    let state = hermetic_state("goal-live-muse");
    let root = folder(&state.2, true);
    let (factory, _sent) = recording_factory_numbered(true);
    let (baaz, vc, session) = super::checkpoints::session_on(cx, &root, factory, ProviderId::Muse);
    let rt = runtime_of(&baaz, vc);
    let totals = |vc: &mut gpui::VisualTestContext, total: u64| {
        let mut side = provider::facts::SessionSide::default();
        side.totals.total_tokens = total;
        vc.update(|_, cx| rt.update(cx, |rt, cx| rt.fold_provider_events(vec![provider::ProviderEvent::SessionFacts { session_id: session.clone(), side }], cx)));
    };
    totals(vc, 50_000);
    vc.update(|_, cx| rt.update(cx, |rt, cx| rt.send_with_goal("Write it and keep going until it has 12 terms".into(), cx)));
    vc.run_until_parked();
    let shown = |vc: &mut gpui::VisualTestContext| {
        vc.update(|_, cx| {
            let rt = rt.read(cx);
            let goal = rt.goal.clone().expect("a goal");
            goal.shown_tokens(rt.store_totals())
        })
    };
    assert_eq!(shown(vc), 0, "the session's earlier tokens are not the goal's");
    totals(vc, 62_000);
    assert_eq!(shown(vc), 12_000, "the running turn's tokens so far");
    cleanup(&root, state);
}

/// Opening a session builds its runtime without waiting on the database
/// writer: what the session sent, its goal and its kept bubble texts load
/// in the background and land a moment later, each where a fresh runtime
/// would have read it.
#[gpui::test]
fn a_runtime_opens_without_waiting_on_the_database(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("goal-open-off-ui");
    let root = folder(&state.2, true);
    let (factory, _sent) = recording_factory_numbered(true);
    let (baaz, vc, session) = session_with(cx, &root, factory);
    let workspace = vc.update(|_, cx| baaz.read(cx).session_workspace(&session, cx));
    let mut paused = baaz_core::goals::Goal::new(&session, "codex", "the glossary has 12 terms", None, true, baaz_core::goals::limits_for(provider::BillingMode::Subscription), 1);
    paused.state = GoalState::Paused;
    let row = paused.clone();
    crate::db::call(crate::db::path(), move |opened| baaz_core::db::goals::save(&opened.conn, &row).unwrap());
    let quote = aui_protocol::Attachment {
        name: "a quote".into(),
        kind: aui_protocol::AttachmentKind::File,
        size_bytes: None,
        meta: None,
        state: aui_protocol::UploadState::Ready,
        path: None,
        quote_of: None,
    };
    let item = crate::sent::SentItem { text: "with a quote".into(), attachments: vec![quote], annotations: None, additional_annotations: Vec::new(), turn_id: "u-1".into() };
    crate::sent::append("codex", &session, item.clone());
    let executor = vc.executor().clone();
    baaz_core::db::set_wait_check(Some(Box::new(move || assert!(!executor.is_main_thread(), "a restore wait ran on the foreground executor"))));
    let (reopened, waits) = vc.update(|_, cx| {
        let before = baaz_core::db::waits_here();
        let runtime = cx.new(|cx| SessionRuntime::new(session.clone(), "codex".into(), workspace.clone(), cx));
        runtime.update(cx, |rt, _| {
            assert!(rt.display_override_for("first-replayed-turn", "ordinary text").is_none());
        });
        (runtime, baaz_core::db::waits_here() - before)
    });
    assert_eq!(waits, 0, "opening and reading the first replayed bubble never wait for the writer");
    vc.run_until_parked();
    baaz_core::db::set_wait_check(None);
    let goal = vc.update(|_, cx| reopened.read(cx).goal.clone()).expect("the paused goal landed");
    assert_eq!(goal.state, GoalState::Paused);
    assert_eq!(vc.update(|_, cx| reopened.read(cx).sent_items().to_vec()), vec![item], "and what the session sent");
    cleanup(&root, state);
}

#[gpui::test]
fn a_resume_and_an_agent_completion_during_restore_keep_their_order(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("goal-restore-order");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let mut paused = baaz_core::goals::Goal::new("restore", "codex", "write the glossary", None, false,
        baaz_core::goals::limits_for(provider::BillingMode::Subscription), 1);
    paused.state = GoalState::Paused;
    crate::db::call(crate::db::path(), move |db| baaz_core::db::goals::save(&db.conn, &paused).unwrap());
    let (view, _tx) = crate::test_support::open_lane_view_as(vc, "restore", "codex");
    let rt = vc.update(|_, cx| view.read(cx).runtime().clone());
    vc.update(|_, cx| rt.update(cx, |rt, cx| {
        rt.send_with_goal("/goal resume".into(), cx);
        rt.test_provider_event(provider::ProviderEvent::GoalStatus { session_id: "restore".into(), status: "complete".into() }, cx);
    }));
    vc.run_until_parked();
    assert_eq!(goal_of(&rt, vc).state, GoalState::Met, "the resume then complete both applied");
    let saved = crate::db::read(crate::db::path(), |db| baaz_core::db::goals::load(&db.conn, "restore").unwrap()).flatten().unwrap();
    assert_eq!(saved.state, GoalState::Met, "the next open sees the final command too");
    restore_state(state);
}

/// docs/90 3.7 (F-065): a paused goal comes back with its session — the
/// runtime that opens over it (open, reopen, a cached view landing) loads
/// the row — and `/goal resume` resumes it, never a new goal called
/// "resume". `/goal` is in the `/` menu on every provider.
#[gpui::test]
fn a_paused_goal_comes_back_with_its_session_and_goal_verbs_act_on_it(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("goal-relaunch");
    let root = folder(&state.2, true);
    let (factory, sent) = recording_factory_numbered(true);
    let (baaz, vc, session) = session_with(cx, &root, factory);
    let workspace = vc.update(|_, cx| baaz.read(cx).session_workspace(&session, cx));
    let mut paused = baaz_core::goals::Goal::new(&session, "codex", "the glossary has 12 terms", None, true, baaz_core::goals::limits_for(provider::BillingMode::Subscription), 1);
    paused.state = GoalState::Paused;
    paused.reason = Some("Paused by you.".into());
    let row = paused.clone();
    crate::db::call(crate::db::path(), move |opened| baaz_core::db::goals::save(&opened.conn, &row).unwrap());
    // A runtime opening over the session (what a relaunch builds).
    let reopened = vc.update(|_, cx| cx.new(|cx| SessionRuntime::new(session.clone(), "codex".into(), workspace.clone(), cx)));
    vc.run_until_parked();
    let goal = vc.update(|_, cx| reopened.read(cx).goal.clone()).expect("the paused goal came back");
    assert_eq!(goal.state, GoalState::Paused);
    let pill = crate::session::goals::pill_model(&goal, 2, 0).expect("its pill");
    assert_eq!(pill.state, aui::transcript::GoalPillState::Paused, "the pill offers Resume and Stop");
    // A stopped (or met) goal stays gone.
    let mut stopped = paused.clone();
    stopped.state = GoalState::Stopped;
    crate::db::call(crate::db::path(), move |opened| baaz_core::db::goals::save(&opened.conn, &stopped).unwrap());
    let again = vc.update(|_, cx| cx.new(|cx| SessionRuntime::new(session.clone(), "codex".into(), workspace.clone(), cx)));
    vc.run_until_parked();
    assert!(vc.update(|_, cx| again.read(cx).goal.is_none()));
    // The open session's runtime, with the paused goal: `/goal resume`.
    let rt = runtime_of(&baaz, vc);
    vc.update(|_, cx| rt.update(cx, |rt, _| rt.goal = Some(paused.clone())));
    vc.update(|_, cx| rt.update(cx, |rt, cx| rt.send_with_goal("/goal resume".into(), cx)));
    vc.run_until_parked();
    let goal = goal_of(&rt, vc);
    assert_eq!((goal.state, goal.condition.as_str()), (GoalState::Running, "the glossary has 12 terms"), "resumed, not a goal called resume");
    let seen = sent_texts(&sent);
    assert!(!seen.iter().any(|s| s.ends_with(": resume") || s == "goal:resume"), "{seen:#?}");
    assert!(seen.iter().any(|s| s == "goal:the glossary has 12 terms"), "its own goal again, which wakes its turn: {seen:#?}");
    vc.update(|_, cx| rt.update(cx, |rt, cx| rt.send_with_goal("/goal pause".into(), cx)));
    assert_eq!(goal_of(&rt, vc).state, GoalState::Paused);
    vc.update(|_, cx| rt.update(cx, |rt, cx| rt.send_with_goal("/goal clear".into(), cx)));
    assert_eq!(goal_of(&rt, vc).state, GoalState::Stopped);
    // `/goal` in the `/` menu, on every provider, and typed with its verb.
    for id in [ProviderId::Codex, ProviderId::ClaudeCode, ProviderId::Muse] {
        let rows = crate::palette::filter_commands("", Some(id));
        assert!(rows.contains(&crate::overlays::Command::Goal), "{id:?}: {rows:?}");
    }
    assert_eq!(crate::overlays::Command::parse_line("/goal pause"), Some((crate::overlays::Command::Goal, "pause")));
    cleanup(&root, state);
}

/// A Muse turn `id` of `session`: its start (`turn/started`), or its reply
/// and end (`item/completed`, `turn/completed`), as wire frames.
fn muse_turn(rt: &gpui::Entity<SessionRuntime>, vc: &mut gpui::VisualTestContext, session: &str, id: &str, end: Option<&str>) {
    let frames = match end {
        None => vec![crate::session::wire_note("turn/started", session, serde_json::json!({"turnId": id, "commandId": id}))],
        Some(text) => vec![
            crate::session::wire_note("item/completed", session, serde_json::json!({"item": {"itemId": format!("{id}-reply"), "kind": "agentMessage", "turnId": id, "revision": 1, "status": "completed", "text": text}})),
            crate::session::wire_note("turn/completed", session, serde_json::json!({"turnId": id, "terminal": "completed"})),
        ],
    };
    for frame in frames {
        vc.update(|_, cx| rt.update(cx, |rt, cx| rt.apply(frame, cx)));
    }
    vc.run_until_parked();
}

/// The 3.8 probe's goal turn (docs/90-evidence/3.8/frames.ndjson, step A:
/// what Muse sent after `goal/set` woke its turn), as frames of `session`:
/// everything up to its end, and the end itself.
fn muse_goal_turn_frames(session: &str) -> (Vec<serde_json::Value>, serde_json::Value) {
    const PROBE_SESSION: &str = "01a22e51-eb6d-7593-971e-9d2024cf2064";
    const GOAL_TURN: &str = "01a22e51-ee4d-7632-852e-d61cd9e732b8";
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/90-evidence/3.8/frames.ndjson");
    let text = std::fs::read_to_string(path).expect("the 3.8 probe frames");
    let frames: Vec<serde_json::Value> = text
        .lines()
        .filter(|line| line.starts_with('{') && line.contains(GOAL_TURN))
        .filter(|line| !line.contains("\"result\":"))
        .map(|line| serde_json::from_str(&line.replace(PROBE_SESSION, session)).expect("a frame"))
        .collect();
    let end = frames.iter().position(|f| f["method"] == "turn/completed").expect("the turn ends");
    assert!(frames[0]["method"] == "turn/started", "{}", frames[0]);
    (frames[..end].to_vec(), frames[end].clone())
}

/// docs/90 3.9 (F-118): on Muse a goal set by the person's message is sent
/// once — the message as its own turn, and Muse's goal set only once that
/// turn has finished, so nothing waits queued behind Muse's goal turn.
/// Pause is `goal/pause` and nothing else (no stop, no retract, no send)
/// and keeps what was spent; so do Resume and a relaunch. Stop on the pill
/// likewise sends only the clear, and nothing when Muse never had it. The
/// goal turn is the 3.8 probe's own frames.
#[gpui::test]
fn a_muse_goal_from_the_message_is_sent_once_and_pause_sends_only_the_pause(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("goal-muse-once");
    let root = folder(&state.2, true);
    let (factory, sent) = recording_factory_numbered(true);
    let (baaz, vc, session) = super::checkpoints::session_on(cx, &root, factory, ProviderId::Muse);
    let rt = runtime_of(&baaz, vc);
    let message = "Add the headers and keep going until every .ts file under src/ starts with a one-line comment";
    let condition = "every .ts file under src/ starts with a one-line comment";
    let submitted = |sent: &super::undo::Sent| sent_texts(sent).iter().filter(|s| s.as_str() == message).count();
    let goal_lines = |sent: &super::undo::Sent| sent_texts(sent).into_iter().filter(|s| s.starts_with("goal") || s.starts_with("interrupt:")).collect::<Vec<_>>();
    vc.update(|_, cx| rt.update(cx, |rt, cx| rt.send_with_goal(message.into(), cx)));
    vc.run_until_parked();
    assert_eq!(submitted(&sent), 1, "the person's message goes once, as its own turn");
    assert!(goal_lines(&sent).is_empty(), "Muse's goal waits for that turn: set now, it would run first and queue the message");
    muse_turn(&rt, vc, &session, "t-msg-1", None);
    assert!(vc.update(|_, cx| rt.read(cx).turn_running()), "the message's turn runs");
    muse_turn(&rt, vc, &session, "t-msg-1", Some("Two files have their header."));
    assert_eq!(goal_lines(&sent), vec![format!("goal:{condition}")], "set once the message finished");
    // Muse's goal turn, as the probe saw it.
    let (frames, end) = muse_goal_turn_frames(&session);
    for frame in frames {
        vc.update(|_, cx| rt.update(cx, |rt, cx| rt.apply(frame, cx)));
    }
    vc.run_until_parked();
    assert!(vc.update(|_, cx| rt.read(cx).turn_running()), "Muse's goal turn runs");
    assert_eq!(submitted(&sent), 1, "no second copy of the message");
    // 20 minutes into the goal.
    vc.update(|_, cx| rt.update(cx, |rt, _| rt.goal.as_mut().unwrap().started_at -= 20 * 60_000));
    let pill = |vc: &mut gpui::VisualTestContext| {
        vc.update(|_, cx| {
            let rt = rt.read(cx);
            let goal = rt.goal.clone().expect("a goal");
            let model = crate::session::goals::pill_model(&goal, baaz_core::clock::now_ms() as i64, rt.store_totals()).expect("a pill");
            (model.turns, model.tokens.to_string(), model.elapsed.to_string())
        })
    };
    let working = pill(vc);
    // 143,923: the probe turn's last cumulative `session/tokenUsage`.
    assert_eq!(working, (1, "143k".to_owned(), "20m".to_owned()), "the message's turn counted, the goal turn's tokens so far");
    vc.update(|_, cx| rt.update(cx, |rt, cx| rt.pause_goal(Some("Paused by you.".into()), cx)));
    vc.run_until_parked();
    assert_eq!(goal_lines(&sent), vec![format!("goal:{condition}"), format!("goal-paused:{condition}")], "the pause alone: no stop, no retract");
    assert_eq!(submitted(&sent), 1, "nothing sent by the pause");
    let paused = pill(vc);
    assert_eq!((paused.0, paused.1.as_str()), (2, "143k"), "the goal turn counted at the pause, its tokens kept (F-118: 0)");
    assert_eq!(paused.2, "20m");
    // Muse ends its goal turn itself (probed); the numbers stay.
    vc.update(|_, cx| rt.update(cx, |rt, cx| rt.apply(end, cx)));
    vc.run_until_parked();
    assert_eq!(pill(vc), paused, "the turn's end after the pause changes nothing");
    assert_eq!(submitted(&sent), 1);
    // A relaunch: the row the runtime opens over has the same numbers.
    let workspace = vc.update(|_, cx| baaz.read(cx).session_workspace(&session, cx));
    let reopened = vc.update(|_, cx| cx.new(|cx| SessionRuntime::new(session.clone(), "muse".into(), workspace.clone(), cx)));
    vc.run_until_parked();
    let restored = vc.update(|_, cx| reopened.read(cx).goal.clone()).expect("the paused goal came back");
    let model = crate::session::goals::pill_model(&restored, baaz_core::clock::now_ms() as i64, 0).expect("its pill");
    assert_eq!((model.turns, model.tokens.to_string(), model.elapsed.to_string()), paused, "a relaunch keeps what was spent");
    // Resume: Muse's goal again; the ceilings start over, the pill does not.
    vc.update(|_, cx| rt.update(cx, |rt, cx| rt.resume_goal(cx)));
    vc.run_until_parked();
    assert_eq!(goal_lines(&sent).last().map(String::as_str), Some(format!("goal:{condition}").as_str()));
    assert_eq!(pill(vc), paused, "Resume keeps the turns, tokens and time");
    let goal = goal_of(&rt, vc);
    assert_eq!(goal.over_limit(goal.started_at), None, "the ceilings count the new run only");
    // Stop on the pill: the clear alone.
    vc.update(|_, cx| rt.update(cx, |rt, cx| rt.stop_goal(cx)));
    vc.run_until_parked();
    assert_eq!(goal_lines(&sent).last().map(String::as_str), Some("goal:clear"));
    assert!(!goal_lines(&sent).iter().any(|s| s.starts_with("interrupt:")), "{:#?}", goal_lines(&sent));
    assert_eq!(submitted(&sent), 1);
    // F-350: a Pause while the message's own turn runs. Muse never had the
    // goal, so no goal verb goes, but the work stops — the words stay — and a
    // Stop then leaves nothing to set.
    let before = goal_lines(&sent).len();
    let again = "Tidy it and keep going until the README lists every script";
    vc.update(|_, cx| rt.update(cx, |rt, cx| rt.send_with_goal(again.into(), cx)));
    vc.run_until_parked();
    muse_turn(&rt, vc, &session, "t-msg-3", None);
    vc.update(|_, cx| rt.update(cx, |rt, cx| rt.pause_goal(Some("Paused by you.".into()), cx)));
    vc.run_until_parked();
    assert_eq!(goal_lines(&sent)[before..], ["interrupt:false".to_owned()], "the turn stopped, its words kept");
    vc.update(|_, cx| rt.update(cx, |rt, cx| rt.stop_goal(cx)));
    muse_turn(&rt, vc, &session, "t-msg-3", Some("Listed."));
    assert_eq!(goal_lines(&sent).len(), before + 1, "a stopped goal is never set: {:#?}", goal_lines(&sent));
    cleanup(&root, state);
}

/// docs/90 3.9: Muse's held goal waits for the check named in the
/// condition. Passing already, the goal is met without ever waking a goal
/// turn (nothing to clear); failing, Muse's goal is set (no message of
/// Baaz's: Muse works on by itself).
#[gpui::test]
fn a_muse_goal_held_for_its_check_is_set_only_when_the_check_fails(cx: &mut gpui::TestAppContext) {
    for (check, expect) in [("true", GoalState::Met), ("false", GoalState::Running)] {
        let state = hermetic_state(&format!("goal-muse-check-{check}"));
        let root = folder(&state.2, true);
        let (factory, sent) = recording_factory_numbered(true);
        let (baaz, vc, session) = super::checkpoints::session_on(cx, &root, factory, ProviderId::Muse);
        let rt = runtime_of(&baaz, vc);
        let message = format!("Write it and keep going until `{check}` passes");
        vc.update(|_, cx| rt.update(cx, |rt, cx| rt.send_with_goal(message.clone(), cx)));
        vc.run_until_parked();
        muse_turn(&rt, vc, &session, "t-msg-1", None);
        muse_turn(&rt, vc, &session, "t-msg-1", Some("Done."));
        for _ in 0..50 {
            if goal_of(&rt, vc).last_check.is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
            vc.run_until_parked();
        }
        let seen = sent_texts(&sent);
        let goal_lines: Vec<&String> = seen.iter().filter(|s| s.starts_with("goal")).collect();
        assert_eq!(goal_of(&rt, vc).state, expect, "{check}");
        match expect {
            GoalState::Met => assert!(goal_lines.is_empty(), "met before Muse had it: nothing set, nothing cleared: {seen:#?}"),
            _ => assert_eq!(goal_lines, vec![&format!("goal:`{check}` passes")], "{seen:#?}"),
        }
        assert!(!seen.iter().any(|s| s.starts_with("Baaz ran") || s.starts_with("Keep going")), "{seen:#?}");
        cleanup(&root, state);
    }
}

/// A Muse `session/tokenUsage` frame: the session's running total.
fn muse_usage(rt: &gpui::Entity<SessionRuntime>, vc: &mut gpui::VisualTestContext, session: &str, turn: &str, total: u64) {
    let frame = crate::session::wire_note(
        "session/tokenUsage",
        session,
        serde_json::json!({"turnId": turn, "promptTokens": 0, "totalTokens": 0, "cumulative": {"promptTokens": total, "outputTokens": 0, "totalTokens": total}}),
    );
    vc.update(|_, cx| rt.update(cx, |rt, cx| rt.apply(frame, cx)));
    vc.run_until_parked();
}

/// docs/90 3.10 (F-119): quit while a Muse goal's first message runs, and
/// relaunch. The held `goal/set` was stored with the goal row, so the
/// reopened session sends it once — and no "Baaz restarted …" continue,
/// which waited queued behind the turn Muse woke on its own resume. The
/// turn the quit cut off is drawn ended (history is never a running turn).
/// A turn Muse runs at the reopen is judged first: the goal goes at its
/// end. The pill keeps what was spent across the quit; a usage wait's end
/// sends Muse's goal, never words; a pause Muse refuses says so.
#[gpui::test]
fn a_muse_goal_survives_a_quit(cx: &mut gpui::TestAppContext) {
    for muse_woke_a_turn in [false, true] {
        let state = hermetic_state(&format!("goal-muse-quit-{muse_woke_a_turn}"));
        let root = folder(&state.2, true);
        let (factory, sent) = recording_factory_numbered(true);
        let (baaz, vc, session) = super::checkpoints::session_on(cx, &root, factory, ProviderId::Muse);
        let rt = runtime_of(&baaz, vc);
        let condition = "README.md has a Testing section";
        let goal_lines = |sent: &super::undo::Sent| sent_texts(sent).into_iter().filter(|s| s.starts_with("goal")).collect::<Vec<_>>();
        vc.update(|_, cx| rt.update(cx, |rt, cx| rt.send_with_goal(format!("Write it and keep going until {condition}"), cx)));
        vc.run_until_parked();
        muse_turn(&rt, vc, &session, "t-msg-1", None);
        muse_usage(&rt, vc, &session, "t-msg-1", 37_000);
        assert!(goal_lines(&sent).is_empty(), "held while the message's turn runs (3.9)");
        let shown = |rt: &gpui::Entity<SessionRuntime>, vc: &mut gpui::VisualTestContext| {
            vc.update(|_, cx| {
                let rt = rt.read(cx);
                let goal = rt.goal.clone().expect("a goal");
                crate::session::goals::pill_model(&goal, baaz_core::clock::now_ms() as i64, rt.store_totals()).expect("a pill").tokens.to_string()
            })
        };
        assert_eq!(shown(&rt, vc), "37k");
        // Baaz quits inside the goal's first minute: no tick stored it, the
        // change itself did, and the quit stores its time (docs/90 11.8).
        vc.run_until_parked();
        let id = session.clone();
        let row = crate::db::call(crate::db::path(), move |opened| baaz_core::db::goals::load(&opened.conn, &id).unwrap()).flatten().expect("stored");
        assert_eq!(row.seen_tokens, 37_000, "stored as the tokens moved, before any quit");
        vc.update(|_, cx| baaz.update(cx, |h, cx| h.save_goals_at_quit(cx)));
        let id = session.clone();
        let mut row = crate::db::call(crate::db::path(), move |opened| baaz_core::db::goals::load(&opened.conn, &id).unwrap()).flatten().expect("the stored goal");
        assert_eq!(row.native_pending.as_deref(), Some(condition), "the held goal is stored with the row");
        assert_eq!((row.totals_mark, row.seen_tokens), (Some(0), 37_000), "and what the pill showed");
        // Left by the earlier run, ten minutes into the goal, and last
        // changed before this run began.
        row.updated_at = 1;
        row.started_at = row.updated_at - 10 * 60_000;
        crate::db::call(crate::db::path(), move |opened| baaz_core::db::goals::save(&opened.conn, &row).unwrap());
        vc.update(|window, cx| baaz.update(cx, |h, cx| h.new_session(window, cx)));
        vc.run_until_parked();
        vc.update(|_, cx| baaz.update(cx, |h, _| h.registry.forget_where(|s| s == session)));
        // The relaunch: the session reopens in the background.
        vc.update(|_, cx| baaz.update(cx, |h, cx| h.resume_goals_on_open(cx)));
        vc.run_until_parked();
        assert!(sent_texts(&sent).iter().any(|s| *s == format!("resumed:{session}")), "{:#?}", sent_texts(&sent));
        let reopened = vc.update(|_, cx| baaz.read(cx).registry.find_runtime(baaz.read(cx).active.as_ref(), &session, cx)).expect("reopened");
        assert_ne!(reopened, rt, "a new runtime, as after a relaunch");
        // Its history: the message's turn, cut off by the quit, no end.
        let cut = vec![provider::Delta::TurnStarted {
            turn: aui_protocol::Turn::Assistant { id: "t-msg-1".into(), blocks: Vec::new(), meta: aui_protocol::TurnMeta::default(), timestamp: None },
        }];
        vc.update(|_, cx| reopened.update(cx, |rt, cx| rt.fold_provider_events(vec![provider::ProviderEvent::Deltas { session_id: Some(session.clone()), deltas: cut }], cx)));
        assert!(!vc.update(|_, cx| reopened.read(cx).turn_running()), "a turn that ended while Baaz was closed is not drawn running");
        assert_eq!(shown(&reopened, vc), "37k", "the pill keeps what was spent before Muse's total is back (F-119: 0)");
        if muse_woke_a_turn {
            // F-119: Muse's resume woke a turn of its own.
            muse_turn(&reopened, vc, &session, "t-inbox", None);
        }
        vc.executor().advance_clock(std::time::Duration::from_secs(3));
        vc.run_until_parked();
        if muse_woke_a_turn {
            assert!(goal_lines(&sent).is_empty(), "never a goal set on a busy session: {:#?}", sent_texts(&sent));
            muse_usage(&reopened, vc, &session, "t-inbox", 52_000);
            assert_eq!(shown(&reopened, vc), "52k", "Muse's own total, counted from the stored mark");
            muse_turn(&reopened, vc, &session, "t-inbox", Some("The tests pass."));
        }
        assert_eq!(goal_lines(&sent), vec![format!("goal:{condition}")], "the held goal, once");
        assert!(!sent_texts(&sent).iter().any(|s| s == crate::orchestra::CONTINUE_TEXT || baaz_core::origin::words(s).starts_with("Keep going")), "no words of Baaz's: {:#?}", sent_texts(&sent));
        let goal = goal_of(&reopened, vc);
        assert_eq!((goal.state, goal.native_pending.clone(), goal.resent), (GoalState::Running, None, true));
        assert!(goal.elapsed(baaz_core::clock::now_ms() as i64).starts_with("10m"), "the time before the quit kept, the hours closed not counted: {}", goal.elapsed(baaz_core::clock::now_ms() as i64));
        if !muse_woke_a_turn {
            cleanup(&root, state);
            continue;
        }
        // A usage limit on Muse: its end sets Muse's goal again, no words.
        vc.update(|_, cx| reopened.update(cx, |rt, cx| rt.wait_goal_for_usage(1, cx)));
        vc.update(|_, cx| baaz.update(cx, |h, cx| h.goal_tick(2, cx)));
        vc.run_until_parked();
        assert_eq!(goal_lines(&sent), vec![format!("goal:{condition}"), format!("goal:{condition}")]);
        assert!(!sent_texts(&sent).iter().any(|s| baaz_core::origin::words(s).starts_with("Keep going") || s == crate::orchestra::CONTINUE_TEXT), "{:#?}", sent_texts(&sent));
        // A pause Muse refuses (it holds no goal): the pill says so.
        sent.lock().unwrap().push(("refuse:goal-paused".into(), String::new()));
        vc.update(|_, cx| reopened.update(cx, |rt, cx| rt.pause_goal(Some("Paused by you.".into()), cx)));
        vc.run_until_parked();
        let goal = goal_of(&reopened, vc);
        assert_eq!((goal.state, goal.reason.as_deref()), (GoalState::Paused, Some(crate::session::goals::PAUSE_REFUSED)));
        let pill = crate::session::goals::pill_model(&goal, 0, 0).expect("a pill");
        assert_eq!(pill.check.as_deref(), Some(crate::session::goals::PAUSE_REFUSED));
        cleanup(&root, state);
    }
}

/// docs/90 12.9: the check a project's file declares is an agent's to
/// write: the person's goal on "the tests pass" runs it only once they have
/// agreed to it, and needs them when they say no; a command they name in the
/// goal themselves runs at once.
#[gpui::test]
fn a_goal_asks_about_a_declared_check_and_never_about_the_persons_own(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("goal-declared-check");
    let root = folder(&state.2, true);
    with_check(&root, "true");
    let (factory, _sent) = recording_factory_numbered(true);
    let (baaz, vc, _session) = session_with(cx, &root, factory);
    let rt = runtime_of(&baaz, vc);
    // Changed since.
    std::fs::write(root.join(".baaz/project.toml"), "check = \"touch ran.txt\"\n").unwrap();
    let waiting = |vc: &mut gpui::VisualTestContext| vc.update(|_, cx| rt.read(cx).pending_external_approvals().iter().map(|ask| ask.0.clone()).collect::<Vec<_>>());
    vc.update(|_, cx| rt.update(cx, |rt, cx| rt.send_with_goal("Keep going until the tests pass.".into(), cx)));
    vc.run_until_parked();
    finish_turn(&rt, vc, 1, "Done.");
    let ask = waiting(vc).pop().expect("a card");
    assert!(!root.join("ran.txt").exists() && goal_of(&rt, vc).state == GoalState::Running);
    vc.update(|_, cx| rt.update(cx, |rt, cx| rt.decide_approval(ask, "deny".into(), None, cx)));
    vc.run_until_parked();
    assert!(!root.join("ran.txt").exists());
    assert_eq!(goal_of(&rt, vc).state, GoalState::Blocked, "it needs them");
    // Their own words name this one.
    vc.update(|_, cx| rt.update(cx, |rt, cx| rt.stop_goal(cx)));
    vc.run_until_parked();
    vc.update(|_, cx| rt.update(cx, |rt, cx| rt.send_with_goal("Keep going until `touch mine.txt` passes.".into(), cx)));
    vc.run_until_parked();
    finish_turn(&rt, vc, 2, "Done.");
    assert!(waiting(vc).is_empty(), "no card for the person's own");
    assert!(root.join("mine.txt").exists());
    assert_eq!(goal_of(&rt, vc).state, GoalState::Met);
    cleanup(&root, state);
}
