/// D5 B5: Claude Code's typed `authentication_failed` (the SDK's
/// `SDKAssistantMessage.error`) settles the turn with the sign-in hint;
/// the same words in a reply's text never do.
#[test]
fn a_typed_authentication_failure_settles_the_turn_signed_out() {
    let mut fold = ClaudeFold::new();
    let mut events = Vec::new();
    let line = r#"{"type":"assistant","session_id":"s1","uuid":"u1","error":"authentication_failed","message":{"id":"msg_1","role":"assistant","content":[{"type":"text","text":"Invalid API key · Please run /login"}]}}"#;
    step_line(&mut fold, line, &mut |event| events.push(event));
    assert!(events.iter().any(|event| matches!(event,
        ProviderEvent::TurnSettled { session_id, turn_id, outcome: provider::facts::TurnOutcome::Failed { signed_out: true, .. } }
            if session_id == "s1" && turn_id == "msg_1")), "{events:?}");
    let mut quiet = Vec::new();
    let words = r#"{"type":"assistant","session_id":"s1","uuid":"u2","message":{"id":"msg_2","role":"assistant","content":[{"type":"text","text":"authentication_failed is a string"}]}}"#;
    step_line(&mut fold, words, &mut |event| quiet.push(event));
    assert!(!quiet.iter().any(|event| matches!(event, ProviderEvent::TurnSettled { .. })), "text is not a signal");
}

use super::*;
use aui_protocol::DiffKind;
use crate::frame::decode_line;

