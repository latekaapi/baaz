//! `provider-acp` — any Agent Client Protocol agent behind the provider
//! seam.
//!
//! ACP is JSON-RPC over the agent's stdio: the client shakes hands
//! (`initialize`), opens or re-opens a session (`session/new`,
//! `session/load`), sends one prompt per turn (`session/prompt`, answered
//! when the turn ends) and may cancel it (`session/cancel`); the agent
//! reports everything as `session/update` notifications and asks before a
//! tool runs (`session/request_permission`). One adapter covers every agent
//! with an ACP mode — Gemini CLI, OpenCode and the rest — instead of a crate
//! each.
//!
//! The adapter stands on the shared runtime ([`provider::runtime`]: spawn in
//! a new session, group kill, the pid ledger, the line reader, the stdin
//! writer, the request map, the guarded pump) and the shared transcript
//! builder ([`transcript_core`]); what is ACP's own is the frames
//! ([`wire`]), the fold from updates to blocks ([`fold`]), the capability
//! table its handshake fills ([`caps`]), and its registration
//! ([`registry`]).
//!
//! Baaz supplies the command, arguments, and environment for the configured
//! agent. The provider is offered once at least one agent is configured.
//!
//! Every wire spelling lives in this crate; nothing outside it names an
//! ACP method or field.

#![deny(missing_docs)]
#![deny(rustdoc::broken_intra_doc_links)]

pub mod caps;
pub mod child;
pub mod fold;
mod files;
pub mod registry;
pub mod replay;
pub mod wire;

use std::sync::{Arc, Mutex};
use provider::registry::{ConfiguredAgentAuth, ConfiguredAgentState};
use provider::runtime::deadlines;

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use crossbeam_channel::{unbounded, Receiver, Sender};
use provider::{
    Ack, CapabilitySet, Command, ConnectInfo, Handshake, McpServer, PendingApproval, ProviderAdapter, ProviderError,
    ProviderEvent, ProviderId, Refusal, RefusalHint, Severity, SubmissionPart,
};
use serde_json::Value;

use child::{lock, RunningChild, RpcError, Shared};
use fold::{AcpFold, Ending};
use wire::AgentHandshake;

/// How long an agent may take to answer `initialize`: an agent started
/// through a package runner fetches itself first.
use deadlines::ACP_INITIALIZE as INITIALIZE_TIMEOUT;

/// How long `session/new` and `session/load` may take (a load streams the
/// whole stored session first).
use deadlines::APP_SERVER as SESSION_TIMEOUT;

/// The configured agent that owns a Baaz ACP session id, if it has one.
pub fn configured_agent_id(session_id: &str) -> Option<&str> {
    let (agent_id, wire_id) = session_id.strip_prefix("acp-")?.split_once('.')?;
    (!agent_id.is_empty() && !wire_id.is_empty()).then_some(agent_id)
}

fn app_session_id(agent_id: Option<&str>, wire_id: &str) -> String {
    match agent_id {
        Some(agent_id) => format!("acp-{agent_id}.{}", URL_SAFE_NO_PAD.encode(wire_id)),
        None => wire_id.to_owned(),
    }
}

/// Where the session runs: its id as the app knows it, and its folder.
#[derive(Clone, Debug)]
struct Place {
    session: String,
    cwd: String,
}

/// One ACP agent: neutral commands in, one agent child per session,
/// neutral acks and events out.
pub struct AcpAdapter {
    program: String,
    args: Vec<String>,
    configured_agent: Option<String>,
    configured_command: Option<String>,
    configured_state: Arc<Mutex<ConfiguredAgentState>>,
    configured_env: Vec<(String, String)>,
    tx: Sender<ProviderEvent>,
    rx: Receiver<ProviderEvent>,
    shared: Arc<Mutex<Shared>>,
    child: Mutex<Option<Arc<RunningChild>>>,
    owner: provider::runtime::ChildOwner,
    handshake: Mutex<Option<AgentHandshake>>,
    client: Mutex<Option<ConnectInfo>>,
    place: Mutex<Option<Place>>,
    relay: Mutex<Option<McpServer>>,
    stderr: provider::StderrTail,
    /// The session's `OpenSession.env` (or `ResumeSession.env`), which
    /// every agent child after the open or resume starts with (the child
    /// started at connect is restarted with it).
    env: Mutex<Vec<(String, String)>>,
}

