/// Each chip mode selects its own built-in profile: Full access the
/// unsandboxed one, Ask the human reviewer, never the judge's default.
#[test]
fn each_mode_selects_its_own_permission_profile() {
    use aui_protocol::PermissionMode as M;
    assert_eq!(super::permission_profile(M::AllowAll), ":unrestricted");
    assert_eq!(super::permission_profile(M::OnRequest), ":auto-review");
    assert_eq!(super::permission_profile(M::PromptUnmatched), ":ask-me");
    assert_eq!(super::permission_profile(M::DenyUnmatched), ":read-only");
}

use super::*;
use transcript_core::{TERMINAL_RAN_VERB, TERMINAL_RUNNING_VERB};

fn started(fold: &mut MuseFold, session_id: &str) {
    fold.apply(MuseEvent::Notification {
        method: "session/started".to_owned(),
        params: serde_json::json!({ "session": { "sessionId": session_id } }),
        cursor: None,
        session_id: Some(session_id.to_owned()),
    });
}

#[test]
fn a_pinned_session_outlives_any_number_of_others() {
    let mut fold = MuseFold::new();
    started(&mut fold, "followed");
    fold.pin("followed");
    for index in 0..SESSION_CACHE_LIMIT * 3 {
        started(&mut fold, &format!("s-{index}"));
    }
    assert!(fold.session("followed").is_some(), "the pinned session is kept");
    assert_eq!(fold.session_ids().count(), SESSION_CACHE_LIMIT + 1, "the others still bound");
    fold.unpin("followed");
    started(&mut fold, "next");
    assert!(fold.session("followed").is_none(), "unpinned, it is the oldest again");
}

#[test]
fn a_fold_keeps_only_its_most_recent_sessions() {
    let mut fold = MuseFold::new();
    for index in 0..SESSION_CACHE_LIMIT + 3 {
        started(&mut fold, &format!("s-{index}"));
    }
    let kept: Vec<&str> = fold.session_ids().collect();
    assert_eq!(kept.len(), SESSION_CACHE_LIMIT, "the bound holds");
    assert!(!kept.contains(&"s-0"), "the oldest session was evicted");
    assert!(
        kept.contains(&format!("s-{}", SESSION_CACHE_LIMIT + 2).as_str()),
        "the session just touched is kept"
    );
}

#[test]
fn a_re_touched_session_survives_the_bound() {
    let mut fold = MuseFold::new();
    started(&mut fold, "keep");
    for index in 0..SESSION_CACHE_LIMIT {
        started(&mut fold, &format!("s-{index}"));
        started(&mut fold, "keep");
    }
    assert!(fold.session("keep").is_some(), "the active session is never the eviction");
}

#[test]
fn closing_a_session_drops_its_fold() {
    let mut fold = MuseFold::new();
    started(&mut fold, "a");
    started(&mut fold, "b");
    fold.close_session("a");
    assert!(fold.session("a").is_none());
    assert!(fold.session("b").is_some());
    fold.close_session("a");
}

#[test]
fn a_removed_turn_takes_its_cached_slots_with_it() {
    let mut fold = MuseFold::new();
    let session = "s";
    started(&mut fold, session);
    let item = serde_json::json!({
        "item": {
            "itemId": "i-1",
            "turnId": "t-1",
            "kind": "toolCall",
            "status": "completed",
            "revision": 1,
            "tool": "shell",
            "commandText": "ls",
        }
    });
    fold.apply(MuseEvent::Notification {
        method: "item/completed".to_owned(),
        params: item,
        cursor: None,
        session_id: Some(session.to_owned()),
    });
    assert!(fold.sessions["s"].builder.turn_of(&item_key("i-1")).is_some(), "the tool card is filed");
    fold.apply(MuseEvent::Notification {
        method: "turn/retracted".to_owned(),
        params: serde_json::json!({ "turnId": "t-1", "commandId": "c-1" }),
        cursor: None,
        session_id: Some(session.to_owned()),
    });
    assert!(fold.sessions["s"].builder.turn_of(&item_key("i-1")).is_none(), "and goes with the turn");
}

fn complete_item(item_id: &str, turn_id: &str, kind: &str, status: &str, revision: u32, recorded_at: Option<&str>) -> Value {
    let mut item = serde_json::json!({
        "itemId": item_id,
        "turnId": turn_id,
        "kind": kind,
        "status": status,
        "revision": revision,
    });
    if let Some(at) = recorded_at {
        item["recordedAt"] = Value::String(at.to_owned());
    }
    serde_json::json!({ "item": item })
}

#[test]
fn a_user_turn_carries_the_wire_clock() {
    let mut fold = MuseFold::new();
    started(&mut fold, "s");
    fold.apply(MuseEvent::Notification {
        method: "item/completed".to_owned(),
        params: complete_item("m-1", "t-1", "userMessage", "completed", 1, Some("2026-09-09T07:23:19.200000Z")),
        cursor: None,
        session_id: Some("s".to_owned()),
    });
    let session = fold.sessions["s"].builder.session();
    let turn = session.turns.iter().find(|turn| turn.id() == "m-1").expect("user turn");
    assert_eq!(turn.timestamp(), Some(1_788_938_599_200));
}

#[test]
fn a_turn_without_a_wire_clock_stays_untimed() {
    let mut fold = MuseFold::new();
    started(&mut fold, "s");
    fold.apply(MuseEvent::Notification {
        method: "item/completed".to_owned(),
        params: complete_item("m-1", "t-1", "userMessage", "completed", 1, None),
        cursor: None,
        session_id: Some("s".to_owned()),
    });
    let session = fold.sessions["s"].builder.session();
    let turn = session.turns.iter().find(|turn| turn.id() == "m-1").expect("user turn");
    assert_eq!(turn.timestamp(), None);
}

#[test]
fn a_turn_keeps_the_durable_stamp_not_the_ephemeral_one() {
    let mut fold = MuseFold::new();
    started(&mut fold, "s");
    for (method, status, revision, at) in [
        ("item/started", "inProgress", 1, "2026-09-09T07:23:19.000000Z"),
        ("item/completed", "completed", 2, "2026-09-09T07:23:19.200000Z"),
    ] {
        let params = serde_json::json!({
            "item": {
                "itemId": "i-1",
                "turnId": "t-1",
                "kind": "agentMessage",
                "status": status,
                "revision": revision,
                "text": "done",
                "recordedAt": at,
            }
        });
        fold.apply(MuseEvent::Notification {
            method: method.to_owned(),
            params,
            cursor: None,
            session_id: Some("s".to_owned()),
        });
    }
    let session = fold.sessions["s"].builder.session();
    let turn = session.turns.iter().find(|turn| turn.id() == "t-1").expect("assistant turn");
    assert_eq!(turn.timestamp(), Some(1_788_938_599_200));
}

/// B12: a reasoning trace reads real elapsed — the `recordedAt` span
/// from first sighting to the terminal revision — not a frozen zero.
#[test]
fn reasoning_elapsed_comes_from_item_timings() {
    let mut fold = MuseFold::new();
    started(&mut fold, "s");
    for (method, revision, at) in [
        ("item/started", 1, "2026-09-09T07:23:19.000000Z"),
        ("item/completed", 2, "2026-09-09T07:23:24.000000Z"),
    ] {
        let params = serde_json::json!({
            "item": {
                "itemId": "r-1",
                "turnId": "t-1",
                "kind": "reasoning",
                "status": "completed",
                "revision": revision,
                "text": "thinking it over",
                "recordedAt": at,
            }
        });
        fold.apply(MuseEvent::Notification {
            method: method.to_owned(),
            params,
            cursor: None,
            session_id: Some("s".to_owned()),
        });
    }
    let session = fold.sessions["s"].builder.session();
    let mut elapsed = Vec::new();
    for turn in &session.turns {
        if let Turn::Assistant { blocks, .. } = turn {
            for block in blocks {
                if let Block::Thinking { elapsed_ms, .. } = block {
                    elapsed.push(*elapsed_ms);
                }
            }
        }
    }
    assert_eq!(elapsed, [5_000], "the 5 s span between the revisions: {elapsed:?}");
}

/// Live 2026-12-03: two summary parts streamed as one run-on sentence
/// ("decoding logic.Extending validation"); each is a paragraph, as the
/// settled item reads.
#[test]
fn a_new_summary_part_streams_as_its_own_paragraph() {
    let mut fold = MuseFold::new();
    started(&mut fold, "s");
    let send = |fold: &mut MuseFold, method: &str, params: serde_json::Value| {
        fold.apply(MuseEvent::Notification { method: method.to_owned(), params, cursor: None, session_id: Some("s".to_owned()) });
    };
    let item = serde_json::json!({ "itemId": "r-1", "turnId": "t-1", "kind": "reasoning", "status": "inProgress", "revision": 1 });
    send(&mut fold, "item/started", serde_json::json!({ "item": item }));
    for (field, delta) in [("summary.0", "Reading "), ("summary.0", "main."), ("summary.1", "Checking "), ("summary.1", "names.")] {
        send(&mut fold, "item/delta", serde_json::json!({ "itemId": "r-1", "field": field, "delta": delta, "sessionId": "s" }));
    }
    let traces: Vec<String> = fold.sessions["s"].builder.session().turns.iter().filter_map(|turn| match turn {
        Turn::Assistant { blocks, .. } => Some(blocks),
        _ => None,
    }).flatten().filter_map(|block| match block {
        Block::Thinking { text, .. } => Some(text.clone()),
        _ => None,
    }).collect();
    assert_eq!(traces, ["Reading main.\n\nChecking names."]);
}

