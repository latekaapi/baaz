use super::*;

fn run() -> HandoffRun {
    HandoffRun::request(
        "src".to_owned(),
        7,
        ProviderId::Muse,
        ProviderId::Codex,
        "muse".to_owned(),
        "gpt-5".to_owned(),
        false,
        false,
        false,
    )
    .expect("fresh request starts")
}

fn session_with_turns() -> Session {
    Session::new("s", aui_protocol::Provider::Muse, "m", "/tmp/proj")
}

#[test]
fn request_starts_in_requested() {
    let run = run();
    assert!(matches!(run.state, HandoffState::Requested));
    assert_eq!(run.epoch, 7);
}

#[test]
fn refusal_with_pending_question() {
    let err = HandoffRun::request(
        "s".to_owned(),
        1,
        ProviderId::Muse,
        ProviderId::Codex,
        String::new(),
        String::new(),
        true,
        false,
        false,
    )
    .expect_err("question pending refuses");
    assert_eq!(err, HandoffRefusal::QuestionPending);
}

#[test]
fn configured_agents_can_continue_in_another_agent_using_the_same_protocol() {
    let start = |agent| HandoffRun::request_to_agent(
        "acp-first.dGhyZWFk".into(), 1, ProviderId::Acp, ProviderId::Acp,
        String::new(), String::new(), false, false, false, Some(agent),
    );
    assert!(start("second").is_ok());
    assert_eq!(start("first").unwrap_err(), HandoffRefusal::SameProvider);
}

#[test]
fn refusal_with_pending_approval() {
    let err = HandoffRun::request(
        "s".to_owned(),
        1,
        ProviderId::Muse,
        ProviderId::ClaudeCode,
        String::new(),
        String::new(),
        false,
        true,
        false,
    )
    .expect_err("approval pending refuses");
    assert_eq!(err, HandoffRefusal::ApprovalPending);
}

#[test]
fn refusal_with_uninterruptible_turn() {
    let err = HandoffRun::request(
        "s".to_owned(),
        1,
        ProviderId::Codex,
        ProviderId::ClaudeCode,
        String::new(),
        String::new(),
        false,
        false,
        true,
    )
    .expect_err("uninterruptible turn refuses");
    assert_eq!(err, HandoffRefusal::TurnUninterruptible);
}

#[test]
fn same_provider_is_a_model_change_not_a_handoff() {
    let err = HandoffRun::request(
        "s".to_owned(),
        1,
        ProviderId::Codex,
        ProviderId::Codex,
        String::new(),
        String::new(),
        false,
        false,
        false,
    )
    .expect_err("same provider is never a handoff");
    assert_eq!(err, HandoffRefusal::SameProvider);
    assert!(is_same_provider(ProviderId::Muse, ProviderId::Muse));
    assert!(!is_same_provider(ProviderId::Muse, ProviderId::Codex));
}

#[test]
fn each_transition_advances_in_order() {
    let mut run = run();
    run.note_quiescing();
    assert!(matches!(run.state, HandoffState::Quiescing));
    let pack = build_pack(&session_with_turns(), "/tmp/proj");
    run.note_checkpointed(pack);
    assert!(matches!(run.state, HandoffState::Checkpointed));
    run.note_prepared("dst".to_owned());
    assert!(matches!(run.state, HandoffState::Prepared));
    assert!(run.acknowledge(7));
    assert!(matches!(run.state, HandoffState::Acknowledged));
    run.activate();
    assert!(matches!(run.state, HandoffState::Activated));
    assert!(!run.cancellable());
}

#[test]
fn epoch_fencing_ignores_a_stale_ack() {
    let mut run = run();
    run.note_quiescing();
    run.note_checkpointed(build_pack(&session_with_turns(), "/tmp/proj"));
    run.note_prepared("dst".to_owned());
    assert!(!run.acknowledge(6), "a superseded epoch is ignored");
    assert!(matches!(run.state, HandoffState::Prepared));
    assert!(run.acknowledge(7));
}