impl AcpAdapter {
    /// The agent `program args…`. Nothing runs until
    /// [`ProviderAdapter::connect`].
    pub fn new(program: &str, args: &[String]) -> Self {
        let (tx, rx) = unbounded();
        Self {
            program: program.to_owned(),
            args: args.to_vec(),
            configured_agent: None,
            configured_command: None,
            configured_state: Default::default(),
            configured_env: Vec::new(),
            tx,
            rx,
            shared: Arc::new(Mutex::new(Shared::new())),
            child: Mutex::new(None),
            owner: Default::default(),
            handshake: Mutex::new(None),
            client: Mutex::new(None),
            place: Mutex::new(None),
            relay: Mutex::new(None),
            stderr: provider::StderrTail::new(),
            env: Mutex::new(Vec::new()),
        }
    }

    /// Identify the configured agent and supply the environment for every spawn.
    /// Namespacing the local session id lets two agents return the same wire id.
    pub fn configured(mut self, agent_id: String, env: Vec<(String, String)>) -> Self {
        self.configured_agent = Some(agent_id);
        self.configured_env = env;
        self
    }

    pub(crate) fn with_configured_state(mut self, command: String, state: Arc<Mutex<ConfiguredAgentState>>) -> Self {
        self.configured_command = Some(command);
        self.configured_state = state;
        self
    }

    /// Give sessions that accept stdio MCP the terminal relay's bridge.
    pub fn set_terminal_relay(&self, relay: McpServer) {
        *self.relay.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(relay);
    }

    /// The child's pid, while one runs (tests).
    pub fn pid(&self) -> Option<u32> {
        self.child.lock().ok()?.as_deref().map(RunningChild::pid)
    }

    fn handshake(&self) -> Option<AgentHandshake> {
        self.handshake.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone()
    }

    fn place(&self) -> Option<Place> {
        self.place.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone()
    }

    /// The MCP servers a session gets: the terminal relay's bridge, its
    /// `--session` naming `bridge_session`.
    fn servers(&self, bridge_session: &str) -> Vec<wire::StdioServer> {
        if !self.handshake().is_some_and(|handshake| handshake.stdio_mcp) {
            return Vec::new();
        }
        let relay = self.relay.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone();
        relay
            .map(|relay| wire::StdioServer {
                name: "baaz".into(),
                command: relay.command.to_string_lossy().into_owned(),
                args: vec![
                    "--terminal".into(),
                    "--socket".into(),
                    relay.socket.to_string_lossy().into_owned(),
                    "--session".into(),
                    bridge_session.to_owned(),
                ],
                env: vec![(provider::bridge_token::ENV.to_owned(), provider::bridge_token::token_for(bridge_session))],
            })
            .into_iter()
            .collect()
    }

