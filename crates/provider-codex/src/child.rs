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
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use aui_protocol::PermissionMode;
use crossbeam_channel::{Receiver, Sender};
use provider::runtime::pump::{spawn_pump, Flow, PumpEnd};
use provider::runtime::{ChildProcess, RequestMap, Spawned, StdinWriter, TERM_GRACE};
use provider::ProviderEvent;
use serde_json::{json, Value};

use crate::fold::{step_line, CodexFold};
use crate::frame::{decode_line, Frame, Notification};

/// How long [`RunningChild::send_request`] waits for the server's answer
/// before giving up. The wire is local stdio, so two minutes is generous, not
/// tight: expiry means the child is wedged, and hanging the caller forever
/// would be worse.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(120);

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
    /// tool and params beside the form. Captured live 2026-09-27 in
    /// `fixtures/codex/mcp-terminal.jsonl`; answered with
    /// [`elicitation_action_result`], never refused blind.
    McpElicitation,
    /// A future `*requestApproval` method this adapter does not know yet.
    /// Surfaced, never answered blind.
    Unknown,
}

impl ApprovalKind {
    /// The answers this lane's card offers, in the one vocabulary, with
    /// the choice ids the adapter answers (docs/82 5.5): the card and the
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
/// every mode (probed, `docs/90-evidence/2.2/probe.md`). Under `never`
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
    /// approval card asks with ("Run this command?", docs/82 5.5)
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

/// Requests in flight by request id (`id.to_string()`), each with its own
/// deadline; closed when the child's stdout ends.
type Requests = RequestMap<String, Answer>;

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
/// `note` is Baaz's appended note (`provider::note`, docs/85 10.5), sent as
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
/// live in `docs/90-evidence/2.11/`): the thread's approval policy and
/// sandbox for its next turns, set now rather than on the next
/// `turn/start`. Sent before `thread/goal/set`, because an active goal
/// makes Codex start a turn by itself under the thread's held settings,
/// with no `turn/start` to carry a pending pick (F-109).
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
/// Captured live 2026-09-26 in `fixtures/codex/resume.jsonl`. `mode`
/// rejoins under that approval policy and sandbox, as on `thread/start`.
///
/// `note`: the bytes the thread was opened with (docs/85 10.5), so the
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
/// value as data URLs (F-200; schema `UserInput`, codex-cli 0.172.0). A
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
/// (probed live 24 and 25 Nov 2026, docs/85-evidence/10.4).
pub fn thread_compact_request(id: u64, thread_id: &str) -> Value {
    json!({
        "id": id,
        "method": "thread/compact/start",
        "params": {"threadId": thread_id}
    })
}

/// `thread/fork` (docs/85 16.3, probed live 25 Nov 2026, codex 0.144.6):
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

/// docs/90 10.5 (F-061): `thread/fork` sent by the branch's OWN app-server
/// as its first act, with the mode and Baaz's note a resume would carry. Its
/// answer has `thread/resume`'s shape (`thread` with `id`, `sessionId`,
/// `turns`, `cwd`; `model`, `approvalPolicy`, `sandbox`), so it lands the
/// same way. Probed live 2 Dec 2026 (docs/90-evidence/10.5): a fresh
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

/// `thread/goal/set` (docs/85 15.1, probed live): the thread's goal,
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

/// The `thread/inject_items` call giving a stopped reply back to the thread
/// as the assistant message it was (docs/90 F-257; probed live,
/// `docs/90-evidence/p6/probes/codex_inject_partial.py`: with it "continue
/// from where you stopped" goes on at the next word, without it Codex starts
/// over; `thread/resume` lists no item for it). Nobody waits for the answer.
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
    /// (probed live 2026-09-28: `includeHidden: true` returns `gpt-reserve`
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
/// cursor ends the walk (probed live 2026-09-28: six rows, `nextCursor`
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

/// Queue `value` as one line on the child's stdin, tagged with `tag` (a
/// request id) so a failed write fails that request at once. Never blocks:
/// the writer thread owns the pipe, so a child that stops reading stalls
/// neither the pump nor a dispatch (docs/81 B PM-8).
fn write_value(stdin: &StdinWriter, value: &Value, tag: Option<String>) -> std::io::Result<()> {
    let line = serde_json::to_string(value).map_err(|error| std::io::Error::other(error.to_string()))?;
    stdin.enqueue(line, tag)
}

/// A running session child: request/response calls in, a pump thread for
/// everything the server sends unprompted. The child leads its own process
/// group ([`ChildProcess`]).
pub struct RunningChild {
    child: ChildProcess,
    stdin: StdinWriter,
    next_id: Mutex<u64>,
    shared: Arc<Mutex<Shared>>,
    requests: Arc<Requests>,
    /// Set by [`Self::shutdown`] before the child is stopped: the pump's
    /// end of stream that follows is a hang-up, not a loss — it settles
    /// nothing and reports nothing.
    retired: Arc<std::sync::atomic::AtomicBool>,
    /// Set by the pump when stdout ended on its own (the child died): the
    /// adapter revives the session on the next send.
    lost: Arc<std::sync::atomic::AtomicBool>,
}

/// What the pump says when the child died under the session, with the
/// child's last stderr line when it left one.
pub const CHILD_EXITED_REASON: &str = "the agent process exited";

/// The pump's lock on the fold. Another thread that panicked holding it
/// left it poisoned: this panics in turn, which the pump's guard catches —
/// the session then ends as Baaz's own internal error with the poison
/// cleared, never as the agent exiting, and never by quietly skipping the
/// line.
fn fold_or_fail(fold: &Mutex<CodexFold>) -> std::sync::MutexGuard<'_, CodexFold> {
    fold.lock().unwrap_or_else(|_| panic!("the Codex fold was poisoned by an earlier panic"))
}