#[test]
fn cancel_before_ack_shuts_the_destination() {
    let mut run = run();
    run.note_quiescing();
    assert!(run.cancellable());
    // No destination yet: nothing to shut down.
    assert!(!run.cancel());
    assert!(matches!(run.state, HandoffState::Cancelled));
}

#[test]
fn cancel_after_prepare_reports_the_open_destination() {
    let mut run = run();
    run.note_quiescing();
    run.note_checkpointed(build_pack(&session_with_turns(), "/tmp/proj"));
    run.note_prepared("dst".to_owned());
    assert!(run.cancel(), "caller must shut the opened destination down");
    assert!(matches!(run.state, HandoffState::Cancelled));
}

#[test]
fn cancel_after_acknowledge_is_a_noop() {
    let mut run = run();
    run.note_quiescing();
    run.note_checkpointed(build_pack(&session_with_turns(), "/tmp/proj"));
    run.note_prepared("dst".to_owned());
    assert!(run.acknowledge(7));
    assert!(!run.cancel());
    assert!(matches!(run.state, HandoffState::Acknowledged));
}

#[test]
fn failure_names_the_reason_and_keeps_the_source_usable() {
    let mut run = run();
    run.note_quiescing();
    run.fail("the child would not start".to_owned());
    assert!(matches!(run.state, HandoffState::Failed { .. }));
    assert_eq!(run.reason.as_deref(), Some("the child would not start"));
}

#[test]
fn files_touched_counts_edits_and_writes_only() {
    use aui_protocol::{ActivityState, Block as B, ToolBody, ToolCall, ToolKind, ToolStatus, Turn as T};
    let call = |id: &str, kind: ToolKind, verb: &str, target: &str| ToolCall {
        id: id.to_owned(),
        kind,
        verb: verb.to_owned(),
        target: target.to_owned(),
        status: ToolStatus::Success,
        duration_ms: Some(1),
        body: ToolBody::Read { lines: 1, output_lines: Vec::new() },
        diff_stat: None,
    };
    let mut session = Session::new("s", aui_protocol::Provider::Muse, "m", "/tmp/proj");
    session.turns.push(T::Assistant {
        id: "a1".to_owned(),
        blocks: vec![
            B::tool_call(call("1", ToolKind::Shell, "Ran", "git ls-files")),
            B::tool_call(call("2", ToolKind::Read, "Read", "src/main.rs")),
            B::tool_call(call("3", ToolKind::Search, "Searched", "fn main")),
            B::tool_call(call("4", ToolKind::Edit, "Edited", "src/lib.rs")),
            B::ToolGroup {
                calls: vec![
                    call("5", ToolKind::Shell, "Ran", "ls"),
                    call("6", ToolKind::Write, "Wrote", "notes.md"),
                ],
                summary: "2 calls".to_owned(),
                state: ActivityState::Done,
            },
        ],
        meta: Default::default(),
        timestamp: None,
    });
    let pack = build_pack(&session, "/tmp/proj");
    assert_eq!(pack.files, vec!["Edited src/lib.rs".to_owned(), "Wrote notes.md".to_owned()]);
}

/// AT-O1: a turn stopped at an edit's card hands over neither that edit
/// as done nor its half of the work as finished.
#[test]
fn a_stopped_turn_says_so_and_claims_no_edit_that_never_ran() {
    use aui_protocol::{Block as B, ToolBody, ToolKind, ToolStatus, Turn as T};
    let call = |id: &str, target: &str, status: ToolStatus| B::ToolCall {
        id: id.to_owned(),
        kind: ToolKind::Edit,
        verb: "Edited".to_owned(),
        target: target.to_owned(),
        status,
        duration_ms: None,
        diff_stat: None,
        body: ToolBody::None,
    };
    let turn = |id: &str, blocks: Vec<B>| T::Assistant { id: id.to_owned(), blocks, meta: Default::default(), timestamp: None };
    let mut session = Session::new("s", aui_protocol::Provider::Claude, "m", "/tmp/proj");
    session.turns.push(turn(
        "a1",
        vec![
            B::Text { text: "Now the import.".to_owned(), streaming: false },
            call("c1", "src/filter.ts", ToolStatus::Success),
            call("c2", "src/main.ts", ToolStatus::Cancelled),
            call("c3", "src/style.css", ToolStatus::Error),
            B::Marker { kind: MarkerKind::TurnCancelled, text: "Stopped".to_owned() },
        ],
    ));
    let pack = build_pack(&session, "/tmp/proj");
    assert_eq!(pack.files, vec!["Edited src/filter.ts".to_owned()]);
    assert!(pack_text(&pack, ProviderId::ClaudeCode).contains("stopped before it finished"));
    session.turns.push(turn("a2", vec![B::Text { text: "All done.".to_owned(), streaming: false }]));
    assert!(!build_pack(&session, "/tmp/proj").stopped, "a later whole reply is not a stopped one");
}