    fn note_opened(&self, servers: &[wire::StdioServer]) {
        let has_relay = self.relay.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).is_some();
        let mut state = self.configured_state.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        state.auth = ConfiguredAgentAuth::Ready;
        if has_relay {
            state.bridge_given = Some(!servers.is_empty());
        }
    }

    fn sign_in_required(&self) -> ProviderError {
        let command = self.configured_command.as_ref().unwrap_or(&self.program);
        self.configured_state.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).auth =
            ConfiguredAgentAuth::SignInNeeded { command: command.clone() };
        ProviderError::launch_refusal(
            RefusalHint::SignedOut,
            "Sign-in needed",
            format!("Sign in using the agent's command `{command}`, then check again."),
        )
    }

    /// The child's last stderr line, for a failure's reason.
    fn last_words(&self) -> String {
        self.stderr.lines().last().map(|line| format!(" ({})", line.trim())).unwrap_or_default()
    }

    /// Start the child and update this lane's handshake.
    fn start(&self) -> Result<AgentHandshake, ProviderError> {
        let client = self.client.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone();
        let client = client.unwrap_or_else(|| ConnectInfo::new("baaz", "0"));
        let mut env = self.configured_env.clone();
        env.extend(self.env.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).iter().cloned());
        let running = RunningChild::spawn_for(Some(&self.owner), &self.program, &self.args, &env, Arc::clone(&self.shared), self.tx.clone(), self.stderr.clone())
            .map_err(|error| ProviderError::Unavailable { reason: format!("could not start the agent `{}`: {error}", self.program) })?;
        let answer = running.request(
            wire::INITIALIZE,
            wire::initialize_params(&client.client_name, &client.client_version),
            INITIALIZE_TIMEOUT,
        );
        if matches!(&answer, Err(error) if error.code == Some(wire::AUTH_REQUIRED)) {
            running.shutdown();
            return Err(self.sign_in_required());
        }
        let handshake = answer
            .map_err(|error| error.message)
            .and_then(|result| AgentHandshake::decode(&result))
            .map_err(|reason| {
                running.shutdown();
                let words = self.stderr.settled(deadlines::HANDSHAKE_STDERR).last().map(|line| format!(" ({})", line.trim())).unwrap_or_default();
                ProviderError::Unavailable { reason: format!("the agent did not shake hands: {reason}{words}") }
            })?;
        if handshake.protocol_version != wire::PROTOCOL_VERSION {
            running.shutdown();
            return Err(ProviderError::launch_refusal(
                RefusalHint::None,
                "The agent speaks another protocol version",
                format!("the agent answered protocol version {}; Baaz speaks version {}", handshake.protocol_version, wire::PROTOCOL_VERSION),
            ));
        }
        self.configured_state.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).version = handshake.version.clone();
        *self.handshake.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(handshake.clone());
        let old = self.child.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).replace(Arc::new(running));
        // A dead child's pump already ended; hanging it up only reaps it.
        drop(old);
        Ok(handshake)
    }

    /// Whether the child is gone (it died, or was never started).
    fn child_lost(&self) -> bool {
        self.child.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).as_deref().is_none_or(RunningChild::is_lost)
    }

    /// Run `f` on the live child.
    fn with_child<T>(&self, f: impl FnOnce(&RunningChild) -> T) -> Result<T, ProviderError> {
        let child = self.child.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone();
        match child.as_deref() {
            Some(running) if !running.is_lost() => Ok(f(running)),
            _ => Err(ProviderError::Unavailable { reason: "the agent is not running".into() }),
        }
    }

    /// A child that died is started again before the next command, and the
    /// session it served re-opened: with `session/load` when the agent can
    /// (its replay is not folded twice), else as a fresh agent session the
    /// app keeps its id for, with a notice that the earlier turns stay
    /// behind. `ConnectionRestored` follows.
    fn revive(&self) -> Result<(), ProviderError> {
        if !self.child_lost() {
            return Ok(());
        }
        let handshake = self.start()?;
        if let Some(place) = self.place() {
            let wire_id = lock(&self.shared).wire.clone().unwrap_or_else(|| place.session.clone());
            if handshake.load_session {
                lock(&self.shared).muted = true;
                let servers = self.servers(&place.session);
                let params = wire::session_load_params(&wire_id, &place.cwd, &servers);
                let loaded = self.with_child(|running| running.open_request(
                    &self.shared, child::Opening::Load, wire::SESSION_LOAD, params, SESSION_TIMEOUT,
                ));
                lock(&self.shared).muted = false;
                loaded?.map_err(|error| self.open_failure(&error))?;
                self.note_opened(&servers);
            } else {
                let servers = self.servers(&place.session);
                let params = wire::session_new_params(&place.cwd, &servers);
                let opened = self.with_child(|running| running.open_request(
                    &self.shared, child::Opening::Rewire, wire::SESSION_NEW, params, SESSION_TIMEOUT,
                ));
                let result = opened?.map_err(|error| self.open_failure(&error))?;
                let fresh = result.get("sessionId").and_then(Value::as_str).filter(|id| !id.is_empty())
                    .ok_or_else(|| ProviderError::Unavailable { reason: "the restarted agent opened no session".into() })?;
                lock(&self.shared).wire = Some(fresh.to_owned());
                self.note_opened(&servers);
                let _ = self.tx.send(ProviderEvent::Notice {
                    session_id: place.session.clone(),
                    text: "The agent restarted without the earlier turns: it cannot re-open a stored conversation.".into(),
                });
            }
        }
        let _ = self.tx.send(ProviderEvent::ConnectionRestored);
        Ok(())
    }

    fn check_session(&self, session_id: &str) -> Result<Place, ProviderError> {
        match self.place() {
            Some(place) if place.session == session_id => Ok(place),
            _ => Err(ProviderError::Rejected { reason: format!("session {session_id} is not open on this agent") }),
        }
    }

    /// The child started at connect has no session yet: one that must carry
    /// the session's variables is started again with them (the next
    /// `revive`).
    fn want_env(&self, env: Vec<(String, String)>) {
        let mut wanted = self.env.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if *wanted != env {
            *wanted = env;
            drop(wanted);
            if let Some(old) = self.child.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).take() {
                old.shutdown();
            }
        }
    }

    fn open_session(&self, request_id: &str, workspace: Option<&str>, env: Vec<(String, String)>) -> Result<Ack, ProviderError> {
        self.want_env(env);
        self.revive()?;
        let cwd = workspace
            .filter(|workspace| !workspace.is_empty())
            .map(str::to_owned)
            .or_else(|| std::env::var("HOME").ok())
            .unwrap_or_else(|| "/".into());
        let servers = self.servers(request_id);
        let params = wire::session_new_params(&cwd, &servers);
        // The pump adopts the session as its answer passes
        // ([`child::Opening`]): the agent may speak for it first.
        let workspace = workspace.and_then(files::Workspace::new);
        let opening = child::Opening::Fresh { cwd: cwd.clone(), agent_id: self.configured_agent.clone(), workspace };
        let opened = self.with_child(|running| running.open_request(
            &self.shared, opening, wire::SESSION_NEW, params, SESSION_TIMEOUT,
        ));
        let result = opened?.map_err(|error| self.open_failure(&error))?;
        let wire_id = result
            .get("sessionId")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .ok_or_else(|| ProviderError::Unavailable { reason: "the agent opened a session with no id".into() })?;
        let session = app_session_id(self.configured_agent.as_deref(), wire_id);
        *self.place.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Place { session: session.clone(), cwd: cwd.clone() });
        self.note_opened(&servers);
        Ok(Ack::Session { session_id: session, title: None })
    }

    /// How a refused `session/new` reads: a sign-in the agent wants first,
    /// or its own words.
    fn open_failure(&self, error: &RpcError) -> ProviderError {
        if error.code == Some(wire::AUTH_REQUIRED) {
            // Check again must start a fresh child: credentials may have
            // changed since the agent read them on startup.
            let child = self.child.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).take();
            drop(child);
            return self.sign_in_required();
        }
        ProviderError::Unavailable { reason: format!("the agent would not open a session: {error}{}", self.last_words()) }
    }

    /// `session/load` in the folder the app recorded for the session (the
    /// resume's `workspace`): the agent re-opens a session only there, and
    /// this adapter keeps no record of its own.
    fn resume_session(&self, session_id: &str, workspace: Option<&str>) -> Result<Ack, ProviderError> {
        let Some(cwd) = workspace.filter(|workspace| !workspace.is_empty()).map(str::to_owned) else {
            return Err(ProviderError::Refused(Refusal {
                hint: RefusalHint::HistoryMissing,
                title: "This conversation cannot be re-opened".into(),
                reason: format!("Baaz has no record of the folder session {session_id} ran in, which the agent needs to re-open it"),
                severity: Severity::Banner,
                session_scoped: true,
            }));
        };
        let wire_id = match self.configured_agent.as_deref() {
            Some(agent_id) if configured_agent_id(session_id) == Some(agent_id) => {
                session_id.split_once('.')
                    .and_then(|(_, wire)| URL_SAFE_NO_PAD.decode(wire).ok())
                    .and_then(|wire| String::from_utf8(wire).ok())
                    .filter(|wire| !wire.is_empty())
                    .ok_or_else(|| ProviderError::Rejected { reason: "invalid session id".into() })?
            }
            Some(_) => return Err(ProviderError::Rejected { reason: "this session belongs to another agent".into() }),
            None => session_id.to_owned(),
        };
        self.revive()?;
        if !self.handshake().is_some_and(|handshake| handshake.load_session) {
            return Err(ProviderError::unsupported("resume-session", "this agent cannot re-open a stored session"));
        }
        {
            let mut shared = lock(&self.shared);
            shared.fold = AcpFold::new(session_id, &cwd);
            shared.fold.begin_history();
            shared.workspace = files::Workspace::new(&cwd);
            shared.modes = None;
            shared.wire = Some(wire_id.clone());
            shared.prompts.clear();
            shared.stopping = false;
            shared.parked.clear();
        }
        *self.place.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Place { session: session_id.to_owned(), cwd: cwd.clone() });
        let servers = self.servers(session_id);
        let params = wire::session_load_params(&wire_id, &cwd, &servers);
        let loaded = self.with_child(|running| running.open_request(
            &self.shared, child::Opening::Load, wire::SESSION_LOAD, params, SESSION_TIMEOUT,
        ))?;
        let mut shared = lock(&self.shared);
        shared.fold.end_history();
        child::emit_deltas(&mut shared, &self.tx);
        drop(shared);
        loaded.map_err(|error| self.open_failure(&error))?;
        self.note_opened(&servers);
        Ok(Ack::Session { session_id: session_id.to_owned(), title: None })
    }

    /// A submission's prompt: its content blocks, and the words its bubble
    /// shows.
    fn prompt_of(&self, parts: &[SubmissionPart]) -> Result<(Vec<Value>, String), ProviderError> {
        let images = self.handshake().is_some_and(|handshake| handshake.image);
        let mut blocks = Vec::new();
        let mut words = Vec::new();
        for part in parts {
            match part {
                SubmissionPart::Text(text) => {
                    blocks.push(wire::text_block(text));
                    words.push(text.as_str());
                }
                SubmissionPart::Image { .. } if !images => {
                    return Err(ProviderError::unsupported("submit-input", "the agent's handshake offers no image prompts"));
                }
                SubmissionPart::Image { base64_data, media_type, .. } => blocks.push(wire::image_block(base64_data, media_type)),
            }
        }
        if blocks.is_empty() {
            return Err(ProviderError::Rejected { reason: "a submission needs at least one part".into() });
        }
        Ok((blocks, words.join("\n")))
    }

    fn submit(&self, request_id: &str, session_id: &str, parts: &[SubmissionPart], display: Option<&str>) -> Result<Ack, ProviderError> {
        self.check_session(session_id)?;
        self.revive()?;
        let (blocks, words) = self.prompt_of(parts)?;
        let turn = request_id.to_owned();
        self.with_child(|running| {
            let mut shared = lock(&self.shared);
            if let Some(turn) = shared.fold.running_turn() {
                return Err(ProviderError::Rejected {
                    reason: format!("turn {turn} is still running: the agent takes one prompt at a time"),
                });
            }
            let wire_id = shared.wire.as_deref().unwrap_or(session_id);
            let params = wire::prompt_params(wire_id, blocks);
            shared.fold.submitted(&turn, display.unwrap_or(&words), Some(now_ms()));
            // The pump and Stop both take this lock. Publish Running only after
            // the writer has accepted the prompt and before its answer can fold.
            let sent = running.prompt_locked(&mut shared, &turn, params);
            child::emit_deltas(&mut shared, &self.tx);
            if let Err(error) = sent {
                let ending = Ending::Failed { code: 0, message: format!("the prompt never reached the agent: {error}") };
                child::end_turn(&mut shared, &ending, &self.tx, &|_| {});
                return Err(ProviderError::Unavailable { reason: error.to_string() });
            }
            let _ = self.tx.send(ProviderEvent::TurnRunning { session_id: session_id.to_owned(), turn_id: turn.clone() });
            Ok(())
        })??;
        Ok(Ack::TurnAccepted { turn_id: turn, queued: false })
    }

    fn interrupt(&self, session_id: &str) -> Result<Ack, ProviderError> {
        self.check_session(session_id)?;
        self.with_child(|running| {
            let mut shared = lock(&self.shared);
            if shared.fold.running_turn().is_none() {
                return Err(ProviderError::Rejected { reason: "no turn is running".into() });
            }
            let wire_id = shared.wire.as_deref().unwrap_or(session_id);
            running.send(&wire::cancel_notification(wire_id))
                .map_err(|error| ProviderError::Unavailable { reason: error.to_string() })?;
            shared.stopping = true;
            for ask in std::mem::take(&mut shared.parked) {
                shared.fold.abandoned(&ask.approval, "The turn was stopped before it was answered.");
                let _ = running.send(&ask.cancelled());
            }
            child::emit_deltas(&mut shared, &self.tx);
            Ok(Ack::Accepted)
        })?
    }

    fn decide(&self, session_id: &str, approval: &str, choice: &str) -> Result<Ack, ProviderError> {
        self.decide_with_file(session_id, approval, choice, files::Request::perform)
    }

    fn decide_with_file(
        &self, session_id: &str, approval: &str, choice: &str,
        perform: impl FnOnce(files::Request) -> std::io::Result<serde_json::Value>,
    ) -> Result<Ack, ProviderError> {
        self.check_session(session_id)?;
        let answer = {
            let mut shared = lock(&self.shared);
            let Some(at) = shared.parked.iter().position(|parked| parked.approval == approval) else {
                return Err(ProviderError::unknown_approval(approval, "it may have resolved"));
            };
            let Some(kind) = shared.fold.option_kind(approval, choice) else {
                return Err(ProviderError::Refused(Refusal {
                    hint: RefusalHint::InvalidChoice,
                    title: "Not one of the offered options".into(),
                    reason: format!("{choice:?} is not an option offered for {approval:?}"),
                    severity: Severity::Banner,
                    session_scoped: true,
                }));
            };
            let parked = shared.parked.remove(at);
            shared.fold.decided(approval, kind);
            let answer = match parked.file {
                None => wire::permission_selected(&parked.rpc, choice),
                Some(_) if !kind.allows() => {
                    shared.fold.file_finished(approval, false);
                    wire::request_failed(&parked.rpc, wire::FILE_REFUSED, "the person denied file access")
                }
                Some(file) => {
                    // Stop drains parked requests under this lock. Hold it
                    // through the operation so Stop cannot win the gap between
                    // taking the approval and starting the filesystem access.
                    let result = perform(file);
                    shared.fold.file_finished(approval, result.is_ok());
                    match result {
                        Ok(result) => serde_json::json!({"jsonrpc": "2.0", "id": parked.rpc, "result": result}),
                        Err(error) => {
                            let code = if error.kind() == std::io::ErrorKind::NotFound { wire::RESOURCE_NOT_FOUND } else { wire::FILE_REFUSED };
                            wire::request_failed(&parked.rpc, code, &error.to_string())
                        }
                    }
                }
            };
            child::emit_deltas(&mut shared, &self.tx);
            answer
        };
        self.with_child(|running| running.send(&answer))?
            .map_err(|error| ProviderError::Unavailable { reason: format!("the agent is unreachable: {error}") })?;
        Ok(Ack::Accepted)
    }
}

