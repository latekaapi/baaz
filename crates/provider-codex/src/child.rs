//! The child process lane: one long-lived `codex app-server` per session.
//!
//! The child speaks newline-delimited JSON-RPC 2.0 over stdio, and it is
//! bidirectional: besides answering our requests it sends requests to us
//! (approvals, questions, tool calls) that we must answer. The pump thread
//! routes each incoming line by shape: responses complete a pending
//! [`RunningChild::send_request`], server requests are surfaced as
//! [`provider::ProviderEvent`]s (or refused with a JSON-RPC error when Baaz
//! cannot serve them), and notifications run the shared per-line fold path
//! from [`crate::fold`] — the same function the fixture tests use, so the
//! live path and the tested path cannot drift apart.
//!
//! `codex` never runs in tests: spawning it spends the owner's money, so
//! every test in this module stays offline — the checked-in fixtures, the
//! pure request builders below, and a stand-in shell script for the process
//! faults (a killed child, a child that never reads its stdin).
//!
//! The opening sequence, exactly as captured in
//! `fixtures/codex/basic.jsonl`, is built by [`initialize_request`],
//! [`initialized_notification`], [`thread_start_request`] and
//! [`turn_start_request`]: `thread/start` always carries an explicit `model`
//! (an account that rejects the owner's configured default fails the turn
//! otherwise), and the model comes from [`model_ids`] over the `model/list`
//! response — note the key is `data`, not `models`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use aui_protocol::PermissionMode;
use crossbeam_channel::{Receiver, Sender};
use provider::runtime::pump::{Flow, PumpEnd};
use provider::runtime::{deadlines, exit_sentence, RpcChild};
use provider::ProviderEvent;
use serde_json::{json, Value};

use crate::fold::{step_line, CodexFold};
use crate::frame::{decode_line, Frame, Notification};

/// Which approval lane a pending server request arrived on. The kind is
/// fixed when the request arrives (from its method) and decides which answer
/// shape is legal: an execpolicy amendment pairs with a command execution
/// and nothing else, and a permissions request takes no `decision` at all.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApprovalKind {
    /// `item/commandExecution/requestApproval`.
    Command,
    /// `item/fileChange/requestApproval`.
    FileChange,
    /// `item/permissions/requestApproval`.
    Permissions,
    /// `mcpServer/elicitation/request` for an MCP tool call: Codex gates
    /// the model's MCP tool calls through the MCP elicitation shape, with
    /// `_meta.codex_approval_kind: "mcp_tool_call"` and the call's server,
    /// tool and params beside the form. Captured in
    /// `fixtures/codex/mcp-terminal.jsonl`; answered with
    /// [`elicitation_action_result`], never refused blind.
    McpElicitation,
    /// A future `*requestApproval` method this adapter does not know yet.
    /// Surfaced, never answered blind.
    Unknown,
}

impl ApprovalKind {
    /// The answers this lane's card offers, in the one vocabulary, with
    /// the choice ids the adapter answers: the card and the
    /// tap read the same declaration.
    pub fn options(self, params: &Value) -> Vec<provider::ApprovalOption> {
        let choices = match self {
            ApprovalKind::Command | ApprovalKind::FileChange => crate::fold::codex_choices(true),
            ApprovalKind::McpElicitation => crate::fold::codex_choices(false),
            ApprovalKind::Permissions => {
                crate::fold::permission_choices(params.get("permissions").unwrap_or(&Value::Null))
            }
            ApprovalKind::Unknown => Vec::new(),
        };
        provider::ApprovalOption::of_choices(&choices)
    }
}

/// The approval id an MCP tool-call elicitation is parked under, on the
/// transcript and on the answerable surface alike. The elicitation names
/// no item id, so the JSON-RPC request id alone would collide with the
/// `itemId` keys the other three lanes use: the prefix keeps the lanes
/// apart, and lets the app tell an elicitation tap from a command one
/// without a new event shape.
pub const MCP_ELICITATION_ID_PREFIX: &str = "mcp-elicitation-";

/// Whether an `mcpServer/elicitation/request` params gates an MCP tool
/// call (the answerable approval lane) rather than asking the person for
/// genuine input (the question lane, still surfaced and still refused):
/// `_meta.codex_approval_kind` is `"mcp_tool_call"`. Anything else —
/// including a missing `_meta` — stays a question, never an approval.
pub fn elicitation_is_tool_approval(params: &Value) -> bool {
    params
        .get("_meta")
        .and_then(|meta| meta.get("codex_approval_kind"))
        .and_then(Value::as_str)
        == Some("mcp_tool_call")
}

/// The answer the pump gives an MCP tool-call elicitation by itself,
/// before anything is carded (docs/90 2.2, D4); `None` cards it for the
/// person.
///
/// Baaz's own tools (server [`crate::terminal::SERVER_NAME`]) are answered
/// by their class in the one table ([`mcp_bridge::classes`]) × `mode`:
/// accepted in Auto and Full access, carded in Ask, declined in Read-only;
/// a consent tool is accepted outside Read-only, because Baaz's own card
/// asks the person. Read tools never reach here: they carry `readOnlyHint`,
/// and codex-cli 0.172.0 runs an annotated tool with no elicitation in
/// every mode. Under `never`
/// (Full access, Read-only) it sends none for any tool — Read-only refuses
/// an unannotated one itself ("requires approval, but approval policy is
/// never") — so the decline below is for a turn still running in another
/// mode while `mode` is Read-only ([`mcp_gate_mode`]). Any other server's
/// tool is declined in Read-only and carded otherwise.
///
/// No approval mode is set on argv, on `thread/start` or in `config.toml`:
/// those are fixed for the thread while the mode changes per turn.
pub fn mcp_tool_answer(
    id: &Value,
    method: &str,
    params: &Value,
    mode: Option<PermissionMode>,
) -> Option<Value> {
    if method != "mcpServer/elicitation/request" || !elicitation_is_tool_approval(params) {
        return None;
    }
    let mode = mode?;
    let answer = match gated_baaz_tool(params).and_then(|tool| mcp_bridge::classes::answer(&tool, mode)) {
        Some(answer) => answer,
        None if mode == PermissionMode::DenyUnmatched => mcp_bridge::classes::ToolAnswer::Refuse,
        None => mcp_bridge::classes::ToolAnswer::Ask,
    };
    let action = match answer {
        mcp_bridge::classes::ToolAnswer::Allow => McpElicitationAction::Accept,
        mcp_bridge::classes::ToolAnswer::Refuse => McpElicitationAction::Decline,
        mcp_bridge::classes::ToolAnswer::Ask => return None,
    };
    Some(json!({"id": id, "result": elicitation_action_result(action)}))
}

/// The Baaz tool an MCP tool-call elicitation gates: `_meta.tool_name`
/// (codex-cli 0.172.0 sends it), else the tool named in Codex's own gate
/// message (`Allow the <server> MCP server to run tool "<tool>"?`), and
/// only when the request's `serverName` is Baaz's bridge.
fn gated_baaz_tool(params: &Value) -> Option<String> {
    let server = params.get("serverName").and_then(Value::as_str)?;
    if server != crate::terminal::SERVER_NAME {
        return None;
    }
    let named = params.pointer("/_meta/tool_name").and_then(Value::as_str).filter(|tool| !tool.is_empty());
    match named {
        Some(tool) => Some(tool.to_owned()),
        None => crate::fold::parse_tool_gate(server, params.get("message").and_then(Value::as_str)?).map(|(_, tool)| tool),
    }
}

/// The approval mode the thread's turns run under, as the wire set it:
/// the mode the last `thread/start`, `thread/resume`, `turn/start` or
/// `thread/settings/update` carried (a `turn/start` override sticks for
/// later turns), and the one the server confirmed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WireModes {
    /// The mode the last mode-carrying request asked for, answered or not.
    pub attempted: Option<PermissionMode>,
    /// The mode the server took: a thread answer's own report, or a
    /// mode-carrying request it answered with success.
    pub in_force: Option<PermissionMode>,
}

/// The mode a client→server frame sets for the thread's turns, when it is
/// a `thread/start`, `thread/resume`, `turn/start` or
/// `thread/settings/update` carrying one. The last is sent only while no
/// turn runs (docs/90 2.11), so the mode it sets is the next turn's.
pub fn frame_mode(wire: &Value) -> Option<PermissionMode> {
    let method = wire.get("method").and_then(Value::as_str)?;
    if !matches!(method, "thread/start" | "thread/resume" | "turn/start" | "thread/settings/update") {
        return None;
    }
    let params = wire.get("params")?;
    permission_mode_from_codex(
        params.get("approvalPolicy")?,
        params.get("sandbox").or_else(|| params.get("sandboxPolicy")),
    )
}

/// The mode an MCP tool-call elicitation is judged under: the least
/// permitted of the mode the running turn is under — the one the wire put
/// in force, or one asked for and not yet answered — and the chip's.
/// Failing closed both ways (docs/90 2.2): a turn started Read-only stays
/// refused after a pick away it has not taken, a pick into Read-only
/// refuses at once, and a pick from Auto into Ask cards the running turn's
/// next act tool rather than accepting it. `None` only when nothing is
/// known.
pub fn mcp_gate_mode(chip: Option<PermissionMode>, wire: WireModes) -> Option<PermissionMode> {
    [wire.in_force, wire.attempted, chip].into_iter().flatten().min_by_key(|mode| permission_rank(*mode))
}

/// How permitted a mode is: Full access above Auto above Ask above Read-only.
fn permission_rank(mode: PermissionMode) -> u8 {
    match mode {
        PermissionMode::AllowAll => 3,
        PermissionMode::OnRequest => 2,
        PermissionMode::PromptUnmatched => 1,
        PermissionMode::DenyUnmatched => 0,
    }
}