/// How long the pump waits, after stdout closes, for stderr to close too
/// before it names the exit with whatever tail it has.
const STDERR_SETTLE: Duration = Duration::from_millis(400);

impl RunningChild {
    /// Spawn `codex app-server` and pump its stdout: responses complete
    /// pending [`Self::send_request`] calls, server approval/question
    /// requests become [`ProviderEvent`]s, unservable server requests get an
    /// honest JSON-RPC error, and notifications run the shared fold path.
    /// The fold is shared with the adapter (for `ReadAccount`) and locked
    /// one line at a time, never for the whole stream.
    /// Blocking: run it on the background executor.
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
        Self::spawn_session(program, extra_args, env, fold, events, provider::StderrTail::new())
    }

    /// [`Self::spawn_with_env`] draining the child's stderr into `stderr`,
    /// the adapter's one ring: a child that dies on its first breath still
    /// leaves its words for the failure view (docs/71 §3).
    pub fn spawn_session(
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
        let mut command = Command::new(program);
        command
            .arg("app-server")
            .args(extra_args)
            .env("PATH", provider::env_path::child_path_for(std::path::Path::new(program)));
        provider::child_env::scrub_command(&mut command);
        for (key, value) in env {
            command.env(key, value);
        }
        // A new session and process group, in the pid ledger while it runs.
        let Spawned { process: child, stdin, stdout, stderr: stderr_pipe } = ChildProcess::spawn(&command)?;
        stderr.drain(stderr_pipe, "provider-codex-stderr", Some("codex"))?;
        let retired = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let lost = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let shared = Arc::new(Mutex::new(Shared::default()));
        let requests = Arc::new(Requests::new());
        // A request whose line never reached the child fails now, not at
        // its deadline.
        let failed_requests = Arc::clone(&requests);
        let stdin = StdinWriter::spawn(stdin, "provider-codex-stdin", move |id, reason| {
            failed_requests.complete(&id.to_owned(), Err(format!("the session child is unreachable: {reason}")));
        })?;
        let (pump_stdin, pump_shared, pump_requests) = (stdin.clone(), Arc::clone(&shared), Arc::clone(&requests));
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
                    pump_requests.complete(&id.to_string(), Ok(result));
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
                        let _ = write_value(&pump_stdin, &answer, None);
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
                        let _ = write_value(&pump_stdin, &value, None);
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
                    // Before the app hears the turn ended: whatever it sends
                    // next comes after these words.
                    if let Some((thread_id, words)) = fold.take_cut_off() {
                        let _ = write_value(&pump_stdin, &cut_off_request(&thread_id, &words), None);
                    }
                    for event in events {
                        let _ = pump_events.send(event);
                    }
                }
            }
            Flow::Continue
        };
        let (end_shared, end_requests, end_retired, end_lost) =
            (Arc::clone(&shared), Arc::clone(&requests), Arc::clone(&retired), Arc::clone(&lost));
        let end = move |end: PumpEnd| {
            // A step that panicked ends the session like a lost child, with
            // the poison it left cleared (docs/81 B PM-3).
            let failed = match end {
                PumpEnd::Panicked(message) => {
                    fold.clear_poison();
                    end_shared.clear_poison();
                    Some(provider::guard::panic_reason("Codex", &message))
                }
                PumpEnd::Closed => None,
            };
            // The child's stdout ended: every in-flight caller is woken
            // with an error naming the exit, and a request made after this
            // fails at once — then the loss is reported.
            end_requests.close(EXITED_BEFORE_ANSWERING, |reason| Err(reason.to_owned()));
            // A hang-up (shutdown, a revive replacing this child) is not a
            // loss: nothing to settle, nothing to report.
            if end_retired.load(std::sync::atomic::Ordering::SeqCst) {
                return;
            }
            let reason = failed.unwrap_or_else(|| {
                let said = stderr.settled(STDERR_SETTLE);
                match said.last() {
                    Some(line) => format!("{CHILD_EXITED_REASON}: {}", line.trim()),
                    None => CHILD_EXITED_REASON.to_owned(),
                }
            });
            settle_lost_child(&end_shared, &fold, &events, &reason);
            end_lost.store(true, std::sync::atomic::Ordering::SeqCst);
            let _ = events.send(ProviderEvent::ConnectionLost { reason });
        };
        // Detached, never joined: the pump ends when stdout closes.
        spawn_pump("provider-codex-pump", stdout, step, end)?;
        Ok(Self { child, stdin, next_id: Mutex::new(1), shared, requests, retired, lost })
    }

    /// Whether this child's stdout ended on its own: it died, and the
    /// session revives on the next send.
    pub fn is_lost(&self) -> bool {
        self.lost.load(std::sync::atomic::Ordering::SeqCst)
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
            // on (docs/81 B PM-4). The fold's card says what happened.
            write(json!({
                "id": id,
                "error": {"code": -32601, "message": format!("Baaz cannot answer {method}; declined")},
            }));
        } else if let Some(kind) = ApprovalKind::from_method(method) {
            // Keyed by the item it approves; a request naming no item is
            // keyed by its own JSON-RPC id, so two such requests never
            // overwrite each other (docs/81 B PM-4).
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
        let mut next = self.next_id.lock().expect("request counter mutex");
        let id = *next;
        *next += 1;
        id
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
        self.deliver_with_timeout(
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
        self.deliver(id.to_string(), &method, request)
    }

    fn deliver(&self, key: String, method: &str, wire: Value) -> Result<Value, RequestError> {
        let timeout = if method == "turn/interrupt" { provider::runtime::deadlines::INTERRUPT_REPLY } else { REQUEST_TIMEOUT };
        self.deliver_with_timeout(key, method, wire, timeout)
    }

    fn deliver_with_timeout(
        &self,
        key: String,
        method: &str,
        wire: Value,
        timeout: Duration,
    ) -> Result<Value, RequestError> {
        let sets_mode = frame_mode(&wire);
        let thread_frame = matches!(method, "thread/start" | "thread/resume");
        let unreachable = |reason: String| RequestError { reason: format!("the session child is unreachable: {reason}") };
        // A closed map (the child already exited) refuses at once.
        let waiter = self.requests.insert(key.clone(), timeout).map_err(unreachable)?;
        // Before the write: a request the turn raises can arrive before
        // this answer does.
        if sets_mode.is_some() {
            match self.shared.lock() {
                Ok(mut shared) => shared.modes.attempted = sets_mode,
                Err(_) => {
                    self.requests.forget(&key);
                    return Err(RequestError { reason: "the session state lock is poisoned".into() });
                }
            }
        }
        if let Err(error) = write_value(&self.stdin, &wire, Some(key.clone())) {
            self.requests.forget(&key);
            return Err(unreachable(error.to_string()));
        }
        match self.requests.wait(waiter) {
            Ok(Ok(result)) => {
                let took = if thread_frame { reported_mode(&result).or(sets_mode) } else { sets_mode };
                if let (Some(took), Ok(mut shared)) = (took, self.shared.lock()) {
                    shared.modes.in_force = Some(took);
                }
                Ok(result)
            }
            Ok(Err(message)) => Err(RequestError { reason: format!("{method} errored: {message}") }),
            Err(_) => Err(RequestError { reason: format!("{method} timed out") }),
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
        // The caller keeps its own deadline; the map's only forgets a
        // waiter nobody collected.
        let waiter = self.requests.insert(key.clone(), REQUEST_TIMEOUT).map_err(unreachable)?;
        if let Err(error) = write_value(&self.stdin, &json!({"id": id, "method": method, "params": params}), Some(key.clone())) {
            self.requests.forget(&key);
            return Err(unreachable(error.to_string()));
        }
        Ok(waiter.into_receiver())
    }

    /// Send one client→server notification (no id, no answer). Queued:
    /// never waits on the child reading its stdin.
    pub fn send_notification(&self, method: &str, params: Value) -> std::io::Result<()> {
        write_value(&self.stdin, &json!({"method": method, "params": params}), None)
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
        write_value(&self.stdin, &json!({"id": pending.request_id, "result": result}), None)?;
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
        self.child.pid()
    }

    /// Hang up: the whole process group, SIGTERM then SIGKILL after
    /// [`TERM_GRACE`]. Idempotent; also runs on drop.
    pub fn shutdown(&self) {
        // Deliberate: the pump's end of stream that follows is expected.
        self.retired.store(true, std::sync::atomic::Ordering::SeqCst);
        // SIGTERM first: a SIGKILLed app-server keeps its thread's writer
        // lease, and the next resume of that thread waits ~5 s and fails.
        self.child.terminate(TERM_GRACE);
    }
}

impl Drop for RunningChild {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_resume_answer_names_the_thread_cwd() {
        let fixture = include_str!("../../../fixtures/codex/resume.jsonl");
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

    /// docs/81 B PM-4: an approval on a `*requestApproval` method this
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

    /// A Baaz tool-call elicitation as codex-cli 0.172.0 sends it (probed,
    /// `docs/90-evidence/2.2/`): `serverName`, `_meta.tool_name`, the gate
    /// message.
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

    /// docs/90 2.5 (F-068): a browser form in Auto costs no Codex card —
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
            let mut child = RunningChild::spawn_with_env(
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
        // without `includeHidden` misses hidden rows (probed live
        // 2026-09-28: `gpt-reserve` answers only with it), and a call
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
        let (mut child, events, dir) = stand_in_with_fold("poke", Arc::clone(&fold));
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

    /// THE KILLED CHILD (docs/82 5.1). A request is in flight when the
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
        let mut child = child.lock().expect("child").take().expect("child");
        assert!(child.is_lost());
        let started = std::time::Instant::now();
        assert!(child.send_request("model/list", json!({})).is_err());
        assert!(child.pending_approvals().is_empty());
        child.shutdown();
        assert!(started.elapsed() < Duration::from_secs(2), "{:?}", started.elapsed());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// THE FULL PIPE (docs/82 5.1). A child that never reads its stdin and
    /// a request too big for the pipe: the request gives up at its own
    /// deadline, the shared state stays free for the pump and the UI, a
    /// notification queues at once, and the hang-up returns promptly.
    #[test]
    fn a_child_that_never_reads_stdin_stalls_no_dispatch() {
        let (mut child, _events, dir) = stand_in("deaf");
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

    /// docs/85 16.3: the fork names the turn it cuts at, or none.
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
}
