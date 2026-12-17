/// docs/71 §2: the child died mid-turn with an approval carded — the
/// card settles as refused and the turn closes with the exit named,
/// once; with nothing open the abandon folds to nothing.
#[test]
fn a_dead_child_settles_its_cards_and_closes_its_turn() {
    let mut fold = CodexFold::new();
    let mut events = Vec::new();
    let lines = [
        r#"{"method":"thread/started","params":{"thread":{"id":"th-1","sessionId":"th-1"}}}"#,
        r#"{"method":"turn/started","params":{"threadId":"th-1","turn":{"id":"turn-1","items":[],"status":"inProgress"}}}"#,
        r#"{"id":0,"method":"item/commandExecution/requestApproval","params":{"threadId":"th-1","turnId":"turn-1","itemId":"exec-1","command":"rm -rf x","reason":"cleanup"}}"#,
    ];
    for line in lines {
        step_line(&mut fold, line, &mut |event| events.push(event));
    }
    let deltas = fold.abandon_live_turn("the agent process exited");
    // Nobody answered it: not run, never the person's denial (S4).
    assert!(deltas.iter().any(|delta| matches!(delta,
        Delta::BlockUpdated { block: Block::Approval { state: ApprovalState::Cancelled { reason: Some(reason) }, .. }, .. }
            if reason == CODEX_STOPPED)), "{deltas:?}");
    assert!(deltas.iter().any(|delta| matches!(delta,
        Delta::BlockAdded { block: Block::Error { title, detail, retryable: false }, .. }
            if title == "Codex stopped unexpectedly" && detail == "the agent process exited")));
    assert!(matches!(deltas.last(), Some(Delta::TurnFinished { turn_id, .. }) if turn_id == "turn-1"));
    assert!(fold.abandon_live_turn("again").is_empty(), "nothing open twice");
    // A card the person declined before the child died stays Denied.
    let mut fold = CodexFold::new();
    for line in lines {
        step_line(&mut fold, line, &mut |_| {});
    }
    fold.record_decision("exec-1", "decline");
    let deltas = fold.abandon_live_turn("the agent process exited");
    assert!(deltas.iter().any(|delta| matches!(delta,
        Delta::BlockUpdated { block: Block::Approval { state: ApprovalState::Denied, .. }, .. })), "{deltas:?}");
}

/// docs/71 §6: a `turn/completed` that failed settles `Failed` with the
/// turn's own error words, after its finish.
#[test]
fn a_failed_turn_settles_failed_with_its_words() {
    let mut fold = CodexFold::new();
    let mut events = Vec::new();
    for line in [
        r#"{"method":"thread/started","params":{"thread":{"id":"th-1","sessionId":"th-1"}}}"#,
        r#"{"method":"turn/started","params":{"threadId":"th-1","turn":{"id":"turn-1","items":[],"status":"inProgress"}}}"#,
        r#"{"method":"turn/completed","params":{"threadId":"th-1","turn":{"id":"turn-1","items":[],"status":"failed","error":{"message":"stream disconnected"}}}}"#,
    ] {
        step_line(&mut fold, line, &mut |event| events.push(event));
    }
    assert!(matches!(events.last(), Some(ProviderEvent::TurnSettled {
        outcome: provider::facts::TurnOutcome::Failed { message: Some(message), signed_out: false }, ..
    }) if message == "stream disconnected"), "{events:?}");
}

/// D5 B5: Codex's typed refused credential — `codexErrorInfo:
/// "unauthorized"` or an HTTP 401 on a connection variant — settles the
/// turn with the sign-in hint; other errors do not.
#[test]
fn a_typed_unauthorized_error_settles_the_turn_signed_out() {
    let mut fold = CodexFold::new();
    let mut events = Vec::new();
    let line = r#"{"method":"error","params":{"threadId":"t1","turnId":"turn-1","willRetry":false,"error":{"message":"401 Unauthorized","codexErrorInfo":"unauthorized"}}}"#;
    step_line(&mut fold, line, &mut |event| events.push(event));
    assert!(events.iter().any(|event| matches!(event,
        ProviderEvent::TurnSettled { outcome: provider::facts::TurnOutcome::Failed { signed_out: true, .. }, .. })), "{events:?}");
    assert!(crate::frame::error_info_signed_out(&serde_json::json!({
        "message": "x", "codexErrorInfo": {"responseStreamConnectionFailed": {"httpStatusCode": 401}}
    })));
    assert!(!crate::frame::error_info_signed_out(&serde_json::json!({
        "message": "x", "codexErrorInfo": "usageLimitExceeded"
    })));
    let mut quiet = Vec::new();
    let other = r#"{"method":"error","params":{"threadId":"t1","turnId":"turn-1","willRetry":false,"error":{"message":"unauthorized words only","codexErrorInfo":"serverOverloaded"}}}"#;
    step_line(&mut fold, other, &mut |event| quiet.push(event));
    assert!(!quiet.iter().any(|event| matches!(event, ProviderEvent::TurnSettled { .. })));
}

use super::*;
use aui_protocol::TodoState;
use crate::frame::decode_envelope;

fn fixture_lines(name: &str) -> Vec<String> {
    let path = format!("{}/../../fixtures/codex/{name}", env!("CARGO_MANIFEST_DIR"));
    std::fs::read_to_string(path).expect("fixture reads").lines().map(str::to_owned).collect()
}

/// Replay every frame in `name` — both directions, in order — and return
/// the folded deltas. Client frames contribute nothing; the assertion is
/// that the whole file replays without loss and folds to its transcript.
fn replay(name: &str) -> (CodexFold, Vec<Delta>) {
    let mut fold = CodexFold::new();
    let mut deltas = Vec::new();
    for line in fixture_lines(name) {
        let (_, frame) = decode_envelope(&line).expect("fixture decodes");
        deltas.extend(fold.apply(&frame));
    }
    (fold, deltas)
}

/// docs/90 7.1: the person's Stop on Codex. Before the first
/// reply the turn is retracted — the ask leaves the transcript and its
/// words come back (`PromptRestored`); after it, what streamed stays
/// and the turn ends on one "Stopped" row. A lost child's settle is
/// not a Stop and draws no row.
#[test]
fn a_stop_before_the_first_reply_retracts_and_after_it_keeps_the_partial_on_one_stopped_row() {
    let lines = fixture_lines("interrupt.jsonl");
    let stopped_rows = |fold: &CodexFold| -> usize {
        fold.builder
            .session()
            .turns
            .iter()
            .flat_map(|turn| turn.blocks().to_vec())
            .filter(|block| matches!(block, Block::Marker { kind: MarkerKind::TurnCancelled, text } if text == "Stopped"))
            .count()
    };
    let asked = lines
        .iter()
        .position(|line| line.contains("\"item/completed\"") && line.contains("\"userMessage\""))
        .expect("the ask's echo");
    let completed: Value = serde_json::from_str(lines.last().expect("the stop")).expect("json");
    let completed = completed["frame"].to_string();
    let mut fold = CodexFold::new();
    for line in &lines[..=asked] {
        let (_, frame) = decode_envelope(line).expect("decodes");
        fold.apply(&frame);
    }
    let mut events = Vec::new();
    step_line(&mut fold, &completed, &mut |event| events.push(event));
    assert!(
        events.iter().any(|event| matches!(event, ProviderEvent::PromptRestored { text, .. } if text.starts_with("Count slowly"))),
        "the words come back: {events:?}"
    );
    assert!(fold.builder.session().turns.is_empty(), "the ask and its empty reply left: {:?}", fold.builder.session().turns);
    assert_eq!(stopped_rows(&fold), 0);

    let (fold, deltas) = replay("interrupt.jsonl");
    assert_eq!(stopped_rows(&fold), 1, "one Stopped row");
    assert!(texts(&deltas).iter().any(|text| text.starts_with("1 — Starting gently.")), "what streamed stays");
    assert!(fold.builder.session().turns.iter().any(|turn| matches!(turn, Turn::User { .. })), "the ask stays sent");

    // A lost child mid-reply: its card, no Stopped row.
    let streamed = lines.iter().rposition(|line| line.contains("agentMessage/delta")).expect("a delta");
    let mut fold = CodexFold::new();
    for line in &lines[..=streamed] {
        let (_, frame) = decode_envelope(line).expect("decodes");
        fold.apply(&frame);
    }
    fold.abandon_live_turn("gone");
    assert_eq!(stopped_rows(&fold), 0, "a lost child is not a Stop");
}

/// The words on screen once `deltas` have landed: streamed chunks joined,
/// abandoned messages gone.
fn texts(deltas: &[Delta]) -> Vec<String> {
    let mut landed = TranscriptBuilder::new(Provider::Codex);
    for delta in deltas {
        landed.push(delta.clone());
    }
    landed
        .session()
        .turns
        .iter()
        .filter(|turn| matches!(turn, Turn::Assistant { .. }))
        .flat_map(|turn| turn.blocks())
        .filter_map(|block| match block {
            Block::Text { text, streaming: false } => Some(text.clone()),
            _ => None,
        })
        .collect()
}