impl ApprovalKind {
    /// Classify a server→client method: the three known approval requests,
    /// or `Unknown` for a future `*requestApproval` kind. `None` means the
    /// method is not an approval request at all. Elicitations are NOT
    /// classified here: only an `mcp_tool_call` elicitation is an
    /// approval (see [`elicitation_is_tool_approval`]), and that needs
    /// the params, not just the method.
    pub fn from_method(method: &str) -> Option<Self> {
        match method {
            "item/commandExecution/requestApproval" => Some(ApprovalKind::Command),
            "item/fileChange/requestApproval" => Some(ApprovalKind::FileChange),
            "item/permissions/requestApproval" => Some(ApprovalKind::Permissions),
            _ if method.contains("requestApproval") => Some(ApprovalKind::Unknown),
            _ => None,
        }
    }

    /// The human question a pending approval asks with, in the words every
    /// approval card asks with ("Run this command?")
    /// — never the wire method, which is what the tap carried before
    /// when the request named no `reason`. The model's reason stays on
    /// the transcript card. An MCP elicitation carries its own sentence
    /// (`message`), so this is only its fallback.
    pub fn headline(self) -> &'static str {
        match self {
            ApprovalKind::Command => "Run this command?",
            ApprovalKind::FileChange => "Edit this file?",
            ApprovalKind::Permissions => "Change permissions?",
            ApprovalKind::McpElicitation => "Use this tool?",
            ApprovalKind::Unknown => "Continue?",
        }
    }
}

/// A server approval request waiting for a decision: the JSON-RPC id to
/// answer plus what the model said it wants, in its own words.
#[derive(Clone, Debug, PartialEq, Eq)]
struct PendingApproval {
    /// The server request id, echoed in our answer.
    request_id: Value,
    /// The owning thread, for event attribution.
    thread_id: String,
    /// The wire item id (`exec-…`), which [`provider::Command::DecideApproval`]
    /// names.
    item_id: String,
    /// The model's human sentence justifying the request.
    headline: String,
    /// Which answer shape this request accepts, fixed at arrival.
    kind: ApprovalKind,
}

/// One pending approval, pointed at — not the full card. Enough to find it
/// and decide it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingApprovalView {
    /// The wire item id.
    pub item_id: String,
    /// The owning thread.
    pub thread_id: String,
    /// The model's human sentence justifying the request.
    pub headline: String,
}

/// A server question request Baaz refused to settle blind: the JSON-RPC id
/// already answered with "cannot serve", kept so the UI can at least see it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct PendingQuestion {
    /// The prompt's id (`itemId`, `callId`, or the request id fallback).
    question_id: String,
    /// The owning thread, for event attribution.
    thread_id: String,
    /// One-line human summary of what is being asked.
    headline: String,
}

/// One pending question, pointed at — not the full prompt. Enough to surface
/// it in [`RunningChild::pending_questions`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingQuestionView {
    /// The prompt's id.
    pub question_id: String,
    /// The owning thread.
    pub thread_id: String,
    /// One-line human summary of what is being asked.
    pub headline: String,
}

/// The answer lane for one in-flight request: the `result`, or the wire
/// error message (or why no answer can come: the child exited, the write
/// failed).
pub type Answer = Result<Value, String>;

/// What the pump and the request lane share.
#[derive(Debug, Default)]
struct Shared {
    /// Approval requests waiting for a decision, by wire item id.
    approvals: HashMap<String, PendingApproval>,
    /// Question requests already refused with "cannot serve", by prompt id.
    /// Kept so [`RunningChild::pending_questions`] can surface them.
    questions: HashMap<String, PendingQuestion>,
    /// The mode the thread's turns run under (see [`mcp_gate_mode`]).
    modes: WireModes,
    start: Option<StartingTurn>,
}

/// A Stop pressed before Codex names the turn waits on this specific start.
/// The first notification or start reply supplies the id to all its waiters.
#[derive(Debug)]
struct StartingTurn {
    request: String,
    thread: String,
    turn: Option<String>,
    waiting: Vec<Sender<String>>,
}

impl StartingTurn {
    fn identify(&mut self, turn: &str) {
        if self.turn.is_none() {
            self.turn = Some(turn.to_owned());
            for waiter in self.waiting.drain(..) { let _ = waiter.send(turn.to_owned()); }
        }
    }
}

/// Why every request still in flight fails when the child's stdout ends:
/// no answer is coming, and a caller must not sit out the whole 120 s and
/// then report a misleading timeout for a process that already exited.
const EXITED_BEFORE_ANSWERING: &str = "the agent process exited before answering";

/// The child died under the session (docs/71 §2): every approval and
/// question it raised is settled as cancelled here, in the adapter — the
/// answerable records go, so a late decision is refused as unknown and
/// can never reach a new child under a stale request id — and the turn it
/// was running closes with the exit named, before the lost connection is
/// reported.
fn settle_lost_child(
    shared: &Arc<Mutex<Shared>>,
    fold: &Arc<Mutex<CodexFold>>,
    events: &Sender<ProviderEvent>,
    reason: &str,
) {
    if let Ok(mut shared) = shared.lock() {
        shared.approvals.clear();
        shared.questions.clear();
        shared.start = None;
    }
    let (session_id, deltas) = match fold.lock() {
        Ok(mut fold) => (fold.session_id().map(str::to_owned), fold.abandon_live_turn(reason)),
        Err(_) => return,
    };
    if !deltas.is_empty() {
        let _ = events.send(ProviderEvent::Deltas { session_id, deltas });
    }
}

/// A request that never got its answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RequestError {
    /// What went wrong.
    pub reason: String,
}

impl std::fmt::Display for RequestError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "codex request failed: {}", self.reason)
    }
}

impl std::error::Error for RequestError {}

/// The client's `initialize` call. `id` is caller-chosen (1 in the fixture);
/// the server answers with its user agent, codex home, and platform.
pub fn initialize_request(id: u64, client_version: &str) -> Value {
    json!({
        "id": id,
        "method": "initialize",
        "params": {
            "clientInfo": {"name": "baaz", "title": "Baaz", "version": client_version},
            "capabilities": {"experimentalApi": true}
        }
    })
}

/// The `initialized` notification completing the handshake. No id: the
/// server sends nothing back.
pub fn initialized_notification() -> Value {
    json!({"method": "initialized", "params": {}})
}

/// The `approvalPolicy` (`AskForApproval`) and `sandbox` (`SandboxMode`)
/// spellings each neutral approval mode opens a thread with, per
/// `ThreadStartParams.json` / `ThreadResumeParams.json` (codex-cli
/// 0.144.6 schema, generated 2026-10-16). A live `thread/start` handshake
/// (no turn) answered each pair back as sent, the sandbox as its tagged
/// `SandboxPolicy` object. The per-turn override was never executed live:
/// that needs a turn.
pub fn codex_thread_mode(mode: PermissionMode) -> (&'static str, &'static str) {
    match mode {
        PermissionMode::AllowAll => ("never", "danger-full-access"),
        PermissionMode::OnRequest => ("on-request", "workspace-write"),
        PermissionMode::PromptUnmatched => ("untrusted", "workspace-write"),
        PermissionMode::DenyUnmatched => ("never", "read-only"),
    }
}

/// The same mode as a per-turn override: `turn/start` takes the policy
/// spelled as above but the sandbox as a tagged `SandboxPolicy` object
/// (`TurnStartParams.json`: "for this turn and subsequent turns").
pub fn codex_turn_sandbox_policy(mode: PermissionMode) -> Value {
    let kind = match codex_thread_mode(mode).1 {
        "danger-full-access" => "dangerFullAccess",
        "read-only" => "readOnly",
        _ => "workspaceWrite",
    };
    json!({"type": kind})
}

/// The neutral mode behind what the server reports a thread runs under:
/// `approvalPolicy` plus the sandbox, either as a `SandboxMode` string or a
/// tagged `SandboxPolicy` object (`thread/start` and `thread/resume`
/// answers carry `sandbox`, `thread/settings/updated` carries
/// `sandboxPolicy`). `untrusted` asks for anything unmatched;
/// `on-request` lets the model ask; `never` with full access runs
/// everything, and `never` inside the read-only sandbox refuses what the
/// sandbox does. `never` inside `workspace-write` matches no chip: Read-only
/// would understate what the thread may write and Full access would claim
/// more than it has, so it folds to nothing — the chip never shows less
/// access than the thread holds. A granular policy has no neutral spelling
/// and folds to nothing too.
pub fn permission_mode_from_codex(approval: &Value, sandbox: Option<&Value>) -> Option<PermissionMode> {
    let sandbox = sandbox.and_then(|sandbox| {
        sandbox.as_str().or_else(|| sandbox.get("type").and_then(Value::as_str))
    });
    match approval.as_str()? {
        "untrusted" => Some(PermissionMode::PromptUnmatched),
        "on-request" => Some(PermissionMode::OnRequest),
        "never" => match sandbox {
            Some("dangerFullAccess" | "danger-full-access" | "externalSandbox") => {
                Some(PermissionMode::AllowAll)
            }
            Some("readOnly" | "read-only") => Some(PermissionMode::DenyUnmatched),
            _ => None,
        },
        _ => None,
    }
}

/// The mode a `thread/start` or `thread/resume` answer reports (see
/// [`permission_mode_from_codex`]).
pub fn reported_mode(result: &Value) -> Option<PermissionMode> {
    permission_mode_from_codex(result.get("approvalPolicy")?, result.get("sandbox"))
}

/// Add `approvalPolicy` and `sandbox` to thread params when a mode was
/// asked for; `None` leaves the shape as it was and the server decides.
fn with_thread_mode(params: &mut serde_json::Map<String, Value>, mode: Option<PermissionMode>) {
    if let Some(mode) = mode {
        let (approval, sandbox) = codex_thread_mode(mode);
        params.insert("approvalPolicy".to_owned(), Value::String(approval.to_owned()));
        params.insert("sandbox".to_owned(), Value::String(sandbox.to_owned()));
    }
}