#[test]
fn pack_holds_goal_todos_files_and_workspace() {
    use aui_protocol::{Block as B, Turn as T};
    let mut session = Session::new("s", aui_protocol::Provider::Muse, "m", "/tmp/proj");
    session.turns.push(T::User {
        id: "u1".to_owned(),
        text: "Fix the login redirect".to_owned(),
        attachments: vec![],
        mentions: vec![],
        timestamp: None,
    });
    session.turns.push(T::Assistant {
        id: "a1".to_owned(),
        blocks: vec![
            B::Text { text: "On it.".to_owned(), streaming: false },
            B::Todo {
                items: vec![
                    aui_protocol::TodoItem {
                        label: "Repro the redirect".to_owned(),
                        state: TodoState::Pending,
                        elapsed_ms: None,
                    },
                    aui_protocol::TodoItem {
                        label: "Done already".to_owned(),
                        state: TodoState::Done,
                        elapsed_ms: None,
                    },
                ],
            },
        ],
        meta: Default::default(),
        timestamp: None,
    });
    let pack = build_pack(&session, "/tmp/proj");
    assert_eq!(pack.goal, "Fix the login redirect");
    assert!(pack.summary.contains("On it"), "extractive summary quotes the reply");
    assert_eq!(pack.todos, vec!["Repro the redirect".to_owned()]);
    assert_eq!(pack.workspace, "/tmp/proj");
    assert!(!pack.recent.is_empty());
    let text = pack_text(&pack, ProviderId::Muse);
    assert!(text.starts_with("Continuing a session handed off from Muse. Context follows."));
    assert!(
        text.contains("one-sentence acknowledgement"),
        "the pack tells the destination to acknowledge and wait, not re-execute: {text}"
    );
    // The pack is the app's message, never the person's last ask: the
    // framing comes before the acknowledgement instruction it covers.
    let framing = text.find(PACK_NOT_THE_USER).expect("the pack says it is not the user's request");
    assert!(framing < text.find("one-sentence acknowledgement").expect("the ask"), "{text}");
    assert!(text.lines().nth(1) == Some(PACK_NOT_THE_USER), "{text}");
    let bubble = display_text(&pack, ProviderId::Muse);
    assert!(bubble.len() < text.len());
    assert!(bubble.contains("Handed off from Muse"));
}

#[test]
fn pack_stays_within_its_token_budget() {
    use aui_protocol::{Block as B, Turn as T};
    let mut session = Session::new("s", aui_protocol::Provider::Muse, "m", "/tmp/proj");
    for i in 0..60 {
        session.turns.push(T::User {
            id: format!("u{i}"),
            text: format!("prompt {i} {}", "word ".repeat(200)),
            attachments: vec![],
            mentions: vec![],
            timestamp: None,
        });
        session.turns.push(T::Assistant {
            id: format!("a{i}"),
            blocks: vec![B::Text { text: format!("reply {i} {}", "word ".repeat(200)), streaming: false }],
            meta: Default::default(),
            timestamp: None,
        });
    }
    let pack = build_pack(&session, "/tmp/proj");
    assert!(pack.tokens <= PACK_BUDGET_TOKENS + 1500, "pack tokens {} over budget", pack.tokens);
    // Whole turns only: the first kept turn is a complete quote.
    assert!(!pack.recent.is_empty());
    assert!(pack.recent.len() < 120);
}

