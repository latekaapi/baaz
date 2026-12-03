//! Seam-level tests: the enforced gate and the stored-history commands.
//!
//! All offline: no `claude` process is ever spawned. Stored history is
//! exercised by planting a fixture copy under a fake `$HOME`.

use provider::{
    Ack, Command, Provider, ProviderAdapter, ProviderError, ProviderEvent, QuestionAnswer,
};
use provider_claude_code::ClaudeCodeAdapter;

/// The program every adapter here is built with: a path that cannot exist,
/// so nothing these tests do can reach the installed `claude` (the
/// no-real-CLI ratchet, `provider/tests/no_real_cli.rs`).
const NO_CLI: &str = "/nonexistent/baaz-test/claude";

fn answer_command() -> Command {
    Command::AnswerQuestion {
        request_id: "q-1".into(),
        session_id: "s-1".into(),
        question: "prompt-1".into(),
        answers: vec![QuestionAnswer {
            question_id: "prompt-1".into(),
            selected_label: Some("yes".into()),
            selected_labels: None,
            free_text: None,
            note: None,
        }],
    }
}

#[test]
fn a_question_for_no_live_session_is_never_spelled_ok() {
    // Questions is Unverified (AskUserQuestion folds to cards): the gate
    // lets the answer through, and with no child the adapter refuses it —
    // an answer that reached nobody is never Ok.
    let adapter = ClaudeCodeAdapter::new(NO_CLI);
    let provider = Provider::new(adapter);
    let error = provider.send(answer_command()).expect_err("no child, no answer");
    assert!(!error.is_unsupported(), "the gate lets questions through now: {error:?}");
}

#[test]
fn unsupported_is_never_spelled_as_success() {
    let adapter = ClaudeCodeAdapter::new(NO_CLI);
    // Login has no CLI surface: refused, not Ok.
    let error = adapter
        .dispatch(Command::BeginLogin { api_key: None })
        .expect_err("begin-login must not succeed");
    assert!(matches!(error, ProviderError::Unsupported { .. }));
    // Interrupt on a session this adapter does not hold: an error, not Ok.
    adapter
        .dispatch(Command::InterruptTurn {
            request_id: "i-1".into(),
            session_id: "s-1".into(),
            turn: None,
            retract: false,
        })
        .expect_err("interrupt of a session never attached must not succeed");
    // Submit with no child: unavailable, not Ok.
    let error = adapter
        .dispatch(Command::SubmitInput {
            request_id: "t-1".into(),
            session_id: "s-1".into(),
            parts: vec![provider::SubmissionPart::Text("hi".into())],
            display_text: None,
            effort: None,
        })
        .expect_err("submit with no child must not succeed");
    assert!(matches!(error, ProviderError::Unavailable { .. }));
}

