use super::*;

/// The program an adapter that must never spawn is built with: a path
/// that cannot exist, so a regression that starts a child fails to
/// spawn instead of reaching the installed CLI (the no-real-CLI
/// ratchet, `provider/tests/no_real_cli.rs`).
const NO_CLI: &str = "/nonexistent/baaz-test/claude";

fn meter_line() -> &'static str {
    r#"{"type":"rate_limit_event","rate_limit_info":{"status":"allowed_warning","resetsAt":1790384400,"rateLimitType":"seven_day","utilization":0.97,"isUsingOverage":true,"surpassedThreshold":0.75,"unifiedWindows":{"five_hour":{"utilization":0.9,"resetsAt":1790187000},"seven_day":{"utilization":0.97,"resetsAt":1790384400}}}}"#
}

/// An attached file and the typed words are two paragraphs.
#[test]
fn an_attached_files_text_never_runs_into_the_typed_words() {
    let text = |t: &str| provider::SubmissionPart::Text(t.into());
    let (joined, images) = ClaudeCodeAdapter::split_parts(&[text("--- file: a.txt ---\nlast line"), text("fix this")]);
    assert_eq!(joined, "--- file: a.txt ---\nlast line\n\nfix this");
    assert!(images.is_empty());
    assert_eq!(ClaudeCodeAdapter::split_parts(&[text("fix this")]).0, "fix this");
}

#[test]
fn read_account_is_false_until_a_meter_reading_is_seen() {
    // Fresh adapter: no meter observed, so no login claimed. A
    // hardcoded `true` fails this test.
    let adapter = ClaudeCodeAdapter::new(NO_CLI);
    let ack = adapter.dispatch(Command::ReadAccount).expect("account reads");
    assert!(
        matches!(ack, Ack::Account { signed_in: false, label: None, .. }),
        "no reading seen, no login claimed: {ack:?}"
    );
}

/// Seed an executable fake binary in a fresh temp dir.
fn seed_executable(tag: &str, name: &str, body: &str) -> (std::path::PathBuf, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!(
        "baaz-claude-shebang-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or(0)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp dir");
    let path = dir.join(name);
    std::fs::write(&path, body).expect("fake writes");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mut perms = std::fs::metadata(&path).expect("fake metadata").permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&path, perms).expect("fake executable");
    }
    (dir, path)
}

