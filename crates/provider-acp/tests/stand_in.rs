//! The adapter against a stand-in agent (`tests/fixtures/acp_agent.py`)
//! playing each hand-written recording in `fixtures/acp/` over a real
//! pipe: never a real agent and never a model.
//!
//! What each recording proves, through the adapter's real child, pump and
//! fold: a plain answer; a permission allowed and denied (decided once, a
//! second decision refused); a plan refined in place; a cancel; a child that
//! dies with its request waiting, and the session that revives; a stored
//! session re-opened with `session/load`.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use aui_protocol::{ApprovalState, Block, Delta, Session, TodoState, ToolKind, ToolStatus, Turn};
use provider::facts::TurnOutcome;
use provider::{Ack, Capability, CapabilityState, Command, ConnectInfo, Provider, ProviderConnection, ProviderEvent, SubmissionPart};
use provider_acp::AcpAdapter;

const WAIT: Duration = Duration::from_secs(15);

fn repo() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn fixture(name: &str) -> String {
    repo().join("fixtures/acp").join(name).to_string_lossy().into_owned()
}

/// A scratch dir and the stand-in's wrapper in it, playing `plans` (one
/// per spawn, the last repeating).
fn stand_in(tag: &str, plans: &[&str]) -> (PathBuf, PathBuf) {
    let dir = std::env::temp_dir().join(format!(
        "baaz-acp-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|at| at.as_nanos()).unwrap_or(0)
    ));
    let state = dir.join("state");
    std::fs::create_dir_all(&state).expect("state dir");
    let agent = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/acp_agent.py");
    let plans: String = plans.iter().map(|plan| format!(" --plan '{plan}'")).collect();
    let program = dir.join("agent");
    std::fs::write(
        &program,
        format!("#!/bin/sh\nexec /usr/bin/env python3 '{}' --state '{}'{plans} \"$@\"\n", agent.display(), state.display()),
    )
    .expect("wrapper");
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).expect("executable");
    (dir, program)
}

struct Rig {
    provider: ProviderConnection,
    events: crossbeam_channel::Receiver<ProviderEvent>,
    session: String,
    seen: Vec<ProviderEvent>,
    dir: PathBuf,
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.provider.shutdown();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn connected(tag: &str, plans: &[&str]) -> (Provider, PathBuf) {
    let (dir, program) = stand_in(tag, plans);
    let adapter = AcpAdapter::new(&program.to_string_lossy(), &[]);
    let mut provider = Provider::new(adapter);
    let handshake = provider.connect(&ConnectInfo::new("baaz", "0.0.0-test")).expect("the stand-in shakes hands");
    assert_eq!(handshake.agent_name, "Stand-in Agent");
    (provider, dir)
}

fn open(tag: &str, plans: &[&str]) -> Rig {
    let (provider, dir) = connected(tag, plans);
    let events = provider.events();
    let ack = provider
        .send(Command::OpenSession {
            request_id: provider::new_request_id(),
            workspace: Some(dir.to_string_lossy().into_owned()),
            model: None,
            model_provider: None,
            mode: None,
            env: Vec::new(),
        })
        .expect("the session opens");
    let Ack::Session { session_id, .. } = ack else { panic!("open answered {ack:?}") };
    Rig { provider: ProviderConnection::new(provider), events, session: session_id, seen: Vec::new(), dir }
}

impl Rig {
    fn submit(&self, text: &str) -> String {
        let ack = self
            .provider
            .send(Command::SubmitInput {
                request_id: provider::new_request_id(),
                session_id: self.session.clone(),
                parts: vec![SubmissionPart::Text(text.into())],
                display_text: None,
                effort: None,
            })
            .expect("the prompt is taken");
        let Ack::TurnAccepted { turn_id, queued: false } = ack else { panic!("submit answered {ack:?}") };
        turn_id
    }

    /// Events until `done` holds over everything seen (or the wait ends).
    fn until(&mut self, done: impl Fn(&[ProviderEvent]) -> bool) {
        let deadline = Instant::now() + WAIT;
        while !done(&self.seen) && Instant::now() < deadline {
            if let Ok(event) = self.events.recv_timeout(Duration::from_millis(50)) {
                self.seen.push(event);
            }
        }
        assert!(done(&self.seen), "never happened; saw {:#?}", self.seen);
    }

    fn decide(&self, approval: &str, choice: &str) -> Result<Ack, provider::ProviderError> {
        self.provider.send(Command::DecideApproval {
            request_id: provider::new_request_id(),
            session_id: self.session.clone(),
            approval: approval.to_owned(),
            choice: choice.to_owned(),
            stage_token: None,
            feedback: None,
        })
    }