#[test]
fn lost_list_is_never_empty() {
    let lost = lost_items();
    assert!(lost.len() >= 5);
    assert!(lost.iter().any(|item| item.label == "Pending approvals"));
}

#[test]
fn card_mirrors_run_state() {
    let mut run = run();
    let card = run.card();
    assert!(matches!(card, Block::Handoff { .. }));
    run.note_quiescing();
    run.note_checkpointed(build_pack(&session_with_turns(), "/tmp/proj"));
    let card = run.card();
    if let Block::Handoff { carried, lost, pack_tokens, .. } = card {
        assert!(!carried.is_empty());
        assert!(!lost.is_empty());
        assert!(pack_tokens.is_some());
    } else {
        panic!("not a handoff card");
    }
}

#[test]
fn no_tick_is_wanted_when_no_run_is_in_flight() {
    let empty: HashMap<String, HandoffRun> = HashMap::new();
    assert!(!handoff_tick_wanted(&empty), "no runs, no timer");
    let mut settled: HashMap<String, HandoffRun> = HashMap::new();
    let mut done = run();
    done.note_quiescing();
    done.note_checkpointed(build_pack(&session_with_turns(), "/tmp/proj"));
    done.note_prepared("dst".to_owned());
    assert!(done.acknowledge(7));
    done.activate();
    settled.insert("a".to_owned(), done);
    let mut cancelled = run();
    cancelled.note_quiescing();
    assert!(!cancelled.cancel());
    settled.insert("b".to_owned(), cancelled);
    assert!(!handoff_tick_wanted(&settled), "settled runs own no timer");
    let mut live: HashMap<String, HandoffRun> = HashMap::new();
    live.insert("c".to_owned(), run());
    assert!(handoff_tick_wanted(&live), "a requested run ticks");
}

#[test]
fn card_ids_carry_their_creation_time() {
    let id = run().card_id;
    let started = handoff_card_started_ms(&id).expect("fresh ids stamp their creation");
    let now =
        SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0);
    assert!(started <= now && now - started < 60_000, "the stamp reads wall-ms");
    assert_eq!(
        handoff_card_started_ms("handoff-deadbeef"),
        None,
        "stamp-less ids show no counter"
    );
}

#[test]
fn a_harvested_summary_replaces_the_extractive_one() {
    let mut run = run();
    run.note_quiescing();
    run.note_checkpointed(build_pack(&session_with_turns(), "/tmp/proj"));
    run.note_summary_pending();
    run.apply_model_summary("Did X. Decided Y. Now at Z. Left: W.".to_owned());
    let pack = run.pack.as_ref().expect("checkpointed pack");
    assert_eq!(pack.summary_kind, SummaryKind::Model);
    assert!(pack.summary.contains("Decided Y"));
    let card = run.card();
    if let Block::Handoff { carried, .. } = card {
        assert_eq!(carried[0].detail.as_deref(), Some("written by a small model"));
    } else {
        panic!("not a handoff card");
    }
}

#[test]
fn a_late_summary_never_lands_on_a_cancelled_run() {
    let mut run = run();
    run.note_quiescing();
    run.note_checkpointed(build_pack(&session_with_turns(), "/tmp/proj"));
    run.note_summary_pending();
    // Cancel during summarising: clean abort, and no destination was
    // ever opened, so there is nothing to shut down.
    assert!(!run.cancel());
    assert!(matches!(run.state, HandoffState::Cancelled));
    assert!(!run.summarising, "cancel stands the summary wait down");
    run.apply_model_summary("late model text".to_owned());
    let pack = run.pack.as_ref().expect("checkpointed pack");
    assert_eq!(pack.summary_kind, SummaryKind::Extractive, "abandoned side sessions change nothing");
}