/// The `thread/start` call. `model` is always explicit: an account that
/// rejects the owner's configured default fails the turn otherwise, so there
/// is no "server default" lane. Baaz cannot choose the thread id — the
/// server mints it and returns it (see [`thread_ids`]). `mode` opens the
/// thread under that approval policy and sandbox (see
/// [`codex_thread_mode`]); `None` omits both keys.
///
/// `note` is Baaz's appended note (`provider::note`), sent as
/// `developerInstructions`: added beside Codex's own prompt, never in place
/// of it. A compaction keeps it (probed live 25 Nov 2026).
pub fn thread_start_request(id: u64, cwd: &str, model: &str, mode: Option<PermissionMode>, note: Option<&str>) -> Value {
    let mut params = serde_json::Map::with_capacity(5);
    params.insert("cwd".to_owned(), Value::String(cwd.to_owned()));
    params.insert("model".to_owned(), Value::String(model.to_owned()));
    with_thread_mode(&mut params, mode);
    with_note(&mut params, note);
    json!({"id": id, "method": "thread/start", "params": Value::Object(params)})
}

/// The `turn/start` call carrying one text input. `effort` overrides the
/// reasoning effort for this turn and subsequent ones (per
/// `TurnStartParams.json`); `None` omits the key and the server decides —
/// the Default chip, byte-identical to the old shape. `mode` overrides the
/// approval policy and sandbox the same way — a mid-session pick — and
/// `None` omits both.
pub fn turn_start_request(
    id: u64,
    thread_id: &str,
    model: &str,
    text: &str,
    effort: Option<&str>,
    mode: Option<PermissionMode>,
) -> Value {
    let mut params = serde_json::Map::with_capacity(6);
    params.insert("threadId".to_owned(), Value::String(thread_id.to_owned()));
    params.insert("model".to_owned(), Value::String(model.to_owned()));
    params.insert("input".to_owned(), json!([{"type": "text", "text": text}]));
    if let Some(effort) = effort.filter(|effort| !effort.is_empty()) {
        params.insert("effort".to_owned(), Value::String(effort.to_owned()));
    }
    if let Some(mode) = mode {
        let (approval, _) = codex_thread_mode(mode);
        params.insert("approvalPolicy".to_owned(), Value::String(approval.to_owned()));
        params.insert("sandboxPolicy".to_owned(), codex_turn_sandbox_policy(mode));
    }
    json!({"id": id, "method": "turn/start", "params": Value::Object(params)})
}

/// `thread/settings/update` (codex-cli 0.172.0, experimental API, probed
/// live in): the thread's approval policy and
/// sandbox for its next turns, set now rather than on the next
/// `turn/start`. Sent before `thread/goal/set`, because an active goal
/// makes Codex start a turn by itself under the thread's held settings,
/// with no `turn/start` to carry a pending pick.
pub fn thread_settings_update_request(id: u64, thread_id: &str, mode: PermissionMode) -> Value {
    let (approval, _) = codex_thread_mode(mode);
    json!({
        "id": id,
        "method": "thread/settings/update",
        "params": {
            "threadId": thread_id,
            "approvalPolicy": approval,
            "sandboxPolicy": codex_turn_sandbox_policy(mode),
        }
    })
}

/// The `effort` a `turn/start` carries, given the session's pick, the
/// last level a started turn carried (`sticky`), and the model's catalog
/// default. `TurnStartParams.effort` applies "for this turn and subsequent
/// turns", and the 0.144.6 schema gives no reset spelling (`null` is
/// typed the same as absent), so Default after a non-default pick sends
/// the model's `defaultReasoningEffort` explicitly; Default with nothing
/// standing omits the key, byte-identical to the old shape. A reset whose
/// default is unknown omits the key too — never a guessed level.
///
/// A pick the thread already holds is not re-sent (docs/88 C.6): the
/// level a started turn carried (`sticky`), or — with nothing standing —
/// the model's own default. Re-sending it changed nothing but the request
/// (and made the first request differ from the thread's prewarm).
pub fn turn_effort(picked: Option<&str>, sticky: Option<&str>, model_default: Option<&str>) -> Option<String> {
    match picked.filter(|level| !level.is_empty()) {
        Some(level) if sticky == Some(level) => None,
        Some(level) if sticky.is_none() && model_default == Some(level) => None,
        Some(level) => Some(level.to_owned()),
        None if sticky.is_some() => model_default.map(str::to_owned),
        None => None,
    }
}

/// The `thread/resume` call rejoining a stored thread by id. Per
/// `ThreadResumeParams` only `threadId` is required; the response carries
/// the thread (with its `turns[]` history, per the `Thread.turns`
/// description) plus the effective `model` (see [`resume_ids`]).
/// Captured in `fixtures/codex/resume.jsonl`. `mode`
/// rejoins under that approval policy and sandbox, as on `thread/start`.
///
/// `note`: the bytes the thread was opened with, so the
/// prompt prefix stays what it was.
pub fn thread_resume_request(id: u64, thread_id: &str, mode: Option<PermissionMode>, note: Option<&str>) -> Value {
    let mut params = serde_json::Map::with_capacity(4);
    params.insert("threadId".to_owned(), Value::String(thread_id.to_owned()));
    with_thread_mode(&mut params, mode);
    with_note(&mut params, note);
    json!({"id": id, "method": "thread/resume", "params": Value::Object(params)})
}

/// `developerInstructions`: the one place Codex is given Baaz's note.
fn with_note(params: &mut serde_json::Map<String, Value>, note: Option<&str>) {
    if let Some(note) = note.filter(|note| !note.is_empty()) {
        params.insert("developerInstructions".to_owned(), Value::String(note.to_owned()));
    }
}

/// Add a message's images to a `turn/start` or `turn/steer` frame's input, by
/// value as data URLs (schema `UserInput`, codex-cli 0.172.0). A
/// message of images alone carries no empty text part.
pub fn with_images(frame: &mut Value, images: &[String]) {
    if images.is_empty() {
        return;
    }
    let Some(input) = frame.pointer_mut("/params/input").and_then(Value::as_array_mut) else { return };
    input.retain(|part| part.get("text").and_then(Value::as_str) != Some(""));
    input.extend(images.iter().map(|url| json!({"type": "image", "url": url})));
}

/// The `turn/steer` call injecting input into the running turn.
/// `expected_turn_id` closes the race where the turn changes under us.
pub fn turn_steer_request(id: u64, thread_id: &str, expected_turn_id: &str, text: &str) -> Value {
    json!({
        "id": id,
        "method": "turn/steer",
        "params": {
            "threadId": thread_id,
            "expectedTurnId": expected_turn_id,
            "input": [{"type": "text", "text": text}]
        }
    })
}

/// `thread/compact/start`: compact the thread now. Answers `{}` at once;
/// the work runs as a turn of its own holding one `contextCompaction` item
///.
pub fn thread_compact_request(id: u64, thread_id: &str) -> Value {
    json!({
        "id": id,
        "method": "thread/compact/start",
        "params": {"threadId": thread_id}
    })
}

/// `thread/fork` (probed live 25 Nov 2026, codex 0.144.6):
/// a new thread holding the source's turns through `last_turn` (all of
/// them when `None`), the source untouched.
pub fn thread_fork_request(id: u64, thread_id: &str, last_turn: Option<&str>, cwd: Option<&str>) -> Value {
    let mut params = json!({"threadId": thread_id});
    if let Some(turn) = last_turn {
        params["lastTurnId"] = json!(turn);
    }
    // docs/87 18.9 (probed live 26 Nov 2026): the fork runs in `cwd`, and a
    // resume in a fresh app-server keeps it.
    if let Some(cwd) = cwd {
        params["cwd"] = json!(cwd);
    }
    json!({"id": id, "method": "thread/fork", "params": params})
}

/// docs/90 10.5: `thread/fork` sent by the branch's OWN app-server
/// as its first act, with the mode and Baaz's note a resume would carry. Its
/// answer has `thread/resume`'s shape (`thread` with `id`, `sessionId`,
/// `turns`, `cwd`; `model`, `approvalPolicy`, `sandbox`), so it lands the
/// same way. Probed live 2 Dec 2026: a fresh
/// app-server forks a thread another app-server holds, keeps the fork as
/// its own writer, and the fork answers with the history through the cut.
pub fn thread_fork_as_resume_request(
    id: u64,
    source_thread: &str,
    last_turn: Option<&str>,
    cwd: Option<&str>,
    mode: Option<PermissionMode>,
    note: Option<&str>,
) -> Value {
    let mut request = thread_fork_request(id, source_thread, last_turn, cwd);
    if let Some(params) = request.get_mut("params").and_then(Value::as_object_mut) {
        with_thread_mode(params, mode);
        with_note(params, note);
    }
    request
}

/// The new thread's id from a `thread/fork` result.
pub fn fork_thread_id(result: &Value) -> Option<String> {
    result.get("thread")?.get("id")?.as_str().map(str::to_owned)
}

/// `thread/goal/set`: the thread's goal,
/// active or paused.
pub fn thread_goal_set_request(id: u64, thread_id: &str, objective: &str, paused: bool) -> Value {
    json!({
        "id": id,
        "method": "thread/goal/set",
        "params": {"threadId": thread_id, "objective": objective, "status": if paused { "paused" } else { "active" }}
    })
}

/// `thread/goal/clear`: the thread works toward nothing.
pub fn thread_goal_clear_request(id: u64, thread_id: &str) -> Value {
    json!({"id": id, "method": "thread/goal/clear", "params": {"threadId": thread_id}})
}

