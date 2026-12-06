//! Contended provider connections over real stdin/stdout pipes.
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use provider::{Ack, Command, ConnectInfo, Provider, ProviderAdapter, ProviderError, SubmissionPart};

const WAIT: Duration = Duration::from_secs(15);

#[derive(Clone, Copy, Debug)]
enum Agent { ClaudeCode, Codex, Muse }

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
    let dialect = match agent { Agent::ClaudeCode => "claude", Agent::Codex => "codex", Agent::Muse => "muse" };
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

    fn stop(&self) -> Command {
        Command::InterruptTurn {
            request_id: provider::new_request_id(), session_id: self.session.clone(),
            turn: Some("t-1".into()), retract: false,
        }
    }

    fn start_blocked(&self, agent: Agent) -> thread::JoinHandle<Result<Ack, ProviderError>> {
        std::fs::write(self.dir.join("state/submitting"), "").unwrap();
        let submit = self.submit("x".repeat(2 * 1024 * 1024));
        let lane = self.lane.clone();
        let worker = thread::spawn(move || lane.send(submit));
        let marker = self.dir.join("state/blocked");
        assert!(wait_for(&marker, WAIT), "{agent:?} never reached its blocking read");
        // For the pipe test, the script pauses after reading only the first byte.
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
    let stop = setup.stop();
    let lane = setup.lane.clone();
    let worker = thread::spawn(move || lane.send(stop));
    // A full pipe cannot carry another frame until the child reads again.
    // It resumes reading but withholds the submit answer until Stop arrives.
    let landed = wait_for(&setup.dir.join("state/interrupted"), SECOND);
    std::fs::write(setup.dir.join("state/release"), "").unwrap();
    let result = worker.join().unwrap();
    let _ = submit.join().unwrap();
    assert!(landed, "{agent:?} did not receive the interrupt within one second: {result:?}");
    assert!(result.is_ok(), "{agent:?}: {result:?}");
}

#[test]
fn claude_stop_mid_submit() { stop_mid_submit(Agent::ClaudeCode); }
#[test]
fn codex_stop_mid_submit() { stop_mid_submit(Agent::Codex); }
#[test]
fn muse_stop_mid_submit() { stop_mid_submit(Agent::Muse); }

#[test]
fn quit_ends_a_nonreading_child_before_submit_returns() {
    let setup = BusyLane::open(Agent::ClaudeCode, "rpc-quit");
    let submit = setup.start_blocked(Agent::ClaudeCode);
    let lane = setup.lane.clone();
    let (done, answer) = crossbeam_channel::bounded(1);
    let quit = thread::spawn(move || { lane.shutdown(); done.send(()).unwrap(); });
    let ended = answer.recv_timeout(SECOND).is_ok();
    std::fs::write(setup.dir.join("state/release"), "").unwrap();
    quit.join().unwrap();
    let _ = submit.join().unwrap();
    assert!(ended, "quit waited for the command lock");
    assert!(setup.dir.join("state/terminated").exists(), "quit only returned after hanging up");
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
            let jobs: Vec<_> = [setup.submit(round.to_string()), decide, setup.stop()].into_iter()
                .map(|command| scope.spawn(|| { barrier.wait(); setup.lane.send(command) })).collect();
            for job in jobs { job.join().unwrap().expect("each command is acknowledged"); }
        });
    }
    let wire = std::fs::read_to_string(setup.dir.join("state/methods")).unwrap();
    for method in ["turn/start", "approval/decide", "turn/interrupt"] {
        assert_eq!(wire.lines().filter(|line| *line == method).count(), 200, "{method}");
    }
}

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
    executable(&program, "sleep 11\necho 'codex-cli 0.200.0'");
    let mut adapter = provider_codex::CodexAdapter::new(program.to_str().unwrap());
    let started = Instant::now();
    let result = adapter.connect(&info());
    assert!(started.elapsed() < Duration::from_secs(10), "version waited past its deadline");
    assert!(result.unwrap_err().to_string().contains("timed out"));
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
    let stop = setup.stop();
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
    match saved {
        Some(value) => std::env::set_var(name, value),
        None => std::env::remove_var(name),
    }
    std::fs::remove_dir_all(dir).unwrap();
    assert_eq!(resolved, Some(agent));
}