/// `thread/compact/start` folds to one row on its own
/// turn — "Context compacted · 13k → 4.9k", before from the previous
/// turn's last request, after from the compaction turn's — from frames
/// recorded live on 25 Nov 2026 (`fixtures/codex/compact.jsonl`).
#[test]
fn a_compaction_folds_to_one_marker_row() {
    let (fold, deltas) = replay("compact.jsonl");
    let markers: Vec<&str> = deltas
        .iter()
        .filter_map(|delta| match delta {
            Delta::BlockAdded { block: Block::Marker { kind: MarkerKind::ContextCompacted, text }, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(markers, ["Context compacted \u{b7} 13k \u{2192} 4.9k"]);
    let compaction_turn = fold
        .builder
        .session()
        .turns
        .iter()
        .find_map(|turn| match turn {
            Turn::Assistant { blocks, .. } if blocks.iter().any(|block| matches!(block, Block::Marker { .. })) => Some(blocks.clone()),
            _ => None,
        })
        .expect("a compaction turn");
    assert_eq!(compaction_turn.len(), 1, "the row stands alone on its turn: {compaction_turn:?}");
    assert!(!fold.turn_running(), "every turn settled");
}

#[test]
fn basic_replays_end_to_end() {
    let (fold, deltas) = replay("basic.jsonl");
    assert_eq!(
        fold.session_id(),
        Some("01a0d344-59b2-7513-a297-f3015556bce1"),
        "the server-minted session id is stored, never assumed"
    );
    assert_eq!(texts(&deltas), ["READY"], "the turn renders its whole message once");
    let started = deltas.iter().filter(|d| matches!(d, Delta::TurnStarted { .. })).count();
    assert_eq!(started, 2, "one user turn plus one assistant turn");
    let finished: Vec<&TurnMeta> = deltas
        .iter()
        .filter_map(|delta| match delta {
            Delta::TurnFinished { meta, .. } => Some(meta),
            _ => None,
        })
        .collect();
    assert_eq!(finished.len(), 1, "the completed turn finishes once");
    let meta = finished[0];
    assert_eq!(meta.tokens_in, 14918, "per-turn input comes from last, not total");
    assert_eq!(meta.tokens_out, 5);
    assert_eq!(meta.reasoning_tokens, 0);
    assert_eq!(meta.cached_tokens, 10624);
    assert_eq!(meta.duration_ms, 6048);
}

/// THE AGREEMENT TEST. The normal-path fixtures carry both lanes
/// (incremental deltas plus completed repeats); folding one with its
/// `item/agentMessage/delta` lines stripped must end on the transcript
/// folding it whole ends on. That is "agree modulo streaming
/// granularity": the two lanes describe the same content, and the fold
/// renders it once.
///
/// `interrupt.jsonl` is deliberately NOT in this loop: its streamed text
/// exists ONLY on the delta lane (no `item/completed` ever closes the
/// message), so stripping the deltas provably changes its transcript.
/// The next test pins that survival instead.
#[test]
fn delta_and_completed_lanes_agree() {
    for name in [
        "basic.jsonl",
        "approval.jsonl",
        "edit.jsonl",
        "read-search.jsonl",
        "thinking.jsonl",
        "todo.jsonl",
        "subagent.jsonl",
        "approval-default.jsonl",
        "error.jsonl",
        "image.jsonl",
        "resume.jsonl",
    ] {
        let lines = fixture_lines(name);
        let (whole, _) = replay(name);
        let stripped: Vec<String> =
            lines.iter().filter(|line| !is_agent_delta(line)).cloned().collect();
        assert!(
            stripped.len() < lines.len(),
            "{name} must actually contain delta lines"
        );
        let mut fold = CodexFold::new();
        for line in &stripped {
            let (_, frame) = decode_envelope(line).expect("fixture decodes");
            fold.apply(&frame);
        }
        assert_eq!(
            whole.builder.session().turns,
            fold.builder.session().turns,
            "{name}: the chunks must not change the finished transcript"
        );
    }
}

/// NO DOUBLE RENDER. The completed text appears exactly once although the
/// delta lane describes the same content a second time.
#[test]
fn each_completed_message_renders_exactly_once() {
    let (_, deltas) = replay("basic.jsonl");
    let readies = texts(&deltas).iter().filter(|text| *text == "READY").count();
    assert_eq!(readies, 1, "READY renders exactly once");
}

/// docs/90 1.4, (recorded live 30 Nov 2026, codex-cli
/// 0.172.0, `steer.jsonl`): a turn steered twice mid-answer. Codex echoes
/// each steer as a `userMessage` of the same turn, abandons the answer it
/// was writing and answers again under a new `agentMessage` item id; only
/// the finished answer completes. The fold shows each steer in its own
/// words — even when the turn's first submit recorded a bubble text — and
/// the finished answer once. The abandoned answer, which the person read,
/// stays above the first steer as written (A-022).
#[test]
fn a_steered_turn_folds_its_steers_and_keeps_the_answer_it_cut_short() {
    let mut fold = CodexFold::new();
    let turn = "01a22c83-987d-79f2-9975-f67e0ca5032c";
    fold.record_display_text(Some(turn), "write a 600 word essay with Baaz's notice", "write a 600 word essay");
    let mut deltas = Vec::new();
    for line in fixture_lines("steer.jsonl") {
        let (_, frame) = decode_envelope(&line).expect("fixture decodes");
        deltas.extend(fold.apply(&frame));
    }
    let users: Vec<&str> = deltas
        .iter()
        .filter_map(|d| match d {
            Delta::TurnStarted { turn: Turn::User { text, .. } } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(users, ["write a 600 word essay", "actually, make it bullet points only", "and give it a short title"]);
    let answers = texts(&deltas);
    assert_eq!(answers.len(), 2, "the cut-short answer and the finished one: {answers:?}");
    assert!(answers[0].starts_with("# Why Cities Should Plant More Street Trees"), "the answer read before the steer");
    assert!(answers[0].ends_with("especially older"), "kept as written, not completed");
    assert!(answers[1].starts_with("# More Trees, Better Streets"), "the finished bullet answer");
    assert_eq!(deltas.iter().filter(|d| matches!(d, Delta::TurnFinished { .. })).count(), 1);
}

#[test]
fn replaying_an_answer_echo_keeps_the_next_identical_answer_pending() {
    let mut fold = CodexFold::new();
    let echo = |fold: &mut CodexFold, id: &str| {
        let line = serde_json::json!({"method":"item/completed","params":{"threadId":"th","turnId":"t","item":{
            "type":"userMessage","id":id,"content":[{"type":"text","text":"Blue","text_elements":[]}]
        }}});
        step_line(fold, &line.to_string(), &mut |_| {});
    };
    fold.answered_asks(&[], "Blue");
    echo(&mut fold, "first");
    fold.answered_asks(&[], "Blue");
    echo(&mut fold, "first");
    echo(&mut fold, "second");
    echo(&mut fold, "second");
    assert!(fold.builder.session().turns.iter().all(|turn| !matches!(turn, Turn::User { .. })));
    echo(&mut fold, "typed");
    assert!(fold.builder.has_turn("typed"), "a later ordinary message with those words draws");
}

/// docs/90 (recorded live 3 Dec 2026, codex-cli 0.172.0,
/// `async-questions.jsonl`): Codex asks two questions and goes on
/// working. Each is a card the app can answer; the answer is one message
/// that steers the turn, drawn once, as the cards. the `sleep` it
/// waits in draws nothing.
#[test]
fn questions_a_turn_goes_on_past_are_cards_until_answered() {
    let shown = |fold: &CodexFold| fold.builder.session().turns.iter().flat_map(|turn| turn.blocks()).cloned().collect::<Vec<_>>();
    let cards = |blocks: &[Block]| {
        blocks
            .iter()
            .filter_map(|block| match block {
                Block::Question { prompt, options, answer, .. } => Some((prompt.clone(), options.iter().map(|o| o.label.clone()).collect::<Vec<_>>(), answer.clone())),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let lines: Vec<String> = fixture_lines("async-questions.jsonl")
        .iter()
        .map(|line| serde_json::from_str::<Value>(line).expect("json")["frame"].to_string())
        .collect();
    let steered = lines.iter().position(|line| line.contains("userMessage") && line.contains("Name: Kite")).expect("the person's answer");
    let mut asked = CodexFold::new();
    let mut events = Vec::new();
    for line in &lines[..steered] {
        step_line(&mut asked, line, &mut |event| events.push(event));
    }
    let raised: Vec<_> = events.iter().filter_map(|event| match event { ProviderEvent::QuestionRaised { question_id, headline, .. } => Some((question_id.clone(), headline.clone())), _ => None }).collect();
    let [(first, headline)] = &raised[..] else { panic!("told once: {raised:?}") };
    assert!(!first.contains(':'), "the app splits block keys on it");
    assert_eq!(headline, "Which colour should I use: red or blue?");
    let blocks = shown(&asked);
    assert_eq!(cards(&blocks), [
        ("Which colour should I use: red or blue?".to_owned(), vec!["Red".to_owned(), "Blue".to_owned()], None),
        ("What name should I use for the app?".to_owned(), Vec::new(), None),
    ]);
    assert_eq!(blocks.len(), 2, "no text beside the cards and no card for the wait: {blocks:?}");
    let pending = asked.pending_asks();
    assert_eq!(pending.len(), 2);

    // Answered on the cards: one message, and no bubble for its echo.
    let answers = [(pending[0].0.clone(), "Blue".to_owned()), (pending[1].0.clone(), "Kite".to_owned())];
    let (_, words) = asked.answer_message(first, &answers).expect("waiting");
    assert_eq!(words, "Which colour should I use: red or blue?\nBlue\n\nWhat name should I use for the app?\nKite");
    asked.answered_asks(&answers, &words);
    let echo = lines[steered].replace("Which colour? Blue\\nName: Kite", &words.replace('\n', "\\n"));
    assert_ne!(echo, lines[steered]);
    let users = asked.builder.session().turns.iter().filter(|turn| matches!(turn, Turn::User { .. })).count();
    for line in std::iter::once(&echo).chain(&lines[steered + 2..]) {
        step_line(&mut asked, line, &mut |_| {});
    }
    assert_eq!(asked.builder.session().turns.iter().filter(|turn| matches!(turn, Turn::User { .. })).count(), users, "the cards are the answer");
    let given: Vec<_> = cards(&shown(&asked)).into_iter().map(|(_, _, answer)| answer).collect();
    assert_eq!(given, [Some(Answer { selected: vec![1], other: None }), Some(Answer { selected: Vec::new(), other: Some("Kite".to_owned()) })]);
    assert!(asked.answer_message(first, &answers).is_none(), "answered once");

    // The turn ends on them (AT-J1): still cards, and the answer is the
    // next message instead of a steer. A message written in the composer
    // after that answers them too.
    let done = r#"{"method":"turn/completed","params":{"threadId":"th","turn":{"id":"TURN","status":"completed","items":[]}}}"#;
    let mut ended = CodexFold::new();
    for line in &lines[..steered] {
        step_line(&mut ended, line, &mut |_| {});
    }
    let (Some(turn), _) = ended.answer_message(first, &answers).expect("waiting") else { panic!("a live turn is steered") };
    step_line(&mut ended, &done.replace("TURN", &turn), &mut |_| {});
    assert_eq!(cards(&shown(&ended)).len(), 2);
    assert_eq!(ended.answer_message(first, &answers), Some((None, words.clone())), "nothing left to steer");
    for line in [
        r#"{"method":"turn/started","params":{"threadId":"th","turn":{"id":"t-next","status":"inProgress","items":[]}}}"#,
        r#"{"method":"item/completed","params":{"threadId":"th","turnId":"t-next","item":{"type":"userMessage","id":"u-next","clientId":null,"content":[{"type":"text","text":"red, and call it Kite","text_elements":[]}]}}}"#,
    ] {
        step_line(&mut ended, line, &mut |_| {});
    }
    assert!(cards(&shown(&ended)).is_empty() && ended.pending_asks().is_empty(), "written instead");

    // Answered in the composer, or never: the message stands as text.
    let (_, deltas) = replay("async-questions.jsonl");
    assert!(deltas.iter().any(|delta| matches!(delta, Delta::BlockUpdated { block: Block::Question { answer: Some(_), .. }, .. })), "the app hears it no longer waits");
    let mut written = CodexFold::new();
    for line in &lines {
        step_line(&mut written, line, &mut |_| {});
    }
    let blocks = shown(&written);
    assert!(cards(&blocks).is_empty(), "{blocks:?}");
    assert!(blocks.iter().any(|block| matches!(block, Block::Text { text, streaming: false } if text.starts_with("Which colour should I use") && text.ends_with("for the app?"))), "{blocks:?}");
    assert!(written.pending_asks().is_empty());
}

/// docs/90 (Phase 6, live: a 2000-word answer read "Working…" for
/// a minute and landed whole): the message is on screen from its first
/// chunk, grows with each one, and its completion settles that same
/// block. A steer ends the answer being written where it stands (A-022):
/// it settles once at the steer, the new answer once at its completion,
/// and nothing is taken out.
#[test]
fn a_message_is_drawn_as_it_is_written() {
    let mut fold = CodexFold::new();
    let mut deltas = Vec::new();
    let (mut grew, mut replaced, mut settled) = (0, 0, 0);
    for line in fixture_lines("steer.jsonl") {
        let (_, frame) = decode_envelope(&line).expect("fixture decodes");
        let step = fold.apply(&frame);
        for delta in &step {
            match delta {
                Delta::BlockAdded { block: Block::Text { streaming, .. }, .. } => assert!(streaming, "a message starts streaming"),
                Delta::TextDelta { .. } => grew += 1,
                Delta::BlockRemoved { .. } => replaced += 1,
                Delta::BlockUpdated { block: Block::Text { streaming: false, .. }, .. } => settled += 1,
                _ => {}
            }
        }
        if replaced == 0 && grew == 100 {
            let shown: Vec<_> = fold.builder.session().turns.iter().flat_map(|turn| turn.blocks()).collect();
            assert!(matches!(shown.last(), Some(Block::Text { text, streaming: true }) if text.len() > 300), "on screen while it streams: {shown:?}");
        }
        deltas.extend(step);
    }
    assert!(grew > 600, "each later chunk grows the block: {grew}");
    assert_eq!((replaced, settled), (0, 2), "the cut-short message settles at the steer; the answer settles in place");
    assert!(fold.open_messages.is_empty());
    assert_eq!(texts(&deltas).len(), 2);
}

/// THE INTERRUPTION TEST. `interrupt.jsonl` streams 374 delta chunks of
/// real text and then ends at `turn/completed` with `status:"interrupted"`
/// — no `item/completed` ever closes the assistant message. The turn must
/// still render what it produced: without the fallback lane this replay
/// folds to a lone user turn, not even a `TurnFinished`.
#[test]
fn interrupted_turn_renders_streamed_text() {
    let (_, deltas) = replay("interrupt.jsonl");
    let rendered: String = texts(&deltas).join("");
    assert!(
        rendered.contains("1 — Starting gently."),
        "the first streamed chunk survives: {rendered:.120}…"
    );
    assert!(
        rendered.contains("69 — One"),
        "the last streamed chunk survives: …{tail}",
        tail = rendered.chars().rev().take(120).collect::<String>()
    );
    let finished =
        deltas.iter().filter(|d| matches!(d, Delta::TurnFinished { .. })).count();
    assert_eq!(finished, 1, "the interrupted turn still finishes once");
    let started =
        deltas.iter().filter(|d| matches!(d, Delta::TurnStarted { .. })).count();
    assert_eq!(started, 2, "one user turn plus one assistant turn");
}

/// docs/90 the words a Stop cut off are offered once for Codex,
/// with the thread they belong to; a lost child's settle and a turn that
/// ended by itself offer nothing.
#[test]
fn the_words_a_stop_cut_off_are_offered_once() {
    let (mut fold, deltas) = replay("interrupt.jsonl");
    let (thread, words) = fold.take_cut_off().expect("a stopped reply");
    assert_eq!(Some(thread.as_str()), fold.session_id());
    assert_eq!(texts(&deltas).last(), Some(&words));
    assert!(fold.take_cut_off().is_none(), "once");
    for name in ["basic.jsonl", "steer.jsonl"] {
        assert!(replay(name).0.take_cut_off().is_none(), "{name}: nothing was cut off");
    }
    let lines = fixture_lines("interrupt.jsonl");
    let mut lost = CodexFold::new();
    for line in &lines[..lines.len() - 1] {
        lost.apply(&decode_envelope(line).expect("fixture decodes").1);
    }
    lost.abandon_live_turn("the session child exited");
    assert!(lost.take_cut_off().is_none(), "there is no child to hand them to");
}

/// Stripping the delta lane from the interrupted turn provably loses its
/// only content — the mirror of the agreement test above.
#[test]
fn interrupted_turn_without_deltas_renders_nothing() {
    let lines = fixture_lines("interrupt.jsonl");
    let stripped: Vec<String> =
        lines.iter().filter(|line| !is_agent_delta(line)).cloned().collect();
    assert!(stripped.len() < lines.len(), "the fixture must carry delta lines");
    let mut fold = CodexFold::new();
    let mut without_deltas = Vec::new();
    for line in &stripped {
        let (_, frame) = decode_envelope(line).expect("fixture decodes");
        without_deltas.extend(fold.apply(&frame));
    }
    assert!(
        texts(&without_deltas).is_empty(),
        "no completed lane, no content — the delta lane was the only copy"
    );
}

#[test]
fn a_turn_with_two_requests_counts_both() {
    // approval.jsonl updates usage twice for one turn: two model
    // requests (last 14293, then 14352; total 14293, then 28645). The
    // turn is both requests — 28645 — not the last one alone (the old
    // reading), and not the sum of the totals (42938).
    let lines = fixture_lines("approval.jsonl");
    let mut fold = CodexFold::new();
    let mut seen = Vec::new();
    for line in &lines {
        let (_, frame) = decode_envelope(line).expect("fixture decodes");
        if let Frame::Notification(notification) = &frame {
            if notification.usage().is_some() {
                seen.push((
                    notification.thread_id().unwrap_or_default().to_owned(),
                    notification.turn_id().unwrap_or_default().to_owned(),
                ));
            }
        }
        fold.apply(&frame);
    }
    assert_eq!(seen.len(), 2, "two usage updates pin the split");
    let (thread_id, turn_id) = &seen[1];
    let turn = fold.usage_for(thread_id, turn_id).expect("usage recorded");
    assert_eq!(turn.total_tokens, 28645, "both requests of the turn");
    // And the raw notification proves total differs: the trap is real.
    let raw_total = lines
        .iter()
        .filter_map(|line| decode_envelope(line).ok())
        .filter_map(|(_, frame)| match frame {
            Frame::Notification(notification) => {
                notification.usage().map(|usage| usage.total.total_tokens)
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(raw_total, [14293, 28645], "cumulative totals, never summed");
}

/// a tool-using turn makes several model requests and
/// Codex sends one usage update per request; `edit.jsonl` has three for
/// one turn (`last` out 110, 72, 5; `total` out 110, 182, 187). The turn
/// is 187 output tokens, not the last request's 5.
#[test]
fn a_turns_usage_counts_every_request_it_made() {
    let lines: Vec<String> = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/codex/edit.jsonl"
    ))
    .expect("fixture")
    .lines()
    .map(str::to_owned)
    .collect();
    let mut fold = CodexFold::new();
    let mut key = None;
    for line in &lines {
        let Ok((_, frame)) = decode_envelope(line) else { continue };
        if let Frame::Notification(notification) = &frame {
            if notification.usage().is_some() {
                key = Some((
                    notification.thread_id().unwrap_or_default().to_owned(),
                    notification.turn_id().unwrap_or_default().to_owned(),
                ));
            }
        }
        fold.apply(&frame);
    }
    let (thread, turn) = key.expect("a usage update");
    let usage = fold.usage_for(&thread, &turn).expect("usage recorded");
    assert_eq!(usage.output_tokens, 187);
    assert_eq!(usage.input_tokens, 45_194);
}

/// A resumed thread tells its last turn's last request before its turns
/// are read; it is not that turn's figure.
#[test]
fn a_resumed_turn_takes_no_figure_from_the_resumes_own_update() {
    let mut fold = CodexFold::new();
    let update = serde_json::json!({"method": "thread/tokenUsage/updated", "params": {"threadId": "t", "turnId": "a", "tokenUsage": {
        "total": {"totalTokens": 1000, "inputTokens": 900, "cachedInputTokens": 0, "outputTokens": 100, "reasoningOutputTokens": 0},
        "last": {"totalTokens": 50, "inputTokens": 45, "cachedInputTokens": 0, "outputTokens": 5, "reasoningOutputTokens": 0}}}});
    fold.apply(&crate::frame::decode_value(&update).expect("decodes"));
    assert!(fold.usage_for("t", "a").is_some(), "the update is read");
    let turn = serde_json::json!({"id": "a", "status": "completed", "items": [{"type": "agentMessage", "id": "m", "text": "Done."}]});
    let deltas = fold.apply_resume_turns("t", &[turn]);
    let meta = deltas.iter().find_map(|delta| match delta { Delta::TurnFinished { meta, .. } => Some(meta), _ => None }).expect("finishes");
    assert_eq!(meta.tokens_in, 0);
}

/// THE RESUME TEST. `resume.jsonl` records a thread started, one
/// turn, a fresh child, `thread/resume` by id, and one more turn. The
/// adapter folds history ONLY from the resume response's
/// `thread.turns[]` and live frames ONLY from the pump after it — the
/// pre-resume stream belonged to a dead child. Replay the file the
/// same way: skip everything up to the resume answer, fold the
/// history turns from it, then fold the later live frames. Each turn
/// renders once, the new turn appends after history, the finish
/// footers name the resumed model, and repeating the resume folds
/// nothing twice.
#[test]
fn resume_fixture_folds_history_once_then_appends_the_new_turn() {
    use crate::child::{resume_ids, resume_turns};

    let lines = fixture_lines("resume.jsonl");
    let mut fold = CodexFold::new();
    let mut deltas = Vec::new();
    let mut resumed = false;
    let mut history_turns = 0;
    for line in &lines {
        let (_, frame) = decode_envelope(line).expect("fixture decodes");
        if !resumed {
            if let Frame::Response { id, result } = &frame {
                if id.as_u64() == Some(102) {
                    let (thread_id, session_id, model) =
                        resume_ids(result).expect("resume answers thread ids");
                    assert_eq!(
                        thread_id, session_id,
                        "a fresh thread mints equal ids"
                    );
                    assert_eq!(model, "gpt-5.6-sol", "the resumed model is known");
                    fold.set_model(&model);
                    let turns = resume_turns(result);
                    history_turns = turns.len();
                    deltas.extend(fold.apply_resume_turns(&thread_id, &turns));
                    resumed = true;
                }
            }
            continue;
        }
        deltas.extend(fold.apply(&frame));
    }
    assert!(resumed, "the fixture must carry the thread/resume answer");
    assert_eq!(history_turns, 1, "one history turn resumes");
    // History first: the R1 prompt, its answer, and its finish.
    let users: Vec<&str> = deltas
        .iter()
        .filter_map(|delta| match delta {
            Delta::TurnStarted { turn: Turn::User { text, .. } } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        users,
        ["Say R1 and nothing else", "Say R2 and nothing else"],
        "history prompt then the new prompt, each once: {users:?}"
    );
    assert_eq!(
        texts(&deltas),
        ["R1", "R2"],
        "history answer then the new answer, each once"
    );
    let finished: Vec<&TurnMeta> = deltas
        .iter()
        .filter_map(|delta| match delta {
            Delta::TurnFinished { meta, .. } => Some(meta),
            _ => None,
        })
        .collect();
    assert_eq!(finished.len(), 2, "history turn and new turn both finish");
    for meta in &finished {
        assert_eq!(meta.model, "gpt-5.6-sol", "footers name the resumed model");
    }
    // Repeating the resume folds nothing twice.
    let mut replay = Vec::new();
    for line in &lines {
        let (_, frame) = decode_envelope(line).expect("fixture decodes");
        if let Frame::Response { id, result } = &frame {
            if id.as_u64() == Some(102) {
                let (thread_id, _, _) = resume_ids(result).expect("resume parses");
                replay.extend(fold.apply_resume_turns(&thread_id, &resume_turns(result)));
            }
        }
    }
    assert!(replay.is_empty(), "a second resume replays nothing: {replay:?}");
}

#[test]
fn rate_limit_pushes_feed_the_account_snapshot() {
    // Through the real fold: `CodexFold::apply_notification`'s
    // `RateLimitsUpdated` arm is what feeds the snapshot. Calling
    // `AccountSnapshot::observe` directly would pass even with that arm
    // deleted.
    assert!(
        CodexFold::new().account().label().is_none(),
        "no reading seen, no login claimed"
    );
    let (fold, _) = replay("basic.jsonl");
    let label = fold.account().label().expect("a push was seen");
    assert!(label.contains("19%"), "live meter label: {label}");
}

#[test]
fn pushes_and_read_answers_feed_one_structured_report() {
    // The card's shape, not a label: window lengths label the
    // windows, percents scale to fractions, resets ride along — from
    // a push and from a bare `account/rateLimits/read` answer alike.
    let mut snapshot = AccountSnapshot::default();
    assert!(snapshot.usage_report().is_none(), "no reading, no report");
    snapshot.observe(&serde_json::json!({
        "rateLimits": {
            "planType": "prolite",
            "primary": {"usedPercent": 19, "windowDurationMins": 10080, "resetsAt": 1790588038},
            "secondary": {"usedPercent": 50, "windowDurationMins": 300, "resetsAt": 1790187000}
        }
    }));
    let report = snapshot.usage_report().expect("a push was seen");
    assert_eq!(report.plan.as_deref(), Some("prolite"));
    assert_eq!(report.windows.len(), 2);
    assert_eq!(report.windows[0].label, "Weekly");
    assert!((report.windows[0].used_fraction - 0.19).abs() < 1e-9);
    assert_eq!(report.windows[1].label, "Session · 5h");
    assert!((report.windows[1].used_fraction - 0.50).abs() < 1e-9);
    // The read answer carries the same object bare, without the
    // push's `rateLimits` wrapping.
    let mut bare = AccountSnapshot::default();
    bare.observe(&serde_json::json!({
        "planType": "prolite",
        "primary": {"usedPercent": 85, "windowDurationMins": 10080, "resetsAt": 1790588038},
        "secondary": null
    }));
    let report = bare.usage_report().expect("a read was seen");
    assert_eq!(report.windows.len(), 1);
    assert_eq!(report.windows[0].label, "Weekly");
}

/// Every `CommandExecutionStatus` in the schema maps off the spinner:
/// `failed` and `declined` must never render as still-executing.
#[test]
fn failed_and_declined_commands_do_not_spin() {
    fn fold_status(status: &str) -> ToolStatus {
        let line = format!(
            r#"{{"method":"item/completed","params":{{"threadId":"t","turnId":"u","item":{{"type":"commandExecution","id":"exec-1","command":"ls","status":"{status}","exitCode":1}}}}}}"#
        );
        let frame = crate::frame::decode_line(&line).expect("synthetic line decodes");
        let mut fold = CodexFold::new();
        let deltas = fold.apply(&frame);
        deltas
            .iter()
            .find_map(|delta| match delta {
                Delta::BlockAdded { block: Block::ToolCall { status, .. }, .. } => {
                    Some(*status)
                }
                _ => None,
            })
            .expect("a command execution folds to a shell card")
    }
    assert_eq!(fold_status("failed"), ToolStatus::Error);
    assert_eq!(fold_status("declined"), ToolStatus::Cancelled);
    assert_eq!(fold_status("inProgress"), ToolStatus::Running);
    assert_eq!(fold_status("completed"), ToolStatus::Error, "exit 1 is not success");
}

/// Reasoning items in the schema's object shape fold to thinking blocks:
/// with the extractor fixed, the reasoning arm is reachable again.
#[test]
fn reasoning_items_fold_to_thinking_blocks() {
    let line = r#"{"method":"item/completed","params":{"threadId":"t","turnId":"u","item":{"type":"reasoning","id":"rs_1","summary":[{"type":"summary_text","text":"planned"}],"content":[{"type":"reasoning_text","text":"trace"}]}}}"#;
    let frame = crate::frame::decode_line(line).expect("synthetic line decodes");
    let mut fold = CodexFold::new();
    let deltas = fold.apply(&frame);
    let thinking: Vec<&str> = deltas
        .iter()
        .filter_map(|delta| match delta {
            Delta::BlockAdded { block: Block::Thinking { text, .. }, .. } => {
                Some(text.as_str())
            }
            _ => None,
        })
        .collect();
    assert_eq!(thinking, ["plannedtrace"], "summary plus content, joined");
}

/// B12fix: Codex reasoning timing reaches the thinking card: the
/// wire's own span (`completedAtMs` past `startedAtMs`) when it timed
/// both ends, else the arrival clock from `item/started` — never a
/// frozen zero claimed as measured.
#[test]
fn reasoning_wire_timing_reaches_thinking_elapsed() {
    let line = r#"{"method":"item/completed","params":{"threadId":"t","turnId":"u","item":{"type":"reasoning","id":"rs_t","summary":[{"type":"summary_text","text":"planned"}],"content":[{"type":"reasoning_text","text":"trace"}],"startedAtMs":1000,"completedAtMs":6500}}}"#;
    let frame = crate::frame::decode_line(line).expect("synthetic line decodes");
    let mut fold = CodexFold::new();
    let deltas = fold.apply(&frame);
    let elapsed: Vec<u64> = deltas
        .iter()
        .filter_map(|delta| match delta {
            Delta::BlockAdded { block: Block::Thinking { elapsed_ms, .. }, .. } => Some(*elapsed_ms),
            _ => None,
        })
        .collect();
    assert_eq!(elapsed, [5_500], "the wire's 5.5 s span reaches the card: {elapsed:?}");
}

/// Final shell-card state under the running-card change: `item/started`
/// adds the card as running and the completion updates it in place
/// (`BlockUpdated`), so the final face is the last add-or-update per
/// card id — one entry per card, never one per delta.
fn shell_cards(deltas: &[Delta]) -> Vec<(ToolStatus, String, Vec<String>, Option<i32>)> {
    use std::collections::HashMap;
    let mut order: Vec<String> = Vec::new();
    let mut final_state: HashMap<String, (ToolStatus, String, Vec<String>, Option<i32>)> =
        HashMap::new();
    for delta in deltas {
        let block = match delta {
            Delta::BlockAdded { block, .. } | Delta::BlockUpdated { block, .. } => block,
            _ => continue,
        };
        if let Block::ToolCall {
            id,
            kind: ToolKind::Shell,
            status,
            target,
            body: ToolBody::Shell { output_lines, exit_code, .. },
            ..
        } = block
        {
            if !final_state.contains_key(id) {
                order.push(id.clone());
            }
            final_state.insert(
                id.clone(),
                (*status, target.clone(), output_lines.clone(), *exit_code),
            );
        }
    }
    order
        .into_iter()
        .filter_map(|id| final_state.remove(&id))
        .collect()
}

fn assistant_texts(deltas: &[Delta]) -> Vec<String> {
    texts(deltas)
}

/// Defects 2 and 3, pinned on `read-search.jsonl`: the card titles
/// the model's inner command (no `/bin/zsh -lc` wrapper) and shows
/// the run's captured output. Removing either fold arm fails this:
/// the wrapper strip or the `aggregatedOutput` join.
#[test]
fn shell_card_shows_inner_command_with_captured_output() {
    let (_, deltas) = replay("read-search.jsonl");
    let shells = shell_cards(&deltas);
    assert_eq!(shells.len(), 1, "one executed command, one card");
    let (status, target, output, exit_code) = &shells[0];
    assert_eq!(*status, ToolStatus::Success);
    assert!(
        !target.contains("/bin/zsh"),
        "the wrapper stays out of the title: {target}"
    );
    assert!(target.contains("rg"), "the model's command survives: {target}");
    assert_eq!(output, &["hello", "world", "./data.txt:3:gamma"]);
    assert_eq!(*exit_code, Some(0));
}

/// The `-c` wrapper unwraps one layer with POSIX quote rules, across
/// the shells the server uses — and nothing else. Removing the parser
/// (or the shell list) fails this: the naive first/last-byte strip
/// mangles the `'\''` idiom and `\"` escapes.
#[test]
fn display_command_unwraps_one_wrapper_layer_with_posix_quotes() {
    // Single-quoted inner, all known shells and both flags.
    for command in [
        "/bin/zsh -lc 'rg --files -g foo'",
        "/bin/bash -lc 'rg --files -g foo'",
        "bash -lc 'rg --files -g foo'",
        "sh -c 'rg --files -g foo'",
        "zsh -lc 'rg --files -g foo'",
        "/bin/zsh -c 'rg --files -g foo'",
    ] {
        assert_eq!(display_command(command), "rg --files -g foo", "{command}");
    }
    // The standard '\'' idiom: quote, end, escaped quote, quote.
    assert_eq!(
        display_command("/bin/zsh -lc 'echo it'\\''s fine'"),
        "echo it's fine"
    );
    // Double-quote escapes unescape; other backslashes survive.
    assert_eq!(display_command("/bin/zsh -lc \"rg \\\"quoted\\\"\""), "rg \"quoted\"");
    assert_eq!(
        display_command("/bin/zsh -lc \"rg --files -g '*'\""),
        "rg --files -g '*'"
    );
    // Anything else renders verbatim: a command that merely starts
    // with a shell path but is not a `-c` wrapper, an unknown shell,
    // a bare command, extra words after the single argument, and an
    // unterminated quote (not a word, never guessed).
    for verbatim in [
        "/bin/zsh script.sh",
        "/bin/zsh -l",
        "dash -c 'ls'",
        "ls /nonexistent-dir-xyz-123",
        "/bin/zsh -lc 'a' 'b'",
        "/bin/zsh -lc 'unterminated",
    ] {
        assert_eq!(display_command(verbatim), verbatim, "{verbatim}");
    }
}

/// The `error.jsonl` turn: a failed run folds to an `Error` card
/// carrying the daemon's own stderr, and the agent's reaction still
/// renders.
#[test]
fn failed_command_folds_to_error_card_with_output() {
    let (_, deltas) = replay("error.jsonl");
    let shells = shell_cards(&deltas);
    assert_eq!(shells.len(), 1);
    let (status, target, output, _) = &shells[0];
    assert_eq!(*status, ToolStatus::Error);
    assert_eq!(target, "ls /nonexistent-dir-xyz-123");
    assert!(output.iter().any(|line| line.contains("No such file")),
        "stderr survives: {output:?}");
    assert!(
        assistant_texts(&deltas).iter().any(|text| text == "DONE"),
        "the turn still answers"
    );
}

/// `edit.jsonl`: the `fileChange` item folds to a Wrote card with a
/// `+2/−0` chip, and the wire shows the approval that preceded it —
/// a `fileChange/requestApproval` the client accepted, then the
/// completed change. The fold cards both: the pending approval faces
/// with the path and the diff its `item/started` already reported,
/// and the completed change below it.
#[test]
fn file_change_folds_to_write_card_with_diff_stat() {
    let (_, deltas) = replay("edit.jsonl");
    // docs/90 7.7: the card is up (running) from `item/started` and the
    // completion replaces it in place: one card added, the last face
    // settled.
    let added = deltas
        .iter()
        .filter(|delta| matches!(delta, Delta::BlockAdded { block: Block::ToolCall { kind: ToolKind::Write, .. }, .. }))
        .count();
    assert_eq!(added, 1, "one file change, one card");
    let writes: Vec<_> = deltas
        .iter()
        .filter_map(|delta| match delta {
            Delta::BlockAdded { block, .. } | Delta::BlockUpdated { block, .. } => match block {
                Block::ToolCall { kind: ToolKind::Write, target, status, body: ToolBody::Edit { diff }, diff_stat, .. } => {
                    Some((target.clone(), *status, diff.clone(), *diff_stat))
                }
                _ => None,
            },
            _ => None,
        })
        .collect();
    assert_eq!(writes[0].1, ToolStatus::Running, "running from its start");
    let (target, status, diff, stat) = writes.last().expect("the settled card");
    assert!(target.ends_with("greet-codex.txt"), "target: {target}");
    assert_eq!(*status, ToolStatus::Success);
    let stat = stat.expect("the chip counts ride the card");
    assert_eq!((stat.added, stat.removed, stat.files), (2, 0, 1));
    assert_eq!((diff.added, diff.removed), (2, 0));
    // The approval round trip is on the wire beside it.
    let lines = fixture_lines("edit.jsonl");
    let asked = lines.iter().filter(|line| {
        line.contains("item/fileChange/requestApproval")
            && line.contains("server->client")
    }).count();
    let accepted = lines.iter().filter(|line| {
        line.contains("client->server")
            && line.contains("\"decision\"")
            && line.contains("\"accept\"")
    }).count();
    assert_eq!((asked, accepted), (1, 1), "asked once, accepted once");
}

/// `thinking.jsonl`: the client turn carries the `effort: "max"`
/// override, and the per-turn footer counts the reasoning the wire
/// reports. The reasoning items themselves arrive empty — no thinking
/// text exists on this wire even at max effort — so no `Thinking`
/// block is forged from nothing.
#[test]
fn thinking_effort_recorded_and_reasoning_counted() {
    let lines = fixture_lines("thinking.jsonl");
    let effort = lines
        .iter()
        .filter_map(|line| decode_envelope(line).ok())
        .filter_map(|(_, frame)| match frame {
            Frame::Request { method, params, .. } => {
                (method == "turn/start").then(|| {
                    params.get("effort").and_then(Value::as_str).map(str::to_owned)
                }).flatten()
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(effort, ["max"], "the override rides turn/start");
    let (_, deltas) = replay("thinking.jsonl");
    let thinking =
        deltas.iter().filter(|d| matches!(d, Delta::BlockAdded { block: Block::Thinking { .. }, .. })).count();
    assert_eq!(thinking, 0, "empty reasoning items render nothing");
    let finished: Vec<&TurnMeta> = deltas
        .iter()
        .filter_map(|delta| match delta {
            Delta::TurnFinished { meta, .. } => Some(meta),
            _ => None,
        })
        .collect();
    assert_eq!(finished.len(), 1);
    assert!(
        finished[0].reasoning_tokens > 0,
        "the wire's reasoning count reaches the footer"
    );
}

/// `todo.jsonl`: four `turn/plan/updated` frames fold to exactly one
/// `Todo` card — added once, rewritten wholesale on each later update
/// — ending with the final statuses. Removing the plan arm fails this:
/// the updates would render as prose alone with no structured block.
#[test]
fn todo_plan_updates_replace_one_structured_card() {
    let (_, deltas) = replay("todo.jsonl");
    let added: Vec<&Vec<TodoItem>> = deltas
        .iter()
        .filter_map(|delta| match delta {
            Delta::BlockAdded { block: Block::Todo { items }, .. } => Some(items),
            _ => None,
        })
        .collect();
    assert_eq!(added.len(), 1, "four updates, one card: {deltas:?}");
    assert_eq!(
        added[0].iter().map(|item| item.label.as_str()).collect::<Vec<_>>(),
        ["List files", "Read notes.txt", "Summarize contents"]
    );
    // The added card is the FIRST update's snapshot: "List files" is
    // already running, the rest still pending.
    assert_eq!(
        added[0].iter().map(|item| item.state).collect::<Vec<_>>(),
        [TodoState::Running, TodoState::Pending, TodoState::Pending]
    );
    let updated: Vec<(&str, usize, &Vec<TodoItem>)> = deltas
        .iter()
        .filter_map(|delta| match delta {
            Delta::BlockUpdated {
                turn_id,
                block_index,
                block: Block::Todo { items },
            } => Some((turn_id.as_str(), *block_index, items)),
            _ => None,
        })
        .collect();
    assert_eq!(updated.len(), 3, "updates two through four rewrite: {updated:?}");
    // The LAST rewrite carries the latest statuses: every step done.
    // Replace, never append — the first update's `inProgress` is gone,
    // not stacked under a second card.
    assert!(
        updated[2].2.iter().all(|item| item.state == TodoState::Done),
        "the final update completes every step: {:?}",
        updated[2].2
    );
    // Every rewrite addresses the added card's own index on the same
    // turn: a rewrite anywhere else would fork the transcript.
    let added_at = deltas
        .iter()
        .position(|delta| {
            matches!(delta, Delta::BlockAdded { block: Block::Todo { .. }, .. })
        })
        .expect("the card is added");
    let (added_turn, added_index) = match &deltas[added_at] {
        Delta::BlockAdded { turn_id, .. } => (turn_id.clone(), {
            deltas[..added_at]
                .iter()
                .filter(|delta| {
                    matches!(delta, Delta::BlockAdded { turn_id: id, .. } if id == turn_id)
                })
                .count()
        }),
        _ => unreachable!(),
    };
    for (turn_id, block_index, _) in &updated {
        assert_eq!(*turn_id, added_turn, "same turn");
        assert_eq!(*block_index, added_index, "same card");
    }
    // The model's own progress prose still renders beside the card —
    // the card structures the plan, it does not silence the commentary.
    let rendered = assistant_texts(&deltas).join("\n");
    assert!(rendered.contains("DONE"), "the turn still answers");
}

/// `subagent.jsonl`: the delegation opens one
/// `SubAgent` card, named by its path; the subagent thread's own words
/// and command fill that card — never the lead's transcript — and the
/// card ends done with the subagent's turn. The subagent reporting back
/// to its parent adds no second card, and the `wait` plumbing reads in
/// words, not as the raw item type.
#[test]
fn subagent_delegations_card_with_paths() {
    let (fold, deltas) = replay("subagent.jsonl");
    let added: Vec<_> = deltas
        .iter()
        .filter_map(|delta| match delta {
            Delta::BlockAdded { block: Block::ToolCall { kind: ToolKind::SubAgent, target, status, .. }, .. } => {
                Some((target.clone(), *status))
            }
            _ => None,
        })
        .collect();
    assert_eq!(added, [("/root/read_notes".to_owned(), ToolStatus::Running)], "one card per subagent");
    let session = fold.builder.session();
    let lead: Vec<&Block> = session
        .turns
        .iter()
        .flat_map(|turn| match turn {
            Turn::Assistant { blocks, .. } => blocks.iter().collect(),
            _ => Vec::new(),
        })
        .collect();
    let card = lead
        .iter()
        .find_map(|block| match block {
            Block::ToolCall { kind: ToolKind::SubAgent, status, body: ToolBody::SubAgent { turns }, .. } => Some((*status, turns)),
            _ => None,
        })
        .expect("the subagent's card");
    assert_eq!(card.0, ToolStatus::Success, "done with the subagent's own turn");
    let nested: Vec<&Block> = card
        .1
        .iter()
        .flat_map(|turn| match turn {
            Turn::Assistant { blocks, .. } => blocks.iter().collect(),
            _ => Vec::new(),
        })
        .collect();
    assert!(nested.iter().any(|block| matches!(block, Block::Text { text, .. } if text == "hello\nworld")), "its answer is in its card: {nested:?}");
    assert!(nested.iter().any(|block| matches!(block, Block::ToolCall { kind: ToolKind::Read, .. })), "its command (a read) is in its card");
    assert!(
        !lead.iter().any(|block| matches!(block, Block::Text { text, .. } if text.contains("hello"))),
        "the subagent's words are not the lead's"
    );
    assert!(!lead.iter().any(|block| matches!(block, Block::ToolCall { kind: ToolKind::Read | ToolKind::Shell, .. })), "nor its command");
    let generics: Vec<&str> = lead
        .iter()
        .filter_map(|block| match block {
            Block::Generic { kind, .. } => Some(kind.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(generics, ["Waited for subagents"], "the wait call reads in words");
}

/// `approval-default.jsonl`: the default profile asks before writing
/// outside the workspace — the request carries the model's own
/// reason — and after the accept the write completes and the turn
/// answers.
#[test]
fn approval_default_flow_asks_then_runs() {
    let lines = fixture_lines("approval-default.jsonl");
    let reasons: Vec<String> = lines
        .iter()
        .filter_map(|line| decode_envelope(line).ok())
        .filter_map(|(_, frame)| match frame {
            Frame::Request { method, params, .. } => {
                (method == "item/commandExecution/requestApproval").then(|| {
                    params.get("reason").and_then(Value::as_str).map(str::to_owned)
                }).flatten()
            }
            _ => None,
        })
        .collect();
    assert_eq!(reasons.len(), 1);
    assert!(
        reasons[0].contains("outside-codex.txt"),
        "the model's own justification: {}",
        reasons[0]
    );
    let (_, deltas) = replay("approval-default.jsonl");
    let shells = shell_cards(&deltas);
    assert!(
        shells.iter().any(|(status, target, _, _)| {
            *status == ToolStatus::Success && target.contains("outside-codex.txt")
        }),
        "the approved write ran: {shells:?}"
    );
    assert!(
        assistant_texts(&deltas).iter().any(|text| text == "DONE"),
        "the turn still answers"
    );
}

/// `image.jsonl`: the echoed `localImage` reference folds into the
/// user turn as an image attachment, and the turn answers.
#[test]
fn image_part_accepted_as_user_attachment() {
    let (_, deltas) = replay("image.jsonl");
    let users: Vec<_> = deltas
        .iter()
        .filter_map(|delta| match delta {
            Delta::TurnStarted { turn: Turn::User { text, attachments, .. } } => {
                Some((text.clone(), attachments.clone()))
            }
            _ => None,
        })
        .collect();
    assert_eq!(users.len(), 1);
    assert!(users[0].0.contains("three words"));
    assert_eq!(users[0].1.len(), 1, "the attached PNG rides the turn");
    assert_eq!(users[0].1[0].name, "tiny.png");
    assert!(matches!(users[0].1[0].kind, AttachmentKind::Image));
    assert!(
        assistant_texts(&deltas).iter().any(|text| text.contains("DONE")),
        "the turn saw the image and answered"
    );
}

/// A submit carrying `display_text` bubbles the short text, not the
/// whole echoed input; without one the echo renders as before.
#[test]
fn submit_display_text_replaces_the_echoed_bubble() {
    fn user_completed(turn_id: &str, item_id: &str, text: &str) -> String {
        serde_json::json!({
            "_dir": "server->client",
            "frame": {
                "method": "item/completed",
                "params": {
                    "item": {
                        "type": "userMessage",
                        "id": item_id,
                        "clientId": null,
                        "content": [{"type": "text", "text": text, "text_elements": []}],
                    },
                    "threadId": "thread-1",
                    "turnId": turn_id,
                    "completedAtMs": 1790250868,
                },
            },
        })
        .to_string()
    }
    fn user_texts(deltas: &[Delta]) -> Vec<String> {
        deltas
            .iter()
            .filter_map(|delta| match delta {
                Delta::TurnStarted { turn: Turn::User { text, .. } } => Some(text.clone()),
                _ => None,
            })
            .collect()
    }
    let full = "Continuing a session handed off from Claude Code. Context follows.\n## Original goal\nRename Ledger to Journal";
    let short = "Handed off from Claude Code: Rename Ledger to Journal (1 recent turns, 0 open todos, 0 files touched)";
    // Keyed by the turn the submit creates: the ack's turn id wins.
    let mut fold = CodexFold::new();
    fold.record_display_text(Some("turn-1"), full, short);
    let (_, frame) =
        decode_envelope(&user_completed("turn-1", "item-1", full)).expect("envelope decodes");
    assert_eq!(user_texts(&fold.apply(&frame)), [short]);
    // Without a display text the echoed input renders whole, as before.
    let mut fold = CodexFold::new();
    let (_, frame) =
        decode_envelope(&user_completed("turn-9", "item-9", full)).expect("envelope decodes");
    assert_eq!(user_texts(&fold.apply(&frame)), [full]);
    // The text key covers an echo naming an unrecorded turn.
    let mut fold = CodexFold::new();
    fold.record_display_text(None, full, short);
    let (_, frame) =
        decode_envelope(&user_completed("turn-other", "item-2", full)).expect("envelope decodes");
    assert_eq!(user_texts(&fold.apply(&frame)), [short]);
    // An identical display records nothing: the typed text stands.
    let mut fold = CodexFold::new();
    fold.record_display_text(Some("turn-3"), full, full);
    let (_, frame) =
        decode_envelope(&user_completed("turn-3", "item-3", full)).expect("envelope decodes");
    assert_eq!(user_texts(&fold.apply(&frame)), [full]);
}

/// X1: `turn/started` alone opens the assistant turn, so the view
/// goes running the moment Codex starts — not at its first completed
/// item. Repeating the start opens nothing twice.
#[test]
fn turn_started_alone_opens_the_assistant_turn() {
    fn started(turn_id: &str) -> String {
        serde_json::json!({
            "_dir": "server->client",
            "frame": {
                "method": "turn/started",
                "params": {
                    "threadId": "thread-1",
                    "turn": {"id": turn_id, "status": "inProgress"},
                },
            },
        })
        .to_string()
    }
    let mut fold = CodexFold::new();
    let (_, frame) = decode_envelope(&started("turn-1")).expect("envelope decodes");
    let deltas = fold.apply(&frame);
    assert_eq!(deltas.len(), 1, "the start opens one turn, drew {deltas:?}");
    match &deltas[0] {
        Delta::TurnStarted { turn: Turn::Assistant { id, .. } } => {
            assert_eq!(id, "turn-1", "the open turn owns the started turn id");
        }
        other => panic!("a start must open the assistant turn, opened {other:?}"),
    }
    assert_eq!(fold.current_turn(), Some("turn-1"), "the start names the current turn");
    let (_, frame) = decode_envelope(&started("turn-1")).expect("envelope decodes");
    assert!(fold.apply(&frame).is_empty(), "a re-delivered start opens nothing twice");
}

/// `turn/diff/updated` is carried, never rendered: folding those
/// lines alone yields no deltas.
#[test]
fn turn_diff_moves_no_transcript() {
    let lines = fixture_lines("edit.jsonl");
    let mut fold = CodexFold::new();
    let mut deltas = Vec::new();
    let mut count = 0;
    for line in &lines {
        let (_, frame) = decode_envelope(line).expect("fixture decodes");
        if matches!(
            frame,
            Frame::Notification(Notification::TurnDiff { .. })
        ) {
            count += 1;
            deltas.extend(fold.apply(&frame));
        }
    }
    assert!(count > 0, "the fixture must carry turn/diff/updated");
    assert!(deltas.is_empty(), "carried, never rendered");
}

/// Fold fixture lines up to (and including) the n-th server approval
/// request: the point where the ask waits and nothing later has
/// answered or run yet. Returns the fold, its deltas so far, and the
/// index the rest of the replay continues from.
fn fold_until_approval(lines: &[String], n: usize) -> (CodexFold, Vec<Delta>, usize) {
    let mut fold = CodexFold::new();
    let mut deltas = Vec::new();
    let mut seen = 0;
    for (index, line) in lines.iter().enumerate() {
        let (_, frame) = decode_envelope(line).expect("fixture decodes");
        let is_ask = matches!(&frame, Frame::Request { method, .. } if method.contains("requestApproval"));
        deltas.extend(fold.apply(&frame));
        if is_ask {
            seen += 1;
            if seen == n {
                return (fold, deltas, index + 1);
            }
        }
    }
    panic!("fewer than {n} approval requests");
}

/// One pending approval card from `deltas`, when exactly one was added.
fn added_approval(deltas: &[Delta]) -> Block {
    let mut cards: Vec<Block> = deltas
        .iter()
        .filter_map(|delta| match delta {
            Delta::BlockAdded { block: card @ Block::Approval { .. }, .. } => {
                Some(card.clone())
            }
            _ => None,
        })
        .collect();
    assert_eq!(cards.len(), 1, "one asked approval, one card: {deltas:?}");
    cards.pop().expect("counted")
}

/// `approval-default.jsonl`: the command approval cards as pending with
/// the four decision tokens — command + cwd + the model's reason, never
/// raw JSON, never an item id — and the accept settles it to allowed as
/// the write runs. The ask itself moves no card; a press that reached
/// Codex takes the buttons (`a_pressed_choice_settles_the_card_at_once`)
/// and the completing item settles the verdict.
#[test]
fn command_approval_cards_pending_face_then_settles_on_completion() {
    let lines = fixture_lines("approval-default.jsonl");
    let (mut fold, ask, rest_at) = fold_until_approval(&lines, 1);
    match added_approval(&ask) {
        Block::Approval { tool, command, reason, cwd, state, choices, body_kind, .. } => {
            assert_eq!(tool, "Bash");
            assert_eq!(body_kind, ApprovalBodyKind::Command, "a shell ask reads as a command");
            assert_eq!(state, ApprovalState::Pending);
            assert!(command.contains("outside-codex.txt"), "the inner command: {command}");
            assert!(!command.contains("/bin/zsh"), "the wrapper stays out: {command}");
            assert_eq!(cwd, "/tmp/w4b/work");
            assert!(reason.contains("outside-codex.txt"), "the model's reason: {reason}");
            assert!(!reason.contains("exec-"), "no item ids: {reason}");
            assert!(!reason.contains('{'), "no raw JSON: {reason}");
            let ids: Vec<&str> = choices.iter().map(|choice| choice.id.as_str()).collect();
            assert_eq!(
                ids,
                ["accept", "accept-for-session", "decline"],
                "Codex approval choices use the shared decision IDs"
            );
            let labels: Vec<&str> =
                choices.iter().map(|choice| choice.label.as_str()).collect();
            assert_eq!(labels, ["Once", "This session", "Deny"]);
        }
        other => panic!("an approval card, got {other:?}"),
    }
    assert!(
        !ask.iter().any(|delta| matches!(
            delta,
            Delta::BlockUpdated { block: Block::Approval { .. }, .. }
        )),
        "the ask moves no card"
    );
    let mut rest = Vec::new();
    for line in &lines[rest_at..] {
        let (_, frame) = decode_envelope(line).expect("fixture decodes");
        rest.extend(fold.apply(&frame));
    }
    let settled: Vec<&Delta> = rest
        .iter()
        .filter(|delta| {
            matches!(
                delta,
                Delta::BlockUpdated { block: Block::Approval { state: ApprovalState::AllowedOnce { .. }, .. }, .. }
            )
        })
        .collect();
    assert_eq!(settled.len(), 1, "the completion settles the card, once");
    let cards: Vec<&Delta> = ask
        .iter()
        .chain(rest.iter())
        .filter(|delta| matches!(delta, Delta::BlockAdded { block: Block::Approval { .. }, .. }))
        .collect();
    assert_eq!(cards.len(), 1, "settling updates the card, never cards twice");
    assert!(
        ask.iter().chain(rest.iter()).any(|delta| matches!(
            delta,
            Delta::BlockAdded {
                block: Block::ToolCall { kind: ToolKind::Shell, status: ToolStatus::Success, .. },
                ..
            }
            | Delta::BlockUpdated {
                block: Block::ToolCall { kind: ToolKind::Shell, status: ToolStatus::Success, .. },
                ..
            }
        )),
        "the approved write ran"
    );
}

#[test]
fn a_unified_diff_is_numbered_from_its_own_headers() {
    let change = FileChangeEntry { path: "a.rs".into(), kind: "update".into(), diff: "@@ -3,2 +3,2 @@\n keep\n-old\n+new\n@@ -20 +20,2 @@ fn x\n keep\n+more\n".into() };
    let hunks = file_change_hunks(&[change]);
    assert_eq!(hunks.len(), 2);
    assert_eq!((hunks[0].lines.len(), hunks[0].lines[1].old_no), (3, Some(4)), "no header row: {hunks:?}");
    assert_eq!(hunks[1].lines[1].new_no, Some(21));
}

/// `edit.jsonl`: the `fileChange` request itself names no path and
/// no diff, but its item's `item/started` arrived first with both —
/// so the pending card faces with the path and carries the
/// diff, and the completing change settles it to allowed with the
/// path and the diff on the card below. An ask for an item never
/// seen keeps the honest reasonless text.
#[test]
fn file_change_approval_cards_honestly_then_settles_with_diff() {
    let lines = fixture_lines("edit.jsonl");
    let (mut fold, ask, rest_at) = fold_until_approval(&lines, 1);
    match added_approval(&ask) {
        Block::Approval { tool, command, reason, state, choices, body_kind, changes, .. } => {
            assert_eq!(tool, "Edit");
            assert_eq!(body_kind, ApprovalBodyKind::FileWrite, "a file-change ask reads as a file write");
            assert_eq!(state, ApprovalState::Pending);
            assert!(
                command.ends_with("greet-codex.txt"),
                "the remembered path faces the card: {command}"
            );
            assert_eq!((changes.len(), changes[0].added, changes[0].removed), (1, 2, 0), "the card carries the change");
            assert!(changes[0].hunks[0].lines.iter().any(|line| line.text == "hello there"), "{changes:?}");
            assert!(
                !reason.contains("did not say why"),
                "a previewed ask no longer pleads ignorance: {reason}"
            );
            assert_eq!(choices.len(), 3, "Once, This session, Deny: the lane's answers in the one vocabulary");
        }
        other => panic!("an approval card, got {other:?}"),
    }
    let mut rest = Vec::new();
    for line in &lines[rest_at..] {
        let (_, frame) = decode_envelope(line).expect("fixture decodes");
        rest.extend(fold.apply(&frame));
    }
    assert!(
        rest.iter().any(|delta| matches!(
            delta,
            Delta::BlockUpdated { block: Block::Approval { state: ApprovalState::AllowedOnce { .. }, .. }, .. }
        )),
        "the completing change settles the card to allowed"
    );
    assert!(
        rest.iter().any(|delta| matches!(
            delta,
            Delta::BlockAdded { block: Block::ToolCall { kind: ToolKind::Write, status: ToolStatus::Success, .. }, .. }
                | Delta::BlockUpdated { block: Block::ToolCall { kind: ToolKind::Write, status: ToolStatus::Success, .. }, .. }
        )),
        "the path and the diff land on the Wrote card below"
    );
}

/// Two remembered files face as "2 files" and carry both diffs whole
/// (the card folds a long one). Without the `item/started` memory the same ask would
/// card a bare "File change" — that is the assertion that fails
/// before the change.
#[test]
fn file_change_approval_carries_each_files_diff() {
    let long_add: String =
        (1..=50).map(|n| format!("line {n}")).collect::<Vec<_>>().join("\n");
    let started = serde_json::json!({
        "method": "item/started",
        "params": {
            "threadId": "th", "turnId": "t-1",
            "item": {
                "type": "fileChange", "id": "fc-2", "status": "inProgress",
                "changes": [
                    {"path": "/tmp/w/a.txt", "kind": {"type": "add"}, "diff": long_add},
                    {"path": "/tmp/w/b.txt", "kind": "modify",
                     "diff": "@@ -1,2 +1,2 @@\n-old\n+new\n ctx\n"},
                ],
            },
        },
    })
    .to_string();
    let ask = serde_json::json!({
        "id": 7,
        "method": "item/fileChange/requestApproval",
        "params": {
            "threadId": "th", "turnId": "t-1", "itemId": "fc-2",
            "startedAtMs": 1, "reason": "Please?", "grantRoot": null,
        },
    })
    .to_string();
    let mut fold = CodexFold::new();
    let mut deltas = Vec::new();
    for line in [&started, &ask] {
        let frame = crate::frame::decode_line(line).expect("synthetic frame decodes");
        deltas.extend(fold.apply(&frame));
    }
    match added_approval(&deltas) {
        Block::Approval { command, reason, changes, .. } => {
            assert_eq!(command, "2 files", "two files face as a count: {command}");
            assert_eq!(reason, "Please?", "the model's reason alone");
            let files: Vec<_> = changes.iter().map(|diff| (diff.path.as_str(), diff.added, diff.removed)).collect();
            assert_eq!(files, [("/tmp/w/a.txt", 50, 0), ("/tmp/w/b.txt", 1, 1)]);
        }
        other => panic!("an approval card, got {other:?}"),
    }
    // The completion drops the memory: a re-ask for the settled item
    // falls back to the honest reasonless text.
    let completed = serde_json::json!({
        "method": "item/completed",
        "params": {
            "threadId": "th", "turnId": "t-1",
            "item": {
                "type": "fileChange", "id": "fc-2", "status": "completed",
                "changes": [
                    {"path": "/tmp/w/a.txt", "kind": {"type": "add"}, "diff": long_add},
                ],
            },
        },
    })
    .to_string();
    let frame = crate::frame::decode_line(&completed).expect("completion decodes");
    deltas.extend(fold.apply(&frame));
    let frame = crate::frame::decode_line(&ask).expect("ask decodes");
    let reasked = fold.apply(&frame);
    match added_approval(&reasked) {
        Block::Approval { command, reason, .. } => {
            assert_eq!(command, "File change", "the memory is dropped: {command}");
            assert!(
                reason.contains("Please?"),
                "the re-ask keeps only its own reason: {reason}"
            );
        }
        other => panic!("an approval card, got {other:?}"),
    }
}

/// The fold contributes exactly one approval surface: `step_line` over
/// a `requestApproval` emits the card delta and never the tap — the
/// tap is the pump's routing business, and emitting both would double
/// every ask.
#[test]
fn folding_an_approval_request_emits_the_card_never_the_tap() {
    let envelope = fixture_lines("approval-default.jsonl")
        .into_iter()
        .find(|line| line.contains("item/commandExecution/requestApproval"))
        .expect("the ask on the wire");
    // The fixture records `{"_dir", "frame"}` envelopes; the live
    // `step_line` folds bare JSON-RPC frames, so the test hands it
    // the frame the envelope carries — feeding the envelope itself
    // decodes to nothing and cards nothing.
    let frame: Value = serde_json::from_str(&envelope).expect("fixture is JSON");
    let line = frame.get("frame").expect("envelope carries a frame").to_string();
    let mut fold = CodexFold::new();
    let mut events = Vec::new();
    step_line(&mut fold, &line, &mut |event| events.push(event));
    let cards = events
        .iter()
        .filter_map(|event| match event {
            ProviderEvent::Deltas { deltas, .. } => Some(deltas),
            _ => None,
        })
        .flatten()
        .filter(|delta| matches!(delta, Delta::BlockAdded { block: Block::Approval { .. }, .. }))
        .count();
    assert_eq!(cards, 1, "one ask, one card");
    assert!(
        !events.iter().any(|event| matches!(
            event,
            ProviderEvent::ApprovalRequested { .. }
        )),
        "the fold never taps: {events:?}"
    );
}

/// A gated execution reads pending ("Run") while open, done ("Ran")
/// once finished, and denied ("Denied") when the approval refused it —
/// and each terminal state settles the card the ask opened.
#[test]
fn gated_executions_read_pending_until_finished_or_denied() {
    fn request(item: &str) -> String {
        serde_json::json!({
            "id": 9,
            "method": "item/commandExecution/requestApproval",
            "params": {
                "threadId": "th", "turnId": "t-1", "itemId": item,
                "reason": "Run it?", "command": "make check", "cwd": "/tmp/work",
            },
        })
        .to_string()
    }
    fn completed(item: &str, status: &str) -> Frame {
        // The wire always carries `exitCode` on a finished execution
        // (see `approval-default.jsonl`); a completion without one is
        // not a clean finish, and the fold fails it closed to `Error`.
        let line = serde_json::json!({
            "method": "item/completed",
            "params": {
                "threadId": "th", "turnId": "t-1",
                "item": {"type": "commandExecution", "id": item, "command": "make check", "status": status, "exitCode": 0},
            },
        })
        .to_string();
        crate::frame::decode_line(&line).expect("synthetic completion decodes")
    }
    // Still open: the card reads pending and the approval waits.
    let mut fold = CodexFold::new();
    let frame = crate::frame::decode_line(&request("exec-1")).expect("ask decodes");
    let mut deltas = fold.apply(&frame);
    deltas.extend(fold.apply(&completed("exec-1", "inProgress")));
    let verbs: Vec<(&str, ToolStatus)> = deltas
        .iter()
        .filter_map(|delta| match delta {
            Delta::BlockAdded {
                block: Block::ToolCall { kind: ToolKind::Shell, verb, status, .. },
                ..
            } => Some((verb.as_str(), *status)),
            _ => None,
        })
        .collect();
    assert_eq!(verbs, [("Run", ToolStatus::Running)], "pending while open: {verbs:?}");
    assert!(
        !deltas.iter().any(|delta| matches!(
            delta,
            Delta::BlockUpdated { block: Block::Approval { .. }, .. }
        )),
        "an open execution settles nothing"
    );
    // Finished: the open card updates in place to done (never a
    // second card for the same command), and the approval settles.
    deltas.extend(fold.apply(&completed("exec-1", "completed")));
    assert!(
        deltas.iter().any(|delta| matches!(
            delta,
            Delta::BlockUpdated {
                block: Block::ToolCall { kind: ToolKind::Shell, verb, status: ToolStatus::Success, .. },
                ..
            } if verb == "Ran"
        )),
        "done updates the running card in place"
    );
    assert!(
        deltas.iter().any(|delta| matches!(
            delta,
            Delta::BlockUpdated { block: Block::Approval { state: ApprovalState::AllowedOnce { .. }, .. }, .. }
        )),
        "the finish settles the card to allowed"
    );
    // Declined by the person: denied verb and card, no run.
    let mut fold = CodexFold::new();
    let frame = crate::frame::decode_line(&request("exec-2")).expect("ask decodes");
    let mut deltas = fold.apply(&frame);
    fold.record_decision("exec-2", "decline");
    deltas.extend(fold.apply(&completed("exec-2", "declined")));
    assert!(
        deltas.iter().any(|delta| matches!(
            delta,
            Delta::BlockAdded {
                block: Block::ToolCall { kind: ToolKind::Shell, verb, status: ToolStatus::Cancelled, .. },
                ..
            } if verb == "Denied"
        )),
        "a refused execution reads denied"
    );
    assert!(
        deltas.iter().any(|delta| matches!(
            delta,
            Delta::BlockUpdated { block: Block::Approval { state: ApprovalState::Denied, .. }, .. }
        )),
        "the decline settles the card to denied"
    );
    // Declined with no press from the person (S4): an ask Codex
    // dropped reads not-run, never a denial nobody made.
    let mut fold = CodexFold::new();
    let frame = crate::frame::decode_line(&request("exec-3")).expect("ask decodes");
    let mut deltas = fold.apply(&frame);
    deltas.extend(fold.apply(&completed("exec-3", "declined")));
    assert!(
        deltas.iter().any(|delta| matches!(
            delta,
            Delta::BlockUpdated { block: Block::Approval { state: ApprovalState::Cancelled { reason: Some(reason) }, .. }, .. }
                if reason == CODEX_WITHDREW
        )),
        "an unanswered decline settles not-run: {deltas:?}"
    );
}

/// docs/90 2.6: a This session press (`acceptForSession`)
/// settles the card as "Allowed for this session", never "Allowed
/// once"; an Allow (`accept`) still settles allowed once. Commands and
/// file changes alike, and a stopped turn keeps the press's face.
#[test]
fn accept_for_session_settles_allowed_for_this_session() {
    fn request(method: &str, item: &str) -> Frame {
        let line = serde_json::json!({
            "id": 9,
            "method": method,
            "params": {
                "threadId": "th", "turnId": "t-1", "itemId": item,
                "reason": "Run it?", "command": "npm --version", "cwd": "/tmp/work",
            },
        })
        .to_string();
        crate::frame::decode_line(&line).expect("ask decodes")
    }
    fn completed(item: serde_json::Value) -> Frame {
        let line = serde_json::json!({
            "method": "item/completed",
            "params": {"threadId": "th", "turnId": "t-1", "item": item},
        })
        .to_string();
        crate::frame::decode_line(&line).expect("synthetic completion decodes")
    }
    fn settled(deltas: &[Delta]) -> Vec<ApprovalState> {
        deltas
            .iter()
            .filter_map(|delta| match delta {
                Delta::BlockUpdated { block: Block::Approval { state, .. }, .. } if *state != ApprovalState::Pending => {
                    Some(state.clone())
                }
                _ => None,
            })
            .collect()
    }
    let command = |item: &str| {
        serde_json::json!({"type": "commandExecution", "id": item, "command": "npm --version",
                           "status": "completed", "exitCode": 0, "durationMs": 40})
    };
    for (choice, for_session) in [("accept-for-session", true), ("accept", false)] {
        let mut fold = CodexFold::new();
        let mut deltas = fold.apply(&request("item/commandExecution/requestApproval", "exec-1"));
        fold.record_decision("exec-1", choice);
        deltas.extend(fold.apply(&completed(command("exec-1"))));
        let states = settled(&deltas);
        let want = if for_session {
            ApprovalState::AllowedForSession { exit_code: 0, duration_ms: 40 }
        } else {
            ApprovalState::AllowedOnce { exit_code: 0, duration_ms: 40 }
        };
        assert_eq!(states, [want], "{choice}: {states:?}");
    }
    // A file change pressed This session.
    let mut fold = CodexFold::new();
    let mut deltas = fold.apply(&request("item/fileChange/requestApproval", "edit-1"));
    fold.record_decision("edit-1", "accept-for-session");
    deltas.extend(fold.apply(&completed(serde_json::json!({
        "type": "fileChange", "id": "edit-1", "status": "completed",
        "changes": [{"path": "/tmp/work/a.txt", "kind": "add", "diff": "hi"}],
    }))));
    assert!(
        settled(&deltas).iter().any(|state| matches!(state, ApprovalState::AllowedForSession { .. })),
        "a file change pressed This session reads so: {deltas:?}"
    );
    // Pressed This session, then the turn stopped under the run: still
    // the press's face (failed-marked, as every stopped approved run).
    let mut fold = CodexFold::new();
    let started = crate::frame::decode_line(
        &serde_json::json!({
            "method": "turn/started",
            "params": {"threadId": "th", "turn": {"id": "t-1", "status": "inProgress", "items": []}},
        })
        .to_string(),
    )
    .expect("turn start decodes");
    let mut deltas = fold.apply(&started);
    deltas.extend(fold.apply(&request("item/commandExecution/requestApproval", "exec-2")));
    fold.record_decision("exec-2", "accept-for-session");
    let mut running = command("exec-2");
    running["status"] = "inProgress".into();
    let start_item = crate::frame::decode_line(
        &serde_json::json!({"method": "item/started", "params": {"threadId": "th", "turnId": "t-1", "item": running}})
            .to_string(),
    )
    .expect("item start decodes");
    deltas.extend(fold.apply(&start_item));
    let interrupted = crate::frame::decode_line(
        &serde_json::json!({
            "method": "turn/completed",
            "params": {"threadId": "th", "turn": {"id": "t-1", "status": "interrupted", "items": []}},
        })
        .to_string(),
    )
    .expect("turn end decodes");
    deltas.extend(fold.apply(&interrupted));
    assert!(
        settled(&deltas).iter().any(|state| matches!(state, ApprovalState::AllowedForSession { exit_code: 1, .. })),
        "a stopped run pressed This session keeps its face: {:?}",
        settled(&deltas)
    );
    // docs/90 2.11: and its command card never reads "Denied".
    let last_tool = deltas.iter().rev().find_map(|delta| match delta {
        Delta::BlockUpdated { block: Block::ToolCall { status, verb, .. }, .. } => Some((*status, verb.clone())),
        _ => None,
    });
    assert!(
        matches!(&last_tool, Some((ToolStatus::Error, verb)) if verb != "Denied"),
        "an allowed run the turn stopped is failed-marked, not denied: {last_tool:?}"
    );
}

/// A synthetic Codex frame for the docs/90 2.11 tests.
fn frame_of(value: serde_json::Value) -> Frame {
    crate::frame::decode_line(&value.to_string()).expect("synthetic frame decodes")
}

/// The choice ids on the one approval card `deltas` added.
fn card_choice_ids(deltas: &[Delta]) -> Vec<String> {
    match added_approval(deltas) {
        Block::Approval { choices, .. } => choices.into_iter().map(|choice| choice.id).collect(),
        other => panic!("an approval card, got {other:?}"),
    }
}

/// docs/90 2.11: "This session" is offered where Codex
/// takes it. A plain command ask takes `acceptForSession` although its
/// `availableDecisions` never lists it (probed twice: 2.6's control run
/// and 2.11's G0 — the list omits `decline` too, and both are honoured),
/// so its card keeps Once · This session · Deny. Any other kind of ask
/// (`writeStdin`, `humanCommand`, which the schema says takes only
/// accept, decline and cancel, or a kind not known yet) offers it only
/// when the request lists it.
#[test]
fn a_codex_card_offers_only_what_the_request_accepts() {
    let ask = |kind: Option<&str>, available: serde_json::Value| {
        let mut params = serde_json::json!({
            "threadId": "th", "turnId": "t-1", "itemId": "exec-1",
            "command": "npm --version", "cwd": "/tmp/work", "availableDecisions": available,
        });
        if let Some(kind) = kind {
            params["kind"] = kind.into();
        }
        CodexFold::new().apply(&frame_of(serde_json::json!({
            "id": 7, "method": "item/commandExecution/requestApproval", "params": params,
        })))
    };
    let untrusted = serde_json::json!(["accept", {"acceptWithExecpolicyAmendment": {"execpolicy_amendment": ["npm", "--version"]}}, "cancel"]);
    let with_session = ["accept", "accept-for-session", "decline"];
    let without = ["accept", "decline"];
    assert_eq!(card_choice_ids(&ask(None, untrusted.clone())), with_session, "a plain command takes This session off the list");
    assert_eq!(card_choice_ids(&ask(Some("command"), untrusted.clone())), with_session);
    assert_eq!(card_choice_ids(&ask(None, serde_json::Value::Null)), with_session, "an older server lists nothing");
    assert_eq!(card_choice_ids(&ask(Some("writeStdin"), untrusted.clone())), without, "not listed, not offered");
    assert_eq!(card_choice_ids(&ask(Some("humanCommand"), serde_json::json!(["accept", "decline", "cancel"]))), without);
    assert_eq!(card_choice_ids(&ask(Some("somethingNew"), serde_json::Value::Null)), without);
    assert_eq!(
        card_choice_ids(&ask(Some("writeStdin"), serde_json::json!(["accept", "acceptForSession", "cancel"]))),
        with_session,
        "listed, offered"
    );
}

/// docs/90 2.11: a press that reached Codex settles the card at
/// once — its buttons go — rather than when the item ends, which in
/// code mode can be long after (the H1 rollout: a pressed command's
/// completion came 44 s later, when its sibling's ask was answered, and
/// a second press on the still-live card read "Codex withdrew it"). An
/// allow reads Approving until the run ends; a deny is Denied at once;
/// an allowed ask whose item never completes settles with its turn.
#[test]
fn a_pressed_choice_settles_the_card_at_once() {
    let ask = |item: &str| {
        frame_of(serde_json::json!({
            "id": 7, "method": "item/commandExecution/requestApproval",
            "params": {"threadId": "th", "turnId": "t-1", "itemId": item, "command": "cat notes.md", "cwd": "/tmp/work"},
        }))
    };
    let completed = |item: &str, status: &str| {
        frame_of(serde_json::json!({
            "method": "item/completed",
            "params": {"threadId": "th", "turnId": "t-1", "item": {
                "type": "commandExecution", "id": item, "command": "cat notes.md",
                "status": status, "exitCode": 0, "durationMs": 12}},
        }))
    };
    let states = |deltas: &[Delta]| -> Vec<ApprovalState> {
        deltas
            .iter()
            .filter_map(|delta| match delta {
                Delta::BlockUpdated { block: Block::Approval { state, .. }, .. } => Some(state.clone()),
                _ => None,
            })
            .collect()
    };
    let mut fold = CodexFold::new();
    fold.apply(&frame_of(serde_json::json!({
        "method": "turn/started",
        "params": {"threadId": "th", "turn": {"id": "t-1", "status": "inProgress", "items": []}},
    })));
    // This session: Approving now, "Allowed for this session" at the end.
    fold.apply(&ask("exec-1"));
    fold.record_decision("exec-1", "accept-for-session");
    let pressed = fold.decided("exec-1", "accept-for-session");
    assert_eq!(states(&pressed), [ApprovalState::Approving], "the press settles the card's buttons at once");
    let done = fold.apply(&completed("exec-1", "completed"));
    assert_eq!(states(&done), [ApprovalState::AllowedForSession { exit_code: 0, duration_ms: 12 }]);
    // Deny: Denied at once; the declined completion moves nothing.
    fold.apply(&ask("exec-2"));
    fold.record_decision("exec-2", "decline");
    assert_eq!(states(&fold.decided("exec-2", "decline")), [ApprovalState::Denied]);
    assert_eq!(states(&fold.apply(&completed("exec-2", "declined"))), Vec::<ApprovalState>::new());
    // Once, and the item never completes: the turn's end settles it,
    // never a spinner left behind.
    fold.apply(&ask("exec-3"));
    fold.record_decision("exec-3", "accept");
    assert_eq!(states(&fold.decided("exec-3", "accept")), [ApprovalState::Approving]);
    let end = fold.apply(&frame_of(serde_json::json!({
        "method": "turn/completed",
        "params": {"threadId": "th", "turn": {"id": "t-1", "status": "completed", "items": []}},
    })));
    let ended = states(&end);
    assert!(
        ended.iter().any(|state| matches!(state, ApprovalState::AllowedOnce { .. })),
        "the turn's end settles an allowed card whose item never ended: {ended:?}"
    );
    assert!(!fold.builder.approval_open("exec-3"), "nothing left open");
}

/// docs/90 2.11: Codex takes one turn's answers in the
/// order it asked (probed: a later code-mode command answered first ran
/// only when the earlier one was answered; live, two cards pressed Once
/// behind an unseen first ask never ran). So one ask is up at a time: the
/// next is carded once the one before is answered, and a turn's end
/// cards whatever is still held.
#[test]
fn codex_asks_come_up_one_at_a_time_in_the_order_codex_takes_them() {
    let ask = |rid: u64, item: &str| {
        frame_of(serde_json::json!({
            "id": rid, "method": "item/commandExecution/requestApproval",
            "params": {"threadId": "th", "turnId": "t-1", "itemId": item, "command": format!("run {item}"), "cwd": "/w"},
        }))
    };
    let carded = |deltas: &[Delta]| -> Vec<String> {
        deltas
            .iter()
            .filter_map(|delta| match delta {
                Delta::BlockAdded { block: Block::Approval { id, .. }, .. } => Some(id.clone()),
                _ => None,
            })
            .collect()
    };
    let mut fold = CodexFold::new();
    fold.apply(&frame_of(serde_json::json!({
        "method": "turn/started",
        "params": {"threadId": "th", "turn": {"id": "t-1", "status": "inProgress", "items": []}},
    })));
    let mut up = carded(&fold.apply(&ask(0, "exec-a")));
    up.extend(carded(&fold.apply(&ask(1, "exec-b"))));
    up.extend(carded(&fold.apply(&ask(2, "exec-c"))));
    assert_eq!(up, ["exec-a"], "only the ask Codex takes first is up");
    fold.record_decision("exec-a", "accept");
    assert_eq!(carded(&fold.decided("exec-a", "accept")), ["exec-b"], "answering it brings the next");
    fold.record_decision("exec-b", "decline");
    assert_eq!(carded(&fold.decided("exec-b", "decline")), ["exec-c"]);
    // A turn that ends with asks still held cards them, so the stop
    // settles them like any open card.
    let mut fold = CodexFold::new();
    fold.apply(&ask(0, "exec-a"));
    fold.apply(&ask(1, "exec-b"));
    let end = fold.apply(&frame_of(serde_json::json!({
        "method": "turn/completed",
        "params": {"threadId": "th", "turn": {"id": "t-1", "status": "interrupted", "items": []}},
    })));
    assert_eq!(carded(&end), ["exec-b"], "the held ask is carded at the turn's end");
}

/// docs/90 2.11b: the frames of session `01a22dd6…` (live, bundle
/// 37c8dc3f), in order. A Codex lead in Ask spawns a native subagent
/// (thread `S`); the subagent's file change asks; the lead interrupts
/// the subagent, Codex settles that ask itself
/// (`serverRequest/resolved`, no answer); the lead's own asks follow.
/// Then: the subagent's turn never stands in for the lead's (no start
/// or finish of its own — the app read the lead idle while its turn ran
/// and the person's next message became a new turn, the later card
/// landing out of sight above it); the withdrawn ask reads "Not run —
/// Codex withdrew it" and holds nothing; each lead ask comes up.
#[test]
fn a_subagents_turn_and_withdrawn_ask_never_hide_the_leads_asks() {
    let f = |v: serde_json::Value| frame_of(v);
    let started = |thread: &str, turn: &str| f(serde_json::json!({"method": "turn/started", "params": {"threadId": thread, "turn": {"id": turn, "status": "inProgress", "items": []}}}));
    let completed = |thread: &str, turn: &str| f(serde_json::json!({"method": "turn/completed", "params": {"threadId": thread, "turn": {"id": turn, "status": "interrupted", "items": []}}}));
    let cmd = |rid: u64, thread: &str, turn: &str, item: &str| f(serde_json::json!({"id": rid, "method": "item/commandExecution/requestApproval", "params": {"threadId": thread, "turnId": turn, "itemId": item, "command": "x", "cwd": "/w"}}));
    let patch = |rid: u64, thread: &str, turn: &str, item: &str| f(serde_json::json!({"id": rid, "method": "item/fileChange/requestApproval", "params": {"threadId": thread, "turnId": turn, "itemId": item}}));
    let tool = |rid: u64, thread: &str, turn: &str| f(serde_json::json!({"id": rid, "method": "mcpServer/elicitation/request", "params": {"threadId": thread, "turnId": turn, "serverName": "baaz", "mode": "form", "message": "Allow the baaz MCP server to run tool \"task_stop\"?", "_meta": {"codex_approval_kind": "mcp_tool_call", "tool_name": "task_stop"}, "requestedSchema": {"type": "object", "properties": {}}}}));
    let resolved = |thread: &str, rid: u64| f(serde_json::json!({"method": "serverRequest/resolved", "params": {"threadId": thread, "requestId": rid}}));
    let carded = |deltas: &[Delta]| -> Vec<(String, String)> {
        deltas.iter().filter_map(|delta| match delta {
            Delta::BlockAdded { turn_id, block: Block::Approval { id, .. }, .. } => Some((turn_id.clone(), id.clone())),
            _ => None,
        }).collect()
    };
    let lifecycle = |deltas: &[Delta]| -> Vec<String> {
        deltas.iter().filter_map(|delta| match delta {
            Delta::TurnStarted { turn: Turn::Assistant { id, .. } } => Some(format!("start {id}")),
            Delta::TurnFinished { turn_id, .. } => Some(format!("finish {turn_id}")),
            _ => None,
        }).collect()
    };
    let card_state = |deltas: &[Delta], want: &str| -> Option<ApprovalState> {
        deltas.iter().rev().find_map(|delta| match delta {
            Delta::BlockUpdated { block: Block::Approval { id, state, .. }, .. } if id == want => Some(state.clone()),
            _ => None,
        })
    };
    let mut fold = CodexFold::new();
    fold.set_root_thread("L");
    let mut all = fold.apply(&started("L", "T"));
    all.extend(fold.apply(&cmd(0, "L", "T", "e0")));
    fold.record_decision("e0", "accept");
    all.extend(fold.decided("e0", "accept"));
    // The subagent: its own thread and turn.
    let sub_start = fold.apply(&started("S", "ST"));
    assert_eq!(lifecycle(&sub_start), Vec::<String>::new(), "a subagent's turn is not a turn of the session");
    // A lead ask and a subagent ask at once: neither waits on the other.
    let mut both = fold.apply(&cmd(2, "L", "T", "e2"));
    both.extend(fold.apply(&patch(3, "S", "ST", "e3")));
    assert_eq!(carded(&both), [("T".to_owned(), "e2".to_owned()), ("T".to_owned(), "e3".to_owned())], "one thread never holds another's ask; the subagent's lands in the lead's turn");
    fold.record_decision("e2", "accept");
    all.extend(fold.decided("e2", "accept"));
    // The lead stops the subagent: Codex settles its ask unanswered.
    let mut stop = fold.apply(&completed("S", "ST"));
    stop.extend(fold.apply(&resolved("S", 3)));
    assert_eq!(lifecycle(&stop), Vec::<String>::new(), "the subagent's end does not end the lead's turn");
    assert_eq!(card_state(&stop, "e3"), Some(ApprovalState::Cancelled { reason: Some("Codex withdrew it".to_owned()) }));
    // The lead's later asks come up, in its turn.
    assert_eq!(carded(&fold.apply(&tool(4, "L", "T"))), [("T".to_owned(), "mcp-elicitation-4".to_owned())]);
    fold.record_decision("mcp-elicitation-4", "accept");
    fold.decided("mcp-elicitation-4", "accept");
    assert_eq!(carded(&fold.apply(&cmd(5, "L", "T", "e5"))), [("T".to_owned(), "e5".to_owned())]);
    fold.record_decision("e5", "decline");
    fold.decided("e5", "decline");
    assert_eq!(carded(&fold.apply(&tool(6, "L", "T"))), [("T".to_owned(), "mcp-elicitation-6".to_owned())]);
    // An answered ask holds nothing: resolving it after the press moves no card.
    assert_eq!(card_state(&fold.apply(&resolved("L", 5)), "e5"), None);
}

/// docs/90 5.14 ('s Codex side): the task a lead hands its native
/// `spawn_agent` subagent echoes as that subagent thread's
/// `userMessage`. It is not the person's words: no bubble, and the
/// lead's turn neither finishes nor restarts around it. The lead
/// thread's own echo still bubbles.
#[test]
fn a_subagents_task_echo_is_no_bubble_and_no_turn_boundary() {
    let f = |v: serde_json::Value| frame_of(v);
    let started = |thread: &str, turn: &str| f(serde_json::json!({"method": "turn/started", "params": {"threadId": thread, "turn": {"id": turn, "status": "inProgress", "items": []}}}));
    let echo = |thread: &str, turn: &str, item: &str, text: &str| f(serde_json::json!({"method": "item/completed", "params": {"threadId": thread, "turnId": turn, "item": {"type": "userMessage", "id": item, "clientId": null, "content": [{"type": "text", "text": text, "text_elements": []}]}}}));
    let bubbles = |deltas: &[Delta]| -> Vec<String> {
        deltas.iter().filter_map(|delta| match delta {
            Delta::TurnStarted { turn: Turn::User { text, .. } } => Some(text.clone()),
            _ => None,
        }).collect()
    };
    let finishes = |deltas: &[Delta]| deltas.iter().filter(|delta| matches!(delta, Delta::TurnFinished { .. })).count();
    let mut fold = CodexFold::new();
    fold.set_root_thread("L");
    let mut lead = fold.apply(&started("L", "T"));
    lead.extend(fold.apply(&echo("L", "T", "u-lead", "review src, tests and scripts with subagents")));
    assert_eq!(bubbles(&lead), ["review src, tests and scripts with subagents"], "the person's own echo bubbles");
    let mut sub = fold.apply(&started("S", "ST"));
    sub.extend(fold.apply(&echo("S", "ST", "u-sub", "You are reviewing the src/ folder")));
    assert_eq!(bubbles(&sub), Vec::<String>::new(), "the subagent's task is not the person's bubble");
    assert_eq!(finishes(&sub), 0, "the lead's turn runs on");
}

/// docs/90 7.2 (U6 on Codex): "run 3 subagents in parallel …
/// then combine". The lead's `spawnAgent` call names three child
/// threads; each child's words and commands land in its own card under
/// the lead's turn (named by its task), not as answers of their own;
/// a child no spawn item named still gets a card (named by its task);
/// each card ends with its child; the lead's combined answer is the
/// turn's last block; a child's command ask still cards in the lead's
/// turn and its end settles it. Stopping the lead stops a card still
/// running.
#[test]
fn codex_subagents_nest_under_the_leads_turn_and_its_answer_comes_last() {
    let f = |v: serde_json::Value| frame_of(v);
    let started = |thread: &str, turn: &str| f(serde_json::json!({"method": "turn/started", "params": {"threadId": thread, "turn": {"id": turn, "status": "inProgress", "items": []}}}));
    let completed = |thread: &str, turn: &str, status: &str| f(serde_json::json!({"method": "turn/completed", "params": {"threadId": thread, "turn": {"id": turn, "status": status, "items": []}}}));
    let item = |thread: &str, turn: &str, item: serde_json::Value| f(serde_json::json!({"method": "item/completed", "params": {"threadId": thread, "turnId": turn, "item": item}}));
    let say = |id: &str, text: &str| serde_json::json!({"type": "agentMessage", "id": id, "text": text, "phase": "final_answer"});
    let run = |id: &str| serde_json::json!({"type": "commandExecution", "id": id, "command": "ls", "status": "completed", "exitCode": 0, "aggregatedOutput": "", "durationMs": 3});
    let task = |id: &str, text: &str| serde_json::json!({"type": "userMessage", "id": id, "clientId": null, "content": [{"type": "text", "text": text, "text_elements": []}]});
    let mut fold = CodexFold::new();
    fold.set_root_thread("L");
    fold.apply(&started("L", "T"));
    fold.apply(&item("L", "T", task("u-lead", "run 3 subagents in parallel to review src, tests and scripts")));
    fold.apply(&item("L", "T", serde_json::json!({
        "type": "collabAgentToolCall", "id": "call_spawn", "tool": "spawnAgent", "status": "completed",
        "senderThreadId": "L", "receiverThreadIds": ["A", "B"], "prompt": "Review the src/ folder\nReport issues", "model": "gpt-mini",
        "reasoningEffort": null, "agentsStates": {},
    })));
    for (thread, turn) in [("A", "TA"), ("B", "TB"), ("C", "TC")] {
        fold.apply(&started(thread, turn));
        fold.apply(&item(thread, turn, task(&format!("u-{thread}"), &format!("Review the {thread} folder"))));
    }
    // B's command asks: the card is in the lead's turn.
    let ask = fold.apply(&f(serde_json::json!({"id": 7, "method": "item/commandExecution/requestApproval", "params": {"threadId": "B", "turnId": "TB", "itemId": "eB", "command": "ls", "cwd": "/w"}})));
    assert!(ask.iter().any(|delta| matches!(delta, Delta::BlockAdded { turn_id, block: Block::Approval { id, .. }, .. } if turn_id == "T" && id == "eB")), "a child's ask cards in the lead's turn");
    fold.record_decision("eB", "accept");
    fold.decided("eB", "accept");
    for (thread, turn) in [("A", "TA"), ("B", "TB"), ("C", "TC")] {
        fold.apply(&item(thread, turn, run(&format!("e{thread}"))));
        fold.apply(&item(thread, turn, say(&format!("m-{thread}"), &format!("{thread}: two issues"))));
        fold.apply(&completed(thread, turn, "completed"));
    }
    fold.apply(&item("L", "T", serde_json::json!({"type": "collabAgentToolCall", "id": "call_wait", "tool": "wait", "status": "completed", "senderThreadId": "L", "receiverThreadIds": ["A", "B", "C"], "prompt": null, "model": null, "agentsStates": {}})));
    fold.apply(&item("L", "T", say("m-lead", "Combined: six issues")));
    fold.apply(&completed("L", "T", "completed"));
    let session = fold.builder.session();
    let turns: Vec<&Turn> = session.turns.iter().collect();
    assert_eq!(turns.iter().filter(|turn| matches!(turn, Turn::Assistant { .. })).count(), 1, "one assistant turn: the lead's");
    assert_eq!(turns.iter().filter(|turn| matches!(turn, Turn::User { .. })).count(), 1, "one bubble: the person's");
    let Some(Turn::Assistant { blocks, .. }) = session.turn("T") else { panic!("the lead's turn") };
    let cards: Vec<(String, ToolStatus, Vec<String>)> = blocks
        .iter()
        .filter_map(|block| match block {
            Block::ToolCall { kind: ToolKind::SubAgent, target, status, body: ToolBody::SubAgent { turns }, .. } => {
                let inner = turns
                    .iter()
                    .flat_map(|turn| match turn {
                        Turn::Assistant { blocks, .. } => blocks.clone(),
                        _ => Vec::new(),
                    })
                    .map(|block| match block {
                        Block::Text { text, .. } => text,
                        Block::ToolCall { verb, .. } => format!("tool {verb}"),
                        other => format!("{other:?}"),
                    })
                    .collect();
                Some((target.clone(), *status, inner))
            }
            _ => None,
        })
        .collect();
    let work = |thread: &str| vec!["tool Ran".to_owned(), format!("{thread}: two issues")];
    assert_eq!(
        cards,
        [
            ("Review the src/ folder · gpt-mini".to_owned(), ToolStatus::Success, work("A")),
            ("Review the src/ folder · gpt-mini".to_owned(), ToolStatus::Success, work("B")),
            ("Review the C folder".to_owned(), ToolStatus::Success, work("C")),
        ],
        "a card per child, its command and words inside"
    );
    assert!(matches!(blocks.last(), Some(Block::Text { text, .. }) if text == "Combined: six issues"), "the lead's answer is last: {:?}", blocks.last());
    assert!(!blocks.iter().any(|block| matches!(block, Block::Text { text, .. } if text.contains("two issues"))), "no child's words are the lead's");
    assert!(blocks.iter().any(|block| matches!(block, Block::Approval { id, state: ApprovalState::AllowedOnce { .. }, .. } if id == "eB")), "the child's command settled its ask");
    assert!(blocks.iter().any(|block| matches!(block, Block::Generic { kind, .. } if kind == "Waited for subagents")));
    // A stopped lead stops a card still running.
    let mut fold = CodexFold::new();
    fold.set_root_thread("L");
    fold.apply(&started("L", "T2"));
    fold.apply(&started("D", "TD"));
    let stop = fold.apply(&completed("L", "T2", "interrupted"));
    assert!(stop.iter().any(|delta| matches!(delta, Delta::BlockUpdated { block: Block::ToolCall { kind: ToolKind::SubAgent, status: ToolStatus::Cancelled, .. }, .. })), "the running card stops with the lead");
}

/// docs/90 7.7: a web search draws "Search the web · <query>"
/// running from `item/started` and "Searched the web" when it ends —
/// one card, never an empty "other"; a kind this build does not know
/// keeps its own name and best words, also from its start; a search the
/// turn's end leaves open stops spinning.
#[test]
fn codex_work_shows_from_its_start_and_a_web_search_reads_in_words() {
    let f = |v: serde_json::Value| frame_of(v);
    let item = |method: &str, item: serde_json::Value| f(serde_json::json!({"method": method, "params": {"threadId": "th", "turnId": "t-1", "item": item}}));
    let cards = |deltas: &[Delta]| -> Vec<(bool, String, String, String)> {
        deltas
            .iter()
            .filter_map(|delta| {
                let (added, block) = match delta {
                    Delta::BlockAdded { block, .. } => (true, block),
                    Delta::BlockUpdated { block, .. } => (false, block),
                    _ => return None,
                };
                match block {
                    Block::ToolCall { verb, target, status, .. } => Some((added, verb.clone(), target.clone(), format!("{status:?}"))),
                    Block::Generic { kind, status, text } => Some((added, kind.clone(), text.clone(), status.clone())),
                    _ => None,
                }
            })
            .collect()
    };
    let mut fold = CodexFold::new();
    fold.set_root_thread("th");
    fold.apply(&f(serde_json::json!({"method": "turn/started", "params": {"threadId": "th", "turn": {"id": "t-1", "status": "inProgress", "items": []}}})));
    let search = serde_json::json!({"type": "webSearch", "id": "ws_1", "query": "calm interface design"});
    let started = cards(&fold.apply(&item("item/started", search.clone())));
    assert_eq!(started, [(true, "Search the web".to_owned(), "calm interface design".to_owned(), "Running".to_owned())]);
    let done = cards(&fold.apply(&item("item/completed", search)));
    assert_eq!(done, [(false, "Searched the web".to_owned(), "calm interface design".to_owned(), "Success".to_owned())], "the same card, settled");
    let novel = serde_json::json!({"type": "someNewKind", "id": "ig_1", "status": "inProgress", "prompt": "a calm landscape"});
    let started = cards(&fold.apply(&item("item/started", novel)));
    assert_eq!(started, [(true, "someNewKind".to_owned(), "a calm landscape".to_owned(), "inProgress".to_owned())], "its own name and words, never \"other\"");
    let finished = cards(&fold.apply(&item("item/completed", serde_json::json!({"type": "someNewKind", "id": "ig_1", "status": "completed", "prompt": "a calm landscape"}))));
    assert_eq!(finished, [(false, "someNewKind".to_owned(), "a calm landscape".to_owned(), "completed".to_owned())]);
    // An action-only search (no top-level query) still names what it searched.
    let by_action = serde_json::json!({"type": "webSearch", "id": "ws_2", "query": "", "action": {"type": "search", "query": "gpui list virtualization"}});
    assert_eq!(cards(&fold.apply(&item("item/started", by_action)))[0].2, "gpui list virtualization");
    let end = fold.apply(&f(serde_json::json!({"method": "turn/completed", "params": {"threadId": "th", "turn": {"id": "t-1", "status": "completed", "items": []}}})));
    assert!(
        end.iter().any(|delta| matches!(delta, Delta::BlockUpdated { block: Block::ToolCall { id, status, .. }, .. } if id == "ws_2" && *status != ToolStatus::Running)),
        "a search the turn's end leaves open stops spinning"
    );
}

/// A picture Codex makes is a card with the picture in it, and one it
/// looks at is a read by its path: both were rows named by their wire
/// type, "imageGeneration completed" (seen).
#[test]
fn a_picture_codex_makes_is_shown_and_one_it_looks_at_is_a_read() {
    let mut fold = CodexFold::new();
    fold.apply(&frame_of(serde_json::json!({"method": "turn/started", "params": {"threadId": "th", "turn": {"id": "t-1", "status": "inProgress", "items": []}}})));
    let mut run = |method: &str, item: serde_json::Value| {
        let deltas = fold.apply(&frame_of(serde_json::json!({"method": method, "params": {"threadId": "th", "turnId": "t-1", "item": item}})));
        deltas
            .iter()
            .find_map(|delta| match delta {
                Delta::BlockAdded { block: Block::ToolCall { kind, verb, target, status, body, .. }, .. }
                | Delta::BlockUpdated { block: Block::ToolCall { kind, verb, target, status, body, .. }, .. } => Some((kind.clone(), verb.clone(), target.clone(), *status, body.clone())),
                _ => None,
            })
            .expect("a card")
    };
    let started = run("item/started", serde_json::json!({"type": "imageGeneration", "id": "ig", "status": "in_progress", "result": ""}));
    assert_eq!((started.1.as_str(), started.3), ("Make a picture", ToolStatus::Running));
    let made = run("item/completed", serde_json::json!({"type": "imageGeneration", "id": "ig", "status": "completed", "result": "iVBOR", "savedPath": "/g/pot.png", "failure": null}));
    assert_eq!((made.0, made.1.as_str(), made.2.as_str(), made.3), (ToolKind::Browser, "Made a picture", "pot.png", ToolStatus::Success));
    assert_eq!(made.4, ToolBody::Browser { action: String::new(), screenshot: Some("/g/pot.png".to_owned()), caption: None });
    let failed = run("item/completed", serde_json::json!({"type": "imageGeneration", "id": "ig2", "status": "failed", "result": "", "failure": {"message": "refused"}}));
    assert_eq!((failed.2.as_str(), failed.3), ("refused", ToolStatus::Error));
    let seen = run("item/completed", serde_json::json!({"type": "imageView", "id": "iv", "path": "/w/poster.png"}));
    assert_eq!((seen.0, seen.1.as_str(), seen.2.as_str(), seen.3), (ToolKind::Read, "Looked at", "/w/poster.png", ToolStatus::Success));
}

/// docs/90 7.9: Baaz's own `browser_screenshot` on Codex folds
/// into the same Browser card — running from `item/started`, then the
/// kept picture in it, named by its file — never an MCP row.
#[test]
fn a_baaz_screenshot_is_a_browser_card_with_the_picture() {
    screenshot_card_on_codex("browser_screenshot", "/state/agent-shots/s/shot-02.png");
}

/// A `desktop_screenshot` (another app's window) folds into the same card
/// with its kept picture, as a browser shot does.
#[test]
fn a_desktop_screenshot_is_the_same_card_with_the_picture() {
    screenshot_card_on_codex("desktop_screenshot", "/state/desktop-runs/s/shot-03.jpg");
}

fn screenshot_card_on_codex(tool: &str, path: &str) {
    let file = path.rsplit('/').next().expect("a file");
    let item = |method: &str, status: &str, result: serde_json::Value| {
        frame_of(serde_json::json!({"method": method, "params": {"threadId": "th", "turnId": "t-1", "item": {
            "type": "mcpToolCall", "id": "call_shot", "server": "baaz", "tool": tool, "status": status,
            "arguments": {}, "result": result, "error": null, "durationMs": 420,
        }}}))
    };
    let text = format!("{}{path}. {}", mcp_bridge::browser::SCREENSHOT_SAVED, mcp_bridge::browser::SCREENSHOT_SHOWN);
    let mut fold = CodexFold::new();
    fold.apply(&frame_of(serde_json::json!({"method": "turn/started", "params": {"threadId": "th", "turn": {"id": "t-1", "status": "inProgress", "items": []}}})));
    let mut deltas = fold.apply(&item("item/started", "inProgress", serde_json::Value::Null));
    deltas.extend(fold.apply(&item("item/completed", "completed", serde_json::json!({"content": [
        {"type": "image", "data": "iVBORw0KGgo=", "mimeType": "image/png"},
        {"type": "text", "text": text},
    ]}))));
    let cards: Vec<(bool, String, String, ToolStatus, ToolBody)> = deltas
        .iter()
        .filter_map(|delta| match delta {
            Delta::BlockAdded { block: Block::ToolCall { kind: ToolKind::Browser, verb, target, status, body, .. }, .. } => Some((true, verb.clone(), target.clone(), *status, body.clone())),
            Delta::BlockUpdated { block: Block::ToolCall { kind: ToolKind::Browser, verb, target, status, body, .. }, .. } => Some((false, verb.clone(), target.clone(), *status, body.clone())),
            Delta::BlockAdded { block: Block::Generic { kind, .. }, .. } => panic!("a Browser card, not a {kind} row"),
            _ => None,
        })
        .collect();
    assert_eq!(cards.iter().filter(|card| card.0).count(), 1, "one card: {cards:?}");
    assert_eq!((cards[0].1.as_str(), cards[0].3), ("Take a screenshot", ToolStatus::Running));
    let last = cards.last().expect("settled");
    assert_eq!((last.1.as_str(), last.2.as_str(), last.3), ("Took a screenshot", file, ToolStatus::Success));
    assert_eq!(last.4, ToolBody::Browser { action: String::new(), screenshot: Some(path.to_owned()), caption: None });
}

/// docs/90 2.11b: a held ask Codex withdraws before its turn comes is
/// carded settled ("Not run — Codex withdrew it"), and the ask behind
/// it comes up; one Codex withdraws while it is up stops holding the
/// next.
#[test]
fn an_ask_codex_withdraws_stops_holding_the_next() {
    let ask = |rid: u64, item: &str| {
        frame_of(serde_json::json!({"id": rid, "method": "item/commandExecution/requestApproval",
            "params": {"threadId": "L", "turnId": "T", "itemId": item, "command": "x", "cwd": "/w"}}))
    };
    let resolved = |rid: u64| frame_of(serde_json::json!({"method": "serverRequest/resolved", "params": {"threadId": "L", "requestId": rid}}));
    let added = |deltas: &[Delta]| -> Vec<String> {
        deltas.iter().filter_map(|delta| match delta {
            Delta::BlockAdded { block: Block::Approval { id, .. }, .. } => Some(id.clone()),
            _ => None,
        }).collect()
    };
    let mut fold = CodexFold::new();
    fold.apply(&ask(0, "a"));
    fold.apply(&ask(1, "b"));
    fold.apply(&ask(2, "c"));
    assert_eq!(added(&fold.apply(&resolved(0))), ["b"], "the withdrawn first ask lets the next come up");
    // "c" is held; Codex withdraws it: it is carded as settled.
    let gone = fold.apply(&resolved(2));
    assert_eq!(added(&gone), ["c"]);
    assert!(gone.iter().any(|delta| matches!(delta, Delta::BlockUpdated { block: Block::Approval { id, state: ApprovalState::Cancelled { .. }, .. }, .. } if id == "c")));
    assert!(fold.awaiting.iter().any(|(_, id)| id == "b") && !fold.awaiting.iter().any(|(_, id)| id == "c"));
}

/// B5: a `commandExecution` `item/started` opens the command's
/// running shell card (live pill) right away, and the completion
/// updates that same card in place — one card per command, running
/// in between. A re-delivered start cards nothing twice.
#[test]
fn started_command_cards_running_then_completes_in_place() {
    fn started(item: &str) -> Frame {
        let line = serde_json::json!({
            "method": "item/started",
            "params": {
                "threadId": "th", "turnId": "t-9",
                "item": {"type": "commandExecution", "id": item, "command": "make check", "status": "inProgress"},
            },
        })
        .to_string();
        crate::frame::decode_line(&line).expect("synthetic start decodes")
    }
    fn completed(item: &str) -> Frame {
        let line = serde_json::json!({
            "method": "item/completed",
            "params": {
                "threadId": "th", "turnId": "t-9",
                "item": {"type": "commandExecution", "id": item, "command": "make check", "status": "completed", "exitCode": 0, "aggregatedOutput": "ok\n"},
            },
        })
        .to_string();
        crate::frame::decode_line(&line).expect("synthetic completion decodes")
    }
    fn shell_cards(deltas: &[Delta]) -> Vec<(String, ToolStatus, bool)> {
        deltas
            .iter()
            .filter_map(|delta| match delta {
                Delta::BlockAdded {
                    block:
                        Block::ToolCall {
                            kind: ToolKind::Shell,
                            verb,
                            status,
                            body: ToolBody::Shell { live, .. },
                            ..
                        },
                    ..
                } => Some((verb.clone(), *status, *live)),
                _ => None,
            })
            .collect()
    }
    let mut fold = CodexFold::new();
    let mut deltas = fold.apply(&started("exec-9"));
    assert_eq!(
        shell_cards(&deltas),
        [("Run".to_owned(), ToolStatus::Running, true)],
        "the start opens one live running card: {deltas:?}"
    );
    // A re-delivered start cards nothing twice.
    deltas.extend(fold.apply(&started("exec-9")));
    assert_eq!(shell_cards(&deltas).len(), 1, "one command, one card: {deltas:?}");
    // The completion updates that card in place — no second card.
    deltas.extend(fold.apply(&completed("exec-9")));
    assert_eq!(shell_cards(&deltas).len(), 1, "the finish adds no card: {deltas:?}");
    assert!(
        deltas.iter().any(|delta| matches!(
            delta,
            Delta::BlockUpdated {
                block:
                    Block::ToolCall {
                        kind: ToolKind::Shell,
                        verb,
                        status: ToolStatus::Success,
                        body: ToolBody::Shell { live: false, .. },
                        ..
                    },
                ..
            } if verb == "Ran"
        )),
        "the finish updates the running card to done: {deltas:?}"
    );
}

/// B5fix2: `started` then `turn/completed` interrupted settles the
/// still-running card in place (cancelled, pill off) and drops the map
/// entry — no card spins forever, nothing leaks.
#[test]
fn interrupted_turn_settles_running_commands_and_clears_the_map() {
    fn started(turn: &str, item: &str) -> Frame {
        let line = serde_json::json!({
            "method": "item/started",
            "params": {
                "threadId": "th", "turnId": turn,
                "item": {"type": "commandExecution", "id": item, "command": "make check", "status": "inProgress"},
            },
        })
        .to_string();
        crate::frame::decode_line(&line).expect("synthetic start decodes")
    }
    fn finished(turn: &str, status: &str) -> Frame {
        let line = serde_json::json!({
            "method": "turn/completed",
            "params": {
                "threadId": "th",
                "turn": {"id": turn, "status": status, "durationMs": 5},
            },
        })
        .to_string();
        crate::frame::decode_line(&line).expect("synthetic turn end decodes")
    }
    let mut fold = CodexFold::new();
    let mut deltas = fold.apply(&started("t-1", "exec-1"));
    assert_eq!(fold.builder.running_tools("t-1").len(), 1, "the start records the live card");
    deltas.extend(fold.apply(&finished("t-1", "interrupted")));
    assert!(
        fold.builder.running_tools("t-1").is_empty(),
        "the interrupted turn drops the live entry"
    );
    let added = deltas
        .iter()
        .filter(|delta| matches!(
            delta,
            Delta::BlockAdded { block: Block::ToolCall { kind: ToolKind::Shell, .. }, .. }
        ))
        .count();
    assert_eq!(added, 1, "one command, one card: {deltas:?}");
    assert!(
        deltas.iter().any(|delta| matches!(
            delta,
            Delta::BlockUpdated {
                block:
                    Block::ToolCall {
                        kind: ToolKind::Shell,
                        status: ToolStatus::Cancelled,
                        body: ToolBody::Shell { live: false, .. },
                        ..
                    },
                ..
            }
        )),
        "the interrupted turn settles the card cancelled with the pill off: {deltas:?}"
    );
    // The final face per card is settled, never live: the last
    // add-or-update wins, so a still-spinning card would surface here.
    for (status, _, _, _) in shell_cards(&deltas) {
        assert_ne!(
            status,
            ToolStatus::Running,
            "no card still reads live after the turn ends: {deltas:?}"
        );
    }
    // A failed turn fails its open cards closed instead of cancelling them.
    let mut fold = CodexFold::new();
    let mut deltas = fold.apply(&started("t-2", "exec-2"));
    deltas.extend(fold.apply(&finished("t-2", "failed")));
    assert!(
        fold.builder.running_tools("t-2").is_empty(),
        "the failed turn drops the live entry too"
    );
    assert!(
        deltas.iter().any(|delta| matches!(
            delta,
            Delta::BlockUpdated {
                block: Block::ToolCall { kind: ToolKind::Shell, status: ToolStatus::Error, .. },
                ..
            }
        )),
        "the failed turn settles the card failed: {deltas:?}"
    );
}

/// B5fix2: 70 interrupted commands across turns card exactly once each
/// and leave nothing live — the per-turn settle clears the map, so no
/// entry leaks and no later completion can card twice.
#[test]
fn interrupted_commands_across_turns_never_duplicate_a_card() {
    let mut fold = CodexFold::new();
    let mut deltas = Vec::new();
    for i in 0..70 {
        let turn = format!("t-{i}");
        let item = format!("exec-{i}");
        for (method, params) in [
            (
                "item/started",
                serde_json::json!({
                    "threadId": "th", "turnId": turn,
                    "item": {"type": "commandExecution", "id": item, "command": "make check", "status": "inProgress"},
                }),
            ),
            (
                "turn/completed",
                serde_json::json!({
                    "threadId": "th",
                    "turn": {"id": turn, "status": "interrupted", "durationMs": 1},
                }),
            ),
        ] {
            let line = serde_json::json!({"method": method, "params": params}).to_string();
            let frame = crate::frame::decode_line(&line).expect("synthetic frame decodes");
            deltas.extend(fold.apply(&frame));
        }
    }
    assert!(
        (0..70).all(|i| fold.builder.running_tools(&format!("t-{i}")).is_empty()),
        "every interrupted turn drops its entries"
    );
    let mut cards: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for delta in &deltas {
        if let Delta::BlockAdded {
            block: Block::ToolCall { kind: ToolKind::Shell, id, .. },
            ..
        } = delta
        {
            *cards.entry(id.clone()).or_default() += 1;
        }
    }
    assert_eq!(cards.len(), 70, "seventy commands, seventy cards: {cards:?}");
    assert!(
        cards.values().all(|count| *count == 1),
        "no command cards twice: {cards:?}"
    );
    for (status, _, _, _) in shell_cards(&deltas) {
        assert_eq!(
            status,
            ToolStatus::Cancelled,
            "every interrupted card settles cancelled"
        );
    }
}

/// B5fix2: a failed command with no exit code still reads failed on the
/// approval card — never a clean zero the run never reported.
#[test]
fn failed_command_without_exit_code_marks_the_approval_failed() {
    fn request(item: &str) -> String {
        serde_json::json!({
            "id": 9,
            "method": "item/commandExecution/requestApproval",
            "params": {
                "threadId": "th", "turnId": "t-1", "itemId": item,
                "reason": "Run it?", "command": "make check", "cwd": "/tmp/work",
            },
        })
        .to_string()
    }
    // No `exitCode`: the wire said the run failed and nothing more.
    let line = serde_json::json!({
        "method": "item/completed",
        "params": {
            "threadId": "th", "turnId": "t-1",
            "item": {"type": "commandExecution", "id": "exec-f", "command": "make check", "status": "failed"},
        },
    })
    .to_string();
    let mut fold = CodexFold::new();
    let frame = crate::frame::decode_line(&request("exec-f")).expect("ask decodes");
    let mut deltas = fold.apply(&frame);
    let frame = crate::frame::decode_line(&line).expect("synthetic completion decodes");
    deltas.extend(fold.apply(&frame));
    // No start opened a card, so the completion cards it directly
    // (BlockAdded); the face still reads failed either way.
    assert!(
        deltas.iter().any(|delta| matches!(
            delta,
            Delta::BlockAdded { block: Block::ToolCall { kind: ToolKind::Shell, status: ToolStatus::Error, .. }, .. }
            | Delta::BlockUpdated { block: Block::ToolCall { kind: ToolKind::Shell, status: ToolStatus::Error, .. }, .. }
        )),
        "the shell card reads failed: {deltas:?}"
    );
    let mut exits = deltas.iter().filter_map(|delta| match delta {
        Delta::BlockUpdated {
            block: Block::Approval { state: ApprovalState::AllowedOnce { exit_code, .. }, .. },
            ..
        } => Some(*exit_code),
        _ => None,
    });
    assert_eq!(
        exits.next(),
        Some(1),
        "a failed run with no exit code marks the card failed, never zero: {deltas:?}"
    );
}

/// T3b, `mcp-terminal.jsonl`: the live MCP tool-call gate. The
/// `mcpServer/elicitation/request` cards the same inline approval
/// every other gate gets — the gated command, the terminal tool
/// face, exactly the three answers the wire carries — and the
/// refused `mcpToolCall` settles it denied while the call itself
/// reads denied under its own command. Remove the elicitation arm
/// and no card lands; restore the forged-success fallback and the
/// refused call reads success under `terminal`.
#[test]
fn mcp_tool_call_gate_cards_answerable_and_refusal_reads_denied() {
    let (_, deltas) = replay("mcp-terminal.jsonl");
    let cards: Vec<_> = deltas
        .iter()
        .filter_map(|delta| match delta {
            Delta::BlockAdded { block: card @ Block::Approval { .. }, .. } => Some(card),
            _ => None,
        })
        .collect();
    assert_eq!(cards.len(), 1, "one gate, one card: {deltas:?}");
    match cards[0] {
        Block::Approval { id, tool, command, choices, state, .. } => {
            assert_eq!(
                id, "mcp-elicitation-0",
                "the pump's prefixed elicitation id, so the press routes back"
            );
            assert_eq!(tool, "terminal_run", "the terminal face, for the title verb");
            assert_eq!(
                command, "echo hi-from-codex",
                "the gated command, from the call's arguments"
            );
            assert_eq!(*state, ApprovalState::Pending);
            let ids: Vec<&str> =
                choices.iter().map(|choice| choice.id.as_str()).collect();
            assert_eq!(
                ids,
                ["accept", "decline"],
                "Once and Deny: what the wire carries — no session scope"
            );
        }
        other => panic!("an approval card, got {other:?}"),
    }
    // The refused call: denied under its own command, never success
    // under `terminal`.
    // docs/90 7.7: one card, up from the call's start, its last face
    // the refusal.
    let added = deltas
        .iter()
        .filter(|delta| matches!(delta, Delta::BlockAdded { block: Block::ToolCall { kind: ToolKind::Shell, .. }, .. }))
        .count();
    assert_eq!(added, 1, "one MCP call, one card");
    let denied: Vec<_> = deltas
        .iter()
        .filter_map(|delta| match delta {
            Delta::BlockAdded { block, .. } | Delta::BlockUpdated { block, .. } => match block {
                Block::ToolCall { kind: ToolKind::Shell, verb, target, status, body, .. } => {
                    Some((verb.clone(), target.clone(), *status, body.clone()))
                }
                _ => None,
            },
            _ => None,
        })
        .collect();
    let (verb, target, status, body) = denied.last().expect("the settled card");
    assert_eq!(verb, "Denied");
    assert_eq!(*status, ToolStatus::Cancelled);
    assert_eq!(target, "echo hi-from-codex");
    match body {
        ToolBody::Shell { output_lines, .. } => assert!(
            output_lines.iter().any(|line| line.contains("rejected")),
            "the refusal reads on the card: {output_lines:?}"
        ),
        body => panic!("a shell body, not {body:?}"),
    }
    // And the gate settles denied with it.
    assert!(
        deltas.iter().any(|delta| matches!(
            delta,
            Delta::BlockUpdated {
                block: Block::Approval { id, state: ApprovalState::Denied, .. },
                ..
            } if id == "mcp-elicitation-0"
        )),
        "the refusal settles the gate to denied"
    );
}

/// A browser-tool gate through the real fold: card the elicitation,
/// record the person's press as the adapter would on `DecideApproval`,
/// then complete the gated call. Helpers for the press-first tests.
fn browser_gate() -> serde_json::Value {
    serde_json::json!({
        "threadId": "t",
        "turnId": "u",
        "serverName": "baaz",
        "message": "Allow the baaz MCP server to run tool \"browser_open\"?",
        "mode": "tool",
        "requestedSchema": {},
        "_meta": {"codex_approval_kind": "mcp_tool_call"},
    })
}

fn browser_call_completed(error: &str) -> Frame {
    let line = serde_json::json!({
        "method": "item/completed",
        "params": {
            "threadId": "t",
            "turnId": "u",
            "item": {
                "type": "mcpToolCall",
                "id": "exec-2",
                "server": "baaz",
                "tool": "browser_open",
                "status": "failed",
                "arguments": {"url": "https://example.com"},
                "error": {"message": error},
                "result": null,
                "durationMs": 7,
            },
        },
    })
    .to_string();
    crate::frame::decode_line(&line).expect("synthetic line decodes")
}

fn settled_state(deltas: &[Delta], id: &str) -> Option<ApprovalState> {
    deltas.iter().find_map(|delta| match delta {
        Delta::BlockUpdated { block: Block::Approval { id: card_id, state, .. }, .. }
            if card_id == id =>
        {
            Some(state.clone())
        }
        _ => None,
    })
}

/// "Deny and stop" settles denied even though a cancel reports no
/// rejection message: the recorded press decides, not the error text.
#[test]
fn recorded_cancel_settles_denied_without_rejection_text() {
    let mut fold = CodexFold::new();
    fold.set_workspace("/tmp/work");
    let carded = fold.apply_request(
        "mcpServer/elicitation/request",
        &browser_gate(),
        &serde_json::json!(0),
    );
    assert!(
        carded.iter().any(|delta| matches!(
            delta,
            Delta::BlockAdded { block: Block::Approval { id, .. }, .. } if id == "mcp-elicitation-0"
        )),
        "the gate cards: {carded:?}"
    );
    fold.record_decision("mcp-elicitation-0", "cancel");
    let mut deltas = fold.apply(&browser_call_completed("the bridge exploded"));
    deltas.extend(carded);
    assert_eq!(
        settled_state(&deltas, "mcp-elicitation-0"),
        Some(ApprovalState::Denied),
        "a cancel press reads denied: {deltas:?}"
    );
}

/// A deny press settles denied even when the wire carries no refusal
/// wording at all.
#[test]
fn recorded_decline_settles_denied_without_rejection_text() {
    let mut fold = CodexFold::new();
    fold.set_workspace("/tmp/work");
    fold.apply_request(
        "mcpServer/elicitation/request",
        &browser_gate(),
        &serde_json::json!(0),
    );
    fold.record_decision("mcp-elicitation-0", "decline");
    let deltas = fold.apply(&browser_call_completed("boom"));
    assert_eq!(
        settled_state(&deltas, "mcp-elicitation-0"),
        Some(ApprovalState::Denied),
        "a deny press reads denied: {deltas:?}"
    );
}

/// An allow press settles allowed even when the error text sounds
/// like a refusal: the press outranks the text fallback.
#[test]
fn recorded_accept_settles_allowed_despite_rejection_text() {
    let mut fold = CodexFold::new();
    fold.set_workspace("/tmp/work");
    fold.apply_request(
        "mcpServer/elicitation/request",
        &browser_gate(),
        &serde_json::json!(0),
    );
    fold.record_decision("mcp-elicitation-0", "accept");
    let deltas = fold.apply(&browser_call_completed("user rejected MCP tool call"));
    assert!(
        matches!(
            settled_state(&deltas, "mcp-elicitation-0"),
            Some(ApprovalState::AllowedOnce { .. })
        ),
        "an allow press reads allowed once: {deltas:?}"
    );
}

/// Command and file-change presses are never kept: a long session of
/// ordinary approvals must not fill the bounded map and starve the
/// elicitation press that follows them.
#[test]
fn ordinary_approval_presses_never_crowd_out_an_elicitation_press() {
    let mut fold = CodexFold::new();
    fold.set_workspace("/tmp/work");
    for n in 0..200 {
        fold.record_decision(&format!("exec-{n}"), "accept");
    }
    assert!(fold.decisions.is_empty(), "non-elicitation presses are not recorded");
    fold.apply_request(
        "mcpServer/elicitation/request",
        &browser_gate(),
        &serde_json::json!(0),
    );
    fold.record_decision("mcp-elicitation-0", "cancel");
    let deltas = fold.apply(&browser_call_completed("tool call failed"));
    assert!(
        matches!(settled_state(&deltas, "mcp-elicitation-0"), Some(ApprovalState::Denied)),
        "the cancel press still settles denied after 200 ordinary approvals: {deltas:?}"
    );
}

/// With no recorded press the widened error-text fallback still
/// catches a cancel the wire reports only as cancelled.
#[test]
fn unrecorded_cancel_text_still_denies() {
    let mut fold = CodexFold::new();
    fold.set_workspace("/tmp/work");
    fold.apply_request(
        "mcpServer/elicitation/request",
        &browser_gate(),
        &serde_json::json!(0),
    );
    let deltas = fold.apply(&browser_call_completed("the request was cancelled by the user"));
    assert_eq!(
        settled_state(&deltas, "mcp-elicitation-0"),
        Some(ApprovalState::Denied),
        "cancel wording reads denied without a recorded press: {deltas:?}"
    );
}

/// A failed browser-tool call is an MCP card like every provider's: what
/// it was called with and why it failed, never a bare `mcpToolCall`.
#[test]
fn a_failed_browser_call_shows_its_arguments_and_its_failure() {
    let mut fold = CodexFold::new();
    let deltas = fold.apply(&browser_call_completed("boom"));
    assert!(
        deltas.iter().any(|delta| matches!(
            delta,
            Delta::BlockAdded { block: Block::ToolCall { kind: ToolKind::Mcp { server, tool }, status: ToolStatus::Error, body: ToolBody::Mcp { params, result_json }, .. }, .. }
                if server == "baaz" && tool == "browser_open" && params == &[("url".to_owned(), "https://example.com".to_owned())] && result_json == "boom"
        )),
        "an MCP card with its call and its failure: {deltas:?}"
    );
    assert!(
        !deltas.iter().any(|delta| matches!(
            delta,
            Delta::BlockAdded { block: Block::Generic { kind, .. }, .. } if kind == "mcpToolCall"
        )),
        "no bare mcpToolCall title: {deltas:?}"
    );
}

/// The elicitation approval names the session workspace as its cwd:
/// the request carries none, and an empty one would header `Runs in`
/// with nothing after it.
#[test]
fn mcp_approval_names_workspace_cwd() {
    let mut fold = CodexFold::new();
    fold.set_workspace("/tmp/work");
    let deltas = fold.apply_request(
        "mcpServer/elicitation/request",
        &browser_gate(),
        &serde_json::json!(0),
    );
    let cwd = deltas
        .iter()
        .find_map(|delta| match delta {
            Delta::BlockAdded { block: Block::Approval { cwd, .. }, .. } => Some(cwd.clone()),
            _ => None,
        })
        .expect("the gate cards an approval");
    assert_eq!(cwd, "/tmp/work", "the workspace stands in for the missing cwd");
}

/// One synthetic `mcpToolCall` per outcome, through the real fold: a
/// clean terminal run reads success with its output and exit code, a
/// nonzero exit fails closed, a still-open call reads running, and a
/// non-terminal call is carried generic with its wire status — never
/// raw JSON, never a forged success.
#[test]
fn mcp_tool_call_outcomes_fold_honestly() {
    fn completed(
        status: &str,
        arguments: serde_json::Value,
        error: Option<&str>,
        result: Option<serde_json::Value>,
    ) -> Frame {
        let line = serde_json::json!({
            "method": "item/completed",
            "params": {
                "threadId": "t",
                "turnId": "u",
                "item": {
                    "type": "mcpToolCall",
                    "id": "exec-1",
                    "server": "baaz",
                    "tool": "terminal_run",
                    "status": status,
                    "arguments": arguments,
                    "error": error.map(|message| serde_json::json!({"message": message})).unwrap_or(serde_json::Value::Null),
                    "result": result.unwrap_or(serde_json::Value::Null),
                    "durationMs": 7,
                },
            },
        })
        .to_string();
        crate::frame::decode_line(&line).expect("synthetic line decodes")
    }
    fn terminal_result(output: &str, exit_code: i32) -> serde_json::Value {
        serde_json::json!({
            "content": [{
                "type": "text",
                "text": serde_json::json!({
                    "tab": "t1", "block": "t1:0", "status": "exited",
                    "exit_code": exit_code, "duration_ms": 42, "output": output,
                })
                .to_string(),
            }],
        })
    }
    fn shell_of(frame: &Frame) -> (String, String, ToolStatus, ToolBody) {
        let mut fold = CodexFold::new();
        let deltas = fold.apply(frame);
        deltas
            .iter()
            .find_map(|delta| match delta {
                Delta::BlockAdded {
                    block:
                        Block::ToolCall { verb, target, status, body, .. },
                    ..
                } => Some((verb.clone(), target.clone(), *status, body.clone())),
                _ => None,
            })
            .expect("an mcpToolCall folds to a shell card")
    }
    let args = serde_json::json!({"command": "echo hi", "wait": "exit"});
    // Clean run: success, command plus tab, output and exit code.
    let (verb, target, status, body) =
        shell_of(&completed("completed", args.clone(), None, Some(terminal_result("hi\n", 0))));
    assert_eq!(verb, TERMINAL_RAN_VERB);
    assert_eq!(target, "echo hi · t1");
    assert_eq!(status, ToolStatus::Success);
    match body {
        ToolBody::Shell { output_lines, exit_code, live } => {
            assert_eq!(output_lines, ["hi"]);
            assert_eq!(exit_code, Some(0));
            assert!(!live);
        }
        body => panic!("a shell body, not {body:?}"),
    }
    // Nonzero exit: the same card, failed closed.
    let (_, _, status, _) =
        shell_of(&completed("completed", args.clone(), None, Some(terminal_result("", 3))));
    assert_eq!(status, ToolStatus::Error, "exit 3 is not success");
    // Still open: running, never done.
    let (verb, _, status, _) = shell_of(&completed("inProgress", args.clone(), None, None));
    assert_eq!(verb, TERMINAL_RUNNING_VERB);
    assert_eq!(status, ToolStatus::Running);
    // Failed without a refusal message: error, and the error is the body.
    let (verb, target, status, body) =
        shell_of(&completed("failed", args.clone(), Some("the bridge exploded"), None));
    assert_eq!(verb, TERMINAL_RAN_VERB);
    assert_eq!(target, "echo hi");
    assert_eq!(status, ToolStatus::Error);
    match body {
        ToolBody::Shell { output_lines, exit_code, .. } => {
            assert!(output_lines.iter().any(|line| line.contains("exploded")));
            assert_eq!(exit_code, None, "no exit code was reported");
        }
        body => panic!("a shell body, not {body:?}"),
    }
    // A call naming no command names its tool, never a guess.
    let (verb, target, status, _) = shell_of(&completed(
        "completed",
        serde_json::json!({"tab": "auto"}),
        None,
        None,
    ));
    assert_eq!((verb.as_str(), target.as_str(), status), ("Ran in terminal", "terminal_run", ToolStatus::Success));
}

/// A non-baaz `mcpToolCall` is carried, never forged: its wire status
/// survives, its message rides the card, and the card titles
/// `server/tool` — no raw result JSON, no `mcpToolCall` title, and
/// a failure never reads success.
#[test]
fn foreign_mcp_tool_calls_are_carried_never_forged() {
    let line = serde_json::json!({
        "method": "item/completed",
        "params": {
            "threadId": "t",
            "turnId": "u",
            "item": {
                "type": "mcpToolCall",
                "id": "exec-9",
                "server": "other",
                "tool": "thing",
                "status": "failed",
                "arguments": {"x": 1},
                "error": {"message": "boom"},
                "result": null,
                "durationMs": null,
            },
        },
    })
    .to_string();
    let frame = crate::frame::decode_line(&line).expect("synthetic line decodes");
    let mut fold = CodexFold::new();
    let deltas = fold.apply(&frame);
    assert!(
        deltas.iter().any(|delta| matches!(
            delta,
            Delta::BlockAdded {
                block: Block::ToolCall { kind: ToolKind::Mcp { server, .. }, status: ToolStatus::Error, body: ToolBody::Mcp { result_json, .. }, .. },
                ..
            } if server == "other" && result_json == "boom"
        )),
        "carried with its status and message: {deltas:?}"
    );
    assert!(
        !deltas.iter().any(|delta| matches!(
            delta,
            Delta::BlockAdded {
                block: Block::ToolCall { status: ToolStatus::Success, .. },
                ..
            }
        )),
        "no forged success"
    );
}

/// The elicitation gate parses Codex's own message strictly: the
/// live shape names `(server, tool)`, anything else names nothing —
/// and a server that disagrees with the request never mislabels.
#[test]
fn tool_gate_parses_strictly() {
    assert_eq!(
        parse_tool_gate("baaz", "Allow the baaz MCP server to run tool \"terminal_run\"?"),
        Some(("baaz".to_owned(), "terminal_run".to_owned()))
    );
    assert_eq!(parse_tool_gate("baaz", "Fill the form"), None);
    assert_eq!(
        parse_tool_gate("baaz", "Allow the other MCP server to run tool \"terminal_run\"?"),
        None,
        "a mismatched server never mislabels"
    );
    assert_eq!(
        parse_tool_gate("baaz", "Allow the baaz MCP server to run tool \"\"?"),
        None,
        "no empty tool"
    );
}

/// An elicitation that gates no tool call cards nothing: genuine
/// input stays a question on the answerable surface, never a forged
/// approval.
#[test]
fn non_tool_elicitations_card_nothing() {
    let params = serde_json::json!({
        "threadId": "t",
        "turnId": "u",
        "serverName": "s",
        "message": "Fill the form",
        "mode": "form",
        "requestedSchema": {},
    });
    let mut fold = CodexFold::new();
    assert!(
        fold.apply_request("mcpServer/elicitation/request", &params, &serde_json::json!(7)).is_empty()
    );
}

/// Approval fixture command executions fold to one shell card, completed
/// with exit 0.
#[test]
fn command_executions_fold_to_shell_cards() {
    let (_, deltas) = replay("approval.jsonl");
    // Final state per card: the start adds it running, the completion
    // updates it in place — so read the last add-or-update per card id.
    let mut order: Vec<String> = Vec::new();
    let mut final_state: std::collections::HashMap<String, (ToolStatus, String, Option<i32>)> =
        std::collections::HashMap::new();
    for delta in &deltas {
        let block = match delta {
            Delta::BlockAdded { block, .. } | Delta::BlockUpdated { block, .. } => block,
            _ => continue,
        };
        if let Block::ToolCall {
            id,
            kind: ToolKind::Shell,
            status,
            target,
            body: ToolBody::Shell { exit_code, .. },
            ..
        } = block
        {
            if !final_state.contains_key(id) {
                order.push(id.clone());
            }
            final_state.insert(id.clone(), (*status, target.clone(), *exit_code));
        }
    }
    let shells: Vec<(ToolStatus, String, Option<i32>)> = order
        .into_iter()
        .filter_map(|id| final_state.remove(&id))
        .collect();
    assert_eq!(shells.len(), 1, "one executed command, one card");
    assert_eq!(shells[0].0, ToolStatus::Success);
    assert_eq!(shells[0].2, Some(0));
    assert!(shells[0].1.contains("baaz_probe_write.txt"), "target: {}", shells[0].1);
}

/// B12: `commandActions` label read-only commands. All reads (or
/// listings) fold to a Read card naming the path; all searches to a
/// Search card naming the query; mixed or action-less commands stay
/// shell — one card per command either way.
#[test]
fn read_only_commands_fold_off_command_actions() {
    use crate::frame::CommandAction;
    fn action(action_type: &str, name: &str, path: &str, query: &str) -> CommandAction {
        CommandAction {
            action_type: action_type.to_owned(),
            command: String::new(),
            name: name.to_owned(),
            path: path.to_owned(),
            query: query.to_owned(),
        }
    }
    fn execution(actions: Vec<CommandAction>) -> Item {
        Item::CommandExecution {
            id: "exec-1".to_owned(),
            command: "/bin/zsh -lc 'rg gamma'".to_owned(),
            status: "completed".to_owned(),
            exit_code: Some(0),
            aggregated_output: None,
            duration_ms: Some(120),
            actions,
        }
    }
    fn face(item: &Item) -> (ToolKind, String, String) {
        match command_execution_block(item).0.block() {
            Block::ToolCall { kind, verb, target, .. } => (kind, verb, target),
            block => panic!("a command folds to a tool card: {block:?}"),
        }
    }
    let (kind, verb, target) = face(&execution(vec![
        action("read", "notes.txt", "/tmp/work/notes.txt", ""),
        action("listFiles", "", "/tmp/work", ""),
    ]));
    assert_eq!(kind, ToolKind::Read);
    assert_eq!(verb, "Read");
    assert_eq!(target, "/tmp/work/notes.txt");
    let (kind, verb, target) = face(&execution(vec![action("search", "", "", "gamma")]));
    assert_eq!(kind, ToolKind::Search);
    assert_eq!(verb, "Searched");
    assert_eq!(target, "gamma");
    let (kind, verb, _) = face(&execution(vec![
        action("read", "notes.txt", "/tmp/work/notes.txt", ""),
        action("search", "", "", "gamma"),
    ]));
    assert_eq!(kind, ToolKind::Shell, "mixed commands stay shell");
    assert_eq!(verb, "Ran");
    let (kind, verb, _) = face(&execution(Vec::new()));
    assert_eq!(kind, ToolKind::Shell, "action-less commands stay shell");
    assert_eq!(verb, "Ran");
    // A failed listing keeps its shell error card with the run's
    // output — never a quiet read label over lost stderr
    // (`error.jsonl`: `ls` on a missing dir).
    let failed = Item::CommandExecution {
        id: "exec-9".to_owned(),
        command: "/bin/zsh -lc 'ls /nonexistent-dir-xyz-123'".to_owned(),
        status: "failed".to_owned(),
        exit_code: None,
        aggregated_output: Some("ls: No such file".to_owned()),
        duration_ms: None,
        actions: vec![action("listFiles", "", "nonexistent-dir-xyz-123", "")],
    };
    let (kind, _, target) = face(&failed);
    assert_eq!(kind, ToolKind::Shell, "failures keep their error card");
    assert!(target.contains("ls"), "the failed command stays titled: {target}");
}

#[test]
fn thread_settings_updates_fold_into_the_mode_once() {
    // `fixtures/codex/thinking.jsonl` carries the server restating the
    // thread's settings after a per-turn override.
    let line = fixture_lines("thinking.jsonl")
        .into_iter()
        .find(|line| line.contains("thread/settings/updated"))
        .expect("a settings line");
    let envelope: Value = serde_json::from_str(&line).expect("json");
    let frame = envelope["frame"].to_string();
    let mut fold = CodexFold::new();
    let mut events = Vec::new();
    step_line(&mut fold, &frame, &mut |event| events.push(event));
    step_line(&mut fold, &frame, &mut |event| events.push(event));
    let modes: Vec<_> = events
        .into_iter()
        .filter_map(|event| match event {
            ProviderEvent::ApprovalModeChanged { mode, .. } => Some(mode),
            _ => None,
        })
        .collect();
    assert_eq!(modes, vec![PermissionMode::OnRequest], "on-request, announced once");
}

/// docs/90 3.6: every `thread/goal/updated` carries the goal's
/// `tokensUsed`, active ticks included, so the pill moves mid-turn.
#[test]
fn goal_updates_report_their_tokens_on_every_tick() {
    let mut fold = CodexFold::new();
    let mut events = Vec::new();
    for line in fixture_lines("goal-updated.ndjson") {
        let envelope: Value = serde_json::from_str(&line).expect("json");
        step_line(&mut fold, &envelope["frame"].to_string(), &mut |event| events.push(event));
    }
    let ticks: Vec<u64> = events
        .into_iter()
        .filter_map(|event| match event {
            ProviderEvent::GoalProgress { tokens_used, .. } => Some(tokens_used),
            _ => None,
        })
        .collect();
    assert_eq!(ticks, vec![3721, 3721, 4252]);
}

/// docs/87 18.10: Codex's own goal state reaches the app, except the
/// "still working" status that rides every token tick. Fixture:
/// `goal-updated.ndjson` (active and complete captured live in 15.1;
/// blocked is that frame with the schema's `blocked` status).
#[test]
fn goal_updates_report_every_status_but_active() {
    let mut fold = CodexFold::new();
    let mut events = Vec::new();
    for line in fixture_lines("goal-updated.ndjson") {
        let envelope: Value = serde_json::from_str(&line).expect("json");
        step_line(&mut fold, &envelope["frame"].to_string(), &mut |event| events.push(event));
    }
    let statuses: Vec<(String, String)> = events
        .into_iter()
        .filter_map(|event| match event {
            ProviderEvent::GoalStatus { session_id, status } => Some((session_id, status)),
            _ => None,
        })
        .collect();
    let thread = "01a212d5-6bb3-7f72-89a1-d54d205112a4".to_owned();
    assert_eq!(statuses, vec![(thread.clone(), "blocked".to_owned()), (thread, "complete".to_owned())]);
}

/// A-032: Codex's read card was inert — no output, no unfold, and a
/// "0.0 s" duration. It carries what the command printed.
#[test]
fn a_codex_read_carries_what_it_read() {
    let item = Item::CommandExecution {
        id: "exec-read".to_owned(),
        command: "/bin/zsh -lc 'cat src/tally.py'".to_owned(),
        status: "completed".to_owned(),
        exit_code: Some(0),
        aggregated_output: Some("def add(a, b):\n    return a + b\n".to_owned()),
        duration_ms: Some(0),
        actions: vec![crate::frame::CommandAction { action_type: "read".to_owned(), command: String::new(), name: "tally.py".to_owned(), path: "src/tally.py".to_owned(), query: String::new() }],
    };
    match command_execution_block(&item).0.block() {
        Block::ToolCall { kind: ToolKind::Read, body: ToolBody::Read { lines, output_lines }, .. } => {
            assert_eq!(lines, 2);
            assert_eq!(output_lines, vec!["def add(a, b):".to_owned(), "    return a + b".to_owned()]);
        }
        block => panic!("a read card with its text: {block:?}"),
    }
}

/// A-022 (9 Dec audit, diag/A-022.md): the person steers while Codex is
/// answering. Codex discards the answer it was writing and starts again
/// under a new item id; the words the person already read stay above
/// the steer, settled as written. A Stop then cuts off only the new
/// answer, and only that is handed back to Codex; a turn that completes
/// keeps both.
#[test]
fn a_steer_mid_answer_keeps_the_answer_already_shown() {
    let numbers = |to: usize| (1..=to).map(|n| format!("{n}\n")).collect::<String>();
    let frames = |end: &[&str]| {
        let mut lines = vec![
            r#"{"method":"thread/started","params":{"thread":{"id":"th-1","sessionId":"th-1"}}}"#.to_owned(),
            r#"{"method":"turn/started","params":{"threadId":"th-1","turn":{"id":"T","items":[],"status":"inProgress"}}}"#.to_owned(),
            r#"{"method":"item/completed","params":{"threadId":"th-1","turnId":"T","item":{"type":"userMessage","id":"U1","content":[{"type":"text","text":"Write the numbers from 1 to 400"}]}}}"#.to_owned(),
        ];
        let delta = |item: &str, n: usize| {
            serde_json::json!({"method":"item/agentMessage/delta","params":{"threadId":"th-1","turnId":"T","itemId":item,"delta":format!("{n}\n")}}).to_string()
        };
        lines.extend((1..=79).map(|n| delta("A", n)));
        lines.push(r#"{"method":"item/completed","params":{"threadId":"th-1","turnId":"T","item":{"type":"userMessage","id":"S","content":[{"type":"text","text":"after that, say done"}]}}}"#.to_owned());
        lines.extend((1..=48).map(|n| delta("B", n)));
        lines.extend(end.iter().map(|line| (*line).to_owned()));
        lines
    };
    let fold_all = |lines: &[String]| {
        let mut fold = CodexFold::new();
        for line in lines {
            step_line(&mut fold, line, &mut |_| {});
        }
        fold
    };
    let blocks_of = |fold: &CodexFold, id: &str| -> Vec<Block> {
        fold.builder.session().turn(id).map(|turn| turn.blocks().to_vec()).unwrap_or_default()
    };

    let stopped = frames(&[r#"{"method":"turn/completed","params":{"threadId":"th-1","turn":{"id":"T","items":[],"status":"interrupted"}}}"#]);
    let mut fold = fold_all(&stopped);
    let blocks = blocks_of(&fold, "T");
    assert!(
        matches!(blocks.first(), Some(Block::Text { text, streaming: false }) if *text == numbers(79)),
        "the answer the person read stays, settled: {blocks:?}"
    );
    assert!(
        matches!(blocks.get(1), Some(Block::Text { text, streaming: false }) if *text == numbers(48)),
        "the restarted answer follows: {blocks:?}"
    );
    assert!(matches!(blocks.get(2), Some(Block::Marker { kind: MarkerKind::TurnCancelled, .. })), "{blocks:?}");
    assert!(
        fold.builder.session().turns.iter().any(|turn| matches!(turn, Turn::User { id, text, .. } if id == "S" && text == "after that, say done")),
        "the steer keeps its bubble"
    );
    let (_, words) = fold.take_cut_off().expect("a stopped reply");
    assert_eq!(words, numbers(48), "only what followed the steer goes back to Codex");

    let completed = frames(&[
        r#"{"method":"item/completed","params":{"threadId":"th-1","turnId":"T","item":{"type":"agentMessage","id":"B","text":"1\n2\ndone"}}}"#,
        r#"{"method":"turn/completed","params":{"threadId":"th-1","turn":{"id":"T","items":[],"status":"completed"}}}"#,
    ]);
    let mut fold = fold_all(&completed);
    let shown: Vec<String> = blocks_of(&fold, "T")
        .into_iter()
        .filter_map(|block| match block {
            Block::Text { text, .. } => Some(text),
            _ => None,
        })
        .collect();
    assert_eq!(shown, [numbers(79), "1\n2\ndone".to_owned()], "both answers stay on a completed turn");
    assert!(fold.take_cut_off().is_none());
}