/// Inject a stopped reply as an assistant message so the agent can
/// continue from it. The injected item is absent from `thread/resume`,
/// and the caller does not wait for an acknowledgement. In a steered turn
/// it is only the answer after the last steer: an answer a steer cut short
/// stays on screen, but Codex discarded it and it would land out of order
/// after the abort (A-022).
fn cut_off_request(thread_id: &str, words: &str) -> Value {
    json!({
        "id": format!("baaz-cut-off-{}", provider::new_request_id()),
        "method": "thread/inject_items",
        "params": {
            "threadId": thread_id,
            "items": [{"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": words}]}],
        }
    })
}

/// The `turn/interrupt` call stopping the named turn.
pub fn turn_interrupt_request(id: u64, thread_id: &str, turn_id: &str) -> Value {
    json!({
        "id": id,
        "method": "turn/interrupt",
        "params": {"threadId": thread_id, "turnId": turn_id}
    })
}

/// One row of the `model/list` catalog: the wire id plus the human
/// presentation the picker shows. The key is `data`, not `models`:
/// `result.data[]`, in provider order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelInfo {
    /// The catalog model id: what `thread/start` and `turn/start` carry.
    pub id: String,
    /// The human label (`displayName`), falling back to the id when the
    /// server sends none. The picker reads this; the wire never does.
    pub label: String,
    /// The server's one-line description, when it sends one.
    pub description: Option<String>,
    /// A hidden row: the menu lists it only when it is the active one
    /// (`includeHidden: true` returns `gpt-reserve`
    /// with `"hidden": true` first).
    pub hidden: bool,
    /// The row flagged `isDefault`: what an absent model request resolves
    /// to when the caller names none.
    pub is_default: bool,
    /// The levels this model accepts, in provider order: the row's own
    /// `supportedReasoningEfforts`, so the effort menu follows the
    /// selected model with no second fetch.
    pub efforts: Vec<SupportedEffort>,
    /// The row's `defaultReasoningEffort` (required on `Model` in the
    /// 0.144.6 schema): the level a Default turn resets to after a pick,
    /// since an omitted `effort` leaves the last override standing.
    pub default_effort: Option<String>,
}

/// The `model/list` call: always with `includeHidden: true` (a hidden row
/// that is the session's model must still be nameable), plus `cursor` when
/// following a page. The response carries `data[]` and `nextCursor`; a null
/// cursor ends the walk (six rows, `nextCursor`
/// null; a bogus cursor is refused with `invalid cursor`, proving the
/// server reads `cursor`).
pub fn model_list_request(id: u64, cursor: Option<&str>) -> Value {
    let mut params = serde_json::Map::with_capacity(2);
    params.insert("includeHidden".to_owned(), Value::Bool(true));
    if let Some(cursor) = cursor.filter(|cursor| !cursor.is_empty()) {
        params.insert("cursor".to_owned(), Value::String(cursor.to_owned()));
    }
    json!({"id": id, "method": "model/list", "params": Value::Object(params)})
}

/// The next page's cursor out of a `model/list` response: `None` on the
/// last page (`nextCursor` null or absent), never an empty string.
pub fn next_cursor(result: &Value) -> Option<String> {
    result
        .get("nextCursor")
        .and_then(Value::as_str)
        .filter(|cursor| !cursor.is_empty())
        .map(str::to_owned)
}

