//! One ACP agent process on the shared runtime: spawned in
//! its own session and process group, its stdin owned by one writer
//! thread, its stdout read line by line by a guarded pump, its requests in
//! flight in a [`RequestMap`] with deadlines.
//!
//! The pump does three things with what the agent writes:
//!
//! * an answer completes the request waiting on it — except a
//!   `session/prompt`'s, which ends a turn: the fold settles it there and
//!   then, so nothing ever blocks on a turn;
//! * a `session/update` folds into the transcript;
//! * a `session/request_permission` for one of Baaz's own tools is
//!   answered from the tool table ([`baaz_tool_answer`], docs/90 2.4) when
//!   its class settles it; any other raises its card and its tap and is
//!   parked until the person decides. Scoped file requests use that same
//!   approval path. The pump logs and answers unsupported requests.
//!
//! When stdout ends without a hang-up the child died under the session
//! (docs/71 §2): every request in flight fails at once, every approval
//! settles cancelled, the running turn closes with a card naming the exit,
//! and only then is the connection reported lost.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use crossbeam_channel::Sender;
use provider::runtime::pump::{Flow, PumpEnd};
use provider::runtime::{deadlines, exit_sentence, RequestMap, RpcChild};
use provider::ProviderEvent;
use serde_json::Value;

use crate::files;
use crate::fold::{AcpFold, Ending};
use crate::wire::{self, Frame};

/// What the pump says when the child died under the session, with the
/// child's last stderr line when it left one.
pub const CHILD_EXITED_REASON: &str = "the agent process exited";

/// Why a request in flight fails once the child's stdout has ended.
const EXITED_BEFORE_ANSWERING: &str = "the agent process exited before answering";

/// A request that got no result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RpcError {
    /// The agent's JSON-RPC error code; `None` when the request never got
    /// an answer at all (the child is gone, the deadline passed).
    pub code: Option<i64>,
    /// What went wrong, in the agent's words when it answered.
    pub message: String,
}

impl std::fmt::Display for RpcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

/// One permission request waiting on the person.
pub struct Parked {
    /// The approval's id: the card's and the tap's.
    pub approval: String,
    /// The JSON-RPC id the answer echoes.
    pub rpc: Value,
    /// The tap's headline.
    pub headline: String,
    pub(crate) file: Option<files::Request>,
}

impl Parked {
    pub(crate) fn cancelled(&self) -> Value {
        if self.file.is_some() {
            wire::request_failed(&self.rpc, wire::REQUEST_CANCELLED, "file access was cancelled")
        } else {
            wire::permission_cancelled(&self.rpc)
        }
    }
}

/// What the pump and the adapter share, under one lock, one line at a
/// time.
pub struct Shared {
    /// The session's transcript fold.
    pub fold: AcpFold,
    /// The agent's own id for the session the child serves, once open.
    pub wire: Option<String>,
    pub(crate) workspace: Option<Arc<files::Workspace>>,
    pub(crate) modes: Option<provider::SessionModes>,
    /// Prompts in flight, by request id: each one's answer ends its turn.
    pub prompts: HashMap<u64, String>,
    /// Stop was sent for the live prompt, whose reply has yet to land.
    pub(crate) stopping: bool,
    /// Permission requests waiting on the person, oldest first.
    pub parked: Vec<Parked>,
    /// A revive's `session/load` is replaying what the transcript already
    /// shows: its updates are not folded again.
    pub muted: bool,
    /// An open in flight, keyed by its request id. Apply its reply before
    /// the pump handles any subsequent updates for the session.
    pub(crate) opening: Option<(u64, Opening)>,
}

/// What an open request in flight is for.
pub(crate) enum Opening {
    /// A fresh session in this folder: a fresh fold.
    Fresh {
        /// The folder the session runs in.
        cwd: String,
        /// The configured agent, if this lane was opened from Baaz's catalog.
        agent_id: Option<String>,
        workspace: Option<Arc<files::Workspace>>,
    },
    /// A revived child's stand-in for a session it could not re-open: the
    /// transcript stays, only the agent's id moves.
    Rewire,
    /// Re-open a stored session and take its advertised modes.
    Load,
}