#[test]
fn a_timeout_keeps_the_extractive_summary() {
    let mut run = run();
    run.note_quiescing();
    run.note_checkpointed(build_pack(&session_with_turns(), "/tmp/proj"));
    run.note_summary_pending();
    let waiting = run.card();
    if let Block::Handoff { carried, .. } = waiting {
        // The wait lives on the summary step now, never the carried row.
        assert_eq!(carried[0].detail.as_deref(), Some("the opening of each early reply"));
    } else {
        panic!("not a handoff card");
    }
    run.note_summary_fallback();
    assert!(!run.summarising);
    let pack = run.pack.as_ref().expect("checkpointed pack");
    assert_eq!(pack.summary_kind, SummaryKind::Extractive);
    let card = run.card();
    if let Block::Handoff { carried, .. } = card {
        assert_eq!(carried[0].detail.as_deref(), Some("the opening of each early reply"));
    } else {
        panic!("not a handoff card");
    }
    // Still checkpointed: the destination opens next.
    assert!(matches!(run.state, HandoffState::Checkpointed));
    assert!(run.cancellable());
}

#[test]
fn the_model_summary_needs_the_switch_and_a_sign_in() {
    // A long session whose pack leaves turns out: worth summarising.
    let pack = big_pack();
    assert!(should_model_summary(true, true, &pack));
    assert!(!should_model_summary(false, true, &pack), "switch off starts no side session");
    assert!(!should_model_summary(true, false, &pack), "signed out starts no side session");
    assert!(!should_model_summary(false, false, &pack));
}

/// A session long enough that the pack budget cuts turns: the recent
/// list is shorter than the source, and the excerpt tops 2k chars.
fn big_pack() -> ContextPack {
    use aui_protocol::{Block as B, Turn as T};
    let mut session = Session::new("s", aui_protocol::Provider::Muse, "m", "/tmp/proj");
    for i in 0..60 {
        session.turns.push(T::User {
            id: format!("u{i}"),
            text: format!("prompt {i} {}", "word ".repeat(200)),
            attachments: vec![],
            mentions: vec![],
            timestamp: None,
        });
        session.turns.push(T::Assistant {
            id: format!("a{i}"),
            blocks: vec![B::Text { text: format!("reply {i} {}", "word ".repeat(200)), streaming: false }],
            meta: Default::default(),
            timestamp: None,
        });
    }
    let pack = build_pack(&session, "/tmp/proj");
    assert!(
        !pack_covers_every_turn(&pack),
        "the fixture really does cut turns ({} of {})",
        pack.recent.len(),
        pack.source_turns
    );
    pack
}

#[test]
fn a_pack_that_carries_every_turn_skips_the_model_summary() {
    use aui_protocol::{Block as B, Turn as T};
    let mut session = Session::new("s", aui_protocol::Provider::Muse, "m", "/tmp/proj");
    session.turns.push(T::User {
        id: "u1".to_owned(),
        text: "Fix the login redirect".to_owned(),
        attachments: vec![],
        mentions: vec![],
        timestamp: None,
    });
    session.turns.push(T::Assistant {
        id: "a1".to_owned(),
        blocks: vec![B::Text { text: "On it.".to_owned(), streaming: false }],
        meta: Default::default(),
        timestamp: None,
    });
    let pack = build_pack(&session, "/tmp/proj");
    assert!(pack_covers_every_turn(&pack));
    assert!(
        !should_model_summary(true, true, &pack),
        "every turn already rides verbatim: no side session, even with the switch on"
    );
}

#[test]
fn a_short_excerpt_skips_the_model_summary() {
    // The pack leaves most of a long source out — but the whole
    // excerpt is a few words, so a model summary still adds nothing
    // over the extractive pack the destination opens with.
    let pack = ContextPack {
        goal: "Fix it".to_owned(),
        summary: "Did it.".to_owned(),
        summary_kind: SummaryKind::Extractive,
        recent: vec![("user".to_owned(), "hi".to_owned())],
        todos: Vec::new(),
        files: Vec::new(),
        stopped: false,
        workspace: "/tmp/proj".to_owned(),
        tokens: 10,
        source_turns: 50,
    };
    assert!(!pack_covers_every_turn(&pack));
    assert!(summary_input(&pack).len() < SUMMARY_MIN_CHARS);
    assert!(!should_model_summary(true, true, &pack));
    // …while a long excerpt from the same cut-down pack earns one.
    let mut long = pack.clone();
    long.recent = vec![("user".to_owned(), "word ".repeat(600))];
    assert!(summary_input(&long).len() >= SUMMARY_MIN_CHARS);
    assert!(should_model_summary(true, true, &long));
}