/// docs/90 7.1: every "Stopped" row in the fold's transcript, and
/// every user bubble's text.
fn stopped_rows_and_bubbles(fold: &ClaudeFold) -> (Vec<String>, Vec<String>) {
    let turns = &fold.builder.session().turns;
    let rows = turns
        .iter()
        .flat_map(|turn| turn.blocks().to_vec())
        .filter_map(|block| match block {
            Block::Marker { kind: MarkerKind::TurnCancelled, text } => Some(text),
            _ => None,
        })
        .collect();
    let bubbles = turns
        .iter()
        .filter_map(|turn| match turn {
            Turn::User { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect();
    (rows, bubbles)
}

#[test]
fn a_result_field_in_tool_input_does_not_consume_stop() {
    let mut fold = ClaudeFold::new();
    let mut events = Vec::new();
    let assistant = r#"{"type":"assistant","session_id":"s","message":{"id":"m","content":[{"type":"text","text":"Working"}]}}"#;
    step_line(&mut fold, assistant, &mut |event| events.push(event));
    fold.note_stopping();
    let tool = r#"{"type":"assistant","session_id":"s","message":{"id":"m","content":[{"type":"tool_use","id":"tool","name":"report","input":{"result":"pending"}}]}}"#;
    step_line(&mut fold, tool, &mut |event| events.push(event));
    assert!(!events.iter().any(|event| matches!(event, ProviderEvent::TurnSettled { .. })));
    let result = r#"{"type":"result","session_id":"s","is_error":true,"result":"interrupted"}"#;
    step_line(&mut fold, result, &mut |event| events.push(event));
    assert!(events.iter().any(|event| matches!(event, ProviderEvent::TurnSettled {
        turn_id, outcome: provider::facts::TurnOutcome::Interrupted, ..
    } if turn_id == "m")), "{events:?}");
    assert_eq!(stopped_rows_and_bubbles(&fold).0, ["Stopped"]);
    assert!(!fold.builder.session().turns.iter().flat_map(Turn::blocks)
        .any(|block| matches!(block, Block::Error { .. })));
}

/// docs/90 7.1: the person's Stop on Claude Code. After
/// the reply began, the `result` ends the turn with what streamed kept
/// and one "Stopped" row; the CLI's `[Request interrupted by user]`
/// line — before or after that `result` — is never the person's bubble
/// and never a second row. Stop's fallback (the child ended) draws the
/// same row. A Stop before anything opened a turn draws nothing here:
/// the app's early stop retracts that ask (`settle_early_stop`).
#[test]
fn a_stop_keeps_what_streamed_on_one_stopped_row_and_the_interrupt_note_is_no_bubble() {
    let note = r#"{"type":"user","session_id":"s","uuid":"note-1","message":{"role":"user","content":[{"type":"text","text":"[Request interrupted by user]"}]}}"#;
    let lines = fixture_lines("interrupt.jsonl");
    let result_at = lines.iter().position(|line| line.contains("\"type\":\"result\"")).expect("the stop's result");
    // The result after the note, and the note after the result.
    for note_first in [true, false] {
        let (mut fold, _) = fold_lines(&lines[..result_at]);
        fold.note_stopping();
        let mut tail: Vec<String> = lines[result_at..].to_vec();
        tail.insert(if note_first { 0 } else { 1 }, note.to_owned());
        for line in &tail {
            fold.apply(&decode_line(line).expect("decodes"));
        }
        let (rows, bubbles) = stopped_rows_and_bubbles(&fold);
        assert_eq!(rows, vec!["Stopped".to_owned()], "one row (note first: {note_first})");
        assert!(!bubbles.iter().any(|text| text.contains("interrupted")), "no bubble: {bubbles:?}");
        assert!(
            fold.builder.session().turns.iter().flat_map(|turn| turn.blocks().to_vec()).any(|block| matches!(block, Block::Text { text, .. } if text == "PROBE_OK")),
            "what streamed stays"
        );
        assert!(!fold.has_live_turn(), "the turn ended");
    }
    // Stop's fallback, mid-reply: the same one row.
    let (mut fold, _) = fold_lines(&lines[..result_at]);
    let (_, stopped) = fold.interrupt_live_turns();
    assert!(!stopped.is_empty());
    assert_eq!(stopped_rows_and_bubbles(&fold).0, vec!["Stopped".to_owned()]);
    // Before anything opened a turn: nothing to mark, nothing live.
    let first_reply = lines.iter().position(|line| line.contains("\"type\":\"assistant\"")).expect("a reply");
    let (mut fold, _) = fold_lines(&lines[..first_reply]);
    assert!(!fold.has_live_turn(), "Stop finds nothing open; the app retracts the ask");
    fold.set_live(true);
    fold.apply(&decode_line(note).expect("decodes"));
    assert!(stopped_rows_and_bubbles(&fold).0.is_empty(), "a live note with nothing open draws nothing");
}

/// docs/90 7.1: a stored history keeps its stops as the same row: a
/// turn that answered ends on "Stopped"; an ask stopped before any
/// answer gets the row on its own. The note is never a bubble, and the
/// next ask is still its own turn. A person's message that merely
/// mentions the phrase stays their bubble.
#[test]
fn a_stored_stop_reads_as_the_stopped_row() {
    let user = |uuid: &str, text: &str| format!(r#"{{"type":"user","sessionId":"s","uuid":"{uuid}","message":{{"role":"user","content":[{{"type":"text","text":"{text}"}}]}}}}"#);
    let reply = |id: &str, text: &str| format!(r#"{{"type":"assistant","sessionId":"s","uuid":"a-{id}","message":{{"id":"{id}","role":"assistant","model":"claude-haiku-4-5","content":[{{"type":"text","text":"{text}"}}]}}}}"#);
    let lines = vec![
        user("u1", "write an essay"),
        reply("m1", "The first paragraph"),
        user("n1", "[Request interrupted by user]"),
        user("u2", "never mind"),
        user("n2", "[Request interrupted by user for tool use]"),
        user("u3", "what does [Request interrupted by user] mean?"),
        reply("m3", "It is the note Claude Code writes"),
    ];
    let (mut fold, _) = fold_lines(&lines);
    fold.finish_stored_turns();
    let (rows, bubbles) = stopped_rows_and_bubbles(&fold);
    assert_eq!(rows, vec!["Stopped".to_owned(), "Stopped".to_owned()]);
    assert_eq!(bubbles, vec!["write an essay", "never mind", "what does [Request interrupted by user] mean?"]);
    let turns = &fold.builder.session().turns;
    let first = turns.iter().find(|turn| turn.id() == "m1").expect("the stopped reply");
    // docs/90 7.10: a history cut off after its last ask says so.
    let (mut cut, _) = fold_lines(&[user("u9", "write a story")]);
    cut.finish_stored_turns();
    let rows: Vec<String> = cut.builder.session().turns.iter().flat_map(|turn| turn.blocks().to_vec()).filter_map(|block| match block {
        Block::Marker { kind: MarkerKind::TurnCancelled, text } => Some(text),
        _ => None,
    }).collect();
    assert_eq!(rows, vec![provider::facts::QUIT_TEXT.to_owned()]);
    assert!(matches!(first.blocks().last(), Some(Block::Marker { kind: MarkerKind::TurnCancelled, .. })), "the row ends the reply it stopped");
}

/// Skip on a question card is said by the card; the turn's
/// `permission_denials` entry for the question tool adds no
/// "permission-denial" row. Another tool's bare denial still cards.
#[test]
fn a_skipped_question_draws_no_permission_denial_row() {
    let result = |tool: &str| {
        serde_json::json!({
            "type": "result",
            "session_id": "s",
            "permission_denials": [{ "tool_name": tool, "tool_use_id": "toolu_1" }],
        })
        .to_string()
    };
    let generic = |deltas: &[Delta]| {
        deltas.iter().any(|delta| matches!(delta, Delta::BlockAdded { block: Block::Generic { kind, .. }, .. } if kind == "permission-denial"))
    };
    let mut fold = ClaudeFold::new();
    let deltas = fold.apply(&decode_line(&result(ASK_TOOL)).expect("decodes"));
    assert!(!generic(&deltas), "{deltas:?}");
    let mut fold = ClaudeFold::new();
    let deltas = fold.apply(&decode_line(&result("Bash")).expect("decodes"));
    assert!(generic(&deltas), "{deltas:?}");
}

fn fixture_lines(name: &str) -> Vec<String> {
    let path = format!("{}/../../fixtures/claude-code/{name}", env!("CARGO_MANIFEST_DIR"));
    std::fs::read_to_string(path).expect("fixture reads").lines().map(str::to_owned).collect()
}

fn fold_lines(lines: &[String]) -> (ClaudeFold, Vec<Delta>) {
    let mut fold = ClaudeFold::new();
    let mut deltas = Vec::new();
    for line in lines {
        deltas.extend(fold.apply(&decode_line(line).expect("decodes")));
    }
    (fold, deltas)
}

/// The same fold with the live stream opted in: tool starts and turn
/// starts take wall-clock readings.
fn live_fold_lines(lines: &[String]) -> (ClaudeFold, Vec<Delta>) {
    let mut fold = ClaudeFold::new();
    fold.set_live(true);
    let mut deltas = Vec::new();
    for line in lines {
        deltas.extend(fold.apply(&decode_line(line).expect("decodes")));
    }
    (fold, deltas)
}

fn text_of(block: &Block) -> Option<&str> {
    match block {
        Block::Text { text, .. } => Some(text),
        _ => None,
    }
}

fn replay(name: &str) -> (ClaudeFold, Vec<Delta>) {
    fold_lines(&fixture_lines(name))
}

/// The line index just past the n-th `can_use_tool` control request
/// (1-based): the point in the replay where n asks wait and nothing
/// later has answered or run yet.
fn nth_control_request(lines: &[String], n: usize) -> Option<usize> {
    let mut seen = 0;
    lines
        .iter()
        .position(|line| {
            let is_ask = serde_json::from_str::<serde_json::Value>(line)
                .ok()
                .map(|value| {
                    value.get("type").and_then(|kind| kind.as_str()) == Some("control_request")
                        && value
                            .get("request")
                            .and_then(|request| request.get("subtype"))
                            .and_then(|subtype| subtype.as_str())
                            == Some("can_use_tool")
                })
                .unwrap_or(false);
            if is_ask {
                seen += 1;
                seen == n
            } else {
                false
            }
        })
        .map(|index| index + 1)
}

fn user_turns(deltas: &[Delta]) -> Vec<(&str, usize)> {
    deltas
        .iter()
        .filter_map(|delta| match delta {
            Delta::TurnStarted {
                turn: Turn::User { text, attachments, .. },
                ..
            } => Some((text.as_str(), attachments.len())),
            _ => None,
        })
        .collect()
}

fn finished_metas(deltas: &[Delta]) -> Vec<TurnMeta> {
    deltas
        .iter()
        .filter_map(|delta| match delta {
            Delta::TurnFinished { meta, .. } => Some(meta.clone()),
            _ => None,
        })
        .collect()
}

fn tool_updates(deltas: &[Delta]) -> Vec<Block> {
    deltas
        .iter()
        .filter_map(|delta| match delta {
            Delta::BlockUpdated { block, .. } => Some(block.clone()),
            _ => None,
        })
        .collect()
}

/// A submit carrying `display_text` bubbles the short text, not the
/// whole replayed echo; without one the echo renders as before. The
/// first fold teaches the replayed message's uuid, so a stored
/// history replayed through a seeded fold still shows the short text.
#[test]
fn submit_display_text_replaces_the_replayed_bubble() {
    fn echo(uuid: &str, text: &str) -> Frame {
        Frame::UserText {
            session_id: "s".to_owned(),
            uuid: uuid.to_owned(),
            text: text.to_owned(),
            images: Vec::new(),
        }
    }
    let full = "Continuing a session handed off from Muse. Context follows.\n## Original goal\nRename Ledger to Journal";
    let short = "Handed off from Muse: Rename Ledger to Journal (1 recent turns, 0 open todos, 0 files touched)";
    // With display_text the replayed echo bubbles the short text, and
    // the uuid join learns it.
    let mut fold = ClaudeFold::new();
    fold.record_display_text(full, short);
    let deltas = fold.apply(&echo("u-1", full));
    assert_eq!(user_texts(&deltas), [short]);
    assert_eq!(
        fold.display_by_uuid.get("u-1").map(String::as_str),
        Some(short),
        "the replayed message's uuid keeps the short text"
    );
    // Without display_text the echo renders whole, as before.
    let mut fold = ClaudeFold::new();
    let deltas = fold.apply(&echo("u-2", full));
    assert_eq!(user_texts(&deltas), [full]);
    // A seeded replay fold (what `stored_history` builds after a
    // restart) still bubbles the short text for the same echo.
    let mut live = ClaudeFold::new();
    live.record_display_text(full, short);
    let mut replay = ClaudeFold::new();
    replay.set_display_overrides(live.display_overrides());
    let deltas = replay.apply(&echo("u-1", full));
    assert_eq!(user_texts(&deltas), [short]);
    // An identical display records nothing: the typed text stands.
    let mut fold = ClaudeFold::new();
    fold.record_display_text(full, full);
    let deltas = fold.apply(&echo("u-3", full));
    assert_eq!(user_texts(&deltas), [full]);
}

/// Defect 1, pinned on `edit.jsonl`: the replayed prompt echo folds
/// to exactly one user turn carrying the submitted text. Removing the
/// `UserText` arm (or the `--replay-user-messages` flag that produces
/// the echo) fails this — the turn would show tools and reply with no
/// bubble for what the person sent.
#[test]
fn user_echo_folds_to_exactly_one_user_turn() {
    let (_, deltas) = replay("edit.jsonl");
    let users = user_turns(&deltas);
    assert_eq!(users.len(), 1, "one submitted prompt, one bubble");
    assert!(users[0].0.contains("greet.txt"), "the prompt text: {}", users[0].0);
    assert_eq!(users[0].1, 0, "no attachments on this turn");
}

fn resume_segments() -> (Vec<String>, Vec<String>) {
    // `resume-replay.jsonl` is two child runs concatenated: two turns,
    // quit, resume, one more turn. The split is the resume's
    // `SessionStart:resume` hook — everything before is history,
    // everything after is the resumed child's stream.
    let lines = fixture_lines("resume-replay.jsonl");
    let at = lines
        .iter()
        .position(|line| line.contains("\"hook_name\":\"SessionStart:resume\""))
        .expect("the resume run starts with its own SessionStart hook");
    (lines[..at].to_vec(), lines[at..].to_vec())
}

fn user_texts(deltas: &[Delta]) -> Vec<&str> {
    user_turns(deltas).iter().map(|(text, _)| *text).collect()
}

/// `resume-replay.jsonl` (captured live: two turns, quit, resume, one
/// more turn, all with `--replay-user-messages`): the folded session
/// shows each user turn exactly once — history plus the new turn.
#[test]
fn resume_replay_folds_each_user_turn_exactly_once() {
    let (history, resumed) = resume_segments();
    // The capture's own finding, pinned: the resumed child re-emits
    // only the new turn. If a future CLI replays history on resume,
    // this fails first — revisit the seeding, not the assertion.
    let resumed_folded = fold_lines(&resumed);
    let resumed_users = user_texts(&resumed_folded.1);
    assert_eq!(resumed_users, ["Say R3"], "no history re-emitted: {resumed_users:?}");
    // And the whole session — history plus the new turn — bubbles
    // each prompt exactly once.
    let mut all = history.clone();
    all.extend(resumed.clone());
    let folded = fold_lines(&all);
    let users = user_texts(&folded.1);
    assert_eq!(users, ["Say R1", "Say R2", "Say R3"], "each turn once: {users:?}");
}

/// The seeded resume: history the adapter already showed (the stored
/// transcript carries the same uuids the stream repeats — proven by
/// the capture) is pre-marked, so the resumed stream cannot bubble it
/// again, while the new turn still bubbles. Without the seeding the
/// repeated echo would mint a second bubble for the same uuid.
#[test]
fn resume_seed_drops_repeated_history_echo_keeps_new_turn() {
    let (history, resumed) = resume_segments();
    let history_uuids: Vec<String> = history
        .iter()
        .filter_map(|line| decode_line(line).ok())
        .filter_map(|frame| match frame {
            Frame::UserText { uuid, .. } => Some(uuid),
            _ => None,
        })
        .collect();
    assert_eq!(history_uuids.len(), 2, "history holds R1 and R2");
    // Unseeded control: the resume stream bubbles its new turn — the
    // flag is load-bearing here (a flagless resume emits no echo at
    // all, probed live as R4). Seeding must not break this.
    let unseeded_folded = fold_lines(&resumed);
    let unseeded = user_texts(&unseeded_folded.1);
    assert_eq!(unseeded, ["Say R3"], "the new turn bubbles: {unseeded:?}");
    // Seeded with history: the repeated R1/R2 echoes (same uuids
    // the stored transcript carries) render nothing — history was
    // already shown elsewhere — while R3, never seen, still bubbles
    // exactly once.
    let mut fold = ClaudeFold::new();
    for uuid in &history_uuids {
        fold.mark_user_echo_seen(uuid);
    }
    fold.mark_user_echo_seen("");
    let mut deltas = Vec::new();
    for line in history.iter().chain(resumed.iter()) {
        deltas.extend(fold.apply(&decode_line(line).expect("decodes")));
    }
    assert_eq!(user_texts(&deltas), ["Say R3"], "seeded history stays silent");
    // And when history already covers everything (the stored file
    // written after the new turn landed), the repeated stream echoes
    // bubble nothing at all — but the assistant's reply still renders.
    let mut covered = ClaudeFold::new();
    for line in resumed.iter() {
        if let Ok(Frame::UserText { uuid, .. }) = decode_line(line) {
            covered.mark_user_echo_seen(&uuid);
        }
    }
    let mut redeltas = Vec::new();
    for line in &resumed {
        redeltas.extend(covered.apply(&decode_line(line).expect("decodes")));
    }
    assert!(
        user_texts(&redeltas).is_empty(),
        "covered history never re-bubbles"
    );
    let texts: Vec<&str> = redeltas
        .iter()
        .filter_map(|delta| match delta {
            Delta::BlockAdded { block, .. } => text_of(block),
            _ => None,
        })
        .collect();
    assert!(texts.contains(&"R3"), "the reply survives the seeding: {texts:?}");
}

/// Defect 4, pinned on `basic.jsonl` (a pre-replay capture, so no
/// bubble is involved): the billed prompt is bare input PLUS both
/// cache legs. `input_tokens` alone reads 10 for a ~30k prompt; the
/// fold sums all three into `tokens_in` while keeping the cache legs
/// informational (never added on top — that double-counts).
#[test]
fn tokens_in_sums_bare_input_and_both_cache_legs() {
    let (_, deltas) = replay("basic.jsonl");
    let metas = finished_metas(&deltas);
    assert!(!metas.is_empty(), "the turn finishes with a footer");
    for meta in &metas {
        assert_eq!(meta.tokens_in, 10 + 21448 + 8165, "the whole billed prompt");
        assert_eq!(meta.cache_read_tokens, Some(21448));
        assert_eq!(meta.cache_write_tokens, Some(8165));
        assert_eq!(meta.tokens_out, 57);
    }
}

/// `edit.jsonl`: Write then Edit fold to file cards with server-honest
/// diff chips — `+1/−0` for the creation, `+2/−1` for the edit — and
/// both approvals on the wire precede their runs: mid-replay both asks
/// wait, and the full replay settles both cards to allowed as their
/// tools run.
#[test]
fn edit_fixture_folds_write_and_edit_cards_with_diff_stats() {
    let lines = fixture_lines("edit.jsonl");
    let write_asked_at = nth_control_request(&lines, 1).expect("the Write ask on the wire");
    let (fold, _) = fold_lines(&lines[..write_asked_at]);
    assert_eq!(fold.pending_approvals().len(), 1, "Write asked");
    let edit_asked_at = nth_control_request(&lines, 2).expect("two asks on the wire");
    let (fold, _) = fold_lines(&lines[..edit_asked_at]);
    // The Write already ran, so only the Edit still waits: settling
    // follows each run, never the end of the turn.
    assert_eq!(fold.pending_approvals().len(), 1, "Write settled, Edit asked");
    let (fold, deltas) = replay("edit.jsonl");
    assert!(fold.pending_approvals().is_empty(), "both asks settled as their tools ran");
    let allowed = deltas
        .iter()
        .filter(|delta| {
            matches!(
                delta,
                Delta::BlockUpdated { block: Block::Approval { state: ApprovalState::AllowedOnce { .. }, .. }, .. }
            )
        })
        .count();
    assert_eq!(allowed, 2, "Write allowed, Edit allowed");
    let updated = tool_updates(&deltas);
    // The waiting flip lands before each completion, so the last
    // update per card is the one that ran.
    let write = updated.iter().rev().find_map(|block| match block {
        Block::ToolCall { kind: ToolKind::Write, target, status, body, diff_stat, .. } => {
            Some((target.clone(), *status, body.clone(), *diff_stat))
        }
        _ => None,
    }).expect("the Write card completes");
    assert!(write.0.ends_with("greet.txt"), "target: {}", write.0);
    assert_eq!(write.1, ToolStatus::Success);
    assert!(matches!(write.2, ToolBody::Edit { .. }), "created content as a diff");
    assert_eq!(
        write.3.map(|stat| (stat.added, stat.removed, stat.files)),
        Some((1, 0, 1)),
        "one line created"
    );
    let edit = updated.iter().rev().find_map(|block| match block {
        Block::ToolCall { kind: ToolKind::Edit, target, status, body, diff_stat, .. } => {
            Some((target.clone(), *status, body.clone(), *diff_stat))
        }
        _ => None,
    }).expect("the Edit card completes");
    assert!(edit.0.ends_with("greet.txt"), "target: {}", edit.0);
    assert_eq!(edit.1, ToolStatus::Success);
    match &edit.2 {
        ToolBody::Edit { diff } => {
            let rows: Vec<String> = diff
                .hunks
                .iter()
                .flat_map(|hunk| hunk.lines.iter())
                .map(|line| {
                    let prefix = match line.kind {
                        DiffKind::Add => "+",
                        DiffKind::Del => "-",
                        DiffKind::Context => " ",
                    };
                    format!("{prefix}{}", line.text)
                })
                .collect();
            assert!(rows.contains(&"-hi there".to_owned()), "rows: {rows:?}");
            assert!(rows.contains(&"+hello there".to_owned()), "rows: {rows:?}");
            assert!(rows.contains(&"+bye".to_owned()), "rows: {rows:?}");
        }
        other => panic!("the Edit body is a diff, got {other:?}"),
    }
    assert_eq!(
        edit.3.map(|stat| (stat.added, stat.removed, stat.files)),
        Some((2, 1, 1)),
        "+2/−1 chip"
    );
}

/// `read-search.jsonl`: the Read card counts the wire's own `numLines`
/// and the grep run keeps its output on a shell card.
#[test]
fn read_search_fixture_folds_read_card_and_shell_search() {
    let (_, deltas) = replay("read-search.jsonl");
    let updated = tool_updates(&deltas);
    let read = updated.iter().find_map(|block| match block {
        Block::ToolCall { kind: ToolKind::Read, target, body, .. } => {
            Some((target.clone(), body.clone()))
        }
        _ => None,
    }).expect("the Read card completes");
    assert!(read.0.ends_with("notes.txt"), "target: {}", read.0);
    assert!(
        matches!(read.1, ToolBody::Read { lines: 3, .. }),
        "the wire's own line count: {read:?}"
    );
    let shell = updated.iter().find_map(|block| match block {
        Block::ToolCall {
            kind: ToolKind::Shell, target, status, body, ..
        } => Some((target.clone(), *status, body.clone())),
        _ => None,
    }).expect("the grep run completes");
    assert!(shell.0.contains("grep"), "the model's command: {}", shell.0);
    assert_eq!(shell.1, ToolStatus::Success);
    match &shell.2 {
        ToolBody::Shell { output_lines, exit_code, .. } => {
            assert_eq!(output_lines, &["3:gamma"]);
            assert_eq!(*exit_code, None, "success carries no exit prefix");
        }
        other => panic!("a shell body, got {other:?}"),
    }
}

/// `error.jsonl`: the failing run folds to an `Error` card with the
/// CLI's own exit code parsed off its `Exit code N` prefix, and the
/// turn still finishes. The wire asks first, so the card waits as
/// `Pending` beside the approval before the error completes it —
/// pending while gated, error only once it ran and failed.
#[test]
fn error_fixture_marks_shell_error_with_exit_code() {
    let (_, deltas) = replay("error.jsonl");
    let updated = tool_updates(&deltas);
    let shells: Vec<_> = updated
        .iter()
        .filter_map(|block| match block {
            Block::ToolCall {
                kind: ToolKind::Shell, target, status, body, ..
            } => Some((target.clone(), *status, body.clone())),
            _ => None,
        })
        .collect();
    assert!(
        shells.iter().any(|(_, status, _)| *status == ToolStatus::Pending),
        "the gated run waits before it fails: {shells:?}"
    );
    let shell = shells.last().expect("the failed run completes its card");
    assert_eq!(shell.0, "ls /nonexistent-dir-xyz-123");
    assert_eq!(shell.1, ToolStatus::Error);
    match &shell.2 {
        ToolBody::Shell { output_lines, exit_code, .. } => {
            assert!(output_lines.iter().any(|line| line.contains("No such file")),
                "stderr survives: {output_lines:?}");
            assert_eq!(*exit_code, Some(1), "parsed off the Exit code prefix");
        }
        other => panic!("a shell body, got {other:?}"),
    }
    assert!(!finished_metas(&deltas).is_empty(), "the turn still finishes");
}

/// B5: `error.jsonl` — the approved Bash run fails. The allow press
/// settles nothing by itself; the error result settles the card to
/// allowed-with-exit-code rather than leaving it pending forever, the
/// tool card reads error, and nothing waits afterwards. A denial on
/// the result frame still corrects the card to denied.
#[test]
fn approved_then_failed_command_ends_failed_not_pending() {
    let lines = fixture_lines("error.jsonl");
    let asked_at = nth_control_request(&lines, 1).expect("the Bash ask on the wire");
    let (mut fold, _) = fold_lines(&lines[..asked_at]);
    assert_eq!(fold.pending_approvals().len(), 1, "the Bash ask waits");
    let request = fold.pending_approvals()[0].clone();
    assert_eq!(request.tool_name, "Bash");
    // The press settles nothing: take the allow, then run the rest of
    // the capture — the failed result settles the card.
    fold.take_approval(&request.request_id).expect("the ask is answerable");
    let mut rest = Vec::new();
    for line in &lines[asked_at..] {
        rest.extend(fold.apply(&decode_line(line).expect("decodes")));
    }
    assert!(
        rest.iter().any(|delta| matches!(
            delta,
            Delta::BlockUpdated { block: Block::Approval { state: ApprovalState::AllowedOnce { exit_code: 1, .. }, .. }, .. }
        )),
        "the failed run settles the card failed-marked"
    );
    assert!(
        rest.iter().any(|delta| matches!(
            delta,
            Delta::BlockUpdated { block: Block::ToolCall { kind: ToolKind::Shell, status: ToolStatus::Error, .. }, .. }
        )),
        "the failed run completes its card as an error"
    );
    assert!(fold.pending_approvals().is_empty(), "nothing waits after the failed run");
    // A denial arriving after the error still wins: the error settle
    // kept the join for exactly this correction.
    let denied = serde_json::json!({
        "type": "result",
        "session_id": "denied-late",
        "permission_denials": [{
            "tool_name": request.tool_name,
            "tool_use_id": request.tool_use_id,
        }],
    })
    .to_string();
    let late: Vec<Delta> = fold.apply(&decode_line(&denied).expect("decodes"));
    assert!(
        late.iter().any(|delta| matches!(
            delta,
            Delta::BlockUpdated { block: Block::Approval { state: ApprovalState::Denied, .. }, .. }
        )),
        "the late denial still corrects the card to denied"
    );
}

/// A command the host DENIED settles its card Denied when its error
/// result arrives — never "Allowed once · exit 1" until the turn's
/// result frame corrects it.
#[test]
fn a_host_denied_command_settles_denied_on_its_error_result() {
    let lines = fixture_lines("error.jsonl");
    let asked_at = nth_control_request(&lines, 1).expect("the Bash ask on the wire");
    let (mut fold, _) = fold_lines(&lines[..asked_at]);
    let request = fold.pending_approvals()[0].clone();
    fold.take_approval(&request.request_id).expect("the ask is answerable");
    fold.note_denied(&request.request_id, Some("too risky"));
    let mut rest = Vec::new();
    for line in &lines[asked_at..] {
        rest.extend(fold.apply(&decode_line(line).expect("decodes")));
    }
    let states: Vec<&ApprovalState> = rest
        .iter()
        .filter_map(|delta| match delta {
            Delta::BlockUpdated { block: Block::Approval { state, .. }, .. } => Some(state),
            _ => None,
        })
        .collect();
    assert!(states.iter().any(|state| matches!(state, ApprovalState::Denied)), "the card settles denied: {states:?}");
    assert!(
        !states.iter().any(|state| matches!(state, ApprovalState::AllowedOnce { .. })),
        "a denied command never reads allowed: {states:?}"
    );
    let quoted = |delta: &Delta| matches!(delta, Delta::BlockUpdated { block: Block::Approval { state: ApprovalState::Denied, feedback: Some(words), .. }, .. } if words == "too risky");
    assert!(rest.iter().any(quoted), "the settled row quotes the person (F-190)");
}

/// `error.jsonl`: the Bash `can_use_tool` ask cards as a command — the
/// `$ ` prompt face — while the Write ask in `approval-default.jsonl`
/// cards as a file write (asserted in
/// `approval_default_fixture_cards_pending_approval_then_runs`).
#[test]
fn bash_approval_cards_command_body_kind() {
    let (_, deltas) = replay("error.jsonl");
    let cards: Vec<Block> = deltas
        .iter()
        .filter_map(|delta| match delta {
            Delta::BlockAdded { block: card @ Block::Approval { .. }, .. } => {
                Some(card.clone())
            }
            _ => None,
        })
        .collect();
    assert!(!cards.is_empty(), "the Bash ask cards on the transcript");
    match &cards[0] {
        Block::Approval { tool, body_kind, .. } => {
            assert_eq!(tool, "Bash");
            assert_eq!(*body_kind, ApprovalBodyKind::Command, "a Bash ask reads as a command");
        }
        other => panic!("an approval card, got {other:?}"),
    }
}

/// `todo.jsonl`: three TaskCreate calls plus their status moves fold
/// to exactly one `Todo` card — opened once, rewritten after — ending
/// with all three rows done.
#[test]
fn todo_fixture_keeps_one_todo_card_with_three_done_items() {
    let (_, deltas) = replay("todo.jsonl");
    let added = deltas
        .iter()
        .filter(|delta| matches!(
            delta, Delta::BlockAdded { block: Block::Todo { .. }, .. }
        ))
        .count();
    assert_eq!(added, 1, "one card no matter how many calls refine it");
    let todos: Vec<Vec<TodoItem>> = deltas
        .iter()
        .filter_map(|delta| match delta {
            Delta::BlockAdded { block: Block::Todo { items }, .. }
            | Delta::BlockUpdated { block: Block::Todo { items }, .. } => {
                Some(items.clone())
            }
            _ => None,
        })
        .collect();
    assert!(!todos.is_empty(), "the card renders");
    let last = todos.last().expect("a card rendered");
    assert_eq!(last.len(), 3, "three tracked tasks");
    for item in last {
        assert_eq!(item.state, TodoState::Done, "row done: {}", item.label);
    }
    let labels: Vec<&str> = last.iter().map(|item| item.label.as_str()).collect();
    for want in ["List files", "Read notes.txt", "Summarize contents"] {
        assert!(labels.contains(&want), "row present: {labels:?}");
    }
    // And the work itself still cards: the list-files Bash run and
    // the notes Read completed beside the plan.
    assert!(
        tool_updates(&deltas).iter().any(|block| matches!(
            block, Block::ToolCall { kind: ToolKind::Shell, status: ToolStatus::Success, .. }
        )),
        "the plan's work still renders"
    );
}

/// `subagent.jsonl`: the `Agent` delegation nests the sub-agent's own
/// blocks — its Read of notes.txt, completed — inside one `SubAgent`
/// card, flushed before the turn finishes (the agent still runs
/// async when the turn ends).
#[test]
fn subagent_fixture_nests_transcript_in_agent_card() {
    let (_, deltas) = replay("subagent.jsonl");
    let agents: Vec<Block> = deltas
        .iter()
        .filter_map(|delta| match delta {
            Delta::BlockUpdated {
                block: nested @ Block::ToolCall { kind: ToolKind::SubAgent, .. },
                ..
            } => Some(nested.clone()),
            _ => None,
        })
        .collect();
    assert!(!agents.is_empty(), "the delegation card completes");
    let last = agents.last().expect("a card completed");
    match last {
        Block::ToolCall { verb, target, body: ToolBody::SubAgent { turns }, .. } => {
            assert_eq!(verb, "Delegated");
            assert!(target.contains("Explore"), "target: {target}");
            assert_eq!(turns.len(), 1, "one nested turn");
            let nested_read = turns[0].blocks().iter().any(|block| matches!(
                block,
                Block::ToolCall { kind: ToolKind::Read, status: ToolStatus::Success, .. }
            ));
            assert!(nested_read, "the nested Read completed inside the card");
        }
        other => panic!("a SubAgent card, got {other:?}"),
    }
    // The flush lands before the finish: without it the async
    // agent's buffered work would never render.
    let finish_at = deltas
        .iter()
        .position(|delta| matches!(delta, Delta::TurnFinished { .. }))
        .expect("the turn finishes");
    let agent_update_at = deltas
        .iter()
        .position(|delta| matches!(
            delta,
            Delta::BlockUpdated {
                block: Block::ToolCall { kind: ToolKind::SubAgent, .. },
                ..
            }
        ))
        .expect("the card flushed");
    assert!(agent_update_at < finish_at, "nested work renders before the finish");
}

/// docs/90 5.14: `synthetic-subagents.jsonl`, hand-written
/// in the shape of the live session (three foreground `Agent` calls in
/// parallel), with what the CLI streams inside each sub-agent: its
/// prompt and a reminder as `user` text lines carrying
/// `parent_tool_use_id`. Those were drawn as the person's bubbles, and
/// each one ended the running turn (Send, no Working line) while the
/// sub-agents ran. Now: the person's own echo is the only bubble; the
/// parent turn opens once and finishes once, at its `result`; each
/// sub-agent's work is in its own `Agent` card, completed.
#[test]
fn subagent_prompts_are_no_bubble_and_no_turn_boundary() {
    let lines = fixture_lines("synthetic-subagents.jsonl");
    let result_at = lines.iter().position(|line| line.contains(r#""type":"result""#)).expect("a result line");
    let (_, before_result) = fold_lines(&lines[..result_at]);
    let (_, deltas) = fold_lines(&lines);
    assert_eq!(
        user_texts(&deltas),
        ["run 3 subagents in parallel to review these three folders (src, tests, scripts), use a cheap model for it, then combine what they found"],
        "only the person's own words bubble"
    );
    let finished = |deltas: &[Delta]| {
        deltas.iter().filter(|delta| matches!(delta, Delta::TurnFinished { .. })).count()
    };
    assert_eq!(finished(&before_result), 0, "nothing finishes the turn while the sub-agents run");
    assert_eq!(finished(&deltas), 1, "the parent's result finishes it, once");
    let assistant_turns = deltas
        .iter()
        .filter(|delta| matches!(delta, Delta::TurnStarted { turn: Turn::Assistant { .. } }))
        .count();
    assert_eq!(assistant_turns, 1, "one assistant turn: the answer after the sub-agents is the same turn");
    for folder in ["src", "tests", "scripts"] {
        let id = format!("toolu_f131_agent_{folder}");
        let card = deltas.iter().rev().find_map(|delta| match delta {
            Delta::BlockUpdated { block: card @ Block::ToolCall { kind: ToolKind::SubAgent, id: card_id, .. }, .. }
                if *card_id == id => Some(card.clone()),
            _ => None,
        });
        match card {
            Some(Block::ToolCall { status, body: ToolBody::SubAgent { turns }, .. }) => {
                assert_eq!(status, ToolStatus::Success, "{folder}: the card completes");
                assert!(
                    turns.iter().all(|turn| matches!(turn, Turn::Assistant { .. })),
                    "{folder}: no person turn nests in the card"
                );
                let blocks: Vec<&Block> = turns.iter().flat_map(|turn| turn.blocks()).collect();
                assert!(
                    blocks.iter().any(|block| matches!(block, Block::ToolCall { kind: ToolKind::Shell, status: ToolStatus::Success, .. })),
                    "{folder}: the sub-agent's command nests, completed"
                );
                assert!(
                    blocks.iter().any(|block| matches!(block, Block::Text { text, .. } if text.contains(&format!("{folder} review")))),
                    "{folder}: the sub-agent's report nests"
                );
            }
            other => panic!("{folder}: a completed SubAgent card, got {other:?}"),
        }
    }
}

fn agent_tool_frame(message: &str, tool: &str) -> String {
    serde_json::json!({
        "type": "assistant",
        "message": {
            "id": message,
            "content": [{
                "type": "tool_use",
                "id": tool,
                "name": "Agent",
                "input": {"subagent_type": "Explore", "description": tool},
            }],
        },
        "session_id": "s",
        "uuid": format!("u-{message}"),
        "parent_tool_use_id": null,
    })
    .to_string()
}

fn nested_text_frame(tool: &str, text: &str) -> String {
    serde_json::json!({
        "type": "assistant",
        "message": {"id": format!("{tool}-nested"), "content": [{"type": "text", "text": text}]},
        "session_id": "s",
        "uuid": format!("u-{tool}-nested"),
        "parent_tool_use_id": tool,
    })
    .to_string()
}

/// docs/90 7.2 (part 3): a live sub-agent's card grows as its
/// work arrives — running, with what it has done so far — instead of
/// staying empty until it ends; redraws are throttled, and the agent's
/// result still draws everything, done.
#[test]
fn a_running_subagents_card_grows_live_and_throttled() {
    fn agent_updates(deltas: &[Delta]) -> Vec<(ToolStatus, Vec<String>)> {
        deltas
            .iter()
            .filter_map(|delta| match delta {
                Delta::BlockUpdated {
                    block: Block::ToolCall { kind: ToolKind::SubAgent, status, body: ToolBody::SubAgent { turns }, .. },
                    ..
                } => {
                    let texts = turns
                        .iter()
                        .flat_map(|turn| match turn {
                            Turn::Assistant { blocks, .. } => blocks.iter().filter_map(text_of).map(str::to_owned).collect(),
                            _ => Vec::new(),
                        })
                        .collect();
                    Some((*status, texts))
                }
                _ => None,
            })
            .collect()
    }
    let mut fold = ClaudeFold::new();
    fold.set_live(true);
    let mut step = |line: String| fold.apply(&decode_line(&line).expect("decodes"));
    assert!(agent_updates(&step(agent_tool_frame("msg-1", "toolu_a"))).is_empty(), "the call draws the card itself");
    let first = agent_updates(&step(nested_text_frame("toolu_a", "reading src")));
    assert_eq!(first, [(ToolStatus::Running, vec!["reading src".to_owned()])], "the first nested block shows at once, running");
    let burst = agent_updates(&step(nested_text_frame("toolu_a", "reading tests")));
    assert!(burst.is_empty(), "a second block inside the throttle window waits: {burst:?}");
    std::thread::sleep(AGENT_REFRESH + std::time::Duration::from_millis(20));
    let later = agent_updates(&step(nested_text_frame("toolu_a", "reading scripts")));
    assert_eq!(
        later,
        [(ToolStatus::Running, vec!["reading src".to_owned(), "reading tests".to_owned(), "reading scripts".to_owned()])],
        "after the window the card shows everything so far, still running"
    );
    let result = serde_json::json!({
        "type": "user",
        "message": {"content": [{"type": "tool_result", "tool_use_id": "toolu_a", "content": "found three things"}]},
        "session_id": "s", "uuid": "u-res", "parent_tool_use_id": null,
    })
    .to_string();
    let done = agent_updates(&step(result));
    assert_eq!(done.len(), 1, "the result draws the card once: {done:?}");
    assert_eq!(done[0].0, ToolStatus::Success);
    assert_eq!(done[0].1.len(), 3);
    // A replay draws nothing until the result: no live redraws.
    let (_, replayed) = fold_lines(&[agent_tool_frame("msg-1", "toolu_a"), nested_text_frame("toolu_a", "reading src")]);
    assert!(agent_updates(&replayed).is_empty(), "a stored replay keeps drawing at the result only");
}

/// docs/90 an agent started in the background answers at once
/// that it was launched. Its card runs on past the turn until the CLI
/// says how it ended; a child that exits takes it along.
#[test]
fn a_background_agent_runs_until_the_cli_says_it_ended() {
    let launched = |id: &str| {
        serde_json::json!({
            "type": "user",
            "message": {"content": [{"type": "tool_result", "tool_use_id": id, "content": "Async agent launched successfully."}]},
            "session_id": "s", "uuid": format!("u-{id}"), "parent_tool_use_id": null,
            "tool_use_result": {"isAsync": true, "status": "async_launched"},
        })
        .to_string()
    };
    let ended = |id: &str, status: &str| {
        serde_json::json!({"type": "system", "subtype": "task_notification", "task_id": "t", "tool_use_id": id, "status": status, "session_id": "s"}).to_string()
    };
    let status_of = |fold: &ClaudeFold, wanted: &str| {
        fold.builder.session().turns.iter().find_map(|turn| match turn {
            Turn::Assistant { blocks, .. } => blocks.iter().find_map(|block| match block {
                Block::ToolCall { id, status, .. } if id == wanted => Some(*status),
                _ => None,
            }),
            _ => None,
        })
    };
    let mut fold = ClaudeFold::new();
    fold.set_live(true);
    for id in ["toolu_a", "toolu_b", "toolu_c"] {
        fold.apply(&decode_line(&agent_tool_frame("msg-1", id)).expect("decodes"));
        fold.apply(&decode_line(&launched(id)).expect("decodes"));
        assert_eq!(status_of(&fold, id), Some(ToolStatus::Running), "launched is not done");
    }
    fold.apply(&decode_line(&ended("toolu_a", "completed")).expect("decodes"));
    fold.apply(&decode_line(&ended("toolu_b", "failed")).expect("decodes"));
    assert_eq!([status_of(&fold, "toolu_a"), status_of(&fold, "toolu_b")], [Some(ToolStatus::Success), Some(ToolStatus::Error)]);
    assert_eq!(status_of(&fold, "toolu_c"), Some(ToolStatus::Running));
    fold.abandon_live_turns("the process exited");
    assert_eq!(status_of(&fold, "toolu_c"), Some(ToolStatus::Cancelled), "it went with the child");
    // A stored history never says an agent ended: launched ends its card.
    let (stored, _) = fold_lines(&[agent_tool_frame("msg-1", "toolu_a"), launched("toolu_a")]);
    assert_eq!(status_of(&stored, "toolu_a"), Some(ToolStatus::Success));
}

/// docs/90 a background sub-agent's ask stays answerable past its
/// launching turn, reads Approving on the press, and its result settles it.
#[test]
fn a_background_agents_ask_settles_with_its_own_result() {
    let launched = serde_json::json!({
        "type": "user",
        "message": {"content": [{"type": "tool_result", "tool_use_id": "toolu_a", "content": "Async agent launched successfully."}]},
        "session_id": "s", "uuid": "u", "parent_tool_use_id": null,
        "tool_use_result": {"isAsync": true, "status": "async_launched"},
    });
    let call = serde_json::json!({
        "type": "assistant", "parent_tool_use_id": "toolu_a", "session_id": "s",
        "message": {"id": "msg-sub", "model": "m", "content": [{"type": "tool_use", "id": "toolu_n", "name": "Bash", "input": {"command": "pnpm test"}}]},
    });
    let ask = |tool: &str, request: &str| {
        serde_json::json!({
            "type": "control_request", "request_id": request,
            "request": {"subtype": "can_use_tool", "tool_name": "Bash", "tool_use_id": tool, "input": {"command": "pnpm test"}},
        })
    };
    let answer = serde_json::json!({
        "type": "user", "parent_tool_use_id": "toolu_a", "session_id": "s", "uuid": "u2",
        "message": {"content": [{"type": "tool_result", "tool_use_id": "toolu_n", "content": "45 passed"}]},
    });
    let mut fold = ClaudeFold::new();
    fold.set_live(true);
    let outliving = std::cell::RefCell::new(Vec::new());
    let feed = |fold: &mut ClaudeFold, line: String| {
        step_line(fold, &line, &mut |event| {
            if let ProviderEvent::ApprovalOutlivesTurn { approval_id, .. } = event {
                outliving.borrow_mut().push(approval_id);
            }
        });
    };
    feed(&mut fold, agent_tool_frame("msg-1", "toolu_a"));
    feed(&mut fold, launched.to_string());
    feed(&mut fold, call.to_string());
    feed(&mut fold, ask("toolu_n", "req-n").to_string());
    feed(&mut fold, ask("toolu_main", "req-main").to_string());
    assert_eq!(*outliving.borrow(), ["req-n"], "only the background agent's ask outlives the turn");
    let state = |fold: &ClaudeFold| match fold.builder.block(&transcript_core::builder::approval_key("req-n")) {
        Some(Block::Approval { state, .. }) => state.clone(),
        other => panic!("no card: {other:?}"),
    };
    assert!(fold.take_approval("req-n").is_some());
    assert!(!fold.pressed("req-n", "allow").is_empty());
    assert_eq!(state(&fold), ApprovalState::Approving);
    feed(&mut fold, answer.to_string());
    assert!(matches!(state(&fold), ApprovalState::AllowedOnce { exit_code: 0, .. }), "{:?}", state(&fold));
    assert!(fold.pressed("req-n", "allow").is_empty(), "a late press moves nothing");
}

/// Concurrent subagents flush in tool-use id order.
/// Each id set below runs
/// in one fresh fold and must come out sorted — over many distinct
/// id sets a hash-ordered flush could not stay sorted every time.
#[test]
fn concurrent_subagents_flush_in_id_order() {
    for tools in [
        vec!["toolu_02", "toolu_01"],
        vec!["toolu_zz", "toolu_aa"],
        vec!["toolu_c", "toolu_a", "toolu_b"],
        vec!["toolu_10", "toolu_9"],
    ] {
        let mut fold = ClaudeFold::new();
        let mut deltas = Vec::new();
        // One message opens every delegation; each agent buffers one
        // nested text block; the turn ends with all agents still
        // running, so the flush — not an agent result — renders them.
        for &tool in &tools {
            let line = agent_tool_frame("msg-1", tool);
            deltas.extend(fold.apply(&decode_line(&line).expect("decodes")));
        }
        for &tool in &tools {
            let line = nested_text_frame(tool, &format!("work from {tool}"));
            deltas.extend(fold.apply(&decode_line(&line).expect("decodes")));
        }
        let end = decode_line(r#"{"type":"result","session_id":"s"}"#).expect("decodes");
        deltas.extend(fold.apply(&end));
        let flushed: Vec<&str> = deltas
            .iter()
            .filter_map(|delta| match delta {
                Delta::BlockUpdated {
                    block: Block::ToolCall { id, kind: ToolKind::SubAgent, .. },
                    ..
                } => Some(id.as_str()),
                _ => None,
            })
            .collect();
        let mut sorted = tools.clone();
        sorted.sort_unstable();
        assert_eq!(flushed, sorted, "flush order is id order for {tools:?}");
    }
}

/// The todo-result fan-out resolves deterministically: two cards from
/// two turns hold the same provisional key (a replayed `tool_use` id),
/// and the creation result renames exactly the card whose message
/// sorts first. Over many message-id pairs a hash-ordered scan could
/// not pick the first-sorted card every time.
#[test]
fn todo_result_fanout_resolves_first_sorted_card() {
    for (later, earlier) in [
        ("msg-b", "msg-a"),
        ("msg-2", "msg-10"),
        ("msg-zzz", "msg-aaa"),
        ("msg-k", "msg-c"),
    ] {
        let mut fold = ClaudeFold::new();
        let mut deltas = Vec::new();
        for message in [later, earlier] {
            let line = serde_json::json!({
                "type": "assistant",
                "message": {
                    "id": message,
                    "content": [{
                        "type": "tool_use",
                        "id": "toolu_shared",
                        "name": "TaskCreate",
                        "input": {"subject": message},
                    }],
                },
                "session_id": "s",
                "uuid": format!("u-{message}"),
                "parent_tool_use_id": null,
            })
            .to_string();
            deltas.extend(fold.apply(&decode_line(&line).expect("decodes")));
            // Close the turn so the next call opens a second card
            // rather than refining the first.
            let end =
                decode_line(r#"{"type":"result","session_id":"s"}"#).expect("decodes");
            deltas.extend(fold.apply(&end));
        }
        let result = serde_json::json!({
            "type": "user",
            "message": {
                "role": "user",
                "content": [{
                    "type": "tool_result",
                    "tool_use_id": "toolu_shared",
                    "content": "Task #7 created successfully: shared",
                }],
            },
            "session_id": "s",
            "uuid": "u-result",
            "parent_tool_use_id": null,
        })
        .to_string();
        deltas.extend(fold.apply(&decode_line(&result).expect("decodes")));
        let updated: Vec<&str> = deltas
            .iter()
            .filter_map(|delta| match delta {
                Delta::BlockUpdated { turn_id, block: Block::Todo { .. }, .. } => {
                    Some(turn_id.as_str())
                }
                _ => None,
            })
            .collect();
        assert_eq!(updated, [earlier], "the first-sorted card wins for {later}/{earlier}");
    }
}

/// `thinking.jsonl` (sonnet, 8-puzzle): the thinking *text* is
/// signature-only on this wire (empty), so no thinking block folds —
/// an empty "Thought for 0.0 s" shell is noise — and the footer counts
/// the reasoning the wire reports: 262 thinking tokens, with the whole
/// billed prompt in `tokens_in`. The count carries the evidence the
/// redacted trace cannot. Remove the empty-text skip and an empty
/// thinking card folds again.
#[test]
fn thinking_fixture_skips_empty_thinking_but_counts_reasoning() {
    let (_, deltas) = replay("thinking.jsonl");
    let thinking =
        deltas.iter().filter(|delta| matches!(
            delta, Delta::BlockAdded { block: Block::Thinking { .. }, .. }
        )).count();
    assert_eq!(thinking, 0, "redacted thinking folds to no block");
    let metas = finished_metas(&deltas);
    assert!(!metas.is_empty());
    for meta in &metas {
        assert_eq!(meta.reasoning_tokens, 262, "the wire's thinking count");
        assert_eq!(meta.tokens_in, 2 + 44200, "bare input plus cache creation");
        assert_eq!(meta.cache_write_tokens, Some(44200));
    }
}

/// `approval-default.jsonl`: the Write approval cards as pending with
/// its own allow/deny choices, and after the allow the write runs to
/// a completed card — the transcript shows ask-then-run, not just run.
/// The decision itself settles nothing: the card moves only when the
/// write's result lands.
#[test]
fn approval_default_fixture_cards_pending_approval_then_runs() {
    let lines = fixture_lines("approval-default.jsonl");
    let asked_at = nth_control_request(&lines, 1).expect("the Write ask on the wire");
    let (mut fold, ask_deltas) = fold_lines(&lines[..asked_at]);
    // The ask waits, exactly as the live child waits for its answer.
    // Deciding it must mint the same answer the capture sent.
    assert_eq!(fold.pending_approvals().len(), 1, "the Write ask waits");
    let request = fold.pending_approvals()[0].clone();
    assert_eq!(request.tool_name, "Write");
    let minted = crate::fold::decide_approval(&request, "allow", None)
        .expect("allow is the card's own choice");
    let sent = fixture_lines("approval-default.jsonl")
        .iter()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter_map(|line| line.get("frame").cloned())
        .find(|frame| {
            frame
                .get("response")
                .and_then(|response| response.get("request_id"))
                .and_then(serde_json::Value::as_str)
                == Some(request.request_id.as_str())
        })
        .expect("the capture answered this request");
    let minted_value: serde_json::Value =
        serde_json::from_str(&minted).expect("the minted answer is JSON");
    assert_eq!(&minted_value, &sent, "the decision matches the live answer");
    let approvals: Vec<Block> = ask_deltas
        .iter()
        .filter_map(|delta| match delta {
            Delta::BlockAdded { block: card @ Block::Approval { .. }, .. } => {
                Some(card.clone())
            }
            _ => None,
        })
        .collect();
    assert_eq!(approvals.len(), 1, "one asked approval, one card");
    match &approvals[0] {
        Block::Approval { tool, state, choices, command, reason, cwd, body_kind, changes, .. } => {
            assert_eq!(tool, "Write");
            assert_eq!(*body_kind, ApprovalBodyKind::FileWrite, "a Write ask reads as a file write");
            assert_eq!(*state, ApprovalState::Pending);
            assert!(
                choices.iter().any(|choice| choice.id == "allow")
                    && choices.iter().any(|choice| choice.id == "deny"),
                "the card's own choices"
            );
            // The Write face names the path and carries the content —
            // never the raw input JSON, never a wire id — and where it
            // would run.
            assert_eq!(command, "/tmp/w4b/outside-claude.txt", "the path, not JSON");
            assert!(changes[0].hunks[0].lines.iter().any(|line| line.text.contains("APPROVED")), "the content: {changes:?}");
            assert!(!reason.contains("toolu_"), "no wire ids: {reason}");
            assert!(!reason.contains('{'), "no raw JSON: {reason}");
            assert!(!cwd.is_empty(), "the card names where the tool would run");
        }
        other => panic!("an approval card, got {other:?}"),
    }
    // The press itself settles nothing: take the decision, then run
    // the rest of the capture — the write's result settles the card.
    fold.take_approval(&request.request_id).expect("the ask is answerable");
    let mut rest = Vec::new();
    for line in &lines[asked_at..] {
        rest.extend(fold.apply(&decode_line(line).expect("decodes")));
    }
    assert!(
        rest.iter().any(|delta| matches!(
            delta,
            Delta::BlockUpdated { block: Block::Approval { state: ApprovalState::AllowedOnce { .. }, .. }, .. }
        )),
        "the write's result settles the decided card to allowed"
    );
    assert!(fold.pending_approvals().is_empty(), "nothing waits after the run");
    let write_done = rest
        .iter()
        .filter_map(|delta| match delta {
            Delta::BlockUpdated { block, .. } => Some(block),
            _ => None,
        })
        .chain(tool_updates(&rest).iter())
        .any(|block| matches!(
            block,
            Block::ToolCall {
                kind: ToolKind::Write, status: ToolStatus::Success, diff_stat: Some(_), ..
            }
        ));
    assert!(write_done, "the allowed write completed with its chip");
}

/// `image.jsonl`: the echoed image part folds into the user turn as
/// an image attachment, and the turn answers what it saw.
#[test]
fn image_fixture_accepts_image_part_on_user_turn() {
    let (_, deltas) = replay("image.jsonl");
    let users = user_turns(&deltas);
    assert_eq!(users.len(), 1);
    assert!(users[0].0.contains("three words"), "the prompt text: {}", users[0].0);
    let attachments: Vec<Attachment> = deltas
        .iter()
        .filter_map(|delta| match delta {
            Delta::TurnStarted { turn: Turn::User { attachments, .. } } => {
                Some(attachments.clone())
            }
            _ => None,
        })
        .flatten()
        .collect();
    assert_eq!(attachments.len(), 1, "the attached PNG rides the turn");
    assert_eq!(attachments[0].name, "image-1");
    assert!(matches!(attachments[0].kind, AttachmentKind::Image));
    let rendered: Vec<&str> = deltas
        .iter()
        .filter_map(|delta| match delta {
            Delta::BlockAdded { block, .. } => text_of(block),
            _ => None,
        })
        .collect();
    assert!(
        rendered.iter().any(|text| text.contains("Bright green square")),
        "the turn saw the image: {rendered:?}"
    );
}

/// THE AGREEMENT TEST. `partial.jsonl` carries both lanes (deltas plus
/// `assistant` repeats); `basic.jsonl` carries only `assistant`. Folding
/// `partial.jsonl` with its `stream_event` lines stripped must yield
/// deltas identical to folding it whole — the ignored lane changes
/// nothing — and `basic.jsonl` must fold to its complete message through
/// the same lane. That is "agree modulo streaming granularity": the two
/// lanes describe the same content, and the fold renders it once.
#[test]
fn partial_and_basic_agree_modulo_streaming_granularity() {
    let partial = fixture_lines("partial.jsonl");
    let (whole_fold, whole) = fold_lines(&partial);
    let stripped: Vec<String> = partial
        .iter()
        .filter(|line| {
            serde_json::from_str::<serde_json::Value>(line)
                .ok()
                .and_then(|value| {
                    value.get("type").and_then(serde_json::Value::as_str).map(str::to_owned)
                })
                .as_deref()
                != Some("stream_event")
        })
        .cloned()
        .collect();
    assert!(
        stripped.len() < partial.len(),
        "partial.jsonl must actually contain stream_event lines"
    );
    let (stripped_fold, _) = fold_lines(&stripped);
    // The stream lane changes how the transcript GROWS (a text block is
    // streamed, then replaced by its complete block), never what it ENDS as.
    assert_eq!(
        serde_json::to_value(whole_fold.builder.session()).expect("session serializes"),
        serde_json::to_value(stripped_fold.builder.session()).expect("session serializes"),
        "the stream_event lane must not change the finished transcript"
    );
    assert!(
        whole.iter().any(|delta| matches!(delta, Delta::BlockAdded { block: Block::Text { streaming: true, .. }, .. })),
        "the answer's text is streamed while it is written"
    );
    assert!(whole.iter().any(|delta| matches!(delta, Delta::TextDelta { text, .. } if !text.is_empty())));
    assert!(!whole.iter().any(|delta| matches!(delta, Delta::BlockUpdated { block: Block::Text { streaming: true, .. }, .. })));
    assert!(
        whole_fold.builder.session().turns.iter().flat_map(|turn| turn.blocks()).all(|block| !matches!(block, Block::Text { streaming: true, .. })),
        "no block is left streaming once the turn ended"
    );

    let (_, basic) = fold_lines(&fixture_lines("basic.jsonl"));
    let texts: Vec<&str> = basic
        .iter()
        .filter_map(|delta| match delta {
            Delta::BlockAdded { block, .. } => text_of(block),
            _ => None,
        })
        .collect();
    assert_eq!(texts, ["PROBE_OK"], "basic renders its whole message, no deltas needed");
    for delta in &basic {
        if let Delta::BlockAdded { block: Block::Text { streaming, .. }, .. } = delta {
            assert!(!streaming, "assistant-lane blocks are complete, never streaming");
        }
    }
}

/// NO DOUBLE RENDER. Every `assistant` frame's content appears exactly
/// once in the folded transcript, although `stream_event` frames
/// describe the same content a second time. Redacted (empty) thinking
/// folds to no block at all, so those holes leave the count.
#[test]
fn partial_renders_each_assistant_message_exactly_once() {
    let partial = fixture_lines("partial.jsonl");
    let is_empty_thinking = |block: &serde_json::Value| {
        block.get("type").and_then(|kind| kind.as_str()) == Some("thinking")
            && block.get("thinking").and_then(|text| text.as_str()).is_some_and(|text| text.trim().is_empty())
    };
    let assistant_blocks: usize = partial
        .iter()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|value| {
            value.get("type").and_then(serde_json::Value::as_str) == Some("assistant")
        })
        .map(|value| {
            value
                .get("message")
                .and_then(|message| message.get("content"))
                .and_then(serde_json::Value::as_array)
                .map(|content| content.iter().filter(|block| !is_empty_thinking(block)).count())
                .unwrap_or(0)
        })
        .sum();
    let (_, deltas) = fold_lines(&partial);
    // A streamed text block is added empty and grows; it is the SAME block
    // the complete one replaces, so it is not an extra render.
    let added = deltas
        .iter()
        .filter(|d| matches!(d, Delta::BlockAdded { .. }) && !matches!(d, Delta::BlockAdded { block: Block::Text { streaming: true, .. }, .. }))
        .count();
    let streamed = deltas.iter().filter(|d| matches!(d, Delta::BlockAdded { block: Block::Text { streaming: true, .. }, .. })).count();
    assert_eq!(
        added + streamed, assistant_blocks,
        "one rendered block per assistant content block (a streamed text block IS its complete block) — no lane doubles it"
    );
    let (final_fold, _) = fold_lines(&partial);
    let finished_texts = final_fold.builder.session().turns.iter().flat_map(|turn| turn.blocks()).filter(|block| matches!(block, Block::Text { text, .. } if text == "DONE")).count();
    assert_eq!(finished_texts, 1, "the DONE message is in the finished transcript once");

    let dones = deltas
        .iter()
        .filter(|delta| match delta {
            // Streamed first, then completed in place: one finished block.
            Delta::BlockUpdated { block: Block::Text { text, streaming: false }, .. } => text == "DONE",
            Delta::BlockAdded { block: Block::Text { text, streaming: false }, .. } => text == "DONE",
            _ => false,
        })
        .count();
    assert_eq!(dones, 1, "the DONE message renders exactly once");
    let bashes = deltas
        .iter()
        .filter(|delta| {
            matches!(
                delta,
                Delta::BlockAdded {
                    block: Block::ToolCall { kind: ToolKind::Shell, .. },
                    ..
                }
            )
        })
        .count();
    assert_eq!(bashes, 1, "the Bash call renders exactly once");
}

#[test]
fn tool_results_complete_their_cards() {
    let (_, deltas) = fold_lines(&fixture_lines("partial.jsonl"));
    let completed = deltas
        .iter()
        .filter(|delta| {
            matches!(
                delta,
                Delta::BlockUpdated {
                    block: Block::ToolCall { status: ToolStatus::Success, .. },
                    ..
                }
            )
        })
        .count();
    assert_eq!(completed, 1, "the Bash result completes its card");
    let outputs: Vec<String> = deltas
        .iter()
        .filter_map(|delta| match delta {
            Delta::BlockUpdated {
                block:
                    Block::ToolCall {
                        body: ToolBody::Shell { output_lines, .. },
                        ..
                    },
                ..
            } => Some(output_lines.join("\n")),
            _ => None,
        })
        .collect();
    // docs/90 7.7: the card is up from the call's block start and
    // redrawn as its input streams (no output yet); the result fills it.
    assert_eq!(outputs.last().map(String::as_str), Some("HELLO_FROM_TOOL"));
    assert!(outputs[..outputs.len() - 1].iter().all(String::is_empty), "{outputs:?}");
}

/// docs/90 7.7: a long Write shows as it is written — its card
/// is up (running) at the block's start, names its file as soon as the
/// path has streamed and counts the lines written so far — and the
/// complete block replaces that card in place (one card, never two).
#[test]
fn a_streaming_write_shows_its_file_and_lines_as_they_arrive() {
    let event = |event: serde_json::Value| {
        serde_json::json!({"type": "stream_event", "event": event, "session_id": "s", "parent_tool_use_id": null, "uuid": "u"}).to_string()
    };
    let piece = |json: &str| event(serde_json::json!({"type": "content_block_delta", "index": 1, "delta": {"type": "input_json_delta", "partial_json": json}}));
    let lines = [
        event(serde_json::json!({"type": "message_start", "message": {"id": "msg-w"}})),
        event(serde_json::json!({"type": "content_block_start", "index": 1, "content_block": {"type": "tool_use", "id": "toolu_w", "name": "Write", "input": {}}})),
        piece("{\"file_path\": \"/w/essay"),
        piece(".md\", \"content\": \"# Calm\\n\\nInterfaces"),
        piece(" that wait.\\nThird line"),
        piece("\\u00e9\"}"),
    ];
    let mut fold = ClaudeFold::new();
    fold.set_live(true);
    let mut seen: Vec<(bool, String, ToolStatus, Option<u64>)> = Vec::new();
    for line in &lines {
        for delta in fold.apply(&decode_line(line).expect("decodes")) {
            match delta {
                Delta::BlockAdded { block: Block::ToolCall { target, status, diff_stat, .. }, .. } => seen.push((true, target, status, diff_stat.map(|stat| stat.added))),
                Delta::BlockUpdated { block: Block::ToolCall { target, status, diff_stat, .. }, .. } => seen.push((false, target, status, diff_stat.map(|stat| stat.added))),
                _ => {}
            }
        }
    }
    assert!(seen[0].0, "the card is up at the block's start: {seen:?}");
    assert_eq!(seen[0].2, ToolStatus::Running);
    let last = seen.last().expect("redrawn as it streams");
    assert_eq!((last.1.as_str(), last.3), ("/w/essay.md", Some(4)), "the file and the lines written so far: {seen:?}");
    assert!(seen.iter().any(|row| row.1 == "/w/essay.md" && row.3 == Some(3)), "it grows: {seen:?}");
    let complete = serde_json::json!({
        "type": "assistant",
        "message": {"id": "msg-w", "content": [{"type": "tool_use", "id": "toolu_w", "name": "Write", "input": {"file_path": "/w/essay.md", "content": "# Calm\n\nInterfaces that wait.\nThird line"}}]},
        "session_id": "s", "uuid": "u-w", "parent_tool_use_id": null,
    })
    .to_string();
    let done = fold.apply(&decode_line(&complete).expect("decodes"));
    assert!(!done.iter().any(|delta| matches!(delta, Delta::BlockAdded { block: Block::ToolCall { .. }, .. })), "the complete block replaces the card: {done:?}");
    assert!(done.iter().any(|delta| matches!(delta, Delta::BlockUpdated { block: Block::ToolCall { target, .. }, .. } if target == "/w/essay.md")));
    assert_eq!(fold.builder.session().turns.iter().map(|turn| turn.blocks().len()).sum::<usize>(), 1, "one card");
}

#[test]
fn a_partial_tool_input_reads_what_has_closed_so_far() {
    let (fields, open) = partial_input(r#"{"file_path": "/a\"b.md", "replace_all": false, "edits": [{"x": "}"}], "content": "one\ntw"#);
    assert_eq!(fields.get("file_path").and_then(serde_json::Value::as_str), Some("/a\"b.md"));
    assert_eq!(fields.len(), 1, "only closed strings: {fields:?}");
    assert_eq!(open, Some(("content".to_owned(), "one\ntw".to_owned())));
    assert_eq!(partial_input("").0.len(), 0);
    assert_eq!(partial_input("{\"comm").0.len(), 0);
}

/// docs/90 7.9: Baaz's own `browser_screenshot` folds into a
/// Browser card — running "Take a screenshot", then "Took a screenshot"
/// with the kept picture in it, named by its file — never a collapsed
/// "baaz · browser_screenshot" row.
#[test]
fn a_baaz_screenshot_is_a_browser_card_with_the_picture() {
    screenshot_card_on_claude("browser_screenshot", "/state/agent-shots/s/shot-01.png");
}

/// A `desktop_screenshot` (another app's window) folds into the same card
/// with its kept picture, as a browser shot does.
#[test]
fn a_desktop_screenshot_is_the_same_card_with_the_picture() {
    screenshot_card_on_claude("desktop_screenshot", "/state/desktop-runs/s/shot-03.jpg");
}

fn screenshot_card_on_claude(tool: &str, path: &str) {
    let file = path.rsplit('/').next().expect("a file");
    let call = serde_json::json!({
        "type": "assistant",
        "message": {"id": "msg-shot", "content": [{"type": "tool_use", "id": "toolu_shot", "name": format!("mcp__baaz__{tool}"), "input": {}}]},
        "session_id": "s", "uuid": "u-shot", "parent_tool_use_id": null,
    })
    .to_string();
    let text = format!("{}{path}. {}", mcp_bridge::browser::SCREENSHOT_SAVED, mcp_bridge::browser::SCREENSHOT_SHOWN);
    let result = serde_json::json!({
        "type": "user",
        "message": {"content": [{"type": "tool_result", "tool_use_id": "toolu_shot", "content": [
            {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "iVBORw0KGgo="}},
            {"type": "text", "text": text},
        ]}]},
        "session_id": "s", "uuid": "u-res", "parent_tool_use_id": null,
    })
    .to_string();
    let (_, deltas) = fold_lines(&[call, result]);
    let cards: Vec<(String, String, ToolStatus, ToolBody)> = deltas
        .iter()
        .filter_map(|delta| match delta {
            Delta::BlockAdded { block, .. } | Delta::BlockUpdated { block, .. } => match block {
                Block::ToolCall { kind: ToolKind::Browser, verb, target, status, body, .. } => Some((verb.clone(), target.clone(), *status, body.clone())),
                Block::ToolCall { kind, .. } => panic!("a Browser card, not {kind:?}"),
                _ => None,
            },
            _ => None,
        })
        .collect();
    assert_eq!(cards.first().map(|card| (card.0.as_str(), card.2)), Some(("Take a screenshot", ToolStatus::Running)));
    let (verb, target, status, body) = cards.last().expect("settled");
    assert_eq!((verb.as_str(), target.as_str(), *status), ("Took a screenshot", file, ToolStatus::Success));
    assert_eq!(body, &ToolBody::Browser { action: String::new(), screenshot: Some(path.to_owned()), caption: None });
}

#[test]
fn mcp_tool_names_split_into_server_and_tool() {
    let (_, deltas) = fold_lines(&fixture_lines("mcp.jsonl"));
    let mut mcps = Vec::new();
    for delta in &deltas {
        if let Delta::BlockAdded {
            block: Block::ToolCall { kind: ToolKind::Mcp { server, tool }, .. },
            ..
        } = delta
        {
            mcps.push(format!("{server}::{tool}"));
        }
    }
    assert_eq!(mcps, ["baazprobe::baaz_ping"]);
    // B12: ToolSearch is a one-line search card (header names the
    // query), never the generic dump.
    let searches = deltas
        .iter()
        .filter(|delta| matches!(
            delta,
            Delta::BlockAdded { block: Block::ToolCall { kind: ToolKind::Search, .. }, .. }
        ))
        .count();
    assert_eq!(searches, 1);
}

/// docs/90 6.7: a `delegate` whose input the model wrote as
/// broken JSON (the CLI's `__unparsedToolInput` stand-in, refused with
/// an InputValidationError) draws as one plain sentence, never the raw
/// key or the broken brief.
#[test]
fn a_call_with_broken_json_input_reads_as_a_sentence_not_its_raw_input() {
    let session = "unparsed-1";
    let raw = "{\"provider\": \"codex\", \"task\": \"Add a \\\"D";
    let lines = vec![
        serde_json::json!({
            "type": "assistant",
            "message": {
                "model": "m", "id": "msg_1", "type": "message", "role": "assistant",
                "content": [{
                    "type": "tool_use", "id": "toolu_bad1",
                    "name": "mcp__baaz__delegate",
                    "input": {"__unparsedToolInput": {"raw": raw, "len": 4096}},
                }],
            },
            "parent_tool_use_id": null, "session_id": session,
            "uuid": "u-1", "timestamp": "2026-12-01T00:00:00.000Z", "request_id": "req_1",
        })
        .to_string(),
        serde_json::json!({
            "type": "user",
            "message": {"role": "user", "content": [{
                "type": "tool_result", "tool_use_id": "toolu_bad1", "is_error": true,
                "content": "<tool_use_error>InputValidationError: mcp__baaz__delegate was called with input that could not be parsed as JSON</tool_use_error>",
            }]},
            "parent_tool_use_id": null, "session_id": session,
            "uuid": "u-2", "timestamp": "2026-12-01T00:00:01.000Z",
        })
        .to_string(),
    ];
    let (_, deltas) = fold_lines(&lines);
    let cards: Vec<(String, Vec<(String, String)>)> = deltas
        .iter()
        .filter_map(|delta| match delta {
            Delta::BlockAdded { block: Block::ToolCall { target, body: ToolBody::Mcp { params, .. }, .. }, .. }
            | Delta::BlockUpdated { block: Block::ToolCall { target, body: ToolBody::Mcp { params, .. }, .. }, .. } => Some((target.clone(), params.clone())),
            _ => None,
        })
        .collect();
    assert!(!cards.is_empty(), "{deltas:#?}");
    for (target, params) in &cards {
        assert_eq!(target, UNPARSED_TITLE);
        assert!(params.is_empty(), "no raw input: {params:?}");
    }
    assert!(unparsed_input(&serde_json::json!({"__unparsedToolInput": {"raw": "x", "len": 1}})));
    assert!(!unparsed_input(&serde_json::json!({"task": "x"})), "a real input is not");
}

/// A `terminal_run` tool_use opens a shell card naming the command —
/// never the raw `mcp__baaz__terminal_run` request — and its result
/// completes it to "Ran in terminal · command · tab" with the run's
/// output, exit and duration (D51).
#[test]
fn a_baaz_terminal_run_folds_to_a_shell_card_not_raw_json() {
    let session = "terminal-1";
    let lines = vec![
        serde_json::json!({
            "type": "assistant",
            "message": {
                "model": "m", "id": "msg_1", "type": "message", "role": "assistant",
                "content": [{
                    "type": "tool_use", "id": "toolu_term1",
                    "name": "mcp__baaz__terminal_run",
                    "input": {"command": "echo hi", "tab": "auto", "wait": "exit"},
                }],
            },
            "parent_tool_use_id": null, "session_id": session,
            "uuid": "u-1", "timestamp": "2026-09-27T00:00:00.000Z", "request_id": "req_1",
        })
        .to_string(),
        serde_json::json!({
            "type": "user",
            "message": {
                "role": "user",
                "content": [{
                    "type": "tool_result", "tool_use_id": "toolu_term1",
                    "content": [{
                        "type": "text",
                        "text": "{\"tab\":\"t1\",\"block\":\"t1:0\",\"status\":\"exited\",\"exit_code\":0,\"duration_ms\":42,\"output\":\"hi\\n\",\"truncated_bytes\":0,\"cursor\":\"c:9\"}",
                    }],
                }],
            },
            "parent_tool_use_id": null, "session_id": session,
            "uuid": "u-2", "timestamp": "2026-09-27T00:00:01.000Z",
        })
        .to_string(),
    ];
    let (_, deltas) = fold_lines(&lines);
    let opened = deltas
        .iter()
        .filter_map(|delta| match delta {
            Delta::BlockAdded { block: Block::ToolCall { kind, verb, target, status, .. }, .. } => {
                Some((kind.clone(), verb.clone(), target.clone(), *status))
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        opened,
        [(
            ToolKind::Shell,
            TERMINAL_RUNNING_VERB.to_owned(),
            "echo hi".to_owned(),
            ToolStatus::Running
        )],
        "the terminal call opens as a running shell card naming the command"
    );
    let completed = deltas
        .iter()
        .filter_map(|delta| match delta {
            Delta::BlockUpdated { block: Block::ToolCall { verb, target, status, duration_ms, body, .. }, .. } => {
                Some((verb.clone(), target.clone(), *status, *duration_ms, body.clone()))
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(completed.len(), 1, "the result completes the card");
    let (verb, target, status, duration_ms, body) = &completed[0];
    assert_eq!(verb, TERMINAL_RAN_VERB);
    assert_eq!(target, "echo hi · t1", "the command plus the tab label");
    assert_eq!(*status, ToolStatus::Success);
    assert_eq!(*duration_ms, Some(42));
    match body {
        ToolBody::Shell { output_lines, exit_code, live } => {
            assert_eq!(output_lines, &["hi".to_owned()]);
            assert_eq!(*exit_code, Some(0));
            assert!(!live);
        }
        body => panic!("a shell body, not {body:?}"),
    }
}

/// Q1: on the live fold a `tool_use` followed by its result completes
/// to a card with a measured `duration_ms`; the replay fold keeps
/// the filed `None`, so reopened history reads as it was.
#[test]
fn live_tool_result_carries_a_measured_duration() {
    let session = "q1-duration";
    let lines = vec![
        serde_json::json!({
            "type": "assistant",
            "message": {
                "model": "m", "id": "msg_1", "type": "message", "role": "assistant",
                "content": [{
                    "type": "tool_use", "id": "toolu_q1",
                    "name": "Bash",
                    "input": {"command": "cargo test"},
                }],
            },
            "parent_tool_use_id": null, "session_id": session,
            "uuid": "u-1", "timestamp": "2026-09-27T00:00:00.000Z", "request_id": "req_1",
        })
        .to_string(),
        serde_json::json!({
            "type": "user",
            "message": {
                "role": "user",
                "content": [{
                    "type": "tool_result", "tool_use_id": "toolu_q1",
                    "content": [{"type": "text", "text": "ok"}],
                }],
            },
            "parent_tool_use_id": null, "session_id": session,
            "uuid": "u-2", "timestamp": "2026-09-27T00:00:01.000Z",
        })
        .to_string(),
    ];
    let (_, live) = live_fold_lines(&lines);
    let completed = live
        .iter()
        .filter_map(|delta| match delta {
            Delta::BlockUpdated { block: Block::ToolCall { duration_ms, .. }, .. } => {
                Some(*duration_ms)
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(completed.len(), 1, "the result completes the card");
    assert!(completed[0].is_some(), "live measures the call: {completed:?}");
    let (_, replayed) = fold_lines(&lines);
    let completed = replayed
        .iter()
        .filter_map(|delta| match delta {
            Delta::BlockUpdated { block: Block::ToolCall { duration_ms, .. }, .. } => {
                Some(*duration_ms)
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(completed, [None], "replay keeps the filed None: {completed:?}");
}

/// Q1b: an approved command's measured `duration_ms` excludes the
/// approval wait — the run starts at the decision, not at the
/// `tool_use`. A command approved after 3 minutes reads seconds,
/// never "3m 2s".
#[test]
fn approved_commands_measure_from_the_decision() {
    let session = "q1b-approval-duration";
    let tool_use = serde_json::json!({
        "type": "assistant",
        "message": {
            "model": "m", "id": "msg_1", "type": "message", "role": "assistant",
            "content": [{
                "type": "tool_use", "id": "toolu_q1b",
                "name": "Bash",
                "input": {"command": "sleep 2"},
            }],
        },
        "parent_tool_use_id": null, "session_id": session,
        "uuid": "u-1", "timestamp": "2026-09-27T00:00:00.000Z", "request_id": "req_1",
    })
    .to_string();
    let result = serde_json::json!({
        "type": "user",
        "message": {
            "role": "user",
            "content": [{
                "type": "tool_result", "tool_use_id": "toolu_q1b",
                "content": [{"type": "text", "text": "ok"}],
            }],
        },
        "parent_tool_use_id": null, "session_id": session,
        "uuid": "u-2", "timestamp": "2026-09-27T00:03:02.000Z",
    })
    .to_string();
    let mut fold = ClaudeFold::new();
    fold.set_live(true);
    fold.apply(&decode_line(&tool_use).expect("decodes"));
    // The person takes 3 minutes to approve: the card waited that long.
    fold.tools.get_mut("toolu_q1b").expect("the tool_use cards").started =
        std::time::Instant::now()
            .checked_sub(std::time::Duration::from_secs(180))
            .expect("backdates");
    fold.apply(&Frame::ControlRequest(ApprovalRequest {
        request_id: "req-q1b".to_owned(),
        tool_name: "Bash".to_owned(),
        display_name: "Bash".to_owned(),
        mcp_server: None,
        input: serde_json::json!({"command": "sleep 2"}),
        description: String::new(),
        decision_reason: String::new(),
        tool_use_id: "toolu_q1b".to_owned(),
        suggestions: Vec::new(),
    }));
    fold.take_approval("req-q1b").expect("answerable");
    let settled = fold.apply(&decode_line(&result).expect("decodes"));
    let durations = settled
        .iter()
        .filter_map(|delta| match delta {
            Delta::BlockUpdated { block: Block::ToolCall { duration_ms, .. }, .. } => {
                Some(*duration_ms)
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(durations.len(), 1, "the result completes the card");
    let measured = durations[0].expect("live measures the call");
    assert!(measured < 60_000, "the 3-minute wait is excluded, got {measured} ms");
    assert!(
        settled.iter().any(|delta| matches!(
            delta,
            Delta::BlockUpdated { block: Block::Approval { state: ApprovalState::AllowedOnce { .. }, .. }, .. }
        )),
        "the result still settles the decided card to allowed"
    );
}

/// Q1: a live assistant turn starts stamped (its rows tick from
/// there); a replayed turn keeps `None`, as today.
#[test]
fn live_turns_start_stamped_while_replays_stay_unstamped() {
    let line = serde_json::json!({
        "type": "assistant",
        "message": {
            "model": "m", "id": "msg_live", "type": "message", "role": "assistant",
            "content": [{"type": "text", "text": "hi"}],
        },
        "parent_tool_use_id": null, "session_id": "q1-stamp",
        "uuid": "u-1", "timestamp": "2026-09-27T00:00:00.000Z", "request_id": "req_1",
    })
    .to_string();
    let (_, live) = live_fold_lines(std::slice::from_ref(&line));
    let stamped = live
        .iter()
        .filter_map(|delta| match delta {
            Delta::TurnStarted { turn: Turn::Assistant { timestamp, .. } } => Some(*timestamp),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(stamped.len(), 1, "the turn announces once");
    assert!(stamped[0].is_some(), "live stamps the turn start: {stamped:?}");
    let (_, replayed) = fold_lines(&[line]);
    let stamped = replayed
        .iter()
        .filter_map(|delta| match delta {
            Delta::TurnStarted { turn: Turn::Assistant { timestamp, .. } } => Some(*timestamp),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(stamped, [None], "replay keeps None: {stamped:?}");
}

/// docs/90 2.10: Claude asks for two Bash calls at once. Each
/// `can_use_tool` request gets its own pending card, in arrival order,
/// and neither gated row reads Running while it waits.
#[test]
fn two_parked_permission_requests_each_get_a_card() {
    let tool_use = |id: &str, command: &str| {
        serde_json::json!({
            "type": "assistant",
            "message": {"id": "msg-two", "content": [{
                "type": "tool_use", "id": id, "name": "Bash",
                "input": {"command": command, "description": command},
            }]},
            "session_id": "s", "uuid": format!("u-{id}"), "parent_tool_use_id": null,
        })
        .to_string()
    };
    let ask = |request: &str, id: &str, command: &str| {
        serde_json::json!({
            "type": "control_request",
            "request_id": request,
            "request": {
                "subtype": "can_use_tool", "tool_name": "Bash",
                "input": {"command": command, "description": command},
                "permission_suggestions": [], "tool_use_id": id,
            },
        })
        .to_string()
    };
    let lines = vec![
        tool_use("toolu_a", "cat plugins.json"),
        tool_use("toolu_b", "git fetch"),
        ask("req_a", "toolu_a", "cat plugins.json"),
        ask("req_b", "toolu_b", "git fetch"),
    ];
    let (fold, deltas) = live_fold_lines(&lines);
    let pending: Vec<&str> = fold.pending_approvals().iter().map(|r| r.request_id.as_str()).collect();
    assert_eq!(pending, ["req_a", "req_b"], "both wait, in arrival order");
    let cards: Vec<&str> = deltas
        .iter()
        .filter_map(|delta| match delta {
            Delta::BlockAdded { block: Block::Approval { id, state: ApprovalState::Pending, .. }, .. } => Some(id.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(cards, ["req_a", "req_b"], "one card each, in arrival order: {deltas:?}");
    for id in ["toolu_a", "toolu_b"] {
        let last = deltas.iter().rev().find_map(|delta| match delta {
            Delta::BlockAdded { block: Block::ToolCall { id: tool, status, .. }, .. }
            | Delta::BlockUpdated { block: Block::ToolCall { id: tool, status, .. }, .. }
                if tool == id =>
            {
                Some(*status)
            }
            _ => None,
        });
        assert_eq!(last, Some(ToolStatus::Pending), "{id} waits, never Running");
    }
}

/// docs/90 2.10 (as recorded): Claude asked for two Bash calls at
/// once and parked only the first — the CLI asks for a call that is not
/// safe to run alongside another only after the one before it is
/// answered. The second call waits behind the person's answer, so its
/// row reads waiting (Pending), never Running; when the first call's
/// result comes back it runs, or asks for itself with its own card.
#[test]
fn a_call_queued_behind_a_parked_ask_reads_waiting() {
    let tool_use = |id: &str, command: &str| {
        serde_json::json!({
            "type": "assistant",
            "message": {"id": "msg-two", "content": [{
                "type": "tool_use", "id": id, "name": "Bash",
                "input": {"command": command, "description": command},
            }]},
            "session_id": "s", "uuid": format!("u-{id}"), "parent_tool_use_id": null,
        })
        .to_string()
    };
    let ask = |request: &str, id: &str, command: &str| {
        serde_json::json!({
            "type": "control_request",
            "request_id": request,
            "request": {
                "subtype": "can_use_tool", "tool_name": "Bash",
                "input": {"command": command, "description": command},
                "permission_suggestions": [], "tool_use_id": id,
            },
        })
        .to_string()
    };
    let result = |id: &str| {
        serde_json::json!({
            "type": "user",
            "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": id, "content": "ok"}]},
            "session_id": "s", "uuid": format!("r-{id}"), "parent_tool_use_id": null,
        })
        .to_string()
    };
    let status_of = |deltas: &[Delta], id: &str| {
        deltas.iter().rev().find_map(|delta| match delta {
            Delta::BlockAdded { block: Block::ToolCall { id: tool, status, .. }, .. }
            | Delta::BlockUpdated { block: Block::ToolCall { id: tool, status, .. }, .. }
                if tool == id =>
            {
                Some(*status)
            }
            _ => None,
        })
    };
    let lines = vec![
        tool_use("toolu_a", "cat plugins.json"),
        tool_use("toolu_b", "git fetch"),
        ask("req_a", "toolu_a", "cat plugins.json"),
    ];
    let (mut fold, mut deltas) = live_fold_lines(&lines);
    assert_eq!(status_of(&deltas, "toolu_a"), Some(ToolStatus::Pending), "the asked call waits on its card");
    assert_eq!(status_of(&deltas, "toolu_b"), Some(ToolStatus::Pending), "the queued call waits too, never Running");
    // A call that arrives while the ask is parked waits as well.
    deltas.extend(fold.apply(&decode_line(&tool_use("toolu_c", "ls")).expect("decodes")));
    assert_eq!(status_of(&deltas, "toolu_c"), Some(ToolStatus::Pending), "a later call waits behind the ask");
    // Answered: the first call's result comes back; the queued ones
    // are on their way again (they run, or ask for themselves).
    fold.take_approval("req_a").expect("the ask is answerable");
    let mut after = fold.apply(&decode_line(&result("toolu_a")).expect("decodes"));
    assert_eq!(status_of(&after, "toolu_b"), Some(ToolStatus::Running), "released once nothing waits on the person");
    assert_eq!(status_of(&after, "toolu_c"), Some(ToolStatus::Running));
    // The second asks for itself: its own card, its row waits again.
    after.extend(fold.apply(&decode_line(&ask("req_b", "toolu_b", "git fetch")).expect("decodes")));
    assert_eq!(status_of(&after, "toolu_b"), Some(ToolStatus::Pending));
    assert!(
        after.iter().any(|delta| matches!(delta, Delta::BlockAdded { block: Block::Approval { id, .. }, .. } if id == "req_b")),
        "its own card"
    );
}

/// The `terminal_run` approval asks with the command itself, never "baaz · Terminal Run (mcp__baaz__terminal_run)" (D51).
#[test]
fn a_terminal_run_approval_names_the_command() {
    let lines = vec![
        serde_json::json!({
            "type": "control_request",
            "request_id": "req_ask_1",
            "request": {
                "subtype": "can_use_tool",
                "tool_name": "mcp__baaz__terminal_run",
                "mcp_server": {"name": "baaz", "source": "dynamic"},
                "display_name": "Terminal Run",
                "input": {"command": "echo hi", "tab": "auto"},
                "permission_suggestions": [],
                "tool_use_id": "toolu_term1",
            },
        })
        .to_string(),
    ];
    let (fold, deltas) = fold_lines(&lines);
    assert_eq!(fold.pending_approvals().len(), 1, "the ask waits");
    let commands = deltas
        .iter()
        .filter_map(|delta| match delta {
            Delta::BlockAdded { block: Block::Approval { command, .. }, .. } => Some(command.clone()),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(commands, ["echo hi".to_owned()]);
}

#[test]
fn bidi_finishes_two_turns_with_costed_metas() {
    let (_, deltas) = fold_lines(&fixture_lines("bidi.jsonl"));
    let finished: Vec<&TurnMeta> = deltas
        .iter()
        .filter_map(|delta| match delta {
            Delta::TurnFinished { meta, .. } => Some(meta),
            _ => None,
        })
        .collect();
    assert_eq!(finished.len(), 2, "two result frames finish two turns");
    for meta in finished {
        assert!(meta.cost_usd > 0.0);
        assert!(meta.tokens_out > 0);
    }
}

/// Q2: the finished turn names the model that answered. The result's
/// `modelUsage` lists the Haiku sub-call first, but the assistant
/// message answered on Opus — so the turn's meta reads Opus, and the
/// session model is untouched by the result.
#[test]
fn finished_turn_names_the_answering_model_not_the_subcall() {
    let lines = [
        r#"{"type":"system","subtype":"init","session_id":"s","model":"opus","cwd":"/tmp","tools":[]}"#.to_owned(),
        r#"{"type":"assistant","session_id":"s","uuid":"u-1","message":{"id":"msg-1","model":"claude-opus-4-1-20250822","content":[{"type":"text","text":"done"}]}}"#.to_owned(),
        r#"{"type":"result","session_id":"s","result":"done","usage":{"input_tokens":10,"output_tokens":510},"total_cost_usd":0.01,"duration_ms":100,"model":null,"modelUsage":{"claude-haiku-4-5-20251001":{"inputTokens":5,"outputTokens":500},"claude-opus-4-1-20250822":{"inputTokens":5,"outputTokens":10}}}"#.to_owned(),
    ];
    let (fold, deltas) = fold_lines(&lines);
    let metas = finished_metas(&deltas);
    assert_eq!(metas.len(), 1, "one result finishes one turn");
    assert_eq!(metas[0].model, "claude-opus-4-1-20250822");
    assert_eq!(fold.model(), Some("opus"), "the result never rewrites the session model");
}

/// Q2b: a `<synthetic>` assistant message never becomes the turn
/// model. The message carries the placeholder while the result's
/// `modelUsage` names Opus — so the finished turn reads Opus, falling
/// back to the next source; with no result model at all it falls
/// further back to the session's init model.
#[test]
fn synthetic_message_model_falls_back_to_the_next_source() {
    let lines = [
        r#"{"type":"system","subtype":"init","session_id":"s","model":"opus","cwd":"/tmp","tools":[]}"#.to_owned(),
        r#"{"type":"assistant","session_id":"s","uuid":"u-1","message":{"id":"msg-1","model":"<synthetic>","content":[{"type":"text","text":"done"}]}}"#.to_owned(),
        r#"{"type":"result","session_id":"s","result":"done","usage":{"input_tokens":10,"output_tokens":10},"total_cost_usd":0.01,"duration_ms":100,"model":null,"modelUsage":{"claude-opus-4-1-20250822":{"inputTokens":5,"outputTokens":10}}}"#.to_owned(),
    ];
    let (fold, deltas) = fold_lines(&lines);
    let metas = finished_metas(&deltas);
    assert_eq!(metas.len(), 1, "one result finishes one turn");
    assert_eq!(
        metas[0].model, "claude-opus-4-1-20250822",
        "the placeholder never claims the turn, drew {:?}",
        metas[0].model
    );
    assert_eq!(fold.model(), Some("opus"), "the result never rewrites the session model");
    let lines = [
        r#"{"type":"system","subtype":"init","session_id":"s","model":"opus","cwd":"/tmp","tools":[]}"#.to_owned(),
        r#"{"type":"assistant","session_id":"s","uuid":"u-1","message":{"id":"msg-1","model":"<synthetic>","content":[{"type":"text","text":"done"}]}}"#.to_owned(),
        r#"{"type":"result","session_id":"s","result":"done","usage":{"input_tokens":10,"output_tokens":10},"total_cost_usd":0.01,"duration_ms":100}"#.to_owned(),
    ];
    let (_, deltas) = fold_lines(&lines);
    let metas = finished_metas(&deltas);
    assert_eq!(metas.len(), 1, "one result finishes one turn");
    assert_eq!(
        metas[0].model, "opus",
        "with no model anywhere the init model answers, drew {:?}",
        metas[0].model
    );
}

#[test]
fn pump_reader_is_the_shared_stream_path() {
    // The fixture tests must exercise the same code path the child
    // does: fold the file through `pump_reader` and compare against the
    // direct fold above.
    let path = format!("{}/../../fixtures/claude-code/partial.jsonl", env!("CARGO_MANIFEST_DIR"));
    let file = std::fs::File::open(path).expect("fixture reads");
    let mut fold = ClaudeFold::new();
    let mut events = Vec::new();
    pump_reader(std::io::BufReader::new(file), &mut fold, |event| events.push(event));
    let via_pump: Vec<Delta> = events
        .into_iter()
        .flat_map(|event| match event {
            ProviderEvent::Deltas { deltas, .. } => deltas,
            _ => Vec::new(),
        })
        .collect();
    let (_, direct) = fold_lines(&fixture_lines("partial.jsonl"));
    assert_eq!(via_pump, direct);
    // Every emitted event names the fixture's session.
    let file = std::fs::File::open(format!(
        "{}/../../fixtures/claude-code/partial.jsonl",
        env!("CARGO_MANIFEST_DIR")
    ))
    .expect("fixture reads");
    let mut fold = ClaudeFold::new();
    pump_reader(std::io::BufReader::new(file), &mut fold, |event| {
        if let ProviderEvent::Deltas { session_id, .. } = event {
            assert_eq!(session_id.as_deref(), Some("96b540fe-c0a9-4347-9106-d1eb0e88ac49"));
        }
    });
}

fn permission_child_lines() -> Vec<String> {
    let path = format!(
        "{}/../../fixtures/claude-code/permission.jsonl",
        env!("CARGO_MANIFEST_DIR")
    );
    std::fs::read_to_string(path)
        .expect("fixture reads")
        .lines()
        .filter_map(|line| {
            let value: serde_json::Value =
                serde_json::from_str(line).expect("fixture is JSON");
            // Host-sent envelope lines are answers, not child output.
            if value.get("_dir").is_some() { None } else { Some(line.to_owned()) }
        })
        .collect()
}

/// THE HANG TEST, fold half. Replaying the child's side of the fixture
/// must leave the permission request pending with a card on the
/// transcript: a reader that only folded `assistant`/`stream_event`
/// would leave nothing pending, and the child would wait forever.
/// Deciding moves the request off the answerable queue exactly once
/// without moving the card; the PONG result then settles the card to
/// allowed — decided never means resolved.
#[test]
fn permission_request_stays_pending_until_decided() {
    let lines = permission_child_lines();
    let asked_at = nth_control_request(&lines, 1).expect("the ask on the wire");
    let (mut fold, _) = fold_lines(&lines[..asked_at]);
    let request_id = {
        let pending = fold.pending_approvals();
        assert_eq!(pending.len(), 1, "the can_use_tool request must surface, not fold away");
        let request = &pending[0];
        assert_eq!(request.tool_name, "mcp__baaz__ping");
        assert_eq!(request.tool_use_id, "toolu_01CPKoR3sS6ZvHfqgQtJWZU5");
        request.request_id.clone()
    };
    // The card is on the transcript too: a pending approval, not prose.
    let (_, ask_deltas) = fold_lines(&lines[..asked_at]);
    let cards = ask_deltas
        .iter()
        .filter(|delta| {
            matches!(
                delta,
                Delta::BlockAdded {
                    block: Block::Approval { state: aui_protocol::ApprovalState::Pending, .. },
                    ..
                }
            )
        })
        .count();
    assert_eq!(cards, 1, "one pending approval card on the transcript");
    // Deciding takes it off the pending set exactly once — and moves
    // no card: the decision queues the answer line, nothing more.
    let taken = fold.take_approval(&request_id);
    assert!(taken.is_some());
    assert!(fold.pending_approvals().is_empty());
    assert!(fold.take_approval(&request_id).is_none());
    let mut settled = Vec::new();
    for line in &lines[asked_at..] {
        settled.extend(fold.apply(&decode_line(line).expect("decodes")));
    }
    assert!(
        settled.iter().any(|delta| matches!(
            delta,
            Delta::BlockUpdated { block: Block::Approval { state: ApprovalState::AllowedOnce { .. }, .. }, .. }
        )),
        "the PONG result settles the decided card to allowed: {settled:?}"
    );
    assert!(
        !settled.iter().any(|delta| matches!(
            delta,
            Delta::BlockAdded { block: Block::Approval { .. }, .. }
        )),
        "settling updates the card, never cards twice"
    );
}

/// Decisions are explicit and typed: allow and deny render their wire
/// lines, anything else is rejected with the offered choices named.
#[test]
fn decisions_are_explicit_allow_or_deny() {
    let lines = permission_child_lines();
    let asked_at = nth_control_request(&lines, 1).expect("the ask on the wire");
    let (fold, _) = fold_lines(&lines[..asked_at]);
    let request = fold.pending_approvals()[0].clone();
    let allow = decide_approval(&request, "allow", None).expect("allow decides");
    let written: serde_json::Value = serde_json::from_str(&allow).expect("encodes JSON");
    assert_eq!(
        written
            .get("response")
            .and_then(|response| response.get("response"))
            .and_then(|response| response.get("behavior"))
            .and_then(serde_json::Value::as_str),
        Some("allow")
    );
    // An empty reason (Deny, then Send with nothing typed) must never
    // reach the CLI as an empty message: the API rejects the empty error
    // tool_result and the turn dies with a 400.
    for blank in [Some(""), Some("   ")] {
        let line = decide_approval(&request, "deny", blank).expect("blank deny decides");
        let written: serde_json::Value = serde_json::from_str(&line).expect("encodes JSON");
        assert_eq!(
            written.pointer("/response/response/message").and_then(serde_json::Value::as_str),
            Some(crate::frame::DENY_WITHOUT_REASON)
        );
    }
    let deny = decide_approval(&request, "deny", Some("too risky")).expect("deny decides");
    let written: serde_json::Value = serde_json::from_str(&deny).expect("encodes JSON");
    assert_eq!(
        written
            .get("response")
            .and_then(|response| response.get("response"))
            .and_then(|response| response.get("message"))
            .and_then(serde_json::Value::as_str),
        Some("The user denied this tool call. They said: too risky")
    );
    let error = decide_approval(&request, "maybe", None).expect_err("no third choice");
    assert!(error.to_string().contains("allow"));
}

/// An unrecognised control subtype is recorded and carded — surfaced in
/// the transcript, never dropped, never panicked on.
#[test]
fn unknown_control_subtype_is_surfaced_not_dropped() {
    let mut fold = ClaudeFold::new();
    let frame = decode_line(
        r#"{"type":"control_request","request_id":"req-x","request":{"subtype":"frobnicate"}}"#,
    )
    .expect("decodes");
    let deltas = fold.apply(&frame);
    assert_eq!(fold.unknown_control(), &[("req-x".to_owned(), "frobnicate".to_owned())]);
    assert!(
        deltas.iter().any(|delta| matches!(
            delta,
            Delta::BlockAdded { block: Block::Generic { kind, .. }, .. }
            if kind.contains("frobnicate")
        )),
        "the unknown subtype must appear on the transcript: {deltas:?}"
    );
    // …and it never lands in the pending set: nothing known to decide.
    assert!(fold.pending_approvals().is_empty());
}

/// The permission turn's `result` frame finishes with the provider's
/// real cost in the footer meta — never the muse `0.0` literal.
#[test]
fn permission_turn_finishes_with_real_cost() {
    let (_, deltas) = fold_lines(&permission_child_lines());
    let metas: Vec<&TurnMeta> = deltas
        .iter()
        .filter_map(|delta| match delta {
            Delta::TurnFinished { meta, .. } => Some(meta),
            _ => None,
        })
        .collect();
    assert!(!metas.is_empty(), "the result frame finishes turns");
    let last = metas.last().expect("a finish");
    assert!(
        (last.cost_usd - 0.0188967).abs() < 1e-9,
        "real total_cost_usd in the meta: {}",
        last.cost_usd
    );
    // The PONG tool result still completes its MCP card.
    let pongs = deltas
        .iter()
        .filter(|delta| match delta {
            Delta::BlockUpdated {
                block:
                    Block::ToolCall {
                        body: ToolBody::Mcp { result_json, .. },
                        status: ToolStatus::Success,
                        ..
                    },
                ..
            } => result_json.contains("PONG"),
            _ => false,
        })
        .count();
    assert_eq!(pongs, 1, "the allowed tool's PONG completes its card");
}

/// A `result` carrying denials with no turn open still cards them: the
/// card opens its own turn rather than vanishing. Pinned to the real
/// deny capture — the refusal the owner actually saw — never a
/// hand-written literal whose names could drift off the wire.
#[test]
fn result_denials_card_when_no_turn_open() {
    let result_line = fixture_lines("permission-deny.jsonl")
        .iter()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|value| value.get("_dir").is_none())
        .find(|value| {
            value.get("type").and_then(serde_json::Value::as_str) == Some("result")
        })
        .expect("the deny fixture carries a child result frame")
        .to_string();
    let frame = decode_line(&result_line).expect("decodes");
    match &frame {
        crate::frame::Frame::TurnResult { permission_denials, total_cost_usd, .. } => {
            assert!(
                (total_cost_usd - 0.0696295).abs() < 1e-9,
                "real cost, not 0.0: {total_cost_usd}"
            );
            assert_eq!(
                permission_denials,
                &vec![crate::frame::PermissionDenial {
                    tool_name: "mcp__baaz__ping".into(),
                    tool_use_id: "toolu_01XqHeZeKksDmhf4miPM8P5C".into(),
                    tool_input: serde_json::json!({}),
                }]
            );
        }
        other => panic!("result must decode, got {other:?}"),
    }
    // No turn open: a bare result, the path the old code dropped.
    let mut fold = ClaudeFold::new();
    let deltas = fold.apply(&frame);
    assert!(
        deltas.iter().any(|delta| matches!(
            delta,
            Delta::BlockAdded { block: Block::Generic { kind, status, .. }, .. }
            if kind == "permission-denial" && status == "denied"
        )),
        "the denial must card even with no turn open: {deltas:?}"
    );
    // No wire ids in user-facing text: the card names the refused
    // tool, never its `toolu_…` id.
    assert!(
        deltas.iter().any(|delta| match delta {
            Delta::BlockAdded {
                block: Block::Generic { text, .. },
                ..
            } => text.contains("mcp__baaz__ping") && !text.contains("toolu_"),
            _ => false,
        }),
        "the card names the refused tool, never its id: {deltas:?}"
    );
    assert!(
        deltas.iter().any(|delta| matches!(delta, Delta::TurnStarted { .. })),
        "a synthetic turn opens so the card is never dangling: {deltas:?}"
    );
    assert!(
        deltas.iter().any(|delta| matches!(delta, Delta::TurnFinished { .. })),
        "the synthetic turn still finishes with its costed meta: {deltas:?}"
    );
}

/// An unknown control subtype is answerable: it queues for a decision,
/// the caller decides, a `control_response` line is minted, and the
/// claim runs exactly once.
#[test]
fn unknown_control_request_can_be_answered() {
    let mut fold = ClaudeFold::new();
    let frame = decode_line(
        r#"{"type":"control_request","request_id":"req-x","request":{"subtype":"frobnicate"}}"#,
    )
    .expect("decodes");
    let deltas = fold.apply(&frame);
    assert!(
        deltas.iter().any(|delta| matches!(
            delta,
            Delta::BlockAdded { block: Block::Generic { kind, .. }, .. }
            if kind.contains("frobnicate")
        )),
        "the unknown subtype must appear on the transcript: {deltas:?}"
    );
    assert_eq!(fold.pending_unknown().len(), 1, "the request must queue, not just card");
    assert_eq!(fold.pending_unknown()[0].request_id, "req-x");
    assert_eq!(fold.pending_unknown()[0].subtype, "frobnicate");
    let request = fold.take_unknown("req-x").expect("a received request is answerable");
    let line =
        decide_unknown_approval(&request, "deny", Some("no such tool")).expect("refusal mints");
    let written: serde_json::Value = serde_json::from_str(&line).expect("encodes JSON");
    assert_eq!(
        written
            .get("response")
            .and_then(|response| response.get("request_id"))
            .and_then(serde_json::Value::as_str),
        Some("req-x")
    );
    assert_eq!(
        written
            .get("response")
            .and_then(|response| response.get("response"))
            .and_then(|response| response.get("behavior"))
            .and_then(serde_json::Value::as_str),
        Some("deny")
    );
    assert_eq!(
        written
            .get("response")
            .and_then(|response| response.get("response"))
            .and_then(|response| response.get("message"))
            .and_then(serde_json::Value::as_str),
        Some("The user denied this tool call. They said: no such tool")
    );
    assert!(fold.take_unknown("req-x").is_none(), "claimed exactly once");
    assert!(fold.pending_unknown().is_empty());
    let error = decide_unknown_approval(&request, "maybe", None).expect_err("no third choice");
    assert!(error.to_string().contains("allow"));
}

/// W8 helpers: the assistant turns a replay opened, and how each one
/// finished.
fn assistant_ids(deltas: &[Delta]) -> Vec<&str> {
    deltas
        .iter()
        .filter_map(|delta| match delta {
            Delta::TurnStarted { turn: Turn::Assistant { id, .. } } => Some(id.as_str()),
            _ => None,
        })
        .collect()
}

fn finishes(deltas: &[Delta]) -> Vec<(&str, &TurnMeta)> {
    deltas
        .iter()
        .filter_map(|delta| match delta {
            Delta::TurnFinished { turn_id, meta } => Some((turn_id.as_str(), meta)),
            _ => None,
        })
        .collect()
}

/// The first `assistant` message id in a fixture: the turn id a
/// single-turn fold must open, live and on replay alike.
fn first_message_id(lines: &[String]) -> String {
    lines
        .iter()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|value| {
            value.get("type").and_then(serde_json::Value::as_str) == Some("assistant")
        })
        .filter_map(|value| {
            value
                .get("message")
                .and_then(|message| message.get("id"))
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
        })
        .next()
        .expect("the fixture carries an assistant message")
}

/// The `result` frames in a fixture, in order, as the totals the fold
/// must report exactly once per turn: `(tokens_in, tokens_out,
/// reasoning, cost, model, duration_ms)`.
fn result_totals(lines: &[String]) -> Vec<(u64, u64, u64, f64, String, u64)> {
    lines
        .iter()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|value| {
            value.get("type").and_then(serde_json::Value::as_str) == Some("result")
        })
        .map(|value| {
            let usage = value.get("usage").cloned().unwrap_or(serde_json::Value::Null);
            let uint = |key: &str| usage.get(key).and_then(serde_json::Value::as_u64).unwrap_or(0);
            let tokens_in = uint("input_tokens")
                + uint("cache_read_input_tokens")
                + uint("cache_creation_input_tokens");
            let reasoning = usage
                .get("output_tokens_details")
                .and_then(|details| details.get("thinking_tokens"))
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0);
            let model = value
                .get("modelUsage")
                .and_then(serde_json::Value::as_object)
                .and_then(|usage| usage.keys().next().cloned())
                .unwrap_or_default();
            (
                tokens_in,
                uint("output_tokens"),
                reasoning,
                value.get("total_cost_usd").and_then(serde_json::Value::as_f64).unwrap_or(0.0),
                model,
                value.get("duration_ms").and_then(serde_json::Value::as_u64).unwrap_or(0),
            )
        })
        .collect()
}

/// W8, defect 1: one user turn is one assistant turn. Each
/// multi-message fixture opens exactly one assistant turn — keyed by
/// its first message — and finishes exactly that turn. Folding one
/// turn per message (the old arms) opens three on `edit.jsonl`.
#[test]
fn one_user_turn_is_one_assistant_turn() {
    for name in ["edit.jsonl", "approval-default.jsonl", "todo.jsonl", "subagent.jsonl"] {
        let lines = fixture_lines(name);
        let (_, deltas) = fold_lines(&lines);
        let starts = assistant_ids(&deltas);
        let done = finishes(&deltas);
        assert_eq!(starts.len(), 1, "{name}: one assistant turn opens");
        assert_eq!(done.len(), 1, "{name}: one assistant turn finishes");
        assert_eq!(starts[0], done[0].0, "{name}: the finish closes the open turn");
        assert_eq!(
            starts[0],
            first_message_id(&lines),
            "{name}: the turn id is the first message, live and on replay"
        );
    }
}

/// W8, defect 2: the turn's totals land once. Each finished meta equals
/// its `result` frame's usage — never copied into several turns, never
/// summed across messages.
#[test]
fn turn_totals_equal_the_result_frame_once() {
    for name in ["edit.jsonl", "approval-default.jsonl", "todo.jsonl", "subagent.jsonl"] {
        let lines = fixture_lines(name);
        let (_, deltas) = fold_lines(&lines);
        let done = finishes(&deltas);
        let want = result_totals(&lines);
        assert_eq!(want.len(), 1, "{name}: one result frame");
        assert_eq!(done.len(), 1, "{name}: one finish carries it");
        let meta = done[0].1;
        assert_eq!(meta.tokens_in, want[0].0, "{name}: whole billed prompt, once");
        assert_eq!(meta.tokens_out, want[0].1, "{name}: completions, once");
        assert_eq!(meta.reasoning_tokens, want[0].2, "{name}: reasoning, once");
        assert!(
            (meta.cost_usd - want[0].3).abs() < 1e-9,
            "{name}: real cost {}",
            meta.cost_usd
        );
        assert_eq!(meta.model, want[0].4, "{name}: result model");
        assert_eq!(meta.duration_ms, want[0].5, "{name}: wall clock");
    }
}

/// W8, defect 3 (fold half): history replays under the live turn's id.
/// Folding a turn's user+assistant lines and closing with
/// `finish_stored_turns` finishes the same id the live fold (with the
/// `result` frame) finished — so the ledger's no-op-on-replay insert
/// sees one key, not two.
#[test]
fn history_replay_reuses_the_live_turn_id() {
    let lines = fixture_lines("edit.jsonl");
    let (_, live) = fold_lines(&lines);
    let live_done = finishes(&live);
    assert_eq!(live_done.len(), 1);
    let stored: Vec<String> = lines
        .iter()
        .filter(|line| {
            serde_json::from_str::<serde_json::Value>(line)
                .ok()
                .and_then(|value| {
                    value.get("type").and_then(serde_json::Value::as_str).map(str::to_owned)
                })
                .as_deref()
                != Some("result")
        })
        .cloned()
        .collect();
    let mut fold = ClaudeFold::new();
    let mut replayed = Vec::new();
    for line in &stored {
        replayed.extend(fold.apply(&decode_line(line).expect("decodes")));
    }
    replayed.extend(fold.finish_stored_turns());
    let replay_done = finishes(&replayed);
    assert_eq!(replay_done.len(), 1, "the replayed turn closes once");
    assert_eq!(
        replay_done[0].0, live_done[0].0,
        "replay reuses the live turn id or the ledger doubles"
    );
}

/// W8, stored-history boundary: a fresh prompt echo closes the still
/// open turn, so replaying two turns without `result` frames still
/// folds to two turns. Without the echo close the second turn's blocks
/// join the first and only `finish_stored_turns` ever finishes.
#[test]
fn a_new_prompt_closes_the_previous_turn() {
    fn echo(uuid: &str, text: &str) -> String {
        serde_json::json!({
            "type": "user",
            "message": {"role": "user", "content": [{"type": "text", "text": text}]},
            "session_id": "s",
            "uuid": uuid,
        })
        .to_string()
    }
    fn reply(message: &str, text: &str) -> String {
        serde_json::json!({
            "type": "assistant",
            "message": {"id": message, "content": [{"type": "text", "text": text}]},
            "session_id": "s",
            "uuid": format!("u-{message}"),
            "parent_tool_use_id": null,
        })
        .to_string()
    }
    let mut fold = ClaudeFold::new();
    let mut deltas = Vec::new();
    for line in [echo("u-1", "first"), reply("msg-1", "one"), echo("u-2", "second"), reply("msg-2", "two")] {
        deltas.extend(fold.apply(&decode_line(&line).expect("decodes")));
    }
    // The second echo already closed the first turn, before any
    // `finish_stored_turns`.
    let done = finishes(&deltas);
    assert_eq!(done.len(), 1, "the echo closes the previous turn: {deltas:?}");
    assert_eq!(done[0].0, "msg-1");
    let echo_at = deltas
        .iter()
        .position(|delta| matches!(
            delta,
            Delta::TurnStarted { turn: Turn::User { id, .. } } if id == "u-2"
        ))
        .expect("the second bubble");
    let finish_at = deltas
        .iter()
        .position(|delta| matches!(delta, Delta::TurnFinished { .. }))
        .expect("the close");
    assert!(finish_at < echo_at, "close lands before the next bubble");
    deltas.extend(fold.finish_stored_turns());
    let done = finishes(&deltas);
    assert_eq!(done.len(), 2, "both turns close");
    assert_ne!(done[0].0, done[1].0, "distinct turns, distinct ids");
}

/// W8, three turns live (`resume-replay.jsonl`): three echoes, three
/// assistant turns, three finishes — each finish carrying its own
/// `result` frame's tokens, in order, and its own share of the cost.
#[test]
fn three_live_turns_finish_three_times_with_own_totals() {
    let lines = fixture_lines("resume-replay.jsonl");
    let (_, deltas) = fold_lines(&lines);
    assert_eq!(user_turns(&deltas).len(), 3, "three prompts bubble");
    let starts = assistant_ids(&deltas);
    assert_eq!(starts.len(), 3, "three assistant turns open");
    let done = finishes(&deltas);
    assert_eq!(done.len(), 3, "three assistant turns finish");
    for (start, (id, _)) in starts.iter().zip(done.iter()) {
        assert_eq!(start, id, "each finish closes its own turn");
    }
    let want = result_totals(&lines);
    assert_eq!(want.len(), 3, "three result frames");
    for ((_, meta), total) in done.iter().zip(want.iter()) {
        assert_eq!(meta.tokens_in, total.0, "each turn billed once");
        assert_eq!(meta.tokens_out, total.1);
    }
    // `total_cost_usd` is the process's running total.
    // Turns 1 and 2 share a process (0.32916, then 0.36583 in all);
    // turn 3 is a resumed process (0.02443). Each turn records its own.
    let costs: Vec<f64> = done.iter().map(|(_, meta)| (meta.cost_usd * 1e5).round() / 1e5).collect();
    assert_eq!(costs, vec![0.32916, 0.03667, 0.02443]);
}

/// W8, defect 5 (structural half): a turn whose thinking rendered keeps
/// its trace and its count on the same turn — the condition that
/// selects the library's plain `N reasoning` cell over the silent one.
/// (Redacted empty thinking still folds to nothing; see
/// `thinking_fixture_skips_empty_thinking_but_counts_reasoning`.)
#[test]
fn visible_thinking_and_reasoning_share_one_turn() {
    let thinking = serde_json::json!({
        "type": "assistant",
        "message": {"id": "msg-1", "content": [
            {"type": "thinking", "thinking": "let me think"},
            {"type": "tool_use", "id": "toolu_1", "name": "Bash", "input": {"command": "true"}},
        ]},
        "session_id": "s",
        "uuid": "u-1",
        "parent_tool_use_id": null,
    })
    .to_string();
    let answered = serde_json::json!({
        "type": "user",
        "message": {"role": "user", "content": [
            {"type": "tool_result", "tool_use_id": "toolu_1", "content": "ok"},
        ]},
        "session_id": "s",
        "uuid": "u-2",
        "parent_tool_use_id": null,
    })
    .to_string();
    let said = serde_json::json!({
        "type": "assistant",
        "message": {"id": "msg-2", "content": [{"type": "text", "text": "DONE"}]},
        "session_id": "s",
        "uuid": "u-3",
        "parent_tool_use_id": null,
    })
    .to_string();
    let end = serde_json::json!({
        "type": "result",
        "session_id": "s",
        "result": "DONE",
        "usage": {"input_tokens": 5, "output_tokens": 7,
                  "output_tokens_details": {"thinking_tokens": 87}},
        "total_cost_usd": 0.01,
        "duration_ms": 1000,
        "modelUsage": {"m": {}},
    })
    .to_string();
    let mut fold = ClaudeFold::new();
    let mut deltas = Vec::new();
    for line in [&thinking, &answered, &said, &end] {
        deltas.extend(fold.apply(&decode_line(line).expect("decodes")));
    }
    let starts = assistant_ids(&deltas);
    assert_eq!(starts, ["msg-1"], "one turn across both messages");
    let thinking_on_turn: Vec<&str> = deltas
        .iter()
        .filter_map(|delta| match delta {
            Delta::BlockAdded { turn_id, block: Block::Thinking { .. } } => Some(turn_id.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(thinking_on_turn, ["msg-1"], "the trace renders on the turn");
    let done = finishes(&deltas);
    assert_eq!(done.len(), 1);
    assert_eq!(done[0].0, "msg-1");
    assert_eq!(done[0].1.reasoning_tokens, 87, "the count lands on the same turn");
}

#[test]
fn a_skill_call_folds_to_the_quiet_row() {
    // Claude Code's `Skill` tool invokes a skill by name under `skill`:
    // it folds to the same quiet row `read_skill` folds to (D63).
    let card = tool_card("t-1", "Skill", &serde_json::json!({"skill": "decoction"}));
    assert_eq!(card.kind, ToolKind::Read);
    assert_eq!(card.verbs.present, "Loaded skill");
    assert_eq!(card.target, "decoction");
    match card.block {
        Block::ToolCall { kind: ToolKind::Read, verb, target, .. } => {
            assert_eq!(verb, "Loaded skill");
            assert_eq!(target, "decoction");
        }
        block => panic!("a Skill call folded to {block:?}"),
    }
    // Without a skill name the card names the tool, never a guess.
    let card = tool_card("t-2", "Skill", &serde_json::json!({}));
    assert_eq!(card.target, "Skill");
}

/// B12: an `isMeta` skill body never becomes a user bubble and never
/// splits the assistant turn: the `Skill` call's quiet row is the
/// whole story, and the turn stays one.
#[test]
fn an_ismeta_skill_body_is_a_chip_not_a_bubble() {
    let lines = vec![
        r#"{"type":"assistant","message":{"id":"msg-1","content":[{"type":"tool_use","id":"toolu-skill","name":"Skill","input":{"skill":"plan"}}]},"uuid":"u-1","session_id":"s"}"#.to_owned(),
        r##"{"type":"user","message":{"role":"user","content":[{"type":"text","text":"# Skill: plan\nDo the thing."}]},"uuid":"u-2","session_id":"s","isMeta":true}"##.to_owned(),
        r#"{"type":"assistant","message":{"id":"msg-1","content":[{"type":"text","text":"On it."}]},"uuid":"u-3","session_id":"s"}"#.to_owned(),
    ];
    let (fold, deltas) = fold_lines(&lines);
    let bubbles: Vec<&str> = deltas
        .iter()
        .filter_map(|delta| match delta {
            Delta::TurnStarted { turn: Turn::User { text, .. }, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert!(bubbles.is_empty(), "no user bubble for the skill body: {bubbles:?}");
    let _ = fold;
    let assistant_starts = deltas
        .iter()
        .filter(|delta| matches!(delta, Delta::TurnStarted { turn: Turn::Assistant { .. }, .. }))
        .count();
    assert_eq!(assistant_starts, 1, "one assistant turn, never split");
    assert!(
        deltas.iter().any(|delta| matches!(
            delta,
            Delta::BlockAdded { block: Block::ToolCall { verb, .. }, .. } if verb == "Loaded skill"
        )),
        "the quiet skill row still lands: {deltas:?}"
    );
}

/// B12: unmodelled tools get one-line summaries, not the generic dump:
/// Grep/ToolSearch search, WebFetch fetches, and the fallback keeps
/// the result's first line only.
#[test]
fn unmodelled_tools_get_one_line_summaries() {
    let card = tool_card("g-1", "Grep", &serde_json::json!({"pattern": "fold_finished"}));
    assert_eq!(card.kind, ToolKind::Search);
    assert_eq!((card.verbs.present, card.target.as_str()), ("Search", "fold_finished"));
    let card = tool_card("w-1", "WebFetch", &serde_json::json!({"url": "https://example.com"}));
    assert_eq!(card.kind, ToolKind::Web);
    assert_eq!((card.verbs.present, card.target.as_str()), ("Fetch", "https://example.com"));
    let finished = finish_tool_block(
        &ToolKind::Web,
        Verbs::of(&ToolKind::Web),
        "https://example.com",
        "WebFetch",
        &[],
        "w-1",
        &ToolResult {
            tool_use_id: "w-1".to_owned(),
            text: "the page".to_owned(),
            is_error: false,
            detail: None,
        },
    );
    assert!(
        matches!(&finished, Block::ToolCall { kind: ToolKind::Web, verb, .. } if verb == "Fetched"),
        "past tense on completion: {finished:?}"
    );
    let finished = finish_tool_block(
        &ToolKind::Search,
        Verbs::of(&ToolKind::Search),
        "mcp",
        "ToolSearch",
        &[],
        "t-1",
        &ToolResult {
            tool_use_id: "t-1".to_owned(),
            text: "tools".to_owned(),
            is_error: false,
            detail: Some(serde_json::json!({"matches": [1, 2, 3]})),
        },
    );
    assert!(
        matches!(&finished, Block::ToolCall { target, .. } if target == "mcp · 3 tools"),
        "the count lands on the header: {finished:?}"
    );
    assert_eq!(one_line("first\nsecond\nthird"), "first");
    assert!(one_line(&"x".repeat(200)).ends_with('…'));
    // A lookup by name lists an MCP tool as its call row names it, never
    // the raw `mcp__server__tool` (checkpoint C review, J9).
    let card = tool_card("t-2", "ToolSearch", &serde_json::json!({"query": "select:mcp__baaz__browser_snapshot,Read"}));
    assert_eq!(card.target.as_str(), "browser_snapshot, Read");
}

/// B12fix: the Artifact tool folds to a one-line summary, never the
/// generic dump: the opening names the titled input, the completion
/// names the result, and the body never inlines.
#[test]
fn artifact_tools_fold_to_a_one_line_summary() {
    let card = tool_card("a-1", "Artifact", &serde_json::json!({"title": "My Launch Post"}));
    match card.block {
        Block::Generic { kind, text, .. } => {
            assert_eq!(kind, "Artifact");
            assert_eq!(text, "My Launch Post");
        }
        block => panic!("an Artifact call folded to {block:?}"),
    }
    let finished = finish_tool_block(
        &ToolKind::Search,
        Verbs::fixed(""),
        "",
        "Artifact",
        &[],
        "a-1",
        &ToolResult {
            tool_use_id: "a-1".to_owned(),
            text: "https://example.com/a\n<the whole artifact>".to_owned(),
            is_error: false,
            detail: None,
        },
    );
    match finished {
        Block::Generic { kind, text, .. } => {
            assert_eq!(kind, "Artifact");
            assert_eq!(text, "https://example.com/a");
        }
        block => panic!("an Artifact result folded to {block:?}"),
    }
    assert_eq!(artifact_detail(&[], ""), "");
}

/// B12: a thinking line's duration is the gap to the next line's
/// timestamp (5 ms here), not a frozen zero. (`thinking.jsonl`
/// cannot carry this: its thinking text is empty, so it correctly
/// folds to nothing — the redacted kind — and the gap is built from
/// two timestamped lines instead.)
#[test]
fn thinking_elapsed_comes_from_fixture_timings() {
    let lines = vec![
        r#"{"type":"assistant","message":{"id":"msg-1","content":[{"type":"thinking","thinking":"weigh the moves","signature":"sig"}]},"uuid":"u-1","session_id":"s","timestamp":"2026-09-26T13:52:50.742Z"}"#.to_owned(),
        r#"{"type":"assistant","message":{"id":"msg-1","content":[{"type":"text","text":"DONE"}]},"uuid":"u-2","session_id":"s","timestamp":"2026-09-26T13:52:50.747Z"}"#.to_owned(),
    ];
    let (_, deltas) = fold_lines(&lines);
    let resolved: Vec<u64> = deltas
        .iter()
        .filter_map(|delta| match delta {
            Delta::BlockUpdated { block: Block::Thinking { elapsed_ms, .. }, .. } => {
                Some(*elapsed_ms)
            }
            _ => None,
        })
        .collect();
    assert_eq!(resolved, [5], "the 5 ms gap between the fixture's lines: {resolved:?}");
}

/// B12: the timestamp parser reads the wire's own clock — checked
/// against independently computed Unix milliseconds.
#[test]
fn timestamps_parse_to_unix_milliseconds() {
    use crate::frame::timestamp_ms;
    let at = |stamp: &str| {
        timestamp_ms(&serde_json::json!({"timestamp": stamp})).expect("parses")
    };
    assert_eq!(at("2026-09-26T13:53:14.384Z"), 1_790_430_794_384);
    assert_eq!(at("2026-09-26T16:23:38.909Z"), 1_790_439_818_909);
    assert_eq!(at("2026-01-01T00:00:00Z"), 1_767_225_600_000);
    assert_eq!(at("2026-09-26T13:53:14+02:00"), 1_790_423_594_000);
    assert_eq!(timestamp_ms(&serde_json::json!({})), None);
    assert_eq!(timestamp_ms(&serde_json::json!({"timestamp": "not-a-time"})), None);
}

/// a `/compact` Baaz sent folds to one turn holding one
/// row, "Context compacted · 29k → 1.9k", closed by the `result` that
/// follows — from the frames recorded live on 25 Nov 2026
/// (`fixtures/claude-code/compact.jsonl`). The summary the CLI hands
/// the model and its `<local-command-stdout>` echo never bubble.
#[test]
fn a_compaction_folds_to_one_marker_row() {
    let lines = fixture_lines("compact.jsonl");
    let mut fold = ClaudeFold::new();
    let mut deltas = fold.begin_compaction("compact-echo");
    for line in &lines {
        deltas.extend(fold.apply(&crate::frame::decode_line(line).expect("decodes")));
    }
    let session = fold.builder.session();
    assert_eq!(session.turns.len(), 1, "one turn: {:?}", session.turns);
    let blocks = match &session.turns[0] {
        Turn::Assistant { id, blocks, .. } => {
            assert!(id.starts_with(COMPACTION_TURN_PREFIX), "{id}");
            blocks.clone()
        }
        other => panic!("expected the compaction turn, got {other:?}"),
    };
    assert_eq!(
        blocks,
        vec![Block::Marker { kind: MarkerKind::ContextCompacted, text: "Context compacted \u{b7} 29k \u{2192} 1.9k".into() }]
    );
    assert!(deltas.iter().any(|delta| matches!(delta, Delta::TurnFinished { .. })), "the result closes it");
    assert!(!fold.turn_open(), "nothing left open");
}

/// The submit ack's turn id is not the id the turn streams under (the
/// first API message id, which history replays under too): each
/// acknowledged submission pairs with the next turn to open, in order,
/// and a submission whose turn never spoke does not claim the next
/// one's. Three live turns (`resume-replay.jsonl`), three acks.
#[test]
fn acknowledged_submissions_pair_with_the_turns_they_open() {
    let lines = fixture_lines("resume-replay.jsonl");
    let mut fold = ClaudeFold::new();
    // r-0's turn ended with a bare result before speaking.
    fold.note_submission("r-0");
    let bare = serde_json::json!({
        "type": "result", "session_id": "s", "result": "",
        "usage": {"input_tokens": 0, "output_tokens": 0}, "duration_ms": 1,
    })
    .to_string();
    fold.apply(&decode_line(&bare).expect("decodes"));
    assert!(fold.take_turn_aliases().is_empty(), "nothing opened");
    for accepted in ["r-1", "r-2", "r-3"] {
        fold.note_submission(accepted);
    }
    let mut deltas = Vec::new();
    let mut aliases = Vec::new();
    for line in &lines {
        deltas.extend(fold.apply(&decode_line(line).expect("decodes")));
        aliases.extend(fold.take_turn_aliases());
    }
    let starts = assistant_ids(&deltas);
    assert_eq!(starts.len(), 3);
    let want: Vec<(String, String)> = ["r-1", "r-2", "r-3"]
        .iter()
        .zip(&starts)
        .map(|(accepted, streamed)| (accepted.to_string(), streamed.to_string()))
        .collect();
    assert_eq!(aliases, want, "each ack names the turn it opened, once");
    // The turn ids themselves stay the message ids: the ledger key a
    // reopen's replay reproduces.
    assert!(starts.iter().all(|id| id.starts_with("msg")), "{starts:?}");
}

fn echo(uuid: &str, text: &str) -> String {
    serde_json::json!({
        "type": "user", "isReplay": true, "session_id": "s", "uuid": uuid, "parent_tool_use_id": null,
        "message": {"role": "user", "content": [{"type": "text", "text": text}]},
    })
    .to_string()
}

fn reply(message_id: &str) -> String {
    serde_json::json!({
        "type": "assistant", "session_id": "s", "uuid": format!("a-{message_id}"), "parent_tool_use_id": null,
        "message": {"id": message_id, "content": [{"type": "text", "text": "ok"}]},
    })
    .to_string()
}

fn result_line() -> String {
    serde_json::json!({
        "type": "result", "session_id": "s", "result": "ok",
        "usage": {"input_tokens": 1, "output_tokens": 1}, "duration_ms": 1,
    })
    .to_string()
}

fn pair_lines(fold: &mut ClaudeFold, lines: &[String]) -> Vec<(String, String)> {
    let mut aliases = Vec::new();
    for line in lines {
        fold.apply(&decode_line(line).expect("decodes"));
        aliases.extend(fold.take_turn_aliases());
    }
    aliases
}

/// A steer the CLI answers with a turn and a `result` of its own (the
/// shape ) closes the steer: the queued submit
/// behind it still names its own turn, by the uuid its echo repeats.
#[test]
fn a_steer_answered_on_its_own_never_claims_a_queued_submit() {
    let mut fold = ClaudeFold::new();
    fold.note_submission_line("t-1", "u-1");
    let mut aliases = pair_lines(&mut fold, &[echo("u-1", "first"), reply("msg-1")]);
    // Mid-turn: a steer, then a queued submit.
    fold.note_steer("u-steer");
    fold.note_submission_line("t-2", "u-2");
    aliases.extend(pair_lines(
        &mut fold,
        &[
            result_line(),
            echo("u-steer", "steer"),
            reply("msg-steer"),
            result_line(),
            echo("u-2", "second"),
            reply("msg-2"),
            result_line(),
        ],
    ));
    assert_eq!(
        aliases,
        [("t-1".to_owned(), "msg-1".to_owned()), ("t-2".to_owned(), "msg-2".to_owned())],
        "the steer's turn names no ack"
    );
    assert!(!fold.has_submissions(), "every line closed");
}

/// A steer the CLI folds into the running turn (echoed mid-turn, no
/// turn of its own) closes with that turn's `result`, so the next
/// submit pairs with the next turn.
#[test]
fn a_steer_folded_into_the_running_turn_closes_with_it() {
    let mut fold = ClaudeFold::new();
    fold.note_submission_line("t-1", "u-1");
    let mut aliases = pair_lines(&mut fold, &[echo("u-1", "first"), reply("msg-1")]);
    fold.note_steer("u-steer");
    aliases.extend(pair_lines(&mut fold, &[echo("u-steer", "steer"), reply("msg-1"), result_line()]));
    assert!(!fold.has_submissions(), "the turn and the steer it absorbed both closed");
    fold.note_submission_line("t-2", "u-2");
    aliases.extend(pair_lines(&mut fold, &[echo("u-2", "second"), reply("msg-2"), result_line()]));
    assert_eq!(aliases, [("t-1".to_owned(), "msg-1".to_owned()), ("t-2".to_owned(), "msg-2".to_owned())]);
}

/// `step_line` announces the alias before the deltas that carry the
/// streamed id, so the app maps the ack's id first.
/// docs/90 7.5: Claude's native plan mode ends on Baaz's plan
/// card. The `ExitPlanMode` call draws no tool row; its `can_use_tool`
/// ask is the plan card (the plan's steps, its id the ask's), waiting
/// like any ask and named "Plan ready for review" on the row; the
/// person's allow settles it accepted, a deny rejected. A stored
/// history draws the decided plan at the result; a plan given only as
/// a file is read from it. The frames are written in the shape of the
/// recorded `AskUserQuestion` ask (no ExitPlanMode stream was recorded).
#[test]
fn exit_plan_mode_is_the_plan_card_and_its_answer_settles_it() {
    let call = |input: serde_json::Value| {
        serde_json::json!({
            "type": "assistant",
            "message": {"id": "msg-plan", "content": [{"type": "tool_use", "id": "toolu_plan", "name": "ExitPlanMode", "input": input}]},
            "session_id": "s", "uuid": "u-plan", "parent_tool_use_id": null,
        })
        .to_string()
    };
    let ask = |input: serde_json::Value| {
        serde_json::json!({
            "type": "control_request", "request_id": "req-plan",
            "request": {"subtype": "can_use_tool", "tool_name": "ExitPlanMode", "display_name": "ExitPlanMode", "input": input, "tool_use_id": "toolu_plan"},
        })
        .to_string()
    };
    let result = |is_error: bool| {
        serde_json::json!({
            "type": "user",
            "message": {"content": [{"type": "tool_result", "tool_use_id": "toolu_plan", "content": if is_error { "denied" } else { "User has approved your plan." }, "is_error": is_error}]},
            "session_id": "s", "uuid": "u-res", "parent_tool_use_id": null,
        })
        .to_string()
    };
    let plans = |deltas: &[Delta]| -> Vec<(String, Vec<String>, PlanState)> {
        deltas
            .iter()
            .filter_map(|delta| match delta {
                Delta::BlockAdded { block: Block::Plan { id, items, state, .. }, .. }
                | Delta::BlockUpdated { block: Block::Plan { id, items, state, .. }, .. } => Some((id.clone(), items.clone(), *state)),
                _ => None,
            })
            .collect()
    };
    let input = serde_json::json!({"plan": "## Change it\n1. Edit the parser\n2. Run the tests"});
    let steps = vec!["Edit the parser".to_owned(), "Run the tests".to_owned()];
    for (allow, settled) in [(true, PlanState::Accepted), (false, PlanState::Rejected)] {
        let mut fold = ClaudeFold::new();
        fold.set_live(true);
        let mut asked = fold.apply(&decode_line(&call(input.clone())).expect("decodes"));
        let mut tap = Vec::new();
        step_line(&mut fold, &ask(input.clone()), &mut |event| match event {
            ProviderEvent::Deltas { deltas, .. } => asked.extend(deltas),
            ProviderEvent::ApprovalRequested { headline, .. } => tap.push(headline),
            _ => {}
        });
        assert_eq!(plans(&asked), [("req-plan".to_owned(), steps.clone(), PlanState::Proposed)], "the ask is the plan card");
        assert!(!asked.iter().any(|delta| matches!(delta, Delta::BlockAdded { block: Block::ToolCall { .. } | Block::Approval { .. }, .. })), "no tool row, no generic approval: {asked:?}");
        assert_eq!(tap, ["Plan ready for review"]);
        let request = fold.take_approval("req-plan").expect("the plan waits on the person");
        let line = decide_approval(&request, if allow { "allow" } else { "deny" }, (!allow).then_some(provider::plan::REJECT_NOTE)).expect("answers");
        assert!(line.contains(if allow { "\"allow\"" } else { "rejected this plan" }), "{line}");
        let done = fold.apply(&decode_line(&result(!allow)).expect("decodes"));
        assert_eq!(plans(&done), [("req-plan".to_owned(), steps.clone(), settled)]);
    }
    // A stored history: the decided plan, at the result.
    let (_, stored) = fold_lines(&[call(input.clone()), result(false)]);
    assert_eq!(plans(&stored), [("plan-toolu_plan".to_owned(), steps.clone(), PlanState::Accepted)]);
    assert!(!stored.iter().any(|delta| matches!(delta, Delta::BlockAdded { block: Block::ToolCall { .. }, .. })));
    // A plan named only by its file.
    let dir = std::env::temp_dir().join(format!("baaz-exit-plan-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let file = dir.join("plan.md");
    std::fs::write(&file, "- Read the file\n- Write the fix").expect("plan file");
    let by_file = serde_json::json!({"planFilePath": file.to_string_lossy()});
    let (_, stored) = fold_lines(&[call(by_file), result(false)]);
    assert_eq!(plans(&stored)[0].1, ["Read the file", "Write the fix"]);
    let _ = std::fs::remove_dir_all(&dir);
    // The capture fixture (`--replay`, the `plan-approval-card` entry):
    // Claude's own recording reads as Claude's, the plan card up with its
    // sections, waiting on the person.
    let text = fixture_lines("synthetic-plan-approval.jsonl").join("\n");
    let replay = replay_recording(&text).expect("a Claude recording replays");
    let mut waiting = Vec::new();
    let mut folded = Vec::new();
    for event in replay.events {
        match event {
            ProviderEvent::Deltas { deltas, .. } => folded.extend(deltas),
            ProviderEvent::ApprovalRequested { approval_id, .. } => waiting.push(approval_id),
            _ => {}
        }
    }
    let carded = plans(&folded);
    assert_eq!(carded.len(), 1);
    assert_eq!((carded[0].1.len(), carded[0].2), (5, PlanState::Proposed));
    assert_eq!(waiting, [carded[0].0.clone()], "the card's id is the ask the app answers");
    assert!(replay_recording("{\"jsonrpc\":\"2.0\",\"method\":\"x\"}").is_none(), "another wire's recording is not Claude's");
}

/// docs/90 7.12: in Claude's own plan mode a gated tool's ask
/// is the ordinary approval card. The session reports `plan`, the Bash
/// call streams (7.7's block-start card), completes, and its
/// `can_use_tool` ask arrives: the card is raised, the row is told, the
/// call reads waiting, and the person's answer is a line for the CLI.
/// An `ExitPlanMode` ask in the same session is still the plan card.
#[test]
fn a_tool_ask_in_plan_mode_draws_its_approval_card() {
    let event = |event: serde_json::Value| {
        serde_json::json!({"type": "stream_event", "event": event, "session_id": "s", "parent_tool_use_id": null, "uuid": "u"}).to_string()
    };
    let piece = |json: &str| event(serde_json::json!({"type": "content_block_delta", "index": 1, "delta": {"type": "input_json_delta", "partial_json": json}}));
    let command = "find ~ -maxdepth 4 -iname \"*todo*\" -not -path \"*/node_modules/*\"";
    let input = serde_json::json!({"command": command, "description": "Find todo apps"});
    let status = r#"{"type":"system","subtype":"status","status":null,"permissionMode":"plan","session_id":"s"}"#.to_owned();
    let streamed = [
        event(serde_json::json!({"type": "message_start", "message": {"id": "msg-find"}})),
        event(serde_json::json!({"type": "content_block_start", "index": 1, "content_block": {"type": "tool_use", "id": "toolu_find", "name": "Bash", "input": {}}})),
        piece("{\"command\": \"find ~ -maxdepth 4 -iname \\\"*todo*\\\""),
        piece(" -not -path \\\"*/node_modules/*\\\"\", \"description\": \"Find todo apps\"}"),
        event(serde_json::json!({"type": "content_block_stop", "index": 1})),
    ];
    let complete = serde_json::json!({
        "type": "assistant",
        "message": {"id": "msg-find", "content": [{"type": "tool_use", "id": "toolu_find", "name": "Bash", "input": input}]},
        "session_id": "s", "uuid": "u-find", "parent_tool_use_id": null,
    })
    .to_string();
    let ask = serde_json::json!({
        "type": "control_request", "request_id": "req-find",
        "request": {"subtype": "can_use_tool", "tool_name": "Bash", "display_name": "Bash", "input": input, "tool_use_id": "toolu_find"},
    })
    .to_string();
    // The ask after the complete block, and before it (the CLI's
    // streaming executor can ask while the message is still open).
    for ask_first in [false, true] {
        let tail = if ask_first { [ask.clone(), complete.clone()] } else { [complete.clone(), ask.clone()] };
        let lines: Vec<String> = std::iter::once(status.clone()).chain(streamed.iter().cloned()).chain(tail).collect();
        let mut fold = ClaudeFold::new();
        fold.set_live(true);
        let mut deltas = Vec::new();
        let mut asked = Vec::new();
        for line in &lines {
            step_line(&mut fold, line, &mut |event| match event {
                ProviderEvent::Deltas { deltas: more, .. } => deltas.extend(more),
                ProviderEvent::ApprovalRequested { approval_id, .. } => asked.push(approval_id),
                _ => {}
            });
        }
        assert!(fold.plan_mode, "the session is in plan mode");
        let cards: Vec<&Block> = deltas
            .iter()
            .filter_map(|delta| match delta {
                Delta::BlockAdded { block: block @ Block::Approval { .. }, .. } => Some(block),
                _ => None,
            })
            .collect();
        assert_eq!(cards.len(), 1, "ask first {ask_first}: the ask draws its approval card: {deltas:?}");
        assert!(matches!(cards[0], Block::Approval { id, state: ApprovalState::Pending, .. } if id == "req-find"), "{:?}", cards[0]);
        assert_eq!(asked, ["req-find"], "the row is told a decision is owed");
        assert!(
            matches!(fold.builder.block(&tool_key("toolu_find")), Some(Block::ToolCall { status: ToolStatus::Pending, .. })),
            "ask first {ask_first}: the call reads waiting, not live: {:?}",
            fold.builder.block(&tool_key("toolu_find"))
        );
        let request = fold.take_approval("req-find").expect("the ask waits on the person");
        let line = decide_approval(&request, "allow", None).expect("answers");
        assert!(line.contains("req-find") && line.contains("\"allow\""), "{line}");
    }
    let mut fold = ClaudeFold::new();
    fold.set_live(true);
    step_line(&mut fold, &status, &mut |_| {});
    // The plan's own end in the same session is still the plan card.
    let plan = serde_json::json!({
        "type": "control_request", "request_id": "req-plan",
        "request": {"subtype": "can_use_tool", "tool_name": "ExitPlanMode", "input": {"plan": "1. Move the store\n2. Run the tests"}, "tool_use_id": "toolu_plan"},
    })
    .to_string();
    let mut planned = Vec::new();
    step_line(&mut fold, &plan, &mut |event| {
        if let ProviderEvent::Deltas { deltas, .. } = event {
            planned.extend(deltas);
        }
    });
    assert!(planned.iter().any(|delta| matches!(delta, Delta::BlockAdded { block: Block::Plan { id, .. }, .. } if id == "req-plan")), "{planned:?}");
    assert!(!planned.iter().any(|delta| matches!(delta, Delta::BlockAdded { block: Block::Approval { .. }, .. })), "{planned:?}");
}

fn ask_request_line(request_id: &str, questions: serde_json::Value) -> String {
    serde_json::json!({
        "type": "control_request",
        "request_id": request_id,
        "request": {
            "subtype": "can_use_tool",
            "tool_name": "AskUserQuestion",
            "input": {"questions": questions},
            "tool_use_id": "toolu_ask",
        },
    })
    .to_string()
}

fn two_questions() -> serde_json::Value {
    serde_json::json!([
        {"question": "Which database?", "header": "DB", "multiSelect": false,
         "options": [{"label": "SQLite", "description": "One file"}, {"label": "Postgres", "description": "A server"}]},
        {"question": "Which extras?", "header": "Extras", "multiSelect": true,
         "options": [{"label": "Auth", "description": ""}, {"label": "Search", "description": ""}]}
    ])
}

/// Claude Code hands AskUserQuestion to the host in every permission mode
/// (an Allow/Deny card under Full access). It is a question
/// card per question, raised as a question, never an approval.
#[test]
fn ask_user_question_is_question_cards_not_an_approval() {
    let mut fold = ClaudeFold::new();
    fold.set_session_id("s");
    let mut events = Vec::new();
    step_line(&mut fold, &ask_request_line("req-1", two_questions()), &mut |event| events.push(event));
    assert!(fold.pending_approvals().is_empty(), "no approval is queued");
    let blocks: Vec<&Block> = events
        .iter()
        .filter_map(|event| match event {
            ProviderEvent::Deltas { deltas, .. } => Some(deltas),
            _ => None,
        })
        .flatten()
        .filter_map(|delta| match delta {
            Delta::BlockAdded { block, .. } => Some(block),
            _ => None,
        })
        .collect();
    assert_eq!(blocks.len(), 2, "{blocks:?}");
    assert!(matches!(blocks[0], Block::Question { prompt, multi: false, options, .. } if prompt == "Which database?" && options.len() == 2));
    assert!(matches!(blocks[1], Block::Question { multi: true, .. }));
    assert!(events.iter().any(|event| matches!(event, ProviderEvent::QuestionRaised { .. })));
    assert!(!events.iter().any(|event| matches!(event, ProviderEvent::ApprovalRequested { .. })));
    assert_eq!(fold.pending_asks().len(), 2);
}

/// docs/90 a stored history has no control request. The call comes
/// back as the questions and what the person did with them, never a tool
/// card with nothing on it.
#[test]
fn a_stored_ask_comes_back_as_its_answered_questions() {
    let mut fold = ClaudeFold::new();
    let mut blocks = Vec::new();
    for line in fixture_lines("ask-user-question.jsonl") {
        if line.contains("\"control_request\"") || line.contains("\"control_response\"") {
            continue;
        }
        step_line(&mut fold, &line, &mut |event| {
            if let ProviderEvent::Deltas { deltas, .. } = event {
                blocks.extend(deltas.into_iter().filter_map(|delta| match delta {
                    Delta::BlockAdded { block, .. } => Some(block),
                    _ => None,
                }));
            }
        });
    }
    assert!(
        matches!(&blocks[0], Block::Question { prompt, answer: Some(answer), .. } if prompt == "Which colour do you prefer?" && answer.selected == [1]),
        "{blocks:?}"
    );
    assert!(fold.pending_asks().is_empty(), "nothing waits");

    let questions = ask_questions(&serde_json::json!({ "questions": two_questions() }));
    let result = |text: &str, is_error| ToolResult { tool_use_id: "t".into(), text: text.into(), is_error, detail: None };
    let read = |text: &str, is_error| stored_answers(&questions, &result(text, is_error));
    let answers = read(
        "Your questions have been answered: \"Which database?\"=\"a \"fast\" one, small\", \"Which extras?\"=\"Auth, Search\". You can now continue with these answers in mind.",
        false,
    );
    assert_eq!(answers[0].other.as_deref(), Some("a \"fast\" one, small"));
    assert_eq!(answers[1].selected, [0, 1]);
    let skipped = read("The person skipped this.", true);
    assert!(skipped.iter().all(|answer| *answer == aui_protocol::Answer::default()), "{skipped:?}");
    let stopped = read("The user doesn't want to proceed with this tool use.", true);
    assert!(stopped.iter().all(|answer| answer.other.as_deref() == Some(provider::facts::QUESTION_STOPPED_TEXT)), "{stopped:?}");
}

/// The live record (claude 2.1.276, 7 Nov 2026, `ask-user-question.jsonl`):
/// the card's answer is byte-for-byte the reply the CLI accepted — its
/// tool result reads the pick back and the model answers with it.
#[test]
fn the_live_ask_record_answers_the_way_the_cli_accepted() {
    let lines = fixture_lines("ask-user-question.jsonl");
    let mut fold = ClaudeFold::new();
    let mut accepted = None;
    let mut sent = None;
    let mut blocks = Vec::new();
    for line in &lines {
        let value: serde_json::Value = serde_json::from_str(line).expect("json");
        if value["type"] == "control_response" {
            accepted = Some(value);
            continue;
        }
        step_line(&mut fold, line, &mut |event| {
            if let ProviderEvent::Deltas { deltas, .. } = event {
                for delta in deltas {
                    if let Delta::BlockAdded { block, .. } = delta {
                        blocks.push(block);
                    }
                }
            }
        });
        if value["type"] == "control_request" {
            let request = value["request_id"].as_str().expect("id");
            let step = fold
                .answer_ask(&ask_block_id(request, 0), AskReply::Picked(vec!["Blue".into()]))
                .expect("the card answers");
            sent = step.line;
        }
    }
    let sent: serde_json::Value = serde_json::from_str(&sent.expect("one reply line")).expect("json");
    assert_eq!(Some(sent), accepted, "the reply is the one the CLI accepted");
    assert!(fold.pending_asks().is_empty(), "nothing left open");
    let kinds: Vec<String> = blocks.iter().map(|b| format!("{b:?}").chars().take(90).collect()).collect();
    assert_eq!(blocks.len(), 2, "one question card and the reply, no tool card: {kinds:#?}");
    assert!(matches!(blocks[0], Block::Question { .. }), "{kinds:#?}");
}

/// Answers go back once, together, as the tool's input: keyed by question
/// text, several picks joined by ", ".
#[test]
fn the_answers_go_back_together_as_the_tools_input() {
    let mut fold = ClaudeFold::new();
    fold.set_session_id("s");
    step_line(&mut fold, &ask_request_line("req-1", two_questions()), &mut |_| {});
    let first = fold.answer_ask(&ask_block_id("req-1", 0), AskReply::Picked(vec!["Postgres".into()])).unwrap();
    assert!(first.line.is_none(), "one of two answered: nothing sent yet");
    assert!(matches!(&first.deltas[0], Delta::BlockUpdated { block: Block::Question { answer: Some(a), .. }, .. } if a.selected == vec![1]));
    let second =
        fold.answer_ask(&ask_block_id("req-1", 1), AskReply::Picked(vec!["Auth".into(), "Search".into()])).unwrap();
    let line: serde_json::Value = serde_json::from_str(second.line.as_deref().expect("complete: sent")).unwrap();
    let response = &line["response"]["response"];
    assert_eq!(line["response"]["request_id"], "req-1");
    assert_eq!(response["behavior"], "allow");
    assert_eq!(response["updatedInput"]["answers"]["Which database?"], "Postgres");
    assert_eq!(response["updatedInput"]["answers"]["Which extras?"], "Auth, Search");
    assert_eq!(response["updatedInput"]["questions"], two_questions(), "the questions ride back unchanged");
    assert!(fold.pending_asks().is_empty());
    assert!(fold.answer_ask(&ask_block_id("req-1", 0), AskReply::Picked(vec!["SQLite".into()])).is_none(), "answered once");
}

/// Declining refuses the whole call, and every card says so.
#[test]
fn declining_refuses_the_call() {
    let mut fold = ClaudeFold::new();
    fold.set_session_id("s");
    step_line(&mut fold, &ask_request_line("req-2", two_questions()), &mut |_| {});
    let step = fold.dismiss_ask(&ask_block_id("req-2", 1), "No thanks").unwrap();
    assert_eq!(step.deltas.len(), 2);
    assert_eq!(ask_answers(&fold), vec![Some(aui_protocol::Answer::default()); 2], "a Skip has neither a pick nor words (F-127)");
    let line: serde_json::Value = serde_json::from_str(step.line.as_deref().unwrap()).unwrap();
    assert_eq!(line["response"]["response"]["behavior"], "deny");
    assert_eq!(line["response"]["response"]["message"], "No thanks");
}

/// Each question card's answer, in transcript order.
fn ask_answers(fold: &ClaudeFold) -> Vec<Option<aui_protocol::Answer>> {
    let blocks = fold.builder.session().turns.iter().flat_map(|turn| turn.blocks().to_vec());
    blocks.filter_map(|block| match block {
        Block::Question { answer, .. } => Some(answer),
        _ => None,
    }).collect()
}

/// docs/90 11.9: whatever ends the turn — the Stop's result, the
/// child's own withdrawal, Stop's fallback, a lost child — a question
/// still waiting under it settles as not answered, and one already
/// answered keeps its answer.
#[test]
fn a_turn_that_ends_settles_its_waiting_questions() {
    let not_answered = Some(aui_protocol::Answer { selected: Vec::new(), other: Some(provider::facts::QUESTION_STOPPED_TEXT.to_owned()) });
    let result = r#"{"type":"result","subtype":"error_during_execution","is_error":true,"session_id":"s","duration_ms":5,"usage":{}}"#;
    for ending in ["stop", "withdrawn", "fallback", "lost"] {
        let mut fold = ClaudeFold::new();
        fold.set_session_id("s");
        step_line(&mut fold, &ask_request_line("req-1", two_questions()), &mut |_| {});
        fold.answer_ask(&ask_block_id("req-1", 0), AskReply::Picked(vec!["Postgres".into()])).expect("the first answer");
        assert_eq!(ask_answers(&fold)[1], None, "the second waits");
        match ending {
            "stop" => {
                fold.note_stopping();
                step_line(&mut fold, result, &mut |_| {});
            }
            "withdrawn" => step_line(&mut fold, r#"{"type":"control_cancel_request","request_id":"req-1"}"#, &mut |_| {}),
            "fallback" => {
                fold.interrupt_live_turns();
            }
            _ => {
                fold.abandon_live_turns("the process exited");
            }
        }
        let answers = ask_answers(&fold);
        assert_eq!(answers[0].as_ref().map(|answer| answer.other.clone()), Some(None), "{ending}: the pick stays");
        assert_eq!(answers[1], not_answered, "{ending}");
        assert!(fold.pending_asks().is_empty(), "{ending}: nothing left to answer");
    }
}

/// A call with no questions in it still reaches the person, as an approval.
#[test]
fn an_ask_with_no_questions_falls_back_to_an_approval() {
    let mut fold = ClaudeFold::new();
    fold.set_session_id("s");
    step_line(&mut fold, &ask_request_line("req-3", serde_json::json!([])), &mut |_| {});
    assert_eq!(fold.pending_approvals().len(), 1);
}

#[test]
fn step_line_announces_the_streamed_turn_before_its_deltas() {
    let mut fold = ClaudeFold::new();
    fold.set_session_id("s");
    fold.note_submission("r-1");
    let reply = serde_json::json!({
        "type": "assistant",
        "message": {"id": "msg-9", "content": [{"type": "text", "text": "hi"}]},
        "session_id": "s", "uuid": "u-9", "parent_tool_use_id": null,
    })
    .to_string();
    let mut events = Vec::new();
    step_line(&mut fold, &reply, &mut |event| events.push(event));
    assert!(
        matches!(
            events.as_slice(),
            [ProviderEvent::TurnIdentified { session_id, accepted, turn_id }, ProviderEvent::Deltas { .. }]
            if session_id == "s" && accepted == "r-1" && turn_id == "msg-9"
        ),
        "{events:?}"
    );
}

