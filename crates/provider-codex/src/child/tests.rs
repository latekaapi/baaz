#[test]
fn a_resume_answer_names_the_thread_cwd() {
    let fixture = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../fixtures/codex/resume.jsonl"));
    let cwd = fixture
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter_map(|line| line.get("frame").and_then(|frame| frame.get("result")).cloned())
        .find_map(|result| resume_cwd(&result));
    assert_eq!(cwd.as_deref(), Some("/tmp/codex-resume-work"), "the live resume answer carries thread.cwd");
    assert_eq!(resume_cwd(&serde_json::json!({"thread": {"cwd": ""}})), None);
}

use super::*;
use crate::frame::{decode_envelope, Direction};
use crossbeam_channel::unbounded;

fn envelopes(name: &str) -> Vec<(Direction, Value)> {
    let path = format!("{}/../../fixtures/codex/{name}", env!("CARGO_MANIFEST_DIR"));
    std::fs::read_to_string(path)
        .expect("fixture reads")
        .lines()
        .map(|line| {
            let value: Value = serde_json::from_str(line).expect("fixture is JSON");
            let dir = match value.get("_dir").and_then(Value::as_str) {
                Some("client->server") => Direction::ClientToServer,
                Some("server->client") => Direction::ServerToClient,
                other => panic!("bad _dir: {other:?}"),
            };
            (dir, value.get("frame").cloned().expect("envelope has frame"))
        })
        .collect()
}

fn client_frame(frames: &[(Direction, Value)], method: &str) -> Value {
    frames
        .iter()
        .find(|(dir, frame)| {
            *dir == Direction::ClientToServer
                && frame.get("method").and_then(Value::as_str) == Some(method)
        })
        .map(|(_, frame)| frame.clone())
        .unwrap_or_else(|| panic!("no client frame for {method}"))
}

#[test]
fn default_after_a_pick_resets_to_the_model_default() {
    // A pick rides as itself unless the thread already holds it.
    assert_eq!(turn_effort(Some("high"), None, Some("medium")).as_deref(), Some("high"));
    assert_eq!(turn_effort(Some("low"), Some("high"), Some("medium")).as_deref(), Some("low"));
    assert_eq!(turn_effort(Some("high"), Some("high"), Some("medium")), None, "held: docs/88 C.6");
    assert_eq!(turn_effort(Some("medium"), None, Some("medium")), None, "the model's default, nothing standing");
    assert_eq!(turn_effort(Some("medium"), None, None).as_deref(), Some("medium"), "an unknown default is sent");
    // Default with nothing standing omits the key: the old shape.
    assert_eq!(turn_effort(None, None, Some("medium")), None);
    assert_eq!(turn_effort(Some(""), None, Some("medium")), None);
    // Default after a pick: the override would persist ("this turn and
    // subsequent turns"), so the model's default is sent explicitly.
    assert_eq!(turn_effort(None, Some("high"), Some("medium")).as_deref(), Some("medium"));
    // An unknown default is never guessed.
    assert_eq!(turn_effort(None, Some("high"), None), None);
    // The frame carries the reset level as an ordinary `effort`.
    let frame = turn_start_request(3, "t", "m", "hi", turn_effort(None, Some("high"), Some("medium")).as_deref(), None);
    assert_eq!(frame["params"]["effort"], json!("medium"));
}

#[test]
fn an_image_rides_a_turn_and_a_steer_by_value() {
    let url = "data:image/png;base64,QUJD".to_owned();
    let mut turn = turn_start_request(3, "t", "m", "look", None, None);
    with_images(&mut turn, std::slice::from_ref(&url));
    assert_eq!(turn["params"]["input"], json!([{"type": "text", "text": "look"}, {"type": "image", "url": url}]));
    let mut alone = turn_steer_request(4, "t", "u", "");
    with_images(&mut alone, std::slice::from_ref(&url));
    assert_eq!(alone["params"]["input"], json!([{"type": "image", "url": url}]));
    let mut plain = turn_start_request(3, "t", "m", "", None, None);
    with_images(&mut plain, &[]);
    assert_eq!(plain, turn_start_request(3, "t", "m", "", None, None));
}

#[test]
fn turn_start_carries_the_effort_when_set_and_omits_it_when_not() {
    // The schema shape (`TurnStartParams` admits `effort`): a set level
    // rides `turn/start` for that turn, and Default omits the key —
    // byte-identical to the pre-effort frame the fixture recorded.
    let with = turn_start_request(3, "thread-1", "gpt-5.6-sol", "hi", Some("high"), None);
    let params = with.get("params").expect("turn/start has params");
    assert_eq!(
        params.get("effort").and_then(Value::as_str),
        Some("high"),
        "the level rides the turn: {params}"
    );
    assert_eq!(
        with.get("params"),
        Some(&json!({
            "threadId": "thread-1",
            "model": "gpt-5.6-sol",
            "input": [{"type": "text", "text": "hi"}],
            "effort": "high",
        }))
    );
    let without = turn_start_request(3, "thread-1", "gpt-5.6-sol", "hi", None, None);
    let params = without.get("params").expect("turn/start has params");
    assert!(
        params.get("effort").is_none(),
        "Default omits the key: {params}"
    );
}

#[test]
fn handshake_matches_basic_fixture_with_explicit_models() {
    // No process is spawned here: the builders below produce the same
    // frames the live probe recorded, and the assertions pin §2 —
    // thread/start and turn/start carry an explicit model.
    let frames = envelopes("basic.jsonl");

    let init = client_frame(&frames, "initialize");
    assert_eq!(init.get("id"), Some(&json!(1)));
    let params = init.get("params").expect("initialize has params");
    assert_eq!(
        params.get("capabilities").and_then(|c| c.get("experimentalApi")),
        Some(&json!(true))
    );
    assert_eq!(
        params.get("clientInfo").and_then(|c| c.get("title")).and_then(Value::as_str),
        Some("Baaz")
    );
    let built = initialize_request(1, "0.1.0");
    assert_eq!(built.get("method"), init.get("method"));
    let built_params = built.get("params").expect("built params");
    assert_eq!(
        built_params.get("capabilities"),
        params.get("capabilities"),
        "experimentalApi handshake"
    );
    assert_eq!(
        built_params.get("clientInfo").and_then(|c| c.get("title")).and_then(Value::as_str),
        Some("Baaz")
    );

    assert!(
        frames.iter().any(|(dir, frame)| *dir == Direction::ClientToServer
            && frame.get("method").and_then(Value::as_str) == Some("initialized")
            && frame.get("id").is_none()),
        "the initialized notification is sent, with no id"
    );
    assert_eq!(
        initialized_notification(),
        json!({"method": "initialized", "params": {}})
    );

    let start = client_frame(&frames, "thread/start");
    assert_eq!(start.get("id"), Some(&json!(2)));
    let params = start.get("params").expect("thread/start has params");
    let model = params.get("model").and_then(Value::as_str).expect("explicit model");
    assert_eq!(model, "gpt-5.6-sol", "thread/start carries an explicit model");
    let cwd = params.get("cwd").and_then(Value::as_str).expect("cwd");
    assert_eq!(
        thread_start_request(2, cwd, model, None, None).get("params"),
        Some(&json!({"cwd": cwd, "model": model}))
    );

    let turn = client_frame(&frames, "turn/start");
    assert_eq!(turn.get("id"), Some(&json!(3)));
    let params = turn.get("params").expect("turn/start has params");
    assert_eq!(
        params.get("model").and_then(Value::as_str),
        Some("gpt-5.6-sol"),
        "turn/start carries an explicit model too"
    );
    let text = params
        .get("input")
        .and_then(Value::as_array)
        .and_then(|input| input.first())
        .and_then(|part| part.get("text"))
        .and_then(Value::as_str)
        .expect("text input");
    assert_eq!(text, "Reply with exactly the word READY. Do not use any tools.");
    let thread_id = params.get("threadId").and_then(Value::as_str).expect("threadId");
    assert_eq!(
        turn_start_request(3, thread_id, "gpt-5.6-sol", text, None, None).get("params"),
        Some(&json!({
            "threadId": thread_id,
            "model": "gpt-5.6-sol",
            "input": [{"type": "text", "text": text}]
        }))
    );

    // `model/list` deliberately moved past the fixture: the recorded
    // call carries bare `{}`, while the adapter now sends
    // `includeHidden: true` (the live probe returns `gpt-reserve` only
    // with it) and follows `nextCursor` via `cursor`.
    let listed = client_frame(&frames, "model/list");
    assert_eq!(listed.get("params"), Some(&json!({})), "the fixture sent bare params");
    assert_eq!(
        model_list_request(10, None).get("params"),
        Some(&json!({"includeHidden": true})),
        "the adapter no longer sends bare params"
    );
}