#[test]
fn handoff_summary_never_delays_the_destination_open() {
    const { assert!(SUMMARY_TIMEOUT_SECS <= 8, "the watchdog is a backstop, not the open gate") };
    // The machine reaches Prepared while a summary is still in flight:
    // nothing in the run gates the destination open on the summary —
    // and landing stands the wait down, since the submitted pack is
    // already the extractive one.
    let mut landed = run();
    landed.note_quiescing();
    landed.note_checkpointed(build_pack(&session_with_turns(), "/tmp/proj"));
    landed.note_summary_pending();
    landed.note_prepared("dst".to_owned());
    assert!(
        matches!(landed.state, HandoffState::Prepared),
        "landing marks Prepared, state is {:?}",
        landed.state
    );
    assert!(!landed.summarising, "landing stands the summary wait down");
    // A summary arriving after landing never upgrades the pack the
    // destination already submitted: the kind stays extractive.
    landed.apply_model_summary("Did X. Decided Y.".to_owned());
    assert_eq!(landed.pack.as_ref().map(|pack| pack.summary_kind), Some(SummaryKind::Extractive));
    assert!(!landed.summarising);
    // …while one that beats the landing still upgrades it.
    let mut early = run();
    early.note_quiescing();
    early.note_checkpointed(build_pack(&session_with_turns(), "/tmp/proj"));
    early.note_summary_pending();
    early.apply_model_summary("Did X. Decided Y.".to_owned());
    assert_eq!(
        early.pack.as_ref().map(|pack| pack.summary_kind),
        Some(SummaryKind::Model)
    );
    assert!(!early.summarising);
}

#[test]
fn a_pack_turn_that_fails_fails_the_handoff() {
    let mut run = run();
    run.note_quiescing();
    run.note_checkpointed(build_pack(&session_with_turns(), "/tmp/proj"));
    run.note_prepared("dst".to_owned());
    // turn/started, then turn/completed{status: failed} on the
    // destination before the ack: the pack never reached any model.
    run.fail_pack_turn("model `gpt-6-astra` does not exist or you lack access".to_owned());
    assert!(
        matches!(run.state, HandoffState::Failed { .. }),
        "a failed pack turn fails the handoff, state is {:?}",
        run.state
    );
    assert_eq!(
        run.reason.as_deref(),
        Some("model `gpt-6-astra` does not exist or you lack access")
    );
    let card = run.card();
    if let Block::Handoff { state: HandoffState::Failed { reason }, .. } = card {
        assert!(reason.contains("gpt-6-astra"), "the card names the reason: {reason}");
    } else {
        panic!("the card reads Failed, got {:?}", card);
    }
}

#[test]
fn a_pack_turn_that_fails_after_activation_fails_the_handoff_once() {
    let mut run = run();
    run.note_quiescing();
    run.note_checkpointed(build_pack(&session_with_turns(), "/tmp/proj"));
    run.note_prepared("dst".to_owned());
    assert!(run.acknowledge(7));
    run.activate();
    assert!(matches!(run.state, HandoffState::Activated));
    // The ack came when the pack turn STARTED; the owner's real case
    // (a model that does not exist) fails after it. That still fails
    // the move, with the turn's reason.
    run.fail_pack_turn("model `gpt-6-astra` does not exist or you lack access".to_owned());
    assert!(matches!(run.state, HandoffState::Failed { .. }), "state is {:?}", run.state);
    assert_eq!(run.reason.as_deref(), Some("model `gpt-6-astra` does not exist or you lack access"));
    assert!(!run.pack_turn_can_fail(), "judged once");
}