/// Now, as Unix milliseconds.
fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|at| u64::try_from(at.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

impl ProviderAdapter for AcpAdapter {
    fn id(&self) -> ProviderId {
        fold::MARK
    }

    /// Spawn the agent and shake hands: its `initialize` answer fills the
    /// capability table.
    fn connect(&mut self, client: &ConnectInfo) -> Result<Handshake, ProviderError> {
        if self.handshake().is_some() {
            return Err(ProviderError::Rejected { reason: "already connected".into() });
        }
        *self.client.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(client.clone());
        let handshake = self.start()?;
        let fallback = std::path::Path::new(&self.program)
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.program.clone());
        Ok(Handshake {
            provider: fold::MARK,
            agent_name: handshake.name.unwrap_or(fallback),
            agent_version: handshake.version.unwrap_or_default(),
        })
    }

    fn capabilities(&self) -> CapabilitySet {
        let relay = self.relay.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).is_some();
        caps::capabilities_with_bridge(self.handshake().as_ref(), relay)
    }

    fn session_modes(&self) -> Option<provider::SessionModes> {
        lock(&self.shared).modes.clone()
    }

    fn set_session_mode(&self, mode: &str) -> Result<(), ProviderError> {
        let (session, before) = {
            let shared = lock(&self.shared);
            let modes = shared.modes.as_ref().filter(|modes| modes.available.iter().any(|item| item.id == mode));
            let Some((session, modes)) = shared.wire.clone().zip(modes) else {
                return Err(ProviderError::unsupported("session-mode", "the open session did not offer that mode"));
            };
            (session, modes.current.clone())
        };
        let params = serde_json::json!({"sessionId": session, "modeId": mode});
        self.with_child(|running| running.request(wire::SET_MODE, params, deadlines::CONTROL))?
            .map_err(|error| ProviderError::Rejected { reason: error.message })?;
        let mut shared = lock(&self.shared);
        if shared.wire.as_deref() == Some(&session) {
            if let Some(modes) = shared.modes.as_mut().filter(|modes| modes.current == before) {
                modes.current = Some(mode.to_owned());
            }
        }
        Ok(())
    }

    fn dispatch(&self, command: Command) -> Result<Ack, ProviderError> {
        match command {
            Command::OpenSession { request_id, workspace, env, .. } => self.open_session(&request_id, workspace.as_deref(), env),
            Command::ResumeSession { session_id, workspace, env, .. } => {
                self.want_env(env);
                self.resume_session(&session_id, workspace.as_deref())
            }
            Command::SubmitInput { request_id, session_id, parts, display_text, .. } => {
                self.submit(&request_id, &session_id, &parts, display_text.as_deref())
            }
            Command::InterruptTurn { session_id, .. } => self.interrupt(&session_id),
            Command::DecideApproval { session_id, approval, choice, .. } => self.decide(&session_id, &approval, &choice),
            Command::ListPending { session_id } => {
                self.check_session(&session_id)?;
                let shared = lock(&self.shared);
                Ok(Ack::PendingWork {
                    approvals: shared
                        .parked
                        .iter()
                        .map(|parked| PendingApproval {
                            id: parked.approval.clone(),
                            session_id: session_id.clone(),
                            headline: parked.headline.clone(),
                            stage_token: None,
                        })
                        .collect(),
                    questions: Vec::new(),
                })
            }
            Command::ReadSession { session_id, .. } => {
                self.check_session(&session_id)?;
                Ok(Ack::SessionRead { session_id, title: None, first_shell_command: None })
            }
            // "Retry now" on a lost child: revive it here, without a turn.
            Command::FollowSession { session_id, .. } => {
                self.check_session(&session_id)?;
                self.revive()?;
                Ok(Ack::Accepted)
            }
            Command::ListSessions { .. } => Err(ProviderError::Rejected {
                reason: "Baaz keeps the list of this agent’s sessions".into(),
            }),
            Command::BeginLogin { .. } | Command::CancelLogin | Command::LogOut => {
                Err(ProviderError::unsupported(command.capability(), "sign in or out using the configured agent's own command"))
            }
            Command::ReclaimQueued { .. } => Err(ProviderError::Rejected { reason: "the agent does not queue prompts".into() }),
            Command::PageTranscript { .. } | Command::ReadStoredOutput { .. } => Err(ProviderError::unsupported(
                "page-transcript",
                "the agent provides the full history when reopening a session",
            )),
            // Refused by the gate before they arrive (their capability is
            // Unavailable in every table): answered typed all the same.
            Command::ForkSession { .. }
            | Command::CompactSession { .. }
            | Command::SelectModel { .. }
            | Command::SelectApprovalMode { .. }
            | Command::SetPlanMode { .. }
            | Command::SetGoal { .. }
            | Command::RunShell { .. }
            | Command::SteerInput { .. }
            | Command::ListModels { .. }
            | Command::AnswerQuestion { .. }
            | Command::DismissQuestion { .. }
            | Command::ClarifyQuestion { .. }
            | Command::ReadAccount
            | Command::ReadUsage => {
                let capability = command.capability();
                Err(ProviderError::unsupported(capability, "the agent does not offer this operation"))
            }
        }
    }

    fn events(&self) -> Receiver<ProviderEvent> {
        self.rx.clone()
    }

    fn stderr_tail(&self) -> Vec<String> {
        self.stderr.lines()
    }

    fn shutdown(&self) {
        self.owner.shutdown();
        let child = self.child.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).take();
        if let Some(running) = child {
            running.shutdown();
        }
    }
}