    /// The transcript the deltas seen so far build.
    fn transcript(&self) -> Session {
        let mut session = Session::new(&self.session, provider_acp::fold::MARK, "", "");
        for event in &self.seen {
            if let ProviderEvent::Deltas { deltas, .. } = event {
                for delta in deltas {
                    assert!(session.apply(delta.clone()), "every delta lands: {delta:?}");
                }
            }
        }
        session
    }
}

fn settled(turn: &str) -> impl Fn(&[ProviderEvent]) -> bool + '_ {
    move |seen| seen.iter().any(|event| matches!(event, ProviderEvent::TurnSettled { turn_id, .. } if turn_id == turn))
}

fn outcome(seen: &[ProviderEvent], turn: &str) -> Option<TurnOutcome> {
    seen.iter().find_map(|event| match event {
        ProviderEvent::TurnSettled { turn_id, outcome, .. } if turn_id == turn => Some(outcome.clone()),
        _ => None,
    })
}

fn tap(seen: &[ProviderEvent]) -> Option<(String, Vec<String>)> {
    seen.iter().find_map(|event| match event {
        ProviderEvent::ApprovalRequested { approval_id, options, .. } => {
            Some((approval_id.clone(), options.iter().map(|option| option.choice.clone()).collect()))
        }
        _ => None,
    })
}

fn approval_state(session: &Session) -> Option<ApprovalState> {
    session.turns.iter().flat_map(Turn::blocks).find_map(|block| match block {
        Block::Approval { state, .. } => Some(state.clone()),
        _ => None,
    })
}

#[test]
fn a_plain_answer_streams_into_one_turn_and_settles_completed() {
    let mut rig = open("answer", &[&fixture("answer.jsonl")]);
    let turn = rig.submit("What does the retry helper do?");
    rig.until(settled(&turn));
    assert_eq!(outcome(&rig.seen, &turn), Some(TurnOutcome::Completed));
    let session = rig.transcript();
    let Some(Turn::Assistant { blocks, .. }) = session.turns.last() else { panic!("an assistant turn: {session:?}") };
    assert!(matches!(&blocks[0], Block::Thinking { .. }), "{blocks:?}");
    assert!(matches!(&blocks[1], Block::Text { text, streaming: false } if text.contains("five") && text.ends_with("attempt fails.")));
    assert!(
        rig.seen.iter().any(|event| matches!(event, ProviderEvent::SkillsListed { skills, .. } if skills.iter().any(|skill| skill.name == "review"))),
        "the agent's commands reach the slash menu"
    );
    assert!(rig.seen.iter().any(|event| matches!(event, ProviderEvent::SessionFacts { side, .. } if side.context.is_some())));
    // The handshake filled the table: this agent offers no images.
    assert!(!rig.provider.capabilities().state(Capability::ImageInput).allows_attempt());
    assert_eq!(rig.provider.capabilities().state(Capability::Approvals), &CapabilityState::Native);
}