#[test]
fn a_later_failed_turn_never_fails_a_handoff_whose_pack_completed() {
    let mut run = run();
    run.note_quiescing();
    run.note_checkpointed(build_pack(&session_with_turns(), "/tmp/proj"));
    run.note_prepared("dst".to_owned());
    assert!(run.acknowledge(7));
    run.activate();
    run.note_pack_completed();
    run.fail_pack_turn("a later turn failed".to_owned());
    assert!(matches!(run.state, HandoffState::Activated), "state is {:?}", run.state);
    assert_eq!(run.reason, None);
}

#[test]
fn a_failed_pack_turn_never_revives_the_run() {
    let mut run = run();
    run.note_quiescing();
    run.note_checkpointed(build_pack(&session_with_turns(), "/tmp/proj"));
    run.note_prepared("dst".to_owned());
    assert!(run.cancel());
    run.fail_pack_turn("late failure".to_owned());
    assert!(
        matches!(run.state, HandoffState::Cancelled),
        "a cancelled run stays cancelled, state is {:?}",
        run.state
    );
}

#[test]
fn the_summary_prompt_asks_for_four_to_eight_lines() {
    let pack = build_pack(&session_with_turns(), "/tmp/proj");
    let prompt = summary_prompt(&summary_input(&pack));
    assert!(prompt.starts_with(SUMMARY_PROMPT_PREFIX));
    assert!(prompt.contains("4-8 line"));
    assert!(prompt.contains("no preamble"));
}

#[test]
fn the_summary_input_is_capped_and_keeps_the_most_recent_whole_turns() {
    use aui_protocol::{Block as B, Turn as T};
    let mut session = Session::new("s", aui_protocol::Provider::Muse, "m", "/tmp/proj");
    for i in 0..40 {
        session.turns.push(T::User {
            id: format!("u{i}"),
            text: format!("prompt-marker-{i} {}", "word ".repeat(100)),
            attachments: vec![],
            mentions: vec![],
            timestamp: None,
        });
        session.turns.push(T::Assistant {
            id: format!("a{i}"),
            blocks: vec![B::Text { text: format!("reply-marker-{i} {}", "word ".repeat(100)), streaming: false }],
            meta: Default::default(),
            timestamp: None,
        });
    }
    let pack = build_pack(&session, "/tmp/proj");
    let input = summary_input(&pack);
    assert!(input.len() <= SUMMARY_INPUT_CHARS, "input {} chars over cap", input.len());
    assert!(input.contains("reply-marker-39"), "the newest turn is kept");
    assert!(!input.contains("reply-marker-0"), "the oldest turn falls off");
    // The first user prompt still arrives as the goal line (the prompt
    // is goal + excerpt by construction) — but its turn is gone from
    // the excerpt itself, whole rather than cut mid-turn.
    assert!(input.starts_with("Goal: prompt-marker-0"));
    assert!(!input.contains("### user\nprompt-marker-0"));
}

#[test]
fn every_transition_out_of_the_wait_stands_the_card_down() {
    // Acknowledge clears a stuck wait.
    let mut settled = run();
    settled.note_quiescing();
    settled.note_checkpointed(build_pack(&session_with_turns(), "/tmp/proj"));
    settled.note_summary_pending();
    settled.note_prepared("dst".to_owned());
    // Landing itself already stood the wait down; re-arm the flag the
    // way a missed stand-down would leave it, then acknowledge.
    settled.summarising = true;
    assert!(settled.acknowledge(7));
    assert!(!settled.summarising, "acknowledge clears the summary wait");
    // Activate clears a stuck wait.
    settled.summarising = true;
    settled.activate();
    assert!(!settled.summarising, "activate clears the summary wait");
    assert!(matches!(settled.state, HandoffState::Activated));
    let card = settled.card();
    if let Block::Handoff { carried, .. } = card {
        assert_ne!(
            carried[0].detail.as_deref(),
            Some("Summarising…"),
            "a settled card never reads Summarising…"
        );
    } else {
        panic!("not a handoff card");
    }
    // Fail clears a stuck wait.
    let mut failed = run();
    failed.note_quiescing();
    failed.note_checkpointed(build_pack(&session_with_turns(), "/tmp/proj"));
    failed.note_summary_pending();
    failed.summarising = true;
    failed.fail("the child would not start".to_owned());
    assert!(!failed.summarising, "fail clears the summary wait");
    let card = failed.card();
    if let Block::Handoff { carried, .. } = card {
        assert_ne!(
            carried[0].detail.as_deref(),
            Some("Summarising…"),
            "a failed card never reads Summarising…"
        );
    } else {
        panic!("not a handoff card");
    }
}