/// The model catalog out of one `model/list` response page: ids, human
/// labels, descriptions, hidden and default flags, and each row's own
/// reasoning levels, in provider order. See [`ModelInfo`] for the key.
/// Callers walking pages concatenate one call per page (see
/// [`next_cursor`]).
pub fn model_catalog(result: &Value) -> Vec<ModelInfo> {
    result
        .get("data")
        .and_then(Value::as_array)
        .map(|data| {
            data.iter()
                .filter_map(|row| {
                    let id = row.get("id").and_then(Value::as_str)?;
                    let label = row
                        .get("displayName")
                        .and_then(Value::as_str)
                        .filter(|label| !label.is_empty())
                        .unwrap_or(id);
                    Some(ModelInfo {
                        id: id.to_owned(),
                        label: label.to_owned(),
                        description: row
                            .get("description")
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                        hidden: row
                            .get("hidden")
                            .and_then(Value::as_bool)
                            .unwrap_or(false),
                        is_default: row
                            .get("isDefault")
                            .and_then(Value::as_bool)
                            .unwrap_or(false),
                        efforts: supported_efforts(result, id),
                        default_effort: row
                            .get("defaultReasoningEffort")
                            .and_then(Value::as_str)
                            .filter(|level| !level.is_empty())
                            .map(str::to_owned),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The model ids out of a `model/list` response, in provider order: the
/// [`model_catalog`] ids without their labels. One parse, so the `data`
/// (not `models`) key lives in exactly one place.
pub fn model_ids(result: &Value) -> Vec<String> {
    model_catalog(result).into_iter().map(|row| row.id).collect()
}

/// One `supportedReasoningEfforts` entry on a `model/list` row: a level the
/// named model — and only that model — accepts, with the provider's own
/// description of it. The list is per-model, not per-provider: two rows in
/// the same response can and do differ (`gpt-5.6-sol` carries `ultra`,
/// `gpt-5.5` stops at `xhigh` in `fixtures/codex/basic.jsonl`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SupportedEffort {
    /// The level id, e.g. `"low"`: what the effort picker shows and what a
    /// per-model effort channel would carry.
    pub id: String,
    /// The provider's own description of the level, when it sends one.
    /// The picker reads this before anything Baaz would write.
    pub description: Option<String>,
}

/// The reasoning levels one catalog model supports, in provider order: the
/// `supportedReasoningEfforts[]` of the `data[]` row naming `model_id`.
/// A model with no row, or a row with no such key, supports nothing here —
/// an empty answer, never a guessed menu. Entries without a
/// `reasoningEffort` id are skipped, not fabricated.
pub fn supported_efforts(result: &Value, model_id: &str) -> Vec<SupportedEffort> {
    result
        .get("data")
        .and_then(Value::as_array)
        .and_then(|data| {
            data.iter().find(|row| row.get("id").and_then(Value::as_str) == Some(model_id))
        })
        .and_then(|row| row.get("supportedReasoningEfforts"))
        .and_then(Value::as_array)
        .map(|levels| {
            levels
                .iter()
                .filter_map(|level| {
                    let id = level.get("reasoningEffort").and_then(Value::as_str)?;
                    Some(SupportedEffort {
                        id: id.to_owned(),
                        description: level
                            .get("description")
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The default model out of a `model/list` response: the row flagged
/// `isDefault`, else the first row, else none.
pub fn default_model(result: &Value) -> Option<String> {
    let data = result.get("data").and_then(Value::as_array)?;
    data.iter()
        .find(|row| row.get("isDefault").and_then(Value::as_bool).unwrap_or(false))
        .or_else(|| data.first())
        .and_then(|row| row.get("id").and_then(Value::as_str).map(str::to_owned))
}

/// The minted `(thread_id, session_id)` out of a `thread/start` response.
/// Equal on a fresh thread; the session mapping stores both rather than
/// assuming either.
pub fn thread_ids(result: &Value) -> Option<(String, String)> {
    let thread = result.get("thread")?;
    Some((
        thread.get("id").and_then(Value::as_str)?.to_owned(),
        thread.get("sessionId").and_then(Value::as_str)?.to_owned(),
    ))
}

/// The resumed `(thread_id, session_id, model)` out of a `thread/resume`
/// response: `result.thread.id`, `result.thread.sessionId`, and the
/// top-level `result.model`. `None` when any of the three is missing —
/// never a defaulted guess. On a fresh thread the two ids are equal;
/// Baaz stores both rather than assuming either.
pub fn resume_ids(result: &Value) -> Option<(String, String, String)> {
    let thread = result.get("thread")?;
    Some((
        thread.get("id").and_then(Value::as_str)?.to_owned(),
        thread.get("sessionId").and_then(Value::as_str)?.to_owned(),
        result.get("model").and_then(Value::as_str)?.to_owned(),
    ))
}

/// The reasoning level a resumed thread runs at (`result.reasoningEffort`,
/// carried by every `thread/resume` answer captured in
/// `fixtures/codex/resume.jsonl`), when the server says it.
pub fn resume_effort(result: &Value) -> Option<String> {
    result.get("reasoningEffort").and_then(Value::as_str).filter(|level| !level.is_empty()).map(str::to_owned)
}

/// The resumed thread's working directory (`result.thread.cwd`), when the
/// server says it: the gated MCP tools run there, and their elicitation
/// approvals name it.
pub fn resume_cwd(result: &Value) -> Option<String> {
    result.get("thread")?.get("cwd").and_then(Value::as_str).filter(|cwd| !cwd.is_empty()).map(str::to_owned)
}

/// The history turns out of a `thread/resume` response:
/// `result.thread.turns[]`, each carrying its own `items[]` (see `Turn`
/// in the v2 schema bundle). Empty (not missing-is-an-error) when the
/// thread has no turns yet — an untouched thread resumes with no history.
pub fn resume_turns(result: &Value) -> Vec<Value> {
    result
        .get("thread")
        .and_then(|thread| thread.get("turns"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

/// The started turn id out of a `turn/start` response.
pub fn turn_id_from(result: &Value) -> Option<String> {
    result.get("turn").and_then(|turn| turn.get("id")).and_then(Value::as_str).map(str::to_owned)
}

/// A command-execution approval decision, typed per approval kind so the
/// wire token can never be a string literal — and an execpolicy or network
/// amendment can never be offered to a file-change request: that variant
/// simply does not exist on [`FileChangeApprovalDecision`], so the pairing
/// fails to compile instead of failing closed at runtime.
///
/// The token is `accept`: replying `approved` is silently treated as a
/// refusal (`status:"declined"` in the log, no schema error), which is the
/// safe direction but indistinguishable from a real denial. Per
/// `CommandExecutionRequestApprovalResponse.json`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommandApprovalDecision {
    /// Run it, once (`accept`).
    Accept,
    /// Run it and stop asking, session-scoped (`acceptForSession`).
    AcceptForSession,
    /// Run it and persist the proposed execpolicy amendment, so future
    /// matching commands run without prompting.
    AcceptWithExecpolicyAmendment {
        /// The amended execpolicy rules, echoed from the request's
        /// `proposedExecpolicyAmendment`.
        execpolicy_amendment: Vec<String>,
    },
    /// Persist a network policy rule for the host (the persistent
    /// counterpart to `acceptForSession` for network access).
    ApplyNetworkPolicyAmendment {
        /// The host the rule covers.
        host: String,
        /// Whether the host is allowed or denied.
        action: NetworkPolicyAction,
    },
    /// Refuse; the turn continues (`decline`).
    Decline,
    /// Refuse; the turn is interrupted (`cancel`).
    Cancel,
}

/// The persistent network rule action in
/// `applyNetworkPolicyAmendment.network_policy_amendment`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NetworkPolicyAction {
    /// Allow the host (`allow`).
    Allow,
    /// Deny the host (`deny`).
    Deny,
}

impl NetworkPolicyAction {
    /// The wire token.
    pub fn wire(&self) -> &'static str {
        match self {
            NetworkPolicyAction::Allow => "allow",
            NetworkPolicyAction::Deny => "deny",
        }
    }

    /// Parse the wire token; anything else is `None`, never a default.
    pub fn parse(token: &str) -> Option<Self> {
        match token {
            "allow" => Some(NetworkPolicyAction::Allow),
            "deny" => Some(NetworkPolicyAction::Deny),
            _ => None,
        }
    }
}

/// A file-change approval decision. Deliberately narrower than
/// [`CommandApprovalDecision`]: `FileChangeRequestApprovalResponse.json`
/// admits exactly these four string tokens and no amendment object, so an
/// amendment sent here would be a runtime rejection — the missing variants
/// make it a compile error instead.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileChangeApprovalDecision {
    /// Approve the file changes, once (`accept`).
    Accept,
    /// Approve and stop asking for the same files, session-scoped
    /// (`acceptForSession`).
    AcceptForSession,
    /// Refuse; the turn continues (`decline`).
    Decline,
    /// Refuse; the turn is interrupted (`cancel`).
    Cancel,
}

/// How long a permissions grant lasts. Per
/// `PermissionsRequestApprovalResponse.json`; defaults to the turn.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PermissionGrantScope {
    /// The grant lasts for this turn (the schema default).
    #[default]
    Turn,
    /// The grant lasts for the session.
    Session,
}

impl PermissionGrantScope {
    /// The wire token.
    pub fn wire(&self) -> &'static str {
        match self {
            PermissionGrantScope::Turn => "turn",
            PermissionGrantScope::Session => "session",
        }
    }

    /// Parse the wire token; anything else is `None`, never a default.
    pub fn parse(token: &str) -> Option<Self> {
        match token {
            "turn" => Some(PermissionGrantScope::Turn),
            "session" => Some(PermissionGrantScope::Session),
            _ => None,
        }
    }
}

/// The answer to a `permissions/requestApproval`: a completely different
/// shape from the other two kinds — no `decision` field at all, just the
/// granted profile plus scope. Per
/// `PermissionsRequestApprovalResponse.json`.
#[derive(Clone, Debug, PartialEq)]
pub struct PermissionsApprovalAnswer {
    /// The granted permission profile (`GrantedPermissionProfile` shape).
    /// Carried as raw JSON: the profile is a wide overlay the adapter never
    /// interprets, only echoes.
    pub permissions: Value,
    /// How long the grant lasts.
    pub scope: PermissionGrantScope,
    /// When set, every subsequent command in this turn is reviewed before
    /// normal sandboxed execution. `None` omits the key (schema null).
    pub strict_auto_review: Option<bool>,
}

/// Any approval answer, tagged by the kind it may satisfy. Constructing the
/// wrong pairing (an amendment for a file change, a `decision` for a
/// permissions request) is impossible at this layer: the per-kind answer
/// fns take only their own decision type.
#[derive(Clone, Debug, PartialEq)]
pub enum ApprovalAnswer {
    /// Answer a command-execution approval.
    Command(CommandApprovalDecision),
    /// Answer a file-change approval.
    FileChange(FileChangeApprovalDecision),
    /// Answer a permissions approval.
    Permissions(PermissionsApprovalAnswer),
    /// Answer an MCP tool-call elicitation.
    McpElicitation(McpElicitationAction),
}

/// The person's answer to an MCP tool-call elicitation. Typed per
/// `McpServerElicitationAction` in
/// `McpServerElicitationRequestResponse.json`: exactly `accept`,
/// `decline` and `cancel` — there is deliberately no session-scoped
/// variant, because the response shape admits no scope: answering
/// "for this session" would promise what the wire cannot carry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum McpElicitationAction {
    /// Run the tool call, once (`accept`).
    Accept,
    /// Refuse; the turn continues (`decline`).
    Decline,
    /// Refuse; the turn is interrupted (`cancel`).
    Cancel,
}

impl McpElicitationAction {
    /// The wire token.
    pub fn wire(self) -> &'static str {
        match self {
            McpElicitationAction::Accept => "accept",
            McpElicitationAction::Decline => "decline",
            McpElicitationAction::Cancel => "cancel",
        }
    }
}

/// The `result` answering a command-execution approval:
/// `{"decision": <token or amendment object>}`.
pub fn command_decision_result(decision: &CommandApprovalDecision) -> Value {
    let decision_value = match decision {
        CommandApprovalDecision::Accept => json!("accept"),
        CommandApprovalDecision::AcceptForSession => json!("acceptForSession"),
        CommandApprovalDecision::AcceptWithExecpolicyAmendment { execpolicy_amendment } => {
            json!({"acceptWithExecpolicyAmendment": {"execpolicy_amendment": execpolicy_amendment}})
        }
        CommandApprovalDecision::ApplyNetworkPolicyAmendment { host, action } => {
            json!({"applyNetworkPolicyAmendment":
                {"network_policy_amendment": {"host": host, "action": action.wire()}}})
        }
        CommandApprovalDecision::Decline => json!("decline"),
        CommandApprovalDecision::Cancel => json!("cancel"),
    };
    json!({"decision": decision_value})
}

/// The `result` answering a file-change approval:
/// `{"decision": <one of the four tokens>}`.
pub fn file_change_decision_result(decision: FileChangeApprovalDecision) -> Value {
    let token = match decision {
        FileChangeApprovalDecision::Accept => "accept",
        FileChangeApprovalDecision::AcceptForSession => "acceptForSession",
        FileChangeApprovalDecision::Decline => "decline",
        FileChangeApprovalDecision::Cancel => "cancel",
    };
    json!({"decision": token})
}

/// The `result` answering a permissions approval:
/// `{permissions, scope, strictAutoReview}` — no `decision` field.
pub fn permissions_answer_result(answer: &PermissionsApprovalAnswer) -> Value {
    let mut result = serde_json::Map::with_capacity(3);
    result.insert("permissions".to_owned(), answer.permissions.clone());
    result.insert("scope".to_owned(), Value::String(answer.scope.wire().to_owned()));
    if let Some(strict) = answer.strict_auto_review {
        result.insert("strictAutoReview".to_owned(), Value::Bool(strict));
    }
    Value::Object(result)
}

/// The `result` for any approval answer, routed by kind.
pub fn approval_answer_result(answer: &ApprovalAnswer) -> Value {
    match answer {
        ApprovalAnswer::Command(decision) => command_decision_result(decision),
        ApprovalAnswer::FileChange(decision) => {
            file_change_decision_result(*decision)
        }
        ApprovalAnswer::Permissions(answer) => permissions_answer_result(answer),
        ApprovalAnswer::McpElicitation(action) => elicitation_action_result(*action),
    }
}

/// The `result` answering an MCP tool-call elicitation:
/// `{"action": <token>}` with the filled form under `content` on
/// accept. Per `McpServerElicitationRequestResponse.json` the content
/// mirrors RMCP `CreateElicitationResult`: with an empty
/// `requestedSchema` (what a tool-call approval carries — the form
/// asks nothing, it only gates) the honest fill is `{}`. Decline and
/// cancel carry no content, by the same schema.
pub fn elicitation_action_result(action: McpElicitationAction) -> Value {
    match action {
        McpElicitationAction::Accept => {
            json!({"action": action.wire(), "content": {}})
        }
        McpElicitationAction::Decline | McpElicitationAction::Cancel => {
            json!({"action": action.wire()})
        }
    }
}

fn required_str(params: &Value, key: &str) -> Option<String> {
    params.get(key).and_then(Value::as_str).map(str::to_owned)
}

fn optional_str(params: &Value, key: &str) -> Option<String> {
    params.get(key).and_then(Value::as_str).map(str::to_owned)
}

/// A decoded `item/fileChange/requestApproval` params. The shape comes from
/// `FileChangeRequestApprovalParams.json`: no live capture of this request
/// exists, so this decoder is schema-read, never fixture-proven.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileChangeApprovalParams {
    /// The wire item id being approved.
    pub item_id: String,
    /// The owning thread.
    pub thread_id: String,
    /// The owning turn.
    pub turn_id: String,
    /// When the approval request started (unix millis).
    pub started_at_ms: i64,
    /// Unstable session write root the agent asks for, when present.
    pub grant_root: Option<String>,
    /// The model's human sentence, when present.
    pub reason: Option<String>,
}

impl FileChangeApprovalParams {
    /// Decode the request `params`. `None` when a required schema field
    /// (`itemId`, `threadId`, `turnId`, `startedAtMs`) is missing — never a
    /// defaulted guess.
    pub fn decode(params: &Value) -> Option<Self> {
        Some(Self {
            item_id: required_str(params, "itemId")?,
            thread_id: required_str(params, "threadId")?,
            turn_id: required_str(params, "turnId")?,
            started_at_ms: params.get("startedAtMs").and_then(Value::as_i64)?,
            grant_root: optional_str(params, "grantRoot"),
            reason: optional_str(params, "reason"),
        })
    }
}

/// A decoded `item/permissions/requestApproval` params. The shape comes
/// from `PermissionsRequestApprovalParams.json`: no live capture of this
/// request exists, so this decoder is schema-read, never fixture-proven.
#[derive(Clone, Debug, PartialEq)]
pub struct PermissionsApprovalParams {
    /// The wire item id being approved.
    pub item_id: String,
    /// The owning thread.
    pub thread_id: String,
    /// The owning turn.
    pub turn_id: String,
    /// When the approval request started (unix millis).
    pub started_at_ms: i64,
    /// The working directory the grant applies to.
    pub cwd: String,
    /// The requested permission profile (`RequestPermissionProfile` shape).
    /// Carried raw: the adapter never interprets it, only surfaces it.
    pub permissions: Value,
    /// The environment the grant applies to, when present.
    pub environment_id: Option<String>,
    /// The model's human sentence, when present.
    pub reason: Option<String>,
}

impl PermissionsApprovalParams {
    /// Decode the request `params`. `None` when a required schema field
    /// (`itemId`, `threadId`, `turnId`, `startedAtMs`, `cwd`,
    /// `permissions`) is missing — never a defaulted guess.
    pub fn decode(params: &Value) -> Option<Self> {
        Some(Self {
            item_id: required_str(params, "itemId")?,
            thread_id: required_str(params, "threadId")?,
            turn_id: required_str(params, "turnId")?,
            started_at_ms: params.get("startedAtMs").and_then(Value::as_i64)?,
            cwd: required_str(params, "cwd")?,
            permissions: params.get("permissions")?.clone(),
            environment_id: optional_str(params, "environmentId"),
            reason: optional_str(params, "reason"),
        })
    }
}

/// A running session child: request/response calls in, a pump thread for
/// everything the server sends unprompted. The child leads its own process
/// group ([`provider::runtime::ChildProcess`]).
pub struct RunningChild {
    rpc: RpcChild<String, Answer>,
    shared: Arc<Mutex<Shared>>,
}

/// What the pump says when the child died under the session, with the
/// child's last stderr line when it left one.
pub const CHILD_EXITED_REASON: &str = "the agent process exited";

/// The pump's lock on the fold. Another thread that panicked holding it
/// left it poisoned: this panics in turn, which the pump's guard catches —
/// the session then ends as Baaz's own internal error with the poison
/// cleared, never as the agent exiting, and never by quietly skipping the
/// line.
/// The write tag of an answer the pump gives on its own (an MCP tool call
/// its mode answers, a request this client cannot serve, an approval it
/// cannot read): its failure is a [`ProviderEvent::Notice`], see
/// [`unsent_notice`].
const UNSENT_ANSWER: &str = "baaz-unsent:answer";
/// The write tag of the request carrying a cut-off answer's last words.
const UNSENT_CUT_OFF: &str = "baaz-unsent:cut-off";

/// The banner words for a pump write that never reached the agent, by its
/// tag; `None` for a request's tag (its waiter hears the failure).
fn unsent_notice(tag: &str) -> Option<&'static str> {
    match tag {
        UNSENT_ANSWER => Some("The agent did not receive Baaz's answer to its request. It may wait until the session is opened again."),
        UNSENT_CUT_OFF => Some("The agent did not receive where its last answer was cut off."),
        _ => None,
    }
}

fn fold_or_fail(fold: &Mutex<CodexFold>) -> std::sync::MutexGuard<'_, CodexFold> {
    fold.lock().unwrap_or_else(|_| panic!("the Codex fold was poisoned by an earlier panic"))
}

impl RunningChild {
    /// Spawn `codex app-server` reading the owner's home: the status
    /// probe and the sign-in/out flows, which verify or change the
    /// owner's own login. The inherited desktop-agent env is still
    /// scrubbed ([`provider::child_env`]); only the home stays the
    /// owner's. Session children use [`Self::spawn_with_env`].
    pub fn spawn(
        program: &str,
        extra_args: &[String],
        fold: Arc<Mutex<CodexFold>>,
        events: Sender<ProviderEvent>,
    ) -> std::io::Result<Self> {
        Self::spawn_with_env(program, extra_args, &[], fold, events)
    }

    /// Spawn `codex app-server` for a session: `env` — the Baaz-owned
    /// `CODEX_HOME` from the caller — rides on top of the scrub, so Baaz
    /// threads never land in the owner's `~/.codex` listing.
    pub fn spawn_with_env(
        program: &str,
        extra_args: &[String],
        env: &[(String, String)],
        fold: Arc<Mutex<CodexFold>>,
        events: Sender<ProviderEvent>,
    ) -> std::io::Result<Self> {
        Self::start(None, program, extra_args, env, fold, events, provider::StderrTail::new())
    }

    /// [`Self::spawn_with_env`] draining the child's stderr into `stderr`,
    /// the adapter's one ring: a child that dies on its first breath still
    /// leaves its words for the failure view (docs/71 §3).
    pub(crate) fn start(
        owner: Option<&provider::runtime::ChildOwner>,
        program: &str,
        extra_args: &[String],
        env: &[(String, String)],
        fold: Arc<Mutex<CodexFold>>,
        events: Sender<ProviderEvent>,
        stderr: provider::StderrTail,
    ) -> std::io::Result<Self> {
        // `extra_args` rides after `app-server`: the global `-c`
        // config overrides live there too (`codex app-server -c …`), and
        // they are process-scoped — this child's config only. The child's
        // `PATH` is the login-shell `PATH`, then the program's own directory
        // (docs/90 4.9), so a Dock launch still runs a home install and its
        // `env`-shebang neighbours. The inherited desktop-agent env is
        // scrubbed ([`provider::child_env`]).
        let mut command = provider::child_env::child_command(program);
        command.arg("app-server").args(extra_args);
        for (key, value) in env {
            command.env(key, value);
        }
        // A failed write of a line the pump sent on its own (tagged
        // [`UNSENT_ANSWER`] / [`UNSENT_CUT_OFF`]) is said on the session's
        // banner: the agent never got it and may wait (N-03). Every other
        // tag is a request waiting for its reply.
        let (notice_events, notice_fold) = (events.clone(), Arc::clone(&fold));
        let (rpc, stdout) = RpcChild::spawn_for(owner, &command, "provider-codex", stderr.clone(), Some("codex"),
            move |requests, key, error| {
                if let Some(text) = unsent_notice(key) {
                    eprintln!("[Codex] a line the agent never received ({key}): {error}");
                    let session = fold_or_fail(&notice_fold).session_id().map(str::to_owned);
                    if let Some(session_id) = session {
                        let _ = notice_events.send(ProviderEvent::Notice { session_id, text: text.to_owned() });
                    }
                    return;
                }
                requests.complete(&key.to_owned(), Err(format!("the session child is unreachable: {error}")));
            })?;
        let shared = Arc::new(Mutex::new(Shared::default()));
        let (pump_stdin, pump_shared, pump_requests) = (rpc.writer().clone(), shared.clone(), rpc.requests().clone());
        let (pump_fold, pump_events) = (Arc::clone(&fold), events.clone());
        let step = move |line: provider::runtime::Line| {
            if let Some(note) = line.note() {
                eprintln!("[Codex] {note}");
                return Flow::Continue;
            }
            let line = line.text;
            if line.trim().is_empty() {
                return Flow::Continue;
            }
            let Ok(frame) = decode_line(&line) else { return Flow::Continue };
            match frame {
                Frame::Response { id, result } => {
                    let key = id.to_string();
                    if let Some(start) = pump_shared.lock().expect("child state")
                        .start.as_mut().filter(|start| start.request == key)
                    {
                        if let Some(turn) = turn_id_from(&result) {
                            start.identify(&turn);
                        }
                    }
                    pump_requests.complete(&key, Ok(result));
                }
                Frame::ResponseError { id, message, .. } => {
                    pump_requests.complete(&id.to_string(), Err(message));
                }
                Frame::Request { id, method, params } => {
                    // An MCP tool call the mode answers by itself (Baaz's
                    // own tools by class, any tool refused in Read-only) is
                    // answered here, never carded. Judged by the least
                    // permitted of the running turn's mode and the chip's.
                    let chip = fold_or_fail(&pump_fold).permission_mode();
                    let wire = pump_shared.lock().map(|shared| shared.modes).unwrap_or_default();
                    let mode = mcp_gate_mode(chip, wire);
                    if let Some(answer) = mcp_tool_answer(&id, &method, &params, mode) {
                        let _ = pump_stdin.enqueue(answer.to_string(), Some(UNSENT_ANSWER.to_owned()));
                        return Flow::Continue;
                    }
                    // Approval requests card their pending approval on the
                    // transcript first, through the same decode-and-fold
                    // the fixture tests exercise — then the request itself
                    // is routed below (the answerable record and the tap),
                    // never answered here. An `mcp_tool_call` elicitation
                    // cards the same way; any other elicitation stays a
                    // question and cards nothing.
                    if ApprovalKind::from_method(&method).is_some()
                        || (method == "mcpServer/elicitation/request" && elicitation_is_tool_approval(&params))
                    {
                        let mut fold = fold_or_fail(&pump_fold);
                        crate::fold::step_line(&mut fold, &line, &mut |event| {
                            let _ = pump_events.send(event);
                        });
                    }
                    // Queued, never written here: the pump never waits on
                    // the child's stdin.
                    let write = |value: Value| {
                        let _ = pump_stdin.enqueue(value.to_string(), Some(UNSENT_ANSWER.to_owned()));
                    };
                    Self::serve_server_request(&write, &pump_shared, &pump_events, &id, &method, &params);
                }
                Frame::Notification(notification) => {
                    // Codex settled a request itself (a stopped subagent's
                    // ask, an interrupted turn's): nothing can answer it any
                    // more, so a late press is told so rather than written
                    // to a request Codex no longer holds (docs/90 2.11b; live:
                    // "could not find callback for Integer(3)").
                    if let Notification::ServerRequestResolved { request_id, .. } = &notification {
                        if let Ok(mut shared) = pump_shared.lock() {
                            shared.approvals.retain(|_, pending| pending.request_id != *request_id);
                        }
                    }
                    let mut fold = fold_or_fail(&pump_fold);
                    let mut events = Vec::new();
                    step_line(&mut fold, &line, &mut |event| events.push(event));
                    {
                        let mut shared = pump_shared.lock().expect("child state");
                        if let Some(start) = shared.start.as_mut() {
                            match &notification {
                                Notification::TurnStarted { thread_id, turn_id, .. } if thread_id == &start.thread => {
                                    start.identify(turn_id);
                                }
                                Notification::TurnCompleted { thread_id, turn_id, .. }
                                    if thread_id == &start.thread && start.turn.as_ref() == Some(turn_id) => {
                                    shared.start = None;
                                }
                                _ => {}
                            }
                        }
                    }
                    // Before the app hears the turn ended: whatever it sends
                    // next comes after these words.
                    if let Some((thread_id, words)) = fold.take_cut_off() {
                        let _ = pump_stdin.enqueue(cut_off_request(&thread_id, &words).to_string(), Some(UNSENT_CUT_OFF.to_owned()));
                    }
                    for event in events {
                        let _ = pump_events.send(event);
                    }
                }
            }
            Flow::Continue
        };
        let end_shared = shared.clone();
        let end = move |end: PumpEnd, state: &provider::runtime::ChildState| {
            // A step that panicked ends the session like a lost child, with
            // the poison it left cleared.
            let failed = match end {
                PumpEnd::Panicked(message) => {
                    fold.clear_poison();
                    end_shared.clear_poison();
                    Some(provider::guard::panic_reason("Codex", &message))
                }
                PumpEnd::Closed => None,
            };
            if state.retired() { return; }
            let reason = failed.unwrap_or_else(|| exit_sentence(CHILD_EXITED_REASON, CHILD_EXITED_REASON,
                &stderr.settled(deadlines::STDERR), 1, ""));
            settle_lost_child(&end_shared, &fold, &events, &reason);
            state.mark_lost();
            let _ = events.send(ProviderEvent::ConnectionLost { reason });
        };
        // Detached, never joined: the pump ends when stdout closes.
        rpc.pump("provider-codex-pump", stdout, step, EXITED_BEFORE_ANSWERING, |s| Err(s.to_owned()), end)?;
        Ok(Self { rpc, shared })
    }

    /// Whether this child's stdout ended on its own: it died, and the
    /// session revives on the next send.
    pub fn is_lost(&self) -> bool {
        self.rpc.is_lost()
    }

    /// The JSON-RPC refusal for a server request Baaz cannot serve: an
    /// answer, not silence (silence would stall the server, which has no
    /// timeout on these) and never a faked success.
    fn cannot_serve_error(id: &Value, method: &str) -> Value {
        json!({
            "id": id,
            "error": {"code": -32601, "message": format!("baaz cannot serve {method}")}
        })
    }

    /// Answer one server→client request. Approval requests (the three
    /// `*requestApproval` kinds plus an `mcp_tool_call` elicitation) are
    /// surfaced as [`ProviderEvent::ApprovalRequested`] and answered later
    /// by the per-kind answer fns; question requests
    /// (`item/tool/requestUserInput`, and any elicitation that is NOT an
    /// MCP tool-call approval) are surfaced as
    /// [`ProviderEvent::QuestionRaised`], recorded for
    /// [`Self::pending_questions`], and refused with the same "cannot serve"
    /// error — answering their shapes blind would be guessing, but hanging
    /// the turn forever is worse. Anything else Baaz cannot serve —
    /// notably `item/tool/call`, which needs a registered client tool nobody
    /// has probed — gets the same JSON-RPC error, never silence and never a
    /// faked success.
    fn serve_server_request(
        write: &impl Fn(Value),
        shared: &Arc<Mutex<Shared>>,
        events: &Sender<ProviderEvent>,
        id: &Value,
        method: &str,
        params: &Value,
    ) {
        let thread_id =
            params.get("threadId").and_then(Value::as_str).unwrap_or_default().to_owned();
        if method == "mcpServer/elicitation/request" && elicitation_is_tool_approval(params) {
            // The MCP tool-call gate: parked under its prefixed id (the
            // elicitation names no item id), answered later through
            // [`Self::answer_mcp_elicitation`] — never refused here, or
            // the call reads rejected before the person has seen it.
            let item_id = format!("{MCP_ELICITATION_ID_PREFIX}{id}");
            let headline = params
                .get("message")
                .and_then(Value::as_str)
                .filter(|message| !message.trim().is_empty())
                .unwrap_or(ApprovalKind::McpElicitation.headline())
                .to_owned();
            if let Ok(mut shared) = shared.lock() {
                shared.approvals.insert(item_id.clone(), PendingApproval {
                    request_id: id.clone(),
                    thread_id: thread_id.clone(),
                    item_id: item_id.clone(),
                    headline: headline.clone(),
                    kind: ApprovalKind::McpElicitation,
                });
            }
            let _ = events.send(ProviderEvent::ApprovalRequested {
                session_id: thread_id,
                approval_id: item_id,
                headline,
                options: ApprovalKind::McpElicitation.options(params),
            });
        } else if ApprovalKind::from_method(method) == Some(ApprovalKind::Unknown) {
            // An approval this client cannot read cannot be said yes to,
            // and parked it would hang the turn forever (the server has no
            // timeout): declined at once with an error, so the turn goes
            // on. The fold's card says what happened.
            write(json!({
                "id": id,
                "error": {"code": -32601, "message": format!("Baaz cannot answer {method}; declined")},
            }));
        } else if let Some(kind) = ApprovalKind::from_method(method) {
            // Keyed by the item it approves; a request naming no item is
            // keyed by its own JSON-RPC id, so two such requests never
            // overwrite each other.
            let item_id = params
                .get("itemId")
                .and_then(Value::as_str)
                .filter(|item| !item.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| format!("rpc-{id}"));
            let headline = kind.headline().to_owned();
            if let Ok(mut shared) = shared.lock() {
                shared.approvals.insert(item_id.clone(), PendingApproval {
                    request_id: id.clone(),
                    thread_id: thread_id.clone(),
                    item_id: item_id.clone(),
                    headline: headline.clone(),
                    kind,
                });
            }
            let _ = events.send(ProviderEvent::ApprovalRequested {
                session_id: thread_id,
                approval_id: item_id,
                headline,
                options: kind.options(params),
            });
        } else if method.contains("requestUserInput") || method.contains("elicitation/request") {
            let id_string = id.to_string();
            let question_id = params
                .get("itemId")
                .or_else(|| params.get("callId"))
                .and_then(Value::as_str)
                .unwrap_or(&id_string)
                .to_owned();
            let headline = params
                .get("question")
                .or_else(|| params.get("prompt"))
                .or_else(|| params.get("message"))
                .and_then(Value::as_str)
                .unwrap_or(method)
                .to_owned();
            if let Ok(mut shared) = shared.lock() {
                shared.questions.insert(question_id.clone(), PendingQuestion {
                    question_id: question_id.clone(),
                    thread_id: thread_id.clone(),
                    headline: headline.clone(),
                });
            }
            let _ = events.send(ProviderEvent::QuestionRaised {
                session_id: thread_id,
                question_id,
                headline,
            });
            // Refused, not hung: the server has no timeout on these, so a
            // turn with no answer here blocks permanently.
            write(Self::cannot_serve_error(id, method));
        } else {
            write(Self::cannot_serve_error(id, method));
        }
    }

    /// Mint a fresh request id (starting at 1, as in the fixtures).
    pub fn next_request_id(&self) -> u64 {
        self.rpc.next_id()
    }

    /// Call one client→server method and wait for its `result`. The id is
    /// minted here; the pump completes the matching response.
    pub fn send_request(&self, method: &str, params: Value) -> Result<Value, RequestError> {
        let id = self.next_request_id();
        self.deliver(
            id.to_string(),
            method,
            json!({"id": id, "method": method, "params": params}),
        )
    }

    /// [`Self::send_request`] with a caller-chosen wait: the status probe's
    /// short-lived app-server cannot afford the session lane's two minutes.
    /// Expiry reports `{method} timed out`, exactly like [`Self::deliver`].
    pub fn send_request_with_timeout(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, RequestError> {
        let id = self.next_request_id();
        self.exchange(
            id.to_string(),
            method,
            json!({"id": id, "method": method, "params": params}),
            timeout,
        )
    }

    /// Send a prebuilt request frame (see the `*_request` builders above) and
    /// wait for its `result`. The frame's own `id` is the correlation key, so
    /// handshake frames built offline and ad-hoc [`Self::send_request`] calls
    /// share one id space via [`Self::next_request_id`].
    pub fn send_frame(&self, request: Value) -> Result<Value, RequestError> {
        let method =
            request.get("method").and_then(Value::as_str).unwrap_or("?").to_owned();
        let Some(id) = request.get("id") else {
            return Err(RequestError { reason: "a request frame needs an id".into() });
        };
        let key = id.to_string();
        if method != "turn/start" { return self.deliver(key, &method, request); }
        let thread = request["params"]["threadId"].as_str().unwrap_or_default().to_owned();
        self.shared.lock().expect("child state").start = Some(StartingTurn {
            request: key.clone(), thread, turn: None, waiting: Vec::new(),
        });
        let answer = self.deliver(key.clone(), &method, request);
        if answer.as_ref().ok().and_then(turn_id_from).is_none() {
            let mut shared = self.shared.lock().expect("child state");
            if shared.start.as_ref().is_some_and(|start| start.request == key && start.turn.is_none()) {
                shared.start = None;
            }
        }
        answer
    }

    /// The turn being submitted on this child, including a start still in flight.
    pub(crate) fn starting_turn(&self, thread: &str) -> Result<Option<String>, RequestError> {
        let waiting = {
            let mut shared = self.shared.lock().expect("child state");
            let Some(start) = shared.start.as_mut().filter(|start| start.thread == thread) else { return Ok(None) };
            if let Some(turn) = &start.turn { return Ok(Some(turn.clone())); }
            let (tx, rx) = crossbeam_channel::bounded(1);
            start.waiting.push(tx);
            rx
        };
        match waiting.recv_timeout(deadlines::INTERRUPT_WRITE) {
            Ok(turn) => Ok(Some(turn)),
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => {
                // Codex cannot interrupt without a turn id. End this child so
                // a blocked or unanswered start cannot run after Stop returns.
                self.rpc.process().terminate_then_reap_later(provider::runtime::TERM_GRACE);
                Err(RequestError { reason: "Codex did not name the turn in time to interrupt it".into() })
            }
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => {
                Err(RequestError { reason: "the submitted turn did not start".into() })
            }
        }
    }

    fn deliver(&self, key: String, method: &str, wire: Value) -> Result<Value, RequestError> {
        self.exchange(key, method, wire, deadlines::APP_SERVER)
    }

    fn exchange(
        &self,
        key: String,
        method: &str,
        wire: Value,
        timeout: Duration,
    ) -> Result<Value, RequestError> {
        let sets_mode = frame_mode(&wire);
        let thread_frame = matches!(method, "thread/start" | "thread/resume");
        let unreachable = |reason: String| RequestError { reason: format!("the session child is unreachable: {reason}") };
        // Before the write: a request the turn raises can arrive before
        // this answer does.
        if sets_mode.is_some() {
            match self.shared.lock() {
                Ok(mut shared) => shared.modes.attempted = sets_mode,
                Err(_) => {
                    return Err(RequestError { reason: "the session state lock is poisoned".into() });
                }
            }
        }
        let waiter = if method == "turn/interrupt" {
            self.rpc.interrupt_request(key, wire.to_string(), timeout)
        } else {
            self.rpc.request(key, wire.to_string(), timeout)
        }.map_err(unreachable)?;
        let deadline = waiter.deadline();
        match self.rpc.requests().wait(waiter) {
            Ok(Ok(result)) => {
                let took = if thread_frame { reported_mode(&result).or(sets_mode) } else { sets_mode };
                if let (Some(took), Ok(mut shared)) = (took, self.shared.lock()) {
                    shared.modes.in_force = Some(took);
                }
                Ok(result)
            }
            // Expiring a partial frame ends the child. The pump may report
            // that exit before the waiter observes the same deadline.
            Ok(Err(message)) if std::time::Instant::now() < deadline => {
                Err(RequestError { reason: format!("{method} errored: {message}") })
            }
            Ok(Err(_)) | Err(_) => Err(RequestError { reason: format!("{method} timed out") }),
        }
    }

    /// Call one client→server method without waiting: the request is
    /// written and its answer arrives on the returned channel whenever the
    /// server sends it (or fails when the child's stdout ends). For calls
    /// nothing should block on — the account read after an open. A caller
    /// that drops the receiver loses the answer; the pump still removes the
    /// waiter when it arrives.
    pub fn request_detached(&self, method: &str, params: Value) -> Result<Receiver<Answer>, RequestError> {
        let id = self.next_request_id();
        let key = id.to_string();
        let unreachable = |reason: String| RequestError { reason: format!("the session child is unreachable: {reason}") };
        let frame = json!({"id": id, "method": method, "params": params});
        let waiter = self.rpc.request(key, frame.to_string(), deadlines::APP_SERVER).map_err(unreachable)?;
        Ok(waiter.into_receiver())
    }

    /// Send one client→server notification (no id, no answer). Queued:
    /// never waits on the child reading its stdin.
    pub fn send_notification(&self, method: &str, params: Value) -> std::io::Result<()> {
        self.rpc.notify(json!({"method": method, "params": params}).to_string())
    }

    /// Answer a pending command-execution approval. True when the approval
    /// was known (and is now answered and forgotten); false when the id is
    /// unknown — never an error, a stale decision is refused, not
    /// misdelivered. Taking only [`CommandApprovalDecision`] is what makes
    /// an amendment-to-file-change pairing a compile error.
    pub fn answer_command_approval(
        &self,
        item_id: &str,
        decision: &CommandApprovalDecision,
    ) -> std::io::Result<bool> {
        self.answer_result(item_id, &command_decision_result(decision))
    }

    /// Answer a pending file-change approval. The decision type admits
    /// exactly the four schema tokens: there is no amendment variant to
    /// send here, by construction.
    pub fn answer_file_change_approval(
        &self,
        item_id: &str,
        decision: FileChangeApprovalDecision,
    ) -> std::io::Result<bool> {
        self.answer_result(item_id, &file_change_decision_result(decision))
    }

    /// Answer a pending permissions approval with its real
    /// `{permissions, scope, strictAutoReview}` shape — no `decision`
    /// field.
    pub fn answer_permissions_approval(
        &self,
        item_id: &str,
        answer: &PermissionsApprovalAnswer,
    ) -> std::io::Result<bool> {
        self.answer_result(item_id, &permissions_answer_result(answer))
    }

    /// Answer a pending MCP tool-call elicitation with its
    /// `{action, content?}` shape. True when the elicitation was known
    /// (and is now answered and forgotten); false when the id is
    /// unknown — never an error, a stale decision is refused, not
    /// misdelivered.
    pub fn answer_mcp_elicitation(
        &self,
        item_id: &str,
        action: McpElicitationAction,
    ) -> std::io::Result<bool> {
        self.answer_result(item_id, &elicitation_action_result(action))
    }

    fn answer_result(&self, item_id: &str, result: &Value) -> std::io::Result<bool> {
        let pending = self
            .shared
            .lock()
            .map_err(|_| std::io::Error::other("the session state lock is poisoned"))?
            .approvals
            .remove(item_id);
        let Some(pending) = pending else { return Ok(false) };
        // Waited, not queued: a queued answer whose write fails is lost in
        // the writer thread and the person is told it went (N-03). On a
        // failure the request is kept, so the card can be answered again.
        if let Err(error) = self.rpc.notify_written(&json!({"id": pending.request_id, "result": result}).to_string()) {
            if let Ok(mut shared) = self.shared.lock() {
                shared.approvals.insert(item_id.to_owned(), pending);
            }
            return Err(error);
        }
        Ok(true)
    }

    /// Answer a pending approval request with a kind-tagged answer. True
    /// when the approval was known and the answer's kind matches the lane
    /// the request arrived on; false when the id is unknown. A kind
    /// mismatch (a command answer for a file-change request) is an error,
    /// never a misdelivery: the per-kind fns above make that pairing a
    /// compile error, and this router refuses it at runtime too.
    pub fn answer_approval(
        &self,
        item_id: &str,
        answer: &ApprovalAnswer,
    ) -> std::io::Result<bool> {
        let expected = match answer {
            ApprovalAnswer::Command(_) => ApprovalKind::Command,
            ApprovalAnswer::FileChange(_) => ApprovalKind::FileChange,
            ApprovalAnswer::Permissions(_) => ApprovalKind::Permissions,
            ApprovalAnswer::McpElicitation(_) => ApprovalKind::McpElicitation,
        };
        let kind = self.approval_kind(item_id);
        match kind {
            Some(found) if found == expected => {
                self.answer_result(item_id, &approval_answer_result(answer))
            }
            Some(_) => Err(std::io::Error::other(format!(
                "approval {item_id:?} arrived as {kind:?} and cannot take a {expected:?} answer"
            ))),
            None => Ok(false),
        }
    }

    /// Which lane a pending approval arrived on, if it is still pending.
    pub fn approval_kind(&self, item_id: &str) -> Option<ApprovalKind> {
        self.shared
            .lock()
            .ok()
            .and_then(|shared| shared.approvals.get(item_id).map(|pending| pending.kind))
    }

    /// The questions already refused with "cannot serve", so the UI can at
    /// least see what the server asked. Unordered, like [`Self::pending_approvals`].
    pub fn pending_questions(&self) -> Vec<PendingQuestionView> {
        self.shared
            .lock()
            .map(|shared| {
                shared
                    .questions
                    .values()
                    .map(|pending| PendingQuestionView {
                        question_id: pending.question_id.clone(),
                        thread_id: pending.thread_id.clone(),
                        headline: pending.headline.clone(),
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The approvals still waiting for a decision, oldest first is the
    /// caller's to sort — insertion order is not tracked, so this is
    /// unordered.
    pub fn pending_approvals(&self) -> Vec<PendingApprovalView> {
        self.shared
            .lock()
            .map(|shared| {
                shared
                    .approvals
                    .values()
                    .map(|pending| PendingApprovalView {
                        item_id: pending.item_id.clone(),
                        thread_id: pending.thread_id.clone(),
                        headline: pending.headline.clone(),
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The child's pid (its process group too).
    pub fn pid(&self) -> u32 {
        self.rpc.process().pid()
    }

    /// Hang up: the whole process group, SIGTERM then SIGKILL after
    /// [`provider::runtime::TERM_GRACE`]. Idempotent; also runs on drop.
    pub fn shutdown(&self) {
        self.rpc.shutdown();
    }
}

impl Drop for RunningChild {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests;