#[test]
fn command_text_stops_at_its_cap() {
    let mut fold = MuseFold::new();
    for index in 0..COMMAND_TEXT_CAP + 10 {
        fold.record_command("s", &format!("c-{index}"), "hello");
    }
    let side = fold.side("s").expect("session exists");
    assert_eq!(side.command_text.len(), COMMAND_TEXT_CAP);
    assert!(!side.command_text.contains_key("c-0"), "the oldest went first");
    assert!(side.command_text.contains_key(&format!("c-{}", COMMAND_TEXT_CAP + 9)));
}

#[test]
fn a_queued_submission_keeps_its_text_past_the_cap() {
    let mut fold = MuseFold::new();
    fold.record_queued("s", "t-q", "c-q", "the queued prompt");
    for index in 0..COMMAND_TEXT_CAP + 10 {
        fold.record_command("s", &format!("c-{index}"), "hello");
    }
    let side = fold.side("s").expect("session exists");
    let queued = side.queued_turn("t-q").expect("still queued");
    assert_eq!(side.queued_text(queued), "the queued prompt");
}

#[test]
fn a_known_cancel_reason_becomes_its_sentence() {
    assert_eq!(cancellation_text("cancel:superseded"), "A newer message replaced this reply.");
    // docs/90 7.1: the person's own Stop is the one row every provider draws.
    assert_eq!(cancellation_text("cancel:user"), provider::facts::STOPPED_TEXT);
    assert_eq!(cancellation_text("interrupt:user"), provider::facts::STOPPED_TEXT);
    assert_eq!(cancellation_text("cancelled during model step"), provider::facts::STOPPED_TEXT);
}

#[test]
fn an_unknown_log_token_is_not_printed_on_the_marker() {
    assert_eq!(cancellation_text("cancel:something_new"), "Turn cancelled");
}

#[test]
fn an_unknown_short_reason_is_kept_verbatim() {
    assert_eq!(cancellation_text("the host is going down"), "the host is going down");
}

#[test]
fn an_unknown_long_reason_is_truncated() {
    let reason = "x".repeat(CANCEL_REASON_CAP + 50);
    let text = cancellation_text(&reason);
    assert_eq!(text.chars().count(), CANCEL_REASON_CAP + 1, "cap plus the ellipsis mark");
    assert!(text.ends_with('…'));
}

#[test]
fn a_repeated_backfill_item_folds_to_nothing() {
    // A top-up page overlaps the live suffix it was paged past, so the
    // same `item/completed` can arrive twice. The revision rule makes the
    // second fold a no-op rather than a duplicate card.
    let mut fold = MuseFold::new();
    let session = "s";
    started(&mut fold, session);
    let event = || MuseEvent::Notification {
        method: "item/completed".to_owned(),
        params: serde_json::json!({
            "item": {
                "itemId": "i-1",
                "turnId": "t-1",
                "kind": "toolCall",
                "status": "completed",
                "revision": 1,
                "tool": "shell",
                "commandText": "ls",
            }
        }),
        cursor: Some("v:s:1".to_owned()),
        session_id: Some(session.to_owned()),
    };
    assert!(!fold.apply(event()).is_empty(), "the first fold draws the card");
    let turns = fold.session(session).map(|s| s.turns.len()).unwrap_or(0);
    assert!(fold.apply(event()).is_empty(), "the repeat folds to nothing");
    assert_eq!(
        fold.session(session).map(|s| s.turns.len()).unwrap_or(0),
        turns,
        "and adds no second turn"
    );
}

fn token_usage_event(turn_id: &str, usage: Value) -> MuseEvent {
    MuseEvent::Notification {
        method: "session/tokenUsage".to_owned(),
        params: serde_json::json!({ "turnId": turn_id, "promptTokens": 10, "usage": usage }),
        cursor: None,
        session_id: Some("s".to_owned()),
    }
}

fn open_assistant_turn(fold: &mut MuseFold, item_id: &str, turn_id: &str) {
    fold.apply(MuseEvent::Notification {
        method: "item/completed".to_owned(),
        params: serde_json::json!({
            "item": {
                "itemId": item_id,
                "turnId": turn_id,
                "kind": "agentMessage",
                "status": "completed",
                "revision": 1,
                "text": "working",
            }
        }),
        cursor: None,
        session_id: Some("s".to_owned()),
    });
}

fn finish_turn(fold: &mut MuseFold, turn_id: &str) {
    fold.apply(MuseEvent::Notification {
        method: "turn/completed".to_owned(),
        params: serde_json::json!({ "turnId": turn_id, "terminal": "completed", "durationMs": 5 }),
        cursor: None,
        session_id: Some("s".to_owned()),
    });
}

fn finished_meta(fold: &MuseFold, turn_id: &str) -> TurnMeta {
    let session = fold.sessions["s"].builder.session();
    let turn = session.turns.iter().find(|turn| turn.id() == turn_id).expect("assistant turn");
    match turn {
        Turn::Assistant { meta, .. } => meta.clone(),
        Turn::User { .. } => panic!("expected an assistant turn"),
    }
}

#[test]
fn cache_counters_fill_from_an_event_carrying_them() {
    let mut fold = MuseFold::new();
    started(&mut fold, "s");
    open_assistant_turn(&mut fold, "m-1", "t-1");
    fold.apply(token_usage_event(
        "t-1",
        serde_json::json!({
            "outputTokens": 7,
            "reasoningTokens": 3,
            "cacheReadTokens": 11,
            "cacheWriteTokens": 13,
            "cachedTokens": 17,
        }),
    ));
    finish_turn(&mut fold, "t-1");
    let meta = finished_meta(&fold, "t-1");
    assert_eq!(meta.cache_read_tokens, Some(11));
    assert_eq!(meta.cache_write_tokens, Some(13));
    assert_eq!(meta.cached_tokens, 17);
}

#[test]
fn missing_cache_keys_stay_unknown_not_zero() {
    let mut fold = MuseFold::new();
    started(&mut fold, "s");
    open_assistant_turn(&mut fold, "m-1", "t-1");
    fold.apply(token_usage_event("t-1", serde_json::json!({ "outputTokens": 7 })));
    finish_turn(&mut fold, "t-1");
    let meta = finished_meta(&fold, "t-1");
    assert_eq!(meta.cache_read_tokens, None, "unknown is not zero");
    assert_eq!(meta.cache_write_tokens, None, "unknown is not zero");
    assert_ne!(meta.cache_read_tokens, Some(0));
    assert_ne!(meta.cache_write_tokens, Some(0));
    assert_eq!(meta.cached_tokens, 0);
}

#[test]
fn absent_then_present_merges_to_some() {
    // The easy mistake is overwriting: the second event's `Some(5)`
    // must survive the first event's absence, not be cleared by it —
    // and absence first must not pin the accumulator to `None`.
    let mut fold = MuseFold::new();
    started(&mut fold, "s");
    open_assistant_turn(&mut fold, "m-1", "t-1");
    fold.apply(token_usage_event("t-1", serde_json::json!({ "outputTokens": 1 })));
    fold.apply(token_usage_event(
        "t-1",
        serde_json::json!({ "outputTokens": 2, "cacheReadTokens": 5 }),
    ));
    finish_turn(&mut fold, "t-1");
    let meta = finished_meta(&fold, "t-1");
    assert_eq!(meta.cache_read_tokens, Some(5));
    assert_eq!(meta.cache_write_tokens, None, "never carried, still unknown");
}

#[test]
fn present_cache_values_sum_across_events() {
    let mut fold = MuseFold::new();
    started(&mut fold, "s");
    open_assistant_turn(&mut fold, "m-1", "t-1");
    fold.apply(token_usage_event(
        "t-1",
        serde_json::json!({
            "outputTokens": 1,
            "cacheReadTokens": 4,
            "cacheWriteTokens": 1,
            "cachedTokens": 10,
        }),
    ));
    fold.apply(token_usage_event(
        "t-1",
        serde_json::json!({
            "outputTokens": 2,
            "cacheReadTokens": 6,
            "cacheWriteTokens": 2,
            "cachedTokens": 20,
        }),
    ));
    finish_turn(&mut fold, "t-1");
    let meta = finished_meta(&fold, "t-1");
    assert_eq!(meta.cache_read_tokens, Some(10));
    assert_eq!(meta.cache_write_tokens, Some(3));
    assert_eq!(meta.cached_tokens, 30);
}

fn tool_call_item(item_id: &str, revision: u32, status: &str, summary: Option<Value>) -> Value {
    let mut item = serde_json::json!({
        "itemId": item_id,
        "turnId": "t-1",
        "kind": "toolCall",
        "status": status,
        "revision": revision,
        "tool": "edit",
    });
    if let Some(summary) = summary {
        item["patchSummary"] = summary;
    }
    serde_json::json!({ "item": item })
}