impl Shared {
    /// Nothing open yet.
    pub fn new() -> Self {
        Self { fold: AcpFold::new("", ""), wire: None, workspace: None, modes: None, prompts: HashMap::new(), stopping: false, parked: Vec::new(), muted: false, opening: None }
    }

    /// Apply the matching open reply before processing further frames.
    fn adopt(&mut self, opening: Opening, result: &Value, events: &Sender<ProviderEvent>) {
        if matches!(opening, Opening::Load) {
            self.muted = false;
        } else {
            let Some(id) = result.get("sessionId").and_then(Value::as_str).filter(|id| !id.is_empty()) else { return };
            if let Opening::Fresh { cwd, agent_id, workspace } = opening {
                let session = crate::app_session_id(agent_id.as_deref(), id);
                self.fold = AcpFold::new(&session, &cwd);
                self.workspace = workspace;
                self.prompts.clear();
                self.stopping = false;
                self.parked.clear();
            }
            self.wire = Some(id.to_owned());
        }
        let modes = wire::session_modes(result);
        if self.modes != modes {
            self.modes = modes;
            self.emit_modes_changed(events);
        }
    }

    fn emit_modes_changed(&self, events: &Sender<ProviderEvent>) {
        let _ = events.send(ProviderEvent::SessionModesChanged { session_id: self.fold.session_id().to_owned() });
    }
}

impl Default for Shared {
    fn default() -> Self {
        Self::new()
    }
}

/// The shared state, locked; a panic elsewhere never wedges it.
pub fn lock(shared: &Mutex<Shared>) -> MutexGuard<'_, Shared> {
    shared.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The fold's deltas so far, as one event for its session.
pub fn emit_deltas(shared: &mut Shared, events: &Sender<ProviderEvent>) {
    let deltas = shared.fold.take();
    if !deltas.is_empty() {
        let _ = events.send(ProviderEvent::Deltas { session_id: Some(shared.fold.session_id().to_owned()), deltas });
    }
}

/// docs/90 2.4: an ACP agent has no Baaz approval mode (its modes are its
/// own, `caps`), and every request it sends waits on the person: Baaz's own
/// tools are answered as Ask answers them.
const BAAZ_TOOL_MODE: aui_protocol::PermissionMode = aui_protocol::PermissionMode::PromptUnmatched;

/// The option to select for a permission request that names one of Baaz's
/// own tools (its title, as the agent spells an MCP tool: `mcp__baaz__x`,
/// `baaz/x`, `x (baaz MCP Server)` …) when the tool table settles it in
/// [`BAAZ_TOOL_MODE`]: allow once for a read or a consent tool (Baaz's own
/// card asks for that one), reject once for a refusal. `None` leaves it to
/// the person's card: an act, a network read, another tool, or no such
/// option offered.
pub fn baaz_tool_answer(params: &Value) -> Option<String> {
    use mcp_bridge::classes::{answer_call, baaz_tool_named, ToolAnswer};
    let call = params.get("toolCall")?;
    let tool = ["title", "name", "toolName"].iter().find_map(|key| call.get(*key).and_then(Value::as_str).and_then(baaz_tool_named))?;
    let args = call.get("rawInput").cloned().unwrap_or(Value::Null);
    let wanted = match answer_call(tool, &args, BAAZ_TOOL_MODE)? {
        ToolAnswer::Ask => return None,
        ToolAnswer::Allow => wire::OptionKind::AllowOnce,
        ToolAnswer::Refuse => wire::OptionKind::RejectOnce,
    };
    wire::permission_options(params).into_iter().find(|option| option.kind == Some(wanted)).map(|option| option.id)
}

