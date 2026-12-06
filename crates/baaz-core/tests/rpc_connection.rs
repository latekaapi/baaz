//! Contended provider connections over real stdin/stdout pipes.
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use provider::{Ack, Command, ConnectInfo, Provider, ProviderAdapter, ProviderError, SubmissionPart};

const WAIT: Duration = Duration::from_secs(15);

#[derive(Clone, Copy, Debug)]
enum Agent { ClaudeCode, Codex, Muse, Acp }

fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../baaz/tests/fixtures/conformance")
}

fn scratch(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("baaz-rpc-{tag}-{}", provider::new_request_id()));
    std::fs::create_dir_all(dir.join("state")).unwrap();
    dir
}

fn executable(path: &Path, body: &str) {
    std::fs::write(path.with_extension("plan.sh"), body).unwrap();
    std::os::unix::fs::symlink(fixtures().join("stand_in.sh"), path).unwrap();
}

fn info() -> ConnectInfo { ConnectInfo::new("baaz", "0.0.0-test") }

fn connect(agent: Agent, mode: &str) -> (Provider, PathBuf, Option<provider_muse::MuseHub>) {
    let dir = scratch(mode);
    let path = dir.join("stand-in");
    let dialect = match agent { Agent::ClaudeCode => "claude", Agent::Codex => "codex", Agent::Muse => "muse", Agent::Acp => "acp" };
    executable(&path, &format!("exec /usr/bin/env python3 '{}' {dialect} {mode} '{}' \"$@\"",
        fixtures().join("rpc_busy.py").display(), dir.join("state").display()));
    let program = path.to_str().unwrap();
    let home = dir.join("owner");
    std::fs::create_dir_all(&home).unwrap();
    let (mut provider, hub) = match agent {
        Agent::ClaudeCode => (Provider::new(provider_claude_code::ClaudeCodeAdapter::new(program)
            .with_home(home).with_config_dir(dir.join("claude-home"))), None),
        Agent::Codex => {
            let adapter = provider_codex::CodexAdapter::new(program).with_home(home);
            adapter.set_state_dir(dir.join("state-dir"));
            (Provider::new(adapter), None)
        }
        Agent::Acp => (Provider::new(provider_acp::AcpAdapter::new(program, &[])), None),
        Agent::Muse => {
            let hub = provider_muse::MuseHub::connect(program, &info()).unwrap();
            (Provider::new(hub.lane()), Some(hub))
        }
    };
    provider.connect(&info()).unwrap();
    (provider, dir, hub)
}

use std::sync::Arc;
use std::thread;

const SECOND: Duration = Duration::from_secs(1);

fn wait_for(file: &Path, limit: Duration) -> bool {
    let deadline = Instant::now() + limit;
    while Instant::now() < deadline {
        if file.is_file() {
            return true;
        }
        thread::sleep(Duration::from_millis(3));
    }
    file.is_file()
}

struct BusyLane {
    lane: Arc<provider::ProviderConnection>,
    session: String,
    dir: PathBuf,
    hub: Option<provider_muse::MuseHub>,
}

impl BusyLane {
    fn open(agent: Agent, mode: &str) -> Self {
        let (provider, dir, hub) = connect(agent, mode);
        let lane = Arc::new(provider::ProviderConnection::new(provider));
        let ack = lane.send(Command::OpenSession {
            request_id: provider::new_request_id(), workspace: Some(dir.to_string_lossy().into_owned()),
            model: None, model_provider: None, mode: None, env: Vec::new(),
        }).expect("session opens");
        let Ack::Session { session_id: session, .. } = ack else { panic!("{ack:?}") };
        Self { lane, session, dir, hub }
    }

    fn submit(&self, text: String) -> Command {
        Command::SubmitInput {
            request_id: provider::new_request_id(), session_id: self.session.clone(),
            parts: vec![SubmissionPart::Text(text)], display_text: None, effort: None,
        }
    }

    fn stop(&self, turn: Option<&str>) -> Command {
        Command::InterruptTurn {
            request_id: provider::new_request_id(), session_id: self.session.clone(),
            turn: turn.map(str::to_owned), retract: false,
        }
    }