fn apply_item(fold: &mut MuseFold, method: &str, params: Value) {
    fold.apply(MuseEvent::Notification {
        method: method.to_owned(),
        params,
        cursor: None,
        session_id: Some("s".to_owned()),
    });
}

fn tool_call_block(fold: &MuseFold, item_id: &str) -> Block {
    let session = fold.sessions["s"].builder.session();
    session
        .turns
        .iter()
        .flat_map(|turn| turn.blocks())
        .find(|block| matches!(block, Block::ToolCall { id, .. } if id == item_id))
        .cloned()
        .expect("tool card")
}

#[test]
fn a_patch_summary_maps_to_diff_stat() {
    let mut fold = MuseFold::new();
    started(&mut fold, "s");
    apply_item(
        &mut fold,
        "item/completed",
        tool_call_item(
            "i-edit-1",
            1,
            "completed",
            Some(serde_json::json!({ "added": 10, "files": 2, "removed": 3 })),
        ),
    );
    match tool_call_block(&fold, "i-edit-1") {
        Block::ToolCall { diff_stat, .. } => assert_eq!(
            diff_stat,
            Some(DiffStat { added: 10, removed: 3, files: 2 }),
            "wire counts map verbatim"
        ),
        block => panic!("expected a tool card, drew {block:?}"),
    }
}

#[test]
fn a_missing_patch_summary_draws_no_chip() {
    let mut fold = MuseFold::new();
    started(&mut fold, "s");
    apply_item(&mut fold, "item/completed", tool_call_item("i-edit-1", 1, "completed", None));
    match tool_call_block(&fold, "i-edit-1") {
        Block::ToolCall { diff_stat, .. } => {
            assert_eq!(diff_stat, None, "no summary on the wire draws no chip");
        }
        block => panic!("expected a tool card, drew {block:?}"),
    }
}

#[test]
fn a_summary_arriving_late_lands_and_sticks() {
    // The summary may first appear on `item/completed` after a
    // summary-less `item/started`, and a later revision that omits it is
    // "no news", not "now zero" — the chip must land, then stay.
    let mut fold = MuseFold::new();
    started(&mut fold, "s");
    apply_item(&mut fold, "item/started", tool_call_item("i-edit-1", 1, "inProgress", None));
    match tool_call_block(&fold, "i-edit-1") {
        Block::ToolCall { diff_stat, .. } => assert_eq!(diff_stat, None),
        block => panic!("expected a tool card, drew {block:?}"),
    }
    apply_item(
        &mut fold,
        "item/completed",
        tool_call_item(
            "i-edit-1",
            2,
            "completed",
            Some(serde_json::json!({ "added": 4, "files": 1, "removed": 2 })),
        ),
    );
    match tool_call_block(&fold, "i-edit-1") {
        Block::ToolCall { diff_stat, .. } => assert_eq!(
            diff_stat,
            Some(DiffStat { added: 4, removed: 2, files: 1 }),
            "the late summary lands"
        ),
        block => panic!("expected a tool card, drew {block:?}"),
    }
    apply_item(&mut fold, "item/updated", tool_call_item("i-edit-1", 3, "completed", None));
    match tool_call_block(&fold, "i-edit-1") {
        Block::ToolCall { diff_stat, .. } => assert_eq!(
            diff_stat,
            Some(DiffStat { added: 4, removed: 2, files: 1 }),
            "absence on an update is no news, not now zero"
        ),
        block => panic!("expected a tool card, drew {block:?}"),
    }
}

/// The canned provider turn: the person's turn, one assistant turn with
/// one text block, and its footer — the same shape
/// `provider::scripted::ScriptedProvider` emits.
fn scripted_deltas(text: &str) -> Vec<Delta> {
    let turn_id = "a-1".to_owned();
    vec![
        Delta::TurnStarted {
            turn: Turn::User {
                id: "u-1".to_owned(),
                text: text.to_owned(),
                attachments: Vec::new(),
                mentions: Vec::new(),
                timestamp: None,
            },
        },
        Delta::TurnStarted {
            turn: Turn::Assistant {
                id: turn_id.clone(),
                blocks: Vec::new(),
                meta: TurnMeta::default(),
                timestamp: None,
            },
        },
        Delta::BlockAdded {
            turn_id: turn_id.clone(),
            block: Block::Text { text: format!("echo: {text}"), streaming: false },
        },
        Delta::TurnFinished { turn_id, meta: TurnMeta::default() },
    ]
}

#[test]
fn apply_deltas_creates_the_session_with_the_caller_provider() {
    let mut fold = MuseFold::new();
    assert!(fold.session("s-9").is_none());
    fold.ensure_session("s-9", Provider::Codex, "scripted", "/tmp");
    let session = fold.session("s-9").expect("ensure creates the entry");
    assert_eq!(session.agent, Provider::Codex, "the lane's provider is recorded");
    assert_eq!(session.model, "scripted");
    assert_eq!(session.cwd, "/tmp");
    assert!(session.turns.is_empty());
    assert_eq!(
        fold.side("s-9"),
        Some(&SideState::default()),
        "the provider lane reports nothing into side state"
    );
    // A second caller never re-labels another lane's session.
    fold.ensure_session("s-9", Provider::Muse, "other", "/elsewhere");
    assert_eq!(
        fold.session("s-9").expect("still there").agent,
        Provider::Codex,
        "the first lane keeps the session"
    );
}