#[test]
fn stored_history_serves_read_and_page_but_never_guesses() {
    use provider_claude_code::history;
    // Plant basic.jsonl as the stored transcript for one session under a
    // fake home, at the resolved slug for a temp cwd — via the REAL slug
    // function, so this test fails if the slugging logic drifts from the
    // lookup path (a hand-rolled transform would pass with no slug logic
    // at all).
    let root = std::env::temp_dir().join("cc-seam-test-history");
    let _ = std::fs::remove_dir_all(&root);
    let cwd = root.join("work");
    let home = root.join("home");
    std::fs::create_dir_all(&cwd).expect("cwd");
    let resolved = history::resolve_cwd(&cwd).expect("resolves");
    let slug = history::slug_for_cwd(&resolved);
    let dir = home.join(".claude").join("projects").join(&slug);
    std::fs::create_dir_all(&dir).expect("slug dir");
    let fixture = std::fs::read_to_string(format!(
        "{}/../../fixtures/claude-code/basic.jsonl",
        env!("CARGO_MANIFEST_DIR")
    ))
    .expect("fixture reads");
    std::fs::write(dir.join("sess-stored.jsonl"), &fixture).expect("plant");
    // The resolver names exactly this file — the lookup below must agree.
    assert_eq!(
        history::stored_transcript_path(&cwd, "sess-stored", Some(&home)),
        Some(dir.join("sess-stored.jsonl"))
    );

    // A second session under another folder's slug directory, as a branch
    // or a landed session is: its own id finds it from here.
    let other_cwd = root.join("other-work");
    std::fs::create_dir_all(&other_cwd).expect("other cwd");
    let other_slug =
        history::slug_for_cwd(&history::resolve_cwd(&other_cwd).expect("other resolves"));
    assert_ne!(other_slug, slug, "slugs must differ for this test to mean anything");
    let other_dir = home.join(".claude").join("projects").join(&other_slug);
    std::fs::create_dir_all(&other_dir).expect("other slug dir");
    std::fs::write(other_dir.join("sess-moved.jsonl"), &fixture).expect("plant moved");

    let adapter =
        ClaudeCodeAdapter::new(NO_CLI).with_home(home.clone()).with_workspace(cwd);
    let ack = adapter
        .dispatch(Command::ReadSession { session_id: "sess-stored".into(), metadata_only: false })
        .expect("stored session reads");
    assert!(matches!(ack, Ack::SessionRead { session_id, .. } if session_id == "sess-stored"));

    let ack = adapter
        .dispatch(Command::PageTranscript {
            session_id: "sess-stored".into(),
            after: None,
            limit: 100,
            backward: false,
        })
        .expect("stored transcript pages");
    let (deltas, next) = match ack {
        Ack::TranscriptPage { deltas, next_cursor } => (deltas, next_cursor),
        other => panic!("expected a page, got {other:?}"),
    };
    assert!(!deltas.is_empty(), "basic.jsonl pages to real deltas");
    assert!(next.is_none(), "one page holds the whole turn");

    // Unknown session: honest unavailable, never a neighboring file.
    let error = adapter
        .dispatch(Command::ReadSession { session_id: "sess-absent".into(), metadata_only: false })
        .expect_err("absent session must not read");
    assert!(matches!(error, ProviderError::Unavailable { .. }));

    // A session the app keeps in another folder than its file began in
    // reads by its exact id (docs/90 F-326).
    let ack = adapter
        .dispatch(Command::ReadSession { session_id: "sess-moved".into(), metadata_only: false })
        .expect("a moved session reads");
    assert!(matches!(ack, Ack::SessionRead { session_id, .. } if session_id == "sess-moved"));

    // Two files under that id, neither in its own folder: refused.
    let twin_dir = home.join(".claude").join("projects").join("-elsewhere");
    std::fs::create_dir_all(&twin_dir).expect("twin dir");
    std::fs::write(twin_dir.join("sess-moved.jsonl"), &fixture).expect("plant twin");
    for command in [
        Command::ReadSession { session_id: "sess-moved".into(), metadata_only: false },
        Command::PageTranscript { session_id: "sess-moved".into(), after: None, limit: 100, backward: false },
    ] {
        let error = adapter.dispatch(command).expect_err("twins are never picked between");
        assert!(matches!(error, ProviderError::Unavailable { .. }));
    }

    let _ = std::fs::remove_dir_all(&root);
}