impl Drop for AcpAdapter {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod bridge_tests {
    use super::*;

    #[test]
    fn an_approved_file_write_starts_under_the_same_lock_as_stop() {
        let adapter = AcpAdapter::new("unused-stand-in", &[]);
        let workspace = std::env::temp_dir();
        let cwd = workspace.to_string_lossy().into_owned();
        *adapter.place.lock().unwrap() = Some(Place { session: "session".into(), cwd: cwd.clone() });
        {
            let mut shared = lock(&adapter.shared);
            shared.fold = AcpFold::new("session", &cwd);
            shared.fold.submitted("turn", "edit", None);
            let workspace = files::Workspace::new(&cwd).unwrap();
            let file = files::Request::parse(Some(&workspace), true, &serde_json::json!({
                "path": std::path::Path::new(&cwd).join("baaz-test-unused"), "content": "replacement",
            })).unwrap();
            let (headline, _) = shared.fold.permission("approval", &file.approval("approval")).unwrap();
            shared.parked.push(child::Parked {
                approval: "approval".into(), rpc: serde_json::json!(4), headline, file: Some(file),
            });
        }
        let mut started = false;
        let _ = adapter.decide_with_file("session", "approval", "allow-once", |_| {
            started = true;
            assert!(matches!(adapter.shared.try_lock(), Err(std::sync::TryLockError::WouldBlock)),
                "Stop must wait until the filesystem operation begins");
            Ok(serde_json::json!({}))
        });
        assert!(started, "the write reached its start");
    }