    fn start_blocked(&self, agent: Agent) -> thread::JoinHandle<Result<Ack, ProviderError>> {
        std::fs::write(self.dir.join("state/submitting"), "").unwrap();
        let submit = self.submit("x".repeat(2 * 1024 * 1024));
        let lane = self.lane.clone();
        let worker = thread::spawn(move || lane.send(submit));
        let marker = self.dir.join("state/blocked");
        assert!(wait_for(&marker, WAIT), "{agent:?} never reached its blocking read");
        // The child pauses within the large frame, with most of it still unwritten.
        assert!(!worker.is_finished(), "submit must still be in flight");
        worker
    }
}

impl Drop for BusyLane {
    fn drop(&mut self) {
        self.lane.shutdown();
        if let Some(hub) = &self.hub {
            hub.shutdown();
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn stop_mid_submit(agent: Agent) {
    let setup = BusyLane::open(agent, "rpc-busy");
    let submit = setup.start_blocked(agent);
    let stop = setup.stop(matches!(agent, Agent::Muse).then_some("t-1"));
    let lane = setup.lane.clone();
    let (starting, started) = crossbeam_channel::bounded(0);
    let worker = thread::spawn(move || { starting.send(()).unwrap(); lane.send(stop) });
    started.recv().unwrap();
    std::fs::write(setup.dir.join("state/drain"), "").unwrap();
    // A full pipe cannot carry another frame until the child reads again.
    // It resumes reading but withholds the submit answer until Stop arrives.
    let landed = wait_for(&setup.dir.join("state/interrupted"), SECOND);
    std::fs::write(setup.dir.join("state/release"), "").unwrap();
    let result = worker.join().unwrap();
    let _ = submit.join().unwrap();
    assert!(landed, "{agent:?} did not receive the interrupt within one second: {result:?}");
    assert!(result.is_ok(), "{agent:?}: {result:?}");
    if matches!(agent, Agent::Codex) {
        assert_eq!(std::fs::read_to_string(setup.dir.join("state/target")).unwrap(), "t-1");
    }
}

#[test]
fn claude_stop_mid_submit() { stop_mid_submit(Agent::ClaudeCode); }
#[test]
fn codex_stop_mid_submit() { stop_mid_submit(Agent::Codex); }
#[test]
fn muse_stop_mid_submit() { stop_mid_submit(Agent::Muse); }

fn stop_behind_a_full_pipe(agent: Agent, known_turn: bool) {
    let setup = BusyLane::open(agent, "rpc-quit");
    let submit = setup.start_blocked(agent);
    let stop = setup.stop(known_turn.then_some("t-1"));
    let lane = setup.lane.clone();
    let (done, stopped) = crossbeam_channel::bounded(1);
    let worker = thread::spawn(move || done.send(lane.send(stop)).unwrap());
    let result = stopped.recv_timeout(SECOND);
    std::fs::write(setup.dir.join("state/release"), "").unwrap();
    let sent = submit.join().unwrap();
    worker.join().unwrap();
    assert!(result.expect("Stop waited for the occupied writer").is_err());
    if !known_turn {
        assert!(sent.is_err(), "the stopped prompt was admitted after the reader resumed");
    }
    assert!(!wait_for(&setup.dir.join("state/interrupted"), SECOND), "a rejected Stop was delivered later");
}

#[test]
fn codex_stop_without_a_turn_id_does_not_wait_for_a_full_pipe() {
    stop_behind_a_full_pipe(Agent::Codex, false);
}

#[test]
fn codex_stop_does_not_wait_for_a_full_pipe() { stop_behind_a_full_pipe(Agent::Codex, true); }

#[test]
fn muse_stop_does_not_wait_for_a_full_pipe() { stop_behind_a_full_pipe(Agent::Muse, true); }

#[test]
fn quit_ends_a_nonreading_child_before_submit_returns() {
    let setup = BusyLane::open(Agent::ClaudeCode, "rpc-quit");
    let submit = setup.start_blocked(Agent::ClaudeCode);
    let lane = setup.lane.clone();
    let (done, answer) = crossbeam_channel::bounded(1);
    let quit = thread::spawn(move || { lane.shutdown(); done.send(()).unwrap(); });
    let ended = answer.recv_timeout(SECOND).is_ok();
    let reaped_on_return = setup.dir.join("state/terminated").exists();
    std::fs::write(setup.dir.join("state/release"), "").unwrap();
    quit.join().unwrap();
    let _ = submit.join().unwrap();
    assert!(ended, "quit waited for the command lock");
    assert!(reaped_on_return, "quit returned while the child was alive");
}

#[test]
fn submit_decide_and_interrupt_share_the_pipe_for_200_rounds() {
    let setup = BusyLane::open(Agent::Muse, "rpc-stress");
    for round in 0..200 {
        let decide = Command::DecideApproval {
            request_id: provider::new_request_id(), session_id: setup.session.clone(),
            approval: "a-1".into(), choice: "allow".into(), feedback: None,
            stage_token: Some(r#"{"approvalId":"a-1","sourceIndex":0}"#.into()),
        };
        let barrier = std::sync::Barrier::new(3);
        thread::scope(|scope| {
            let jobs: Vec<_> = [setup.submit(round.to_string()), decide, setup.stop(Some("t-1"))].into_iter()
                .map(|command| scope.spawn(|| { barrier.wait(); setup.lane.send(command) })).collect();
            for job in jobs { job.join().unwrap().expect("each command is acknowledged"); }
        });
    }
    let wire = std::fs::read_to_string(setup.dir.join("state/methods")).unwrap();
    for method in ["turn/start", "approval/decide", "turn/interrupt"] {
        assert_eq!(wire.lines().filter(|line| *line == method).count(), 200, "{method}");
    }
}

fn stop_and_decide_during_submissions(agent: Agent, choice: &str) {
    let setup = BusyLane::open(agent, "approval-rounds");
    let events = setup.lane.lock().unwrap().events();
    let entered = matches!(agent, Agent::ClaudeCode).then(|| {
        let (entered, receiver) = crossbeam_channel::unbounded();
        setup.lane.observe_sends_for_test(entered);
        receiver
    });
    for round in 1..=200 {
        let gate = std::sync::Barrier::new(3);
        thread::scope(|scope| {
            let prompt = if matches!(agent, Agent::ClaudeCode) {
                format!("held-round-{round} {}", "x".repeat(256 * 1024))
            } else { round.to_string() };
            let submit = scope.spawn(|| setup.lane.send(setup.submit(prompt)));
            let deadline = Instant::now() + WAIT;
            let approval = loop {
                if let provider::ProviderEvent::ApprovalRequested { approval_id, .. } = events.recv_deadline(deadline).expect("child approval") {
                    break approval_id;
                }
            };
            assert_eq!(approval, format!("ask-{round}"));
            let decide = Command::DecideApproval {
                request_id: provider::new_request_id(), session_id: setup.session.clone(),
                approval, choice: choice.into(), feedback: None, stage_token: None,
            };
            assert!(!submit.is_finished(), "submit must still be waiting on the child");
            let decision = scope.spawn(|| { gate.wait(); setup.lane.send(decide) });
            let stop = scope.spawn(|| {
                gate.wait();
                setup.lane.send(Command::InterruptTurn {
                    request_id: provider::new_request_id(), session_id: setup.session.clone(), turn: None, retract: false,
                })
            });
            gate.wait();
            if let Some(entered) = &entered {
                assert_eq!(entered.recv_deadline(deadline).unwrap(), "submit-input");
                let mut contenders = [entered.recv_deadline(deadline).unwrap(), entered.recv_deadline(deadline).unwrap()];
                contenders.sort_unstable();
                assert_eq!(contenders, ["decide-approval", "interrupt-turn"]);
                assert!(!submit.is_finished(), "both contenders must enter the connection before Submit finishes");
                std::fs::write(setup.dir.join(format!("state/drain-{round}")), "").unwrap();
            }
            stop.join().unwrap().expect("stop the current turn");
            submit.join().unwrap().unwrap();
            decision.join().unwrap().unwrap();
            let target = format!("turn-{round}");
            loop {
                if let provider::ProviderEvent::Deltas { deltas, .. } = events.recv_deadline(deadline).expect("turn finished") {
                    if deltas.iter().any(|d| matches!(d, aui_protocol::Delta::TurnFinished { turn_id, .. } if turn_id == &target)) {
                        break;
                    }
                }
            }
        });
    }
    let log = std::fs::read_to_string(setup.dir.join("state/methods")).unwrap();
    for action in ["submit", "decide", "stop"] {
        assert_eq!(log.lines().filter(|line| *line == action).count(), 200, "{agent:?} {action}");
    }
}

#[test]
fn claude_stops_and_decides_during_200_submissions() { stop_and_decide_during_submissions(Agent::ClaudeCode, "allow"); }

#[test]
fn codex_stops_and_decides_during_200_submissions() { stop_and_decide_during_submissions(Agent::Codex, "accept"); }

#[test]
fn opening_two_lanes_probes_an_unchanged_binary_once() {
    let dir = scratch("version-cache");
    let program = dir.join("stand-in");
    let calls = dir.join("calls");
    executable(&program, &format!("echo called >> '{}'\necho 'codex-cli 0.200.0'", calls.display()));
    for _ in 0..2 {
        let mut adapter = provider_codex::CodexAdapter::new(program.to_str().unwrap());
        adapter.connect(&info()).expect("version");
    }
    assert_eq!(std::fs::read_to_string(&calls).unwrap().lines().count(), 1);
    // Replace the link at the same path. Its new target has a different
    // timestamp and exits unsuccessfully, so the cached success must expire.
    std::fs::remove_file(&program).unwrap();
    std::os::unix::fs::symlink("/usr/bin/false", &program).unwrap();
    let mut changed = provider_codex::CodexAdapter::new(program.to_str().unwrap());
    assert!(changed.connect(&info()).is_err());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn version_probe_ends_a_sleeping_process_group() {
    let dir = scratch("version-timeout");
    let program = dir.join("stand-in");
    let pid_file = dir.join("sleeper");
    executable(&program, &format!("sleep 11 &\necho $! > '{}'\nwait\necho 'codex-cli 0.200.0'", pid_file.display()));
    let mut adapter = provider_codex::CodexAdapter::new(program.to_str().unwrap());
    let started = Instant::now();
    let result = adapter.connect(&info());
    assert!(started.elapsed() < Duration::from_secs(10), "version waited past its deadline");
    assert!(result.unwrap_err().to_string().contains("timed out"));
    let pid: i32 = std::fs::read_to_string(pid_file).unwrap().trim().parse().unwrap();
    // Signal zero checks the recorded descendant without sending it a signal.
    assert_eq!(unsafe { libc::kill(pid, 0) }, -1, "the sleeping descendant survived the timeout");
    assert_eq!(std::io::Error::last_os_error().raw_os_error(), Some(libc::ESRCH));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn stderr_on_loss_returns_while_a_command_is_in_flight() {
    let setup = BusyLane::open(Agent::Codex, "rpc-busy");
    let submit = setup.start_blocked(Agent::Codex);
    let lane = setup.lane.clone();
    let (tx, rx) = crossbeam_channel::bounded(1);
    let worker = thread::spawn(move || tx.send(lane.stderr_excerpt()).unwrap());
    let excerpt = rx.recv_timeout(SECOND);
    std::fs::write(setup.dir.join("state/release"), "").unwrap();
    let _ = submit.join().unwrap();
    worker.join().unwrap();
    assert!(excerpt.expect("stderr waited for submit").is_empty());
}

#[test]
fn stop_hangs_up_claude_when_the_pipe_stays_full() {
    let setup = BusyLane::open(Agent::ClaudeCode, "rpc-quit");
    let submit = setup.start_blocked(Agent::ClaudeCode);
    let stop = setup.stop(None);
    let lane = setup.lane.clone();
    let worker = thread::spawn(move || lane.send(stop));
    let killed = wait_for(&setup.dir.join("state/terminated"), SECOND);
    std::fs::write(setup.dir.join("state/release"), "").unwrap();
    worker.join().unwrap().expect("Stop settles");
    let _ = submit.join().unwrap();
    assert!(killed, "the nonreading child outlived Stop");
}

#[test]
fn quit_reaps_a_replacement_blocked_in_its_handshake() {
    let setup = BusyLane::open(Agent::Codex, "rpc-revive");
    let events = setup.lane.lock().unwrap().events();
    assert!(setup.lane.send(setup.submit("exit".into())).is_err());
    let deadline = Instant::now() + WAIT;
    while !matches!(events.recv_deadline(deadline).expect("child loss"), provider::ProviderEvent::ConnectionLost { .. }) {}
    let lane = setup.lane.clone();
    let command = Command::FollowSession { session_id: setup.session.clone(), after: None };
    let worker = thread::spawn(move || lane.send(command));
    assert!(wait_for(&setup.dir.join("state/reviving"), WAIT), "the new process reached initialize");
    let lane = setup.lane.clone();
    let quit = thread::spawn(move || lane.shutdown());
    let killed = wait_for(&setup.dir.join("state/terminated"), SECOND);
    std::fs::write(setup.dir.join("state/release"), "").unwrap();
    quit.join().unwrap();
    assert!(worker.join().unwrap().is_err());
    assert!(killed, "quit left the handshaking replacement alive");
}

#[test]
fn a_configured_lane_resolves_its_command_without_a_declared_binary() {
    let dir = scratch("configured-command");
    let agent = dir.join("test-agent");
    std::fs::write(&agent, "").unwrap();
    let id = baaz_core::providers::ProviderId::parse_known("acp").unwrap();
    let name = id.descriptor().command_env.unwrap();
    let saved = std::env::var_os(name);
    std::env::set_var(name, format!("{} --test-argument", agent.display()));
    let resolved = baaz_core::providers::resolve_program(id);
    let source = baaz_core::providers::installed_cli(id).map(|cli| cli.how);
    match saved {
        Some(value) => std::env::set_var(name, value),
        None => std::env::remove_var(name),
    }
    std::fs::remove_dir_all(dir).unwrap();
    assert_eq!(resolved, Some(agent));
    assert_eq!(source, Some(provider::env_path::Found::Env(name)));
}

#[test]
fn a_bare_shared_override_resolves_on_path() {
    // Use a child test process so its cached login path and environment are local.
    const NAME: &str = "stand-in-nightly";
    if std::env::var_os("TEST_SHARED_OVERRIDE").is_some() {
        let id = baaz_core::providers::ProviderId::parse_known("muse").unwrap();
        let expected = PathBuf::from(std::env::var_os("TEST_SHARED_OVERRIDE").unwrap()).join(NAME);
        assert_eq!(baaz_core::providers::shared_program(id, NAME).unwrap(), expected);
        return;
    }
    let dir = scratch("bare-shared");
    std::fs::write(dir.join(NAME), "").unwrap();
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "a_bare_shared_override_resolves_on_path"])
        .env("TEST_SHARED_OVERRIDE", &dir).env("BAAZ_LOGIN_PATH", &dir)
        .env("BAAZ_MUSE", NAME).env_remove("MUSE_BIN").status().unwrap();
    std::fs::remove_dir_all(dir).unwrap();
    assert!(status.success());
}

#[test]
fn an_unreadable_version_is_probed_again() {
    for first in ["", "wrapper still initializing"] {
        let dir = scratch("version-retry");
        let program = dir.join("stand-in");
        let marker = dir.join("first");
        executable(&program, &format!("if test -e '{0}'; then echo 'codex-cli 0.200.0'; else touch '{0}'; echo '{first}'; fi", marker.display()));
        let mut adapter = provider_codex::CodexAdapter::new(program.to_str().unwrap());
        assert!(adapter.connect(&info()).is_err());
        adapter.connect(&info()).expect("the wrapper now reports its version");
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[test]
fn a_delayed_codex_interrupt_reply_can_confirm_delivery() { delayed_reply(Agent::Codex); }

#[test]
fn a_delayed_muse_interrupt_reply_can_confirm_delivery() { delayed_reply(Agent::Muse); }

fn delayed_reply(agent: Agent) {
    let setup = BusyLane::open(agent, "slow-reply");
    setup.lane.send(setup.stop(Some("t-1"))).expect("the child confirmed Stop");
    assert!(setup.dir.join("state/interrupted").exists());
}

#[test]
fn early_stop_uses_the_new_start_answer_after_a_completed_turn() {
    let setup = BusyLane::open(Agent::Codex, "answer-first");
    setup.lane.send(setup.submit("first".into())).unwrap();
    let submit = setup.start_blocked(Agent::Codex);
    let lane = setup.lane.clone();
    let stop = Command::InterruptTurn {
        request_id: provider::new_request_id(), session_id: setup.session.clone(), turn: None, retract: false,
    };
    let (done, result) = crossbeam_channel::bounded(1);
    let worker = thread::spawn(move || done.send(lane.send(stop)).unwrap());
    // The child has neither read the new prompt nor supplied its turn id.
    let early = result.recv_timeout(Duration::from_millis(100));
    std::fs::write(setup.dir.join("state/drain"), "").unwrap();
    submit.join().unwrap().unwrap();
    let ack = early.unwrap_or_else(|_| result.recv_timeout(SECOND).unwrap());
    worker.join().unwrap();
    ack.unwrap();
    assert_eq!(std::fs::read_to_string(setup.dir.join("state/target")).unwrap(), "current");
}

#[test]
fn a_timed_out_claude_prompt_cannot_execute_after_failure() {
    let setup = BusyLane::open(Agent::ClaudeCode, "rpc-timeout");
    let submit = setup.start_blocked(Agent::ClaudeCode);
    assert!(submit.join().unwrap().is_err());
    std::fs::write(setup.dir.join("state/release"), "").unwrap();
    assert!(!wait_for(&setup.dir.join("state/prompt-read"), SECOND), "a failed prompt reached the child");
}

#[test]
fn a_timed_out_claude_approval_cannot_reach_the_child_later() {
    let setup = BusyLane::open(Agent::ClaudeCode, "approval-timeout");
    let events = setup.lane.lock().unwrap().events();
    setup.lane.send(setup.submit("ask".into())).unwrap();
    let deadline = Instant::now() + WAIT;
    while !matches!(events.recv_deadline(deadline).expect("approval"), provider::ProviderEvent::ApprovalRequested { .. }) {}
    std::fs::write(setup.dir.join("state/submitting"), "").unwrap();
    let result = setup.lane.send(Command::DecideApproval {
        request_id: "decision".into(), session_id: setup.session.clone(), approval: "ask".into(),
        choice: "deny".into(), feedback: Some("x".repeat(2 * 1024 * 1024)), stage_token: None,
    });
    assert!(result.is_err());
    std::fs::write(setup.dir.join("state/release"), "").unwrap();
    assert!(!wait_for(&setup.dir.join("state/decision-read"), SECOND), "a failed answer was delivered");
}

#[test]
fn quit_reaps_an_acp_replacement_during_initialize() {
    let setup = BusyLane::open(Agent::Acp, "rpc-revive");
    let events = setup.lane.lock().unwrap().events();
    let _ = setup.lane.send(setup.submit("exit".into()));
    let limit = Instant::now() + WAIT;
    while !matches!(events.recv_deadline(limit).expect("child loss"), provider::ProviderEvent::ConnectionLost { .. }) {}
    let lane = setup.lane.clone();
    let follow = Command::FollowSession { session_id: setup.session.clone(), after: None };
    let worker = thread::spawn(move || lane.send(follow));
    assert!(wait_for(&setup.dir.join("state/reviving"), WAIT));
    setup.lane.shutdown();
    let killed = setup.dir.join("state/terminated").exists();
    std::fs::write(setup.dir.join("state/release"), "").unwrap();
    assert!(worker.join().unwrap().is_err());
    assert!(killed, "quit returned before the handshaking agent was reaped");
}

#[test]
fn acp_cancel_after_turn_running_follows_the_prompt() {
    let setup = BusyLane::open(Agent::Acp, "acp-order");
    let events = setup.lane.lock().unwrap().events();
    let submit = setup.submit("x".repeat(2 * 1024 * 1024));
    let lane = setup.lane.clone();
    let worker = thread::spawn(move || lane.send(submit));
    let limit = Instant::now() + WAIT;
    while !matches!(events.recv_deadline(limit).expect("running turn"), provider::ProviderEvent::TurnRunning { .. }) {}
    setup.lane.send(setup.stop(Some("t-1"))).unwrap();
    worker.join().unwrap().unwrap();
    assert!(wait_for(&setup.dir.join("state/interrupted"), WAIT));
    let methods = std::fs::read_to_string(setup.dir.join("state/methods")).unwrap();
    assert!(methods.contains("session/prompt\nsession/cancel"), "{methods}");
}