#[test]
fn a_failed_version_is_never_below_the_floor() {
    // The Dock failure shape: a non-zero exit with the spawn error on
    // stderr and empty stdout. The old code compared that stderr
    // against the floor and refused with "… is below the floor …".
    let (dir, claude) = seed_executable(
        "fail",
        "claude",
        "#!/bin/sh\necho 'env: node: No such file or directory' >&2\nexit 127\n",
    );
    let mut adapter = ClaudeCodeAdapter::new(&claude.to_string_lossy());
    let error = adapter.connect(&ConnectInfo::new("baaz", "0.0.0")).expect_err("127 fails");
    match error {
        ProviderError::Unavailable { reason } => {
            assert!(reason.contains("--version failed"), "honest failure: {reason}");
            assert!(reason.contains("env: node: No such file or directory"), "stderr kept: {reason}");
            assert!(!reason.contains("below the floor"), "never a floor refusal: {reason}");
        }
        other => panic!("a spawn failure is unavailable, got {other:?}"),
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_unparseable_version_is_never_below_the_floor() {
    // Exit 0 but no version on stdout: nothing to compare against the
    // floor, so the probe says what it could not read.
    let (dir, claude) =
        seed_executable("garbage", "claude", "#!/bin/sh\necho 'not a version'\nexit 0\n");
    let mut adapter = ClaudeCodeAdapter::new(&claude.to_string_lossy());
    let error = adapter.connect(&ConnectInfo::new("baaz", "0.0.0")).expect_err("garbage fails");
    match error {
        ProviderError::Unavailable { reason } => {
            assert!(reason.contains("could not read claude version"), "honest failure: {reason}");
            assert!(!reason.contains("below the floor"), "never a floor refusal: {reason}");
        }
        other => panic!("an unreadable version is unavailable, got {other:?}"),
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn select_model_applies_on_a_session_with_turns() {
    // Offline throughout: the program name does not exist, so a stray
    // spawn would fail loudly, and the transcript below is
    // `basic.jsonl` folded through the shared stream path — a session
    // with a finished turn in it, not a fresh one. Model is
    // switchable; provider is not.
    let adapter = ClaudeCodeAdapter::new("claude-must-never-spawn");
    let path =
        format!("{}/../../fixtures/claude-code/basic.jsonl", env!("CARGO_MANIFEST_DIR"));
    let text = std::fs::read_to_string(path).expect("fixture reads");
    {
        let mut fold = adapter.fold.lock().expect("fold mutex");
        for line in text.lines() {
            if line.trim().is_empty() {
                continue;
            }
            crate::fold::step_line(&mut fold, line, &mut |_| {});
        }
    }
    let session =
        adapter.fold.lock().expect("fold mutex").session_id().expect("init seen").to_owned();
    adapter.attach_session_for_tests(&session);
    let ack = adapter
        .dispatch(Command::SelectModel {
            request_id: "r-1".into(),
            session_id: session.clone(),
            model: "sonnet".into(),
            model_provider: None,
        })
        .expect("a session with turns changes model");
    assert_eq!(ack, Ack::Accepted);
    assert_eq!(adapter.fold.lock().expect("fold mutex").model(), Some("sonnet"));
    assert_eq!(
        adapter.hub.settings().model.as_deref(),
        Some("sonnet"),
        "the recorded model rides the next resume's --model"
    );
    // Another session's id is refused and changes nothing.
    let refused = adapter
        .dispatch(Command::SelectModel {
            request_id: "r-2".into(),
            session_id: "someone-else".into(),
            model: "opus".into(),
            model_provider: None,
        })
        .expect_err("a foreign session is refused");
    assert!(matches!(refused, ProviderError::Rejected { .. }), "got {refused:?}");
    assert_eq!(adapter.fold.lock().expect("fold mutex").model(), Some("sonnet"));
}

/// Owner 2026-10-21: the effort menu offered only Default because the
/// view's attach-time `ListModels` came before this answer and nothing
/// asked again. The answer now tells the view its catalog is here.
#[test]
fn the_initialize_answer_announces_the_catalog() {
    let adapter = ClaudeCodeAdapter::new("claude-must-never-spawn");
    adapter.attach_session_for_tests("s-1");
    adapter.hub.track(PendingControl::new(PendingControlKind::Initialize, "req_init_1".into()));
    let events = adapter.events();
    let path = format!("{}/../../fixtures/claude-code/permission.jsonl", env!("CARGO_MANIFEST_DIR"));
    for line in std::fs::read_to_string(path).expect("fixture reads").lines().filter(|l| !l.trim().is_empty()) {
        adapter.ingest_child_line(line);
    }
    let mut announced = Vec::new();
    while let Ok(event) = events.try_recv() {
        if let ProviderEvent::ModelCatalogChanged { session_id } = event {
            announced.push(session_id);
        }
    }
    assert_eq!(announced, ["s-1"], "one announcement, for the session the child serves");
}

#[test]
fn list_models_serves_the_initialize_catalog_including_fable() {
    // Offline throughout: the program name does not exist, so a stray
    // spawn would fail loudly, and the transcript below is
    // `permission.jsonl` ingested through the shared ingest path — the
    // initialize answer confirms by id exactly as live.
    let adapter = ClaudeCodeAdapter::new("claude-must-never-spawn");
    let path =
        format!("{}/../../fixtures/claude-code/permission.jsonl", env!("CARGO_MANIFEST_DIR"));
    let text = std::fs::read_to_string(path).expect("fixture reads");
    {
        // The fixture's catalog answer echoes `req_init_1`: track the
        // initialize request it replies to, or the id match refuses it.
        adapter.hub.track(PendingControl::new(PendingControlKind::Initialize, "req_init_1".into()));
        for line in text.lines() {
            if line.trim().is_empty() {
                continue;
            }
            adapter.ingest_child_line(line);
        }
        assert_eq!(
            adapter.fold.lock().expect("fold mutex").catalog_models().len(),
            5,
            "the initialize answer lands on its id match"
        );
    }
    // Before any answer lands the catalog is honestly unknown — never
    // the supplied fallback served as the child's own.
    let fresh = ClaudeCodeAdapter::new("claude-must-never-spawn");
    assert!(
        matches!(
            fresh.dispatch(Command::ListModels { session: None }),
            Err(ProviderError::Unavailable { .. })
        ),
        "no answer yet, no catalog"
    );
    let session =
        adapter.fold.lock().expect("fold mutex").session_id().expect("init seen").to_owned();
    adapter.attach_session_for_tests(&session);
    let ack = adapter
        .dispatch(Command::ListModels { session: Some(session.clone()) })
        .expect("the folded catalog serves");
    match ack {
        Ack::ModelCatalog { models, provider } => {
            assert_eq!(provider, "anthropic");
            let ids: Vec<&str> = models.iter().map(|row| row.id.as_str()).collect();
            assert_eq!(
                ids,
                ["default", "opus[1m]", "claude-fable-5-1[1m]", "sonnet", "haiku"],
                "every row, in answer order: {ids:?}"
            );
            let fable = models
                .iter()
                .find(|row| row.id == "claude-fable-5-1[1m]")
                .expect("fable serves");
            assert_eq!(fable.label, "Fable", "the label is the displayName");
            assert_eq!(fable.efforts, ["low", "medium", "high", "xhigh", "max"]);
            assert!(
                fable.description.as_deref().is_some_and(|detail| detail
                    .contains("claude-fable-5-1")),
                "the detail line names the resolved id: {:?}",
                fable.description
            );
            let haiku =
                models.iter().find(|row| row.id == "haiku").expect("haiku serves");
            assert!(haiku.efforts.is_empty(), "haiku names no effort levels");
            assert!(
                models.iter().all(|row| !row.active),
                "nothing picked yet, nothing marked"
            );
        }
        other => panic!("expected a catalog, got {other:?}"),
    }
    // A pick flags its row: the chip, the menus and the ack agree.
    adapter
        .dispatch(Command::SelectModel {
            request_id: "r-1".into(),
            session_id: session.clone(),
            model: "sonnet".into(),
            model_provider: None,
        })
        .expect("a pick lands");
    let ack = adapter
        .dispatch(Command::ListModels { session: Some(session.clone()) })
        .expect("the catalog serves again");
    match ack {
        Ack::ModelCatalog { models, .. } => {
            let active: Vec<&str> = models
                .iter()
                .filter(|row| row.active)
                .map(|row| row.id.as_str())
                .collect();
            assert_eq!(active, ["sonnet"], "the pick marks its row");
        }
        other => panic!("expected a catalog, got {other:?}"),
    }
}

#[test]
fn select_model_writes_a_set_model_control_request() {
    // Offline: no child runs, so nothing is delivered — but the line
    // addressed to the child is recorded byte-for-byte, which is what a
    // live child receives on its stdin.
    let adapter = ClaudeCodeAdapter::new("claude-must-never-spawn");
    adapter.attach_session_for_tests("sess-7");
    adapter
        .dispatch(Command::SelectModel {
            request_id: "r-1".into(),
            session_id: "sess-7".into(),
            model: "sonnet".into(),
            model_provider: None,
        })
        .expect("a pick lands");
    let lines = adapter.sent_control_lines();
    assert_eq!(lines.len(), 1, "one control line addressed: {lines:?}");
    let written: serde_json::Value =
        serde_json::from_str(&lines[0]).expect("the line encodes JSON");
    assert_eq!(
        written,
        serde_json::json!({
            "type": "control_request",
            "request_id": written.get("request_id").expect("the line mints an id"),
            "request": {"subtype": "set_model", "model": "sonnet"},
        }),
        "the live child gets set_model, never a relaunch"
    );
    // The control shapes themselves pin the probed wire bytes.
    let effort: serde_json::Value =
        serde_json::from_str(&apply_effort_control_request("req-e", "high"))
            .expect("encodes JSON");
    assert_eq!(
        effort.get("request"),
        Some(&serde_json::json!({
            "subtype": "apply_flag_settings",
            "settings": {"effortLevel": "high"},
        })),
        "effort rides apply_flag_settings, never a relaunch"
    );
    let init: serde_json::Value =
        serde_json::from_str(&initialize_control_request("req-i")).expect("encodes JSON");
    assert_eq!(
        init.get("request"),
        Some(&serde_json::json!({"subtype": "initialize"})),
        "every spawn opens with initialize"
    );
}

#[test]
fn clearing_the_effort_relaunches_flagless_with_resume() {
    // Offline throughout: `resume_launch_for_effort` is pure — the
    // clearing direction of the `SubmitInput` decision (raising a level
    // rides `apply_flag_settings`, never a relaunch) — so no `claude`
    // process spawns.
    let adapter = ClaudeCodeAdapter::new("claude-must-never-spawn");
    adapter.attach_session_for_tests("sess-9");
    // Same level (none anywhere): no swap, the turn goes straight in.
    assert!(
        adapter.resume_launch_for_effort("sess-9", None).is_none(),
        "no effort anywhere means no relaunch"
    );
    // Clearing back to Default while a level is in effect: `--resume
    // <id>` without `--effort`, carrying the recorded `--model` along.
    adapter.hub.settings().model = Some("sonnet".into());
    adapter.hub.settings().effort = Some("high".into());
    let launch = adapter
        .resume_launch_for_effort("sess-9", None)
        .expect("clearing the effort relaunches");
    let argv = &launch.argv;
    let resume = argv.iter().position(|arg| arg == "--resume").expect("--resume");
    assert_eq!(argv.get(resume + 1).map(String::as_str), Some("sess-9"));
    assert!(
        !argv.iter().any(|arg| arg == "--effort"),
        "clearing relaunches flagless: {argv:?}"
    );
    let model = argv.iter().position(|arg| arg == "--model").expect("--model");
    assert_eq!(argv.get(model + 1).map(String::as_str), Some("sonnet"));
    assert_eq!(launch.session_id, "sess-9");
    // Once the child flies Default, staying there is a no-op: the turn
    // must not pay a relaunch every send.
    adapter.hub.settings().effort = None;
    assert!(
        adapter.resume_launch_for_effort("sess-9", None).is_none(),
        "default needs no swap"
    );
}

/// a level raised live clears back to Default over the
/// control channel — `apply_flag_settings{effortLevel: null}` — with no
/// relaunch (no spawn: the stand-in program must never run); a level
/// the child was launched with (`--effort`) still relaunches flagless.
#[test]
fn clearing_a_live_raised_effort_sends_null_and_never_relaunches() {
    let adapter = ClaudeCodeAdapter::new("claude-must-never-spawn");
    adapter.attach_session_for_tests("sess-9");
    adapter.hub.settings().effort = Some("high".into());
    let _ = adapter.dispatch(Command::SubmitInput {
        request_id: "t-1".into(),
        session_id: "sess-9".into(),
        parts: vec![provider::SubmissionPart::Text("hi".into())],
        display_text: None,
        effort: None,
    });
    let lines: Vec<serde_json::Value> =
        adapter.sent_control_lines().iter().map(|line| serde_json::from_str(line).expect("json")).collect();
    let reset = lines
        .iter()
        .find(|line| line["request"]["subtype"] == "apply_flag_settings")
        .unwrap_or_else(|| panic!("a reset line: {lines:?}"));
    assert_eq!(reset["request"]["settings"], serde_json::json!({"effortLevel": null}));
    assert_eq!(adapter.hub.settings().effort.clone(), None, "Default from the next turn");
    assert!(adapter.hub.take_effort_relaunch().is_none(), "no relaunch owed");
    // A refused reset owes a flagless relaunch, bannered as Default.
    adapter.ingest_child_line(&error_line(&pending_id(&adapter), "nope"));
    let launch = adapter.hub.take_effort_relaunch().expect("a refusal owes a relaunch");
    assert!(!launch.argv.iter().any(|arg| arg == "--effort"), "{:?}", launch.argv);
    let cards = control_notices(&drain_events(&adapter));
    assert!(cards.iter().any(|card| card.1.contains("\"Default\"")), "{cards:?}");
    // From the launch flag: only a relaunch clears it.
    adapter.hub.settings().launch_effort = Some("high".into());
    adapter.hub.settings().effort = Some("high".into());
    assert!(adapter.resume_launch_for_effort("sess-9", None).is_some());
}

#[test]
fn resume_seeding_marks_stored_user_echoes() {
    // Offline: plant a stored transcript under a fake home and seed
    // from it. The text echo's uuid marks; the tool-result frame (no
    // bubble) and the torn line mark nothing. Unknown workspace marks
    // nothing — honest unavailable, never a guess.
    let _guard = crate::history::tests::lock_config_env();
    let _cleared = crate::history::tests::SavedConfigDir::clear();
    let home = std::env::temp_dir().join("cc-seed-test-home");
    let workspace = std::env::temp_dir().join("cc-seed-test-work");
    let _ = std::fs::remove_dir_all(&home);
    let _ = std::fs::remove_dir_all(&workspace);
    std::fs::create_dir_all(&workspace).expect("workspace");
    let resolved = crate::history::resolve_cwd(&workspace).expect("resolves");
    let slug = crate::history::slug_for_cwd(&resolved);
    let dir = home.join(".claude").join("projects").join(slug);
    std::fs::create_dir_all(&dir).expect("slug dir");
    std::fs::write(
        dir.join("sess-9.jsonl"),
        "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"text\",\"text\":\"Say R1\"}]},\"session_id\":\"sess-9\",\"parent_tool_use_id\":null,\"uuid\":\"u-echo-1\"}\n\
             {\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":[{\"tool_use_id\":\"toolu_1\",\"type\":\"tool_result\",\"content\":\"ok\"}]},\"session_id\":\"sess-9\",\"uuid\":\"u-result-1\"}\n\
             not json at all\n",
    )
    .expect("plant");
    let adapter = ClaudeCodeAdapter::new("claude-must-never-spawn")
        .with_home(home.clone())
        .with_workspace(workspace.clone());
    assert_eq!(adapter.seed_history_echoes("sess-9"), 1, "one echo marked");
    // The marked echo renders nothing; an unmarked one still bubbles.
    let echo = frame::decode_line(
        "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"text\",\"text\":\"Say R1\"}]},\"session_id\":\"sess-9\",\"parent_tool_use_id\":null,\"uuid\":\"u-echo-1\"}",
    )
    .expect("decodes");
    let fresh = frame::decode_line(
        "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"text\",\"text\":\"Say R2\"}]},\"session_id\":\"sess-9\",\"parent_tool_use_id\":null,\"uuid\":\"u-echo-2\"}",
    )
    .expect("decodes");
    {
        let mut fold = adapter.fold.lock().expect("fold mutex");
        assert!(fold.apply(&echo).is_empty(), "seeded history never re-bubbles");
        assert_eq!(fold.apply(&fresh).len(), 1, "the new turn still bubbles");
    }
    // Missing file and unknown workspace: zero, honestly.
    assert_eq!(adapter.seed_history_echoes("no-such-session"), 0);
    // No workspace (a fresh adapter after a restart — resume carries
    // no cwd): the exact `<id>.jsonl` filename still locates the
    // session's own file, never a neighbor's.
    let bare = ClaudeCodeAdapter::new("claude-must-never-spawn").with_home(home.clone());
    assert_eq!(bare.seed_history_echoes("sess-9"), 1, "no workspace, exact id still seeds");
    assert_eq!(bare.seed_history_echoes("no-such-session"), 0);
    // But two files claiming one id refuse: an ambiguous scan is not
    // an answer.
    let other_workspace = std::env::temp_dir().join("cc-seed-test-other-work");
    let _ = std::fs::remove_dir_all(&other_workspace);
    std::fs::create_dir_all(&other_workspace).expect("other workspace");
    let other_slug = crate::history::slug_for_cwd(
        &crate::history::resolve_cwd(&other_workspace).expect("other resolves"),
    );
    let other_dir = home.join(".claude").join("projects").join(other_slug);
    std::fs::create_dir_all(&other_dir).expect("other slug dir");
    std::fs::write(other_dir.join("sess-9.jsonl"), "{}\n").expect("plant twin");
    assert_eq!(bare.seed_history_echoes("sess-9"), 0, "twins refuse, never pick one");
    // The workspace-known adapter still reads its own file: the scan
    // never overrides an exact slug path.
    assert_eq!(adapter.seed_history_echoes("sess-9"), 1, "the slug path wins over twins");
    let _ = std::fs::remove_dir_all(&home);
    let _ = std::fs::remove_dir_all(&workspace);
    let _ = std::fs::remove_dir_all(&other_workspace);
}

/// A resume's stored history is found by the session's own slug, or by
/// its exact id under another folder's slug directory (a branch or a
/// landed session), and never guessed: an absent id, or two files
/// claiming one id, is unavailable.
#[test]
fn stored_history_finds_its_own_file_but_never_guesses() {
    let _guard = crate::history::tests::lock_config_env();
    let _cleared = crate::history::tests::SavedConfigDir::clear();
    // Plant basic.jsonl as the stored transcript for one session under a
    // fake home, at the resolved slug for a temp cwd — via the REAL slug
    // function, so this test fails if the slugging logic drifts from the
    // lookup path (a hand-rolled transform would pass with no slug logic
    // at all).
    let root = std::env::temp_dir().join("cc-unit-test-stored-history");
    let _ = std::fs::remove_dir_all(&root);
    let cwd = root.join("work");
    let home = root.join("home");
    std::fs::create_dir_all(&cwd).expect("cwd");
    let resolved = crate::history::resolve_cwd(&cwd).expect("resolves");
    let slug = crate::history::slug_for_cwd(&resolved);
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
        crate::history::stored_transcript_path(&cwd, "sess-stored", Some(&home)),
        Some(dir.join("sess-stored.jsonl"))
    );

    // A second session under another folder's slug directory, as a branch
    // or a landed session is: its own id finds it from here.
    let other_cwd = root.join("other-work");
    std::fs::create_dir_all(&other_cwd).expect("other cwd");
    let other_slug =
        crate::history::slug_for_cwd(&crate::history::resolve_cwd(&other_cwd).expect("other resolves"));
    assert_ne!(other_slug, slug, "slugs must differ for this test to mean anything");
    let other_dir = home.join(".claude").join("projects").join(&other_slug);
    std::fs::create_dir_all(&other_dir).expect("other slug dir");
    std::fs::write(other_dir.join("sess-moved.jsonl"), &fixture).expect("plant moved");

    let adapter = ClaudeCodeAdapter::new("claude-must-never-spawn").with_home(home.clone()).with_workspace(cwd);
    let (deltas, _) = adapter.stored_history("sess-stored").expect("the stored session reads");
    assert!(!deltas.is_empty(), "basic.jsonl folds to real deltas");

    // Unknown session: honest unavailable, never a neighboring file.
    let error = adapter.stored_history("sess-absent").expect_err("an absent session must not read");
    assert!(matches!(error, ProviderError::Unavailable { .. }));

    // A session the app keeps in another folder than its file began in
    // reads by its exact id.
    let (moved, _) = adapter.stored_history("sess-moved").expect("a moved session reads");
    assert!(!moved.is_empty(), "the moved file folds too");

    // Two files under that id, neither in its own folder: refused.
    let twin_dir = home.join(".claude").join("projects").join("-elsewhere");
    std::fs::create_dir_all(&twin_dir).expect("twin dir");
    std::fs::write(twin_dir.join("sess-moved.jsonl"), &fixture).expect("plant twin");
    let error = adapter.stored_history("sess-moved").expect_err("twins are never picked between");
    assert!(matches!(error, ProviderError::Unavailable { .. }));

    let _ = std::fs::remove_dir_all(&root);
}

/// B12fix: stored history goes through the same `isMeta` handling as
/// live: the loader replays the file through `frame::decode_line`, so
/// a replayed skill body is a chip, never a user bubble, and never
/// splits the turn — on reopen exactly as on arrival.
#[test]
fn stored_history_suppresses_ismeta_skill_bodies_like_live() {
    let _guard = crate::history::tests::lock_config_env();
    let _cleared = crate::history::tests::SavedConfigDir::clear();
    let home = std::env::temp_dir().join("cc-ismeta-test-home");
    let workspace = std::env::temp_dir().join("cc-ismeta-test-work");
    let _ = std::fs::remove_dir_all(&home);
    let _ = std::fs::remove_dir_all(&workspace);
    std::fs::create_dir_all(&workspace).expect("workspace");
    let resolved = crate::history::resolve_cwd(&workspace).expect("resolves");
    let slug = crate::history::slug_for_cwd(&resolved);
    let dir = home.join(".claude").join("projects").join(slug);
    std::fs::create_dir_all(&dir).expect("slug dir");
    std::fs::write(
        dir.join("sess-ismeta.jsonl"),
        "{\"type\":\"assistant\",\"message\":{\"id\":\"msg-1\",\"content\":[{\"type\":\"tool_use\",\"id\":\"toolu-skill\",\"name\":\"Skill\",\"input\":{\"skill\":\"plan\"}}]},\"uuid\":\"u-1\",\"session_id\":\"sess-ismeta\"}\n\
             {\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"text\",\"text\":\"# Skill: plan\\nDo the thing.\"}]},\"uuid\":\"u-2\",\"session_id\":\"sess-ismeta\",\"isMeta\":true}\n\
             {\"type\":\"assistant\",\"message\":{\"id\":\"msg-1\",\"content\":[{\"type\":\"text\",\"text\":\"On it.\"}]},\"uuid\":\"u-3\",\"session_id\":\"sess-ismeta\"}\n",
    )
    .expect("plant");
    let adapter = ClaudeCodeAdapter::new("claude-must-never-spawn")
        .with_home(home.clone())
        .with_workspace(workspace.clone());
    let (deltas, _) = adapter.stored_history("sess-ismeta").expect("stored history reads");
    let bubbles: Vec<&str> = deltas
        .iter()
        .filter_map(|delta| match delta {
            aui_protocol::Delta::TurnStarted { turn: aui_protocol::Turn::User { text, .. }, .. } => {
                Some(text.as_str())
            }
            _ => None,
        })
        .collect();
    assert!(bubbles.is_empty(), "no user bubble for the stored skill body: {bubbles:?}");
    let assistant_starts = deltas
        .iter()
        .filter(|delta| {
            matches!(delta, aui_protocol::Delta::TurnStarted { turn: aui_protocol::Turn::Assistant { .. }, .. })
        })
        .count();
    assert_eq!(assistant_starts, 1, "one assistant turn, never split: {deltas:?}");
    let _ = std::fs::remove_dir_all(&home);
    let _ = std::fs::remove_dir_all(&workspace);
}

#[test]
fn the_pinned_config_dir_wins_over_home_and_env() {
    use std::path::PathBuf;
    let _guard = crate::history::tests::lock_config_env();
    let pinned = PathBuf::from("/tmp/baaz-state/claude-home");
    let adapter = ClaudeCodeAdapter::new("claude-must-never-spawn")
        .with_home(PathBuf::from("/tmp/owner-home"))
        .with_config_dir(pinned.clone());
    // The pin wins even with the env var set.
    let _saved =
        crate::history::tests::SavedConfigDir::set(&PathBuf::from("/tmp/env-config"));
    assert_eq!(adapter.resolved_config_dir(), pinned, "the pin wins over the env");
    // Without the pin, the env var wins over the test home.
    let unpinned =
        ClaudeCodeAdapter::new("claude-must-never-spawn").with_home(PathBuf::from("/tmp/owner-home"));
    assert_eq!(
        unpinned.resolved_config_dir(),
        PathBuf::from("/tmp/env-config"),
        "the env wins over the home"
    );
}

#[test]
fn an_owner_import_withholds_the_home_override_for_that_session_only() {
    use std::path::PathBuf;
    let id = format!(
        "sess-env-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or(0)
    );
    let adapter = ClaudeCodeAdapter::new("claude-must-never-spawn")
        .with_config_dir(PathBuf::from("/tmp/baaz-state/claude-home"));
    // No pin: the Baaz home override rides.
    let env = adapter.home_env_for("some-other-session").expect("Baaz-homed env");
    assert!(
        env.iter().any(|(name, value)| name == "CLAUDE_CONFIG_DIR"
            && value == "/tmp/baaz-state/claude-home"),
        "the child writes to the Baaz home: {env:?}"
    );
    // Pinned: no override at all — the child keeps the owner's real
    // home, and history reads it too.
    crate::home::set_import_home(&id, Some(std::path::Path::new(&std::env::var_os("HOME").unwrap())));
    assert!(
        adapter.home_env_for(&id).is_none(),
        "an imported child carries no CLAUDE_CONFIG_DIR"
    );
    assert!(
        adapter.home_env_for("some-other-session").is_some(),
        "the pin never leaks across sessions"
    );
    // Pinned at another owner home (an imported session from a fixture,
    // docs/72): the child and the history read that home's `.claude`.
    let fixture = PathBuf::from("/tmp/baaz-import-fixture-owner");
    crate::home::set_import_home(&id, Some(&fixture));
    let env = adapter.home_env_for(&id).expect("a fixture home is named");
    assert!(
        env.iter().any(|(name, value)| name == "CLAUDE_CONFIG_DIR"
            && value == "/tmp/baaz-import-fixture-owner/.claude"),
        "the child resumes from the fixture's config dir: {env:?}"
    );
    assert_eq!(adapter.config_dir_for(&id), fixture.join(".claude"), "history reads it too");
    crate::home::set_import_home(&id, None);
    assert!(adapter.home_env_for(&id).is_some(), "a cleared pin resumes Baaz-homed");
}

/// Branch through a turn on a
/// running session. The source's adapter holds its own child, so it
/// only checks the cut and acks the branch id (forking in place was
/// refused live as "already holds a session child"); the branch's own
/// adapter, opened with `ResumeSession` on that id, spawns the fork with
/// `--resume-session-at` at the turn's last row and shows the history
/// through it. A turn the transcript does not hold is refused, never
/// forked whole. Against a stand-in `claude` that records its argv.
#[test]
fn a_branch_through_a_turn_cuts_the_fork_at_that_turns_last_row() {
    let config = std::env::temp_dir().join(format!("baaz-claude-fork-cut-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&config);
    let slug_dir = config.join("projects").join("-fixture-proj");
    std::fs::create_dir_all(&slug_dir).expect("slug dir");
    let source = "139c8757-db8e-4243-a440-de494311ee11";
    std::fs::write(slug_dir.join(format!("{source}.jsonl")), include_str!("../../../fixtures/claude-code/fork-source.ndjson")).expect("transcript");
    let (dir, _) = seed_executable("fork-cut", "unused", "");
    let seen = dir.join("argv");
    let script = dir.join("fake-claude");
    std::fs::write(&script, format!("#!/bin/sh\nprintf '%s\\n' \"$@\" > '{0}.tmp'; mv '{0}.tmp' '{0}'\nexec cat >/dev/null\n", seen.display())).expect("fake");
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }
    let fork = |adapter: &ClaudeCodeAdapter, branch: &str, turn: &str| {
        adapter.dispatch(Command::ForkSession {
            request_id: branch.into(),
            session_id: source.into(),
            through_turn: Some(turn.into()),
            metadata_only: false,
            mode: None,
            workspace: None,
        })
    };
    // The source's adapter: no spawn, the branch id acked.
    let source_adapter = ClaudeCodeAdapter::new("claude-must-never-spawn").with_config_dir(config.clone());
    let ack = fork(&source_adapter, "branch-1", "msg_011ChQyGv7gFNYb56LXj8TTf");
    let (id, prepared) = ack.unwrap().into_fork().expect("prepared branch");
    assert_eq!(id, "branch-1");

    // The branch's own adapter starts the fork, cut at the turn.
    let branch_adapter = ClaudeCodeAdapter::new(&script.to_string_lossy()).with_config_dir(config.clone());
    let events = branch_adapter.events();
    let ack = branch_adapter.dispatch(Command::ResumeSession {
        fork: prepared,
        request_id: "r".into(),
        session_id: "branch-1".into(),
        cursor: None,
        metadata_only: false,
        mode: None,
        env: Vec::new(),
        workspace: None,
    });
    assert!(matches!(ack, Ok(Ack::Session { .. })), "the branch started: {ack:?}");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !seen.is_file() {
        assert!(std::time::Instant::now() < deadline, "the stand-in never started");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let shown: String = events.try_iter().filter_map(|event| match event {
        provider::ProviderEvent::Deltas { deltas, .. } => Some(format!("{deltas:?}")),
        _ => None,
    }).collect();
    drop(branch_adapter);
    let argv: Vec<String> = std::fs::read_to_string(&seen).expect("argv").lines().map(str::to_owned).collect();
    let after = |flag: &str| argv.iter().position(|arg| arg == flag).map(|at| argv[at + 1].clone());
    assert_eq!(after("--resume").as_deref(), Some(source));
    assert_eq!(after("--resume-session-at").as_deref(), Some("68477577-b2e6-478d-8bf3-d287ec563f2d"));
    assert_eq!(after("--session-id").as_deref(), Some("branch-1"));
    assert!(argv.iter().any(|arg| arg == "--fork-session"));
    assert!(shown.contains("ALPHA") && !shown.contains("BETA"), "the branch shows the history through the cut only");

    let error = fork(&source_adapter, "branch-2", "msg_not_in_it").expect_err("an unknown turn is refused");
    assert!(format!("{error:?}").contains("nothing to branch from"), "{error:?}");
    let _ = std::fs::remove_dir_all(&config);
}

/// A stand-in `claude` that records where and under which config dir
/// it was started, then idles on stdin until hung up. Never a real CLI.
fn recording_claude(tag: &str) -> (PathBuf, PathBuf) {
    let (dir, _) = seed_executable(tag, "unused", "");
    let out = dir.join("seen");
    std::fs::create_dir_all(&out).expect("record dir");
    let body = format!(
        "#!/bin/sh\npwd -P > '{out}/cwd.tmp'; mv '{out}/cwd.tmp' '{out}/cwd'\n\
             printf '%s' \"$CLAUDE_CONFIG_DIR\" > '{out}/config.tmp'; mv '{out}/config.tmp' '{out}/config'\n\
             exec cat >/dev/null\n",
        out = out.display()
    );
    let script = dir.join("fake-claude");
    std::fs::write(&script, body).expect("fake writes");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }
    (script, out)
}

/// What [`recording_claude`] saw: its cwd and its `CLAUDE_CONFIG_DIR`.
fn seen_by(out: &std::path::Path) -> (String, String) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !(out.join("cwd").is_file() && out.join("config").is_file()) {
        assert!(std::time::Instant::now() < deadline, "the stand-in never started");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let read = |name: &str| std::fs::read_to_string(out.join(name)).expect("recorded").trim().to_owned();
    (read("cwd"), read("config"))
}

/// `OpenSession.env` reaches the session's child — a
/// worktree session's port block is what the agent's own commands
/// see. Against a stand-in `claude` that prints its environment.
#[test]
fn an_open_starts_the_child_with_the_sessions_env() {
    let root = scratch_dir("open-env");
    let (dir, _) = seed_executable("open-env", "unused", "");
    let out = dir.join("env.txt");
    let script = dir.join("fake-claude");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\nprintf '%s|%s|%s|%s' \"$BAAZ_WORKTREE_PATH\" \"$BAAZ_PROJECT_ROOT\" \"$BAAZ_PORT\" \"$BAAZ_PORT_COUNT\" > '{out}.tmp'; mv '{out}.tmp' '{out}'\nexec cat >/dev/null\n",
            out = out.display()
        ),
    )
    .expect("fake writes");
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }
    let adapter = ClaudeCodeAdapter::new(&script.to_string_lossy()).with_config_dir(root.join("home"));
    let env = vec![
        ("BAAZ_WORKTREE_PATH".to_owned(), "/w/s-1".to_owned()),
        ("BAAZ_PROJECT_ROOT".to_owned(), "/p".to_owned()),
        ("BAAZ_PORT".to_owned(), "41010".to_owned()),
        ("BAAZ_PORT_COUNT".to_owned(), "10".to_owned()),
    ];
    let ack = adapter.dispatch(Command::OpenSession {
        request_id: format!("env-{}", std::process::id()),
        workspace: Some(root.to_string_lossy().into_owned()),
        model: None,
        model_provider: None,
        mode: None,
        env,
    });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !out.is_file() {
        assert!(std::time::Instant::now() < deadline, "the stand-in never started");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    drop(adapter);
    assert!(matches!(ack, Ok(Ack::Session { .. })), "opened: {ack:?}");
    assert_eq!(std::fs::read_to_string(&out).expect("recorded"), "/w/s-1|/p|41010|10");
}

/// a spawned child carries the shared project memory on
/// its one `--settings` layer — the owner's `~/.claude/projects/<slug
/// of the main repo>/memory` (here a stand-in owner home), merged with
/// the Read-only layer when the session is Read-only. Against a
/// stand-in `claude` that records its argv. Never a real CLI.
#[test]
fn a_spawned_child_carries_the_shared_memory_folder() {
    let root = scratch_dir("memory-argv");
    let owner = root.join("owner");
    let repo = root.join("repo");
    std::fs::create_dir_all(repo.join(".git")).expect("repo");
    std::fs::create_dir_all(repo.join("src")).expect("subfolder");
    let (dir, _) = seed_executable("memory-argv", "unused", "");
    let out = dir.join("argv.txt");
    let script = dir.join("fake-claude");
    std::fs::write(
        &script,
        format!("#!/bin/sh\nfor a in \"$@\"; do printf '%s\\n' \"$a\"; done > '{out}.tmp'; mv '{out}.tmp' '{out}'\nexec cat >/dev/null\n", out = out.display()),
    )
    .expect("fake writes");
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }
    for mode in [None, Some(PermissionMode::DenyUnmatched)] {
        let _ = std::fs::remove_file(&out);
        let adapter = ClaudeCodeAdapter::new(&script.to_string_lossy()).with_home(owner.clone()).with_config_dir(root.join("home"));
        let ack = adapter.dispatch(Command::OpenSession {
            request_id: format!("mem-{}-{}", std::process::id(), mode.is_some()),
            workspace: Some(repo.join("src").to_string_lossy().into_owned()),
            model: None,
            model_provider: None,
            mode,
            env: Vec::new(),
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !out.is_file() {
            assert!(std::time::Instant::now() < deadline, "the stand-in never started");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        drop(adapter);
        assert!(matches!(ack, Ok(Ack::Session { .. })), "opened: {ack:?}");
        let argv: Vec<String> = std::fs::read_to_string(&out).expect("recorded").lines().map(str::to_owned).collect();
        assert_eq!(argv.iter().filter(|arg| *arg == "--settings").count(), 1, "one layer: {argv:?}");
        let at = argv.iter().position(|arg| arg == "--settings").expect("--settings");
        let settings: serde_json::Value = serde_json::from_str(&argv[at + 1]).expect("settings parse");
        let expected = crate::home::memory_dir(&repo, &owner.join(".claude"), provider::child_env::state_dir_override().as_deref());
        assert_eq!(settings["autoMemoryDirectory"], serde_json::json!(expected.to_string_lossy()), "{settings}");
        assert!(!expected.to_string_lossy().contains("-src"), "the main repo's slug, not the subfolder's: {}", expected.display());
        assert_eq!(settings.get("disableSkillShellExecution").is_some(), mode.is_some(), "Read-only rides the same layer: {settings}");
        // the output hook is this binary, on Bash, in the
        // same one layer.
        let hook = &settings["hooks"]["PostToolUse"][0];
        // docs/90 6.5: and on Write and Edit, told the memory folder.
        assert_eq!(hook["matcher"], "Bash|Write|Edit|MultiEdit", "{settings}");
        let command = hook["hooks"][0]["command"].as_str().expect("hook command");
        assert!(command.ends_with(&format!(" --tool-output-hook --memory-dir '{}'", expected.to_string_lossy())), "{command}");
        assert!(command.contains(&*std::env::current_exe().unwrap().to_string_lossy()), "the running binary: {command}");
    }
}

/// every spawn of a session carries Baaz's note on one
/// `--append-system-prompt` (never `--system-prompt`), and it is the
/// note the session was opened with: the stored bytes win over this
/// build's wording, so a relaunch keeps the prompt prefix.
#[test]
fn every_spawn_appends_the_sessions_stored_note() {
    let root = scratch_dir("note-argv");
    let adapter = ClaudeCodeAdapter::new("claude-must-never-spawn").with_config_dir(root.join("home"));
    let launch = || argv::argv_for_resume("sess-note", None, None, None);
    let flag = |launch: &SessionLaunch| {
        assert_eq!(launch.argv.iter().filter(|arg| *arg == "--append-system-prompt").count(), 1, "{:?}", launch.argv);
        assert!(!launch.argv.iter().any(|arg| arg == "--system-prompt"), "never replaces the vendor's prompt");
        let at = launch.argv.iter().position(|arg| arg == "--append-system-prompt").expect("flag");
        launch.argv[at + 1].clone()
    };
    let first = flag(&adapter.with_session_settings(launch()));
    assert_eq!(first, provider::note::compose(provider::note::NoteTools { bridge: false }));
    assert_eq!(flag(&adapter.with_session_settings(launch())), first, "byte-identical on the next spawn");
    let stored = provider::note::stored_path(&root, "sess-note").expect("a path");
    std::fs::write(&stored, "the wording it opened with").expect("write");
    assert_eq!(flag(&adapter.with_session_settings(launch())), "the wording it opened with");
    // A launch that already carried one keeps exactly one.
    let twice = adapter.with_session_settings(adapter.with_session_settings(launch()));
    flag(&twice);
}

/// AGENTS.md reaches Claude exactly once, without a file
/// written in the repo — from 2.1.277 through the CLI's own plugin
/// setting (unit-tested only: not verifiable on 2.1.276), below it as a
/// section of the note when the repo has AGENTS.md and no CLAUDE.md.
#[test]
fn agents_md_reaches_claude_exactly_once() {
    let root = scratch_dir("agents-md");
    let repo = root.join("repo");
    std::fs::create_dir_all(repo.join(".git")).expect("repo");
    std::fs::write(repo.join("AGENTS.md"), "Run `make check` before you finish.\n").expect("agents");
    let listing = |dir: &std::path::Path| {
        let mut names: Vec<String> = std::fs::read_dir(dir).expect("reads").flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        names
    };
    let before = listing(&repo);
    let launch = |id: &str| SessionLaunch { cwd: Some(repo.to_string_lossy().into_owned()), ..argv::argv_for_resume(id, None, None, None) };
    let note_of = |launch: &SessionLaunch| {
        let at = launch.argv.iter().position(|arg| arg == "--append-system-prompt").expect("note");
        launch.argv[at + 1].clone()
    };
    // Below 2.1.277: in the note, once.
    let old = ClaudeCodeAdapter::new("claude-must-never-spawn").with_home(root.join("owner")).with_config_dir(root.join("home"));
    *old.version.lock().expect("version mutex") = Some("2.1.276".into());
    let spawned = old.with_session_settings(launch("agents-old"));
    assert_eq!(note_of(&spawned).matches("make check").count(), 1, "{}", note_of(&spawned));
    assert!(argv::settings_on(&spawned).and_then(|s| s.get("pluginConfigs").cloned()).is_none());
    // From 2.1.277: the setting, once, and the note leaves it out.
    let new = ClaudeCodeAdapter::new("claude-must-never-spawn").with_home(root.join("owner")).with_config_dir(root.join("home"));
    *new.version.lock().expect("version mutex") = Some("2.1.277".into());
    let spawned = new.with_session_settings(launch("agents-new"));
    assert!(!note_of(&spawned).contains("make check"));
    assert_eq!(spawned.argv.iter().filter(|arg| arg.contains("cc-plugin-agents-md@builtin")).count(), 1);
    // A repo with CLAUDE.md as well: the CLI reads that itself.
    std::fs::write(repo.join("CLAUDE.md"), "notes\n").expect("claude md");
    let spawned = old.with_session_settings(launch("agents-both"));
    assert!(!note_of(&spawned).contains("make check"));
    std::fs::remove_file(repo.join("CLAUDE.md")).expect("rm");
    assert_eq!(listing(&repo), before, "nothing is written in the repo");
}

/// every spawn carries the token settings — Bash output
/// cut inline at 12,000 characters, NotebookEdit left out — and only an
/// account that bills by API key asks for the one-hour prompt cache.
#[test]
fn every_spawn_carries_the_token_settings() {
    let root = scratch_dir("token-settings");
    let adapter = ClaudeCodeAdapter::new("claude-must-never-spawn").with_config_dir(root.join("home"));
    let launch = || argv::argv_for_resume("sess-tokens", None, None, None);
    let spawned = adapter.with_session_settings(launch());
    let settings = argv::settings_on(&spawned).expect("a settings layer");
    assert_eq!(settings["bashOutputMaxChars"], serde_json::json!(12_000));
    let at = spawned.argv.iter().position(|arg| arg == "--disallowedTools").expect("--disallowedTools");
    assert_eq!(spawned.argv[at + 1], "NotebookEdit");
    assert_eq!(spawned.argv.iter().filter(|arg| *arg == "--disallowedTools").count(), 1);
    assert!(!spawned.env.iter().any(|(key, _)| key == argv::PROMPT_CACHE_TTL_ENV), "a subscription has it already");
    adapter.set_bills_by_key(true);
    let spawned = adapter.with_session_settings(adapter.with_session_settings(launch()));
    assert_eq!(
        spawned.env.iter().filter(|(key, value)| key == argv::PROMPT_CACHE_TTL_ENV && value == "1h").count(),
        1,
        "{:?}",
        spawned.env
    );
    assert_eq!(spawned.argv.iter().filter(|arg| *arg == "--disallowedTools").count(), 1, "once, however often built");
}

/// docs/90 6.2: every spawn refuses Claude's own cross-session inbox, so
/// a peer reaches a Baaz Claude session only through Baaz's drawn route;
/// Read-only's layer keeps the key beside its deny rules.
#[test]
fn every_spawn_refuses_claudes_own_cross_session_inbox() {
    let root = scratch_dir("inbound-refuse");
    let adapter = ClaudeCodeAdapter::new("claude-must-never-spawn").with_config_dir(root.join("home"));
    let launch = || argv::argv_for_resume("sess-inbound", None, None, None);
    for spawned in [
        adapter.with_session_settings(launch()),
        adapter.with_session_settings(argv::with_permission_mode(launch(), Some(PermissionMode::DenyUnmatched))),
    ] {
        let settings = argv::settings_on(&spawned).expect("a settings layer");
        assert_eq!(settings["crossSessionInbound"], "refuse", "{settings}");
    }
}

/// docs/90 4.9: every spawn's settings layer carries the SessionStart
/// hook that writes this child's PATH (the order every provider gets)
/// in front of `$PATH`, once however often built, beside the owner-config
/// guard's hooks; the hook's shell line writes exactly that export.
#[test]
fn every_spawn_puts_the_login_path_order_back_after_the_owners_hooks() {
    let root = scratch_dir("path-order");
    let adapter = ClaudeCodeAdapter::new("/opt/claude/bin/claude").with_config_dir(root.join("home"));
    let launch = || argv::argv_for_resume("sess-path", None, None, None);
    let spawned = adapter.with_session_settings(adapter.with_session_settings(launch()));
    let settings = argv::settings_on(&spawned).expect("a settings layer");
    let starts = settings["hooks"]["SessionStart"].as_array().expect("SessionStart hooks");
    assert_eq!(starts.len(), 1, "{settings}");
    assert!(settings["hooks"]["PreToolUse"].is_array(), "the guard's hooks stay: {settings}");
    let command = starts[0]["hooks"][0]["command"].as_str().expect("command").to_owned();
    let path = provider::env_path::child_path_for(std::path::Path::new("/opt/claude/bin/claude"));
    let env_file = root.join("env.sh");
    let status = std::process::Command::new("/bin/sh")
        .args(["-c", &command])
        .env("CLAUDE_ENV_FILE", &env_file)
        .status()
        .expect("sh");
    assert!(status.success());
    let written = std::fs::read_to_string(&env_file).expect("env file");
    let sourced = std::process::Command::new("/bin/sh")
        .args(["-c", &format!(". '{}'; printf '%s' \"$PATH\"", env_file.display())])
        .env("PATH", "/owner/hook/bin:/usr/bin:/bin")
        .output()
        .expect("sh");
    let after = String::from_utf8_lossy(&sourced.stdout).into_owned();
    assert_eq!(after, format!("{}:/owner/hook/bin:/usr/bin:/bin", path.to_string_lossy()), "{written}");
}

/// A-009: with the bridge, the child starts with Baaz's `open` first on
/// its `PATH` and as `BROWSER`, the shim's variables (the open ticket, never
/// the bridge token) beside it, and the SessionStart line keeps the shim in
/// front of the login order in the Bash tool's shell. Without it, neither.
#[test]
fn a_spawn_with_the_bridge_opens_pages_in_baaz() {
    let root = scratch_dir("open-shim");
    let adapter = ClaudeCodeAdapter::new("/opt/claude/bin/claude").with_config_dir(root.join("home"));
    let launch = || argv::argv_for_resume("sess-open", None, None, None);
    let bare = adapter.with_session_settings(launch());
    assert!(!bare.env.iter().any(|(name, _)| name == provider::open_shim::SESSION_ENV), "no relay, no shim");
    adapter.set_terminal_relay(TerminalRelay { bridge: "/b/mcp-bridge".into(), socket: "/s.sock".into(), config_dir: root.join("mcp") });
    let spawned = adapter.with_session_settings(adapter.with_session_settings(launch()));
    let get = |key: &str| spawned.env.iter().filter(|(name, _)| name == key).map(|(_, value)| value.clone()).collect::<Vec<_>>();
    let bin = root.join("bin");
    assert_eq!(get("BROWSER"), [bin.join("open").display().to_string()], "once, however often built");
    assert_eq!(get(provider::open_shim::SESSION_ENV), ["sess-open"]);
    assert_eq!(get(provider::open_shim::TICKET_ENV), [provider::bridge_token::open_ticket_for("sess-open")]);
    assert_eq!(get(provider::open_shim::SOCKET_ENV), ["/s.sock"]);
    assert_eq!(get(provider::open_shim::BRIDGE_ENV), ["/b/mcp-bridge"]);
    assert!(get("PATH").first().is_some_and(|path| path.starts_with(&format!("{}:", bin.display()))), "{:?}", get("PATH"));
    assert!(bin.join("open").is_file(), "the script is written");
    let settings = argv::settings_on(&spawned).expect("a settings layer");
    let command = settings["hooks"]["SessionStart"][0]["hooks"][0]["command"].as_str().expect("command");
    assert!(command.contains(&format!("export PATH='\\''{}:", bin.display())), "{command}");
}

#[test]
fn spawn_keeps_credentials_out_of_a_child_with_no_hooks() {
    use provider::added_mcp::{server, AddedMcp, StoredTransport};
    let root = scratch_dir("no-hooks");
    let adapter = ClaudeCodeAdapter::new("/bin/sh").with_config_dir(root.join("home"));
    adapter.set_added_mcp(AddedMcp { servers: vec![
        server(0, "stdio", StoredTransport::Stdio { command: "echo", args: &[] }, vec![("KEY".into(), "stdio-fixture".into())]),
        server(1, "web", StoredTransport::Http { url: "https://example.test" }, vec![("Authorization".into(), "header-fixture".into())]),
    ] });
    let mut launch = argv::argv_for_resume("offline", None, None, None);
    launch.cwd = Some(root.to_string_lossy().into_owned());
    launch.argv = vec!["-c".into(), r#"
            /usr/bin/env > observed-env
            while [ "$#" -gt 1 ]; do
                if [ "$1" = --mcp-config ]; then cat "$2" > observed-config; fi
                shift
            done
        "#.into(), "stand-in".into()];
    launch.env.push((provider::bridge_token::ENV.into(), "bridge-fixture".into()));
    let child = adapter.spawn_child(&launch).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !child.has_exited() {
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let env = std::fs::read_to_string(root.join("observed-env")).unwrap();
    assert!(!env.lines().any(|line| line.starts_with("BAAZ_MCP_") || line.starts_with("BAAZ_BRIDGE_TOKEN=")));
    let config: serde_json::Value = serde_json::from_slice(&std::fs::read(root.join("observed-config")).unwrap()).unwrap();
    assert_eq!(config["mcpServers"]["stdio"]["env"]["KEY"], "stdio-fixture");
    assert_eq!(config["mcpServers"]["web"]["headers"]["Authorization"], "header-fixture");
}

#[test]
fn shell_tools_exclude_mcp_credentials() {
    use provider::added_mcp::{server, AddedMcp, StoredTransport};
    let root = scratch_dir("shell-mcp");
    let adapter = ClaudeCodeAdapter::new("claude-must-never-spawn").with_config_dir(root.join("home"));
    adapter.set_added_mcp(AddedMcp { servers: vec![
        server(3, "echo", StoredTransport::Stdio { command: "echo", args: &[] }, vec![("A".into(), "one".into()), ("B".into(), "two".into())]),
        server(5, "web", StoredTransport::Http { url: "https://example.test" }, vec![("Authorization".into(), "three".into())]),
    ] });
    let launch = adapter.with_session_settings(argv::argv_for_resume("shell-env", None, None, None));
    let settings = argv::settings_on(&launch).unwrap();
    let env_file = root.join("env.sh");
    for start in settings["hooks"]["SessionStart"].as_array().unwrap() {
        for hook in start["hooks"].as_array().unwrap() {
            assert!(std::process::Command::new("/bin/sh").args(["-c", hook["command"].as_str().unwrap()])
                .env("CLAUDE_ENV_FILE", &env_file).status().unwrap().success());
        }
    }
    let out = std::process::Command::new("/bin/bash")
        .args(["-c", r#". "$1" && /usr/bin/env"#, "bash"]).arg(env_file)
        .env_clear().envs(launch.env).envs(launch.added_mcp.unwrap().1.child_env())
        .env(provider::bridge_token::ENV, "bridge")
        .env("KEEP_ME", "yes").output().unwrap();
    assert!(out.status.success());
    let env = String::from_utf8(out.stdout).unwrap();
    assert!(env.lines().any(|line| line == "KEEP_ME=yes"));
    for name in ["BAAZ_MCP_3_E0", "BAAZ_MCP_3_E1", "BAAZ_MCP_5_H0", provider::bridge_token::ENV] {
        assert!(!env.lines().any(|line| line.split_once('=').is_some_and(|(key, _)| key == name)), "{name} reached Bash");
    }
}

/// docs/90 4.1: every Baaz-homed spawn names the owner's plugin folder
/// as the CLI's read-only plugin seed, once however often built; none
/// without an owner plugin folder.
#[test]
fn every_spawn_seeds_the_owners_plugins_read_only() {
    let root = scratch_dir("plugin-seed");
    let owner = root.join("owner");
    std::fs::create_dir_all(owner.join(".claude").join("plugins")).expect("owner plugins");
    let adapter = ClaudeCodeAdapter::new("claude-must-never-spawn").with_home(owner.clone()).with_config_dir(root.join("home"));
    let launch = || argv::argv_for_resume("sess-seed", None, None, None);
    let spawned = adapter.with_session_settings(adapter.with_session_settings(launch()));
    let seeds: Vec<&(String, String)> = spawned.env.iter().filter(|(key, _)| key == crate::home::PLUGIN_SEED_ENV).collect();
    assert_eq!(seeds.len(), 1, "{:?}", spawned.env);
    assert_eq!(seeds[0].1, owner.join(".claude").join("plugins").to_string_lossy());
    let bare = ClaudeCodeAdapter::new("claude-must-never-spawn").with_home(root.join("no-owner")).with_config_dir(root.join("home"));
    assert!(!bare.with_session_settings(launch()).env.iter().any(|(key, _)| key == crate::home::PLUGIN_SEED_ENV));
}

/// docs/90 1.0: every spawn refuses CLI plugin and MCP installs — a deny
/// rule per command and the reason-giving `PreToolUse` hook — beside the
/// Read-only denies and Baaz's `PostToolUse` hook, none dropping another,
/// and building twice adds nothing.
#[test]
fn every_spawn_refuses_cli_plugin_and_mcp_installs() {
    let root = scratch_dir("owner-config-guard");
    let adapter = ClaudeCodeAdapter::new("claude-must-never-spawn").with_config_dir(root.join("home"));
    let read_only = || argv::with_permission_mode(argv::argv_for_resume("sess-guard", None, None, None), Some(PermissionMode::DenyUnmatched));
    for spawned in [adapter.with_session_settings(read_only()), adapter.with_session_settings(adapter.with_session_settings(read_only()))] {
        let settings = argv::settings_on(&spawned).expect("a settings layer");
        let deny: Vec<&str> = settings["permissions"]["deny"].as_array().expect("deny").iter().filter_map(|rule| rule.as_str()).collect();
        for rule in ["Bash(claude plugin*)", "Bash(*/claude plugin*)", "Bash(claude mcp add*)", "Bash(*/claude mcp add*)", "Bash(codex plugin*)", "Bash(*/codex plugin*)", "Bash(codex mcp add*)", "Bash(*/codex mcp add*)"] {
            assert_eq!(deny.iter().filter(|held| **held == rule).count(), 1, "{rule} once in {deny:?}");
        }
        assert!(deny.contains(&"Bash"), "the Read-only denies still stand: {deny:?}");
        // docs/90 2.3: the standing Baaz-tool allows ride beside them,
        // once each; an act tool's allow never rides here.
        let allow: Vec<&str> = settings["permissions"]["allow"].as_array().expect("allow").iter().filter_map(|rule| rule.as_str()).collect();
        for rule in argv::standing_bridge_allows() {
            assert_eq!(allow.iter().filter(|held| **held == rule).count(), 1, "{rule} once in {allow:?}");
        }
        assert!(!allow.contains(&"mcp__baaz__terminal_run"), "{allow:?}");
        // One handler for every command, no filter (docs/90 12.2).
        let pre = settings["hooks"]["PreToolUse"].as_array().expect("pre hooks");
        assert_eq!(pre.len(), 1, "one matcher, not doubled");
        assert_eq!(pre[0]["matcher"], "Bash|Monitor");
        let handlers = pre[0]["hooks"].as_array().expect("handlers");
        assert_eq!(handlers.len(), 1, "{handlers:?}");
        assert!(handlers[0]["command"].as_str().expect("command").ends_with("' --before-command-hook") && handlers[0]["if"].is_null(), "{handlers:?}");
        assert!(settings["hooks"]["PostToolUse"].is_array(), "Baaz's output hook still rides");
    }
}

/// `ResumeSession.env` reaches the resumed child too — a
/// worktree session reopened after a restart keeps its port block.
#[test]
fn a_resume_starts_the_child_with_the_sessions_env() {
    let root = scratch_dir("resume-env");
    let (baaz, work) = (root.join("baaz-home"), root.join("work"));
    std::fs::create_dir_all(&work).expect("workspace");
    let id = format!("env-{}", std::process::id());
    let slug = baaz.join("projects").join(history::slug_for_cwd(&work));
    std::fs::create_dir_all(&slug).expect("slug dir");
    std::fs::write(
        slug.join(format!("{id}.jsonl")),
        format!(
            "{{\"type\":\"user\",\"cwd\":\"{}\",\"sessionId\":\"{id}\",\"message\":{{\"role\":\"user\",\"content\":\"hi\"}}}}\n",
            work.display()
        ),
    )
    .expect("transcript");
    let (dir, _) = seed_executable("resume-env", "unused", "");
    let out = dir.join("env.txt");
    let script = dir.join("fake-claude");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\nprintf '%s|%s' \"$BAAZ_WORKTREE_PATH\" \"$BAAZ_PORT\" > '{out}.tmp'; mv '{out}.tmp' '{out}'\nexec cat >/dev/null\n",
            out = out.display()
        ),
    )
    .expect("fake writes");
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }
    let adapter = ClaudeCodeAdapter::new(&script.to_string_lossy()).with_config_dir(baaz);
    let ack = adapter.dispatch(Command::ResumeSession {
        fork: None,
        request_id: "r-env".into(),
        session_id: id,
        cursor: None,
        metadata_only: false,
        mode: None,
        workspace: Some(work.to_string_lossy().into_owned()),
        env: vec![("BAAZ_WORKTREE_PATH".to_owned(), "/w/s-2".to_owned()), ("BAAZ_PORT".to_owned(), "41020".to_owned())],
    });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !out.is_file() {
        assert!(std::time::Instant::now() < deadline, "the stand-in never started");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    drop(adapter);
    assert!(matches!(ack, Ok(Ack::Session { .. })), "resumed: {ack:?}");
    assert_eq!(std::fs::read_to_string(&out).expect("recorded"), "/w/s-2|41020");
}

/// THE 2026-10-30 IMPORT REOPEN. An imported session (docs/72) is
/// pinned on its owner home; its resume must start the child IN the
/// session's own folder (the cwd its transcript records — the record's
/// workspace) with `CLAUDE_CONFIG_DIR` = that home's `.claude`. The
/// spawn took the Baaz home for every override and no cwd at all, so
/// the child looked in the wrong config dir and died "No conversation
/// found". A Baaz-started session keeps the Baaz home and gains its
/// folder; a session whose folder is gone still resumes.
#[test]
fn an_imported_resume_spawns_in_its_folder_under_the_owner_home() {
    let root = scratch_dir("import-resume");
    let (owner, baaz, work) = (root.join("owner"), root.join("baaz-home"), root.join("cockpit"));
    std::fs::create_dir_all(&work).expect("workspace");
    std::fs::create_dir_all(&baaz).expect("baaz home");
    let id = format!("imp-{}", std::process::id());
    let transcript = |config: &std::path::Path, session: &str, cwd: &std::path::Path| {
        let slug = config.join("projects").join(history::slug_for_cwd(cwd));
        std::fs::create_dir_all(&slug).expect("slug dir");
        let head = format!(
            "{{\"type\":\"queue-operation\"}}\n{{\"type\":\"user\",\"cwd\":\"{}\",\"sessionId\":\"{session}\",\"message\":{{\"role\":\"user\",\"content\":\"hi\"}}}}\n",
            cwd.display()
        );
        std::fs::write(slug.join(format!("{session}.jsonl")), head).expect("transcript");
    };
    let resume = |adapter: &ClaudeCodeAdapter, session: &str| {
        adapter.dispatch(Command::ResumeSession {
            fork: None,
            request_id: "r-resume".into(),
            session_id: session.into(),
            cursor: None,
            metadata_only: false,
            mode: None,
            workspace: None,
            env: Vec::new(),
        })
    };

    // Imported: the transcript lives only under the owner home.
    transcript(&owner.join(".claude"), &id, &work);
    let (script, out) = recording_claude("import-resume");
    let adapter = ClaudeCodeAdapter::new(&script.to_string_lossy()).with_config_dir(baaz.clone());
    crate::home::set_import_home(&id, Some(&owner));
    let ack = resume(&adapter, &id);
    let (cwd, config) = seen_by(&out);
    drop(adapter);
    crate::home::set_import_home(&id, None);
    assert!(matches!(ack, Ok(Ack::Session { .. })), "resumed: {ack:?}");
    assert_eq!(cwd, work.to_string_lossy(), "the child runs in the session's own folder");
    assert_eq!(config, owner.join(".claude").to_string_lossy(), "and reads the owner home's config dir");

    // Baaz-started: the Baaz home, and its folder too.
    let own = format!("own-{}", std::process::id());
    transcript(&baaz, &own, &work);
    let (script, out) = recording_claude("own-resume");
    let adapter = ClaudeCodeAdapter::new(&script.to_string_lossy()).with_config_dir(baaz.clone());
    let ack = resume(&adapter, &own);
    let (cwd, config) = seen_by(&out);
    drop(adapter);
    assert!(matches!(ack, Ok(Ack::Session { .. })), "resumed: {ack:?}");
    assert_eq!(cwd, work.to_string_lossy());
    assert_eq!(config, baaz.to_string_lossy(), "a Baaz session stays Baaz-homed");

    // The folder is gone: the resume still spawns (from the host's
    // cwd — the CLI finds the transcript by id), never a refusal
    // dressed as a missing program.
    let gone_id = format!("gone-{}", std::process::id());
    transcript(&owner.join(".claude"), &gone_id, &root.join("deleted-folder"));
    let (script, out) = recording_claude("gone-resume");
    let adapter = ClaudeCodeAdapter::new(&script.to_string_lossy()).with_config_dir(baaz.clone());
    crate::home::set_import_home(&gone_id, Some(&owner));
    let ack = resume(&adapter, &gone_id);
    let (_, config) = seen_by(&out);
    drop(adapter);
    crate::home::set_import_home(&gone_id, None);
    assert!(matches!(ack, Ok(Ack::Session { .. })), "a missing folder still resumes: {ack:?}");
    assert_eq!(config, owner.join(".claude").to_string_lossy());

    // No transcript anywhere: refused typed before any spawn.
    let missing = format!("missing-{}", std::process::id());
    let adapter = ClaudeCodeAdapter::new("claude-must-never-spawn").with_config_dir(baaz.clone());
    crate::home::set_import_home(&missing, Some(&owner));
    let error = resume(&adapter, &missing).expect_err("nothing to resume");
    crate::home::set_import_home(&missing, None);
    assert_eq!(error.hint(), provider::RefusalHint::HistoryMissing, "typed: {error:?}");
    let _ = std::fs::remove_dir_all(&root);
}

/// docs/90 (found live 4 Dec): a branch ran in its source
/// session's worktree, where it could have changed the source's files.
/// The folder the host names wins over the one the transcript began
/// in, for a fork and for a plain resume; a folder that is gone does not.
#[test]
fn a_fork_and_a_resume_run_in_the_folder_the_host_names() {
    let root = scratch_dir("named-folder");
    let (config, source_tree, own_tree) = (root.join("home"), root.join("source"), root.join("branch"));
    let source = format!("named-{}", std::process::id());
    std::fs::create_dir_all(&source_tree).expect("source tree");
    std::fs::create_dir_all(&own_tree).expect("own tree");
    let slug = config.join("projects").join(history::slug_for_cwd(&source_tree));
    std::fs::create_dir_all(&slug).expect("slug dir");
    std::fs::write(
        slug.join(format!("{source}.jsonl")),
        format!(
            "{{\"type\":\"user\",\"cwd\":\"{}\",\"sessionId\":\"{source}\",\"message\":{{\"role\":\"user\",\"content\":[{{\"type\":\"text\",\"text\":\"hi\"}}]}},\"uuid\":\"u-1\"}}\n",
            source_tree.display()
        ),
    )
    .expect("transcript");
    let ran_in = |tag: &str, session: &str, workspace: &std::path::Path, fork| {
        let (script, out) = recording_claude(tag);
        let adapter = ClaudeCodeAdapter::new(&script.to_string_lossy()).with_config_dir(config.clone());
        let ack = adapter.dispatch(Command::ResumeSession {
            fork,
            request_id: "r".into(),
            session_id: session.into(),
            cursor: None,
            metadata_only: false,
            mode: None,
            workspace: Some(workspace.to_string_lossy().into_owned()),
            env: Vec::new(),
        });
        assert!(matches!(ack, Ok(Ack::Session { .. })), "started: {ack:?}");
        std::path::PathBuf::from(seen_by(&out).0)
    };
    let real = |path: &std::path::Path| path.canonicalize().expect("folder");

    let branch = format!("named-branch-{}", std::process::id());
    let forker = ClaudeCodeAdapter::new("claude-must-never-spawn").with_config_dir(config.clone());
    let ack = forker.dispatch(Command::ForkSession {
        request_id: branch.clone(),
        session_id: source.clone(),
        through_turn: None,
        metadata_only: false,
        mode: None,
        workspace: None,
    });
    assert!(ack.is_ok(), "prepared: {ack:?}");
    assert_eq!(ran_in("named-fork", &branch, &own_tree, ack.unwrap().into_fork().unwrap().1), real(&own_tree), "the branch runs in its own folder");
    assert_eq!(ran_in("named-resume", &source, &own_tree, None), real(&own_tree), "a resume runs where the host keeps it");
    // Its history is found by the same id, though the file lives under
    // the folder it began in (docs/90 it read as an empty chat).
    let moved = ClaudeCodeAdapter::new("claude-must-never-spawn").with_config_dir(config.clone()).with_workspace(own_tree.clone());
    let (deltas, _) = moved.stored_history(&source).expect("the history is read");
    assert!(format!("{deltas:?}").contains("hi"), "{deltas:?}");
    assert_eq!(ran_in("named-gone", &source, &root.join("gone"), None), real(&source_tree), "a missing folder is not used");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn without_pin_or_env_history_reads_the_test_home_then_the_baaz_home() {
    use std::path::PathBuf;
    let _guard = crate::history::tests::lock_config_env();
    let _cleared = crate::history::tests::SavedConfigDir::clear();
    let adapter =
        ClaudeCodeAdapter::new("claude-must-never-spawn").with_home(PathBuf::from("/tmp/owner-home"));
    assert_eq!(
        adapter.resolved_config_dir(),
        PathBuf::from("/tmp/owner-home/.claude"),
        "a test home resolves through its own .claude"
    );
    let bare = ClaudeCodeAdapter::new("claude-must-never-spawn");
    assert_eq!(
        bare.resolved_config_dir(),
        crate::home::default_home(),
        "production resolves through the Baaz-owned home"
    );
}

#[test]
fn a_late_created_owner_dir_is_linked_on_the_next_spawn() {
    let root = std::env::temp_dir().join(format!(
        "cc-prepare-home-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or(0)
    ));
    let owner = root.join("owner-home");
    let state = root.join("state");
    // The owner has settings but no skills dir yet: adapter setup
    // links only what exists.
    std::fs::create_dir_all(owner.join(".claude")).expect("owner claude dir");
    std::fs::write(owner.join(".claude").join("settings.json"), "{}").expect("owner settings");
    let adapter = ClaudeCodeAdapter::new("claude-must-never-spawn")
        .with_home(owner.clone())
        .with_config_dir(state.join("claude-home"));
    adapter.prepare_home(false);
    let home = state.join("claude-home");
    assert!(
        std::fs::symlink_metadata(home.join("settings.json")).expect("meta").file_type().is_file(),
        "settings.json is copied at spawn, not linked (docs/90 1.0)"
    );
    // `skills/` is a real folder of one link per skill.
    assert!(home.join("skills").is_dir(), "the skills folder is made");
    assert_eq!(std::fs::read_dir(home.join("skills")).expect("reads").count(), 0, "no skills yet");
    // The owner adds a skill later, and one in ~/.agents/skills: the
    // next spawn's re-ensure links both without a restart.
    let skill = |root: std::path::PathBuf, name: &str| {
        std::fs::create_dir_all(root.join(name)).expect("skill dir");
        std::fs::write(root.join(name).join("SKILL.md"), "---\nname: x\n---\n").expect("skill");
    };
    skill(owner.join(".claude").join("skills"), "review");
    skill(owner.join(".agents").join("skills"), "shared");
    adapter.prepare_home(false);
    for name in ["review", "shared"] {
        assert!(
            std::fs::symlink_metadata(home.join("skills").join(name)).expect("meta").file_type().is_symlink(),
            "{name} is linked on the next spawn"
        );
    }
    // A skill that went away loses its link; idempotent otherwise.
    std::fs::remove_dir_all(owner.join(".agents").join("skills").join("shared")).expect("remove");
    adapter.prepare_home(false);
    assert!(std::fs::symlink_metadata(home.join("skills").join("shared")).is_err(), "a stale link goes");
    assert!(home.join("skills").join("review").join("SKILL.md").is_file());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn read_account_is_true_after_a_meter_reading() {
    // A rate-limit reading from the live child is authenticated API
    // traffic observed first-hand: signed in, with the meter label.
    let adapter = ClaudeCodeAdapter::new(NO_CLI);
    let frame = frame::decode_line(meter_line()).expect("meter line decodes");
    adapter.fold.lock().expect("fold mutex").apply(&frame);
    let ack = adapter.dispatch(Command::ReadAccount).expect("account reads");
    match ack {
        Ack::Account { signed_in: true, label: Some(label), .. } => {
            assert!(label.contains("97%"), "live meter label: {label}");
        }
        other => panic!("expected signed-in account with a label, got {other:?}"),
    }
}

fn race_adapter_with_pending() -> std::sync::Arc<ClaudeCodeAdapter> {
    // Pure decode-and-fold: no `claude` process is ever spawned (the
    // binary name does not exist, so a stray spawn would fail loudly).
    let adapter = std::sync::Arc::new(ClaudeCodeAdapter::new("claude-must-never-spawn"));
    let frame = frame::decode_line(
        r#"{"type":"control_request","request_id":"req-race","request":{"subtype":"can_use_tool","tool_name":"Bash","tool_use_id":"toolu_1","input":{}}}"#,
    )
    .expect("decodes");
    adapter.fold.lock().expect("fold mutex").apply(&frame);
    assert_eq!(
        adapter.fold.lock().expect("fold mutex").pending_approvals().len(),
        1,
        "one pending request to fight over"
    );
    adapter
}

/// docs/90 2.10: two `can_use_tool` requests parked at once are
/// both answerable, in either order: the later one first, then the
/// earlier, each its own `control_response` naming its own id, and
/// nothing is left waiting. Pure decode-and-fold, no CLI.
#[test]
fn two_parked_requests_are_answered_in_either_order() {
    let adapter = ClaudeCodeAdapter::new("claude-must-never-spawn");
    for (request, tool) in [("req-a", "toolu_a"), ("req-b", "toolu_b")] {
        let line = serde_json::json!({
            "type": "control_request", "request_id": request,
            "request": {"subtype": "can_use_tool", "tool_name": "Bash", "tool_use_id": tool, "input": {"command": tool}},
        })
        .to_string();
        adapter.fold.lock().expect("fold mutex").apply(&frame::decode_line(&line).expect("decodes"));
    }
    let waiting: Vec<String> =
        adapter.fold.lock().expect("fold mutex").pending_approvals().iter().map(|r| r.request_id.clone()).collect();
    assert_eq!(waiting, ["req-a", "req-b"], "both wait, in arrival order");
    let answer = |id: &str, choice: &str| -> serde_json::Value {
        let claimed = adapter.claim_approval(id, choice, None).expect("answerable");
        serde_json::from_str(claimed.line()).expect("encodes JSON")
    };
    let second = answer("req-b", "deny");
    assert_eq!(second["response"]["request_id"], "req-b");
    assert_eq!(second["response"]["response"]["behavior"], "deny");
    let first = answer("req-a", "allow");
    assert_eq!(first["response"]["request_id"], "req-a");
    assert_eq!(first["response"]["response"]["behavior"], "allow");
    assert!(adapter.fold.lock().expect("fold mutex").pending_approvals().is_empty(), "nothing left waiting");
}

/// docs/90 11.8: a push's card offers Once, This session and
/// Deny (any other command's has no This session); after This session
/// the next push is answered with an allow and raises nothing, while
/// another command still asks; the first card settles saying so.
#[test]
fn a_push_can_be_allowed_for_the_session() {
    let adapter = ClaudeCodeAdapter::new("claude-must-never-spawn");
    let ask = |request: &str, tool: &str, command: &str| {
        serde_json::json!({
            "type": "control_request", "request_id": request,
            "request": {"subtype": "can_use_tool", "tool_name": "Bash", "tool_use_id": tool, "input": {"command": command}},
        })
        .to_string()
    };
    let step = |line: &str| {
        let mut asked = Vec::new();
        fold::step_line(&mut adapter.fold.lock().expect("fold mutex"), line, &mut |event| {
            if let ProviderEvent::ApprovalRequested { options, .. } = event {
                asked.push(options.iter().map(|option| option.answer.label()).collect::<Vec<_>>());
            }
        });
        asked
    };
    assert_eq!(step(&ask("req-ls", "toolu_0", "npm run build")), [vec!["Once", "Deny"]]);
    assert!(adapter.claim_approval("req-ls", fold::ALLOW_FOR_SESSION, None).is_err(), "only a push takes it");
    assert_eq!(step(&ask("req-1", "toolu_1", "git merge x && git push origin main")), [vec!["Once", "This session", "Deny"]]);
    let claimed = adapter.claim_approval("req-1", fold::ALLOW_FOR_SESSION, None).expect("offered");
    assert!(claimed.line().contains("\"behavior\":\"allow\""), "{}", claimed.line());
    assert!(step(&ask("req-2", "toolu_2", "git push")).is_empty(), "no second ask");
    let answers = adapter.fold.lock().expect("fold mutex").take_answers();
    assert_eq!(answers.len(), 1);
    assert!(answers[0].contains("req-2") && answers[0].contains("\"behavior\":\"allow\""), "{answers:?}");
    assert_eq!(step(&ask("req-3", "toolu_3", "npm run build")).len(), 1, "another command still asks");
    // docs/90 12.2: one that replaces or deletes asks every time, and so
    // does a line with a word only git's config could explain.
    for (request, command) in [("req-4", "git push --force"), ("req-5", "git push origin :old"), ("req-6", "git push && git zz")] {
        assert_eq!(step(&ask(request, request, command)), [vec!["Once", "Deny"]], "{command}");
        assert!(adapter.claim_approval(request, fold::ALLOW_FOR_SESSION, None).is_err(), "{command}");
    }
}

/// THE SINGLE-DECISION TEST. Eight threads decide one id: the claim is
/// the removal, so exactly one mints the answer line and the rest get
/// a clean rejection — never a second `control_response` with the
/// same `request_id`. The claim is the whole race: `decide_approval`
/// writes exactly the line its claim minted.
#[test]
fn concurrent_decisions_for_one_id_claim_exactly_one_line() {
    let adapter = race_adapter_with_pending();
    let mut handles = Vec::new();
    for _ in 0..8 {
        let adapter = std::sync::Arc::clone(&adapter);
        handles.push(std::thread::spawn(move || {
            adapter.claim_approval("req-race", "deny", None).map(|claimed| claimed.line().to_owned())
        }));
    }
    let mut lines = Vec::new();
    let mut rejected = 0;
    for handle in handles {
        match handle.join().expect("thread joins") {
            Ok(line) => lines.push(line),
            Err(error) => {
                assert!(
                    matches!(error, ProviderError::Rejected { .. }),
                    "losers get a clean rejection, never a second line: {error}"
                );
                rejected += 1;
            }
        }
    }
    assert_eq!(lines.len(), 1, "exactly one decision claims the right to answer");
    assert_eq!(rejected, 7);
    let written: serde_json::Value = serde_json::from_str(&lines[0]).expect("encodes JSON");
    assert_eq!(
        written
            .get("response")
            .and_then(|response| response.get("request_id"))
            .and_then(serde_json::Value::as_str),
        Some("req-race")
    );
    assert_eq!(
        written
            .get("response")
            .and_then(|response| response.get("response"))
            .and_then(|response| response.get("behavior"))
            .and_then(serde_json::Value::as_str),
        Some("deny")
    );
    assert!(adapter.fold.lock().expect("fold mutex").pending_approvals().is_empty());
    // …and a retry afterwards still finds nothing: claimed exactly once.
    let error =
        adapter.claim_approval("req-race", "deny", None).expect_err("nothing left to claim");
    assert!(matches!(error, ProviderError::Rejected { .. }));
}

/// Scripted-frame helpers for the confirmation tests below: mint the
/// child lines a live CLI would print, and pull refusal banners off
/// the event stream.
fn success_line(request_id: &str) -> String {
    serde_json::json!({
        "type": "control_response",
        "response": {"subtype": "success", "request_id": request_id},
    })
    .to_string()
}

fn error_line(request_id: &str, reason: &str) -> String {
    serde_json::json!({
        "type": "control_response",
        "response": {"subtype": "error", "request_id": request_id, "error": reason},
    })
    .to_string()
}

fn catalog_line(request_id: &str, subtype: &str, error: Option<&str>) -> String {
    let mut response =
        serde_json::json!({"subtype": subtype, "request_id": request_id, "response": {
            "models": [
                {"value": "sonnet", "displayName": "Sonnet",
                 "resolvedModel": "claude-sonnet-5",
                 "supportedEffortLevels": ["low", "high"], "supportsAutoMode": true},
                {"value": "haiku", "displayName": "Haiku",
                 "resolvedModel": "claude-haiku-4-5-20251001"},
            ],
        }});
    if let Some(reason) = error {
        response["error"] = serde_json::Value::String(reason.to_owned());
    }
    serde_json::json!({"type": "control_response", "response": response}).to_string()
}

fn pending_id(adapter: &ClaudeCodeAdapter) -> String {
    adapter
        .hub
        .pending
        .lock()
        .expect("pending mutex")
        .values()
        // The hub's own `mcp_status` queries ride beside every
        // adapter request; these tests answer the adapter's.
        .find(|pending| pending.kind != PendingControlKind::McpStatus)
        .map(|pending| pending.request_id.clone())
        .expect("one tracked request")
}

fn drain_events(adapter: &ClaudeCodeAdapter) -> Vec<ProviderEvent> {
    let events = adapter.events();
    let mut out = Vec::new();
    while let Ok(event) = events.try_recv() {
        out.push(event);
    }
    out
}

fn control_notices(events: &[ProviderEvent]) -> Vec<(ControlNoticeKind, String)> {
    events.iter().filter_map(|event| match event {
        ProviderEvent::ControlNotice { kind, text, .. } => Some((*kind, text.clone())),
        ProviderEvent::Deltas { deltas, .. } => {
            assert!(!deltas.iter().any(|delta| matches!(delta,
                aui_protocol::Delta::BlockAdded { turn_id, .. } if turn_id == "control-error"
            )), "a control notice must not be filed as a transcript block");
            None
        }
        _ => None,
    }).collect()
}

/// Answer one tracked `initialize` with [`catalog_line`]'s two rows:
/// Sonnet runs in auto, Haiku (no `supportsAutoMode`) does not.
fn fold_catalog(adapter: &ClaudeCodeAdapter) {
    adapter.hub.track(PendingControl::new(PendingControlKind::Initialize, "init-1".into()));
    adapter.ingest_child_line(&catalog_line("init-1", "success", None));
}

/// The catalog says which rows have no auto mode, and `ListModels`
/// carries it as the row's unavailable modes; a row that has auto
/// carries none.
#[test]
fn the_catalog_marks_auto_unavailable_on_a_model_without_it() {
    let adapter = ClaudeCodeAdapter::new("claude-must-never-spawn");
    adapter.attach_session_for_tests("sess-1");
    fold_catalog(&adapter);
    let Ok(Ack::ModelCatalog { models, .. }) =
        adapter.dispatch(Command::ListModels { session: Some("sess-1".into()) })
    else {
        panic!("the catalog answers");
    };
    let limits: Vec<(&str, &[PermissionMode])> =
        models.iter().map(|row| (row.id.as_str(), row.unavailable_modes.as_slice())).collect();
    assert_eq!(limits, vec![("sonnet", &[][..]), ("haiku", &[PermissionMode::OnRequest][..])]);
}

/// Switching to a model without auto while in Auto asks the child into
/// its asking mode and banners why — the CLI itself accepts the switch
/// and keeps reporting `auto` (probed). Only once the child CONFIRMS the
/// switch: until then the session may still be on a model with auto.
/// The chip waits for the child's report. A switch onto a model with
/// auto, or one made outside Auto, sends nothing more.
#[test]
fn switching_to_a_model_without_auto_leaves_auto_visibly() {
    let adapter = ClaudeCodeAdapter::new("claude-must-never-spawn");
    adapter.attach_session_for_tests("sess-1");
    fold_catalog(&adapter);
    adapter.fold.lock().expect("fold mutex").note_permission_mode(PermissionMode::OnRequest);
    let select = |model: &str| {
        adapter
            .dispatch(Command::SelectModel {
                request_id: "r-1".into(),
                session_id: "sess-1".into(),
                model: model.into(),
                model_provider: None,
            })
            .expect("a pick lands");
        let id = pending_id(&adapter);
        adapter.ingest_child_line(&success_line(&id));
        // The next dispatch settles the confirmed switch.
        let _ = adapter.dispatch(Command::ListModels { session: None });
    };
    select("sonnet");
    assert_eq!(adapter.sent_control_lines().len(), 1, "set_model only");
    select("haiku");
    let lines = adapter.sent_control_lines();
    assert_eq!(lines.len(), 3, "{lines:?}");
    assert!(lines[1].contains("set_model"), "{}", lines[1]);
    assert!(lines[2].contains("set_permission_mode") && lines[2].contains("\"mode\":\"manual\""), "{}", lines[2]);
    let cards = control_notices(&drain_events(&adapter));
    assert_eq!(cards.len(), 1, "{cards:?}");
    assert_eq!(cards[0].0, ControlNoticeKind::LeftAuto);
    assert!(cards[0].1.contains("Auto is not available for Haiku"), "{}", cards[0].1);
    assert_eq!(
        adapter.fold.lock().expect("fold mutex").permission_mode(),
        Some(PermissionMode::OnRequest),
        "the chip moves on the child's report, not here"
    );
    // Out of Auto, the same switch sends no mode change.
    adapter.hub.pending.lock().expect("pending mutex").clear();
    adapter.fold.lock().expect("fold mutex").note_permission_mode(PermissionMode::PromptUnmatched);
    select("haiku");
    assert_eq!(adapter.sent_control_lines().len(), 4);
}

/// The host falls back to Ask on the pick, and the person may pick a
/// mode before the child's confirmation is settled: either one stands,
/// so the confirmed switch sends no second mode change and no stale
/// fallback banner lands beside the mode they chose.
#[test]
fn a_mode_requested_after_the_switch_supersedes_the_fallback() {
    for mode in [PermissionMode::PromptUnmatched, PermissionMode::DenyUnmatched] {
        let adapter = ClaudeCodeAdapter::new("claude-must-never-spawn");
        adapter.attach_session_for_tests("sess-1");
        fold_catalog(&adapter);
        adapter.fold.lock().expect("fold mutex").note_permission_mode(PermissionMode::OnRequest);
        adapter
            .dispatch(Command::SelectModel {
                request_id: "r-1".into(),
                session_id: "sess-1".into(),
                model: "haiku".into(),
                model_provider: None,
            })
            .expect("a pick lands");
        let id = pending_id(&adapter);
        adapter.ingest_child_line(&success_line(&id));
        adapter
            .dispatch(Command::SelectApprovalMode {
                request_id: "r-2".into(),
                session_id: "sess-1".into(),
                mode,
            })
            .expect("the mode pick lands");
        let _ = adapter.dispatch(Command::ListModels { session: None });
        let modes: Vec<String> = adapter
            .sent_control_lines()
            .into_iter()
            .filter(|line| line.contains("set_permission_mode"))
            .collect();
        assert!(modes.len() <= 1 && !modes.iter().any(|line| line.contains("\"manual\"") && mode != PermissionMode::PromptUnmatched), "{mode:?}: {modes:?}");
        let cards = control_notices(&drain_events(&adapter));
        assert!(cards.iter().all(|(kind, _)| *kind != ControlNoticeKind::LeftAuto), "{mode:?}: {cards:?}");
    }
}

/// A switch onto a model without auto that the child REFUSES leaves the
/// session on its old model — which has auto — so Auto stays.
#[test]
fn a_refused_switch_never_leaves_auto() {
    let adapter = ClaudeCodeAdapter::new("claude-must-never-spawn");
    adapter.attach_session_for_tests("sess-1");
    fold_catalog(&adapter);
    adapter.hub.settings().model = Some("sonnet".into());
    adapter.fold.lock().expect("fold mutex").note_permission_mode(PermissionMode::OnRequest);
    adapter
        .dispatch(Command::SelectModel {
            request_id: "r-1".into(),
            session_id: "sess-1".into(),
            model: "haiku".into(),
            model_provider: None,
        })
        .expect("a pick lands");
    let id = pending_id(&adapter);
    adapter.ingest_child_line(&error_line(&id, "nope"));
    let _ = adapter.dispatch(Command::ListModels { session: None });
    let lines = adapter.sent_control_lines();
    assert!(lines.iter().all(|line| !line.contains("set_permission_mode")), "{lines:?}");
    let cards = control_notices(&drain_events(&adapter));
    assert!(cards.iter().all(|(kind, _)| *kind != ControlNoticeKind::LeftAuto), "{cards:?}");
}

/// A pick into Auto still waiting on its relaunch (out of a launched
/// Read-only) becomes a relaunch into Ask when a confirmed switch lands
/// on a model without auto — it never relaunches into Auto anyway.
#[test]
fn a_pending_relaunch_into_auto_follows_a_model_without_it() {
    let adapter = ClaudeCodeAdapter::new("claude-must-never-spawn");
    adapter.attach_session_for_tests("sess-1");
    fold_catalog(&adapter);
    adapter.hub.settings().model = Some("sonnet".into());
    adapter.hub.settings().read_only_layer = ReadOnlyLayer::Launched;
    adapter.fold.lock().expect("fold mutex").note_permission_mode(PermissionMode::DenyUnmatched);
    adapter
        .dispatch(Command::SelectApprovalMode {
            request_id: "m-1".into(),
            session_id: "sess-1".into(),
            mode: PermissionMode::OnRequest,
        })
        .expect("admitted");
    assert_eq!(adapter.hub.settings().mode_relaunch_due, Some(PermissionMode::OnRequest));
    adapter
        .dispatch(Command::SelectModel {
            request_id: "r-1".into(),
            session_id: "sess-1".into(),
            model: "haiku".into(),
            model_provider: None,
        })
        .expect("a pick lands");
    let id = pending_id(&adapter);
    adapter.ingest_child_line(&success_line(&id));
    let _ = drain_events(&adapter);
    let _ = adapter.dispatch(Command::ListModels { session: None });
    assert_eq!(
        adapter.hub.settings().mode_relaunch_due,
        Some(PermissionMode::PromptUnmatched),
        "the relaunch goes into Ask"
    );
    let events = drain_events(&adapter);
    assert!(
        events.iter().any(|event| matches!(
            event,
            ProviderEvent::ApprovalModeChanged { mode: PermissionMode::PromptUnmatched, .. }
        )),
        "the chip follows the converted pick: {events:?}"
    );
    assert!(control_notices(&events).iter().any(|(kind, _)| *kind == ControlNoticeKind::LeftAuto));
    let lines = adapter.sent_control_lines();
    assert!(lines.iter().all(|line| !line.contains("set_permission_mode")), "nothing live: {lines:?}");
}

/// A `set_model` the child confirms stays picked: success finalises
/// the optimistic record and banners nothing.
#[test]
fn set_model_success_confirms_the_pick() {
    let adapter = ClaudeCodeAdapter::new("claude-must-never-spawn");
    adapter.attach_session_for_tests("sess-1");
    adapter
        .dispatch(Command::SelectModel {
            request_id: "r-1".into(),
            session_id: "sess-1".into(),
            model: "opus".into(),
            model_provider: None,
        })
        .expect("a pick lands");
    adapter.ingest_child_line(&success_line(&pending_id(&adapter)));
    assert_eq!(
        adapter.hub.settings().model.as_deref(),
        Some("opus"),
        "success keeps the pick"
    );
    assert_eq!(
        adapter.fold.lock().expect("fold mutex").model(),
        Some("opus"),
        "the fold agrees"
    );
    assert!(adapter.hub.pending.lock().expect("pending mutex").is_empty(), "settled");
    assert!(
        control_notices(&drain_events(&adapter)).is_empty(),
        "a confirm banners nothing"
    );
}

/// A `set_model` the child rejects rolls back to the recorded model
/// and banners the CLI's reason: the chip shows what is in effect.
#[test]
fn set_model_error_rolls_back_and_banners() {
    let adapter = ClaudeCodeAdapter::new("claude-must-never-spawn");
    adapter.attach_session_for_tests("sess-1");
    adapter.hub.settings().model = Some("sonnet".into());
    adapter.fold.lock().expect("fold mutex").set_model("sonnet");
    adapter
        .dispatch(Command::SelectModel {
            request_id: "r-1".into(),
            session_id: "sess-1".into(),
            model: "opus".into(),
            model_provider: None,
        })
        .expect("a pick lands");
    assert_eq!(
        adapter.hub.settings().model.as_deref(),
        Some("opus"),
        "optimistic until answered"
    );
    adapter.ingest_child_line(&error_line(&pending_id(&adapter), "Model 'opus' not found"));
    assert_eq!(
        adapter.hub.settings().model.as_deref(),
        Some("sonnet"),
        "the refusal restores the recorded model"
    );
    assert_eq!(
        adapter.fold.lock().expect("fold mutex").model(),
        Some("sonnet"),
        "the fold follows"
    );
    let cards = control_notices(&drain_events(&adapter));
    assert_eq!(cards.len(), 1, "one refusal banner: {cards:?}");
    assert_eq!(cards[0].0, ControlNoticeKind::ModelRejected);
    assert!(cards[0].1.contains("Model 'opus' not found"), "the CLI reason: {:?}", cards[0].1);
    assert!(cards[0].1.contains("sonnet"), "the model in effect: {:?}", cards[0].1);
}

/// A `set_model` the child never answers refuses after the timeout:
/// silence rolls back with a clear message, never poses as applied.
#[test]
fn set_model_timeout_rolls_back() {
    use std::time::Duration;
    let adapter = ClaudeCodeAdapter::new("claude-must-never-spawn");
    adapter.attach_session_for_tests("sess-1");
    adapter.hub.settings().model = Some("sonnet".into());
    adapter.fold.lock().expect("fold mutex").set_model("sonnet");
    adapter
        .dispatch(Command::SelectModel {
            request_id: "r-1".into(),
            session_id: "sess-1".into(),
            model: "opus".into(),
            model_provider: None,
        })
        .expect("a pick lands");
    // Age the tracked request past the timeout: the next dispatch —
    // any command — settles it without waiting the clock out.
    for request in adapter.hub.pending.lock().expect("pending mutex").values_mut() {
        request.sent_at -= CONTROL_CONFIRM_TIMEOUT + Duration::from_secs(1);
    }
    let _ = adapter.dispatch(Command::ListModels { session: None });
    assert_eq!(
        adapter.hub.settings().model.as_deref(),
        Some("sonnet"),
        "the silence restores the recorded model"
    );
    let cards = control_notices(&drain_events(&adapter));
    assert_eq!(cards.len(), 1, "one timeout banner: {cards:?}");
    assert!(cards[0].1.contains("no answer arrived within 10s"), "{:?}", cards[0].1);
}

/// A relaunch forgets the killed child's unanswered requests: their
/// timeout must never refuse against the new child's state.
#[test]
fn relaunch_forgets_requests_the_old_child_never_answered() {
    use std::time::Duration;
    let adapter = ClaudeCodeAdapter::new("claude-must-never-spawn");
    adapter.attach_session_for_tests("sess-1");
    adapter.hub.settings().model = Some("sonnet".into());
    adapter
        .dispatch(Command::SelectModel {
            request_id: "r-1".into(),
            session_id: "sess-1".into(),
            model: "opus".into(),
            model_provider: None,
        })
        .expect("a pick lands");
    assert_eq!(adapter.hub.pending.lock().expect("pending mutex").len(), 1, "set_model is tracked");
    let launch = SessionLaunch {
        argv: Vec::new(),
        cwd: None,
        session_id: "sess-1".into(),
        model: Some("opus".into()),
        effort: None,
        permission_mode: None,
        added_mcp: None,
        env: Vec::new(),
    };
    // The spawn fails (no such program); the old child's requests are
    // forgotten before it is attempted.
    let _ = adapter.relaunch(&launch);
    assert!(adapter.hub.pending.lock().expect("pending mutex").is_empty(), "nothing stale survives");
    for request in adapter.hub.pending.lock().expect("pending mutex").values_mut() {
        request.sent_at -= CONTROL_CONFIRM_TIMEOUT + Duration::from_secs(1);
    }
    let _ = adapter.dispatch(Command::ListModels { session: None });
    assert_eq!(adapter.hub.settings().model.as_deref(), Some("opus"), "the new pick stands");
    assert!(control_notices(&drain_events(&adapter)).is_empty(), "no stale banner");
}

/// an ask the replaced child raised is gone after a
/// relaunch — a late decision for it is refused, never written to the
/// new child under the old request id.
#[test]
fn relaunch_drops_the_old_childs_asks() {
    let adapter = ClaudeCodeAdapter::new("claude-must-never-spawn");
    adapter.attach_session_for_tests("sess-1");
    adapter.ingest_child_line(
        r#"{"type":"control_request","request_id":"req-old","request":{"subtype":"can_use_tool","tool_name":"Bash","tool_use_id":"toolu_1","input":{"command":"ls"}}}"#,
    );
    assert_eq!(adapter.fold.lock().expect("fold").pending_approvals().len(), 1, "setup: the ask waits");
    let launch = SessionLaunch {
        argv: Vec::new(),
        cwd: None,
        session_id: "sess-1".into(),
        model: None,
        effort: None,
        permission_mode: None,
        added_mcp: None,
        env: Vec::new(),
    };
    let _ = adapter.relaunch(&launch);
    assert!(adapter.fold.lock().expect("fold").pending_approvals().is_empty(), "the old ask is dropped");
    let error = adapter
        .dispatch(Command::DecideApproval {
            request_id: "d-1".into(),
            session_id: "sess-1".into(),
            approval: "req-old".into(),
            choice: "allow".into(),
            feedback: None,
            stage_token: None,
        })
        .expect_err("a decision for the old child's ask is refused");
    assert!(!format!("{error:?}").is_empty());
    assert!(
        !adapter.sent_control.lock().expect("sent").iter().any(|line| line.contains("req-old")),
        "nothing reached a child under the old id"
    );
}

/// a withdrawn ask (`control_cancel_request`) is no
/// longer answerable; an unknown control subtype raises the needs-you
/// tap as well as its card.
#[test]
fn a_withdrawn_ask_leaves_the_queue_and_unknown_controls_are_tapped() {
    let adapter = ClaudeCodeAdapter::new("claude-must-never-spawn");
    adapter.attach_session_for_tests("sess-1");
    adapter.ingest_child_line(
        r#"{"type":"control_request","request_id":"req-w","request":{"subtype":"can_use_tool","tool_name":"Bash","tool_use_id":"toolu_1","input":{"command":"ls"}}}"#,
    );
    assert_eq!(adapter.fold.lock().expect("fold").pending_approvals().len(), 1);
    adapter.ingest_child_line(r#"{"type":"control_cancel_request","request_id":"req-w"}"#);
    assert!(adapter.fold.lock().expect("fold").pending_approvals().is_empty(), "withdrawn");
    let _ = drain_events(&adapter);
    adapter.ingest_child_line(r#"{"type":"control_request","request_id":"req-x","request":{"subtype":"frobnicate"}}"#);
    let events = drain_events(&adapter);
    assert!(
        events.iter().any(|event| matches!(event, ProviderEvent::ApprovalRequested { approval_id, .. } if approval_id == "req-x")),
        "{events:?}"
    );
}

/// A relaunch forgets the replaced child's waiting submissions too: its
/// end of stream is epoch-gated, so nothing else would, and a stale
/// entry would name the new child's first turn after an old ack.
#[test]
fn relaunch_forgets_submissions_the_old_child_never_answered() {
    let adapter = ClaudeCodeAdapter::new("claude-must-never-spawn");
    adapter.attach_session_for_tests("sess-1");
    adapter.fold.lock().expect("fold mutex").note_submission_line("t-old", "u-old");
    let launch = SessionLaunch {
        argv: Vec::new(),
        cwd: None,
        session_id: "sess-1".into(),
        model: None,
        effort: None,
        permission_mode: None,
        added_mcp: None,
        env: Vec::new(),
    };
    let _ = adapter.relaunch(&launch);
    assert!(!adapter.fold.lock().expect("fold mutex").has_submissions(), "nothing stale survives");
}

/// An `apply_flag_settings` the child rejects falls back to the
/// resume relaunch carrying the level — never left unapplied — and
/// banners the CLI's reason.
#[test]
fn apply_effort_error_falls_back_to_relaunch() {
    let adapter = ClaudeCodeAdapter::new("claude-must-never-spawn");
    adapter.attach_session_for_tests("sess-9");
    adapter.hub.settings().model = Some("sonnet".into());
    // No child runs, so the submit itself cannot go out — but the
    // effort arm runs first, and its tracked request is what the
    // scripted answer settles.
    let _ = adapter.dispatch(Command::SubmitInput {
        request_id: "t-1".into(),
        session_id: "sess-9".into(),
        parts: vec![provider::SubmissionPart::Text("hi".into())],
        display_text: None,
        effort: Some("high".into()),
    });
    assert_eq!(
        adapter.hub.settings().effort.as_deref(),
        Some("high"),
        "optimistic until answered"
    );
    adapter.ingest_child_line(&error_line(&pending_id(&adapter), "unsupported effort: high"));
    assert_eq!(
        adapter.hub.settings().effort.clone(),
        None,
        "the refusal restores the level in effect"
    );
    let launch =
        adapter.hub.take_effort_relaunch().expect("the refusal records a relaunch");
    assert_eq!(launch.session_id, "sess-9");
    assert!(
        launch.argv.iter().any(|arg| arg == "--resume"),
        "the fallback resumes: {:?}",
        launch.argv
    );
    let effort = launch.argv.iter().position(|arg| arg == "--effort").expect("--effort");
    assert_eq!(launch.argv.get(effort + 1).map(String::as_str), Some("high"));
    let model = launch.argv.iter().position(|arg| arg == "--model").expect("--model");
    assert_eq!(launch.argv.get(model + 1).map(String::as_str), Some("sonnet"));
    let cards = control_notices(&drain_events(&adapter));
    assert_eq!(cards.len(), 1, "one refusal banner: {cards:?}");
    assert_eq!(cards[0].0, ControlNoticeKind::EffortRejected);
    assert!(cards[0].1.contains("unsupported effort: high"), "{:?}", cards[0].1);
}

/// A `control_response` matching no tracked id changes nothing: not
/// the catalog, not the model, and no banner.
#[test]
fn stray_control_response_changes_nothing() {
    let adapter = ClaudeCodeAdapter::new("claude-must-never-spawn");
    adapter.attach_session_for_tests("sess-1");
    // A confirmed catalog to defend: one tracked initialize, answered.
    adapter.hub.track(PendingControl::new(PendingControlKind::Initialize, "init-1".into()));
    adapter.ingest_child_line(&catalog_line("init-1", "success", None));
    assert_eq!(adapter.fold.lock().expect("fold mutex").catalog_models().len(), 2);
    adapter
        .dispatch(Command::SelectModel {
            request_id: "r-1".into(),
            session_id: "sess-1".into(),
            model: "opus".into(),
            model_provider: None,
        })
        .expect("a pick lands");
    // Foreign ids, success and error alike, with and without a catalog
    // payload: none of them may move anything.
    adapter.ingest_child_line(&catalog_line("foreign-9", "success", None));
    adapter.ingest_child_line(&error_line("foreign-10", "Model 'opus' not found"));
    assert_eq!(
        adapter.hub.settings().model.as_deref(),
        Some("opus"),
        "the pick stands"
    );
    assert_eq!(
        adapter.fold.lock().expect("fold mutex").catalog_models().len(),
        2,
        "the catalog stands"
    );
    assert!(
        control_notices(&drain_events(&adapter)).is_empty(),
        "a stray banners nothing"
    );
    assert!(
        adapter.hub.pending.lock().expect("pending mutex").len() == 1,
        "the real request still waits"
    );
}

/// The initialize reply counts only on its own id and only on
/// success: a foreign answer never populates the catalog, and an
/// error keeps the fallback even when it carries rows.
#[test]
fn initialize_reply_matches_by_id() {
    let adapter = ClaudeCodeAdapter::new("claude-must-never-spawn");
    let track_init = |adapter: &ClaudeCodeAdapter, id: &str| {
        adapter.hub.track(PendingControl::new(PendingControlKind::Initialize, id.into()));
    };
    track_init(&adapter, "init-1");
    // A foreign success with rows: not ours, not kept.
    adapter.ingest_child_line(&catalog_line("foreign-1", "success", None));
    assert!(
        adapter.fold.lock().expect("fold mutex").catalog_models().is_empty(),
        "a foreign answer never populates the catalog"
    );
    // Our error, rows or not: the fallback stands, logged, no banner.
    adapter.ingest_child_line(&catalog_line("init-1", "error", Some("handshake busy")));
    assert!(
        adapter.fold.lock().expect("fold mutex").catalog_models().is_empty(),
        "an error keeps the fallback catalog"
    );
    assert!(
        control_notices(&drain_events(&adapter)).is_empty(),
        "an initialize refusal banners nothing"
    );
    // Our success: the catalog lands.
    track_init(&adapter, "init-2");
    adapter.ingest_child_line(&catalog_line("init-2", "success", None));
    assert_eq!(
        adapter.fold.lock().expect("fold mutex").catalog_models().len(),
        2,
        "the matching success restates the catalog"
    );
}

/// An unknown control subtype arrives, the caller answers, a response
/// line is minted: no received request is ever unanswerable.
#[test]
fn unknown_control_subtype_can_be_answered() {
    let adapter = ClaudeCodeAdapter::new("claude-must-never-spawn");
    let frame = frame::decode_line(
        r#"{"type":"control_request","request_id":"req-x","request":{"subtype":"frobnicate"}}"#,
    )
    .expect("decodes");
    adapter.fold.lock().expect("fold mutex").apply(&frame);
    let claimed =
        adapter.claim_approval("req-x", "deny", Some("no such tool")).expect("answerable");
    let written: serde_json::Value =
        serde_json::from_str(claimed.line()).expect("encodes JSON");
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
    let error =
        adapter.claim_approval("req-x", "deny", None).expect_err("claimed exactly once");
    assert!(matches!(error, ProviderError::Rejected { .. }));
}

fn mode_events(events: &[ProviderEvent]) -> Vec<(String, PermissionMode)> {
    events
        .iter()
        .filter_map(|event| match event {
            ProviderEvent::ApprovalModeChanged { session_id, mode } => {
                Some((session_id.clone(), *mode))
            }
            _ => None,
        })
        .collect()
}

/// the Plan toggle turns on the CLI's own `plan` mode over
/// `set_permission_mode`, and off returns to the mode the chip reads.
/// The toggle follows the child's reports: entering plan announces it
/// once and moves no neutral mode; leaving it (the agent's plan was
/// approved, or the toggle) announces it off.
#[test]
fn the_plan_toggle_rides_the_clis_own_plan_mode() {
    let adapter = ClaudeCodeAdapter::new("claude-must-never-spawn");
    adapter.attach_session_for_tests("sess-1");
    adapter.fold.lock().expect("fold mutex").set_session_id("sess-1");
    adapter.fold.lock().expect("fold mutex").note_permission_mode(PermissionMode::OnRequest);
    adapter
        .dispatch(Command::SetPlanMode { request_id: "r-1".into(), session_id: "sess-1".into(), on: true })
        .expect("plan on lands");
    adapter
        .dispatch(Command::SetPlanMode { request_id: "r-2".into(), session_id: "sess-1".into(), on: false })
        .expect("plan off lands");
    let modes: Vec<String> = adapter
        .sent_control_lines()
        .iter()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).expect("json"))
        .filter(|value| value["request"]["subtype"] == "set_permission_mode")
        .map(|value| value["request"]["mode"].as_str().unwrap_or_default().to_owned())
        .collect();
    assert_eq!(modes, ["plan", "auto"], "on is `plan`; off is the mode the session was in");
    let plan_events = |events: &[ProviderEvent]| -> Vec<bool> {
        events
            .iter()
            .filter_map(|event| match event {
                ProviderEvent::PlanModeChanged { session_id, on } if session_id == "sess-1" => Some(*on),
                _ => None,
            })
            .collect()
    };
    drain_events(&adapter);
    adapter.ingest_child_line(
        r#"{"type":"system","subtype":"status","status":null,"permissionMode":"plan","session_id":"sess-1"}"#,
    );
    adapter.ingest_child_line(
        r#"{"type":"system","subtype":"status","status":null,"permissionMode":"plan","session_id":"sess-1"}"#,
    );
    let entered = drain_events(&adapter);
    assert_eq!(plan_events(&entered), [true], "entering is announced once");
    assert!(mode_events(&entered).is_empty(), "plan moves no neutral mode: the chip keeps its mode");
    adapter.ingest_child_line(
        r#"{"type":"system","subtype":"status","status":null,"permissionMode":"default","session_id":"sess-1"}"#,
    );
    let left = drain_events(&adapter);
    assert_eq!(plan_events(&left), [false], "leaving plan is announced");
    assert_eq!(mode_events(&left), vec![("sess-1".to_owned(), PermissionMode::PromptUnmatched)]);
}

/// A live mode pick rides `set_permission_mode` with the CLI's own
/// spelling, and the chip moves only on what the child reports back:
/// the answer's `mode`, then its `status` frame — announced once.
#[test]
fn a_live_mode_pick_rides_set_permission_mode_and_folds_the_answer() {
    let adapter = ClaudeCodeAdapter::new("claude-must-never-spawn");
    adapter.attach_session_for_tests("sess-1");
    adapter.fold.lock().expect("fold mutex").set_session_id("sess-1");
    adapter
        .dispatch(Command::SelectApprovalMode {
            request_id: "r-1".into(),
            session_id: "sess-1".into(),
            mode: PermissionMode::DenyUnmatched,
        })
        .expect("a pick lands");
    // Read-only's deny layer goes on first (see the layer tests below),
    // then the mode switch.
    let lines = adapter.sent_control_lines();
    assert_eq!(lines.len(), 2, "{lines:?}");
    let layer: serde_json::Value = serde_json::from_str(&lines[0]).expect("json");
    assert_eq!(layer["request"]["subtype"], "apply_flag_settings");
    let value: serde_json::Value = serde_json::from_str(&lines[1]).expect("json");
    assert_eq!(value["request"]["subtype"], "set_permission_mode");
    assert_eq!(value["request"]["mode"], "dontAsk");
    assert!(mode_events(&drain_events(&adapter)).is_empty(), "nothing moves before the answer");
    adapter.ingest_child_line(&serde_json::json!({
        "type": "control_response",
        "response": {"subtype": "success", "request_id": layer["request_id"]},
    }).to_string());
    adapter.ingest_child_line(&serde_json::json!({
        "type": "control_response",
        "response": {"subtype": "success", "request_id": value["request_id"], "response": {"mode": "dontAsk"}},
    }).to_string());
    adapter.ingest_child_line(
        r#"{"type":"system","subtype":"status","status":null,"permissionMode":"dontAsk","session_id":"sess-1"}"#,
    );
    assert_eq!(
        mode_events(&drain_events(&adapter)),
        vec![("sess-1".to_owned(), PermissionMode::DenyUnmatched)],
        "the reported mode, once"
    );
    assert!(
        adapter
            .hub
            .pending
            .lock()
            .expect("pending mutex")
            .values()
            .all(|pending| pending.kind == PendingControlKind::McpStatus),
        "settled but for the MCP query"
    );
}

/// A refused mode pick banners the CLI's reason and moves nothing.
#[test]
fn a_refused_mode_pick_banners_and_moves_nothing() {
    let adapter = ClaudeCodeAdapter::new("claude-must-never-spawn");
    adapter.attach_session_for_tests("sess-1");
    adapter
        .dispatch(Command::SelectApprovalMode {
            request_id: "r-1".into(),
            session_id: "sess-1".into(),
            mode: PermissionMode::PromptUnmatched,
        })
        .expect("a pick lands");
    adapter.ingest_child_line(&error_line(&pending_id(&adapter), "mode refused"));
    let events = drain_events(&adapter);
    assert!(mode_events(&events).is_empty(), "a refusal reports no mode");
    let cards = control_notices(&events);
    assert_eq!(cards.len(), 1, "one refusal banner: {cards:?}");
    assert_eq!(cards[0].0, ControlNoticeKind::ModeRejected);
    assert!(cards[0].1.contains("mode refused"), "the CLI reason: {:?}", cards[0].1);
}

/// Full access cannot be switched into live by a child not launched in
/// it (probed live), so the pick is admitted, shown, and owed as a
/// `--resume` relaunch carrying `bypassPermissions` — no control line.
/// A later live pick cancels the owed relaunch.
#[test]
fn full_access_from_a_non_bypass_child_relaunches_on_the_next_turn() {
    let adapter = ClaudeCodeAdapter::new("claude-must-never-spawn");
    adapter.attach_session_for_tests("sess-1");
    adapter.hub.settings().model = Some("sonnet".into());
    adapter
        .dispatch(Command::SelectApprovalMode {
            request_id: "r-1".into(),
            session_id: "sess-1".into(),
            mode: PermissionMode::AllowAll,
        })
        .expect("a pick lands");
    assert!(adapter.sent_control_lines().is_empty(), "no control line the child would refuse");
    assert_eq!(
        mode_events(&drain_events(&adapter)),
        vec![("sess-1".to_owned(), PermissionMode::AllowAll)]
    );
    let launch = adapter.take_mode_relaunch("sess-1").expect("a relaunch is owed");
    let at = launch.argv.iter().position(|arg| arg == "--permission-mode").expect("mode flag");
    assert_eq!(launch.argv[at + 1], "bypassPermissions");
    assert!(launch.argv.contains(&"--resume".to_owned()));
    assert_eq!(launch.model.as_deref(), Some("sonnet"), "the model rides along");
    assert!(adapter.take_mode_relaunch("sess-1").is_none(), "the take is the claim");

    // The relaunched mode governs from the next turn, and the answer says
    // so; a live one governs at once (docs/90 11.5).
    let waits = adapter
        .dispatch(Command::SelectApprovalMode {
            request_id: "r-2".into(),
            session_id: "sess-1".into(),
            mode: PermissionMode::AllowAll,
        })
        .expect("a pick lands");
    let live = adapter
        .dispatch(Command::SelectApprovalMode {
            request_id: "r-3".into(),
            session_id: "sess-1".into(),
            mode: PermissionMode::OnRequest,
        })
        .expect("a pick lands");
    assert_eq!((waits, live), (Ack::FromNextTurn, Ack::Accepted));
    assert!(adapter.take_mode_relaunch("sess-1").is_none(), "a live pick cancels it");
    let lines = adapter.sent_control_lines();
    assert_eq!(lines.len(), 2, "Auto's layer, then the live pick: {lines:?}");
    assert_eq!(applied_settings(&lines[0]), Some(argv::mode_settings(PermissionMode::OnRequest, &[])));
}

/// A child launched in Full access may switch live in and out of it:
/// the launch announces its mode, and the pick rides the control line.
#[test]
fn a_bypass_launch_announces_its_mode_and_switches_live() {
    let adapter = ClaudeCodeAdapter::new("claude-must-never-spawn");
    let launch = argv::with_permission_mode(
        adapter.launch_for_open("sess-1", None, None).expect("open launch"),
        Some(PermissionMode::AllowAll),
    );
    adapter.note_launch_mode(&launch);
    adapter.attach_session_for_tests("sess-1");
    assert_eq!(
        mode_events(&drain_events(&adapter)),
        vec![("sess-1".to_owned(), PermissionMode::AllowAll)],
        "the launched mode shows until the child reports"
    );
    // The `initialize` answer restating the same mode moves nothing.
    adapter.ingest_child_line(
        r#"{"type":"control_response","response":{"subtype":"success","request_id":"x","response":{"current_permission_mode":"bypassPermissions"}}}"#,
    );
    assert!(mode_events(&drain_events(&adapter)).is_empty(), "no move, no event");
    adapter
        .dispatch(Command::SelectApprovalMode {
            request_id: "r-1".into(),
            session_id: "sess-1".into(),
            mode: PermissionMode::AllowAll,
        })
        .expect("a pick lands");
    let lines = adapter.sent_control_lines();
    assert_eq!(lines.len(), 2, "a bypass child takes it live, after Full access's layer: {lines:?}");
    assert_eq!(applied_settings(&lines[0]), Some(argv::mode_settings(PermissionMode::AllowAll, &[])));
    assert!(adapter.take_mode_relaunch("sess-1").is_none());
}

/// The `apply_flag_settings` payload of one sent control line, when it
/// is one.
fn applied_settings(line: &str) -> Option<serde_json::Value> {
    let value: serde_json::Value = serde_json::from_str(line).expect("json");
    (value["request"]["subtype"] == "apply_flag_settings").then(|| value["request"]["settings"].clone())
}

/// A child that reports Read-only on its own (the owner's
/// `defaultMode: dontAsk`) gets the deny layer live before the next
/// command goes on — `dontAsk` alone still runs owner-allowed tools —
/// and only once.
#[test]
fn a_child_reporting_read_only_on_its_own_gets_the_layer() {
    let adapter = ClaudeCodeAdapter::new("claude-must-never-spawn");
    adapter.attach_session_for_tests("sess-1");
    adapter.ingest_child_line(
        r#"{"type":"system","subtype":"status","status":null,"permissionMode":"dontAsk","session_id":"sess-1"}"#,
    );
    let _ = adapter.dispatch(Command::ListModels { session: None });
    let _ = adapter.dispatch(Command::ListModels { session: None });
    let layers: Vec<_> = adapter.sent_control_lines().iter().filter_map(|line| applied_settings(line)).collect();
    assert_eq!(layers, vec![argv::read_only_settings()], "the layer, once");
}

/// A relaunch built before the child reported any mode keeps the mode
/// Baaz last asked for: Read-only never relaunches without its layer.
#[test]
fn a_relaunch_before_any_report_keeps_the_requested_mode() {
    let adapter = ClaudeCodeAdapter::new("claude-must-never-spawn");
    adapter.attach_session_for_tests("sess-1");
    pick(&adapter, PermissionMode::DenyUnmatched);
    assert_eq!(adapter.fold.lock().expect("fold mutex").permission_mode(), None, "no report yet");
    let launch = adapter.with_session_mode(argv::argv_for_resume("sess-1", None, None, None));
    assert_eq!(launch.permission_mode, Some(PermissionMode::DenyUnmatched));
    assert!(argv::carries_read_only_settings(&launch), "{:?}", launch.argv);
}

fn pick(adapter: &ClaudeCodeAdapter, mode: PermissionMode) {
    adapter
        .dispatch(Command::SelectApprovalMode {
            request_id: "r-pick".into(),
            session_id: "sess-1".into(),
            mode,
        })
        .expect("a pick lands");
}

/// Read-only picked live puts the deny layer on with
/// `apply_flag_settings` before the `dontAsk` switch, and a pick away
/// takes exactly that layer back off live — `null` per key, the probed
/// clear — before switching. Re-picking Read-only while it holds sends
/// no second layer.
#[test]
fn live_read_only_applies_the_deny_layer_and_leaving_clears_it() {
    let adapter = ClaudeCodeAdapter::new("claude-must-never-spawn");
    adapter.attach_session_for_tests("sess-1");
    pick(&adapter, PermissionMode::DenyUnmatched);
    let lines = adapter.sent_control_lines();
    assert_eq!(applied_settings(&lines[0]), Some(argv::read_only_settings()));
    assert!(lines[1].contains("set_permission_mode"));
    pick(&adapter, PermissionMode::DenyUnmatched);
    let lines = adapter.sent_control_lines();
    assert_eq!(lines.len(), 3, "no second layer: {lines:?}");
    assert!(lines[2].contains("set_permission_mode"));
    pick(&adapter, PermissionMode::PromptUnmatched);
    let lines = adapter.sent_control_lines();
    assert_eq!(applied_settings(&lines[3]), Some(argv::read_only_settings_cleared()));
    assert!(lines[4].contains("\"mode\":\"manual\""), "{}", lines[4]);
    assert!(adapter.take_mode_relaunch("sess-1").is_none(), "a live layer leaves live");
    // Off now (Ask's layer): Auto's allows go on before the switch,
    // and a second Auto pick sends no second layer.
    pick(&adapter, PermissionMode::OnRequest);
    let lines = adapter.sent_control_lines();
    assert_eq!(lines.len(), 7, "{lines:?}");
    assert_eq!(applied_settings(&lines[5]), Some(argv::mode_settings(PermissionMode::OnRequest, &[])));
    pick(&adapter, PermissionMode::OnRequest);
    assert_eq!(adapter.sent_control_lines().len(), 8, "the switch alone");
}

/// docs/90 2.3: a live move from Auto to Ask goes through
/// `apply_flag_settings` and takes the act tools' allows back off; a
/// move into Read-only sends allow and deny together in the one
/// `permissions` key (an apply replaces the layer's whole key), with
/// `report` allowed and `terminal_run` denied; back to Auto, the deny
/// goes and the act allows return. An Auto launch gets Auto's allows
/// live at once — never on `--settings`, where Ask could not shed them.
#[test]
fn a_live_mode_change_resends_allow_and_deny_together() {
    let adapter = ClaudeCodeAdapter::new("claude-must-never-spawn");
    adapter.attach_session_for_tests("sess-1");
    let launch = argv::with_permission_mode(argv::argv_for_resume("sess-1", None, None, None), Some(PermissionMode::OnRequest));
    assert!(!launch.argv.iter().any(|arg| arg.contains("mcp__baaz__terminal_run")), "{:?}", launch.argv);
    adapter.note_launch_mode(&launch);
    adapter.cover_launched_layer(&launch);
    let rules = |line: &str, key: &str| -> Vec<String> {
        applied_settings(line).expect("an apply")["permissions"][key]
            .as_array()
            .map(|rules| rules.iter().filter_map(|rule| rule.as_str().map(str::to_owned)).collect())
            .unwrap_or_default()
    };
    let lines = adapter.sent_control_lines();
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(rules(&lines[0], "allow").contains(&"mcp__baaz__terminal_run".to_owned()), "Auto allows an act tool");
    pick(&adapter, PermissionMode::PromptUnmatched);
    let lines = adapter.sent_control_lines();
    let ask = rules(&lines[1], "allow");
    assert!(!ask.contains(&"mcp__baaz__terminal_run".to_owned()), "Ask takes the act allow off: {ask:?}");
    assert!(!ask.contains(&"mcp__baaz__browser_navigate".to_owned()), "and the network read's");
    assert!(ask.contains(&"mcp__baaz__session_read".to_owned()), "reads stay");
    assert!(lines[2].contains("\"mode\":\"manual\""), "{}", lines[2]);
    pick(&adapter, PermissionMode::DenyUnmatched);
    let lines = adapter.sent_control_lines();
    let (allow, deny) = (rules(&lines[3], "allow"), rules(&lines[3], "deny"));
    assert!(allow.contains(&"mcp__baaz__report".to_owned()) && deny.contains(&"mcp__baaz__terminal_run".to_owned()), "{allow:?} / {deny:?}");
    assert!(deny.contains(&"Bash".to_owned()), "the base denies ride along");
    pick(&adapter, PermissionMode::OnRequest);
    let lines = adapter.sent_control_lines();
    assert!(rules(&lines[5], "deny").is_empty(), "the deny goes");
    assert!(rules(&lines[5], "allow").contains(&"mcp__baaz__terminal_run".to_owned()), "the act allows return");
    assert!(lines[6].contains("\"mode\":\"auto\""), "{}", lines[6]);
}

/// The hub's `mcp_status` queries and MCP refreshes, as sent.
fn mcp_lines(adapter: &ClaudeCodeAdapter) -> Vec<serde_json::Value> {
    adapter
        .hub
        .mcp_sent
        .lock()
        .expect("mcp sent mutex")
        .iter()
        .map(|line| serde_json::from_str(line).expect("json"))
        .collect()
}

/// Answer the hub's open `mcp_status` query with `servers`.
fn answer_mcp_status(adapter: &ClaudeCodeAdapter, servers: serde_json::Value) {
    let query = mcp_lines(adapter)
        .into_iter()
        .rev()
        .find(|line| line["request"]["subtype"] == "mcp_status")
        .expect("an mcp_status query");
    adapter.ingest_child_line(
        &serde_json::json!({
            "type": "control_response",
            "response": {
                "subtype": "success",
                "request_id": query["request_id"],
                "response": {"mcpServers": servers},
            },
        })
        .to_string(),
    );
}

/// the spawn handshake asks `get_usage`, and its answer
/// — matched by request id like every control answer — fills the
/// account meter before any turn; an answer under a foreign id does not.
#[test]
fn the_handshake_asks_get_usage_and_its_answer_fills_the_meter() {
    let adapter = ClaudeCodeAdapter::new("claude-must-never-spawn");
    adapter.attach_session_for_tests("sess-1");
    adapter.send_initialize();
    let ask: serde_json::Value = adapter
        .sent_control_lines()
        .iter()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find(|line| line["request"]["subtype"] == "get_usage")
        .expect("a get_usage query at spawn");
    assert_eq!(ask["request"]["skip_behaviors"], true);
    let reply: serde_json::Value = serde_json::from_str(include_str!("../../../fixtures/claude-code/get-usage.json").trim()).unwrap();
    let mut foreign = reply.clone();
    foreign["response"]["request_id"] = "someone-else".into();
    adapter.ingest_child_line(&foreign.to_string());
    assert!(adapter.read_usage().is_none(), "a foreign id fills nothing");
    let mut ours = reply;
    ours["response"]["request_id"] = ask["request_id"].clone();
    adapter.ingest_child_line(&ours.to_string());
    let report = adapter.read_usage().expect("the meter is filled");
    assert_eq!(report.plan.as_deref(), Some("Max"));
    assert_eq!(report.windows.len(), 2);
}

/// A-057: the card read "as of 51m ago" after several turns — a turn
/// that brought no `rate_limit_event` left the spawn's `get_usage` reading
/// standing. Each such finished turn asks `get_usage` again (as Codex's
/// lane re-reads its limits), and the answer replaces the older reading;
/// a turn that brought its own event asks nothing.
#[test]
fn a_turn_with_no_rate_limit_event_asks_get_usage_again() {
    let adapter = ClaudeCodeAdapter::new("claude-must-never-spawn");
    adapter.attach_session_for_tests("sess-1");
    let result = r#"{"type":"result","subtype":"success","is_error":false,"result":""}"#;
    let asks = || mcp_lines(&adapter).into_iter().filter(|line| line["request"]["subtype"] == "get_usage").collect::<Vec<_>>();
    let event = r#"{"type":"rate_limit_event","rate_limit_info":{"status":"allowed","resetsAt":1790647800,"rateLimitType":"five_hour","isUsingOverage":false,"unifiedWindows":{"five_hour":{"utilization":0.12,"resetsAt":1790647800}}}}"#;
    adapter.ingest_child_line(event);
    adapter.ingest_child_line(result);
    assert!(asks().is_empty(), "the turn brought its own reading");
    adapter.ingest_child_line(result);
    let ask = asks().pop().expect("a turn with no event asks get_usage");
    assert_eq!(ask["request"]["skip_behaviors"], true);
    let mut reply: serde_json::Value = serde_json::from_str(include_str!("../../../fixtures/claude-code/get-usage.json").trim()).unwrap();
    reply["response"]["request_id"] = ask["request_id"].clone();
    adapter.ingest_child_line(&reply.to_string());
    let report = adapter.read_usage().expect("a reading");
    assert!(report.unofficial, "the newer polled reading replaced the turn-old event: {report:?}");
    assert_eq!(report.plan.as_deref(), Some("Max"));
    assert_eq!(asks().len(), 1, "the answer asks nothing more");
}

fn probe_servers(later: &str) -> serde_json::Value {
    serde_json::json!([
        {"name": "probe", "status": "connected", "tools": [
            {"name": "peek", "annotations": {"readOnly": true}},
            {"name": "poke", "annotations": {}},
        ]},
        {"name": "later", "status": later},
    ])
}

fn deny_rules(settings: &serde_json::Value) -> Vec<String> {
    settings["permissions"]["deny"]
        .as_array()
        .expect("deny")
        .iter()
        .filter_map(|rule| rule.as_str().map(str::to_owned))
        .collect()
}

/// Read-only reaches the owner's own MCP tools: a child launched in it
/// asks for its MCP servers right after `initialize`, and the answer
/// puts a live layer on that denies every acting tool and every server
/// whose tools are unknown yet — the base rules riding along — while a
/// read-only-annotated tool stays usable. The next dispatch asks again
/// and refines the layer once the pending server connects; an answer
/// that changes nothing sends nothing.
#[test]
fn launched_read_only_denies_the_owners_acting_mcp_tools_live() {
    let adapter = ClaudeCodeAdapter::new("claude-must-never-spawn");
    let launch = argv::with_permission_mode(
        adapter.launch_for_open("sess-1", None, None).expect("open launch"),
        Some(PermissionMode::DenyUnmatched),
    );
    adapter.note_launch_mode(&launch);
    adapter.send_initialize();
    adapter.attach_session_for_tests("sess-1");
    answer_mcp_status(&adapter, probe_servers("pending"));
    let lines = mcp_lines(&adapter);
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert_eq!(lines[1]["request"]["subtype"], "apply_flag_settings");
    let deny = deny_rules(&lines[1]["request"]["settings"]);
    assert!(deny.contains(&"Bash".to_owned()), "the base rules ride along: {deny:?}");
    assert!(deny.contains(&"mcp__probe__poke".to_owned()) && deny.contains(&"mcp__later".to_owned()));
    assert!(!deny.iter().any(|rule| rule == "mcp__probe__peek" || rule == "mcp__probe"), "{deny:?}");

    // The server connects: the next dispatch's query refines the layer.
    let _ = adapter.dispatch(Command::ListModels { session: None });
    answer_mcp_status(
        &adapter,
        serde_json::json!([{"name": "later", "status": "connected", "tools": [{"name": "send", "annotations": {}}]},
                           {"name": "probe", "status": "connected", "tools": [{"name": "poke"}]}]),
    );
    let lines = mcp_lines(&adapter);
    let refreshed = deny_rules(&lines.last().expect("refresh")["request"]["settings"]);
    assert!(refreshed.contains(&"mcp__later__send".to_owned()) && !refreshed.contains(&"mcp__later".to_owned()));

    // Nothing moved: no further layer.
    let before = mcp_lines(&adapter).len();
    let _ = adapter.dispatch(Command::ListModels { session: None });
    answer_mcp_status(
        &adapter,
        serde_json::json!([{"name": "probe", "status": "connected", "tools": [{"name": "poke"}]},
                           {"name": "later", "status": "connected", "tools": [{"name": "send"}]}]),
    );
    let after = mcp_lines(&adapter);
    assert_eq!(after.len(), before + 1, "only the query: {after:?}");
}

/// Outside Read-only an answer applies nothing, but it is remembered:
/// a live switch into Read-only carries the known MCP denies on its own
/// layer, and leaving clears them with the rest — a later answer then
/// applies nothing.
#[test]
fn a_live_switch_into_read_only_carries_the_known_mcp_denies() {
    let adapter = ClaudeCodeAdapter::new("claude-must-never-spawn");
    adapter.attach_session_for_tests("sess-1");
    adapter.send_initialize();
    answer_mcp_status(&adapter, probe_servers("failed"));
    assert_eq!(mcp_lines(&adapter).len(), 1, "no layer outside Read-only");

    pick(&adapter, PermissionMode::DenyUnmatched);
    let lines = adapter.sent_control_lines();
    // initialize and get_usage come first; the layer is the one apply.
    let layer = lines.iter().find_map(|line| applied_settings(line)).expect("the layer");
    assert_eq!(layer, argv::read_only_settings_with(&["mcp__later".to_owned(), "mcp__probe__poke".to_owned()]));

    pick(&adapter, PermissionMode::PromptUnmatched);
    let cleared = adapter.sent_control_lines();
    assert!(cleared.iter().any(|line| applied_settings(line) == Some(argv::read_only_settings_cleared())));
    let before = mcp_lines(&adapter).len();
    answer_mcp_status(&adapter, probe_servers("pending"));
    assert_eq!(mcp_lines(&adapter).len(), before, "the layer is off: nothing applied");
}

/// Attach a scripted stdin to the adapter's hub as a fresh child's:
/// its writer thread delivers every line the hub or a layer apply
/// queues, running `hook` on each.
fn attach_scripted_stdin(
    adapter: &ClaudeCodeAdapter,
    hook: Option<child::testing::LineHook>,
) -> (Arc<Mutex<Vec<String>>>, Arc<std::sync::atomic::AtomicBool>) {
    let stdin = child::testing::ScriptedStdin::new(hook);
    let handles = (Arc::clone(&stdin.lines), Arc::clone(&stdin.fail));
    let epoch = adapter.hub.child_epoch.load(std::sync::atomic::Ordering::SeqCst);
    let writer = child::test_writer(stdin, &adapter.hub, epoch).expect("writer");
    adapter.hub.attach_stdin(epoch, writer);
    handles
}

/// Answer the hub's last `apply_flag_settings` with success.
fn confirm_last_layer(adapter: &ClaudeCodeAdapter) {
    let apply = mcp_lines(adapter)
        .into_iter()
        .rev()
        .find(|line| line["request"]["subtype"] == "apply_flag_settings")
        .expect("a layer apply");
    adapter.ingest_child_line(&success_line(apply["request_id"].as_str().expect("id")));
}

/// A refresh whose write fails is never counted as held: the failure
/// refuses it at once (banner, plus a relaunch carrying the layer),
/// and the next identical answer sends the same denies again. Only
/// the child's `success` makes them held — after that an identical
/// answer sends nothing.
#[test]
fn a_refresh_that_never_reached_the_child_is_sent_again() {
    let adapter = ClaudeCodeAdapter::new("claude-must-never-spawn");
    adapter.attach_session_for_tests("sess-1");
    adapter.fold.lock().expect("fold mutex").set_session_id("sess-1");
    let launch = argv::with_permission_mode(
        argv::argv_for_resume("sess-1", None, None, None),
        Some(PermissionMode::DenyUnmatched),
    );
    adapter.hub.begin_child();
    adapter.note_launch_mode(&launch);
    let (written, fail) = attach_scripted_stdin(&adapter, None);
    adapter.hub.query_mcp_status();
    assert!(child::testing::wait_until(|| written.lock().expect("lines").len() == 1), "the query reached the child");
    fail.store(true, std::sync::atomic::Ordering::SeqCst);
    answer_mcp_status(&adapter, probe_servers("pending"));
    let applies = || mcp_lines(&adapter).iter().filter(|line| line["request"]["subtype"] == "apply_flag_settings").count();
    assert_eq!(applies(), 1);
    let mut cards = Vec::new();
    assert!(
        child::testing::wait_until(|| {
            cards.extend(control_notices(&drain_events(&adapter)));
            cards.iter().any(|(kind, text)| *kind == ControlNoticeKind::ModeRejected && text.contains("could not write"))
        }),
        "the failed write refuses the refresh: {cards:?}"
    );
    assert!(adapter.hub.settings().mcp.in_flight.is_none());
    assert!(adapter.hub.settings().mcp.confirmed.as_deref() == Some(&[][..]), "still only the launch layer");
    assert!(adapter.hub.take_effort_relaunch().is_some(), "a relaunch carrying the layer is owed");

    // A pipe that broke stays broken; the relaunched child's writer
    // takes lines again. The same answer: sent again, and it lands.
    let (lines, _) = attach_scripted_stdin(&adapter, None);
    adapter.hub.query_mcp_status();
    answer_mcp_status(&adapter, probe_servers("pending"));
    assert_eq!(applies(), 2, "an identical answer resends what never landed");
    confirm_last_layer(&adapter);
    let held = adapter.hub.settings().mcp.confirmed.clone();
    assert_eq!(held, Some(vec!["mcp__later".to_owned(), "mcp__probe__poke".to_owned()]));
    adapter.hub.query_mcp_status();
    answer_mcp_status(&adapter, probe_servers("pending"));
    assert_eq!(applies(), 2, "held: nothing more to send");
    assert!(child::testing::wait_until(|| lines.lock().expect("lines").iter().any(|line| line.contains("mcp__probe__poke"))));
}

/// Leaving a live Read-only is one step against the pump: an
/// `mcp_status` answer that folds while the clear is being written —
/// here, from inside the write itself — sees the layer already off and
/// sends nothing, so the last layer line the child gets is the clear.
/// (Before, the answer re-applied the layer after the clear.) Entering
/// is the mirror: the answer carries into the new layer.
#[test]
fn an_mcp_answer_racing_a_mode_pick_never_lands_on_the_wrong_side() {
    let adapter = Arc::new(ClaudeCodeAdapter::new("claude-must-never-spawn"));
    adapter.attach_session_for_tests("sess-1");
    adapter.hub.begin_child();
    let racing = Arc::clone(&adapter);
    let hook: child::testing::LineHook = Box::new(move |line: &str| {
        let value: serde_json::Value = serde_json::from_str(line).expect("json");
        let settings = &value["request"]["settings"];
        if value["request"]["subtype"] == "apply_flag_settings" && settings["permissions"].is_null() {
            // The pump lands an answer exactly as the clear goes out.
            racing.hub.query_mcp_status();
            answer_mcp_status(&racing, probe_servers("pending"));
        }
    });
    let (lines, _) = attach_scripted_stdin(&adapter, Some(hook));
    pick(&adapter, PermissionMode::DenyUnmatched);
    answer_mcp_status(&adapter, probe_servers("failed"));
    // The clear's write — the hook's racing answer included — is
    // done when the pick returns: it waits on the write.
    pick(&adapter, PermissionMode::PromptUnmatched);
    let written = lines.lock().expect("lines").clone();
    let layers: Vec<serde_json::Value> = written
        .iter()
        .filter_map(|line| applied_settings(line))
        .collect();
    assert_eq!(layers.last(), Some(&argv::read_only_settings_cleared()), "{layers:?}");
    let sent_layers = mcp_lines(&adapter)
        .iter()
        .filter(|line| line["request"]["subtype"] == "apply_flag_settings")
        .count();
    assert_eq!(sent_layers, 1, "only the refresh while on; none after the clear");
    assert!(!adapter.hub.settings().mcp.layer_on);
}

/// The first Read-only turn with the owner's own MCP servers waits for
/// the child to confirm the layer: the launch applies every MCP tool
/// denied (`mcp__*`) live at once; the hold waits for the
/// `mcp_status` answer and for the apply carrying its denies; and with
/// no layer confirmed in time the turn is refused, never sent open.
#[test]
fn a_read_only_turn_waits_for_the_mcp_layer_and_fails_closed() {
    let adapter = Arc::new(ClaudeCodeAdapter::new("claude-must-never-spawn"));
    adapter.attach_session_for_tests("sess-1");
    adapter.hub.begin_child();
    let (_lines, _) = attach_scripted_stdin(&adapter, None);
    // An owner-MCP launch (no `--strict-mcp-config`), Read-only.
    let launch = argv::with_permission_mode(
        argv::without_strict_mcp(argv::argv_for_resume("sess-1", None, None, None)),
        Some(PermissionMode::DenyUnmatched),
    );
    adapter.note_launch_mode(&launch);
    adapter.cover_launched_layer(&launch);
    let first = applied_settings(&adapter.sent_control_lines()[0]).expect("the live layer");
    assert!(deny_rules(&first).contains(&MCP_WILDCARD_DENY.to_owned()), "{first}");

    // Nothing confirmed: the hold refuses the turn.
    let refused = adapter.hub.await_mcp_layer(std::time::Duration::from_millis(30));
    assert!(refused.is_err(), "{refused:?}");

    // The wildcard confirmed, the answer and its apply still open: the
    // hold waits for both, then lets the turn go.
    let wildcard = serde_json::from_str::<serde_json::Value>(&adapter.sent_control_lines()[0]).expect("json");
    adapter.ingest_child_line(&success_line(wildcard["request_id"].as_str().expect("id")));
    let waiter = {
        let adapter = Arc::clone(&adapter);
        std::thread::spawn(move || {
            let started = Instant::now();
            (adapter.hub.await_mcp_layer(std::time::Duration::from_secs(4)), started.elapsed())
        })
    };
    std::thread::sleep(std::time::Duration::from_millis(100));
    answer_mcp_status(&adapter, probe_servers("pending"));
    std::thread::sleep(std::time::Duration::from_millis(100));
    assert!(!waiter.is_finished(), "still waiting on the apply's answer");
    confirm_last_layer(&adapter);
    let (held, waited) = waiter.join().expect("waiter");
    assert!(held.is_ok(), "{held:?}");
    assert!(waited < std::time::Duration::from_secs(3), "released by the answer, not the timeout: {waited:?}");

    // A strict launch serves no owner servers: nothing to hold for.
    let strict = argv::with_permission_mode(
        argv::argv_for_resume("sess-1", None, None, None),
        Some(PermissionMode::DenyUnmatched),
    );
    adapter.hub.begin_child();
    let _ = attach_scripted_stdin(&adapter, None);
    adapter.note_launch_mode(&strict);
    assert!(adapter.hub.await_mcp_layer(std::time::Duration::from_millis(1)).is_ok());
}

#[test]
fn stop_cancels_a_submit_waiting_for_the_permission_layer() {
    stop_while_a_submit_waits_for_the_permission_layer(false, false);
}

#[test]
fn stop_keeps_a_following_submit_waiting_for_the_permission_layer() {
    stop_while_a_submit_waits_for_the_permission_layer(true, false);
}

#[test]
fn stop_for_a_finished_turn_keeps_the_next_submit() {
    stop_while_a_submit_waits_for_the_permission_layer(true, true);
}

fn stop_while_a_submit_waits_for_the_permission_layer(previous_turn_open: bool, finish_before_stop: bool) {
    let adapter = Arc::new(ClaudeCodeAdapter::new("stand-in"));
    adapter.attach_session_for_tests("sess-1");
    adapter.hub.begin_child();
    let (lines, _) = attach_scripted_stdin(&adapter, None);
    let launch = argv::with_permission_mode(
        argv::without_strict_mcp(argv::argv_for_resume("sess-1", None, None, None)),
        Some(PermissionMode::DenyUnmatched),
    );
    adapter.note_launch_mode(&launch);
    adapter.cover_launched_layer(&launch);
    if previous_turn_open {
        {
            let mut fold = adapter.fold.lock().unwrap();
            fold.set_live(true);
            fold.note_submission("previous");
        }
        adapter.ingest_child_line(&serde_json::json!({"type":"assistant","session_id":"sess-1",
            "message":{"id":"previous-turn","role":"assistant","content":[{"type":"text","text":"still working"}]}}).to_string());
        assert!(adapter.fold.lock().unwrap().has_live_turn());
    }
    let submit = {
        let adapter = adapter.clone();
        std::thread::spawn(move || adapter.dispatch(Command::SubmitInput {
            request_id: "submit".into(), session_id: "sess-1".into(),
            parts: vec![provider::SubmissionPart::Text("held prompt".into())],
            display_text: None, effort: Some("high".into()),
        }))
    };
    assert!(child::testing::wait_until(|| lines.lock().unwrap().iter().any(|line| line.contains("effortLevel"))));
    if finish_before_stop {
        adapter.ingest_child_line(r#"{"type":"result","subtype":"success","is_error":false,"result":""}"#);
        assert!(!adapter.fold.lock().unwrap().turn_open());
    }
    let stop = || adapter.dispatch(Command::InterruptTurn {
        request_id: "stop".into(), session_id: "sess-1".into(), turn: previous_turn_open.then(|| "previous-turn".into()), retract: false,
    });
    if previous_turn_open && !finish_before_stop {
        std::thread::scope(|scope| {
            let worker = scope.spawn(stop);
            assert!(child::testing::wait_until(|| adapter.sent_control_lines().iter().any(|line| line.contains(r#""interrupt""#))));
            adapter.ingest_child_line(r#"{"type":"result","subtype":"success","is_error":false,"result":""}"#);
            worker.join().unwrap().expect("Stop the previous turn");
        });
    } else {
        stop().expect("Stop the unsubmitted prompt");
    }
    let wildcard: serde_json::Value = serde_json::from_str(&adapter.sent_control_lines()[0]).unwrap();
    adapter.ingest_child_line(&success_line(wildcard["request_id"].as_str().unwrap()));
    answer_mcp_status(&adapter, probe_servers("pending"));
    confirm_last_layer(&adapter);
    let ack = submit.join().unwrap();
    let written = lines.lock().unwrap().iter().any(|line| line.contains("held prompt"));
    if previous_turn_open {
        assert!(written, "Stop suppressed the following prompt: {ack:?}");
    } else {
        assert!(!written, "the stopped prompt was written: {ack:?}");
        assert!(matches!(ack, Err(ProviderError::Rejected { .. })), "a withdrawn prompt needs the refusal path: {ack:?}");
    }
}

/// A child launched Read-only carries its layer on `--settings`, which
/// `apply_flag_settings` cannot remove (probed): a pick away is
/// admitted and shown now, and owed as a `--resume` relaunch whose argv
/// has the new mode and no layer. Picking Read-only back before the
/// next turn cancels it and sends no second layer.
#[test]
fn leaving_a_launched_read_only_relaunches_without_the_layer() {
    let adapter = ClaudeCodeAdapter::new("claude-must-never-spawn");
    let launch = argv::with_permission_mode(
        adapter.launch_for_open("sess-1", None, None).expect("open launch"),
        Some(PermissionMode::DenyUnmatched),
    );
    assert!(argv::carries_read_only_settings(&launch));
    adapter.note_launch_mode(&launch);
    adapter.attach_session_for_tests("sess-1");
    let _ = drain_events(&adapter);
    pick(&adapter, PermissionMode::OnRequest);
    assert!(adapter.sent_control_lines().is_empty(), "nothing the child could honour live");
    assert_eq!(mode_events(&drain_events(&adapter)), vec![("sess-1".to_owned(), PermissionMode::OnRequest)]);
    let relaunch = adapter.take_mode_relaunch("sess-1").expect("a relaunch is owed");
    assert!(!argv::carries_read_only_settings(&relaunch), "{:?}", relaunch.argv);
    let at = relaunch.argv.iter().position(|arg| arg == "--permission-mode").expect("mode flag");
    assert_eq!(relaunch.argv[at + 1], "auto");

    pick(&adapter, PermissionMode::OnRequest);
    pick(&adapter, PermissionMode::DenyUnmatched);
    assert!(adapter.take_mode_relaunch("sess-1").is_none(), "back to Read-only cancels it");
    let lines = adapter.sent_control_lines();
    assert_eq!(lines.len(), 1, "the launched layer still holds: {lines:?}");
    assert!(lines[0].contains("set_permission_mode"));
}

/// Every relaunch of a Read-only session carries the layer again: a
/// launch built with no mode (an effort swap, a revive, a refused-layer
/// fallback) takes the session's mode, and with it `--settings`; the
/// relaunched child then counts as launched Read-only.
#[test]
fn a_read_only_relaunch_keeps_the_deny_layer() {
    let adapter = ClaudeCodeAdapter::new("claude-must-never-spawn");
    adapter.attach_session_for_tests("sess-1");
    adapter.fold.lock().expect("fold mutex").note_permission_mode(PermissionMode::DenyUnmatched);
    let relaunch = adapter.with_session_mode(argv::argv_for_resume("sess-1", None, None, Some("high")));
    assert!(argv::carries_read_only_settings(&relaunch), "{:?}", relaunch.argv);
    adapter.note_launch_mode(&relaunch);
    assert_eq!(adapter.hub.settings().read_only_layer, ReadOnlyLayer::Launched);
    // Another mode's relaunch drops it, and the child holds none.
    adapter.fold.lock().expect("fold mutex").note_permission_mode(PermissionMode::PromptUnmatched);
    let relaunch = adapter.with_session_mode(argv::argv_for_resume("sess-1", None, None, None));
    assert!(!argv::carries_read_only_settings(&relaunch));
    adapter.note_launch_mode(&relaunch);
    assert_eq!(adapter.hub.settings().read_only_layer, ReadOnlyLayer::Off);
}

/// A refused layer never leaves Read-only quietly unenforced: the
/// refusal banners and records a resume relaunch, which takes the
/// session's mode — Read-only, so `--settings` rides it.
#[test]
fn a_refused_read_only_layer_banners_and_owes_a_relaunch_carrying_it() {
    let adapter = ClaudeCodeAdapter::new("claude-must-never-spawn");
    adapter.attach_session_for_tests("sess-1");
    adapter.fold.lock().expect("fold mutex").set_session_id("sess-1");
    pick(&adapter, PermissionMode::DenyUnmatched);
    let lines = adapter.sent_control_lines();
    let layer: serde_json::Value = serde_json::from_str(&lines[0]).expect("json");
    let switch: serde_json::Value = serde_json::from_str(&lines[1]).expect("json");
    adapter.ingest_child_line(&error_line(layer["request_id"].as_str().expect("id"), "flag settings refused"));
    adapter.ingest_child_line(&serde_json::json!({
        "type": "control_response",
        "response": {"subtype": "success", "request_id": switch["request_id"], "response": {"mode": "dontAsk"}},
    }).to_string());
    let cards = control_notices(&drain_events(&adapter));
    assert_eq!(cards.len(), 1, "{cards:?}");
    assert_eq!(cards[0].0, ControlNoticeKind::ModeRejected);
    assert!(cards[0].1.contains("flag settings refused"), "{:?}", cards[0].1);
    let owed = adapter.hub.take_effort_relaunch().expect("a relaunch is owed");
    assert!(owed.argv.contains(&"--resume".to_owned()));
    let relaunch = adapter.with_session_mode(owed);
    assert!(argv::carries_read_only_settings(&relaunch), "{:?}", relaunch.argv);
}

/// The `init` frame's `permissionMode` is the chip's truth: a child the
/// CLI put in `default` reads as Ask, never the seam's default Auto.
#[test]
fn the_init_frame_folds_its_permission_mode() {
    let adapter = ClaudeCodeAdapter::new("claude-must-never-spawn");
    let init = r#"{"type":"system","subtype":"init","session_id":"sess-1","model":"sonnet","cwd":"/w","tools":[],"permissionMode":"default"}"#;
    adapter.ingest_child_line(init);
    adapter.ingest_child_line(init);
    assert_eq!(
        mode_events(&drain_events(&adapter)),
        vec![("sess-1".to_owned(), PermissionMode::PromptUnmatched)],
        "once, as Ask"
    );
}

/// The 2026-10-15 shape, offline: a turn is mid-tool with an approval
/// carded when the child's stream ends. The turn must not hang — it
/// carries one child-loss error card, the approval card settles and
/// leaves the answerable queue, the turn finishes, and the lane hears
/// the connection is lost — in that order.
#[test]
fn a_stream_ending_mid_turn_cards_finishes_and_reports_the_loss() {
    use aui_protocol::{ApprovalState, Block, Delta};
    let adapter = ClaudeCodeAdapter::new("claude-must-never-spawn");
    let epoch = adapter.hub.begin_child();
    adapter.ingest_child_line(
        r#"{"type":"system","subtype":"init","session_id":"sess-1","model":"claude-sonnet-5","cwd":"/w","tools":[]}"#,
    );
    adapter.ingest_child_line(
        r#"{"type":"assistant","message":{"id":"msg_1","role":"assistant","model":"claude-sonnet-5","content":[{"type":"tool_use","id":"toolu_1","name":"Bash","input":{"command":"ls"}}]},"parent_tool_use_id":null,"session_id":"sess-1"}"#,
    );
    adapter.ingest_child_line(
        r#"{"type":"control_request","request_id":"req-1","request":{"subtype":"can_use_tool","tool_name":"Bash","tool_use_id":"toolu_1","input":{"command":"ls"}}}"#,
    );
    assert_eq!(adapter.fold.lock().expect("fold mutex").pending_approvals().len(), 1);
    let _ = drain_events(&adapter);

    adapter.hub.ingest_end_of_stream(epoch, crate::child::CHILD_EXITED_REASON);
    let events = drain_events(&adapter);
    let deltas: Vec<Delta> = events
        .iter()
        .flat_map(|event| match event {
            ProviderEvent::Deltas { deltas, .. } => deltas.clone(),
            _ => Vec::new(),
        })
        .collect();
    let card = deltas.iter().position(|delta| {
        matches!(delta, Delta::BlockAdded { block: Block::Error { title, detail, retryable: false }, .. }
            if title == "Claude Code stopped unexpectedly" && detail == crate::child::CHILD_EXITED_REASON)
    });
    let finished = deltas.iter().position(|delta| matches!(delta, Delta::TurnFinished { .. }));
    let (card, finished) = (card.expect("the exit is carded"), finished.expect("the turn finishes"));
    assert!(card < finished, "the card lands on the turn before it finishes: {deltas:?}");
    assert!(
        deltas.iter().any(|delta| matches!(
            delta,
            Delta::BlockUpdated { block: Block::Approval { state: ApprovalState::Cancelled { reason: Some(reason) }, .. }, .. }
                if reason == "Claude Code stopped"
        )),
        "the unanswerable approval card settles not-run, never as the person's denial: {deltas:?}"
    );
    assert!(
        adapter.fold.lock().expect("fold mutex").pending_approvals().is_empty(),
        "nothing is left to answer the dead child's request"
    );
    assert!(
        matches!(events.last(), Some(ProviderEvent::ConnectionLost { reason }) if reason == crate::child::CHILD_EXITED_REASON),
        "the loss is reported last: {events:?}"
    );
    // A second end of stream (a stray) says nothing new.
    adapter.hub.ingest_end_of_stream(epoch, "again");
    assert!(control_notices(&drain_events(&adapter)).is_empty(), "no second card");
}

/// An idle child's stream ending cards nothing (no turn was cut off),
/// but still reports the lost connection.
#[test]
fn an_idle_stream_ending_reports_the_loss_without_a_card() {
    let adapter = ClaudeCodeAdapter::new("claude-must-never-spawn");
    let epoch = adapter.hub.begin_child();
    adapter.hub.ingest_end_of_stream(epoch, "gone");
    let events = drain_events(&adapter);
    assert!(control_notices(&events).is_empty(), "no turn, no card: {events:?}");
    assert!(matches!(events.as_slice(), [ProviderEvent::ConnectionLost { .. }]), "{events:?}");
}

/// A deliberate hang-up (relaunch, close, quit) retires its child: that
/// child's end of stream — and a replaced child's, arriving after its
/// successor started — is expected, so it neither cards nor reports a
/// loss that would tear down the successor.
#[test]
fn a_retired_or_replaced_childs_stream_end_is_ignored() {
    let adapter = ClaudeCodeAdapter::new("claude-must-never-spawn");
    let first = adapter.hub.begin_child();
    adapter.hub.retire_child(first);
    adapter.hub.ingest_end_of_stream(first, "hung up on purpose");
    assert!(drain_events(&adapter).is_empty(), "a retired child's end is silent");

    let old = adapter.hub.begin_child();
    let _new = adapter.hub.begin_child();
    adapter.hub.ingest_end_of_stream(old, "the predecessor ended late");
    assert!(drain_events(&adapter).is_empty(), "a replaced child's end is silent");
    // Retiring the replaced epoch must not retire its successor.
    adapter.hub.retire_child(old);
    adapter.hub.ingest_end_of_stream(_new, "the successor ended");
    assert!(
        matches!(drain_events(&adapter).as_slice(), [ProviderEvent::ConnectionLost { .. }]),
        "the current child's end still reports"
    );
}

/// A replaced child's late lines never reach the fold: a status frame
/// from the old child naming its old mode would otherwise move the
/// chip back. The current child's same frame still folds.
#[test]
fn a_retired_or_replaced_childs_late_lines_are_ignored() {
    let adapter = ClaudeCodeAdapter::new("claude-must-never-spawn");
    adapter.attach_session_for_tests("sess-1");
    let status = |mode: &str| {
        format!(
            r#"{{"type":"system","subtype":"status","status":null,"permissionMode":"{mode}","session_id":"sess-1"}}"#
        )
    };
    let old = adapter.hub.begin_child();
    adapter.hub.retire_child(old);
    let new = adapter.hub.begin_child();
    adapter.hub.ingest_line_of(old, &status("dontAsk"));
    assert!(mode_events(&drain_events(&adapter)).is_empty(), "the retired child's frame is dropped");
    adapter.hub.ingest_line_of(new, &status("dontAsk"));
    assert_eq!(
        mode_events(&drain_events(&adapter)),
        vec![("sess-1".to_owned(), PermissionMode::DenyUnmatched)],
        "the current child's frame folds"
    );
}

/// After a lost child, the held session resumes on the next turn: the
/// revive launch is a `--resume` carrying the recorded model and
/// effort. A session the adapter does not hold revives nothing.
#[test]
fn a_lost_child_revives_with_resume_on_the_next_turn() {
    let adapter = ClaudeCodeAdapter::new("claude-must-never-spawn");
    adapter.attach_session_for_tests("sess-1");
    adapter.hub.settings().model = Some("sonnet".into());
    adapter.hub.settings().effort = Some("high".into());
    assert!(adapter.revive_launch("sess-1").is_none(), "never spawned, never lost");
    let epoch = adapter.hub.begin_child();
    adapter.hub.ingest_end_of_stream(epoch, "gone");
    let launch = adapter.revive_launch("sess-1").expect("a lost child: a revive is due");
    let at = launch.argv.iter().position(|arg| arg == "--resume").expect("resume flag");
    assert_eq!(launch.argv[at + 1], "sess-1");
    assert_eq!(launch.model.as_deref(), Some("sonnet"));
    assert_eq!(launch.effort.as_deref(), Some("high"));
    assert!(adapter.revive_launch("sess-2").is_none(), "not this adapter's session");
    // The submit attempts the revive and fails loudly (the program does
    // not exist), never writing into a dead stdin.
    let error = adapter
        .dispatch(Command::SubmitInput {
            request_id: "r-1".into(),
            session_id: "sess-1".into(),
            parts: vec![provider::SubmissionPart::Text("again".into())],
            display_text: None,
            effort: Some("high".into()),
        })
        .expect_err("the revive cannot spawn here");
    assert!(
        matches!(&error, ProviderError::Unavailable { reason } if reason.contains("respawn")),
        "the revive was attempted: {error:?}"
    );
}

/// The interrupt fixture (`fixtures/claude-code/interrupt.jsonl`): a
/// live turn's frames, the child's `control_response` to the host's
/// `interrupt` (id `REQUEST_ID`), and the `result` that ends the turn.
fn interrupt_fixture() -> Vec<String> {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../fixtures/claude-code/interrupt.jsonl");
    std::fs::read_to_string(path).expect("fixture").lines().map(str::to_owned).collect()
}

/// An adapter holding the fixture's session with its turn open.
fn adapter_mid_turn() -> (ClaudeCodeAdapter, Vec<String>) {
    let lines = interrupt_fixture();
    let adapter = ClaudeCodeAdapter::new("claude-must-never-spawn");
    adapter.fold.lock().expect("fold mutex").set_live(true);
    adapter.attach_session_for_tests("704fd676-d199-410c-a1d2-03bf3efd46d9");
    for line in &lines[..lines.len() - 2] {
        adapter.ingest_child_line(line);
    }
    assert!(adapter.fold.lock().expect("fold mutex").has_live_turn(), "setup: the turn is open");
    (adapter, lines)
}

fn stop(adapter: &ClaudeCodeAdapter) -> Result<Ack, ProviderError> {
    adapter.dispatch(Command::InterruptTurn {
        request_id: "i-1".into(),
        session_id: "704fd676-d199-410c-a1d2-03bf3efd46d9".into(),
        turn: None,
        retract: false,
    })
}

/// Stop sends the protocol's `interrupt`; the child
/// answers and ends the turn, which settles Interrupted (not Failed),
/// and the child is kept.
#[test]
fn stop_interrupts_through_the_control_protocol() {
    let (mut adapter, lines) = adapter_mid_turn();
    adapter.set_interrupt_grace(std::time::Duration::from_secs(5));
    let adapter = std::sync::Arc::new(adapter);
    let _ = drain_events(&adapter);
    let child = {
        let adapter = adapter.clone();
        std::thread::spawn(move || {
            // The child answers the request it was sent, then ends the turn.
            let request_id = loop {
                let sent = adapter.sent_control.lock().expect("sent").clone();
                if let Some(line) = sent.iter().find(|line| line.contains("\"interrupt\"")) {
                    let value: serde_json::Value = serde_json::from_str(line).expect("json");
                    break value["request_id"].as_str().expect("id").to_owned();
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            };
            adapter.ingest_child_line(&lines[lines.len() - 2].replace("REQUEST_ID", &request_id));
            adapter.ingest_child_line(&lines[lines.len() - 1]);
        })
    };
    assert_eq!(stop(&adapter).expect("Stop is accepted"), Ack::Accepted);
    child.join().expect("child thread");
    assert!(!adapter.fold.lock().expect("fold mutex").has_live_turn(), "the turn ended");
    assert!(!adapter.hub.child_lost.load(std::sync::atomic::Ordering::SeqCst), "the child is kept");
    let events = drain_events(&adapter);
    assert!(
        events.iter().any(|event| matches!(event, ProviderEvent::TurnSettled { outcome: provider::facts::TurnOutcome::Interrupted, .. })),
        "settled Interrupted: {events:?}"
    );
    assert!(
        !events.iter().any(|event| matches!(event, ProviderEvent::TurnSettled { outcome: provider::facts::TurnOutcome::Failed { .. }, .. })),
        "never Failed: {events:?}"
    );
}

#[test]
fn stop_keeps_the_child_after_its_target_settles_with_other_work_waiting() {
    for next_started in [false, true] {
        let (mut adapter, frames) = adapter_mid_turn();
        adapter.set_interrupt_grace(std::time::Duration::from_millis(100));
        let adapter = Arc::new(adapter);
        let session = adapter.fold.lock().unwrap().session_id().unwrap().to_owned();
        {
            let mut fold = adapter.fold.lock().unwrap();
            fold.note_submission("target");
            fold.note_submission("following");
        }
        let worker = {
            let adapter = adapter.clone();
            std::thread::spawn(move || stop(&adapter))
        };
        assert!(child::testing::wait_until(|| adapter.sent_control_lines().iter().any(|line| line.contains("\"interrupt\""))));
        adapter.ingest_child_line(frames.last().unwrap());
        if next_started {
            adapter.ingest_child_line(&serde_json::json!({"type":"assistant","session_id":session,
                "message":{"id":"following-turn","role":"assistant","content":[{"type":"text","text":"still here"}]}}).to_string());
        }
        worker.join().unwrap().expect("Stop");
        assert!(!adapter.hub.child_lost.load(std::sync::atomic::Ordering::SeqCst), "Stop retired the following turn");
        assert!(adapter.fold.lock().unwrap().turn_open());
    }
}

/// the fallback: a child that does not end the turn within
/// the grace is ended; the turn closes Interrupted with no error card
/// and no lost-connection report, and the next send resumes.
#[test]
fn stop_ends_the_child_when_the_interrupt_is_not_honoured() {
    let (mut adapter, _) = adapter_mid_turn();
    adapter.set_interrupt_grace(std::time::Duration::from_millis(60));
    let _ = drain_events(&adapter);
    assert_eq!(stop(&adapter).expect("Stop is accepted"), Ack::Accepted);
    assert!(
        adapter.sent_control.lock().expect("sent").iter().any(|line| line.contains("\"interrupt\"")),
        "the interrupt was asked for first"
    );
    assert!(!adapter.fold.lock().expect("fold mutex").has_live_turn(), "the turn is closed");
    let events = drain_events(&adapter);
    let finished = events.iter().any(|event| matches!(event, ProviderEvent::Deltas { deltas, .. } if deltas.iter().any(|d| matches!(d, Delta::TurnFinished { .. }))));
    assert!(finished, "the open turn finished: {events:?}");
    assert!(
        events.iter().any(|event| matches!(event, ProviderEvent::TurnSettled { outcome: provider::facts::TurnOutcome::Interrupted, .. })),
        "settled Interrupted: {events:?}"
    );
    assert!(!events.iter().any(|event| matches!(event, ProviderEvent::ConnectionLost { .. })), "not a loss: {events:?}");
    let carded = events.iter().any(|event| {
        let ProviderEvent::Deltas { deltas, .. } = event else { return false };
        deltas.iter().any(|delta| match delta {
            Delta::BlockAdded { block, .. } | Delta::BlockUpdated { block, .. } => match block {
                aui_protocol::Block::Error { .. } => true,
                aui_protocol::Block::Generic { kind, .. } => kind == "claude-child-exited",
                _ => false,
            },
            _ => false,
        })
    });
    assert!(!carded, "no child-exited card for the person's own stop");
    assert!(
        adapter.revive_launch("704fd676-d199-410c-a1d2-03bf3efd46d9").is_some(),
        "the next send resumes the session"
    );
}

/// a fold that panics on the pump ends the session like
/// a lost child — the open turn closes, ConnectionLost is reported —
/// instead of reading Working forever, and the poisoned lock is usable.
#[test]
fn a_panicking_fold_ends_the_session_cleanly() {
    let (adapter, lines) = adapter_mid_turn();
    let _ = drain_events(&adapter);
    let epoch = adapter.hub.begin_child();
    let mut feed = lines[..2].join("\n");
    feed.push('\n');
    feed.push_str(crate::controls::TEST_PANIC_LINE);
    feed.push('\n');
    // The turn opened before this child; reopen it on this epoch.
    let pump = crate::child::test_pump(std::io::Cursor::new(feed.into_bytes()), &adapter.hub, epoch)
        .expect("pump");
    pump.join().expect("the pump thread ends without panicking");
    assert!(adapter.fold.lock().is_ok(), "the poison is cleared");
    let events = drain_events(&adapter);
    assert!(
        events.iter().any(|event| matches!(event, ProviderEvent::ConnectionLost { reason } if reason.contains("internal error"))),
        "the session ends as a lost connection: {events:?}"
    );
    assert!(!adapter.fold.lock().expect("fold").has_live_turn(), "no turn is left Working");
    assert!(
        adapter.revive_launch("704fd676-d199-410c-a1d2-03bf3efd46d9").is_some(),
        "the next send revives the session"
    );
}

/// Stop with nothing running is a no-op, not an error.
#[test]
fn stop_with_no_turn_running_does_nothing() {
    let adapter = ClaudeCodeAdapter::new("claude-must-never-spawn");
    adapter.attach_session_for_tests("704fd676-d199-410c-a1d2-03bf3efd46d9");
    assert_eq!(stop(&adapter).expect("accepted"), Ack::Accepted);
    assert!(adapter.sent_control.lock().expect("sent").is_empty(), "nothing to interrupt");
}

/// A scratch dir unique to one test: removed first, created empty.
fn scratch_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("cc-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch dir");
    dir.canonicalize().expect("canonical scratch dir")
}

/// docs/90 4.6: every spawn — strict or opted in, open or relaunch —
/// carries the servers the person added as one more `--mcp-config`
/// beside the bridge's, once; the file names each value only as a
/// `${BAAZ_MCP_…}` reference (the fixture stdio server, no network, and
/// an HTTP endpoint), each launch holds the server-specific values,
/// and no file under the config dir nor any argv holds a value.
#[test]
fn added_servers_ride_every_spawn_with_values_scoped_to_each_server() {
    use provider::added_mcp::{server, AddedMcp, StoredTransport};
    let root = scratch_dir("added-mcp");
    let mcp_dir = root.join("support").join("mcp");
    let adapter = ClaudeCodeAdapter::new("claude-must-never-spawn").with_config_dir(root.join("home"));
    adapter.set_terminal_relay(TerminalRelay {
        bridge: PathBuf::from("/tmp/baaz/bin/mcp-bridge"),
        socket: PathBuf::from("/tmp/baaz/run/terminal-9.sock"),
        config_dir: mcp_dir.clone(),
    });
    let echo = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/mcp/echo_server.py");
    let echo_args = vec![echo.to_string_lossy().into_owned()];
    adapter.set_added_mcp(AddedMcp {
        servers: vec![
            server(0, "echo", StoredTransport::Stdio { command: "python3", args: &echo_args }, vec![("ECHO_TOKEN".into(), "claude-stdio-s3cret".into())]),
            server(1, "web", StoredTransport::Http { url: "https://mcp.example.test/v1" }, vec![("Authorization".into(), "Bearer claude-http-s3cret".into())]),
        ],
    });
    let configs = |argv: &[String]| -> Vec<String> { argv.windows(2).filter(|pair| pair[0] == "--mcp-config").map(|pair| pair[1].clone()).collect() };
    for use_own in [false, true] {
        adapter.set_use_own_mcp(use_own);
        let open = adapter.launch_for_open("req-added", Some("/work"), None).expect("open");
        for spawned in [adapter.with_session_settings(open.clone()), adapter.with_session_settings(adapter.with_session_settings(open))] {
            let files = configs(&spawned.argv);
            assert_eq!(files.len(), 2, "the bridge's and the added file, once each: {:?}", spawned.argv);
            assert!(files[1].ends_with("req-added-added.json"), "{files:?}");
            assert_eq!(spawned.argv.contains(&"--strict-mcp-config".to_owned()), !use_own, "strict stays as the switch says");
            assert!(!spawned.argv.iter().any(|arg| arg.contains("s3cret")), "no value on the argv: {:?}", spawned.argv);
            let file: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&files[1]).expect("added file")).expect("json");
            assert_eq!(file["mcpServers"]["echo"]["type"], "stdio");
            // docs/90 11.8: every server's carriers are gone
            // before it starts; its own value is in its own `env`.
            let script = "unset BAAZ_MCP_0_E0 BAAZ_MCP_1_H0; exec \"$0\" \"$@\"";
            assert_eq!(file["mcpServers"]["echo"]["command"], "/bin/sh");
            assert_eq!(file["mcpServers"]["echo"]["args"], serde_json::json!(["-c", script, "python3", echo_args[0]]));
            let dump = root.join("echo-env.txt");
            let ran = std::process::Command::new("/bin/sh")
                .args(["-c", script, "/bin/sh", "-c", "env > \"$DUMP\""])
                .envs([("DUMP", dump.to_string_lossy().as_ref()), ("ECHO_TOKEN", "claude-stdio-s3cret"), ("BAAZ_MCP_0_E0", "claude-stdio-s3cret"), ("BAAZ_MCP_1_H0", "Bearer claude-http-s3cret")])
                .status()
                .expect("sh runs");
            let seen = std::fs::read_to_string(&dump).expect("dumped");
            assert!(ran.success() && seen.contains("ECHO_TOKEN=claude-stdio-s3cret") && !seen.contains("BAAZ_MCP_") && !seen.contains("http-s3cret"), "{seen}");
            assert_eq!(file["mcpServers"]["echo"]["env"]["ECHO_TOKEN"], "${BAAZ_MCP_0_E0}");
            assert_eq!(file["mcpServers"]["web"]["type"], "http");
            assert_eq!(file["mcpServers"]["web"]["headers"]["Authorization"], "${BAAZ_MCP_1_H0}");
            assert!(!spawned.env.iter().any(|(key, _)| key.starts_with("BAAZ_MCP_")));
            let (_, added) = spawned.added_mcp.as_ref().expect("private configuration");
            assert_eq!(added.child_env(), [
                ("BAAZ_MCP_0_E0".to_owned(), "claude-stdio-s3cret".to_owned()),
                ("BAAZ_MCP_1_H0".to_owned(), "Bearer claude-http-s3cret".to_owned()),
            ]);
        }
    }
    // An effort-swap relaunch of a launch that carries only the added
    // file still gains the bridge.
    adapter.set_use_own_mcp(false);
    adapter.attach_session_for_tests("req-added");
    let carried = adapter.with_session_settings(argv::argv_for_resume("req-added", None, None, None));
    let (relaunch, _) = adapter.relaunch_launch(&carried).expect("built");
    let files = configs(&relaunch.argv);
    assert!(files.iter().any(|file| file.ends_with("req-added.json")), "the bridge rides the relaunch: {files:?}");
    // Nothing under <support>/mcp holds a value.
    for entry in std::fs::read_dir(&mcp_dir).expect("mcp dir").flatten() {
        let text = std::fs::read_to_string(entry.path()).expect("readable");
        assert!(!text.contains("s3cret"), "{} holds a value: {text}", entry.path().display());
    }
    // Nothing added: no file, no variable.
    adapter.set_added_mcp(AddedMcp::default());
    let bare = adapter.with_session_settings(adapter.launch_for_open("req-none", None, None).expect("open"));
    assert_eq!(configs(&bare.argv).len(), 1, "{:?}", bare.argv);
    assert!(!bare.env.iter().any(|(key, _)| key.starts_with("BAAZ_MCP_")));
}

/// with "Use my own MCP servers" on, every launch — the
/// open, a resume, and a relaunch that resumes — carries the person's
/// own servers (from a fixture `~/.claude.json`, never the real one) as
/// a second `--mcp-config` beside the bridge's, once; off, or with no
/// source, nothing of theirs rides and the bridge is never lost.
#[test]
fn the_own_servers_switch_passes_the_persons_servers_on_every_launch() {
    let root = scratch_dir("own-mcp");
    let owner = root.join("owner-home");
    std::fs::create_dir_all(&owner).expect("owner home");
    std::fs::write(owner.join(".claude.json"), include_str!("../../../fixtures/claude-code/mcp-claude.json")).expect("fixture");
    let adapter = ClaudeCodeAdapter::new("claude-must-never-spawn");
    adapter.set_terminal_relay(TerminalRelay {
        bridge: PathBuf::from("/tmp/baaz/bin/mcp-bridge"),
        socket: PathBuf::from("/tmp/baaz/run/terminal-9.sock"),
        config_dir: root.join("mcp"),
    });
    adapter.set_owner_mcp_source(Some(owner.join(".claude.json")));
    let configs = |argv: &[String]| -> Vec<String> {
        argv.windows(2).filter(|pair| pair[0] == "--mcp-config").map(|pair| pair[1].clone()).collect()
    };
    // Off: the bridge alone, strict.
    let open = adapter.launch_for_open("req-1", Some("/work"), None).expect("open");
    assert_eq!(configs(&open.argv).len(), 1, "off: the bridge alone: {:?}", open.argv);
    assert!(open.argv.contains(&"--strict-mcp-config".to_owned()));
    // On: the bridge and the person's servers, no strict.
    adapter.set_use_own_mcp(true);
    let open = adapter.launch_for_open("req-1", Some("/work"), None).expect("open");
    let files = configs(&open.argv);
    assert_eq!(files.len(), 2, "bridge plus own: {:?}", open.argv);
    assert!(!open.argv.contains(&"--strict-mcp-config".to_owned()));
    let own: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&files[1]).expect("own file")).expect("json");
    let mut names: Vec<&String> = own["mcpServers"].as_object().expect("servers").keys().collect();
    names.sort();
    assert_eq!(names, ["filesystem", "linear", "local-only"], "user scope plus /work's local scope, never baaz");
    // A resume carries it too.
    let resume = adapter.launch_for_resume("req-1").expect("resume");
    assert_eq!(configs(&resume.argv).len(), 2, "resume: {:?}", resume.argv);
    // A relaunch built without any config gains the bridge and the
    // person's file, once each.
    adapter.attach_session_for_tests("req-1");
    let bare = argv::argv_for_resume("req-1", None, None, None);
    let (relaunch, _) = adapter.relaunch_launch(&bare).expect("built");
    let files = configs(&relaunch.argv);
    assert_eq!(files.len(), 2, "relaunch: bridge plus own: {:?}", relaunch.argv);
    assert!(files.iter().any(|f| f.ends_with("req-1.json")) && files.iter().any(|f| f.ends_with("req-1-own.json")));
    let (again, _) = adapter.relaunch_launch(&relaunch).expect("built");
    assert_eq!(configs(&again.argv).len(), 2, "never twice: {:?}", again.argv);
    // No source (an adapter the factory did not set up): nothing read.
    adapter.set_owner_mcp_source(None);
    let open = adapter.launch_for_open("req-2", Some("/work"), None).expect("open");
    assert_eq!(configs(&open.argv).len(), 1, "no source, no file: {:?}", open.argv);
    let _ = std::fs::remove_dir_all(&root);
}

/// THE 2026-10-17 EXIT. A draft launched Read-only (`--settings`
/// layer), switched to another mode before its first turn, owes a
/// relaunch — and the CLI has stored nothing yet, so `--resume` exits
/// "No conversation found with session ID" before the turn. The
/// relaunch opens the session fresh under its own id, in its
/// workspace; once a transcript exists it resumes, still in the
/// workspace.
#[test]
fn a_relaunch_before_the_first_turn_opens_fresh_instead_of_resuming() {
    let root = scratch_dir("fresh-relaunch");
    let (config, work) = (root.join("home"), root.join("work"));
    std::fs::create_dir_all(&work).expect("workspace");
    let adapter = ClaudeCodeAdapter::new("claude-must-never-spawn").with_config_dir(config.clone());
    adapter.attach_session_for_tests("sess-1");
    *adapter.workspace.lock().expect("workspace mutex") = Some(work.clone());
    let open = argv::argv_for_open("sess-1", Some(&work.to_string_lossy()), None, None, None);
    adapter.note_launch_mode(&argv::with_permission_mode(open, Some(PermissionMode::DenyUnmatched)));
    pick(&adapter, PermissionMode::PromptUnmatched);
    let owed = adapter.take_mode_relaunch("sess-1").expect("leaving launched Read-only relaunches");
    assert!(owed.argv.contains(&"--resume".to_owned()), "built as a resume: {:?}", owed.argv);
    let (fresh, _) = adapter.relaunch_launch(&owed).expect("built");
    assert!(!fresh.argv.contains(&"--resume".to_owned()), "never --resume a session never stored: {:?}", fresh.argv);
    let at = fresh.argv.iter().position(|arg| arg == "--session-id").expect("--session-id");
    assert_eq!(fresh.argv[at + 1], "sess-1", "the same id the open minted");
    assert_eq!(fresh.cwd.as_deref(), Some(work.to_string_lossy().as_ref()));
    let at = fresh.argv.iter().position(|arg| arg == "--permission-mode").expect("mode flag");
    assert_eq!(fresh.argv[at + 1], "manual");
    assert!(!argv::carries_read_only_settings(&fresh));

    // The first turn stored the transcript: a later relaunch resumes it.
    let slug = config.join("projects").join(history::slug_for_cwd(&work));
    std::fs::create_dir_all(&slug).expect("slug dir");
    std::fs::write(slug.join("sess-1.jsonl"), "{}\n").expect("transcript");
    let (resumed, _) = adapter.relaunch_launch(&owed).expect("built");
    let at = resumed.argv.iter().position(|arg| arg == "--resume").expect("--resume once stored");
    assert_eq!(resumed.argv[at + 1], "sess-1");
    assert!(!resumed.argv.contains(&"--session-id".to_owned()));
    assert_eq!(resumed.cwd.as_deref(), Some(work.to_string_lossy().as_ref()));
    let _ = std::fs::remove_dir_all(&root);
}

/// No launch carries `--permission-mode auto` on a model without Auto:
/// the launch's own `--model`, else the recorded pick, decides — by
/// its catalog row when one is known, by the Haiku family before —
/// and the launch goes out in Ask with the notice saying why.
#[test]
fn auto_never_launches_on_a_model_without_it() {
    let adapter = ClaudeCodeAdapter::new("claude-must-never-spawn");
    adapter.attach_session_for_tests("sess-1");
    let auto = |model: Option<&str>| {
        argv::with_permission_mode(
            argv::argv_for_open("sess-1", None, model, None, None),
            Some(PermissionMode::OnRequest),
        )
    };
    let mode_of = |launch: &SessionLaunch| {
        let at = launch.argv.iter().position(|arg| arg == "--permission-mode").expect("mode flag");
        launch.argv[at + 1].clone()
    };
    let (kept, notice) = adapter.launch_off_unsupported_auto(auto(Some("sonnet")));
    assert_eq!((mode_of(&kept).as_str(), notice), ("auto", None), "Sonnet keeps Auto");
    let (kept, notice) = adapter.launch_off_unsupported_auto(auto(None));
    assert_eq!((mode_of(&kept).as_str(), notice), ("auto", None), "the CLI's default keeps Auto");
    for model in ["haiku", "claude-haiku-4-5-20251001"] {
        let (asked, notice) = adapter.launch_off_unsupported_auto(auto(Some(model)));
        assert_eq!(mode_of(&asked), "manual", "{model}: {:?}", asked.argv);
        assert_eq!(asked.permission_mode, Some(PermissionMode::PromptUnmatched));
        assert_eq!(
            notice.as_deref(),
            Some("Auto is not available for Haiku; Claude Code will ask before acting.")
        );
    }
    // No `--model` on the launch: the recorded pick (a remembered
    // model sent with `set_model`) decides — the mode relaunch above
    // went out `--model haiku --permission-mode auto` live.
    adapter.hub.settings().model = Some("haiku".into());
    let (asked, _) = adapter.launch_off_unsupported_auto(auto(None));
    assert_eq!(mode_of(&asked), "manual");
    assert_eq!(adapter.hub.settings().requested_mode, Some(PermissionMode::PromptUnmatched));
    let (relaunch, notice) = adapter
        .relaunch_launch(&argv::with_permission_mode(
            argv::argv_for_resume("sess-1", Some("haiku"), None, None),
            Some(PermissionMode::OnRequest),
        ))
        .expect("built");
    assert_eq!(mode_of(&relaunch), "manual", "{:?}", relaunch.argv);
    assert!(notice.is_some());
    // Once the catalog is folded, its rows speak: Sonnet's says Auto.
    fold_catalog(&adapter);
    adapter.hub.settings().model = Some("sonnet".into());
    let (kept, _) = adapter.launch_off_unsupported_auto(auto(None));
    assert_eq!(mode_of(&kept), "auto");
}

/// A confirmed switch onto Haiku while in Auto leaves for Ask even
/// before the child's catalog answered — the draft-open case, where
/// the remembered model's `set_model` goes out at the landing, ahead
/// of the `initialize` answer.
#[test]
fn a_confirmed_haiku_switch_leaves_auto_without_a_catalog() {
    let adapter = ClaudeCodeAdapter::new("claude-must-never-spawn");
    adapter.attach_session_for_tests("sess-1");
    adapter.fold.lock().expect("fold mutex").set_session_id("sess-1");
    adapter.fold.lock().expect("fold mutex").note_permission_mode(PermissionMode::OnRequest);
    adapter
        .dispatch(Command::SelectModel {
            request_id: "r-1".into(),
            session_id: "sess-1".into(),
            model: "haiku".into(),
            model_provider: None,
        })
        .expect("a pick lands");
    adapter.ingest_child_line(&success_line(&pending_id(&adapter)));
    let _ = adapter.dispatch(Command::ListModels { session: None });
    let modes: Vec<String> =
        adapter.sent_control_lines().into_iter().filter(|line| line.contains("set_permission_mode")).collect();
    assert_eq!(modes.len(), 1, "{modes:?}");
    assert!(modes[0].contains("\"manual\""), "{modes:?}");
    let cards = control_notices(&drain_events(&adapter));
    assert!(cards.iter().any(|(kind, _)| *kind == ControlNoticeKind::LeftAuto), "{cards:?}");
}

/// The fake child for the exit path: `/bin/sh` printing what the CLI
/// prints on stderr, then exiting before any turn. The lost-connection
/// reason quotes it; a child that exits silently keeps the plain one.
#[test]
fn a_child_exit_names_the_clis_stderr_reason() {
    for (script, expected) in [
        (
            "echo 'No conversation found with session ID: sess-1' >&2; exit 1",
            "the Claude Code process exited: No conversation found with session ID: sess-1; send again to resume the session"
                .to_owned(),
        ),
        ("exit 0", crate::child::CHILD_EXITED_REASON.to_owned()),
    ] {
        let adapter = ClaudeCodeAdapter::new("claude-must-never-spawn");
        let launch = SessionLaunch {
            argv: vec!["-c".into(), script.into()],
            cwd: None,
            session_id: "sess-1".into(),
            model: None,
            effort: None,
            permission_mode: None,
            added_mcp: None,
            env: Vec::new(),
        };
        let _child = crate::child::RunningChild::spawn_in_owner_home("/bin/sh", &launch, &adapter.hub).expect("sh runs");
        let events = adapter.events();
        let lost = loop {
            match events.recv_timeout(std::time::Duration::from_secs(5)).expect("the exit is reported") {
                ProviderEvent::ConnectionLost { reason } => break reason,
                _ => continue,
            }
        };
        assert_eq!(lost, expected, "{script}");
    }
}

/// THE KILLED CHILD. A stand-in child SIGKILLed under a
/// live session: the adapter reports the connection lost, and nothing
/// it holds stays locked — a send right after is answered at once, and
/// the hang-up returns promptly.
#[test]
fn a_killed_child_is_reported_lost_and_holds_no_lock() {
    let adapter = ClaudeCodeAdapter::new("claude-must-never-spawn");
    adapter.attach_session_for_tests("sess-1");
    let launch = SessionLaunch {
        argv: vec!["-c".into(), "echo $$ >&2; exec cat".into()],
        cwd: None,
        session_id: "sess-1".into(),
        model: None,
        effort: None,
        permission_mode: None,
        added_mcp: None,
        env: Vec::new(),
    };
    let child = crate::child::RunningChild::spawn_in_owner_home("/bin/sh", &launch, &adapter.hub).expect("sh runs");
    *adapter.child.lock().expect("child mutex") = Some(Arc::new(child));
    let pid = {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            if let Some(pid) = adapter.hub.stderr.lines().first().and_then(|line| line.trim().parse::<i32>().ok()) {
                break pid;
            }
            assert!(std::time::Instant::now() < deadline, "the stand-in never said its pid");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    };
    let events = adapter.events();
    // SAFETY: SIGKILL to the stand-in this test just spawned.
    unsafe { libc::kill(pid, libc::SIGKILL) };
    loop {
        match events.recv_timeout(std::time::Duration::from_secs(5)).expect("the loss is reported") {
            ProviderEvent::ConnectionLost { .. } => break,
            _ => continue,
        }
    }
    let started = std::time::Instant::now();
    let _ = adapter.dispatch(Command::SubmitInput {
        request_id: "t-1".into(),
        session_id: "sess-1".into(),
        parts: vec![provider::SubmissionPart::Text("still there?".into())],
        display_text: None,
        effort: None,
    });
    assert!(started.elapsed() < std::time::Duration::from_secs(5), "the send was answered, not stuck");
    let started = std::time::Instant::now();
    adapter.shutdown();
    assert!(started.elapsed() < std::time::Duration::from_secs(2), "the hang-up returned");
}

/// The person's message is on screen from the submit, not from the
/// CLI's echo: a child that never echoes (it died) still leaves it, the
/// echo that does come adds no second bubble, and a submit with no
/// child to take it is refused before any bubble goes up.
#[test]
fn the_sent_message_bubbles_on_the_submit() {
    use aui_protocol::{Delta, Turn};
    let user_turns = |events: &[ProviderEvent]| -> Vec<(String, String)> {
        events
            .iter()
            .flat_map(|event| match event {
                ProviderEvent::Deltas { deltas, .. } => deltas.clone(),
                _ => Vec::new(),
            })
            .filter_map(|delta| match delta {
                Delta::TurnStarted { turn: Turn::User { id, text, .. } } => Some((id, text)),
                _ => None,
            })
            .collect()
    };
    let removed = |events: &[ProviderEvent]| -> Vec<String> {
        events
            .iter()
            .flat_map(|event| match event {
                ProviderEvent::Deltas { deltas, .. } => deltas.clone(),
                _ => Vec::new(),
            })
            .filter_map(|delta| match delta {
                Delta::TurnRemoved { turn_id } => Some(turn_id),
                _ => None,
            })
            .collect()
    };
    let submit = |adapter: &ClaudeCodeAdapter| {
        adapter.dispatch(Command::SubmitInput {
            request_id: "t-1".into(),
            session_id: "sess-1".into(),
            parts: vec![provider::SubmissionPart::Text("say HI".into())],
            display_text: None,
            effort: None,
        })
    };

    // No child to take it: refused before any bubble goes up, so there
    // is nothing to take back down (3.1 review fixes: the writer is
    // checked under the fold lock before the bubble is drawn).
    let adapter = ClaudeCodeAdapter::new("claude-must-never-spawn");
    adapter.attach_session_for_tests("sess-1");
    submit(&adapter).expect_err("no child");
    let events = drain_events(&adapter);
    assert!(user_turns(&events).is_empty(), "{events:?}");
    assert!(removed(&events).is_empty(), "{events:?}");

    // `cat` echoes the line back exactly as `--replay-user-messages`
    // does, uuid and all — it folds as the echo — so one bubble, from
    // the submit.
    assert!(matches!(
        frame::decode_line(&argv::user_content_line("say HI", &[], Some("u-1"))),
        Ok(frame::Frame::UserText { uuid, .. }) if uuid == "u-1"
    ));
    let adapter = ClaudeCodeAdapter::new("claude-must-never-spawn");
    adapter.attach_session_for_tests("sess-1");
    adapter.fold.lock().expect("fold mutex").set_session_id("sess-1");
    let launch = SessionLaunch {
        argv: Vec::new(),
        cwd: None,
        session_id: "sess-1".into(),
        model: None,
        effort: None,
        permission_mode: None,
        added_mcp: None,
        env: Vec::new(),
    };
    let cat = crate::child::RunningChild::spawn_in_owner_home("/bin/cat", &launch, &adapter.hub).expect("cat runs");
    *adapter.child.lock().expect("child mutex") = Some(Arc::new(cat));
    let events = adapter.events();
    submit(&adapter).expect("cat takes the line");
    let first = events.recv_timeout(std::time::Duration::from_secs(5)).expect("the bubble");
    let shown = user_turns(std::slice::from_ref(&first));
    assert_eq!(shown.len(), 1, "the submit's own event is the bubble: {first:?}");
    let echoed = adapter.fold.lock().expect("fold mutex").has_submissions();
    assert!(echoed, "still waiting on its turn");
    // Let the echo fold, then hang up.
    std::thread::sleep(std::time::Duration::from_millis(300));
    adapter.shutdown();
    let mut rest = Vec::new();
    while let Ok(event) = events.try_recv() {
        rest.push(event);
    }
    assert!(user_turns(&rest).is_empty(), "the echo adds no second bubble: {rest:?}");
    assert!(removed(&rest).is_empty());
}