/// The live turn ended (`ending`): every permission request still parked
/// is answered cancelled (the agent stopped waiting), the fold settles the
/// turn, and its deltas go out before its `TurnSettled`.
pub fn end_turn(shared: &mut Shared, ending: &Ending, events: &Sender<ProviderEvent>, write: &impl Fn(Value)) {
    shared.stopping = false;
    for parked in shared.parked.drain(..) {
        write(parked.cancelled());
    }
    let ended = shared.fold.finish(ending);
    emit_deltas(shared, events);
    if let Some((turn_id, outcome)) = ended {
        let _ = events.send(ProviderEvent::TurnSettled { session_id: shared.fold.session_id().to_owned(), turn_id, outcome });
    }
}

/// Requests in flight by request id.
type Requests = RequestMap<u64, Result<Value, RpcError>>;

/// A running agent.
pub struct RunningChild {
    rpc: RpcChild<u64, Result<Value, RpcError>>,
}

impl RunningChild {
    /// Spawn `program args…` and start its pump. The child's `PATH` is the
    /// login-shell `PATH` followed by the program's own directory, and
    /// the inherited desktop-agent
    /// env is scrubbed ([`provider::child_env`]). Its stderr drains into
    /// `stderr`, the adapter's one ring.
    pub fn spawn(
        program: &str, args: &[String], env: &[(String, String)], shared: Arc<Mutex<Shared>>,
        events: Sender<ProviderEvent>, stderr: provider::StderrTail,
    ) -> std::io::Result<Self> {
        Self::spawn_for(None, program, args, env, shared, events, stderr)
    }

    pub(crate) fn spawn_for(
        owner: Option<&provider::runtime::ChildOwner>,
        program: &str,
        args: &[String],
        env: &[(String, String)],
        shared: Arc<Mutex<Shared>>,
        events: Sender<ProviderEvent>,
        stderr: provider::StderrTail,
    ) -> std::io::Result<Self> {
        let mut command = provider::child_env::child_command(program);
        command.args(args).envs(env.iter().cloned());
        let (rpc, stdout) = RpcChild::spawn_for(owner, &command, "provider-acp", stderr.clone(), Some("acp"),
            |pending, key, reason| {
                if let Ok(id) = key.parse() {
                    pending.complete(&id, Err(RpcError { code: None, message: format!("the agent is unreachable: {reason}") }));
                }
            })?;
        let (pump_stdin, pump_shared, pump_requests, pump_events) =
            (rpc.writer().clone(), shared.clone(), rpc.requests().clone(), events.clone());
        let step = move |line: provider::runtime::Line| {
            if let Some(note) = line.note() {
                eprintln!("[acp] {note}");
                return Flow::Continue;
            }
            let Some(frame) = wire::decode(&line.text) else {
                eprintln!("[acp] ignored a malformed JSON-RPC line");
                return Flow::Continue;
            };
            // Queued, never written here: the pump never waits on the
            // child's stdin.
            let write = |value: Value| {
                let _ = pump_stdin.enqueue(value.to_string(), None);
            };
            step(frame, &pump_shared, &pump_requests, &pump_events, &write);
            Flow::Continue
        };
        let end = move |end: PumpEnd, state: &provider::runtime::ChildState| {
            let failed = match end {
                PumpEnd::Panicked(message) => {
                    shared.clear_poison();
                    Some(provider::guard::panic_reason("acp", &message))
                }
                PumpEnd::Closed => None,
            };
            if state.retired() { return; }
            let reason = failed.unwrap_or_else(|| exit_sentence(CHILD_EXITED_REASON, CHILD_EXITED_REASON,
                &stderr.settled(deadlines::STDERR), 1, ""));
            {
                let mut shared = lock(&shared);
                shared.parked.clear();
                shared.prompts.clear();
                shared.stopping = false;
                shared.muted = false;
                shared.modes = None;
                shared.fold.lost(&reason);
                emit_deltas(&mut shared, &events);
            }
            state.mark_lost();
            let _ = events.send(ProviderEvent::ConnectionLost { reason });
        };
        // Detached, never joined: the pump ends when stdout closes.
        rpc.pump("provider-acp-pump", stdout, step, EXITED_BEFORE_ANSWERING,
            |reason| Err(RpcError { code: None, message: reason.to_owned() }), end)?;
        Ok(Self { rpc })
    }