#[test]
fn a_late_harvest_after_ack_keeps_the_extractive_pack() {
    let mut run = run();
    run.note_quiescing();
    run.note_checkpointed(build_pack(&session_with_turns(), "/tmp/proj"));
    run.note_summary_pending();
    run.note_prepared("dst".to_owned());
    assert!(run.acknowledge(7));
    run.activate();
    // The wait was stood down at landing; a side-session answer
    // landing now must not upgrade the submitted pack.
    run.summarising = true;
    run.apply_model_summary("late model text".to_owned());
    assert!(!run.summarising, "a late harvest still stands the wait down");
    let pack = run.pack.as_ref().expect("checkpointed pack");
    assert_eq!(pack.summary_kind, SummaryKind::Extractive, "a late answer changes nothing");
    let card = run.card();
    if let Block::Handoff { carried, .. } = card {
        assert_eq!(carried[0].detail.as_deref(), Some("the opening of each early reply"));
    } else {
        panic!("not a handoff card");
    }
}

#[test]
fn a_watchdog_after_activation_stands_a_stuck_wait_down() {
    let mut run = run();
    run.note_quiescing();
    run.note_checkpointed(build_pack(&session_with_turns(), "/tmp/proj"));
    run.note_summary_pending();
    run.note_prepared("dst".to_owned());
    assert!(run.acknowledge(7));
    run.activate();
    run.summarising = true;
    run.note_summary_fallback();
    assert!(!run.summarising, "a late watchdog still stands the wait down");
    let pack = run.pack.as_ref().expect("checkpointed pack");
    assert_eq!(pack.summary_kind, SummaryKind::Extractive);
}

#[test]
fn the_summary_threshold_counts_characters_not_bytes() {
    // "é" is two bytes but one character: 1_500 of them are 3_000
    // bytes but only ~1_500 characters — under the 2_000-character
    // threshold, so no side session starts.
    let pack = ContextPack {
        goal: "Fix it".to_owned(),
        summary: "Did it.".to_owned(),
        summary_kind: SummaryKind::Extractive,
        recent: vec![("user".to_owned(), "é".repeat(1500))],
        todos: Vec::new(),
        files: Vec::new(),
        stopped: false,
        workspace: "/tmp/proj".to_owned(),
        tokens: 10,
        source_turns: 50,
    };
    assert!(!pack_covers_every_turn(&pack));
    let input = summary_input(&pack);
    assert!(input.len() >= SUMMARY_MIN_CHARS, "bytes alone would qualify: {}", input.len());
    assert!(
        input.chars().count() < SUMMARY_MIN_CHARS,
        "characters do not: {}",
        input.chars().count()
    );
    assert!(
        !should_model_summary(true, true, &pack),
        "the threshold counts characters, not bytes"
    );
}

#[test]
fn cancel_before_ack_with_scripted_destination() {
    // The destination the run opened is a real (scripted) provider the
    // caller shuts down on cancel: the shutdown is total — a send past
    // it is refused rather than answered.
    let adapter = provider::scripted::ScriptedProvider::new();
    let mut dest = provider::Provider::new(adapter);
    dest.connect(&provider::ConnectInfo::new("baaz", "test")).expect("scripted connects");
    let mut run = run();
    run.note_quiescing();
    run.note_checkpointed(build_pack(&session_with_turns(), "/tmp/proj"));
    run.note_prepared("scripted-dst".to_owned());
    assert!(run.cancel());
    dest.shutdown();
    let refused = dest.send(provider::Command::SubmitInput {
        request_id: "r".to_owned(),
        session_id: "scripted-dst".to_owned(),
        parts: vec![provider::SubmissionPart::Text("late".to_owned())],
        display_text: None,
        effort: None,
    });
    assert!(refused.is_err(), "a shut destination answers nothing");
}