/// Resume replays the stored transcript exactly once and names the model.
///
/// Plants the live-captured `stored-history.jsonl` (one "Say R1" turn, no
/// `result` frame in the file) as the stored transcript, then:
/// * `PageTranscript` folds it to one user bubble, one assistant answer,
///   and one finish — the finish synthesised from the stored usage, so a
///   reopened view settles instead of hanging on "working";
/// * the finish carries the stored model (`message.model`);
/// * `ResumeSession` (over a stub child — `/usr/bin/true` exits at once,
///   so no `claude` ever runs) emits the same deltas as a `Deltas` event
///   before any live delta;
/// * a NEW stream echo (fresh uuid) still bubbles afterwards — the W4d
///   seeding swallows only the stored uuid, never the next turn.
#[test]
fn resume_replays_stored_history_once_with_its_model() {
    use provider_claude_code::{fold::ClaudeFold, frame::decode_line, history};

    let root = std::env::temp_dir().join("cc-seam-test-resume");
    let _ = std::fs::remove_dir_all(&root);
    let cwd = root.join("work");
    let home = root.join("home");
    std::fs::create_dir_all(&cwd).expect("cwd");
    let resolved = history::resolve_cwd(&cwd).expect("resolves");
    let slug = history::slug_for_cwd(&resolved);
    let dir = home.join(".claude").join("projects").join(&slug);
    std::fs::create_dir_all(&dir).expect("slug dir");
    let session_id = "af18b5bb-1ff5-4ba2-825c-94804b78834e";
    let fixture = std::fs::read_to_string(format!(
        "{}/../../fixtures/claude-code/stored-history.jsonl",
        env!("CARGO_MANIFEST_DIR")
    ))
    .expect("fixture reads");
    assert!(
        fixture.contains(session_id),
        "the fixture must carry the session the test reopens"
    );
    std::fs::write(dir.join(format!("{session_id}.jsonl")), &fixture).expect("plant");

    let adapter =
        ClaudeCodeAdapter::new(NO_CLI).with_home(home.clone()).with_workspace(cwd.clone());

    // The page a reopen shows: bubble, answer, finish — each exactly once.
    let ack = adapter
        .dispatch(Command::PageTranscript {
            session_id: session_id.into(),
            after: None,
            limit: 100,
            backward: false,
        })
        .expect("stored transcript pages");
    let (deltas, next) = match ack {
        Ack::TranscriptPage { deltas, next_cursor } => (deltas, next_cursor),
        other => panic!("expected a page, got {other:?}"),
    };
    assert!(next.is_none(), "one page holds the whole turn");
    let bubbles: Vec<&str> = deltas
        .iter()
        .filter_map(|delta| match delta {
            aui_protocol::Delta::TurnStarted {
                turn: aui_protocol::Turn::User { text, .. },
            } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(bubbles, ["Say R1 and nothing else"], "the prior prompt renders once: {bubbles:?}");
    let answers: Vec<&str> = deltas
        .iter()
        .filter_map(|delta| match delta {
            aui_protocol::Delta::BlockAdded {
                block: aui_protocol::Block::Text { text, .. },
                ..
            } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(answers, ["R1"], "the prior answer renders once: {answers:?}");
    let finishes: Vec<&aui_protocol::TurnMeta> = deltas
        .iter()
        .filter_map(|delta| match delta {
            aui_protocol::Delta::TurnFinished { meta, .. } => Some(meta),
            _ => None,
        })
        .collect();
    assert_eq!(finishes.len(), 1, "the stored turn closes once, or the view hangs working");
    assert_eq!(finishes[0].model, "claude-opus-5", "the chip's model comes from history");
    assert!(finishes[0].tokens_in > 0, "the footer keeps the stored usage: {:?}", finishes[0]);

    // Resume over a stub child replays the same history as an event
    // (`/usr/bin/true` exits at once with no stdout: the pump ends, the
    // replay below is the only history source).
    let resumed = ClaudeCodeAdapter::new("/usr/bin/true")
        .with_home(home)
        .with_workspace(cwd);
    let ack = resumed
        .dispatch(Command::ResumeSession {
            request_id: "r-1".into(),
            session_id: session_id.into(),
            cursor: None,
            metadata_only: false,
            mode: None,
            workspace: None,
            env: Vec::new(),
        })
        .expect("resume lands over the stub");
    assert!(
        matches!(ack, Ack::Session { session_id: ref held, .. } if held == session_id),
        "resume keeps the id: {ack:?}"
    );
    let replayed = resumed
        .events()
        .try_iter()
        .filter_map(|event| match event {
            ProviderEvent::Deltas { deltas, .. } => Some(deltas),
            _ => None,
        })
        .flatten()
        .collect::<Vec<_>>();
    assert_eq!(replayed, deltas, "resume replays what the page serves — one copy");

    // The next turn still bubbles: seeding swallowed the stored uuid only.
    let mut fold = ClaudeFold::new();
    for line in fixture.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let Ok(frame) = decode_line(line) else { continue };
        if let provider_claude_code::frame::Frame::UserText { uuid, .. } = &frame {
            fold.mark_user_echo_seen(uuid);
        }
    }
    let echo = r#"{"type":"user","message":{"role":"user","content":[{"type":"text","text":"Say R2"}]},"session_id":"SES","uuid":"u-fresh-2"}"#
        .replace("SES", session_id);
    let frame = decode_line(&echo).expect("stream echo decodes");
    let next: Vec<_> = {
        let mut live = fold.apply(&frame).into_iter().collect::<Vec<_>>();
        // A second arrival of the STORED echo stays silent.
        let stored_echo = fixture
            .lines()
            .find_map(|line| {
                decode_line(line).ok().filter(|frame| {
                    matches!(
                        frame,
                        provider_claude_code::frame::Frame::UserText { uuid, .. }
                        if uuid == "6aeb89c4-f5f1-422e-98fc-fd78222e37e3"
                    )
                })
            })
            .expect("the fixture carries its user echo");
        live.extend(fold.apply(&stored_echo));
        live
    };
    assert_eq!(
        next.iter()
            .filter_map(|delta| match delta {
                aui_protocol::Delta::TurnStarted {
                    turn: aui_protocol::Turn::User { text, .. },
                } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>(),
        ["Say R2"],
        "the new turn bubbles; the stored echo does not repeat"
    );

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn read_account_reports_the_live_meter_label() {
    let adapter = ClaudeCodeAdapter::new(NO_CLI);
    let ack = adapter.dispatch(Command::ReadAccount).expect("account reads");
    match ack {
        Ack::Account { signed_in, label, .. } => {
            // No meter reading observed yet: no login claimed. `claude
            // --version` succeeds logged-out, so a fresh adapter must read
            // false — fail closed. (The true branch — a meter reading seen
            // from the live child — is covered by the unit tests in
            // src/lib.rs, which can reach the fold.)
            assert!(!signed_in, "no reading seen, no login claimed");
            assert!(label.is_none(), "no meter seen yet, no label invented");
        }
        other => panic!("expected account, got {other:?}"),
    }
}

/// A resume whose transcript is on no slug directory of the config dir
/// can never succeed: `--resume` dies on it. It is refused typed
/// (`HistoryMissing`) before any child spawns, so the host lands its
/// failure view instead of a lost-child banner promising to pick up where
/// it left off over an empty transcript (QA 2026-10-30).
#[test]
fn a_resume_with_no_transcript_is_refused_typed_before_any_spawn() {
    let root = std::env::temp_dir().join(format!("cc-seam-test-no-transcript-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let cwd = root.join("work");
    let home = root.join("home");
    std::fs::create_dir_all(&cwd).expect("cwd");
    std::fs::create_dir_all(home.join(".claude").join("projects")).expect("projects");
    // `/usr/bin/true` would "spawn" fine: only the up-front check refuses.
    let adapter = ClaudeCodeAdapter::new("/usr/bin/true").with_home(home).with_workspace(cwd);
    let error = adapter
        .dispatch(Command::ResumeSession {
            request_id: "r-1".into(),
            session_id: "0b4d1d4e-0000-4000-8000-00000000dead".into(),
            cursor: None,
            metadata_only: false,
            mode: None,
            workspace: None,
            env: Vec::new(),
        })
        .expect_err("a resume with no stored transcript is refused");
    assert_eq!(error.hint(), provider::RefusalHint::HistoryMissing, "typed, not a child loss: {error:?}");
    assert!(
        adapter.events().try_iter().all(|event| !matches!(event, ProviderEvent::ConnectionLost { .. })),
        "no child ran, so nothing was lost"
    );
    let _ = std::fs::remove_dir_all(&root);
}