#[test]
fn model_catalog_reads_data_not_models() {
    let frames = envelopes("basic.jsonl");
    let response = frames
        .iter()
        .find(|(dir, frame)| {
            *dir == Direction::ServerToClient && frame.get("id") == Some(&json!(10))
        })
        .map(|(_, frame)| frame.get("result").cloned().expect("result"))
        .expect("model/list response");
    assert!(response.get("data").and_then(Value::as_array).is_some(), "key is data");
    assert!(response.get("models").is_none(), "key is not models");
    let ids = model_ids(&response);
    assert!(ids.contains(&"gpt-5.6-sol".to_owned()), "catalog: {ids:?}");
    assert_eq!(default_model(&response), Some("gpt-5.6-sol".to_owned()));
}

#[test]
fn model_catalog_carries_display_names_in_provider_order() {
    // The picker reads `label`, never the raw slug: `basic.jsonl`
    // ships a `displayName` per row and the catalog keeps it, with the
    // id kept alongside for the wire. A parser that reads
    // `result.models` instead of `result.data` returns nothing here —
    // that mutation must fail this test, not slide through.
    let frames = envelopes("basic.jsonl");
    let response = frames
        .iter()
        .find(|(dir, frame)| {
            *dir == Direction::ServerToClient && frame.get("id") == Some(&json!(10))
        })
        .map(|(_, frame)| frame.get("result").cloned().expect("result"))
        .expect("model/list response");
    let rows = model_catalog(&response);
    let ids: Vec<&str> = rows.iter().map(|row| row.id.as_str()).collect();
    assert_eq!(ids, ["gpt-5.6-sol", "gpt-5.6-terra", "gpt-5.6-luna", "gpt-5.5"]);
    let labels: Vec<&str> = rows.iter().map(|row| row.label.as_str()).collect();
    assert_eq!(labels, ["GPT-5.6-Sol", "GPT-5.6-Terra", "GPT-5.6-Luna", "GPT-5.5"]);
    assert!(
        rows.iter().all(|row| row.description.as_ref().is_some_and(|d| !d.is_empty())),
        "every fixture row describes itself: {rows:?}"
    );
    assert!(
        rows.iter().all(|row| row.label != row.id),
        "no raw slug where a display name exists: {rows:?}"
    );
}

#[test]
fn reasoning_levels_come_from_the_catalog_per_model() {
    // `supportedReasoningEfforts` is per model row, not per provider:
    // `basic.jsonl` gives `gpt-5.6-sol` six levels and `gpt-5.5` four,
    // each with the provider's own description. A parser that returns
    // one fixed list for every model must fail this test — the
    // differing lengths are the per-model proof.
    let frames = envelopes("basic.jsonl");
    let response = frames
        .iter()
        .find(|(dir, frame)| {
            *dir == Direction::ServerToClient && frame.get("id") == Some(&json!(10))
        })
        .map(|(_, frame)| frame.get("result").cloned().expect("result"))
        .expect("model/list response");
    let sol = supported_efforts(&response, "gpt-5.6-sol");
    let ids: Vec<&str> = sol.iter().map(|level| level.id.as_str()).collect();
    assert_eq!(ids, ["low", "medium", "high", "xhigh", "max", "ultra"]);
    assert!(
        sol.iter().all(|level| level.description.as_ref().is_some_and(|d| !d.is_empty())),
        "every level carries the provider's own description: {sol:?}"
    );
    assert_eq!(
        sol.first().and_then(|level| level.description.as_deref()),
        Some("Fast responses with lighter reasoning"),
        "the picker's detail line is the provider's text, not ours"
    );
    let legacy = supported_efforts(&response, "gpt-5.5");
    let legacy_ids: Vec<&str> = legacy.iter().map(|level| level.id.as_str()).collect();
    assert_eq!(legacy_ids, ["low", "medium", "high", "xhigh"]);
    assert_ne!(ids.len(), legacy_ids.len(), "two models, two lists");
    assert!(supported_efforts(&response, "no-such-model").is_empty());
}

#[test]
fn the_server_mints_the_thread_id() {
    let frames = envelopes("basic.jsonl");
    let result = frames
        .iter()
        .find(|(dir, frame)| {
            *dir == Direction::ServerToClient && frame.get("id") == Some(&json!(2))
        })
        .map(|(_, frame)| frame.get("result").cloned().expect("result"))
        .expect("thread/start response");
    let (thread_id, session_id) = thread_ids(&result).expect("thread ids parse");
    assert_eq!(thread_id, session_id, "equal on a fresh thread — and still stored, not assumed");
    assert!(!thread_id.is_empty());
}

/// Pin one command decision's exact wire bytes against the schema's
/// literal: not a round trip through our own encoder and decoder
/// (which agrees with itself whatever it emits), but a comparison to
/// the string the schema names.
fn pin_decision(decision: &CommandApprovalDecision, wire: &str) {
    let result = command_decision_result(decision);
    assert_eq!(
        serde_json::to_string(&result).expect("serializes"),
        format!("{{\"decision\":{wire}}}"),
        "command decision pins its schema literal byte-for-byte"
    );
}

fn pin_file_change(decision: FileChangeApprovalDecision, token: &str) {
    let result = file_change_decision_result(decision);
    assert_eq!(
        serde_json::to_string(&result).expect("serializes"),
        format!("{{\"decision\":\"{token}\"}}"),
        "file-change decision pins its schema literal byte-for-byte"
    );
}