    /// Whether this child's stdout ended on its own: it died.
    pub fn is_lost(&self) -> bool {
        self.rpc.is_lost()
    }

    /// The child's pid.
    pub fn pid(&self) -> u32 {
        self.rpc.process().pid()
    }

    /// Call `method` and wait up to `timeout` for its result.
    pub fn request(&self, method: &str, params: Value, timeout: Duration) -> Result<Value, RpcError> {
        self.request_with_opening(method, params, timeout, None)
    }

    pub(crate) fn open_request(
        &self, shared: &Mutex<Shared>, opening: Opening, method: &str, params: Value, timeout: Duration,
    ) -> Result<Value, RpcError> {
        self.request_with_opening(method, params, timeout, Some((shared, opening)))
    }

    fn request_with_opening(
        &self, method: &str, params: Value, timeout: Duration, opening: Option<(&Mutex<Shared>, Opening)>,
    ) -> Result<Value, RpcError> {
        let id = self.rpc.next_id();
        let unreachable = |reason: String| RpcError { code: None, message: format!("the agent is unreachable: {reason}") };
        let frame = wire::request(id, method, params);
        let shared = opening.as_ref().map(|(shared, _)| *shared);
        let waiter = if let Some((shared, opening)) = opening {
            let mut held = lock(shared);
            let waiter = self.rpc.request(id, frame.to_string(), timeout).map_err(unreachable)?;
            held.opening = Some((id, opening));
            waiter
        } else {
            self.rpc.request(id, frame.to_string(), timeout).map_err(unreachable)?
        };
        let answer = self.rpc.requests().wait(waiter);
        if let Some(shared) = shared {
            let mut held = lock(shared);
            if held.opening.as_ref().is_some_and(|(pending, _)| *pending == id) {
                held.opening = None;
            }
        }
        match answer {
            Ok(answer) => answer,
            Err(_) => Err(RpcError { code: None, message: format!("{method} timed out") }),
        }
    }

    /// Send a prompt as `turn`: registered with the pump before it is
    /// written, so an answer that beats this call still ends the turn.
    /// Never waits for the answer — the turn ends when it lands.
    pub fn prompt(&self, shared: &Mutex<Shared>, turn: &str, params: Value) -> std::io::Result<()> {
        self.prompt_locked(&mut lock(shared), turn, params)
    }

    pub(crate) fn prompt_locked(&self, shared: &mut Shared, turn: &str, params: Value) -> std::io::Result<()> {
        let id = self.rpc.next_id();
        shared.stopping = false;
        shared.prompts.insert(id, turn.to_owned());
        let written = self.rpc.notify(wire::request(id, wire::SESSION_PROMPT, params).to_string());
        if written.is_err() {
            shared.prompts.remove(&id);
        }
        written
    }

    /// Send a notification or an answer: queued, never waiting on the
    /// child reading its stdin.
    pub fn send(&self, value: &Value) -> std::io::Result<()> {
        self.rpc.notify(value.to_string())
    }

    /// Hang up: the pump's end of stream that follows reports nothing.
    pub fn shutdown(&self) {
        self.rpc.shutdown();
    }
}