    /// On supported sessions, both open paths carry the bridge's token.
    #[test]
    fn stdio_mcp_sessions_carry_the_bridge_with_its_token() {
        let adapter = AcpAdapter::new("agent", &[]);
        let handshake = AgentHandshake::decode(&serde_json::json!({"protocolVersion": 1})).unwrap();
        *adapter.handshake.lock().unwrap() = Some(handshake);
        assert!(adapter.servers("s-1").is_empty(), "no relay, no bridge");
        adapter.set_terminal_relay(McpServer { command: "/bin/mcp-bridge".into(), socket: "/tmp/baaz.sock".into() });
        let new = wire::session_new_params("/repo", &adapter.servers("s-1"));
        let load = wire::session_load_params("w-1", "/repo", &adapter.servers("s-1"));
        for params in [new, load] {
            let server = &params["mcpServers"][0];
            assert_eq!(server["name"], "baaz");
            assert_eq!(server["command"], "/bin/mcp-bridge");
            assert_eq!(server["args"], serde_json::json!(["--terminal", "--socket", "/tmp/baaz.sock", "--session", "s-1"]));
            assert_eq!(server["env"][0]["name"], provider::bridge_token::ENV);
            assert_eq!(server["env"][0]["value"], provider::bridge_token::token_for("s-1"));
        }
    }
}