#[test]
fn a_permission_is_asked_once_decided_once_and_the_call_runs() {
    let mut rig = open("allow", &[&fixture("permission.jsonl")]);
    let turn = rig.submit("Run the test suite.");
    rig.until(|seen| tap(seen).is_some());
    let (approval, choices) = tap(&rig.seen).expect("asked");
    assert_eq!(choices, vec!["allow-once", "allow-always", "reject-once"], "Once / Always here / Deny");
    let pending = rig.provider.send(Command::ListPending { session_id: rig.session.clone() }).expect("pending lists");
    assert!(matches!(&pending, Ack::PendingWork { approvals, .. } if approvals.len() == 1 && approvals[0].id == approval));
    assert!(rig.decide(&approval, "not-an-option").is_err(), "a choice the agent never offered is refused");
    rig.decide(&approval, "allow-once").expect("decided");
    let again = rig.decide(&approval, "allow-once").expect_err("a second decision is refused");
    assert!(again.is_unknown_approval(), "{again:?}");
    rig.until(settled(&turn));
    let session = rig.transcript();
    assert!(matches!(approval_state(&session), Some(ApprovalState::AllowedOnce { exit_code: 0, .. })), "{session:?}");
    let shell = session.turns.iter().flat_map(Turn::blocks).find(|block| matches!(block, Block::ToolCall { kind: ToolKind::Shell, .. }));
    assert!(matches!(shell, Some(Block::ToolCall { status: ToolStatus::Success, target, .. }) if target == "cargo test --workspace"));
    let answered = std::fs::read_to_string(rig.dir.join("state/frames.log")).expect("frames");
    assert!(answered.contains(r#""optionId": "allow-once""#), "the agent got the person's option: {answered}");
}

#[test]
fn a_denied_permission_settles_its_card_denied() {
    let mut rig = open("deny", &[&fixture("permission-deny.jsonl")]);
    let turn = rig.submit("Run the test suite.");
    rig.until(|seen| tap(seen).is_some());
    let (approval, _) = tap(&rig.seen).expect("asked");
    rig.decide(&approval, "reject-once").expect("decided");
    rig.until(settled(&turn));
    let session = rig.transcript();
    assert_eq!(approval_state(&session), Some(ApprovalState::Denied));
    assert_eq!(outcome(&rig.seen, &turn), Some(TurnOutcome::Completed), "the turn goes on another way");
}

#[test]
fn a_plan_is_one_card_refined_in_place_beside_a_read_and_an_edit() {
    let mut rig = open("plan", &[&fixture("plan.jsonl")]);
    let turn = rig.submit("Cap the backoff.");
    rig.until(settled(&turn));
    let session = rig.transcript();
    let blocks: Vec<&Block> = session.turns.iter().flat_map(Turn::blocks).collect();
    let todos: Vec<&Block> = blocks.iter().copied().filter(|block| matches!(block, Block::Todo { .. })).collect();
    assert_eq!(todos.len(), 1, "one plan card, rewritten whole: {blocks:?}");
    assert!(matches!(todos[0], Block::Todo { items } if items.iter().all(|item| item.state == TodoState::Done)));
    assert!(blocks.iter().any(|block| matches!(block, Block::ToolCall { kind: ToolKind::Read, target, .. } if target.ends_with("src/net.rs"))));
    assert!(blocks.iter().any(
        |block| matches!(block, Block::ToolCall { kind: ToolKind::Edit, diff_stat: Some(stat), .. } if stat.added == 1 && stat.removed == 1)
    ));
}

#[test]
fn a_cancel_ends_the_turn_interrupted() {
    let mut rig = open("cancel", &[&fixture("cancel.jsonl")]);
    let turn = rig.submit("Watch the build.");
    rig.until(|seen| seen.iter().any(|event| matches!(event, ProviderEvent::TurnRunning { .. })));
    rig.provider
        .send(Command::InterruptTurn { request_id: provider::new_request_id(), session_id: rig.session.clone(), turn: None, retract: false })
        .expect("the cancel is taken");
    rig.until(settled(&turn));
    assert_eq!(outcome(&rig.seen, &turn), Some(TurnOutcome::Interrupted));
    let cancels = std::fs::read_to_string(rig.dir.join("state/frames.log")).expect("frames");
    assert!(cancels.contains("session/cancel"), "the agent was told: {cancels}");
}

#[test]
fn malformed_matching_prompt_replies_fail_and_release_the_turn() {
    let plan = protocol_fixture("malformed-prompt.jsonl");
    let mut rig = open("malformed-prompt", &[&plan]);
    for message in [
        "the agent returned an invalid session/prompt result",
        "the agent returned an RPC error",
        "the agent failed",
        "the agent returned an invalid RPC reply",
    ] {
        let turn = rig.submit("Run the stand-in.");
        rig.until(settled(&turn));
        assert_eq!(outcome(&rig.seen, &turn), Some(TurnOutcome::Failed {
            message: Some(message.into()), signed_out: false,
        }));
    }
    let turn = rig.submit("Finish normally.");
    rig.until(settled(&turn));
    assert_eq!(outcome(&rig.seen, &turn), Some(TurnOutcome::Completed));
}

#[test]
fn contract_refusals_recover_after_malformed_output_and_keep_one_prompt_in_flight() {
    let plan = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/refusals.jsonl");
    let mut rig = open("refusals", &[&plan.to_string_lossy()]);
    let turn = rig.submit("Stay busy.");
    rig.until(|seen| seen.iter().any(|event| matches!(event,
        ProviderEvent::Deltas { deltas, .. } if deltas.iter().any(|delta| matches!(delta,
            Delta::BlockAdded { block: Block::ToolCall { id, .. }, .. } if id == "call-watch")))));
    let second = rig.provider.send(Command::SubmitInput {
        request_id: provider::new_request_id(),
        session_id: rig.session.clone(),
        parts: vec![SubmissionPart::Text("Do not send this.".into())],
        display_text: None,
        effort: None,
    });
    assert!(matches!(second, Err(provider::ProviderError::Rejected { reason }) if reason.contains("still running")));
    rig.provider.send(Command::InterruptTurn {
        request_id: provider::new_request_id(), session_id: rig.session.clone(), turn: None, retract: false,
    }).expect("interrupt handle sends cancel");
    rig.until(settled(&turn));
    assert_eq!(outcome(&rig.seen, &turn), Some(TurnOutcome::Interrupted));
    let transcript = rig.transcript();
    let blocks: Vec<_> = transcript.turns.iter().flat_map(Turn::blocks).collect();
    assert!(blocks.iter().any(|block| matches!(block, Block::Text { text, .. } if text == "Still working.")));
    assert!(blocks.iter().any(|block| matches!(block,
        Block::ToolCall { status: ToolStatus::Error, verb, body: aui_protocol::ToolBody::Shell { live: false, .. }, .. } if verb != "Denied")));
    assert!(matches!(blocks.last(),
        Some(Block::Marker { kind: aui_protocol::MarkerKind::TurnCancelled, text }) if text == "Stopped"));
    let frames = logged_frames(&rig.dir);
    assert_eq!(frames.iter().filter(|frame| frame["method"] == "session/prompt").count(), 1);
    let error = |id| &frames.iter().find(|frame| frame["id"] == id && frame.get("error").is_some()).expect("error reply")["error"];
    assert_eq!(error(60)["code"], -32601);
    assert_eq!(error(61)["code"], -32602);
    assert!(error(61)["message"].as_str().unwrap().contains("outside the session folder"));
}

#[test]
fn contract_a_pending_permission_remains_pending_without_a_decision() {
    let mut rig = open("pending", &[&fixture("permission-pending.jsonl")]);
    let turn = rig.submit("Run the test suite.");
    rig.until(|seen| tap(seen).is_some());
    let (approval, _) = tap(&rig.seen).unwrap();
    assert!(matches!(rig.provider.send(Command::ListPending { session_id: rig.session.clone() }),
        Ok(Ack::PendingWork { approvals, .. }) if approvals.len() == 1 && approvals[0].id == approval));
    assert!(matches!(approval_state(&rig.transcript()), Some(ApprovalState::Pending)));
    assert_eq!(outcome(&rig.seen, &turn), None);
    assert!(!logged_frames(&rig.dir).iter().any(|frame| frame["id"] == 100));
}

#[test]
fn contract_images_are_only_sent_after_the_agent_advertises_them() {
    for (plan, accepts) in [(fixture("answer.jsonl"), false), (protocol_fixture("image.jsonl"), true)] {
        let mut rig = open("image", &[&plan]);
        let result = rig.provider.send(Command::SubmitInput {
            request_id: provider::new_request_id(), session_id: rig.session.clone(), display_text: None, effort: None,
            parts: vec![
                SubmissionPart::Text("Inspect the image.".into()),
                SubmissionPart::Image { base64_data: "aW1hZ2U=".into(), media_type: "image/png".into(), size: None },
            ],
        });
        if accepts {
            let Ack::TurnAccepted { turn_id, .. } = result.expect("the agent takes the image") else { panic!("no turn") };
            rig.until(settled(&turn_id));
            let frames = logged_frames(&rig.dir);
            let prompt = frames.iter().find(|frame| frame["method"] == "session/prompt").expect("sent a prompt");
            assert_eq!(prompt["params"]["prompt"], serde_json::json!([
                {"type":"text","text":"Inspect the image."}, {"type":"image","data":"aW1hZ2U=","mimeType":"image/png"}
            ]));
        } else {
            assert!(result.expect_err("images are unavailable").is_unsupported());
            assert!(!logged_frames(&rig.dir).iter().any(|frame| frame["method"] == "session/prompt"));
        }
    }
}

#[test]
fn contract_file_requests_wait_for_permission_and_cannot_follow_a_symlink() {
    let plan = protocol_fixture("files.jsonl");
    let mut rig = open("files", &[&plan]);
    std::fs::write(rig.dir.join("source.txt"), "first\nsecond\nthird\n").unwrap();
    std::fs::write(rig.dir.join("target.txt"), "original").unwrap();
    let outside = rig.dir.with_extension("outside");
    std::fs::write(&outside, "never disclose").unwrap();
    std::os::unix::fs::symlink(&outside, rig.dir.join("escape.txt")).unwrap();
    let turn = rig.submit("Read and write a few files.");
    for (index, choice) in ["allow-once", "allow-once", "reject-once", "allow-once"].into_iter().enumerate() {
        rig.until(|seen| seen.iter().filter(|event| matches!(event, ProviderEvent::ApprovalRequested { .. })).count() > index);
        let approval = rig.seen.iter().filter_map(|event| match event {
            ProviderEvent::ApprovalRequested { approval_id, .. } => Some(approval_id.clone()),
            _ => None,
        }).nth(index).unwrap();
        if index == 1 {
            assert_eq!(std::fs::read_to_string(rig.dir.join("target.txt")).unwrap(), "original", "write is still parked");
        }
        rig.decide(&approval, choice).unwrap();
    }
    rig.until(settled(&turn));
    let frames = logged_frames(&rig.dir);
    let answer = |id| frames.iter().find(|frame| frame["id"] == id).expect("the agent received an answer");
    assert_eq!(answer(71)["result"]["content"], "second\n");
    assert_eq!(answer(72)["result"], serde_json::json!({}));
    assert_eq!(std::fs::read_to_string(rig.dir.join("target.txt")).unwrap(), "approved\n");
    assert!(!rig.dir.join("denied.txt").exists());
    assert_eq!(answer(73)["error"]["code"], 1);
    assert_eq!(answer(74)["error"]["code"], 1);
    assert!(!answer(74).to_string().contains("never disclose"));
    std::fs::remove_file(outside).unwrap();
}

#[test]
fn contract_stop_refuses_new_requests_until_the_turn_settles() {
    let mut rig = open("files-after-stop", &[&protocol_fixture("files-after-stop.jsonl")]);
    std::fs::write(rig.dir.join("target.txt"), "original").unwrap();
    std::fs::write(rig.dir.join("source.txt"), "first\nsecond\nthird\n").unwrap();
    let turn = rig.submit("Watch the build.");
    rig.provider.send(Command::InterruptTurn {
        request_id: provider::new_request_id(), session_id: rig.session.clone(), turn: None, retract: false,
    }).expect("Stop is taken");
    rig.until(settled(&turn));
    assert_eq!(outcome(&rig.seen, &turn), Some(TurnOutcome::Interrupted));
    assert!(!rig.seen.iter().any(|event| matches!(event, ProviderEvent::ApprovalRequested { .. })),
        "requests received after Stop must never be offered");
    assert_eq!(std::fs::read_to_string(rig.dir.join("target.txt")).unwrap(), "original");

    let turn = rig.submit("Read the source file.");
    rig.until(|seen| seen.iter().any(|event| matches!(event, ProviderEvent::ApprovalRequested { .. })));
    let approval = rig.seen.iter().find_map(|event| match event {
        ProviderEvent::ApprovalRequested { approval_id, .. } => Some(approval_id.clone()),
        _ => None,
    }).unwrap();
    rig.decide(&approval, "allow-once").unwrap();
    rig.until(settled(&turn));
    let frames = logged_frames(&rig.dir);
    let answer = |id| frames.iter().find(|frame| frame["id"] == id).expect("the agent received an answer");
    for id in [71, 72] {
        assert_eq!(answer(id)["error"]["code"], 1);
        assert_eq!(answer(id)["error"]["message"], "the turn was stopped");
    }
    assert_eq!(answer(75)["result"]["outcome"]["outcome"], "cancelled");
    assert_eq!(frames.iter().rfind(|frame| frame["id"] == 71).unwrap()["result"]["content"], "second\n");
}

#[test]
fn contract_only_advertised_session_modes_go_over_the_wire() {
    let rig = open("modes", &[&protocol_fixture("modes.jsonl")]);
    let modes = rig.provider.session_modes().expect("advertised modes");
    assert_eq!(modes.current.as_deref(), Some("review"));
    assert_eq!(modes.available[1].name, "Apply");
    assert!(rig.provider.set_session_mode("unadvertised").is_err());
    rig.provider.set_session_mode("apply").expect("agent accepted an advertised mode");
    assert_eq!(rig.provider.session_modes().unwrap().current.as_deref(), Some("apply"));
    let frames = logged_frames(&rig.dir);
    let changes: Vec<_> = frames.iter().filter(|frame| frame["method"] == "session/set_mode").collect();
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0]["params"]["modeId"], "apply");
}