#[test]
fn apply_deltas_folds_a_turn_in_order() {
    let mut fold = MuseFold::new();
    fold.ensure_session("s-1", Provider::Codex, String::new(), String::new());
    let landed = fold.apply_deltas("s-1", scripted_deltas("hello"));
    assert_eq!(landed.len(), 4, "every canned delta lands");
    let session = fold.session("s-1").expect("the lane folded a session");
    assert_eq!(session.turns.len(), 2, "the user turn and the assistant turn");
    let texts: Vec<&str> = session
        .turns
        .iter()
        .flat_map(|turn| turn.blocks())
        .filter_map(|block| match block {
            Block::Text { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert!(texts.iter().any(|text| text.contains("echo: hello")), "the scripted reply text folded");
    assert_eq!(
        fold.side("s-1"),
        Some(&SideState::default()),
        "folding deltas leaves side state alone"
    );
}

#[test]
fn apply_deltas_ignores_a_delta_for_an_unknown_turn() {
    let mut fold = MuseFold::new();
    fold.ensure_session("s-1", Provider::Codex, String::new(), String::new());
    fold.apply_deltas("s-1", scripted_deltas("hello"));
    let turns_before = fold.session("s-1").expect("folded").turns.len();
    let landed = fold.apply_deltas(
        "s-1",
        vec![
            Delta::BlockAdded {
                turn_id: "ghost".to_owned(),
                block: Block::Text { text: "late".to_owned(), streaming: false },
            },
            Delta::TurnFinished { turn_id: "ghost".to_owned(), meta: TurnMeta::default() },
        ],
    );
    assert!(landed.is_empty(), "a late delta for a gone turn lands nowhere");
    assert_eq!(
        fold.session("s-1").expect("folded").turns.len(),
        turns_before,
        "the transcript is unchanged"
    );
}

#[test]
fn provider_lane_turns_then_a_client_block_lands_in_its_own_turn() {
    // H2b: the provider lane folds its turns through `apply_deltas`, which
    // never minted turn handles — so the next client-authored block (the
    // handoff card, the destination's origin marker) read the provider's
    // user turn at the newborn key's index, `BlockAdded` was refused, and
    // the old `push_block` underflowed `len() - 1` and panicked.
    let mut fold = MuseFold::new();
    fold.ensure_session("s-1", Provider::Codex, String::new(), String::new());
    fold.apply_deltas("s-1", scripted_deltas("hello"));
    let deltas = fold.append_client_block(
        "s-1",
        "card-1",
        Block::Text { text: "handed off".to_owned(), streaming: false },
    );
    assert!(!deltas.is_empty(), "the client block lands");
    let session = fold.session("s-1").expect("folded");
    assert_eq!(session.turns.len(), 3, "provider turns plus the card's own turn");
    assert!(
        matches!(session.turns[0], Turn::User { .. }),
        "the provider's user turn is untouched"
    );
    let card_turn = session.turns.last().expect("a card turn");
    assert_eq!(card_turn.blocks().len(), 1, "the card sits in its own turn");
    assert!(
        card_turn.blocks().iter().any(|block| matches!(
            block,
            Block::Text { text, .. } if text == "handed off"
        )),
        "and it is the block that was sent"
    );
}

#[test]
fn a_terminal_run_folds_to_a_shell_card_not_raw_json() {
    // D51: the card names the command and the tab, carries the exit
    // and the duration, and bodies the run's output — never the raw
    // request/response JSON the generic MCP card would paint.
    let mut fold = MuseFold::new();
    started(&mut fold, "s");
    let result = serde_json::json!({
        "tab": "t1", "block": "t1:0", "status": "exited",
        "exit_code": 0, "duration_ms": 42,
        "output": "hi\n", "truncated_bytes": 0, "cursor": "c:9",
    })
    .to_string();
    fold.apply(MuseEvent::Notification {
        method: "item/completed".to_owned(),
        params: serde_json::json!({ "item": {
            "itemId": "i-term-1", "turnId": "t-1", "kind": "toolCall",
            "status": "completed", "revision": 1, "tool": "terminal_run",
            "callId": "call_i-term-1",
            "args": "{\"command\": \"echo hi\", \"tab\": \"auto\"}",
            "visibleOutput": result, "exitCode": 0, "durationMs": 42,
        }}),
        cursor: None,
        session_id: Some("s".to_owned()),
    });
    let session = fold.sessions["s"].builder.session();
    let card = session.turns.iter().flat_map(|turn| turn.blocks()).find_map(|block| match block {
        Block::ToolCall { id, kind, verb, target, status, duration_ms, body, .. } if id == "i-term-1" => {
            Some((kind.clone(), verb.clone(), target.clone(), *status, *duration_ms, body.clone()))
        }
        _ => None,
    }).expect("terminal tool card");
    assert_eq!(card.0, ToolKind::Shell, "a shell card, not a generic MCP card");
    assert_eq!(card.1, TERMINAL_RAN_VERB);
    assert_eq!(card.2, "echo hi · t1", "the command plus the tab label");
    assert_eq!(card.3, ToolStatus::Success);
    assert_eq!(card.4, Some(42));
    match card.5 {
        ToolBody::Shell { output_lines, exit_code, live } => {
            assert_eq!(output_lines, vec!["hi".to_owned()]);
            assert_eq!(exit_code, Some(0));
            assert!(!live);
        }
        body => panic!("a shell body, not {body:?}"),
    }
}

fn tool_item(tool: &str, args: Option<Value>, visible: &str, status: &str) -> msp::Item {
    serde_json::from_value(serde_json::json!({
        "itemId": "i-1",
        "turnId": "t-1",
        "kind": "toolCall",
        "status": status,
        "revision": 1,
        "tool": tool,
        "args": args.map(|args| args.to_string()),
        "visibleOutput": visible,
    }))
    .expect("a test tool item deserialises")
}

fn presented(
    tool: &str,
    args: Option<Value>,
    visible: &str,
    terminal: bool,
) -> (String, String, ToolStatus, ToolBody) {
    let item = tool_item(tool, args, visible, if terminal { "completed" } else { "inProgress" });
    let (kind, verb, target) =
        tool_shape(&item.tool.clone().unwrap_or_default(), item.args.as_deref());
    let call = tool_presentation(kind, verb, target, &item, terminal).block().as_tool_call().unwrap();
    (call.verb, call.target, call.status, call.body)
}

#[test]
fn a_bash_input_card_shows_only_the_output_lines() {
    let visible = serde_json::json!({
        "session_id": "sess-1",
        "yield_time_ms": 5000,
        "chunk_id": "chunk-9",
        "work_id": "work-3",
        "execution_state": "completed",
        "original_output_tokens": 512,
        "exit_code": 0,
        "output": "line one\nline two",
        "model_guidance": "Poll again with bash_input until done. Never show this to the user.",
    })
    .to_string();
    let args = Some(serde_json::json!({"session_id": "sess-1", "yield_time_ms": 5000}));
    let (verb, target, status, body) = presented("bash_input", args, &visible, true);
    assert_eq!(verb, "Ran", "a human verb, not the tool name");
    assert_ne!(target, "bash_input", "the tool name never leaks into the title");
    assert_eq!(status, ToolStatus::Success);
    let ToolBody::Shell { output_lines, exit_code, live } = body else {
        panic!("an interactive-exec result folds as a shell body");
    };
    assert_eq!(output_lines, vec!["line one".to_owned(), "line two".to_owned()]);
    assert_eq!(exit_code, Some(0));
    assert!(!live);
    let joined = output_lines.join("\n");
    for leaked in [
        "model_guidance",
        "chunk_id",
        "work_id",
        "session_id",
        "yield_time_ms",
        "original_output_tokens",
        "execution_state",
    ] {
        assert!(!joined.contains(leaked), "no model-only key reaches the body: {leaked}");
    }
}

#[test]
fn a_terminal_run_still_open_reads_running() {
    let mut fold = MuseFold::new();
    started(&mut fold, "s");
    fold.apply(MuseEvent::Notification {
        method: "item/started".to_owned(),
        params: serde_json::json!({ "item": {
            "itemId": "i-term-2", "turnId": "t-1", "kind": "toolCall",
            "status": "inProgress", "revision": 1, "tool": "terminal_run",
            "callId": "call_i-term-2",
            "args": "{\"command\": \"sleep 30\", \"wait\": \"none\"}",
        }}),
        cursor: None,
        session_id: Some("s".to_owned()),
    });
    let session = fold.sessions["s"].builder.session();
    let verb = session.turns.iter().flat_map(|turn| turn.blocks()).find_map(|block| match block {
        Block::ToolCall { id, verb, .. } if id == "i-term-2" => Some(verb.clone()),
        _ => None,
    }).expect("open terminal card");
    assert_eq!(verb, TERMINAL_RUNNING_VERB);
}

#[test]
fn apply_deltas_refuses_a_session_it_never_saw() {
    let mut fold = MuseFold::new();
    fold.ensure_session("s-1", Provider::Codex, String::new(), String::new());
    let landed = fold.apply_deltas("stranger", scripted_deltas("hello"));
    assert!(landed.is_empty(), "nothing lands for an unknown session id");
    assert!(
        fold.session("stranger").is_none(),
        "refusing must not mint a session no lane owns"
    );
    assert_eq!(
        fold.session("s-1").expect("folded").turns.len(),
        0,
        "the known session is untouched too"
    );
}

#[test]
fn interactive_exec_carriers_without_a_command_still_fold_as_shell() {
    for (key, text) in [
        ("result", "forty-two"),
        ("chunk", "a chunk of output"),
        ("text", "plain text output"),
        ("stdout", "standard out"),
        ("stderr", "standard error"),
    ] {
        let visible = serde_json::json!({ key: text, "execution_state": "completed" }).to_string();
        let (_, _, status, body) = presented("bash_input", None, &visible, true);
        assert_eq!(status, ToolStatus::Success, "carrier {key}");
        let ToolBody::Shell { output_lines, live, .. } = body else {
            panic!("carrier {key} folds as a shell body");
        };
        assert_eq!(output_lines, vec![text.to_owned()], "carrier {key}");
        assert!(!live, "carrier {key}");
    }
}

#[test]
fn a_nested_model_only_key_is_stripped_from_a_generic_body() {
    let visible = serde_json::json!({
        "estimate_minutes": 12,
        "session_id": "sess-1",
        "detail": {"model_guidance": "secret plan", "steps": ["sweep"]},
    })
    .to_string();
    let (_, _, _, body) = presented("estimate", None, &visible, true);
    let ToolBody::Mcp { result_json, .. } = body else {
        panic!("an unknown tool folds as a generic body");
    };
    assert!(result_json.contains("estimate_minutes"), "user content stays");
    assert!(result_json.contains("sweep"), "nested user content stays");
    assert!(!result_json.contains("model_guidance"), "nested model guidance goes");
    assert!(!result_json.contains("secret plan"), "its value goes too");
    assert!(!result_json.contains("session_id"), "top-level routing keys go");
}

#[test]
fn an_object_emptied_by_stripping_reads_as_no_output() {
    let visible = serde_json::json!({
        "model_guidance": "keep polling",
        "session_id": "sess-1",
        "chunk_id": "c-1",
    })
    .to_string();
    let (_, _, _, body) = presented("estimate", None, &visible, true);
    let ToolBody::Mcp { result_json, .. } = body else {
        panic!("an unknown tool folds as a generic body");
    };
    assert_eq!(result_json, "(no output)", "never a bare object braces pair");
}

#[test]
fn the_classic_command_output_envelope_is_unchanged() {
    let visible = serde_json::json!({
        "command": "ls -la",
        "description": "List workspace files",
        "exit_code": 0,
        "terminal_status": "completed",
        "output": "README.md\nnotes.txt\n",
    })
    .to_string();
    let args = Some(serde_json::json!({"command": "ls -la"}));
    let (verb, target, status, body) = presented("bash", args, &visible, true);
    assert_eq!(verb, "Ran");
    assert_eq!(target, "ls -la");
    assert_eq!(status, ToolStatus::Success);
    let ToolBody::Shell { output_lines, exit_code, live } = body else {
        panic!("the classic envelope stays a shell body");
    };
    assert_eq!(output_lines, vec!["README.md".to_owned(), "notes.txt".to_owned()]);
    assert_eq!(exit_code, Some(0));
    assert!(!live);
}

#[test]
fn interactive_exec_status_follows_liveness_then_exit_code() {
    let running = serde_json::json!({"output": "partial", "execution_state": "running"}).to_string();
    let (_, _, status, body) = presented("bash_input", None, &running, true);
    assert_eq!(status, ToolStatus::Running, "running stays live on a terminal poll");
    let ToolBody::Shell { live, .. } = body else {
        panic!("a running poll folds as a shell body");
    };
    assert!(live, "the live pill stays on while running");

    let done = serde_json::json!({"output": "done", "execution_state": "completed", "exit_code": 0})
        .to_string();
    let (_, _, status, _) = presented("bash_input", None, &done, true);
    assert_eq!(status, ToolStatus::Success);

    let exited = serde_json::json!({"output": "done", "status": "exited"}).to_string();
    let (_, _, status, _) = presented("bash_input", None, &exited, true);
    assert_eq!(status, ToolStatus::Success);

    let failed = serde_json::json!({"output": "boom", "execution_state": "failed", "exit_code": 1})
        .to_string();
    let (_, _, status, body) = presented("bash_input", None, &failed, true);
    assert_eq!(status, ToolStatus::Error);
    let ToolBody::Shell { live, .. } = body else {
        panic!("a failed poll folds as a shell body");
    };
    assert!(!live);

    let open = serde_json::json!({"output": "partial"}).to_string();
    let (_, _, status, _) = presented("bash_input", None, &open, false);
    assert_eq!(status, ToolStatus::Running, "a non-terminal item is live");
}

#[test]
fn input_tools_name_a_human_verb_and_the_input() {
    let (verb, target, _, _) = presented(
        "write_stdin",
        Some(serde_json::json!({"input": "hello into stdin"})),
        "hello into stdin",
        true,
    );
    assert_eq!(verb, "Sent input");
    assert_eq!(target, "hello into stdin");

    let (verb, target, _, _) = presented(
        "exec_command",
        Some(serde_json::json!({"command": "make test"})),
        "ok",
        true,
    );
    assert_eq!(verb, "Ran");
    assert_eq!(target, "make test");

    let long = "x".repeat(200);
    let (verb, target, _, _) = presented(
        "tail_input",
        Some(serde_json::json!({"input": long})),
        "ok",
        true,
    );
    assert_eq!(verb, "Sent input");
    assert_eq!(target, "x".repeat(80), "the title keeps the first 80 chars");
}

fn user_item_event(
    fold: &mut MuseFold,
    method: &str,
    item_id: &str,
    revision: u32,
    command_id: &str,
    text: Option<&str>,
    display_text: Option<&str>,
) -> Vec<Delta> {
    let mut item = serde_json::json!({
        "itemId": item_id,
        "turnId": "t-1",
        "kind": "userMessage",
        "status": "completed",
        "revision": revision,
        "commandId": command_id,
    });
    if let Some(text) = text {
        item["text"] = Value::String(text.to_owned());
    }
    if let Some(display) = display_text {
        item["displayText"] = Value::String(display.to_owned());
    }
    fold.apply(MuseEvent::Notification {
        method: method.to_owned(),
        params: serde_json::json!({ "item": item }),
        cursor: None,
        session_id: Some("s".to_owned()),
    })
}

fn user_turn_text(fold: &MuseFold, item_id: &str) -> String {
    let session = fold.session("s").expect("session exists");
    let mut found = None;
    for turn in &session.turns {
        if let Turn::User { id, text, .. } = turn {
            if id == item_id {
                assert!(found.is_none(), "exactly one user turn for {item_id}");
                found = Some(text.clone());
            }
        }
    }
    found.expect("the user turn exists")
}

#[test]
fn a_late_display_text_replaces_the_user_turn_in_place() {
    let mut fold = MuseFold::new();
    started(&mut fold, "s");
    user_item_event(&mut fold, "item/completed", "m-1", 1, "c-1", Some("EVIDENCE"), None);
    assert_eq!(user_turn_text(&fold, "m-1"), "EVIDENCE");
    user_item_event(&mut fold, "item/completed", "m-2", 1, "c-2", Some("second"), None);
    let deltas =
        user_item_event(&mut fold, "item/updated", "m-1", 2, "c-1", Some("EVIDENCE"), Some("VISIBLE"));
    assert!(
        deltas.iter().any(|delta| matches!(delta, Delta::TurnReplaced { .. })),
        "the correction is a TurnReplaced"
    );
    assert_eq!(user_turn_text(&fold, "m-1"), "VISIBLE");
    let ids: Vec<String> =
        fold.session("s").expect("session").turns.iter().map(|turn| turn.id().to_owned()).collect();
    assert_eq!(ids, vec!["m-1".to_owned(), "m-2".to_owned()], "the turn stays where it was");
    fold.apply(MuseEvent::Notification {
        method: "turn/retracted".to_owned(),
        params: serde_json::json!({ "turnId": "t-1", "commandId": "c-1" }),
        cursor: None,
        session_id: Some("s".to_owned()),
    });
    assert_eq!(fold.take_restored_prompt("s").as_deref(), Some("VISIBLE"));
}

#[test]
fn a_backfilled_user_message_renders_its_display_text() {
    let mut fold = MuseFold::new();
    started(&mut fold, "s");
    let deltas =
        user_item_event(&mut fold, "item/completed", "m-9", 1, "c-9", Some("EVIDENCE"), Some("VISIBLE"));
    assert_eq!(user_turn_text(&fold, "m-9"), "VISIBLE");
    assert!(
        deltas.iter().all(|delta| !matches!(delta, Delta::TurnReplaced { .. })),
        "a first sighting starts the turn"
    );
}

#[test]
fn a_user_revision_without_new_text_emits_no_replacement() {
    let mut fold = MuseFold::new();
    started(&mut fold, "s");
    user_item_event(&mut fold, "item/completed", "m-1", 1, "c-1", Some("EVIDENCE"), None);
    let deltas = user_item_event(&mut fold, "item/updated", "m-1", 2, "c-1", Some("EVIDENCE"), None);
    assert!(deltas.is_empty(), "a same-text revision only re-stamps");
    let deltas =
        user_item_event(&mut fold, "item/updated", "m-1", 3, "c-1", Some("EVIDENCE"), Some("EVIDENCE"));
    assert!(deltas.is_empty(), "an identical display text is also a no-op");
    assert_eq!(user_turn_text(&fold, "m-1"), "EVIDENCE");
}

fn approval_cursor() -> Value {
    serde_json::json!({
        "first": {"id": "e1", "sequence": 1},
        "last": {"id": "e1", "sequence": 1},
        "stream": {"id": "run", "kind": "run"},
    })
}

fn notify(fold: &mut MuseFold, method: &str, params: Value) -> Vec<Delta> {
    fold.apply(MuseEvent::Notification {
        method: method.to_owned(),
        params,
        cursor: None,
        session_id: Some("s".to_owned()),
    })
}

/// One user-approved shell approval, resolved by the person: the card
/// reads `Approving` afterwards.
fn approve_shell(fold: &mut MuseFold) -> Vec<Delta> {
    let mut deltas = notify(
        fold,
        "approval/requested",
        serde_json::json!({
            "approvalId": "ap-1",
            "availableChoices": [],
            "currentRequirementId": {"approvalId": "ap-1", "sourceIndex": 0},
            "itemId": "i-gated",
            "judgeEscalated": false,
            "protectedWrite": false,
            "rawArgs": "{}",
            "sessionId": "s",
            "sourceRange": approval_cursor(),
            "subject": {"kind": "shell", "command": "ls /tmp"},
            "taskId": "task-1",
            "toolCallId": "shell_c-1",
            "toolName": "shell",
            "turnId": "t-1",
            "viewCursor": "c1",
        }),
    );
    deltas.extend(notify(
        fold,
        "approval/resolved",
        serde_json::json!({
            "approvalId": "ap-1",
            "decision": "approved",
            "itemId": "i-gated",
            "policyResult": "allow",
            "resolvedBy": "user",
            "sessionId": "s",
            "sourceRange": approval_cursor(),
            "stageEvidence": [],
            "turnId": "t-1",
            "viewCursor": "c2",
        }),
    ));
    deltas
}

/// An MCP call is the card every provider draws, a terminal run a
/// terminal row, and a refusal no failure.
#[test]
fn an_mcp_call_is_drawn_by_its_tool_and_arguments() {
    let drawn = |tool: &str, args: Value, status: &str, visible: &str| {
        let deltas = notify(
            &mut MuseFold::new(),
            "item/completed",
            serde_json::json!({"item": {"itemId": "i-1", "turnId": "t-1", "kind": "toolCall", "status": status, "revision": 1,
                "tool": tool, "args": args.to_string(), "visibleOutput": visible}}),
        );
        deltas.into_iter().find_map(|delta| match delta {
            Delta::BlockAdded { block: Block::ToolCall { kind, verb, target, status, body, .. }, .. } => Some((kind, verb, target, status, body)),
            _ => None,
        }).expect("a card")
    };
    let (kind, _, target, status, body) = drawn("mcp__baaz__tool_search", serde_json::json!({"query": "notes"}), "failed", "tool denied: approval aborted");
    assert_eq!(kind, ToolKind::Mcp { server: "baaz".into(), tool: "tool_search".into() });
    assert_eq!((target.as_str(), status), ("baaz \u{b7} tool_search", ToolStatus::Cancelled));
    assert!(matches!(body, ToolBody::Mcp { params, .. } if params == [("query".to_owned(), "notes".to_owned())]));
    // What a worker reports, and what a tool run by name was given, stay whole.
    let (.., body) = drawn("mcp__baaz__report", serde_json::json!({"result": "Start at $99.\n\nThen ask ten agencies."}), "completed", "{}");
    assert!(matches!(body, ToolBody::Mcp { params, .. } if params == [("result".to_owned(), "Start at $99.\n\nThen ask ten agencies.".to_owned())]));
    let (kind, verb, target, ..) = drawn("mcp__baaz__terminal_run", serde_json::json!({"command": "ls"}), "completed", "{\"output\":\"a\",\"exit_code\":0}");
    assert_eq!((kind, verb.as_str(), target.as_str()), (ToolKind::Shell, TERMINAL_RAN_VERB, "ls"));
    let refused = "tool failed: baaz: MCP `tools/call` failed with code -32603: tool failed: could not open http://localhost:1/: refused";
    assert_eq!(mcp_said(refused), "could not open http://localhost:1/: refused");
    assert_eq!(mcp_said("plain words"), "plain words");
    assert_eq!(cancellation_text("cancelled after tool result reconciliation"), provider::facts::STOPPED_TEXT);
}

fn result_card(fold: &mut MuseFold, method: &str, fields: Value) -> aui_protocol::ToolCall {
    let mut item = serde_json::json!({
        "itemId": "i-1", "turnId": "t-1", "kind": "toolCall", "revision": 1,
    });
    item.as_object_mut().unwrap().extend(fields.as_object().unwrap().clone());
    notify(fold, method, serde_json::json!({"item": item}))
        .into_iter()
        .find_map(|delta| match delta {
            Delta::BlockAdded { block, .. } | Delta::BlockUpdated { block, .. } => block.as_tool_call(),
            _ => None,
        })
        .expect("a tool card")
}

#[test]
fn tool_result_keeps_network_failure_when_input_mentions_denial() {
    let call = result_card(&mut MuseFold::new(), "item/completed", serde_json::json!({
        "tool": "mcp__example__search", "status": "failed",
        "args": r#"{"query":"the person said no to this: notes"}"#,
        "visibleOutput": "network unavailable",
    }));
    assert_eq!(call.status, ToolStatus::Error);
    assert!(matches!(call.body, ToolBody::Mcp { result_json, .. } if result_json == "network unavailable"));
}

#[test]
fn tool_result_keeps_an_interrupted_terminal_run() {
    let mut fold = MuseFold::new();
    let completed = result_card(&mut fold, "item/completed", serde_json::json!({
        "tool": "mcp__baaz__terminal_run", "status": "cancelled",
        "visibleOutput": r#"{"output":"started","exit_code":130}"#,
    }));
    assert_eq!((completed.status, completed.verb.as_str()), (ToolStatus::Error, TERMINAL_RAN_VERB));
    assert_eq!(completed.body, ToolBody::Shell { output_lines: vec!["started".into()], exit_code: Some(130), live: false });

}

#[test]
fn tool_result_keeps_a_late_update_to_an_interrupted_terminal_run() {
    let mut fold = MuseFold::new();
    notify(&mut fold, "turn/started", serde_json::json!({"sessionId": "s", "turnId": "t-1"}));
    result_card(&mut fold, "item/started", serde_json::json!({
        "tool": "mcp__baaz__terminal_run", "status": "inProgress", "visibleOutput": "started",
    }));
    notify(&mut fold, "turn/completed", serde_json::json!({"sessionId": "s", "turnId": "t-1", "terminal": "interrupted"}));
    assert_eq!(shell_face(&fold).0, ToolStatus::Error);
    let late = result_card(&mut fold, "item/updated", serde_json::json!({
        "tool": "mcp__baaz__terminal_run", "status": "inProgress", "revision": 2,
        "visibleOutput": "started before interruption",
    }));
    assert_eq!((late.status, late.verb.as_str()), (ToolStatus::Error, TERMINAL_RAN_VERB));
    assert_eq!(late.body, ToolBody::Shell { output_lines: vec!["started before interruption".into()], exit_code: None, live: false });
}

#[test]
fn tool_result_uses_terminal_failure_reason() {
    let refused = result_card(&mut MuseFold::new(), "item/completed", serde_json::json!({
        "tool": "mcp__baaz__terminal_run", "status": "failed",
        "failureReason": "the person said no to this: command refused",
    }));
    assert_eq!((refused.status, refused.verb.as_str(), refused.body), (ToolStatus::Cancelled, "Denied", ToolBody::None));
    let failed = result_card(&mut MuseFold::new(), "item/completed", serde_json::json!({
        "tool": "mcp__baaz__terminal_run", "status": "failed",
        "failureReason": "tab closed",
    }));
    assert_eq!(failed.status, ToolStatus::Error);
    assert_eq!(failed.body, ToolBody::Shell { output_lines: vec!["tab closed".into()], exit_code: None, live: false });
}

#[test]
fn tool_result_recognizes_muse_terminal_policy_denials() {
    let call = result_card(&mut MuseFold::new(), "item/completed", serde_json::json!({
        "tool": "mcp__baaz__terminal_run", "status": "rejected",
        "visibleOutput": "tool denied: approval aborted",
    }));
    assert_eq!((call.status, call.verb.as_str()), (ToolStatus::Cancelled, "Denied"));
}

/// An MCP tool's request names nothing in its subject; the card
/// showed an empty box.
#[test]
fn an_mcp_tools_card_shows_what_it_would_do() {
    let shown = |tool: &str, args: Value| {
        let mut fold = MuseFold::new();
        let deltas = notify(
            &mut fold,
            "approval/requested",
            serde_json::json!({
                "approvalId": "ap-1", "availableChoices": [], "currentRequirementId": {"approvalId": "ap-1", "sourceIndex": 0},
                "itemId": "i-1", "judgeEscalated": true, "protectedWrite": false, "rawArgs": args.to_string(), "sessionId": "s",
                "sourceRange": approval_cursor(), "subject": {"kind": "toolAction"}, "taskId": "task-1", "toolCallId": "c-1",
                "toolName": tool, "turnId": "t-1", "viewCursor": "c1",
            }),
        );
        deltas.into_iter().find_map(|delta| match delta {
            Delta::BlockAdded { block: Block::Approval { command, body_kind, .. }, .. } => Some((command, body_kind)),
            _ => None,
        })
    };
    assert_eq!(
        shown("mcp__baaz__terminal_run", serde_json::json!({"command": "git push origin HEAD", "wait": "exit"})),
        Some(("git push origin HEAD".into(), ApprovalBodyKind::Command))
    );
    assert_eq!(
        shown("mcp__baaz__tool_search", serde_json::json!({"query": "notes"})),
        Some(("baaz \u{b7} tool_search\nquery: notes".into(), ApprovalBodyKind::Other))
    );
}

/// A file ask says what it would change, not only where.
#[test]
fn a_file_ask_carries_its_change() {
    let changes = |tool: &str, args: Value| {
        let request = msp::ApprovalRequestParams::deserialize(serde_json::json!({
            "approvalId": "ap-1", "availableChoices": [], "currentRequirementId": {"approvalId": "ap-1", "sourceIndex": 0},
            "itemId": "i-1", "judgeEscalated": false, "protectedWrite": false, "rawArgs": args.to_string(), "sessionId": "s",
            "sourceRange": approval_cursor(), "subject": {"kind": "fileAccess", "path": "a.py"}, "taskId": "task-1", "toolCallId": "c-1",
            "toolName": tool, "turnId": "t-1", "viewCursor": "c1",
        }))
        .expect("a request");
        pending_changes(&request).iter().map(|diff| (diff.path.clone(), diff.added, diff.removed)).collect::<Vec<_>>()
    };
    assert_eq!(changes("edit_file", serde_json::json!({"path": "a.py", "find": "x\ny", "replace": "x\nz\nw"})), [("a.py".to_owned(), 2, 1)]);
    assert_eq!(changes("write_file", serde_json::json!({"content": "one\ntwo"})), [("a.py".to_owned(), 2, 0)]);
    assert!(changes("bash", serde_json::json!({"command": "ls"})).is_empty());
}

/// docs/90 11.8: a turn a quit cut off says so once, whichever of
/// its two ends arrives first; a failure with words keeps its card; and
/// a draft's mode draws no row before the first message.
#[test]
fn a_quit_is_one_row_and_a_draft_draws_no_mode_row() {
    let failed = |message: &str| serde_json::json!({"sessionId": "s", "turnId": "t-1", "terminal": "failed", "error": {"kind": "modelError", "message": message}});
    let orphaned = serde_json::json!({"sessionId": "s", "turnId": "t-1", "terminal": "cancelled", "reason": "resume_reconcile:orphaned_by_process_loss"});
    let blocks = |ends: &[Value]| {
        let mut fold = MuseFold::new();
        notify(&mut fold, "session/approvalModeChanged", serde_json::json!({"sessionId": "s", "mode": "promptUnmatched"}));
        assert!(fold.session("s").is_none_or(|session| session.turns.is_empty()), "no mode row in a draft");
        notify(&mut fold, "turn/started", serde_json::json!({"sessionId": "s", "turnId": "t-1"}));
        for end in ends {
            notify(&mut fold, "turn/completed", end.clone());
        }
        notify(&mut fold, "session/approvalModeChanged", serde_json::json!({"sessionId": "s", "mode": "allowAll"}));
        let session = fold.session("s").expect("a session");
        assert!(session.turns.iter().any(|turn| matches!(turn.blocks().first(), Some(Block::Marker { text, .. }) if text.starts_with("Approval mode"))), "a change after it does");
        session.turn("t-1").expect("the turn").blocks().iter().map(|block| match block {
            Block::Error { .. } => "error",
            Block::Marker { .. } => "row",
            _ => "other",
        }).collect::<Vec<_>>()
    };
    assert_eq!(blocks(&[failed(""), orphaned.clone()]), ["row"]);
    assert_eq!(blocks(&[orphaned.clone(), failed("")]), ["row"]);
    assert_eq!(blocks(&[orphaned.clone(), orphaned.clone()]), ["row"], "said once (F-367)");
    assert_eq!(blocks(&[failed("overloaded"), orphaned]), ["error", "row"]);
    assert_eq!(blocks(&[failed("")]), ["error"]);
}

/// A child that dies mid-turn (the seam's `ConnectionLost` contract): the fold names the turns still running, and an approval
/// still waiting settles cancelled once — never left `Pending` for a
/// decision nobody can take.
#[test]
fn a_lost_child_leaves_its_running_turns_named_and_its_approvals_cancelled() {
    let mut fold = MuseFold::new();
    notify(&mut fold, "turn/started", serde_json::json!({ "sessionId": "s", "turnId": "t-1" }));
    assert_eq!(fold.running_turns("s"), vec!["t-1".to_owned()]);
    notify(
        &mut fold,
        "approval/requested",
        serde_json::json!({
            "approvalId": "ap-1",
            "availableChoices": [],
            "currentRequirementId": {"approvalId": "ap-1", "sourceIndex": 0},
            "itemId": "i-gated",
            "judgeEscalated": false,
            "protectedWrite": false,
            "rawArgs": "{}",
            "sessionId": "s",
            "sourceRange": approval_cursor(),
            "subject": {"kind": "shell", "command": "ls /tmp"},
            "taskId": "task-1",
            "toolCallId": "shell_c-1",
            "toolName": "shell",
            "turnId": "t-1",
            "viewCursor": "c1",
        }),
    );
    let cancelled = fold.cancel_pending_approvals("s");
    assert!(
        cancelled.iter().any(|delta| matches!(
            delta,
            Delta::BlockUpdated { block: Block::Approval { state: ApprovalState::Cancelled { .. }, .. }, .. }
        )),
        "the waiting card settles cancelled: {cancelled:#?}"
    );
    assert!(fold.cancel_pending_approvals("s").is_empty(), "and only once");
    notify(
        &mut fold,
        "turn/completed",
        serde_json::json!({ "sessionId": "s", "turnId": "t-1", "terminal": "interrupted" }),
    );
    assert!(fold.running_turns("s").is_empty(), "a completed turn no longer runs");
    assert!(fold.running_turns("never-seen").is_empty());
}

fn item_event(kind: &str, id: &str, extra: Value, sequence: u64) -> Value {
    let mut item = serde_json::json!({ "itemId": id, "turnId": "t-1", "kind": kind, "status": "inProgress", "revision": 1 });
    for (key, value) in extra.as_object().expect("an object") {
        item[key] = value.clone();
    }
    let at = serde_json::json!({ "id": format!("rec-{sequence}"), "sequence": sequence });
    serde_json::json!({
        "sessionId": "s", "item": item,
        "sourceRange": { "stream": { "kind": "session", "id": "s" }, "first": at, "last": at },
    })
}

fn turn_blocks(fold: &MuseFold) -> Vec<Block> {
    fold.session("s").and_then(|session| session.turn("t-1")).map(|turn| turn.blocks().to_vec()).unwrap_or_default()
}

/// The `(status, verb, live)` of the one shell call in the turn.
fn shell_face(fold: &MuseFold) -> (ToolStatus, String, bool) {
    turn_blocks(fold)
        .iter()
        .find_map(|block| match block {
            Block::ToolCall { status, verb, body: ToolBody::Shell { live, .. }, .. } => Some((*status, verb.clone(), *live)),
            _ => None,
        })
        .expect("a shell card")
}

/// docs/90 11.4: Muse keeps a finished command's process listed
/// as running. Its card is done the moment the result says so, or once
/// the agent speaks again — and no later `inProgress` revision brings
/// the spinner back.
#[test]
fn a_command_whose_result_came_back_reads_finished() {
    let ran = (ToolStatus::Success, "Ran".to_owned(), false);
    let args = r#"{"command":"ls -la"}"#;
    // The result says the process was left running.
    let left = serde_json::json!({ "command": "ls -la", "execution_state": "background_running", "session_id": 1, "output": "brief.md\n" }).to_string();
    let mut fold = MuseFold::new();
    notify(&mut fold, "turn/started", serde_json::json!({ "sessionId": "s", "turnId": "t-1" }));
    notify(&mut fold, "item/started", item_event("toolCall", "i-1", serde_json::json!({ "tool": "bash", "args": args }), 3));
    assert_eq!(shell_face(&fold).0, ToolStatus::Running, "still running before its result");
    notify(&mut fold, "item/updated", item_event("toolCall", "i-1", serde_json::json!({ "tool": "bash", "args": args, "revision": 2, "visibleOutput": left }), 3));
    assert_eq!(shell_face(&fold), ran);
    // A plain output says nothing about it: the agent's next words do.
    let mut fold = MuseFold::new();
    notify(&mut fold, "turn/started", serde_json::json!({ "sessionId": "s", "turnId": "t-1" }));
    let output = |revision: u32| serde_json::json!({ "tool": "bash", "args": args, "revision": revision, "visibleOutput": "brief.md\n", "durationMs": 18_100 });
    notify(&mut fold, "item/started", item_event("toolCall", "i-1", output(1), 3));
    assert_eq!(shell_face(&fold).0, ToolStatus::Running);
    notify(&mut fold, "item/started", item_event("reasoning", "i-2", serde_json::json!({ "text": "Next step" }), 5));
    assert_eq!(shell_face(&fold), ran);
    notify(&mut fold, "item/updated", item_event("toolCall", "i-1", output(2), 3));
    assert_eq!(shell_face(&fold), ran, "a later open revision brings nothing back");
    // A thinking trace older than the call says nothing about it.
    let mut fold = MuseFold::new();
    notify(&mut fold, "turn/started", serde_json::json!({ "sessionId": "s", "turnId": "t-1" }));
    notify(&mut fold, "item/started", item_event("toolCall", "i-1", output(1), 3));
    notify(&mut fold, "item/completed", item_event("reasoning", "i-0", serde_json::json!({ "text": "Before", "status": "completed" }), 2));
    assert_eq!(shell_face(&fold).0, ToolStatus::Running, "the call below an earlier trace still runs");
    notify(&mut fold, "turn/completed", serde_json::json!({ "sessionId": "s", "turnId": "t-1", "terminal": "completed" }));
    assert_eq!(shell_face(&fold), ran, "the turn's end settles the body too");
}

/// docs/90 11.9 (addendum): an allowed card whose command's answer
/// the agent is already talking about never keeps "Allowed, running…".
#[test]
fn an_approving_card_settles_when_the_agent_speaks_again() {
    let mut fold = MuseFold::new();
    notify(&mut fold, "turn/started", serde_json::json!({ "sessionId": "s", "turnId": "t-1" }));
    approve_shell(&mut fold);
    let state = |fold: &MuseFold| {
        turn_blocks(fold).into_iter().find_map(|block| match block {
            Block::Approval { state, .. } => Some(state),
            _ => None,
        })
    };
    assert_eq!(state(&fold), Some(ApprovalState::Approving));
    notify(&mut fold, "item/started", serde_json::json!({ "sessionId": "s", "item": { "itemId": "i-9", "turnId": "t-1", "kind": "agentMessage", "status": "inProgress", "revision": 1, "text": "Node 22" } }));
    assert!(matches!(state(&fold), Some(ApprovalState::AllowedOnce { .. })), "{:?}", state(&fold));
}

/// docs/90 11.9: a reply stopped while it only ever streamed has
/// no log order; the row the turn ends on still goes under it, and reads
/// "Stopped" in Muse's live wording too. Its open question settles.
#[test]
fn a_stopped_streaming_reply_ends_on_the_stopped_row_and_settles_its_question() {
    let mut fold = MuseFold::new();
    notify(&mut fold, "turn/started", serde_json::json!({ "sessionId": "s", "turnId": "t-1" }));
    notify(&mut fold, "item/started", serde_json::json!({ "sessionId": "s", "item": { "itemId": "i-1", "turnId": "t-1", "kind": "agentMessage", "status": "inProgress", "revision": 1, "text": "The press" } }));
    notify(
        &mut fold,
        "userInput/requested",
        serde_json::json!({
            "sessionId": "s", "turnId": "t-1", "itemId": "i-2", "userInputId": "q-1", "toolCallId": "c-1", "toolName": "request_user_input", "viewCursor": "c1",
            "questions": [{ "id": "a", "header": "File", "question": "Keep it?", "selection": { "mode": "single" }, "options": [{ "label": "Keep", "description": "" }] }],
            "sourceRange": approval_cursor(),
        }),
    );
    let ended = serde_json::json!({ "id": "rec-471", "sequence": 471 });
    notify(
        &mut fold,
        "turn/completed",
        serde_json::json!({
            "sessionId": "s", "turnId": "t-1", "terminal": "cancelled", "reason": "cancelled during model step", "durationMs": 34116,
            "sourceRange": { "stream": { "kind": "session", "id": "s" }, "first": ended, "last": ended },
        }),
    );
    let blocks = turn_blocks(&fold);
    assert!(blocks.iter().any(|block| matches!(block, Block::Text { .. })), "what streamed stays: {blocks:#?}");
    assert!(
        matches!(blocks.last(), Some(Block::Marker { kind: MarkerKind::TurnCancelled, text }) if text == provider::facts::STOPPED_TEXT),
        "{blocks:#?}"
    );
    let answer = blocks.iter().find_map(|block| match block {
        Block::Question { answer, .. } => Some(answer.clone()),
        _ => None,
    });
    assert_eq!(answer.expect("its question card").and_then(|answer| answer.other).as_deref(), Some(provider::facts::QUESTION_STOPPED_TEXT));
}

fn gated_tool_item(status: &str, revision: u32) -> Value {
    serde_json::json!({
        "item": {
            "itemId": "i-1",
            "turnId": "t-1",
            "kind": "toolCall",
            "status": status,
            "revision": revision,
            "tool": "shell",
            "approvalId": "ap-1",
        }
    })
}

fn approval_states(deltas: &[Delta]) -> Vec<ApprovalState> {
    deltas
        .iter()
        .filter_map(|delta| match delta {
            Delta::BlockUpdated { block: Block::Approval { state, .. }, .. } => {
                Some(state.clone())
            }
            _ => None,
        })
        .collect()
}

/// B5: an approved card settles when its own tool completes, mid-turn
/// — not at `turn/completed`. The completion carries the gated tool's
/// `approvalId`, which joins it straight to its card.
#[test]
fn an_approved_card_settles_on_its_tool_completion_mid_turn() {
    let mut fold = MuseFold::new();
    started(&mut fold, "s");
    let deltas = approve_shell(&mut fold);
    assert!(
        approval_states(&deltas).contains(&ApprovalState::Approving),
        "the person's allow reads Approving"
    );
    // The tool starts, then completes, all before the turn ends.
    let running = notify(&mut fold, "item/started", gated_tool_item("inProgress", 1));
    assert!(
        approval_states(&running).iter().any(|state| matches!(
            state,
            ApprovalState::AllowedOnce { exit_code: 0, .. }
        )),
        "the start already leaves Approving: {running:?}"
    );
    let done = notify(&mut fold, "item/completed", gated_tool_item("completed", 2));
    // Settled at the start already; the completion re-emits only on a
    // change (a failure), so the latest card state across both reads
    // allowed, mid-turn.
    let latest = approval_states(&running).into_iter().chain(approval_states(&done)).last();
    assert!(
        matches!(latest, Some(ApprovalState::AllowedOnce { exit_code: 0, .. })),
        "the card reads allowed mid-turn: {latest:?}"
    );
    assert!(
        !approval_states(&done).contains(&ApprovalState::Approving),
        "nothing still Approving after the tool finished"
    );
}

/// B5: an approved command that fails shows failed — the terminal
/// revision records a nonzero exit on the card, and a failed turn end
/// never leaves it `Approving` either.
#[test]
fn an_approved_then_failed_command_ends_failed() {
    let mut fold = MuseFold::new();
    started(&mut fold, "s");
    approve_shell(&mut fold);
    let done = notify(&mut fold, "item/completed", gated_tool_item("failed", 1));
    assert!(
        approval_states(&done).iter().any(|state| matches!(
            state,
            ApprovalState::AllowedOnce { exit_code: 1, .. }
        )),
        "the failed completion marks the card failed: {done:?}"
    );
    // The turn then fails too: the card stays failed, never Approving.
    let finished = notify(
        &mut fold,
        "turn/completed",
        serde_json::json!({"turnId": "t-1", "terminal": "failed"}),
    );
    let states = approval_states(&finished);
    assert!(
        !states.contains(&ApprovalState::Approving),
        "a failed turn end settles nothing back to Approving: {states:?}"
    );
    let session = fold.session("s").expect("session");
    let failed = session.turns.iter().flat_map(|turn| turn.blocks()).any(|block| {
        matches!(
            block,
            Block::Approval { state: ApprovalState::AllowedOnce { exit_code: 1, .. }, .. }
        )
    });
    assert!(failed, "the card ends failed-marked");
}

/// B5fix2 + S4: a cancelled tool settles its approval cancelled ("Not
/// run — turn stopped") — stopped, never failed, and never "Denied":
/// the person approved it — and a cancelled turn end does the same for
/// a card still approving.
#[test]
fn a_cancelled_tool_settles_its_approval_cancelled_not_failed_or_denied() {
    let stopped = ApprovalState::Cancelled { reason: Some(TURN_STOPPED.to_owned()) };
    let mut fold = MuseFold::new();
    started(&mut fold, "s");
    approve_shell(&mut fold);
    let done = notify(&mut fold, "item/completed", gated_tool_item("cancelled", 1));
    assert!(
        approval_states(&done).contains(&stopped),
        "the cancelled completion settles the card not-run, never fails or denies it: {done:?}"
    );
    assert!(
        !approval_states(&done).iter().any(|state| matches!(
            state,
            ApprovalState::AllowedOnce { exit_code: 1, .. }
        )),
        "no failed mark on a cancelled tool: {done:?}"
    );
    // A cancelled turn end settles a still-approving card the same way.
    let mut fold = MuseFold::new();
    started(&mut fold, "s");
    approve_shell(&mut fold);
    let finished = notify(
        &mut fold,
        "turn/completed",
        serde_json::json!({"turnId": "t-1", "terminal": "cancelled"}),
    );
    assert!(
        approval_states(&finished).contains(&stopped),
        "the cancelled turn end settles the card not-run: {finished:?}"
    );
}

/// Output proves an allowed command ran; stopping the turn
/// after it never reads "Not run".
#[test]
fn an_allowed_command_that_printed_is_never_not_run() {
    let mut fold = MuseFold::new();
    started(&mut fold, "s");
    approve_shell(&mut fold);
    let printed = notify(&mut fold, "item/delta", serde_json::json!({"itemId": "i-gated", "field": "output", "delta": "Thu Dec 3\n"}));
    assert!(matches!(approval_states(&printed).last(), Some(ApprovalState::AllowedOnce { exit_code: 0, .. })), "{printed:?}");
    let stopped = notify(&mut fold, "turn/completed", serde_json::json!({"turnId": "t-1", "terminal": "cancelled"}));
    assert!(!approval_states(&stopped).iter().any(|state| matches!(state, ApprovalState::Cancelled { .. })), "{stopped:?}");
}

/// B5: the turn-end fallback covers an approval whose tool never
/// reported: a failed turn marks it failed, a completed turn allows it.
#[test]
fn a_failed_turn_end_marks_a_still_approving_card_failed() {
    let mut fold = MuseFold::new();
    started(&mut fold, "s");
    approve_shell(&mut fold);
    let finished = notify(
        &mut fold,
        "turn/completed",
        serde_json::json!({"turnId": "t-1", "terminal": "failed"}),
    );
    assert!(
        approval_states(&finished).iter().any(|state| matches!(
            state,
            ApprovalState::AllowedOnce { exit_code: 1, .. }
        )),
        "the failed turn end marks the card failed: {finished:?}"
    );
}

/// A-050: a Muse turn's fold row read just "Worked": its terminal carries
/// no `durationMs`, so the meta said 0 and the row had no time. The turn
/// is timed by its items' wire clock instead — the first sighting of any
/// of its items to the last revision of any — as a reasoning trace is.
#[test]
fn a_turn_with_no_duration_on_the_wire_is_timed_by_its_items() {
    let mut fold = MuseFold::new();
    started(&mut fold, "s");
    notify(&mut fold, "turn/started", serde_json::json!({ "sessionId": "s", "turnId": "t-1" }));
    for (method, item, status, revision, at) in [
        ("item/started", "r-1", "inProgress", 1, "2026-09-09T07:23:19.000000Z"),
        ("item/completed", "r-1", "completed", 2, "2026-09-09T07:23:21.000000Z"),
        ("item/completed", "a-1", "completed", 1, "2026-09-09T07:23:49.000000Z"),
    ] {
        let kind = if item == "r-1" { "reasoning" } else { "agentMessage" };
        let params = serde_json::json!({ "item": { "itemId": item, "turnId": "t-1", "kind": kind, "status": status, "revision": revision, "text": "words", "recordedAt": at } });
        notify(&mut fold, method, params);
    }
    notify(&mut fold, "turn/completed", serde_json::json!({ "sessionId": "s", "turnId": "t-1", "terminal": "completed" }));
    let session = fold.sessions["s"].builder.session();
    let meta = session.turns.iter().find_map(|turn| match turn {
        Turn::Assistant { id, meta, .. } if id == "t-1" => Some(meta.clone()),
        _ => None,
    });
    assert_eq!(meta.map(|meta| meta.duration_ms), Some(30_000), "first sighting 07:23:19 to last revision 07:23:49");
}