#[test]
fn command_accept_pins_its_schema_literal() {
    use CommandApprovalDecision as D;
    pin_decision(&D::Accept, r#""accept""#);
    // The recorded wrong guess: `approved` is silently a refusal.
    assert_ne!(
        serde_json::to_string(&command_decision_result(&D::Accept)).expect("serializes"),
        r#"{"decision":"approved"}"#
    );
}

#[test]
fn command_accept_for_session_pins_its_schema_literal() {
    pin_decision(&CommandApprovalDecision::AcceptForSession, r#""acceptForSession""#);
}

#[test]
fn command_execpolicy_amendment_pins_its_schema_literal() {
    // Per `CommandExecutionRequestApprovalResponse.json`: the decision
    // is an object keyed `acceptWithExecpolicyAmendment`, carrying the
    // amended rules under `execpolicy_amendment`.
    pin_decision(
        &CommandApprovalDecision::AcceptWithExecpolicyAmendment {
            execpolicy_amendment: vec!["/bin/zsh".to_owned(), "-lc".to_owned()],
        },
        r#"{"acceptWithExecpolicyAmendment":{"execpolicy_amendment":["/bin/zsh","-lc"]}}"#,
    );
}

#[test]
fn command_network_policy_amendment_pins_its_schema_literal() {
    // Per `CommandExecutionRequestApprovalResponse.json`: the decision
    // is an object keyed `applyNetworkPolicyAmendment`, carrying the
    // host rule under `network_policy_amendment`.
    for (action, token) in
        [(NetworkPolicyAction::Allow, "allow"), (NetworkPolicyAction::Deny, "deny")]
    {
        pin_decision(
            &CommandApprovalDecision::ApplyNetworkPolicyAmendment {
                host: "example.com".to_owned(),
                action,
            },
            &format!(
                r#"{{"applyNetworkPolicyAmendment":{{"network_policy_amendment":{{"host":"example.com","action":"{token}"}}}}}}"#
            ),
        );
    }
}

#[test]
fn command_decline_pins_its_schema_literal() {
    pin_decision(&CommandApprovalDecision::Decline, r#""decline""#);
}

#[test]
fn command_cancel_pins_its_schema_literal() {
    pin_decision(&CommandApprovalDecision::Cancel, r#""cancel""#);
}

#[test]
fn file_change_decisions_pin_their_schema_literals() {
    // Per `FileChangeRequestApprovalResponse.json`: exactly the four
    // string tokens, no amendment objects.
    use FileChangeApprovalDecision as D;
    pin_file_change(D::Accept, "accept");
    pin_file_change(D::AcceptForSession, "acceptForSession");
    pin_file_change(D::Decline, "decline");
    pin_file_change(D::Cancel, "cancel");
}

#[test]
fn permissions_answer_pins_its_schema_shape() {
    // Per `PermissionsRequestApprovalResponse.json`: no `decision`
    // field at all — `{permissions, scope, strictAutoReview}`.
    let answer = PermissionsApprovalAnswer {
        permissions: json!({"network": {"enabled": true}}),
        scope: PermissionGrantScope::Session,
        strict_auto_review: Some(true),
    };
    let result = permissions_answer_result(&answer);
    assert!(result.get("decision").is_none(), "no decision field on this lane");
    assert_eq!(
        serde_json::to_string(&result).expect("serializes"),
        r#"{"permissions":{"network":{"enabled":true}},"scope":"session","strictAutoReview":true}"#,
        "permissions answer pins its schema shape byte-for-byte"
    );
    // Without the optional review flag the key is omitted (schema
    // null), and the scope defaults to the turn.
    let minimal = PermissionsApprovalAnswer {
        permissions: json!({"fileSystem": null, "network": null}),
        scope: PermissionGrantScope::Turn,
        strict_auto_review: None,
    };
    assert_eq!(
        serde_json::to_string(&permissions_answer_result(&minimal)).expect("serializes"),
        r#"{"permissions":{"fileSystem":null,"network":null},"scope":"turn"}"#
    );
}

#[test]
fn captured_accept_answer_pins_byte_for_byte() {
    // `fixtures/codex/approval.jsonl` holds the one real answer ever
    // captured: `{"id":0,"result":{"decision":"accept"}}`. Pin it
    // byte-for-byte — the full frame, not just the decision.
    let frames = envelopes("approval.jsonl");
    let (dir, frame) = frames
        .iter()
        .find(|(_, frame)| {
            frame.get("method").and_then(Value::as_str)
                == Some("item/commandExecution/requestApproval")
        })
        .expect("approval request");
    assert_eq!(*dir, Direction::ServerToClient);
    assert!(frame.get("id").is_some(), "a server request carries an id to answer");
    assert!(
        frame.get("params").and_then(|p| p.get("reason")).and_then(Value::as_str).is_some(),
        "the reason is the free human sentence"
    );
    let answer = frames
        .iter()
        .find(|(d, f)| *d == Direction::ClientToServer && f.get("id") == frame.get("id"))
        .map(|(_, f)| f.clone())
        .expect("client answer");
    assert_eq!(
        serde_json::to_string(&answer).expect("serializes"),
        r#"{"id":0,"result":{"decision":"accept"}}"#,
        "the captured answer, byte-for-byte"
    );
    assert_eq!(
        answer.get("result"),
        Some(&command_decision_result(&CommandApprovalDecision::Accept)),
        "the recorded answer is exactly what the typed Accept builds"
    );
    // And the request itself decodes as a request (id plus method), not a
    // notification — the pump must see it to answer it.
    let envelope =
        serde_json::to_string(&json!({"_dir": "server->client", "frame": frame}))
            .expect("wraps");
    match decode_envelope(&envelope) {
        Ok((Direction::ServerToClient, frame @ Frame::Request { .. })) => {
            assert_eq!(
                frame.method(),
                Some("item/commandExecution/requestApproval")
            );
        }
        other => panic!("expected a server request, got {other:?}"),
    }
}

#[test]
fn approval_methods_classify_to_their_lane() {
    use ApprovalKind as K;
    assert_eq!(
        ApprovalKind::from_method("item/commandExecution/requestApproval"),
        Some(K::Command)
    );
    assert_eq!(
        ApprovalKind::from_method("item/fileChange/requestApproval"),
        Some(K::FileChange)
    );
    assert_eq!(
        ApprovalKind::from_method("item/permissions/requestApproval"),
        Some(K::Permissions)
    );
    // A future approval kind still surfaces (the generic
    // `requestApproval` catch), but on the lane that is never answered
    // blind.
    assert_eq!(ApprovalKind::from_method("item/future/requestApproval"), Some(K::Unknown));
    // Each lane asks in words, never with its wire method.
    assert_eq!(K::Command.headline(), "Run this command?");
    assert_eq!(K::FileChange.headline(), "Edit this file?");
    assert_eq!(K::Permissions.headline(), "Change permissions?");
    assert_eq!(K::Unknown.headline(), "Continue?");
    assert_eq!(ApprovalKind::from_method("turn/start"), None);
    assert_eq!(ApprovalKind::from_method("item/tool/requestUserInput"), None);
    // Elicitations classify on params, never on method alone: only an
    // `mcp_tool_call` one is an approval (see
    // `elicitation_is_tool_approval`), so the method maps to no lane.
    assert_eq!(ApprovalKind::from_method("mcpServer/elicitation/request"), None);
    assert!(elicitation_is_tool_approval(&json!({"_meta": {"codex_approval_kind": "mcp_tool_call"}})));
    assert!(!elicitation_is_tool_approval(&json!({"message": "Fill the form"})));
    assert!(!elicitation_is_tool_approval(&json!({})));
}

#[test]
fn file_change_params_decode_from_their_schema_shape() {
    // Schema-read, never captured: this JSON is shaped from
    // `FileChangeRequestApprovalParams.json`, not from a fixture.
    let params = json!({
        "itemId": "fc-1",
        "threadId": "t",
        "turnId": "u",
        "startedAtMs": 1790250968177_i64,
        "grantRoot": null,
        "reason": "Allow writing the edited files?",
    });
    assert_eq!(
        FileChangeApprovalParams::decode(&params),
        Some(FileChangeApprovalParams {
            item_id: "fc-1".to_owned(),
            thread_id: "t".to_owned(),
            turn_id: "u".to_owned(),
            started_at_ms: 1790250968177,
            grant_root: None,
            reason: Some("Allow writing the edited files?".to_owned()),
        })
    );
    // A missing required field decodes to nothing, never a default.
    assert_eq!(FileChangeApprovalParams::decode(&json!({"itemId": "fc-1"})), None);
}

#[test]
fn permissions_params_decode_from_their_schema_shape() {
    // Schema-read, never captured: this JSON is shaped from
    // `PermissionsRequestApprovalParams.json`, not from a fixture.
    let params = json!({
        "itemId": "perm-1",
        "threadId": "t",
        "turnId": "u",
        "startedAtMs": 1790250968177_i64,
        "cwd": "/Users/owner/Projects/harness",
        "environmentId": null,
        "permissions": {"network": {"enabled": true}},
        "reason": "Allow network access for this turn?",
    });
    assert_eq!(
        PermissionsApprovalParams::decode(&params),
        Some(PermissionsApprovalParams {
            item_id: "perm-1".to_owned(),
            thread_id: "t".to_owned(),
            turn_id: "u".to_owned(),
            started_at_ms: 1790250968177,
            cwd: "/Users/owner/Projects/harness".to_owned(),
            permissions: json!({"network": {"enabled": true}}),
            environment_id: None,
            reason: Some("Allow network access for this turn?".to_owned()),
        })
    );
    // A missing required field decodes to nothing, never a default.
    assert_eq!(PermissionsApprovalParams::decode(&json!({"itemId": "perm-1"})), None);
}

/// An MCP elicitation is judged by the mode the running turn is under:
/// a turn started Read-only still declines after the chip moved to Ask
/// (the pick rides the NEXT `turn/start`), a thread launched Read-only
/// declines with no turn override sent, a Read-only override not yet
/// answered declines, and the chip's own Read-only declines at once.
/// Only with nothing Read-only anywhere does the request ask.
#[test]
fn mcp_elicitations_are_judged_by_the_running_turns_mode() {
    let gate = json!({"_meta": {"codex_approval_kind": "mcp_tool_call"}});
    let method = "mcpServer/elicitation/request";
    let ro = Some(PermissionMode::DenyUnmatched);
    let ask = Some(PermissionMode::PromptUnmatched);
    let declines = |chip, wire| mcp_tool_answer(&json!(1), method, &gate, mcp_gate_mode(chip, wire)).is_some();
    let turn = turn_start_request(3, "t", "m", "hi", None, ro);
    assert_eq!(frame_mode(&turn), ro);
    assert!(declines(ask, WireModes { attempted: ro, in_force: ro }), "turn started Read-only, chip moved");
    let launched = thread_start_request(2, "/w", "m", ro, None);
    assert!(declines(ask, WireModes { attempted: frame_mode(&launched), in_force: None }), "launched Read-only, unanswered");
    assert!(declines(ask, WireModes { attempted: None, in_force: ro }), "launched Read-only, no override since");
    assert!(declines(ro, WireModes { attempted: ask, in_force: ask }), "the chip's Read-only refuses at once");
    assert!(!declines(ask, WireModes { attempted: ask, in_force: ask }));
    assert!(!declines(None, WireModes::default()));
    assert_eq!(frame_mode(&turn_start_request(3, "t", "m", "hi", None, None)), None, "no override, no change");
    // docs/90 2.11: a re-mode before a goal's own turn is what that turn
    // runs under, so the gate follows it like a `turn/start` override.
    let remode = thread_settings_update_request(4, "t", PermissionMode::OnRequest);
    assert_eq!(frame_mode(&remode), Some(PermissionMode::OnRequest));
    assert_eq!(remode["params"]["sandboxPolicy"], json!({"type": "workspaceWrite"}));
}

/// Feed one server question request through `serve_server_request` with a
/// capturing writer (no process is spawned): the branch must write a
/// response line, raise the event, and record the question.
fn serve_question(method: &str, params: Value) -> (Vec<Value>, Vec<ProviderEvent>, Shared) {
    let shared = Arc::new(Mutex::new(Shared::default()));
    let (events, events_rx) = unbounded();
    let written = Arc::new(Mutex::new(Vec::new()));
    let written_in = Arc::clone(&written);
    RunningChild::serve_server_request(
        &|value: Value| {
            written_in.lock().expect("written mutex").push(value);
        },
        &shared,
        &events,
        &json!(7),
        method,
        &params,
    );
    drop(events);
    drop(written_in);
    let seen: Vec<ProviderEvent> = events_rx.try_iter().collect();
    let shared = Arc::try_unwrap(shared).expect("no other owner").into_inner().expect("mutex");
    let written = Arc::try_unwrap(written).expect("no other owner").into_inner().expect("mutex");
    (written, seen, shared)
}

/// an approval on a `*requestApproval` method this
/// client does not know is declined at once with an error — the turn
/// goes on — and is never parked or raised as answerable.
#[test]
fn an_unknown_approval_kind_is_declined_at_once() {
    let (written, seen, shared) = serve_question(
        "item/somethingNew/requestApproval",
        json!({"threadId": "t", "turnId": "u", "itemId": "i-1"}),
    );
    assert_eq!(written.len(), 1, "answered, never left waiting");
    assert_eq!(written[0].get("id"), Some(&json!(7)));
    assert!(written[0].get("error").is_some(), "declined with an error: {:?}", written[0]);
    assert!(shared.approvals.is_empty(), "nothing parked");
    assert!(!seen.iter().any(|event| matches!(event, ProviderEvent::ApprovalRequested { .. })), "nothing raised");
}

/// Two approval requests that name no item are parked apart, keyed by
/// their JSON-RPC ids.
#[test]
fn approvals_without_an_item_id_do_not_overwrite_each_other() {
    let shared = Arc::new(Mutex::new(Shared::default()));
    let (events, _rx) = unbounded();
    for id in [7, 8] {
        RunningChild::serve_server_request(
            &|_value: Value| {},
            &shared,
            &events,
            &json!(id),
            "item/commandExecution/requestApproval",
            &json!({"threadId": "t", "turnId": "u"}),
        );
    }
    let shared = shared.lock().expect("shared");
    assert_eq!(shared.approvals.len(), 2);
    assert!(shared.approvals.contains_key("rpc-7") && shared.approvals.contains_key("rpc-8"));
}

#[test]
fn request_user_input_gets_a_response_line() {
    // `item/tool/requestUserInput` is a real server request (see
    // `schemas/codex/ServerRequest.json`): leaving its JSON-RPC id
    // unanswered would stall the turn permanently.
    let (written, seen, shared) = serve_question(
        "item/tool/requestUserInput",
        json!({"threadId": "t", "turnId": "u", "itemId": "q-1", "question": "Pick one"}),
    );
    assert_eq!(written.len(), 1, "a response line is written, never silence");
    assert_eq!(written[0].get("id"), Some(&json!(7)), "the answer echoes the request id");
    assert_eq!(
        written[0].get("error").and_then(|error| error.get("code")),
        Some(&json!(-32601)),
        "refused with cannot-serve, never a faked success"
    );
    assert!(
        matches!(
            seen.as_slice(),
            [ProviderEvent::QuestionRaised { question_id, headline, .. }]
            if question_id == "q-1" && headline == "Pick one"
        ),
        "the question is still raised: {seen:?}"
    );
    assert!(
        shared.questions.contains_key("q-1"),
        "the refused question is recorded for ListPending"
    );
}

/// The live matrix's command ask read
/// `item/commandExecution/requestApproval` on the tap: the request
/// named no `reason`, and the method stood in. The tap now asks the
/// card's own question, reason or not.
#[test]
fn a_command_approval_tap_asks_in_words_not_the_wire_method() {
    for params in [
        json!({"threadId": "t", "turnId": "u", "itemId": "c-1", "command": "touch x"}),
        json!({"threadId": "t", "turnId": "u", "itemId": "c-1", "command": "touch x",
               "reason": "Needs to write outside the sandbox"}),
    ] {
        let (written, seen, _) = serve_question("item/commandExecution/requestApproval", params);
        assert!(written.is_empty(), "the press answers later: {written:?}");
        assert!(
            matches!(
                seen.as_slice(),
                [ProviderEvent::ApprovalRequested { headline, options, .. }]
                if headline == "Run this command?"
                    && options.iter().map(|option| (option.answer, option.choice.as_str())).collect::<Vec<_>>()
                        == [
                            (provider::ApprovalAnswer::Once, "accept"),
                            (provider::ApprovalAnswer::ThisSession, "accept-for-session"),
                            (provider::ApprovalAnswer::Deny, "decline"),
                        ]
            ),
            "{seen:?}"
        );
    }
}

#[test]
fn mcp_tool_call_elicitation_parks_as_an_approval_not_a_refusal() {
    // The live gate (`fixtures/codex/mcp-terminal.jsonl`): an
    // `mcp_tool_call` elicitation must park answerable — writing the
    // refusal here is what read "rejected" before the person saw it.
    // Nothing is written yet: the person's press answers later.
    let (written, seen, shared) = serve_question(
        "mcpServer/elicitation/request",
        json!({
            "threadId": "t",
            "turnId": "u",
            "serverName": "baaz",
            "mode": "form",
            "_meta": {
                "codex_approval_kind": "mcp_tool_call",
                "tool_params": {"command": "echo hi-from-codex", "wait": "exit"},
            },
            "message": "Allow the baaz MCP server to run tool \"terminal_run\"?",
            "requestedSchema": {"type": "object", "properties": {}},
        }),
    );
    assert!(written.is_empty(), "nothing answers yet — the press does: {written:?}");
    assert!(
        matches!(
            seen.as_slice(),
            [ProviderEvent::ApprovalRequested { session_id, approval_id, headline, options }]
            if session_id == "t" && approval_id == "mcp-elicitation-7"
                && headline.contains("terminal_run")
                && options.iter().map(|option| (option.answer, option.choice.as_str())).collect::<Vec<_>>()
                    == [(provider::ApprovalAnswer::Once, "accept"), (provider::ApprovalAnswer::Deny, "decline")]
        ),
        "the tap routes back through the adapter: {seen:?}"
    );
    let pending = shared.approvals.get("mcp-elicitation-7").expect("parked for DecideApproval");
    assert_eq!(pending.kind, ApprovalKind::McpElicitation);
    assert_eq!(pending.request_id, json!(7), "the answer echoes this id");
    assert!(shared.questions.is_empty(), "no dead question row beside it");
}

/// A tool-call elicitation from codex-cli 0.172.0, including the server
/// name, tool name and gate message.
fn baaz_gate(tool: &str) -> Value {
    json!({
        "threadId": "t",
        "turnId": "u",
        "serverName": "baaz",
        "mode": "form",
        "_meta": {"codex_approval_kind": "mcp_tool_call", "persist": ["session", "always"], "tool_name": tool, "tool_params": {}},
        "message": format!("Allow the baaz MCP server to run tool \"{tool}\"?"),
        "requestedSchema": {"type": "object", "properties": {}},
    })
}

/// docs/90 2.2: the pump answers Baaz's own tools by class × mode — a
/// read and a consent tool never card (a consent tool's own card is
/// Baaz's), an act is accepted in Auto and Full access, carded in Ask
/// and declined in Read-only; a network read cards in Ask. Another
/// server's tool keeps the old rule, and with no mode known nothing is
/// answered.
#[test]
fn baaz_tools_are_answered_by_class_and_mode() {
    use PermissionMode::*;
    let method = "mcpServer/elicitation/request";
    let accept = Some(json!({"id": 7, "result": {"action": "accept", "content": {}}}));
    let decline = Some(json!({"id": 7, "result": {"action": "decline"}}));
    let answers = |tool: &str| [AllowAll, OnRequest, PromptUnmatched, DenyUnmatched].map(|mode| mcp_tool_answer(&json!(7), method, &baaz_gate(tool), Some(mode)));
    assert_eq!(answers("session_read"), [accept.clone(), accept.clone(), accept.clone(), accept.clone()], "a read");
    assert_eq!(answers("terminal_run"), [accept.clone(), accept.clone(), None, decline.clone()], "an act");
    assert_eq!(answers("changes_revert"), [accept.clone(), accept.clone(), accept.clone(), decline.clone()], "a consent");
    assert_eq!(answers("browser_navigate"), [accept.clone(), accept.clone(), None, accept.clone()], "a network read");
    // The gate message names the tool when `_meta.tool_name` is absent.
    let mut bare = baaz_gate("memory_save");
    bare["_meta"].as_object_mut().unwrap().remove("tool_name");
    assert_eq!(mcp_tool_answer(&json!(7), method, &bare, Some(OnRequest)), accept);
    // The owner's own server: declined in Read-only, carded otherwise.
    let mut owner = baaz_gate("terminal_run");
    owner["serverName"] = json!("theirs");
    assert_eq!(mcp_tool_answer(&json!(7), method, &owner, Some(OnRequest)), None);
    assert_eq!(mcp_tool_answer(&json!(7), method, &owner, Some(DenyUnmatched)), decline);
    // A Baaz tool the table does not class asks, or is refused.
    assert_eq!(mcp_tool_answer(&json!(7), method, &baaz_gate("terminal_teleport"), Some(OnRequest)), None);
    assert_eq!(mcp_tool_answer(&json!(7), method, &baaz_gate("terminal_teleport"), Some(DenyUnmatched)), decline);
    assert_eq!(mcp_tool_answer(&json!(7), method, &baaz_gate("terminal_run"), None), None, "no mode, no answer");
}

/// docs/90 2.5: a browser form in Auto costs no Codex card —
/// every field's `browser_act` type or fill and the Submit click are
/// accepted at the elicitation, so the one ask left is Baaz's own guard
/// on the Submit (`baaz-browser-core`'s
/// `a_form_with_five_fields_asks_once_for_its_submit`).
#[test]
fn a_browser_form_in_auto_raises_no_codex_card() {
    let method = "mcpServer/elicitation/request";
    let accept = Some(json!({"id": 9, "result": {"action": "accept", "content": {}}}));
    let field = |action: &str, text: &str| {
        let mut gate = baaz_gate("browser_act");
        gate["_meta"]["tool_params"] = json!({"action": action, "ref": "e2", "text": text});
        gate
    };
    for (action, text) in [("fill", "Ada"), ("fill", "ada@example.com"), ("type", "555 0100"), ("fill", "Acme"), ("type", "Hello")] {
        assert_eq!(mcp_tool_answer(&json!(9), method, &field(action, text), Some(PermissionMode::OnRequest)), accept, "{action} {text}");
    }
    let mut submit = baaz_gate("browser_act");
    submit["_meta"]["tool_params"] = json!({"action": "click", "ref": "e7"});
    assert_eq!(mcp_tool_answer(&json!(9), method, &submit, Some(PermissionMode::OnRequest)), accept, "Baaz's own guard asks for the Submit");
}

/// docs/90 2.2: the mode moves under a running turn. Started in Auto,
/// an act tool is accepted; the chip moved to Read-only refuses it at
/// once; moved to Ask instead, it cards (the least permitted of the
/// turn's mode and the chip's), and once the Ask turn is in force a
/// pick back to Auto still cards until a turn takes it.
#[test]
fn a_mode_change_under_a_running_turn_answers_by_the_stricter_mode() {
    use PermissionMode::*;
    let method = "mcpServer/elicitation/request";
    let gate = baaz_gate("terminal_run");
    let answer = |chip, wire| mcp_tool_answer(&json!(1), method, &gate, mcp_gate_mode(chip, wire)).map(|value| value["result"]["action"].clone());
    let auto = WireModes { attempted: Some(OnRequest), in_force: Some(OnRequest) };
    assert_eq!(answer(Some(OnRequest), auto), Some(json!("accept")));
    assert_eq!(answer(Some(DenyUnmatched), auto), Some(json!("decline")), "switched to Read-only: refused");
    assert_eq!(answer(Some(PromptUnmatched), auto), None, "switched to Ask: one card");
    let ask = WireModes { attempted: Some(PromptUnmatched), in_force: Some(PromptUnmatched) };
    assert_eq!(answer(Some(OnRequest), ask), None, "an Ask turn still running cards");
    assert_eq!(answer(Some(OnRequest), WireModes { attempted: Some(OnRequest), in_force: Some(PromptUnmatched) }), None, "asked for, not yet answered");
    assert_eq!(mcp_gate_mode(None, WireModes::default()), None);
    assert_eq!(mcp_gate_mode(Some(AllowAll), auto), Some(OnRequest), "a pick up waits for its turn");
}

/// docs/90 2.2 through the real pump: a stand-in `codex` (never the
/// real one) raises one Baaz tool elicitation and records what comes
/// back on its stdin. Per chip mode: a read, an act and a consent tool
/// are each accepted, declined, or carded (an `ApprovalRequested` and
/// nothing written), exactly as the table says.
#[test]
fn the_pump_answers_baaz_tools_by_class_per_mode() {
    use PermissionMode::*;
    let cases = [
        (OnRequest, "session_search", Some("accept")),
        (OnRequest, "terminal_run", Some("accept")),
        (OnRequest, "browser_upload", Some("accept")),
        (AllowAll, "terminal_run", Some("accept")),
        (PromptUnmatched, "code_find", Some("accept")),
        (PromptUnmatched, "terminal_run", None),
        (PromptUnmatched, "changes_revert", Some("accept")),
        (DenyUnmatched, "report", Some("accept")),
        (DenyUnmatched, "terminal_run", Some("decline")),
        (DenyUnmatched, "browser_upload", Some("decline")),
    ];
    let dir = std::env::temp_dir().join(format!("baaz-codex-pump-answers-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("dir");
    let program = dir.join("codex-stand-in");
    std::fs::write(&program, "#!/bin/sh\nprintf '%s\\n' \"$BAAZ_ELICIT\"\nexec cat > \"$BAAZ_ANSWERS\"\n").expect("script");
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    for (n, (mode, tool, want)) in cases.into_iter().enumerate() {
        let answers = dir.join(format!("answers-{n}"));
        let request = json!({"id": 40 + n, "method": "mcpServer/elicitation/request", "params": baaz_gate(tool)}).to_string();
        let fold = Arc::new(Mutex::new(CodexFold::new()));
        fold.lock().expect("fold").note_permission_mode(mode);
        let (events, events_rx) = unbounded();
        let child = RunningChild::spawn_with_env(
            program.to_str().expect("utf-8 path"),
            &[],
            &[("BAAZ_ELICIT".into(), request), ("BAAZ_ANSWERS".into(), answers.to_string_lossy().into_owned())],
            fold,
            events,
        )
        .expect("the stand-in spawns");
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let written = loop {
            let text = std::fs::read_to_string(&answers).unwrap_or_default();
            if !text.trim().is_empty() || std::time::Instant::now() > deadline {
                break text;
            }
            if want.is_none() && !child.pending_approvals().is_empty() {
                break text;
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        match want {
            Some(action) => {
                let line: Value = serde_json::from_str(written.lines().next().unwrap_or("null")).expect("one answer line");
                assert_eq!((line["id"].clone(), line["result"]["action"].clone()), (json!(40 + n), json!(action)), "{mode:?} {tool}: {written}");
                assert!(child.pending_approvals().is_empty(), "{mode:?} {tool}: answered, never parked");
            }
            None => {
                assert!(written.trim().is_empty(), "{mode:?} {tool}: the person answers, not the pump: {written}");
                assert_eq!(child.pending_approvals().len(), 1, "{mode:?} {tool}: parked for the card");
                let carded = events_rx.try_iter().any(|event| matches!(event, ProviderEvent::ApprovalRequested { .. }));
                assert!(carded, "{mode:?} {tool}: a card");
            }
        }
        child.shutdown();
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn read_only_declines_an_mcp_tool_call_and_nothing_else() {
    let gate = json!({"_meta": {"codex_approval_kind": "mcp_tool_call"}, "message": "Allow?"});
    let method = "mcpServer/elicitation/request";
    assert_eq!(
        mcp_tool_answer(&json!(7), method, &gate, Some(PermissionMode::DenyUnmatched)),
        Some(json!({"id": 7, "result": {"action": "decline"}})),
    );
    for mode in [None, Some(PermissionMode::PromptUnmatched), Some(PermissionMode::OnRequest), Some(PermissionMode::AllowAll)] {
        assert_eq!(mcp_tool_answer(&json!(7), method, &gate, mode), None, "{mode:?} still asks");
    }
    // A genuine question, or any other request, is not ours to refuse here.
    let form = json!({"message": "Fill the form"});
    assert_eq!(mcp_tool_answer(&json!(7), method, &form, Some(PermissionMode::DenyUnmatched)), None);
    assert_eq!(
        mcp_tool_answer(
            &json!(7),
            "item/commandExecution/requestApproval",
            &gate,
            Some(PermissionMode::DenyUnmatched)
        ),
        None
    );
}

#[test]
fn elicitation_answers_pin_their_schema_shape() {
    // Per `McpServerElicitationRequestResponse.json`: `{action}` plus
    // the filled form on accept, bare otherwise. Pinned byte-for-byte
    // against the schema's literals, not through our own round trip.
    assert_eq!(
        serde_json::to_string(&elicitation_action_result(McpElicitationAction::Accept))
            .expect("serializes"),
        r#"{"action":"accept","content":{}}"#
    );
    assert_eq!(
        serde_json::to_string(&elicitation_action_result(McpElicitationAction::Decline))
            .expect("serializes"),
        r#"{"action":"decline"}"#
    );
    assert_eq!(
        serde_json::to_string(&elicitation_action_result(McpElicitationAction::Cancel))
            .expect("serializes"),
        r#"{"action":"cancel"}"#
    );
    assert_eq!(
        approval_answer_result(&ApprovalAnswer::McpElicitation(McpElicitationAction::Accept)),
        elicitation_action_result(McpElicitationAction::Accept),
        "the kind-tagged answer routes to the elicitation shape"
    );
}

#[test]
fn elicitation_request_gets_a_response_line() {
    let (written, seen, shared) = serve_question(
        "mcpServer/elicitation/request",
        json!({"threadId": "t", "serverName": "s", "message": "Fill the form", "mode": "form", "requestedSchema": {}}),
    );
    assert_eq!(written.len(), 1, "a response line is written, never silence");
    assert_eq!(written[0].get("id"), Some(&json!(7)), "the answer echoes the request id");
    assert_eq!(
        written[0].get("error").and_then(|error| error.get("code")),
        Some(&json!(-32601)),
        "refused with cannot-serve, never a faked success"
    );
    assert!(
        matches!(seen.as_slice(), [ProviderEvent::QuestionRaised { .. }]),
        "the elicitation is still raised: {seen:?}"
    );
    assert_eq!(shared.questions.len(), 1, "the refused elicitation is recorded");
}

#[test]
fn model_list_always_carries_include_hidden_and_follows_the_cursor() {
    // The request the adapter sends, first page and later ones: a call
    // without `includeHidden` misses hidden rows (`gpt-reserve` answers only with it), and a call
    // without `cursor` re-reads page one forever. A builder that emits
    // bare `{}` must fail this test, not slide through.
    let first = model_list_request(2, None);
    assert_eq!(first.get("method"), Some(&json!("model/list")));
    assert_eq!(
        first.get("params"),
        Some(&json!({"includeHidden": true})),
        "page one still carries the flag: {first}"
    );
    let second = model_list_request(3, Some("cursor-abc"));
    assert_eq!(
        second.get("params"),
        Some(&json!({"includeHidden": true, "cursor": "cursor-abc"})),
        "page two carries the cursor: {second}"
    );
    let empty_cursor = model_list_request(4, Some(""));
    assert_eq!(
        empty_cursor.get("params"),
        Some(&json!({"includeHidden": true})),
        "an empty cursor is no cursor: {empty_cursor}"
    );
}

#[test]
fn next_cursor_ends_the_walk_on_null_and_continues_on_a_cursor() {
    // Two synthetic pages: the first names its successor, the second
    // ends with null. The loop the adapter runs stops exactly there —
    // a parser that reads a `cursor` key instead of `nextCursor` walks
    // nothing, and one that treats null as a page walks forever.
    let page_one = json!({"data": [{"id": "a"}], "nextCursor": "cursor-abc"});
    let page_two = json!({"data": [{"id": "b"}], "nextCursor": serde_json::Value::Null});
    assert_eq!(next_cursor(&page_one), Some("cursor-abc".to_owned()));
    assert_eq!(next_cursor(&page_two), None, "null ends the walk");
    assert_eq!(next_cursor(&json!({"data": []})), None, "absent ends the walk too");
    assert_eq!(
        next_cursor(&json!({"data": [], "nextCursor": ""})),
        None,
        "empty is not a page"
    );
    let first_rows = model_catalog(&page_one);
    let second_rows = model_catalog(&page_two);
    let ids: Vec<&str> = first_rows
        .iter()
        .chain(second_rows.iter())
        .map(|row| row.id.as_str())
        .collect();
    assert_eq!(ids, ["a", "b"], "pages concatenate in order");
}

#[test]
fn model_rows_carry_hidden_default_and_their_own_efforts() {
    // The fixture's `model/list` answer: `gpt-5.6-sol` is the default
    // with six levels, `gpt-5.5` stops at `xhigh`, and no row hides
    // (the live `includeHidden` probe adds `gpt-reserve` with
    // `"hidden": true`, asserted on a synthetic row below). A catalog
    // that drops these flags cannot drive the menu's hidden filter or
    // the per-model effort list.
    let frames = envelopes("basic.jsonl");
    let response = frames
        .iter()
        .find(|(dir, frame)| {
            *dir == Direction::ServerToClient && frame.get("id") == Some(&json!(10))
        })
        .map(|(_, frame)| frame.get("result").cloned().expect("result"))
        .expect("model/list response");
    assert_eq!(next_cursor(&response), None, "the fixture is one page");
    let rows = model_catalog(&response);
    let sol = rows.iter().find(|row| row.id == "gpt-5.6-sol").expect("sol");
    assert!(sol.is_default, "sol is the default row");
    assert!(!sol.hidden, "sol is visible");
    let sol_levels: Vec<&str> =
        sol.efforts.iter().map(|level| level.id.as_str()).collect();
    assert_eq!(sol_levels, ["low", "medium", "high", "xhigh", "max", "ultra"]);
    let legacy = rows.iter().find(|row| row.id == "gpt-5.5").expect("legacy");
    assert!(!legacy.is_default, "only one default");
    let legacy_levels: Vec<&str> =
        legacy.efforts.iter().map(|level| level.id.as_str()).collect();
    assert_eq!(legacy_levels, ["low", "medium", "high", "xhigh"]);
    // `defaultReasoningEffort` rides each row: what a Default turn
    // resets to after a pick.
    assert_eq!(sol.default_effort.as_deref(), Some("low"));
    assert_eq!(legacy.default_effort.as_deref(), Some("medium"));
    // The hidden shape, as the live probe returns it: hidden rows
    // parse and stay marked, so the menu can filter them.
    let hidden_page = json!({
        "data": [{
            "id": "gpt-reserve",
            "displayName": "GPT-Reserve",
            "description": "Fast and affordable agentic coding model.",
            "hidden": true,
            "isDefault": false,
            "defaultReasoningEffort": "low",
            "supportedReasoningEfforts": [
                {"reasoningEffort": "low", "description": "Fast responses with lighter reasoning"}
            ],
        }],
        "nextCursor": serde_json::Value::Null,
    });
    let hidden_rows = model_catalog(&hidden_page);
    assert_eq!(hidden_rows.len(), 1);
    assert!(hidden_rows[0].hidden, "the hidden flag survives the parse");
    assert_eq!(hidden_rows[0].default_effort.as_deref(), Some("low"));
    assert_eq!(hidden_rows[0].efforts.len(), 1);
}

/// A stand-in `codex` (never the real one): a script that ignores its
/// `app-server` argument and does what `BAAZ_STAND_IN` says — `mute`
/// reads stdin and never answers, `deaf` never reads stdin at all,
/// `poke` answers its first stdin line with one notification and then
/// reads on without answering.
fn stand_in(mode: &str) -> (RunningChild, Receiver<ProviderEvent>, std::path::PathBuf) {
    stand_in_with_fold(mode, Arc::new(Mutex::new(CodexFold::new())))
}

/// [`stand_in`] folding into `fold`.
fn stand_in_with_fold(
    mode: &str,
    fold: Arc<Mutex<CodexFold>>,
) -> (RunningChild, Receiver<ProviderEvent>, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("baaz-codex-stand-in-{mode}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("dir");
    let program = dir.join("codex-stand-in");
    std::fs::write(
        &program,
        "#!/bin/sh\ncase \"$BAAZ_STAND_IN\" in\n  mute) exec cat >/dev/null ;;\n  deaf) exec sleep 60 ;;\n  poke) read line; echo '{\"method\":\"frobnicate/didSomething\",\"params\":{}}'; exec cat >/dev/null ;;\nesac\n",
    )
    .expect("script");
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    let (events, events_rx) = unbounded();
    let child = RunningChild::spawn_with_env(
        program.to_str().expect("utf-8 path"),
        &[],
        &[("BAAZ_STAND_IN".into(), mode.into())],
        fold,
        events,
    )
    .expect("the stand-in spawns");
    (child, events_rx, dir)
}

/// A fold another thread poisoned (it panicked holding the lock) is an
/// internal error when the next notification reaches the pump: the
/// loss names Baaz's own failure, not the agent exiting, and the
/// poison is cleared so the revive that follows can take the lock.
#[test]
fn a_poisoned_fold_is_an_internal_error_not_an_exit() {
    let fold = Arc::new(Mutex::new(CodexFold::new()));
    let (child, events, dir) = stand_in_with_fold("poke", Arc::clone(&fold));
    let poisoner = Arc::clone(&fold);
    let _ = std::thread::spawn(move || {
        let _held = poisoner.lock().expect("fold");
        panic!("a dispatch panicked holding the fold");
    })
    .join();
    assert!(fold.is_poisoned(), "the fold starts poisoned");
    child.send_notification("initialized", json!({})).expect("the poke is written");
    let lost = events.recv_timeout(Duration::from_secs(5)).expect("the pump reports the failure");
    let ProviderEvent::ConnectionLost { reason } = lost else { panic!("a loss, got {lost:?}") };
    assert!(!reason.starts_with(CHILD_EXITED_REASON), "not the agent exiting: {reason}");
    assert!(reason.contains("internal error"), "names Baaz's own failure: {reason}");
    assert!(!fold.is_poisoned(), "the poison is cleared for the revive");
    child.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}

/// THE KILLED CHILD. A request is in flight when the
/// child is SIGKILLed: it fails at once naming the exit (not after its
/// two minutes), the loss is reported, a later request fails at once,
/// and the hang-up returns promptly.
#[test]
fn a_killed_child_fails_its_request_with_the_exit_and_holds_nothing() {
    let (child, events, dir) = stand_in("mute");
    let child = Arc::new(Mutex::new(Some(child)));
    let pid = child.lock().expect("child").as_ref().expect("child").pid() as i32;
    let asking = Arc::clone(&child);
    let request = std::thread::spawn(move || {
        let child = asking.lock().expect("child");
        child.as_ref().expect("child").send_request("model/list", json!({}))
    });
    std::thread::sleep(Duration::from_millis(100));
    let started = std::time::Instant::now();
    // SAFETY: SIGKILL to the stand-in this test spawned.
    unsafe { libc::kill(pid, libc::SIGKILL) };
    let error = request.join().expect("the request returns").expect_err("no answer came");
    assert!(error.reason.contains("exited"), "names the exit, not a timeout: {error}");
    assert!(started.elapsed() < Duration::from_secs(5), "{:?}", started.elapsed());
    let lost = events.recv_timeout(Duration::from_secs(5)).expect("the loss is reported");
    assert!(matches!(lost, ProviderEvent::ConnectionLost { .. }), "{lost:?}");
    let child = child.lock().expect("child").take().expect("child");
    assert!(child.is_lost());
    let started = std::time::Instant::now();
    assert!(child.send_request("model/list", json!({})).is_err());
    assert!(child.pending_approvals().is_empty());
    child.shutdown();
    assert!(started.elapsed() < Duration::from_secs(2), "{:?}", started.elapsed());
    let _ = std::fs::remove_dir_all(&dir);
}

/// THE FULL PIPE. A child that never reads its stdin and
/// a request too big for the pipe: the request gives up at its own
/// deadline, the shared state stays free for the pump and the UI, a
/// notification queues at once, and the hang-up returns promptly.
#[test]
fn a_child_that_never_reads_stdin_stalls_no_dispatch() {
    let (child, _events, dir) = stand_in("deaf");
    let started = std::time::Instant::now();
    let error = child
        .send_request_with_timeout("thread/start", json!({"blob": "x".repeat(2 << 20)}), Duration::from_millis(300))
        .expect_err("never answered");
    assert_eq!(error.reason, "thread/start timed out");
    assert!(started.elapsed() < Duration::from_secs(3), "{:?}", started.elapsed());
    let started = std::time::Instant::now();
    child.send_notification("initialized", json!({})).expect("queued");
    assert!(child.pending_approvals().is_empty());
    assert!(started.elapsed() < Duration::from_millis(500), "nothing waited on the pipe");
    let started = std::time::Instant::now();
    child.shutdown();
    assert!(started.elapsed() < Duration::from_secs(2), "{:?}", started.elapsed());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn each_mode_rides_thread_start_resume_and_turn_start() {
    // Spellings per the generated 0.144.6 schema: `AskForApproval` and
    // `SandboxMode` on the thread calls, a tagged `SandboxPolicy` per
    // turn.
    let cases = [
        (PermissionMode::AllowAll, "never", "danger-full-access", "dangerFullAccess"),
        (PermissionMode::OnRequest, "on-request", "workspace-write", "workspaceWrite"),
        (PermissionMode::PromptUnmatched, "untrusted", "workspace-write", "workspaceWrite"),
        (PermissionMode::DenyUnmatched, "never", "read-only", "readOnly"),
    ];
    for (mode, approval, sandbox, policy) in cases {
        for frame in [
            thread_start_request(2, "/w", "gpt-5.6-sol", Some(mode), None),
            thread_resume_request(2, "thread-1", Some(mode), None),
        ] {
            let params = &frame["params"];
            assert_eq!(params["approvalPolicy"], approval, "{frame}");
            assert_eq!(params["sandbox"], sandbox, "{frame}");
        }
        let turn = turn_start_request(3, "thread-1", "gpt-5.6-sol", "hi", None, Some(mode));
        assert_eq!(turn["params"]["approvalPolicy"], approval);
        assert_eq!(turn["params"]["sandboxPolicy"], json!({"type": policy}));
        // What the server reports back, in either sandbox spelling,
        // folds to the same mode.
        assert_eq!(permission_mode_from_codex(&json!(approval), Some(&json!(sandbox))), Some(mode));
        assert_eq!(
            permission_mode_from_codex(&json!(approval), Some(&json!({"type": policy}))),
            Some(mode)
        );
    }
    // No mode, no keys: the server decides, byte-identical to before.
    for frame in [
        thread_start_request(2, "/w", "gpt-5.6-sol", None, None),
        thread_resume_request(2, "thread-1", None, None),
        turn_start_request(3, "thread-1", "gpt-5.6-sol", "hi", None, None),
    ] {
        let params = frame["params"].as_object().expect("params");
        for key in ["approvalPolicy", "sandbox", "sandboxPolicy"] {
            assert!(!params.contains_key(key), "{key} without a mode: {frame}");
        }
    }
}

#[test]
fn never_inside_workspace_write_reports_no_mode() {
    // Read-only would understate what the thread may write: no chip
    // matches, so none is claimed, in either sandbox spelling.
    for sandbox in [json!("workspace-write"), json!({"type": "workspaceWrite"})] {
        assert_eq!(permission_mode_from_codex(&json!("never"), Some(&sandbox)), None, "{sandbox}");
    }
    assert_eq!(
        permission_mode_from_codex(&json!("never"), Some(&json!({"type": "readOnly"}))),
        Some(PermissionMode::DenyUnmatched)
    );
    assert_eq!(permission_mode_from_codex(&json!("never"), None), None);
}

#[test]
fn the_thread_start_answer_reports_its_mode() {
    // The captured default lane: `on-request` inside `readOnly` reads
    // as Auto, the policy deciding; a granular policy reads as nothing.
    let frames = envelopes("basic.jsonl");
    let start = frames
        .iter()
        .filter(|(direction, _)| *direction == Direction::ServerToClient)
        .find_map(|(_, frame)| frame.get("result").filter(|result| result.get("thread").is_some()))
        .expect("thread/start response");
    assert_eq!(reported_mode(start), Some(PermissionMode::OnRequest));
    assert_eq!(
        reported_mode(&json!({"approvalPolicy": {"granular": {}}, "sandbox": {"type": "readOnly"}})),
        None
    );
    assert_eq!(
        reported_mode(&json!({"approvalPolicy": "never", "sandbox": {"type": "externalSandbox"}})),
        Some(PermissionMode::AllowAll)
    );
}

/// the fork names the turn it cuts at, or none.
#[test]
fn fork_request_names_the_last_turn() {
    let r = thread_fork_request(7, "t-1", Some("turn-1"), None);
    assert_eq!(r["method"], "thread/fork");
    assert_eq!(r["params"], serde_json::json!({"threadId": "t-1", "lastTurnId": "turn-1"}));
    assert!(thread_fork_request(8, "t-1", None, None)["params"].get("lastTurnId").is_none());
    let own = thread_fork_as_resume_request(9, "t-1", Some("turn-1"), Some("/wt"), Some(PermissionMode::DenyUnmatched), Some("note"));
    assert_eq!(own["method"], "thread/fork");
    assert_eq!(own["params"]["threadId"], "t-1");
    assert_eq!(own["params"]["lastTurnId"], "turn-1");
    assert_eq!(own["params"]["cwd"], "/wt");
    assert_eq!(own["params"]["developerInstructions"], "note");
    assert!(own["params"].get("approvalPolicy").is_some() && own["params"].get("sandbox").is_some(), "{own}");
    // docs/87 18.9: a branch into its own worktree names the folder.
    let w = thread_fork_request(9, "t-1", Some("turn-1"), Some("/wt/s-1"));
    assert_eq!(w["params"], serde_json::json!({"threadId": "t-1", "lastTurnId": "turn-1", "cwd": "/wt/s-1"}));
    assert_eq!(fork_thread_id(&serde_json::json!({"thread": {"id": "t-2", "forkedFromId": "t-1"}})).as_deref(), Some("t-2"));
}