fn logged_frames(dir: &std::path::Path) -> Vec<serde_json::Value> {
    std::fs::read_to_string(dir.join("state/frames.log")).expect("frames").lines()
        .map(|line| serde_json::from_str(line.split_once(' ').unwrap().1).unwrap()).collect()
}

#[test]
fn a_child_that_dies_settles_everything_and_the_session_revives() {
    let mut rig = open("crash", &[&fixture("crash.jsonl"), &fixture("answer.jsonl")]);
    rig.submit("Delete the build cache.");
    rig.until(|seen| seen.iter().any(|event| matches!(event, ProviderEvent::ConnectionLost { .. })));
    let lost = rig.seen.iter().position(|event| matches!(event, ProviderEvent::ConnectionLost { .. })).expect("lost");
    let (approval, _) = tap(&rig.seen[..lost]).expect("the request was waiting");
    let before = rig.transcript();
    assert!(matches!(approval_state(&before), Some(ApprovalState::Cancelled { .. })), "settled before the loss");
    assert!(
        rig.seen[..lost].iter().any(|event| matches!(event, ProviderEvent::Deltas { deltas, .. } if deltas.iter().any(|delta| matches!(delta, Delta::TurnFinished { .. })))),
        "the turn closed before the loss"
    );
    let pending = rig.provider.send(Command::ListPending { session_id: rig.session.clone() }).expect("pending lists");
    assert!(matches!(pending, Ack::PendingWork { approvals, .. } if approvals.is_empty()));
    assert!(rig.decide(&approval, "allow-once").expect_err("refused").is_unknown_approval());
    assert!(rig.provider.stderr_excerpt().iter().any(|line| line.contains("simulated")), "the child's last words");
    // The next send revives the child and re-opens the session.
    let turn = rig.submit("Again.");
    rig.until(settled(&turn));
    assert!(rig.seen.iter().any(|event| matches!(event, ProviderEvent::ConnectionRestored)));
    let frames = std::fs::read_to_string(rig.dir.join("state/frames.log")).expect("frames");
    assert!(frames.lines().any(|line| line.starts_with("1 ") && line.contains("session/load")), "re-opened with session/load");
}