impl Drop for RunningChild {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// One frame from the agent.
fn step(frame: Frame, shared: &Mutex<Shared>, requests: &Requests, events: &Sender<ProviderEvent>, write: &impl Fn(Value)) {
    match frame {
        Frame::Response { id, result } => {
            let Some(id) = id.as_u64() else { return };
            let mut held = lock(shared);
            if held.prompts.contains_key(&id) {
                end_turn(&mut held, &Ending::prompt_result(&result), events, write);
                held.prompts.remove(&id);
                return;
            }
            if held.opening.as_ref().is_some_and(|(pending, _)| *pending == id) {
                // The waiter can wake now, but it cannot read Shared until
                // the session and modes have been installed under this lock.
                if let Some((_, opening)) = held.opening.take() {
                    if requests.complete(&id, Ok(result.clone())) {
                        held.adopt(opening, &result, events);
                    }
                }
                return;
            }
            drop(held);
            requests.complete(&id, Ok(result));
        }
        Frame::Error { id, code, message } => {
            let Some(id) = id.as_u64() else { return };
            let mut held = lock(shared);
            if held.prompts.contains_key(&id) {
                end_turn(&mut held, &Ending::Failed { code, message }, events, write);
                held.prompts.remove(&id);
                return;
            }
            drop(held);
            requests.complete(&id, Err(RpcError { code: Some(code), message }));
        }
        Frame::Request { id, method, params } => {
            let mut held = lock(shared);
            let ours = held.wire.as_deref().is_some_and(|wire| wire::session_of(&params) == Some(wire));
            match method.as_str() {
                wire::REQUEST_PERMISSION | wire::READ_FILE | wire::WRITE_FILE if !ours => {
                    refuse(&id, &method, wire::RESOURCE_NOT_FOUND, "the request does not name the open session", write);
                }
                wire::REQUEST_PERMISSION if held.stopping => write(wire::permission_cancelled(&id)),
                wire::READ_FILE | wire::WRITE_FILE if held.stopping => {
                    refuse(&id, &method, wire::FILE_REFUSED, "the turn was stopped", write);
                }
                wire::REQUEST_PERMISSION => {
                    if let Some(option) = baaz_tool_answer(&params) {
                        write(wire::permission_selected(&id, &option));
                    } else {
                        let approval = params["toolCall"]["toolCallId"].as_str()
                            .filter(|call| !call.is_empty() && !held.parked.iter().any(|parked| parked.approval == *call))
                            .map_or_else(|| format!("rpc-{id}"), str::to_owned);
                        offer(&mut held, Parked { approval, rpc: id, headline: String::new(), file: None }, &params, events, write);
                    }
                }
                wire::READ_FILE | wire::WRITE_FILE => {
                    if held.fold.running_turn().is_none() {
                        refuse(&id, &method, wire::FILE_REFUSED, "file access needs an active turn", write);
                        return;
                    }
                    match files::Request::parse(held.workspace.as_ref(), method == wire::WRITE_FILE, &params) {
                        Ok(file) => {
                            let approval = format!("file-{}", provider::new_request_id());
                            let params = file.approval(&approval);
                            offer(&mut held, Parked { approval, rpc: id, headline: String::new(), file: Some(file) }, &params, events, write);
                        }
                        Err(reason) => refuse(&id, &method, wire::INVALID_PARAMS, reason, write),
                    }
                }
                _ => {
                    eprintln!("[acp] refused agent request {method:?}: this client does not serve it");
                    write(wire::method_not_found(&id, &method));
                }
            }
        }
        Frame::Notification { method, params } => {
            if method != wire::SESSION_UPDATE {
                eprintln!("[acp] ignored notification {method:?}: this client does not handle it");
                return;
            }
            let mut held = lock(shared);
            let ours = held.wire.as_deref().is_some_and(|wire| wire::session_of(&params) == Some(wire));
            if !ours || held.muted {
                return;
            }
            let update = &params["update"];
            if update["sessionUpdate"] == "current_mode_update" {
                let mode_id = update["currentModeId"].as_str();
                match held.modes.as_mut() {
                    Some(modes) if modes.available.iter().any(|mode| Some(mode.id.as_str()) == mode_id) => {
                        if modes.current.as_deref() != mode_id {
                            modes.current = mode_id.map(str::to_owned);
                            held.emit_modes_changed(events);
                        }
                    }
                    _ => eprintln!("[acp] ignored a mode update for an unadvertised mode"),
                }
                return;
            }
            let mut beside = Vec::new();
            held.fold.update(update, &mut beside);
            emit_deltas(&mut held, events);
            for event in beside {
                let _ = events.send(event);
            }
        }
    }
}

fn refuse(id: &Value, method: &str, code: i64, reason: &str, write: &impl Fn(Value)) {
    eprintln!("[acp] refused agent request {method:?}: {reason}");
    write(wire::request_failed(id, code, reason));
}

fn offer(shared: &mut Shared, mut parked: Parked, params: &Value, events: &Sender<ProviderEvent>, write: &impl Fn(Value)) {
    let Some((headline, options)) = shared.fold.permission(&parked.approval, params) else {
        write(parked.cancelled());
        return;
    };
    parked.headline = headline.clone();
    let approval_id = parked.approval.clone();
    shared.parked.push(parked);
    emit_deltas(shared, events);
    let session_id = shared.fold.session_id().to_owned();
    let _ = events.send(ProviderEvent::ApprovalRequested { session_id, approval_id, headline, options });
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_pump_installs_loaded_modes_before_processing_the_next_update() {
        let mut state = Shared::new();
        state.wire = Some("session".into());
        state.fold = AcpFold::new("app-session", "/repo");
        state.muted = true;
        state.opening = Some((12, Opening::Load));
        let shared = Mutex::new(state);
        let requests = Requests::new();
        let _waiter = requests.insert(12, Duration::from_secs(1)).unwrap();
        let (events, seen) = crossbeam_channel::unbounded();
        let mode_reply = json!({"modes": {
            "currentModeId": "review",
            "availableModes": [{"id": "review", "name": "Review"}, {"id": "apply", "name": "Apply"}]
        }});
        let handle = |frame| step(frame, &shared, &requests, &events, &|_| {});
        let current = || lock(&shared).modes.as_ref().and_then(|modes| modes.current.clone());
        handle(Frame::Response { id: json!(99), result: mode_reply.clone() });
        assert_eq!(current(), None, "another id cannot install the modes");
        handle(Frame::Response { id: json!(12), result: mode_reply });
        assert_eq!(current().as_deref(), Some("review"), "the command waiter has not run yet");
        assert!(matches!(seen.try_recv(), Ok(ProviderEvent::SessionModesChanged { session_id }) if session_id == "app-session"));
        let update = Frame::Notification {
            method: wire::SESSION_UPDATE.into(),
            params: json!({"sessionId": "session", "update": {
                "sessionUpdate": "current_mode_update", "currentModeId": "apply"
            }}),
        };
        handle(update.clone());
        assert_eq!(current().as_deref(), Some("apply"));
        assert!(matches!(seen.try_recv(), Ok(ProviderEvent::SessionModesChanged { session_id }) if session_id == "app-session"));
        handle(update);
        assert!(seen.try_recv().is_err(), "an unchanged mode does not wake the menu");
    }

    fn request(title: &str, raw_input: Value) -> Value {
        json!({"sessionId": "s", "toolCall": {"toolCallId": "t-1", "title": title, "kind": "other", "rawInput": raw_input},
               "options": [{"optionId": "yes", "name": "Allow", "kind": "allow_once"},
                           {"optionId": "always", "name": "Always", "kind": "allow_always"},
                           {"optionId": "no", "name": "Reject", "kind": "reject_once"}]})
    }

    /// docs/90 2.4 (a): an ACP agent's request for a Baaz tool is answered
    /// as Ask answers it — a read or a consent tool runs with no card, an
    /// act and a network read ask, another tool is the person's.
    #[test]
    fn baaz_tools_are_answered_as_ask_answers_them() {
        assert_eq!(baaz_tool_answer(&request("mcp__baaz__report", json!({"result": "x"}))).as_deref(), Some("yes"));
        assert_eq!(baaz_tool_answer(&request("session_read (baaz MCP Server)", json!({}))).as_deref(), Some("yes"));
        assert_eq!(baaz_tool_answer(&request("mcp__baaz__changes_revert", json!({}))).as_deref(), Some("yes"), "Baaz's own card asks");
        assert_eq!(baaz_tool_answer(&request("mcp__baaz__terminal_run", json!({"command": "ls"}))), None, "an act asks the person");
        assert_eq!(baaz_tool_answer(&request("mcp__baaz__browser_navigate", json!({"url": "https://example.com"}))), None, "D36");
        assert_eq!(baaz_tool_answer(&request("report", json!({}))), None, "not Baaz's by name alone");
        assert_eq!(baaz_tool_answer(&request("Run ls", json!({}))), None);
    }
}