#[test]
fn a_stored_session_reopens_with_its_turns_then_takes_a_prompt() {
    // The folder rides the resume (the app's session row), as the
    // recording's `session/load` names it.
    let (provider, dir) = connected("load", &[&fixture("load.jsonl")]);
    let events = provider.events();
    let ack = provider
        .send(Command::ResumeSession {
            fork: None,
            request_id: provider::new_request_id(),
            session_id: "sess-stored".into(),
            cursor: None,
            metadata_only: false,
            mode: None,
            workspace: Some("/Users/ada/work/acme-web".into()),
            env: Vec::new(),
        })
        .expect("the stored session re-opens");
    assert!(matches!(&ack, Ack::Session { session_id, .. } if session_id == "sess-stored"));
    let mut rig = Rig { provider: ProviderConnection::new(provider), events, session: "sess-stored".into(), seen: Vec::new(), dir };
    while let Ok(event) = rig.events.try_recv() {
        rig.seen.push(event);
    }
    let shape: Vec<&'static str> =
        rig.transcript().turns.iter().map(|turn| if matches!(turn, Turn::User { .. }) { "user" } else { "agent" }).collect();
    assert_eq!(shape, vec!["user", "agent", "user", "agent"], "the history came back before the ack");
    let turn = rig.submit("Where is it called from?");
    rig.until(settled(&turn));
    assert_eq!(outcome(&rig.seen, &turn), Some(TurnOutcome::Completed));
    // A session Baaz has no folder for cannot be re-opened.
    let (provider, _dir) = connected("load-unknown", &[&fixture("load.jsonl")]);
    let refused = provider
        .send(Command::ResumeSession { fork: None, request_id: provider::new_request_id(), session_id: "elsewhere".into(), cursor: None, metadata_only: false, mode: None, workspace: None, env: Vec::new() })
        .expect_err("no folder, no load");
    assert!(refused.is_session_scoped(), "{refused:?}");
}

#[test]
fn every_recording_folds_offline_into_closed_turns() {
    for name in ["answer.jsonl", "permission.jsonl", "permission-deny.jsonl", "plan.jsonl", "cancel.jsonl", "crash.jsonl", "load.jsonl"] {
        let text = std::fs::read_to_string(fixture(name)).expect("fixture reads");
        let replay = provider_acp::replay::fold_recording(&text).unwrap_or_else(|| panic!("{name} is an ACP recording"));
        let mut session = Session::new("", provider_acp::fold::MARK, "", "");
        let mut finished = 0;
        for event in &replay.events {
            if let ProviderEvent::Deltas { deltas, .. } = event {
                for delta in deltas {
                    finished += usize::from(matches!(delta, Delta::TurnFinished { .. }));
                    assert!(session.apply(delta.clone()), "{name}: every delta lands: {delta:?}");
                }
            }
        }
        let assistants = session.turns.iter().filter(|turn| matches!(turn, Turn::Assistant { .. })).count();
        assert!(assistants > 0, "{name}: an agent turn");
        assert_eq!(finished, assistants, "{name}: every turn closed");
        assert!(replay.session_id.is_some(), "{name}: names its session");
    }
    assert!(provider_acp::replay::fold_recording("<-- {\"method\":\"turn/started\"}").is_none(), "another provider's recording");
}

fn protocol_fixture(name: &str) -> String {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name).to_string_lossy().into_owned()
}

#[test]
fn contract_auth_refusal_names_the_command_at_initialize_and_session_new() {
    use provider::registry::{ConfiguredAgent, ConfiguredAgentAuth, ProviderFactory};

    for (fixture, initialize) in [("auth-initialize.jsonl", true), ("auth-open.jsonl", false)] {
        let (dir, program) = stand_in("auth", &[&protocol_fixture(fixture), &self::fixture("answer.jsonl")]);
        let state = std::sync::Arc::new(std::sync::Mutex::new(Default::default()));
        let mut spawn = provider::SessionSpawn::new(ConnectInfo::new("baaz", "0.0.0-test"), dir.clone());
        spawn.program = Some(program);
        spawn.configured_agent = Some(ConfiguredAgent {
            id: "test-agent".into(), command: "my-agent".into(), args: Vec::new(), env: Vec::new(), state: state.clone(),
        });
        let opened = provider_acp::registry::AcpFactory.open(&spawn);
        let error = if initialize {
            match opened {
                Err(error) => error,
                Ok(_) => panic!("initialize asks the user to sign in"),
            }
        } else {
            let mut provider = opened.expect("initialize succeeds");
            let error = provider.send(open_command(&dir, "sign-in-test")).expect_err("session/new asks the user to sign in");
            provider.shutdown();
            error
        };
        assert_eq!(error.hint(), provider::RefusalHint::SignedOut, "{error:?}");
        assert!(error.to_string().contains("`my-agent`"), "{error:?}");
        assert_eq!(state.lock().unwrap().auth, ConfiguredAgentAuth::SignInNeeded { command: "my-agent".into() });
        let mut checked = provider_acp::registry::AcpFactory.open(&spawn).expect("check again creates a fresh child");
        checked.send(open_command(&dir, "check-again")).expect("success verifies sign-in");
        assert_eq!(state.lock().unwrap().auth, ConfiguredAgentAuth::Ready);
        checked.shutdown();
        let frames = logged_frames(&dir);
        assert_eq!(frames.iter().filter(|frame| frame["method"] == "initialize").count(), 2);
        assert!(!frames.iter().any(|frame| matches!(frame["method"].as_str(), Some("authenticate" | "logout"))));
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[test]
fn contract_no_stdio_opens_without_the_bridge_and_the_tool_capability_is_hidden() {
    let (dir, program) = stand_in("no-stdio", &[&protocol_fixture("no-stdio.jsonl")]);
    let adapter = AcpAdapter::new(&program.to_string_lossy(), &[]);
    adapter.set_terminal_relay(provider::McpServer { command: "/test/bridge".into(), socket: dir.join("relay") });
    let mut provider = Provider::new(adapter);
    provider.connect(&ConnectInfo::new("baaz", "0.0.0-test")).expect("initialize succeeds");
    provider.send(open_command(&dir, "without-bridge")).expect("session/new succeeds");
    let frames = std::fs::read_to_string(dir.join("state/frames.log")).expect("agent logged its parameters");
    let state = provider.capabilities().state(Capability::ClientTools).clone();
    provider.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
    assert!(frames.contains(r#""mcpServers": []"#), "{frames}");
    assert!(matches!(state, CapabilityState::Unavailable { .. }), "{state:?}");
}

fn open_command(dir: &std::path::Path, request_id: &str) -> Command {
    Command::OpenSession {
        request_id: request_id.to_owned(), workspace: Some(dir.to_string_lossy().into_owned()),
        model: None, model_provider: None, mode: None, env: Vec::new(),
    }
}

#[test]
fn contract_initialize_rejects_a_version_mismatch_and_times_out_when_silent() {
    let (dir, program) = stand_in("version", &[&protocol_fixture("version-mismatch.jsonl")]);
    let mut provider = Provider::new(AcpAdapter::new(&program.to_string_lossy(), &[]));
    let error = provider.connect(&ConnectInfo::new("baaz", "0.0.0-test")).expect_err("a different major is refused");
    provider.shutdown();
    let _ = std::fs::remove_dir_all(dir);
    assert!(error.to_string().contains("version 2"), "{error:?}");

    let plan = format!("{}#silent-initialize", fixture("answer.jsonl"));
    let (dir, program) = stand_in("silent", &[&plan]);
    let (events, _) = crossbeam_channel::unbounded();
    let child = provider_acp::child::RunningChild::spawn(program.to_str().unwrap(), &[], &[],
        std::sync::Arc::new(std::sync::Mutex::new(provider_acp::child::Shared::new())), events, provider::StderrTail::new(),
    ).expect("agent spawns");
    let deadline = Instant::now() + WAIT;
    while !dir.join("state/frames.log").exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    let error = child.request(provider_acp::wire::INITIALIZE, provider_acp::wire::initialize_params("baaz", "0"),
        Duration::from_secs(1)).expect_err("the request has a deadline");
    child.shutdown();
    let frames = std::fs::read_to_string(dir.join("state/frames.log")).expect("the agent received initialize");
    let _ = std::fs::remove_dir_all(dir);
    assert!(frames.contains("initialize"), "{frames}");
    assert_eq!(error.message, "initialize timed out");
}

/// `OpenSession.env` reaches the agent child. The child
/// started at connect has no session; the open restarts it with the
/// session's variables (a worktree session's port block), which every
/// child the stand-in's wrapper starts records.
#[test]
fn an_open_starts_the_agent_with_the_sessions_env() {
    let (dir, program) = stand_in("env", &[&fixture("answer.jsonl")]);
    let seen = dir.join("env-seen");
    let wrapper = std::fs::read_to_string(&program).expect("wrapper");
    let recording = wrapper.replacen(
        "#!/bin/sh\n",
        &format!(
            "#!/bin/sh\nprintf '%s|%s|%s|%s\\n' \"$BAAZ_WORKTREE_PATH\" \"$BAAZ_PROJECT_ROOT\" \"$BAAZ_PORT\" \"$BAAZ_PORT_COUNT\" >> '{}'\n",
            seen.display()
        ),
        1,
    );
    std::fs::write(&program, recording).expect("recording wrapper");
    let mut provider = Provider::new(AcpAdapter::new(&program.to_string_lossy(), &[]));
    provider.connect(&ConnectInfo::new("baaz", "0.0.0-test")).expect("the stand-in shakes hands");
    let ack = provider
        .send(Command::OpenSession {
            request_id: provider::new_request_id(),
            workspace: Some(dir.to_string_lossy().into_owned()),
            model: None,
            model_provider: None,
            mode: None,
            env: vec![
                ("BAAZ_WORKTREE_PATH".to_owned(), "/w/s-1".to_owned()),
                ("BAAZ_PROJECT_ROOT".to_owned(), "/p".to_owned()),
                ("BAAZ_PORT".to_owned(), "41010".to_owned()),
                ("BAAZ_PORT_COUNT".to_owned(), "10".to_owned()),
            ],
        })
        .expect("the session opens");
    assert!(matches!(ack, Ack::Session { .. }), "opened: {ack:?}");
    provider.shutdown();
    let lines: Vec<String> = std::fs::read_to_string(&seen).expect("recorded").lines().map(str::to_owned).collect();
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(lines, vec!["|||".to_owned(), "/w/s-1|/p|41010|10".to_owned()], "connect's child had none; the session's child has them");
}

/// a resumed session's agent starts with its variables too,
/// as an opened one's does.
#[test]
fn a_resume_starts_the_agent_with_the_sessions_env() {
    let (dir, program) = stand_in("resume-env", &[&fixture("load.jsonl")]);
    let seen = dir.join("env-seen");
    let wrapper = std::fs::read_to_string(&program).expect("wrapper");
    let recording = wrapper.replacen(
        "#!/bin/sh\n",
        &format!("#!/bin/sh\nprintf '%s|%s\\n' \"$BAAZ_WORKTREE_PATH\" \"$BAAZ_PORT\" >> '{}'\n", seen.display()),
        1,
    );
    std::fs::write(&program, recording).expect("recording wrapper");
    let mut provider = Provider::new(AcpAdapter::new(&program.to_string_lossy(), &[]));
    provider.connect(&ConnectInfo::new("baaz", "0.0.0-test")).expect("the stand-in shakes hands");
    let ack = provider
        .send(Command::ResumeSession {
            fork: None,
            request_id: provider::new_request_id(),
            session_id: "sess-stored".into(),
            cursor: None,
            metadata_only: false,
            mode: None,
            workspace: Some("/Users/ada/work/acme-web".into()),
            env: vec![("BAAZ_WORKTREE_PATH".to_owned(), "/w/s-2".to_owned()), ("BAAZ_PORT".to_owned(), "41020".to_owned())],
        })
        .expect("the stored session re-opens");
    assert!(matches!(ack, Ack::Session { .. }), "resumed: {ack:?}");
    provider.shutdown();
    let lines: Vec<String> = std::fs::read_to_string(&seen).expect("recorded").lines().map(str::to_owned).collect();
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(lines, vec!["|".to_owned(), "/w/s-2|41020".to_owned()], "connect's child had none; the resumed one has them");
}
