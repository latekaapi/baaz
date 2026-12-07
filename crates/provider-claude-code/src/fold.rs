//! Decoded frames into render-ready deltas: the `assistant` lane renders, the
//! `stream_event` lane only streams the answer's text.
//!
//! RENDERING LANE: **`assistant` frames** — complete blocks, the only source of
//! cards and the only source of a block's final content. `stream_event` frames
//! (the lane runs with `--include-partial-messages`) add one thing: the answer's
//! **text** as it is written. A `message_start` opens the turn, a `text` block's
//! deltas grow one `streaming: true` [`Block::Text`], and the message's complete
//! `assistant` text block *replaces that same block* in place (22 Nov 2026: before
//! this a long single answer showed nothing, and no Stop, for minutes). A turn
//! that ends first settles the block as written.
//!
//! Why the `assistant` lane is still the one that decides content:
//!
//! * `basic.jsonl` — a turn run *without* `--include-partial-messages` —
//!   contains zero `stream_event` frames, and so does every stored history. A
//!   deltas-only renderer prints nothing for them; the `assistant` lane is the
//!   only lane present in all fixtures.
//! * `assistant` frames carry completed blocks (whole text, whole tool
//!   input), so cards need no cross-frame assembly: no partial JSON stitching.
//! * The trap is folding both lanes and double-rendering every message. The
//!   streamed block is therefore *replaced*, never accompanied: the agreement
//!   test proves the finished transcript is identical with and without the
//!   `stream_event` lines.
//!
//! What the fold emits, per frame (every block through the shared
//! [`TranscriptBuilder`], which owns positions: a card is addressed by its
//! tool-use, request or question id, never by an index this fold keeps):
//!
//! * `assistant`: blocks join the turn's ONE assistant turn — opened on the
//!   turn's first message (turn id IS that message's id, so the live fold
//!   and the history replay agree on the key) and closed by the `result`
//!   frame — then one [`Delta::BlockAdded`] per content block: `text` →
//!   [`Block::Text`] (complete, `streaming: false`), `thinking` →
//!   [`Block::Thinking`], `tool_use` → [`Block::ToolCall`] (`Bash` is shell,
//!   `mcp__<server>__<tool>` is MCP, anything else is [`Block::Generic`]).
//!   A turn's several messages share the turn (W8: folding one per message
//!   rendered one meta row, one token count and one ledger row per message
//!   instead of per turn).
//! * `user` (tool results): one [`Delta::BlockUpdated`] per answered tool
//!   call, completing its card (`Success`/`Error` plus output).
//! * `user` (prompt echo): the person's bubble, then the previous turn's
//!   close when one is still open (stored history carries no `result`
//!   frame, so the echo is the only boundary between two replayed turns).
//! * `result`: one [`Delta::TurnFinished`] for the turn, with usage and
//!   cost in the footer meta, preceded by one generic card per
//!   `permission_denials` entry (useful for the transcript; never a
//!   substitute for answering the request).
//! * `control_request/can_use_tool`: the request is queued as pending (see
//!   [`ClaudeFold::pending_approvals`]) and rendered as a pending approval
//!   card; the tap on the shoulder rides
//!   [`ProviderEvent::ApprovalRequested`] (see [`step_line`]). Nothing here
//!   answers it — answering is an explicit `DecideApproval`, because the
//!   child waits silently (no timeout was observed) and an auto-answer
//!   would bypass the person. Every request parked at once gets its own
//!   card, in arrival order; every other call still drawn running waits
//!   (Pending) behind the parked ask until a result comes back with
//!   nothing left waiting.
//! * unknown control subtypes: queued as answerable pending requests and
//!   rendered as generic cards — surfaced, never dropped, never
//!   auto-answered, and never left hanging: `DecideApproval` answers one
//!   with an explicit `"deny"` refusal (or a deliberate `"allow"`).
//! * `control_response` (child→host): host-initiated, so no deltas.
//! * everything else: no deltas (`init` records identity; `rate_limit`
//!   updates the account snapshot).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::BufRead;
use std::time::Instant;

use aui_protocol::{
    ApprovalBodyKind, ApprovalState, Attachment, AttachmentKind, Block,
    Delta, Diff, Hunk, MarkerKind, PermissionMode, PlanState, Provider, ThinkingState, TodoItem, TodoState, ToolBody, ToolKind,
    ToolStatus, Turn, TurnMeta, UploadState,
};
use provider::{ProviderError, ProviderEvent};
use transcript_core::approval;
use transcript_core::builder::tool_key;
use transcript_core::tool::{split_lines, terminal_call, terminal_event, terminal_target, TerminalAnswer};
use transcript_core::todo::todo_state;
use transcript_core::{diff, is_terminal_tool, wall_ms_since, ToolEvent, TranscriptBuilder, Verbs};

use crate::account::AccountSnapshot;
use crate::frame::{approval_headline, ApprovalRequest, ContentBlock, Frame, StreamPiece, ToolResult};
pub use transcript_core::{TERMINAL_RAN_VERB, TERMINAL_RUNNING_VERB};

/// What a tool call was, so its result can complete its card (which the
/// builder finds by the call's id).
#[derive(Clone, Debug)]
struct ToolSite {
    kind: ToolKind,
    verbs: Verbs,
    target: String,
    name: String,
    params: Vec<(String, String)>,
    /// Wall-clock moment the `tool_use` arrived: the result's
    /// `duration_ms` on the live path. Recorded always, read only when
    /// live — a replay folds as fast as it reads, so its own wall gap
    /// would be fiction, and history keeps its filed `None`.
    started: Instant,
}

/// Where a nested (sub-agent) tool call lives inside its `Agent` card's
/// buffer, and what it was, so the nested result can complete it there.
#[derive(Clone, Debug)]
struct NestedSite {
    /// Index in the agent card's buffered blocks: the card's own body,
    /// never a transcript position.
    index: usize,
    kind: ToolKind,
    verbs: Verbs,
    target: String,
    name: String,
    params: Vec<(String, String)>,
}

/// The tool names that manage the agent's task list rather than doing
/// work: TaskCreate/TaskUpdate (live on this wire) and the legacy
/// TodoWrite (same list shape, older spelling).
fn is_todo_tool(name: &str) -> bool {
    matches!(name, "TaskCreate" | "TaskUpdate" | "TodoWrite")
}

/// Whether `name` is a baaz terminal tool call on this lane, and its tool
/// short of the `mcp__baaz__` prefix when it is.
fn terminal_tool_name(name: &str) -> Option<String> {
    let (server, tool) = mcp_split(name)?;
    (server == "baaz" && is_terminal_tool(&tool)).then_some(tool)
}

/// The task number out of a creation/update confirmation
/// (`Task #1 created successfully: …`, `Updated task #1 status`): what
/// the result names when its detail is absent.
fn task_number_from(text: &str) -> Option<&str> {
    let hash = text.find('#')?;
    let rest = &text[hash + 1..];
    let end = rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len());
    if end == 0 { None } else { Some(&rest[..end]) }
}

/// Fold one todo-call's input into the card's list: TaskCreate appends a
/// pending row, TaskUpdate moves a row's state, legacy TodoWrite replaces
/// the whole list. Unknown shapes leave the list alone — a call the fold
/// does not understand must not rewrite the transcript.
fn apply_todo_input(items: &mut Vec<TodoEntry>, tool_id: &str, name: &str, input: &serde_json::Value) {
    let str_field = |key: &str| input.get(key).and_then(serde_json::Value::as_str).unwrap_or("");
    match name {
        "TaskCreate" => {
            let label = str_field("subject");
            let label = if label.is_empty() { str_field("description") } else { label };
            if !items.iter().any(|entry| entry.key == tool_id) {
                items.push(TodoEntry { key: tool_id.to_owned(), label: label.to_owned(), state: TodoState::Pending });
            }
        }
        "TaskUpdate" => {
            let id = str_field("taskId");
            if let Some(entry) = items.iter_mut().find(|entry| entry.key == id) {
                entry.state = todo_state(str_field("status"));
            }
        }
        _ => {
            // Legacy TodoWrite: the whole list, in order.
            if let Some(todos) = input.get("todos").and_then(serde_json::Value::as_array) {
                items.clear();
                for (index, todo) in todos.iter().enumerate() {
                    let field = |key: &str| todo.get(key).and_then(serde_json::Value::as_str);
                    items.push(TodoEntry {
                        key: format!("legacy-{index}"),
                        label: field("content").unwrap_or("").to_owned(),
                        state: field("status").map(todo_state).unwrap_or(TodoState::Pending),
                    });
                }
            }
        }
    }
}

/// The todo card's face: one row per task.
fn todo_block(items: &[TodoEntry]) -> Block {
    Block::Todo {
        items: items
            .iter()
            .map(|entry| TodoItem { label: entry.label.clone(), state: entry.state, elapsed_ms: None })
            .collect(),
    }
}

/// The completed `Agent` card: the delegation header plus one nested
/// assistant turn carrying every block the sub-agent produced.
fn agent_block(id: &str, site: &ToolSite, status: ToolStatus, blocks: &[Block]) -> Block {
    // A still-running delegation keeps its pending verb; only a finished
    // one reads done — the same pending-until-ran rule as every tool card.
    let nested = Turn::Assistant {
        id: format!("{id}/subagent"),
        blocks: blocks.to_vec(),
        meta: TurnMeta::default(),
        timestamp: None,
    };
    ToolEvent::new(id, ToolKind::SubAgent, site.target.clone(), status)
        .verbs(site.verbs)
        .body(ToolBody::SubAgent { turns: vec![nested] })
        .block()
}

/// The CLI's `Exit code N` result prefix onto the card's exit code. The
/// success path carries no prefix (its detail is bare streams), so
/// `None` there means "ran, code unreported" — never 0 by assumption.
fn parse_exit_code(text: &str) -> Option<i32> {
    let first = text.lines().next()?;
    let rest = first.strip_prefix("Exit code ")?;
    let end = rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len());
    rest[..end].parse().ok()
}

/// Fill an unset tool-call duration with the measured wall gap: the
/// live path's reading, applied after [`finish_tool_block`] so a
/// result-carried duration (terminal runs) is never overwritten and
/// non-call blocks pass through untouched.
fn with_tool_duration(mut block: Block, measured: u64) -> Block {
    if let Block::ToolCall { duration_ms, .. } = &mut block {
        duration_ms.get_or_insert(measured);
    }
    block
}

/// Complete any tool card from its result: the one place shell output,
/// MCP payloads, file diffs, read counts and the generic fallback are
/// decided, shared by the main transcript and nested sub-agent buffers
/// so the two cannot disagree. The verb is the table's past tense.
fn finish_tool_block(
    kind: &ToolKind,
    verbs: Verbs,
    target: &str,
    name: &str,
    params: &[(String, String)],
    tool_use_id: &str,
    result: &ToolResult,
) -> Block {
    // A terminal call completes from its result JSON, never as raw text:
    // the tab joins the command in the header, the run's output is the
    // body, and the exit code is the status (D51).
    if verbs == Verbs::TERMINAL || Verbs::is_terminal_other(verbs.past) {
        return finish_terminal_block(verbs, target, params, tool_use_id, result);
    }
    let generic = |text: String| Block::Generic {
        kind: name.to_owned(),
        status: if result.is_error { "error".into() } else { "completed".into() },
        text,
    };
    // B12fix: the Artifact tool completes to its one-line summary card
    // regardless of the stand-in kind the opening carried — the body
    // never inlines.
    if name == "Artifact" {
        return generic(artifact_detail(params, &result.text));
    }
    let status = if result.is_error { ToolStatus::Error } else { ToolStatus::Success };
    let card = ToolEvent::new(tool_use_id, kind.clone(), target, status).verbs(verbs);
    match kind {
        ToolKind::Shell => card.body(ToolBody::Shell {
            output_lines: split_lines(&result.text),
            exit_code: parse_exit_code(&result.text),
            live: false,
        }),
        ToolKind::Mcp { .. } => {
            card.body(ToolBody::Mcp { params: params.to_vec(), result_json: result.text.clone() })
        }
        ToolKind::Edit | ToolKind::Write => {
            let (body, diff_stat) = edit_body(target, result);
            card.body(body).diff_stat(diff_stat)
        }
        // What the read returned, opened on the card's Well (D4).
        ToolKind::Read => {
            card.body(ToolBody::Read { lines: read_line_count(result), output_lines: split_lines(&result.text) })
        }
        // The header stays the one line it opened as; a ToolSearch names
        // how many tools it loaded when the detail counts them.
        ToolKind::Search => ToolEvent { target: tool_search_target(name, target, result), ..card },
        ToolKind::Web => card,
        // docs/90 7.9: the screenshot the bridge kept, shown in the
        // card; the header names its file.
        ToolKind::Browser => {
            let shot = mcp_bridge::browser::screenshot_path(&result.text).map(str::to_owned);
            let file = shot.as_deref().and_then(|path| path.rsplit('/').next()).unwrap_or_default().to_owned();
            ToolEvent { target: file, ..card }.body(ToolBody::Browser { action: String::new(), screenshot: shot, caption: None })
        }
        // B12: the generic dump becomes one line — the full text opens in
        // the pane on demand, never inline.
        _ => return generic(one_line(&result.text)),
    }
    .block()
}

/// B12: a ToolSearch header with its count ("query · 3 tools") when the
/// result detail counts the matches; anything else keeps its target.
fn tool_search_target(name: &str, target: &str, result: &ToolResult) -> String {
    if name != "ToolSearch" {
        return target.to_owned();
    }
    let count = result
        .detail
        .as_ref()
        .and_then(|detail| {
            ["matches", "tools", "results"]
                .iter()
                .filter_map(|key| detail.get(key))
                .filter_map(serde_json::Value::as_array)
                .map(Vec::len)
                .next()
        })
        .unwrap_or(0);
    if count == 0 { target.to_owned() } else { format!("{target} · {count} {}", if count == 1 { "tool" } else { "tools" }) }
}

/// B12: the generic card's text: the result's first line, capped — the
/// whole text opens in the pane, never inline.
fn one_line(text: &str) -> String {
    const CAP: usize = 160;
    let first = text.lines().next().unwrap_or("").trim();
    if first.chars().count() <= CAP {
        first.to_owned()
    } else {
        let mut short: String = first.chars().take(CAP).collect();
        short.push('…');
        short
    }
}

/// Complete a terminal tool card from its result JSON (`docs/14-terminal.md`
/// §4). The header names the command plus the tab, the body is the run's
/// output — a result without an `output` field (list, open, send, close)
/// bodies the result text itself — and the exit code is the status and
/// the pill.
fn finish_terminal_block(
    verbs: Verbs,
    target: &str,
    params: &[(String, String)],
    tool_use_id: &str,
    result: &ToolResult,
) -> Block {
    let answer = TerminalAnswer::parse(&result.text).unwrap_or_default();
    let command = params
        .iter()
        .find(|(name, _)| name == "command")
        .map(|(_, value)| value.clone())
        .filter(|command| !command.trim().is_empty())
        .unwrap_or_else(|| target.to_owned());
    let status = match (result.is_error, answer.exit_code) {
        (false, Some(0) | None) => ToolStatus::Success,
        _ => ToolStatus::Error,
    };
    let output_lines = answer.output_lines.unwrap_or_else(|| split_lines(&result.text));
    let target = if verbs == Verbs::TERMINAL { terminal_target(command, answer.tab.as_deref()) } else { target.to_owned() };
    terminal_event(tool_use_id, verbs, target, status, output_lines, answer.exit_code, answer.duration_ms).block()
}

/// The Read card's line count: the wire's own `numLines` when the detail
/// carries it, else the echoed text's lines. Never 0 for a non-empty
/// read — but 0 when there is genuinely nothing to count.
fn read_line_count(result: &ToolResult) -> usize {
    result
        .detail
        .as_ref()
        .and_then(|detail| detail.get("file"))
        .and_then(|file| file.get("numLines"))
        .and_then(serde_json::Value::as_u64)
        .and_then(|lines| usize::try_from(lines).ok())
        .unwrap_or_else(|| result.text.lines().count())
}

/// The Edit/Write card body from the result detail: the wire's own
/// `structuredPatch` hunks for an edit, the created content as an
/// all-addition diff for a write. `None` detail (or an unrecognised one)
/// leaves the card header-only rather than forging a diff.
fn edit_body(target: &str, result: &ToolResult) -> (ToolBody, Option<aui_protocol::DiffStat>) {
    let Some(detail) = result.detail.as_ref() else { return (ToolBody::None, None) };
    let path = detail.get("filePath").and_then(serde_json::Value::as_str).unwrap_or(target).to_owned();
    if let Some(patch) = detail.get("structuredPatch").and_then(serde_json::Value::as_array) {
        if !patch.is_empty() {
            let (diff, stat) = diff_from_structured_patch(&path, patch);
            return (ToolBody::Edit { diff }, Some(stat));
        }
    }
    if let Some(content) = detail.get("content").and_then(serde_json::Value::as_str) {
        let lines = diff::addition_lines(content);
        let added = lines.len();
        let hunks = vec![Hunk { header: format!("@@ -0,0 +1,{added} @@"), lines }];
        let diff = Diff { path, hunks, added: added as u32, removed: 0 };
        return (ToolBody::Edit { diff }, Some(aui_protocol::DiffStat { added: added as u64, removed: 0, files: 1 }));
    }
    (ToolBody::None, None)
}

/// The wire's `structuredPatch` entries onto one [`Diff`] plus its chip
/// counts: `+`/`-` lines counted, `\ No newline` markers and `+++`/`---`
/// headers skipped, anything unprefixed read as context.
fn diff_from_structured_patch(path: &str, patch: &[serde_json::Value]) -> (Diff, aui_protocol::DiffStat) {
    let hunks: Vec<Hunk> = patch
        .iter()
        .map(|entry| {
            let number = |key: &str, default: u64| entry.get(key).and_then(serde_json::Value::as_u64).unwrap_or(default);
            let (old_start, old_lines) = (number("oldStart", 1), number("oldLines", 0));
            let (new_start, new_lines) = (number("newStart", 1), number("newLines", 0));
            let rows = entry.get("lines").and_then(serde_json::Value::as_array).map(Vec::as_slice).unwrap_or(&[]);
            Hunk {
                header: format!("@@ -{old_start},{old_lines} +{new_start},{new_lines} @@"),
                lines: diff::hunk_lines(
                    rows.iter().map(|line| line.as_str().unwrap_or("")),
                    old_start as u32,
                    new_start as u32,
                    true,
                ),
            }
        })
        .collect();
    let stat = diff::stat(hunks.iter().map(|hunk| hunk.lines.as_slice()), u64::from(!patch.is_empty()));
    let diff = Diff { path: path.to_owned(), hunks, added: stat.added as u32, removed: stat.removed as u32 };
    (diff, stat)
}

/// A `control_request` whose subtype this adapter does not know, held for
/// an explicit human decision exactly like a `can_use_tool` request: a
/// received request must always be answerable, or the child hangs.
#[derive(Clone, Debug, PartialEq)]
pub struct UnknownControlRequest {
    /// The top-level `request_id`: what the `control_response` echoes.
    pub request_id: String,
    /// The unrecognised `request.subtype`.
    pub subtype: String,
    /// The raw `request` object, kept for inspection.
    pub raw: serde_json::Value,
}

/// One row of the per-turn todo card: a task the agent tracks, keyed by
/// the provider's task id (`Task #N`) once the creation result names it,
/// by the `tool_use` id before that.
#[derive(Clone, Debug)]
struct TodoEntry {
    /// The provider task id when known, else the creating `tool_use` id.
    key: String,
    /// The human task text (`subject`, or the legacy `content`).
    label: String,
    /// The latest status seen for this task.
    state: TodoState,
}

/// The key a turn's todo card is filed under.
fn todo_key(turn_id: &str) -> String {
    format!("todo:{turn_id}")
}

/// The key the thinking block waiting on its duration is filed under:
/// one at a time.
const THINKING_KEY: &str = "thinking:pending";

/// docs/90 7.2 (part 3): the least time between two live redraws of
/// one running sub-agent's card. Nested messages arrive whole (a few a
/// second at most, more with parallel agents); the card is rebuilt from
/// its whole buffer each time, so a burst redraws it once.
const AGENT_REFRESH: std::time::Duration = std::time::Duration::from_millis(250);

/// One sub-agent invocation: the blocks its own messages
/// (`parent_tool_use_id` set) accumulate, drawn into the `Agent` card as
/// they arrive on a live fold (throttled, [`AGENT_REFRESH`]), and always
/// when the agent's result lands — or at turn end, when the agent is still
/// running async and the turn finished first. A stored replay draws the
/// card at the result only.
#[derive(Clone, Debug)]
struct AgentCard {
    /// The card's current status (Running until the agent answers).
    status: ToolStatus,
    /// The nested blocks, in arrival order.
    blocks: Vec<Block>,
    /// Nested tool-use id → site in `blocks`, so nested results complete
    /// their own cards.
    nested_tools: HashMap<String, NestedSite>,
    /// Whether the card already carries the current buffer (set when the
    /// agent's own result lands or a live redraw drew it; the turn-end
    /// flush covers the async rest).
    flushed: bool,
    /// When a live redraw last drew the card while it ran.
    refreshed: Option<Instant>,
    /// Whether the CLI launched it in the background: it outlives its turn.
    background: bool,
}

/// docs/90 7.7: a tool call whose input is still streaming: its card
/// is up (running) from the block's start, and refined as the input grows.
#[derive(Clone, Debug)]
struct StreamingTool {
    /// The block's index within its message.
    index: usize,
    id: String,
    name: String,
    /// The input JSON so far.
    json: String,
    /// What the card last showed: closed fields and lines written, so an
    /// unchanged piece redraws nothing.
    shown: (usize, usize),
}

/// A text block being streamed.
#[derive(Clone, Debug)]
struct StreamingText {
    turn_id: String,
    key: String,
    index: usize,
}

/// B12: the thinking block waiting on its duration (filed under
/// [`THINKING_KEY`]): whose turn, and when it started — the line's
/// `timestamp` on replay, the arrival clock live. The next frame resolves
/// it, so the header reads real elapsed instead of a frozen zero.
#[derive(Clone, Debug)]
struct ThinkingSite {
    turn_id: String,
    start_ms: Option<u64>,
    start_instant: Instant,
}
/// The fold: decoded frames in, [`Delta`]s out.
///
/// Stateful only where the wire is relational: one assistant turn per CLI
/// turn (many `assistant` messages share it; the `result` frame closes
/// it), tool-use id → what the call was (results arrive on later `user`
/// frames). Where a card sits is the [`TranscriptBuilder`]'s business: the
/// fold names cards by id (`tool:<tool-use>`, `approval:<request>`,
/// `question:<block>`, `todo:<turn>`).
#[derive(Clone, Debug, Default)]
pub struct ClaudeFold {
    /// The transcript: positions, open cards, open approvals.
    builder: TranscriptBuilder,
    /// The child process's running `total_cost_usd` at its last `result`:
    /// the CLI reports cost cumulatively per process, so a turn's own cost
    /// is the difference. Back to zero when a process
    /// starts ([`Self::note_new_process`]).
    cost_baseline: f64,
    /// Stop asked the child to interrupt: the error `result`
    /// that ends the turn is the person's stop, settled `Interrupted` —
    /// never `Failed`. Cleared by that result.
    stopping: bool,
    /// Sequence of Stop commands, including one during submit preparation.
    stop_sequence: u64,
    /// Only an idle Stop targets the prompt still being prepared.
    last_idle_stop: u64,
    /// docs/90 7.1: the turn the person's Stop already ended on its one
    /// "Stopped" row, so the CLI's interrupt note and the `result` that
    /// follow it (either order) never draw a second. A new ask clears it.
    stop_marked: Option<String>,
    /// The turn a `/compact` Baaz sent runs as: opened by
    /// [`Self::begin_compaction`], marked by the `compact_boundary`, closed
    /// by the `result` that follows. `None` when no compaction is asked.
    compacting: Option<String>,
    /// How many compactions this fold has opened: the next one's key.
    compactions: u32,
    open: Vec<String>,
    /// The turn this CLI turn's assistant messages share: `Some` from the
    /// first message's `TurnStarted` until the `result` frame (or the next
    /// prompt echo) finishes it. `None` between turns.
    assistant_turn: Option<String>,
    /// Text blocks being streamed (`stream_event` deltas), oldest first: each
    /// is replaced by the message's complete `assistant` text block, or
    /// settled as written when the turn ends first (a Stop).
    streaming: Vec<StreamingText>,
    /// docs/90 7.7: tool calls whose input is still streaming.
    streaming_tools: Vec<StreamingTool>,
    /// Counter for the streamed blocks' keys.
    stream_seq: u64,
    tools: HashMap<String, ToolSite>,
    /// Echoes to suppress even though this fold has no matching bubble:
    /// history shown by a previous fold, and the internal compact command.
    suppressed_echoes: HashSet<String>,
    /// Full submitted text → the bubble text (`SubmitInput.display_text`):
    /// the replayed echo carries the whole input, so the user turn shows
    /// the short text instead. The model still received the full text.
    display_by_text: HashMap<String, String>,
    /// Replayed user message uuid → the bubble text, learned when an echo
    /// first folds: what a stored history shows after a restart, when the
    /// submit's full text is gone but the uuid survives in the transcript.
    display_by_uuid: HashMap<String, String>,
    /// `tool_use` ids of todo-list calls (TaskCreate/TaskUpdate/TodoWrite):
    /// their results refine the turn's todo card, never a tool card.
    todo_tool_ids: HashSet<String>,
    /// `AskUserQuestion` tool uses held back from the transcript: the live
    /// question cards say it. Tool-use id → (turn id, input), so a call that
    /// never got cards (a stored history) draws its settled questions at the
    /// result.
    ask_tool_uses: HashMap<String, (String, serde_json::Value)>,
    /// Tool-use ids whose questions got live cards.
    carded_asks: HashSet<String>,
    /// docs/90 7.5: `ExitPlanMode` tool uses, drawn as the plan
    /// card rather than a tool row. Tool-use id → (turn id, input), so a
    /// call that never asked live (a stored history) still draws its card
    /// at the result.
    plan_tool_uses: HashMap<String, (String, serde_json::Value)>,
    /// Tool-use id → the `can_use_tool` request whose plan card is up: the
    /// result settles that card (allowed → accepted, denied → rejected).
    carded_plans: HashMap<String, String>,
    /// Turn id → its todo card's rows (the card is filed under
    /// `todo:<turn>`). Ordered, so two concurrent todo cards resolve
    /// deterministically: a `HashMap` here made the fallback lookup (and
    /// the result fan-out below) pick whichever card hashed first.
    todos: BTreeMap<String, Vec<TodoEntry>>,
    /// `Agent` tool-use id → its nested buffer, while the turn is open.
    /// Ordered, so the turn-end flush renders concurrent subagents in
    /// id order rather than hash order.
    agents: BTreeMap<String, AgentCard>,
    /// Footer facts per turn from `assistant` lines (`message.model`,
    /// `message.usage`): what closes a replayed turn, since the stored
    /// transcript carries no `result` frame. Every line carries them, so
    /// the last line of the turn wins; the `result` frame's usage stays
    /// authoritative on the live path and this is only ever a fallback.
    stored_meta: HashMap<String, TurnMeta>,
    /// The last stored line's model, in file order: the session's model
    /// when history exists, `None` on a stream-only fold.
    stored_model: Option<String>,
    /// Main-thread assistant message model per turn (`message.model`):
    /// the model that answered the turn. The `result` frame's `modelUsage`
    /// also lists internal sub-call models, so the finished turn reads
    /// this first and the result's decode only when no message named one.
    /// Keyed by turn id, dropped as each turn finishes.
    turn_model: HashMap<String, String>,
    model: Option<String>,
    session_id: Option<String>,
    /// The approval mode last reported (or launched), when known: what
    /// [`step_line`] compares a new report against, so only a move is
    /// announced, and what a relaunch re-applies.
    permission_mode: Option<PermissionMode>,
    /// Whether the child last reported its own `plan` mode:
    /// plan folds to no neutral mode, so it is tracked beside it.
    plan_mode: bool,
    account: AccountSnapshot,
    /// `can_use_tool` requests waiting on a human decision, oldest first. A
    /// request stays here until `DecideApproval` answers it: nothing in the
    /// adapter answers on its own, because an unanswered child waits
    /// silently and an auto-answered one would bypass the person.
    pending: Vec<ApprovalRequest>,
    /// `AskUserQuestion` requests waiting on the person's answers: one
    /// question card each, answered back as the tool's input, never as an
    /// Allow/Deny approval (Claude Code hands every one to the host, in every
    /// permission mode).
    asks: Vec<AskPrompt>,
    /// Requests the host answered with a deny. The CLI's error
    /// `tool_result` for a denied call arrives long before the turn's
    /// `permission_denials` would correct the card, so without this the
    /// card read "Allowed once · exit 1" for the rest of the live turn.
    denied: HashSet<String>,
    /// docs/90 11.8: the person allowed pushes for this session on
    /// a push's card, so a later one is answered without asking
    /// ([`Self::take_answers`]).
    pushes_allowed: bool,
    /// Requests allowed "This session": their cards settle saying so.
    for_session: HashSet<String>,
    /// `control_response` lines the fold answered itself, for the pump to
    /// write to the child.
    answers: Vec<String>,
    /// `tool_use` id → `request_id`, the join a result needs to settle the
    /// approval whose tool just answered (the tool's result settles it
    /// allowed, the turn's `permission_denials` denied). Same lifetime as
    /// the card's open approval in the builder: deciding never moves the
    /// card, only resolving does.
    tool_approvals: HashMap<String, String>,
    /// docs/90 2.10: `tool_use` ids drawn waiting (Pending) behind
    /// a parked `can_use_tool` request, in arrival order. The CLI asks for
    /// a call that is not safe to run beside another only once the one
    /// before it is answered, so such a call has no request and no card of
    /// its own yet — it is queued behind the person, not running. Released
    /// (back to Running) when the parked call's result comes back and
    /// nothing else waits; a held call that asks for itself, or answers,
    /// leaves the list.
    held: Vec<String>,
    /// B12: the open thinking block waiting on its duration: the turn and
    /// when it started — the line's `timestamp` on replay, the arrival
    /// clock live. The next frame resolves it.
    thinking_pending: Option<ThinkingSite>,
    /// B12: `request_id` → when the approval was asked, for the settled
    /// card's real duration. Wall clock: exact live, ~0 on a fast replay.
    approval_started: HashMap<String, Instant>,
    /// Whether this fold tracks the live stream rather than a stored
    /// replay. Live, tool starts and turn starts take wall-clock
    /// readings (result `duration_ms`, turn `timestamp`) so the
    /// transcript's live rows tick for real. A replay keeps its filed
    /// zeros — `None` durations, `None` timestamps — however fast it
    /// folds, so reopened history reads as it was. `false` by default:
    /// fixtures and `stored_history` fold through [`ClaudeFold::new`]
    /// unchanged; the adapter opts its stream fold in with
    /// [`ClaudeFold::set_live`].
    live: bool,
    /// docs/90 7.2: the live sub-agent redraw throttle; `None` is
    /// [`AGENT_REFRESH`]. Golden recordings set zero so a slow machine
    /// cannot change which redraws they record.
    agent_refresh: Option<std::time::Duration>,
    /// The session cwd from the `init` frame: what a pending approval card
    /// names as where the tool would run. Empty until `init` arrives.
    session_cwd: String,
    /// Unknown `control_request` subtypes seen so far, as
    /// `(request_id, subtype)` in arrival order. Surfaced in the transcript,
    /// never dropped.
    unknown_control: Vec<(String, String)>,
    /// Unknown-subtype requests waiting on a human decision, oldest first.
    /// Answered through `DecideApproval` with `"deny"` (a refusal) or
    /// `"allow"`; never auto-answered, never unanswerable.
    pending_unknown: Vec<UnknownControlRequest>,
    /// The model catalog from the last CONFIRMED `initialize` answer, in
    /// answer order: what `ListModels` serves. Replaced wholesale only when
    /// the adapter confirms the reply matches its own `initialize` request
    /// id (see [`ClaudeFold::set_catalog`]) — the child restates the whole
    /// list — and empty until the first one lands.
    catalog: Vec<crate::frame::CatalogModel>,
    /// Child→host `control_response` answers not yet confirmed: the adapter
    /// drains these and matches each against its pending host requests (see
    /// `drain_control_outcomes`). Queued here — never applied here — so a
    /// stray answer with a foreign id cannot move the catalog, the model,
    /// or the effort: only the adapter's id match acts.
    control_outcomes: Vec<ControlOutcome>,
    /// Submissions the adapter acknowledged, oldest first: each ack's
    /// turn id, and whether its turn has spoken yet. The CLI names a
    /// turn only when its first API message streams (the message id is
    /// the turn id, live and on replay alike, so the ledger key holds),
    /// so the ack cannot carry that id; the first turn to open while a
    /// submission waits is that submission's turn, and each `result`
    /// frame closes the oldest one (stdin is processed in order).
    submissions: std::collections::VecDeque<Submission>,
    /// The line uuid of the submission (or steer) whose
    /// `--replay-user-messages` echo arrived last: the line the CLI is
    /// answering now. The CLI echoes the uuid a stdin line carries (probed, claude 2.1.276: two lines, two echoes with their
    /// own uuids, each followed by its own turn and `result`), so pairing
    /// follows the echo and a steer — which the CLI answers with a turn of
    /// its own — can never claim a queued submit's turn or `result`.
    answering: Option<String>,
    /// `(acknowledged, streamed)` pairs found since the last
    /// [`ClaudeFold::take_turn_aliases`], announced as
    /// `ProviderEvent::TurnIdentified`.
    turn_aliases: Vec<(String, String)>,
}

/// One acknowledged submission waiting on (or running) its turn.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Submission {
    /// The turn id the submit acknowledgement carried; `None` for a steer,
    /// which takes its place in line but names no turn.
    accepted: Option<String>,
    /// The uuid its stdin line carried, which the CLI's echo repeats.
    uuid: Option<String>,
    /// Whether its turn opened (and so was aliased).
    opened: bool,
}

/// One child→host `control_response`: the raw answer, queued for the
/// adapter to confirm against its pending host control requests.
#[derive(Clone, Debug, PartialEq)]
pub struct ControlOutcome {
    /// The `response.request_id` this answers: the join key.
    pub request_id: String,
    /// The `response.subtype`: `"success"` confirms, `"error"` refuses.
    /// Any other spelling is neither — the adapter leaves the request
    /// pending until its timeout.
    pub subtype: String,
    /// The CLI's rejection text, when this answer refuses.
    pub error: Option<String>,
    /// The catalog rows, when this answer carries them: the `initialize`
    /// reply only, empty otherwise. Applied only when the adapter confirms
    /// the id — never straight into [`ClaudeFold::catalog_models`].
    pub models: Vec<crate::frame::CatalogModel>,
    /// The MCP servers, when this answer reports them: the `mcp_status`
    /// reply only, `None` otherwise.
    pub mcp_servers: Option<Vec<crate::argv::McpServerStatus>>,
    /// The plan's limits, when this answer reports them: the `get_usage`
    /// reply only, `None` otherwise.
    pub usage: Option<crate::account::RateLimitInfo>,
}

/// Wall time as Unix milliseconds for live turn starts: the clock the
/// transcript's turn ages already format against.
fn epoch_ms_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|age| u64::try_from(age.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

impl ClaudeFold {
    /// An empty fold.
    pub fn new() -> Self {
        Self { builder: TranscriptBuilder::new(Provider::Claude), ..Self::default() }
    }

    /// Track the live stream (`true`) or a stored replay (`false`): what
    /// decides whether tool starts and turn starts take wall-clock
    /// readings. The adapter opts its stream fold in; replays stay out.
    pub fn set_live(&mut self, live: bool) {
        self.live = live;
    }

    /// docs/90 7.2: redraw a running sub-agent's card at most once per
    /// `every` (default [`AGENT_REFRESH`]); zero redraws on every nested
    /// frame — what golden recordings use, so wall time never decides
    /// what they record.
    #[doc(hidden)]
    pub fn set_agent_refresh(&mut self, every: std::time::Duration) {
        self.agent_refresh = Some(every);
    }

    /// Whether this fold takes live wall-clock readings.
    pub fn is_live(&self) -> bool {
        self.live
    }

    /// The latest account reading (see [`crate::account`]).
    pub fn account(&self) -> &AccountSnapshot {
        &self.account
    }

    /// A `get_usage` reading the adapter confirmed: kept
    /// only while no `rate_limit_event` has arrived.
    pub fn observe_polled_usage(&mut self, info: crate::account::RateLimitInfo) {
        self.account.observe_polled(info);
    }

    /// The session id from the last `init` frame, when seen.
    pub fn session_id(&self) -> Option<&str> {
        self.session_id.as_deref()
    }

    /// Name the session before its first `init` frame: the adapter knows
    /// the id at spawn, and the `initialize` answer — which reports the
    /// permission mode — lands before any turn's `init`.
    pub fn set_session_id(&mut self, session_id: &str) {
        self.session_id = Some(session_id.to_owned());
    }

    /// The approval mode last reported or launched, when known.
    pub fn permission_mode(&self) -> Option<PermissionMode> {
        self.permission_mode
    }

    /// Record `mode` as the one in effect; `true` when that is a move.
    pub fn note_permission_mode(&mut self, mode: PermissionMode) -> bool {
        self.permission_mode.replace(mode) != Some(mode)
    }

    /// Record whether the child reports its plan mode; `true` when that is
    /// a move.
    pub fn note_plan_mode(&mut self, on: bool) -> bool {
        std::mem::replace(&mut self.plan_mode, on) != on
    }

    /// The session's effective model: the last `init` frame's, or the last
    /// `SelectModel` admission.
    pub fn model(&self) -> Option<&str> {
        self.model.as_deref()
    }

    /// The model catalog from the last CONFIRMED `initialize` answer, in
    /// answer order. Empty until the first confirmed answer lands —
    /// `ListModels` refuses honestly rather than serving Baaz's fallback
    /// as the child's own.
    pub fn catalog_models(&self) -> &[crate::frame::CatalogModel] {
        &self.catalog
    }

    /// The catalog row a model id names: its `value` exactly, else the one
    /// row whose value or resolved id normalizes to the same id (the
    /// stream reports resolved full ids). Two such rows name no row.
    pub fn catalog_row(&self, model: &str) -> Option<&crate::frame::CatalogModel> {
        use crate::frame::normalize_model_id;
        if let Some(row) = self.catalog.iter().find(|row| row.value == model) {
            return Some(row);
        }
        let want = normalize_model_id(model);
        let mut matches = self.catalog.iter().filter(|row| {
            normalize_model_id(&row.value) == want
                || row.resolved_model.as_deref().map(normalize_model_id).as_deref() == Some(want.as_str())
        });
        match (matches.next(), matches.next()) {
            (Some(row), None) => Some(row),
            _ => None,
        }
    }

    /// Record an acknowledged submission: the next turn to open is the
    /// one `accepted` named (see [`ClaudeFold::take_turn_aliases`]).
    pub fn note_submission(&mut self, accepted: &str) {
        self.submissions.push_back(Submission { accepted: Some(accepted.to_owned()), uuid: None, opened: false });
    }

    /// [`Self::note_submission`] for a line carrying `uuid`: its turn is
    /// the one that opens after the CLI echoes that uuid.
    pub fn note_submission_line(&mut self, accepted: &str, uuid: &str) {
        self.submissions.push_back(Submission {
            accepted: Some(accepted.to_owned()),
            uuid: Some(uuid.to_owned()),
            opened: false,
        });
    }

    /// Record a steer line carrying `uuid`: the CLI may answer it with a
    /// turn and a `result` of its own, which must close the steer, never a
    /// queued submission.
    pub fn note_steer(&mut self, uuid: &str) {
        self.submissions.push_back(Submission { accepted: None, uuid: Some(uuid.to_owned()), opened: false });
    }

    /// Forget a submission whose line never reached the child.
    pub fn forget_submission(&mut self, accepted: &str) {
        self.submissions.retain(|submission| submission.accepted.as_deref() != Some(accepted));
    }

    /// Forget the line carrying `uuid` (a steer or a submission) that never
    /// reached the child.
    pub fn forget_line(&mut self, uuid: &str) {
        self.submissions.retain(|submission| submission.uuid.as_deref() != Some(uuid));
    }

    /// Forget every waiting submission: the child that would have answered
    /// them is gone (a relaunch replaced it), and a stale entry would pair
    /// the new child's next turn with an old ack.
    pub fn forget_submissions(&mut self) {
        self.submissions.clear();
        self.answering = None;
    }

    /// Open the turn a `/compact` runs as: a turn of its
    /// own, never the person's — `echo_uuid` is the uuid of the `/compact`
    /// line, whose echo must not bubble. Returns the turn's deltas.
    pub fn begin_compaction(&mut self, echo_uuid: &str) -> Vec<Delta> {
        self.suppressed_echoes.insert(echo_uuid.to_owned());
        self.compactions += 1;
        let key = format!("{}{}", COMPACTION_TURN_PREFIX, self.compactions);
        self.open.push(key.clone());
        self.builder.open_turn(&key, self.live.then(epoch_ms_now));
        self.compacting = Some(key);
        self.builder.take()
    }

    /// Whether a turn is open (running, or a compaction): a `/compact` then
    /// waits for it to settle.
    pub fn turn_open(&self) -> bool {
        self.assistant_turn.is_some() || !self.open.is_empty() || !self.submissions.is_empty()
    }

    /// Whether any submission or steer waits on the child.
    pub fn has_submissions(&self) -> bool {
        !self.submissions.is_empty()
    }

    /// A user echo: when it repeats a waiting line's uuid, that line is
    /// the one the CLI answers now.
    fn note_echo(&mut self, uuid: &str) {
        if self.submissions.iter().any(|submission| submission.uuid.as_deref() == Some(uuid)) {
            self.answering = Some(uuid.to_owned());
        }
    }

    /// A `result` frame closes the line being answered — and any opened
    /// line ahead of it, whose turn the CLI folded into this one — or,
    /// with no echo to go by, the oldest line.
    fn close_answered(&mut self) {
        match self.answering.take() {
            Some(uuid) => {
                if let Some(at) =
                    self.submissions.iter().position(|submission| submission.uuid.as_deref() == Some(uuid.as_str()))
                {
                    let mut index = 0;
                    self.submissions.retain(|submission| {
                        let keep = index > at || (index < at && !submission.opened);
                        index += 1;
                        keep
                    });
                }
            }
            None => {
                self.submissions.pop_front();
            }
        }
    }

    /// The acknowledged turn ids whose turns have since opened, each with
    /// the id the turn streams under, oldest first. Drained: each pair is
    /// announced once.
    pub fn take_turn_aliases(&mut self) -> Vec<(String, String)> {
        std::mem::take(&mut self.turn_aliases)
    }

    /// Keep a confirmed `initialize` catalog: the adapter calls this only
    /// for the reply to its own `initialize` request id on `"success"`.
    /// The child restates the whole list, so this replaces wholesale. An
    /// error reply never reaches here — the fallback catalog stands and the
    /// refusal is logged at the confirmation site instead.
    pub fn set_catalog(&mut self, models: Vec<crate::frame::CatalogModel>) {
        self.catalog = models;
    }

    /// The queued `control_response` answers not yet confirmed, oldest
    /// first. The adapter drains these after every folded line.
    pub fn control_outcomes(&self) -> &[ControlOutcome] {
        &self.control_outcomes
    }

    /// Take every queued `control_response` answer, oldest first, leaving
    /// the queue empty. Each taken outcome is confirmed exactly once — the
    /// take is the claim, the same way `take_approval` claims an answerable
    /// request.
    pub fn drain_control_outcomes(&mut self) -> Vec<ControlOutcome> {
        std::mem::take(&mut self.control_outcomes)
    }

    /// Remember the effective model from a `SelectModel` admission: the next
    /// turn's footer reads it, the way `init`'s model lands in the first.
    pub fn set_model(&mut self, model: &str) {
        self.model = Some(model.to_owned());
    }

    /// Forget the recorded model: a `SelectModel` admission the child never
    /// took is un-recorded, so the chip stops claiming it.
    pub fn clear_model(&mut self) {
        self.model = None;
    }

    /// `can_use_tool` requests waiting on a human decision, oldest first.
    pub fn pending_approvals(&self) -> &[ApprovalRequest] {
        &self.pending
    }

    /// Unknown `control_request` subtypes seen so far, as
    /// `(request_id, subtype)` in arrival order.
    pub fn unknown_control(&self) -> &[(String, String)] {
        &self.unknown_control
    }

    /// Take a pending request for deciding. Moves it off the answerable
    /// queue, so a second decision cannot answer the same request twice:
    /// deciding queues the answer line, and only the settling frames move
    /// the card. `None` means nobody asked for that id — an unknown
    /// approval decides nothing.
    pub fn take_approval(&mut self, request_id: &str) -> Option<ApprovalRequest> {
        let position = self.pending.iter().position(|queued| queued.request_id == request_id)?;
        let request = self.pending.remove(position);
        // Q1b: the gated command's measured time excludes the approval
        // wait — the run starts when the person allows it, not when the
        // `tool_use` arrived. A `tool_use` arriving after the decision
        // stamps itself fresh on arrival, so only the waiting card moves.
        if let Some(site) = self.tools.get_mut(&request.tool_use_id) {
            site.started = Instant::now();
        }
        Some(request)
    }

    /// Record that the host denied `request_id`, so its error result
    /// settles the card as Denied at once.
    /// The person's words, when they gave any, stay on the card.
    pub fn note_denied(&mut self, request_id: &str, words: Option<&str>) {
        self.denied.insert(request_id.to_owned());
        if let Some(words) = words.map(str::trim).filter(|words| !words.is_empty()) {
            self.builder.approval_feedback(request_id, words);
        }
    }

    /// The person allowed `request_id`, a push, for the whole session.
    pub fn note_allowed_for_session(&mut self, request_id: &str) {
        self.for_session.insert(request_id.to_owned());
        self.pushes_allowed = true;
    }

    /// The lines the fold answered by itself since the last take: a push
    /// after "This session" ([`Self::note_allowed_for_session`]).
    pub fn take_answers(&mut self) -> Vec<String> {
        std::mem::take(&mut self.answers)
    }

    /// Unknown-subtype control requests waiting on a human decision, oldest
    /// first.
    pub fn pending_unknown(&self) -> &[UnknownControlRequest] {
        &self.pending_unknown
    }

    /// Take an unknown-subtype request for deciding. Removes it, so a
    /// second decision cannot answer the same request twice.
    pub fn take_unknown(&mut self, request_id: &str) -> Option<UnknownControlRequest> {
        let position =
            self.pending_unknown.iter().position(|queued| queued.request_id == request_id)?;
        Some(self.pending_unknown.remove(position))
    }

    /// Put a claimed request back after an undeliverable answer, without
    /// duplicating ids.
    pub fn requeue_approval(&mut self, request: ApprovalRequest) {
        if !self.pending.iter().any(|queued| queued.request_id == request.request_id) {
            self.pending.push(request);
        }
    }

    /// Put a claimed unknown-subtype request back, without duplicating ids.
    pub fn requeue_unknown(&mut self, request: UnknownControlRequest) {
        if !self.pending_unknown.iter().any(|queued| queued.request_id == request.request_id) {
            self.pending_unknown.push(request);
        }
    }


    /// Fold one decoded frame into render-ready deltas.
    pub fn apply(&mut self, frame: &Frame) -> Vec<Delta> {
        self.fold_frame(frame);
        self.refresh_agents();
        self.builder.take()
    }

    /// docs/90 7.2 (part 3): on a live fold, draw each running
    /// sub-agent's card from what it has done so far — its nested tool rows
    /// and words grow in place while it works, never only when it ends. At
    /// most once per [`AGENT_REFRESH`] per card; a buffer the throttle held
    /// back is drawn by the next frame of any kind (a running agent streams
    /// several a second), its result, or the turn's end.
    fn refresh_agents(&mut self) {
        if !self.live {
            return;
        }
        let now = Instant::now();
        let every = self.agent_refresh.unwrap_or(AGENT_REFRESH);
        for (id, card) in self.agents.iter_mut() {
            if card.flushed || card.blocks.is_empty() || card.status != ToolStatus::Running {
                continue;
            }
            if card.refreshed.is_some_and(|at| now.duration_since(at) < every) {
                continue;
            }
            let Some(site) = self.tools.get(id) else { continue };
            card.refreshed = Some(now);
            card.flushed = true;
            self.builder.update(&tool_key(id), agent_block(id, site, card.status, &card.blocks));
        }
    }

    fn fold_frame(&mut self, frame: &Frame) {
        match frame {
            Frame::Init(init) => {
                self.session_id = Some(init.session_id.clone());
                self.model = Some(init.model.clone());
                self.session_cwd = init.cwd.clone();
            }
            Frame::Assistant { message_id, blocks, parent_tool_use_id, model, usage, at_ms, .. } => {
                // Nested (sub-agent) blocks buffer into their `Agent` card,
                // never the turn: they open nothing and footer nothing (as
                // before — their usage is the sub-agent's request, not the
                // turn's).
                if !parent_tool_use_id.is_empty() {
                    return self.apply_subagent_blocks(parent_tool_use_id, blocks);
                }
                // The turn this message belongs to: opened on the turn's
                // first message, shared by the rest.
                let turn_id = self.assistant_turn_id(message_id);
                // Each line carries footer facts on the message itself:
                // remembered per turn so the history path can close it
                // (the stored transcript has no `result` frame). The
                // per-message usage is one API request, not the turn, so
                // the last line wins and the `result` frame stays
                // authoritative wherever one arrives.
                // A `<...>` placeholder (`<synthetic>` on error/synthetic
                // messages) is not a model id: it never claims the turn,
                // so the next source answers instead.
                let real_model = model.as_deref().filter(|name| crate::frame::is_model_id(name));
                if model.is_some() || usage.is_some() {
                    let usage = usage.clone().unwrap_or_default();
                    self.stored_meta.insert(turn_id.clone(), TurnMeta {
                        model: real_model.unwrap_or_default().to_owned(),
                        duration_ms: 0,
                        tokens_in: usage
                            .input_tokens
                            .saturating_add(usage.cache_read_tokens.unwrap_or(0))
                            .saturating_add(usage.cache_write_tokens.unwrap_or(0)),
                        tokens_out: usage.output_tokens,
                        reasoning_tokens: usage.reasoning_tokens,
                        // The stored file carries no cost: 0.0 is the
                        // neutral unknown default, never a measurement.
                        cost_usd: 0.0,
                        cache_read_tokens: usage.cache_read_tokens,
                        cache_write_tokens: usage.cache_write_tokens,
                        cached_tokens: 0,
                    });
                    if let Some(name) = real_model {
                        self.stored_model = Some(name.to_owned());
                    }
                }
                // The turn's answering model: the message's own `model`,
                // remembered per turn so the `result` frame's `modelUsage`
                // (which also lists internal sub-call models) cannot
                // rename the turn when it finishes. Placeholders never
                // land here (see `real_model` above).
                if let Some(name) = real_model {
                    self.turn_model.insert(turn_id.clone(), name.to_owned());
                }
                // B12: the turn's own open thinking (if any) ends where
                // this frame begins — its duration is the gap, from the
                // lines' own timestamps on replay or the arrival clock
                // live — never a frozen zero. Another turn's tail
                // thinking is dropped unknown rather than timed against
                // this turn's clock.
                if self.thinking_pending.as_ref().is_some_and(|site| site.turn_id == turn_id) {
                    self.resolve_open_thinking(*at_ms);
                } else {
                    self.thinking_pending = None;
                }
                self.apply_blocks(&turn_id, blocks, *at_ms);
            }
            Frame::UserResult { results, parent_tool_use_id, .. } => {
                for result in results {
                    if parent_tool_use_id.is_empty() {
                        self.apply_result(result);
                    } else {
                        self.apply_nested_result(parent_tool_use_id, result);
                    }
                }
            }
            Frame::UserText { uuid, text, images, .. } => {
                self.note_echo(uuid);
                self.apply_user_text(uuid, text, images);
            }
            // docs/90 7.1: the CLI's own "[Request interrupted by
            // user]" line is the Stop's row on the turn it stopped, never a
            // bubble. Live it may come before or after the `result` (which
            // marks the same turn once); in a stored history it follows
            // the stopped turn's last message. With no reply to end — a
            // stored ask stopped before anything came back — the row
            // stands on its own after the ask. Live, before the `result`
            // and with nothing open, the `result` decides.
            Frame::UserInterrupted { .. } => match self.assistant_turn.clone() {
                Some(turn_id) => self.mark_stopped(&turn_id),
                None if self.stop_marked.is_some() || self.stopping || self.live => {}
                None => {
                    let key = format!("stopped-{}", self.builder.session().turns.len());
                    let turn_id = self.control_turn(&key);
                    self.mark_stopped(&turn_id);
                    self.open.retain(|open| open != &turn_id);
                    self.builder.finish_turn(&turn_id, TurnMeta::default());
                }
            },
            Frame::TurnResult {
                input_tokens,
                output_tokens,
                cache_read_tokens,
                cache_write_tokens,
                reasoning_tokens,
                total_cost_usd,
                duration_ms,
                model,
                permission_denials,
                failure,
                says_why,
                ..
            } => {
                // `tokens_in` is the whole billed prompt: the wire splits
                // it into bare input plus cache creation and cache read,
                // and the muse lane's `promptTokens` arrives whole, so a
                // bare `input_tokens` here would show 93 for a 30k prompt.
                // The cache fields stay informational (never add them on
                // top — that double-counts); the ledger reads `tokens_in`.
                // The turn's model is the model that answered: the turn's
                // own assistant message first, then the result's decode
                // (already sub-call-safe), then the session's init model.
                // The result never writes back into the session model —
                // it only names the finished turn.
                let answered = self
                    .assistant_turn
                    .clone()
                    .or_else(|| self.open.last().cloned())
                    .and_then(|turn| self.turn_model.get(&turn).cloned())
                    .or_else(|| model.clone().filter(|name| crate::frame::is_model_id(name)))
                    .or_else(|| self.model.clone())
                    .unwrap_or_default();
                // The CLI's `total_cost_usd` is the process's running
                // total: this turn's cost is what it added. A total below
                // the baseline means a process started unannounced, so the
                // total is this turn's alone.
                let turn_cost = if *total_cost_usd >= self.cost_baseline {
                    *total_cost_usd - self.cost_baseline
                } else {
                    *total_cost_usd
                };
                self.cost_baseline = *total_cost_usd;
                let meta = TurnMeta {
                    model: answered,
                    duration_ms: *duration_ms,
                    tokens_in: input_tokens
                        .saturating_add(cache_read_tokens.unwrap_or(0))
                        .saturating_add(cache_write_tokens.unwrap_or(0)),
                    tokens_out: *output_tokens,
                    reasoning_tokens: *reasoning_tokens,
                    cost_usd: turn_cost,
                    cache_read_tokens: *cache_read_tokens,
                    cache_write_tokens: *cache_write_tokens,
                    cached_tokens: 0,
                };
                // B12: the turn's tail thinking resolves against the
                // arrival clock here — the only end clock a live turn
                // ever has. On replay the lines carry timestamps, so a
                // half-known pair stays unknown instead (see
                // `resolve_open_thinking`).
                self.resolve_open_thinking(None);
                // Async sub-agents may still be streaming when the turn
                // ends: flush whatever they buffered into their cards
                // before the finish, or their work vanishes silently.
                self.flush_agents();
                // After-the-fact refusals, on the transcript before the
                // finish: decoded, visible, and never a substitute for
                // answering the request itself. A denial that joins to a
                // carded approval settles that card (and its tool card) to
                // denied instead of minting a second card beside it; a
                // denial with no card — a bare result, no request seen —
                // still cards generically rather than vanishing.
                if !permission_denials.is_empty() {
                    // The card rides the running turn; with no turn open (a
                    // bare result carrying denials) a turn keyed by the
                    // first denial opens so the card is never dangling —
                    // the same mechanism control-channel cards use.
                    let turn_id = match self.open.last().cloned() {
                        Some(open) => open,
                        None => {
                            let key = permission_denials
                                .first()
                                .map(|denial| format!("denial-{}", denial.tool_use_id))
                                .unwrap_or_else(|| "denial".to_owned());
                            self.control_turn(&key)
                        }
                    };
                    for denial in permission_denials {
                        match self.tool_approvals.get(&denial.tool_use_id).cloned() {
                            Some(request_id) => {
                                self.resolve_approval_card(&request_id, ApprovalState::Denied);
                                if let Some(site) = self.tools.get(&denial.tool_use_id) {
                                    if let Some(block) =
                                        gated_tool_block(&denial.tool_use_id, site, ToolStatus::Cancelled)
                                    {
                                        self.builder.update(&tool_key(&denial.tool_use_id), block);
                                    }
                                }
                            }
                            // A skipped question is said by its own
                                // card ("Skipped"); the CLI's denial of the
                                // question tool is not a second row.
                            None if denial.tool_name == ASK_TOOL => {}
                            None => {
                                let card = Block::Generic {
                                    kind: "permission-denial".into(),
                                    status: "denied".into(),
                                    text: format!("{} refused", denial.tool_name),
                                };
                                self.builder.add(&turn_id, None, card);
                            }
                        }
                    }
                }
                // A failed turn cards its failure on the turn it failed in
                // — a rate limit included — so the transcript shows it and
                // offers Retry. The person's own Stop is not a
                // failure. With no turn open (an error before
                // any message) a control turn carries the card, never lost.
                // docs/90 7.1: the person's Stop ends the turn that had
                // already said something on its one "Stopped" row; what
                // streamed stays. A Stop before anything opened a turn
                // leaves nothing here (the app retracts that ask).
                if self.stopping {
                    // A question still waiting can no longer be answered
                    //.
                    self.settle_asks(|_| true);
                    if let Some(turn_id) = self.assistant_turn.clone().or_else(|| self.open.last().cloned()) {
                        self.mark_stopped(&turn_id);
                    }
                }
                if let Some(message) = failure.as_deref().filter(|_| *says_why && !self.stopping) {
                    let turn_id = match self.assistant_turn.clone().or_else(|| self.open.last().cloned()) {
                        Some(open) => open,
                        None => {
                            let key = format!("failure-{}", self.builder.session().turns.len());
                            self.control_turn(&key)
                        }
                    };
                    let kind = transcript_core::failure::FailureKind::from_words(message);
                    self.builder.add(&turn_id, None, transcript_core::failure::card(kind, message));
                }
                // One user turn, one finished turn: the assistant turn owns
                // the `result` frame's totals, so the footer, the token
                // chip and the ledger each count them once (W8: finishing
                // every open message turn copied the whole turn's totals
                // into each). A stale control-channel turn with no
                // assistant behind it still closes, with a default meta —
                // never the turn's totals twice. A bare denial turn opened
                // above owns the frame the same way.
                // This result answers the oldest submission, spoken or
                // not: one that never opened a turn (an error before any
                // message) must not claim the next submission's turn.
                self.close_answered();
                self.settle_streaming();
                self.compacting = None;
                let finishing = std::mem::take(&mut self.open);
                let owner = self.assistant_turn.take().or_else(|| finishing.last().cloned());
                for turn_id in finishing {
                    self.stored_meta.remove(&turn_id);
                    self.turn_model.remove(&turn_id);
                    let finished = if Some(&turn_id) == owner.as_ref() { meta.clone() } else { TurnMeta::default() };
                    self.builder.finish_turn(&turn_id, finished);
                }
            }
            Frame::RateLimit(info) => self.account.observe(info.clone()),
            // A compaction — the one Baaz asked for, or the CLI's own
            // mid-turn — is one marker row on the turn it happened in.
            Frame::TaskEnded { tool_use_id, status, .. } => {
                let running = self.agents.get(tool_use_id).is_some_and(|card| card.status == ToolStatus::Running);
                let Some(site) = self.tools.get(tool_use_id).cloned().filter(|_| running) else { return };
                let status = match status.as_str() {
                    "completed" => ToolStatus::Success,
                    "failed" => ToolStatus::Error,
                    _ => ToolStatus::Cancelled,
                };
                self.apply_agent_result(tool_use_id, &site, status);
            }
            Frame::CompactBoundary { pre_tokens, post_tokens, .. } => {
                let turn_id = match self.compacting.clone().or_else(|| self.assistant_turn.clone()).or_else(|| self.open.last().cloned()) {
                    Some(turn) => turn,
                    None => {
                        self.compactions += 1;
                        let key = format!("{}{}", COMPACTION_TURN_PREFIX, self.compactions);
                        self.control_turn(&key)
                    }
                };
                let text = compaction_text(*pre_tokens, *post_tokens);
                self.builder.add(&turn_id, None, Block::Marker { kind: MarkerKind::ContextCompacted, text });
            }
            // A permission decision the child is suspended on. Queued as
            // pending and carded — never folded away, or the turn hangs
            // forever with no timeout to save it.
            Frame::ControlRequest(request) if request.tool_name == ASK_TOOL => self.apply_ask(request),
            Frame::ControlRequest(request) if request.tool_name == PLAN_TOOL => self.apply_plan_request(request),
            Frame::ControlRequest(request) => self.apply_approval(request),
            // An unrecognised control subtype: recorded and carded, never
            // dropped and never panicked on. The next subtype must be
            // visible when it arrives.
            Frame::ControlUnknown { request_id, subtype, raw } => self.apply_unknown_control(request_id, subtype, raw),
            // The child withdrew an ask: it leaves the answerable queue and
            // its card settles, so a late decision finds nothing.
            Frame::ControlCancel { request_id } => self.withdraw_ask(request_id),
            // A child→host `control_response` (e.g. the answer to our
            // `initialize` handshake). Host-initiated, so nothing about it
            // needs answering — but the answer confirms or refuses one of
            // our pending host requests, so it queues for the adapter to
            // match by `request_id`. Nothing here applies it: matching any
            // catalog-carrying answer straight into the catalog let a
            // rejected model/effort change claim success, and let a stray
            // id rewrite `ListModels`.
            Frame::ControlResponse { request_id, subtype, models, error, mcp_servers, usage, .. } => {
                self.control_outcomes.push(ControlOutcome {
                    request_id: request_id.clone(),
                    subtype: subtype.clone(),
                    error: error.clone(),
                    models: models.clone(),
                    mcp_servers: mcp_servers.clone(),
                    usage: usage.clone(),
                });
            }
            // The other lane, by choice (see module docs): parsed, ignored.
            // A mode report renders nothing: [`step_line`] carries it out
            // as its own event.
            Frame::Ignored { note } if note == crate::frame::PROCESS_START_NOTE => self.note_new_process(),
            Frame::Stream { parent_tool_use_id, piece, .. } if parent_tool_use_id.is_empty() => self.fold_stream(piece),
            Frame::Stream { .. } | Frame::Ignored { .. } | Frame::PermissionMode { .. } => {}
        }
    }

    /// Fold one streamed event: a message start opens the turn (so the view
    /// is "working" from the first byte, not the first complete block), and a
    /// text block's deltas grow a streaming block.
    fn fold_stream(&mut self, piece: &StreamPiece) {
        match piece {
            StreamPiece::MessageStart { message_id } => {
                // A new message numbers its blocks from 0 again.
                self.streaming_tools.clear();
                let _ = self.assistant_turn_id(message_id);
            }
            StreamPiece::TextStart { index } => {
                let Some(turn_id) = self.assistant_turn.clone() else { return };
                self.stream_seq += 1;
                let key = format!("stream-text-{}", self.stream_seq);
                self.builder.add(&turn_id, Some(&key), Block::Text { text: String::new(), streaming: true });
                self.streaming.push(StreamingText { turn_id, key, index: *index });
            }
            StreamPiece::TextDelta { index, text } => {
                let Some(held) = self.streaming.iter().rev().find(|held| held.index == *index) else { return };
                self.builder.append(&held.key, transcript_core::builder::Stream::Text, text);
            }
            // docs/90 7.7: a tool call's card is up from its block's
            // start — before its input has streamed (a long Write streams for
            // 30 s and more) — and grows with it; the complete block then
            // replaces it in place. Calls drawn as something else (the todo
            // card, questions, the plan card) wait for their complete block.
            StreamPiece::ToolStart { index, id, name } => {
                let Some(turn_id) = self.assistant_turn.clone() else { return };
                if is_todo_tool(name) || name == ASK_TOOL || name == PLAN_TOOL || self.tools.contains_key(id) {
                    return;
                }
                self.add_tool_site(&turn_id, id, name, &serde_json::json!({}));
                self.streaming_tools.push(StreamingTool {
                    index: *index,
                    id: id.clone(),
                    name: name.clone(),
                    json: String::new(),
                    shown: (0, 0),
                });
            }
            StreamPiece::ToolInputDelta { index, partial_json } => {
                let Some(held) = self.streaming_tools.iter_mut().rev().find(|held| held.index == *index) else { return };
                held.json.push_str(partial_json);
                let (fields, open) = partial_input(&held.json);
                let lines = streamed_lines(&held.name, &fields, open.as_ref());
                if (fields.len(), lines) == held.shown {
                    return;
                }
                held.shown = (fields.len(), lines);
                let (id, name) = (held.id.clone(), held.name.clone());
                let mut block = tool_card(&id, &name, &serde_json::Value::Object(fields)).block;
                if let Block::ToolCall { diff_stat, .. } = &mut block {
                    if lines > 0 {
                        *diff_stat = Some(aui_protocol::DiffStat { added: lines as u64, removed: 0, files: 1 });
                    }
                }
                // A call parked behind an ask reads as it was drawn.
                if self.held.contains(&id) || self.tool_approvals.contains_key(&id) {
                    return;
                }
                self.builder.update(&tool_key(&id), block);
            }
            StreamPiece::Other => {}
        }
    }

    /// End every streamed text block as written: the turn ended (a result, a
    /// Stop, the next prompt) before its complete block arrived.
    fn settle_streaming(&mut self) {
        self.streaming_tools.clear();
        for held in std::mem::take(&mut self.streaming) {
            self.builder.modify(&held.key, |block| {
                if let Block::Text { streaming, .. } = block {
                    *streaming = false;
                }
            });
        }
    }

    /// Resolve a main-thread assistant message to the open turn, or use
    /// its message id to key a turn consistently across live and replay.
    /// A repeat addresses its existing turn without reopening it.
    fn assistant_turn_id(&mut self, message_id: &str) -> String {
        if let Some(open) = self.assistant_turn.clone() {
            return open;
        }
        // A live turn starts now (its rows tick from here); a replayed
        // turn keeps its filed `None`.
        if !self.builder.open_turn(message_id, self.live.then(epoch_ms_now)) {
            return message_id.to_owned();
        }
        self.open.push(message_id.to_owned());
        self.assistant_turn = Some(message_id.to_owned());
        // The line the CLI last echoed is this turn's; with no echo to go
        // by, the oldest line still waiting is.
        let answering = self.answering.clone();
        let waiting = match answering {
            Some(uuid) => self
                .submissions
                .iter_mut()
                .find(|submission| !submission.opened && submission.uuid.as_deref() == Some(uuid.as_str())),
            None => self.submissions.iter_mut().find(|submission| !submission.opened),
        };
        if let Some(waiting) = waiting {
            waiting.opened = true;
            // A steer's turn names no ack.
            if let Some(accepted) = waiting.accepted.clone() {
                self.turn_aliases.push((accepted, message_id.to_owned()));
            }
        }
        message_id.to_owned()
    }

    /// B12: resolve the open thinking block (if any) against `at_ms`:
    /// the gap between the thinking line and this frame, from the lines'
    /// own timestamps when both carry them, or the arrival clock when
    /// neither does (the live path). B12fix: a half-known pair falls back
    /// to the wall clock rather than a frozen zero — mixed clocks never
    /// meet, so the arrival clock is the only honest span left.
    /// Zero-length gaps resolve to nothing — the card keeps its zero
    /// honestly.
    fn resolve_open_thinking(&mut self, at_ms: Option<u64>) {
        let Some(site) = self.thinking_pending.take() else { return };
        let elapsed = match (site.start_ms, at_ms) {
            (Some(start), Some(end)) => end.saturating_sub(start),
            _ => wall_ms_since(site.start_instant),
        };
        if elapsed == 0 {
            return;
        }
        self.builder.modify(THINKING_KEY, |block| {
            if let Block::Thinking { elapsed_ms, .. } = block {
                *elapsed_ms = elapsed;
            }
        });
    }

    fn apply_blocks(&mut self, turn_id: &str, blocks: &[ContentBlock], at_ms: Option<u64>) {
        for block in blocks.iter() {
            match block {
                // An empty thinking block is the redacted kind: the child
                // billed the thought (its signature) without uttering it.
                // Carding it renders an empty "Thought for 0.0 s" shell, so
                // it folds to nothing — the billed count still reaches the
                // footer through `reasoning_tokens`.
                ContentBlock::Thinking { text } if text.trim().is_empty() => {}
                ContentBlock::Thinking { text } => {
                    // B12: the duration lands on the next frame
                    // (`resolve_open_thinking`); the card opens at zero and
                    // is corrected in place, so no text is ever re-emitted.
                    // A second thinking block in one frame first resolves
                    // the first against this frame's own clock.
                    if self.thinking_pending.as_ref().is_some_and(|site| site.turn_id == turn_id) {
                        self.resolve_open_thinking(at_ms);
                    }
                    let key = self.thinking_pending.is_none().then(|| {
                        self.thinking_pending = Some(ThinkingSite {
                            turn_id: turn_id.to_owned(),
                            start_ms: at_ms,
                            start_instant: Instant::now(),
                        });
                        THINKING_KEY
                    });
                    let thinking =
                        Block::Thinking { text: text.clone(), elapsed_ms: 0, summary: None, state: ThinkingState::Done };
                    self.builder.add(turn_id, key, thinking);
                }
                ContentBlock::Text { text } => {
                    // The complete block replaces the one streamed for it
                    // (never both: the answer is rendered once).
                    if let Some(at) = self.streaming.iter().position(|held| held.turn_id == turn_id) {
                        let held = self.streaming.remove(at);
                        self.builder.update(&held.key, Block::Text { text: text.clone(), streaming: false });
                    } else {
                        self.builder.add(turn_id, None, Block::Text { text: text.clone(), streaming: false });
                    }
                }
                ContentBlock::ToolUse { id, name, input } => {
                    if is_todo_tool(name) {
                        // The agent's task list, not a tool card: one card
                        // per turn, refined by every call (see
                        // `apply_todo_call`). Never a `ToolSite`, so its
                        // result routes to the card, not to a card update.
                        self.todo_tool_ids.insert(id.clone());
                        self.apply_todo_call(turn_id, id, name, input);
                    } else if name == ASK_TOOL {
                        // The live question cards say it (see `apply_ask`).
                        self.ask_tool_uses.insert(id.clone(), (turn_id.to_owned(), input.clone()));
                    } else if name == PLAN_TOOL {
                        // The plan card says it (see `apply_plan_request`):
                        // no tool row beside it.
                        self.plan_tool_uses.insert(id.clone(), (turn_id.to_owned(), input.clone()));
                    } else {
                        self.add_tool_site(turn_id, id, name, input);
                    }
                }
                ContentBlock::Other { .. } => {}
            }
        }
    }

    /// One tool card appended to `turn_id`, filed under its id, with what
    /// it was.
    ///
    /// docs/90 7.7: a card already up for this id (drawn when its input
    /// began to stream) is replaced in place, keeping when it started.
    fn add_tool_site(&mut self, turn_id: &str, id: &str, name: &str, input: &serde_json::Value) {
        let card = tool_card(id, name, input);
        if card.kind == ToolKind::SubAgent {
            self.agents.entry(id.to_owned()).or_insert_with(|| AgentCard {
                status: ToolStatus::Running,
                blocks: Vec::new(),
                nested_tools: HashMap::new(),
                flushed: false,
                refreshed: None,
                background: false,
            });
        }
        let started = self.tools.get(id).map_or_else(Instant::now, |site| site.started);
        self.tools.insert(id.to_owned(), ToolSite {
            kind: card.kind,
            verbs: card.verbs,
            target: card.target,
            name: name.to_owned(),
            params: card.params,
            started,
        });
        self.streaming_tools.retain(|held| held.id != id);
        if !self.builder.update(&tool_key(id), card.block.clone()) {
            self.builder.add(turn_id, Some(&tool_key(id)), card.block);
        }
        // docs/90 7.12: the call's own ask came before its complete
        // block (the CLI asks from its streaming executor while the message
        // is still open): it is waiting on the person, never "live".
        let own_ask = self.tool_approvals.get(id).is_some_and(|request| self.pending.iter().any(|queued| &queued.request_id == request));
        if own_ask {
            if let Some(block) = self.tools.get(id).and_then(|site| gated_tool_block(id, site, ToolStatus::Pending)) {
                self.builder.update(&tool_key(id), block);
            }
            return;
        }
        // A call arriving while an ask is parked queues behind it.
        if !self.pending.is_empty() && self.reads_running(id) {
            self.hold(id);
        }
    }

    /// The session's model from stored history: the last stored
    /// `assistant` line's `message.model`, in file order. `None` when no
    /// stored line carried one — a stream-only fold, or a history of
    /// user turns alone.
    pub fn stored_model(&self) -> Option<&str> {
        self.stored_model.as_deref()
    }

    /// Finish every open turn with its stored footer (or a default one),
    /// oldest first.
    fn finish_open_turns(&mut self) {
        self.settle_streaming();
        self.assistant_turn = None;
        for turn_id in std::mem::take(&mut self.open) {
            let meta = self.stored_meta.remove(&turn_id).unwrap_or_default();
            self.builder.finish_turn(&turn_id, meta);
        }
    }

    /// Close every still-open turn with its stored footer, oldest first.
    /// STORED-HISTORY ONLY: the adapter calls this once on the throwaway
    /// fold that replayed the stored file, never on the live fold — a
    /// live turn is still running, and finishing it here would settle the
    /// stop button mid-turn. A turn with no stored footer still closes
    /// (with a default meta) so a reopened view never shows a stuck
    /// "working" indicator for a turn that settled before the restart.
    pub fn finish_stored_turns(&mut self) -> Vec<Delta> {
        self.flush_agents();
        self.finish_open_turns();
        // docs/90 7.10: a history that ends on an ask nothing
        // answered was cut off — the CLI writes a reply only once it
        // completes, so a quit mid-stream leaves just the ask. Say so.
        if let Some(Turn::User { id, .. }) = self.builder.session().turns.last() {
            let key = format!("unanswered-{id}");
            self.builder.open_turn(&key, None);
            let marker = Block::Marker { kind: MarkerKind::TurnCancelled, text: provider::facts::QUIT_TEXT.to_owned() };
            self.builder.add(&key, None, marker);
            self.builder.finish_turn(&key, TurnMeta::default());
        }
        self.builder.take()
    }

    /// Whether a turn is open (a submission answered and not yet settled
    /// by its `result`): what Stop waits on.
    pub fn has_live_turn(&self) -> bool {
        !self.open.is_empty()
    }

    /// A child process started: its `total_cost_usd` counts from zero.
    pub fn note_new_process(&mut self) {
        self.cost_baseline = 0.0;
    }

    /// Stop asked the child to interrupt: the result that ends the turn is
    /// read as interrupted ([`step_line`]).
    pub fn note_stopping(&mut self) {
        self.stopping = true;
    }

    pub(crate) fn last_idle_stop(&self) -> u64 {
        self.last_idle_stop
    }

    pub(crate) fn request_stop(&mut self, turn: Option<&str>) -> Option<u64> {
        if turn.is_some_and(|turn| !self.open.iter().any(|open| open == turn)) {
            return None;
        }
        self.stop_sequence += 1;
        if !self.turn_open() {
            self.last_idle_stop = self.stop_sequence;
            return None;
        }
        self.note_stopping();
        Some(self.stop_sequence)
    }

    pub(crate) fn stopping_at(&self, sequence: u64) -> bool {
        self.stopping && self.stop_sequence == sequence
    }

    /// The child withdrew `request_id` (`control_cancel_request`): it is no
    /// longer answerable, and its card reads "Not run — Turn stopped" when
    /// the person's Stop is why, as on the other providers.
    fn withdraw_ask(&mut self, request_id: &str) {
        self.pending.retain(|request| request.request_id != request_id);
        self.pending_unknown.retain(|request| request.request_id != request_id);
        let reason = self.stopping.then(|| "Turn stopped".to_owned());
        self.resolve_approval_card(request_id, ApprovalState::Cancelled { reason });
        self.settle_asks(|ask| ask.request.request_id == request_id);
        self.release_held();
    }

    /// Settle the question cards of every ask `which` names as not answered:
    /// nothing waits on their answer any more. One already answered keeps its
    /// answer.
    fn settle_asks(&mut self, which: impl Fn(&AskPrompt) -> bool) {
        let (over, waiting): (Vec<AskPrompt>, Vec<AskPrompt>) = std::mem::take(&mut self.asks).into_iter().partition(which);
        self.asks = waiting;
        for ask in over {
            for (index, question) in ask.questions.iter().enumerate().filter(|(index, _)| !ask.answers.contains_key(index)) {
                let answer = aui_protocol::Answer { selected: Vec::new(), other: Some(provider::facts::QUESTION_STOPPED_TEXT.to_owned()) };
                let card = ask_block(&ask.request.request_id, index, question, Some(answer));
                self.builder.question_answered(&ask_block_id(&ask.request.request_id, index), card);
            }
        }
    }

    /// Settle every question and carded approval nobody can answer any more: denied
    /// where the person denied it, else "Not run — `why`" (never a refusal
    /// the person did not make) — and, with `card_turn`, close the story
    /// with an error card naming `reason` there. The answerable
    /// queues empty: a late decision must find nothing to answer.
    fn abandon_asks(&mut self, why: &str, card_turn: Option<&str>, reason: &str) {
        self.settle_asks(|_| true);
        let settled = self.builder.open_approvals().to_vec();
        let denied = &self.denied;
        self.builder.abandon_approvals(|id| {
            approval::abandoned(denied.contains(id), why)
        });
        if let Some(turn) = card_turn {
            self.builder.child_lost(turn, crate::registry::DESCRIPTOR.label, reason);
        }
        for request_id in settled {
            self.approval_started.remove(&request_id);
            self.tool_approvals.retain(|_, held| held != &request_id);
        }
        self.pending.clear();
        self.pending_unknown.clear();
    }

    /// A relaunch replaced the child: the asks the old
    /// one raised can never be answered on the new one, so they leave the
    /// answerable queue and their cards settle "Not run — Claude Code
    /// restarted" (denied when the person denied them). Without this a
    /// late decision was written to the new child under the old id.
    pub fn drop_pending_asks(&mut self) -> Vec<Delta> {
        self.abandon_asks("Claude Code restarted", None, "");
        self.builder.take()
    }

    /// Stop's fallback: the child is being ended on purpose,
    /// so every open turn closes as the person's own stop — open approval
    /// cards settle "Stopped" (denied only when denied), no error card —
    /// and the ids of the turns it closed come back for their
    /// `TurnSettled { Interrupted }`.
    pub fn interrupt_live_turns(&mut self) -> (Vec<Delta>, Vec<String>) {
        self.stopping = false;
        self.forget_submissions();
        self.resolve_open_thinking(None);
        self.flush_agents();
        self.abandon_asks("Stopped", None, "");
        if let Some(turn_id) = self.assistant_turn.clone().or_else(|| self.open.last().cloned()) {
            self.mark_stopped(&turn_id);
        }
        let stopped = self.open.clone();
        self.finish_open_turns();
        (self.builder.take(), stopped)
    }

    /// Close every live turn the child left open when its stream ended:
    /// the child is gone, so no `result` will ever settle them. Each open
    /// approval card settles cancelled ("Not run — Claude Code stopped";
    /// denied only when the person denied it) and leaves the answerable queue —
    /// nothing is left to answer it — and the newest open turn carries one
    /// error block naming `reason`, then every open
    /// turn finishes. Nothing open means nothing to say: an idle child
    /// that exits needs no card. LIVE-STREAM ONLY: the pump calls this
    /// once, at end of stream.
    pub fn abandon_live_turns(&mut self, reason: &str) -> Vec<Delta> {
        // The child that would have answered the waiting submissions is
        // gone: none of them will ever open a turn on it.
        self.forget_submissions();
        // Its background agents went with it.
        let mut at_work: Vec<String> = self.agents.iter().filter(|(_, card)| card.status == ToolStatus::Running).map(|(id, _)| id.clone()).collect();
        at_work.sort();
        for id in at_work {
            let Some(site) = self.tools.get(&id).cloned() else { continue };
            self.apply_agent_result(&id, &site, ToolStatus::Cancelled);
        }
        if self.open.is_empty() {
            // No turn to card, but nothing the dead child asked survives
            // it either: a late decision must find nothing to answer.
            self.settle_asks(|_| true);
            self.pending.clear();
            self.pending_unknown.clear();
            return self.builder.take();
        }
        self.resolve_open_thinking(None);
        self.flush_agents();
        let card_turn = self.assistant_turn.clone().or_else(|| self.open.last().cloned());
        self.abandon_asks("Claude Code stopped", card_turn.as_deref(), reason);
        self.finish_open_turns();
        self.builder.take()
    }

    /// Remember the bubble text for a submit carrying `display_text`.
    /// An empty display, or one identical to the input, records nothing,
    /// so the typed text renders as before.
    pub fn record_display_text(&mut self, full_text: &str, display: &str) {
        if display.is_empty() || display == full_text {
            return;
        }
        if full_text.len() > 131_072 || self.display_by_text.len() >= 64 {
            return;
        }
        self.display_by_text.insert(full_text.to_owned(), display.to_owned());
    }

    /// The submit display map, for seeding a fresh fold that replays
    /// stored history in place of this one.
    pub fn display_overrides(&self) -> HashMap<String, String> {
        self.display_by_text.clone()
    }

    /// Seed the submit display map on a fresh fold before it replays
    /// stored history.
    pub fn set_display_overrides(&mut self, overrides: HashMap<String, String>) {
        for (full, display) in overrides {
            self.record_display_text(&full, &display);
        }
    }

    /// Pre-mark one echo uuid as already rendered, without rendering it:
    /// the resume path. History the adapter already showed carries the
    /// same uuids the resumed child's stream repeats (proven live by
    /// `resume-replay.jsonl`: every stored user entry shares its echo's
    /// uuid), so a resumed session seeds these before the stream runs and
    /// each user turn bubbles exactly once — history plus the new turn.
    /// An empty uuid marks nothing: it could never match an echo.
    pub fn mark_user_echo_seen(&mut self, uuid: &str) {
        if !uuid.is_empty() {
            self.suppressed_echoes.insert(uuid.to_owned());
        }
    }

    /// The person's own bubble for a line about to go to an idle child,
    /// drawn on the submit rather than on the CLI's echo of it: a child
    /// that dies before echoing (it exited on launch, say) still leaves
    /// what was sent on screen. The echo that follows repeats `uuid` and
    /// adds nothing. Only when nothing is open or waiting — a line queued
    /// behind a running turn bubbles on its echo as before, since drawing
    /// it now would close the turn still running. Call it before
    /// [`Self::note_submission_line`]; [`Self::retract_submitted_user_turn`]
    /// undoes it for a line that never reached the child.
    pub fn submitted_user_turn(&mut self, uuid: &str, text: &str, images: &[crate::frame::UserImage]) -> Vec<Delta> {
        if self.submissions.is_empty() && self.open.is_empty() && self.assistant_turn.is_none() {
            self.apply_user_text(uuid, text, images);
        }
        self.builder.take()
    }

    /// Undo [`Self::submitted_user_turn`] for a line the child never got:
    /// the bubble leaves the transcript, and the uuid may bubble again.
    /// Nothing drawn, nothing to undo.
    pub fn retract_submitted_user_turn(&mut self, uuid: &str) -> Vec<Delta> {
        self.builder.remove_turn(uuid);
        self.builder.take()
    }

    /// The echoed prompt (`--replay-user-messages`) as the person's own
    /// turn: the bubble the pre-replay CLI never sent. Exactly once per
    /// echo uuid — a replayed fixture must not mint the bubble twice.
    fn apply_user_text(&mut self, uuid: &str, text: &str, images: &[crate::frame::UserImage]) {
        // Only a fresh prompt closes the previous reply. A repeated echo
        // must leave that reply streaming and its Stop marker alone.
        if uuid.is_empty() || self.suppressed_echoes.contains(uuid) || self.builder.has_turn(uuid) {
            return;
        }
        self.stop_marked = None;
        // The echo carries the whole submitted input; a submit that
        // recorded `display_text` shows the short text instead. The uuid
        // join wins (it names the replayed message exactly); the full
        // text is the fallback, and its hit teaches the uuid map so a
        // later replay keyed by uuid alone still shows the short text.
        let bubble = self.display_by_uuid.get(uuid).cloned().or_else(|| self.display_by_text.get(text).cloned());
        if let Some(display) = &bubble {
            self.display_by_uuid.insert(uuid.to_owned(), display.clone());
        }
        let bubble = bubble.unwrap_or_else(|| text.to_owned());
        // A fresh prompt ends the previous turn when one is still open.
        // Live that turn already closed on its `result` frame, so this is
        // a no-op; stored history carries no `result` frame, so the echo
        // is the only boundary between two replayed turns — without it a
        // reopen stacks the whole session into one turn (one footer, one
        // ledger row for many turns, keyed wrong). The stored footer
        // closes it, so a reopened view settles instead of hanging.
        self.settle_streaming();
        if let Some(turn_id) = self.assistant_turn.take() {
            self.open.retain(|open| open != &turn_id);
            let meta = self.stored_meta.remove(&turn_id).unwrap_or_default();
            self.builder.finish_turn(&turn_id, meta);
        }
        let attachments = images
            .iter()
            .enumerate()
            .map(|(index, image)| Attachment {
                name: format!("image-{}", index + 1),
                kind: AttachmentKind::Image,
                size_bytes: Some(image.data_len as u64),
                meta: Some(image.media_type.clone()),
                state: UploadState::Ready,
                path: None,
                quote_of: None,
            })
            .collect();
        self.builder.push(Delta::TurnStarted {
            turn: Turn::User { id: uuid.to_owned(), text: bubble, attachments, mentions: Vec::new(), timestamp: None },
        });
    }

    /// Complete one tool card from its result, settling the linked approval
    /// card alongside it: a tool that ran and answered was allowed, full
    /// stop — including when it then failed, which settles allowed with a
    /// nonzero exit rather than leaving the card pending forever. An error
    /// result settles provisionally only: allowed-but-failed and denied
    /// look identical here, and the turn's `permission_denials` still
    /// corrects a denial to `Denied` below (the join is kept for exactly
    /// that correction).
    fn apply_result(&mut self, result: &ToolResult) {
        if self.todo_tool_ids.contains(&result.tool_use_id) {
            return self.apply_todo_result(result);
        }
        if let Some((turn_id, input)) = self.ask_tool_uses.remove(&result.tool_use_id) {
            if self.carded_asks.remove(&result.tool_use_id) {
                return;
            }
            // No live cards (a stored history): the questions as they were
            // answered, skipped or stopped.
            let questions = ask_questions(&input);
            if !questions.is_empty() {
                let answers = stored_answers(&questions, result);
                for (index, (question, answer)) in questions.iter().zip(answers).enumerate() {
                    let id = ask_block_id(&result.tool_use_id, index);
                    self.builder.question_raised(&turn_id, &id, ask_block(&result.tool_use_id, index, question, Some(answer)));
                }
                return;
            }
            self.add_tool_site(&turn_id, &result.tool_use_id, ASK_TOOL, &input);
            return self.apply_result(result);
        }
        if let Some((turn_id, input)) = self.plan_tool_uses.remove(&result.tool_use_id) {
            // Allowed, the CLI left plan mode and runs the plan; denied
            // (Refine or Reject), it plans again.
            let state = if result.is_error { PlanState::Rejected } else { PlanState::Accepted };
            match self.carded_plans.remove(&result.tool_use_id) {
                Some(request_id) => {
                    self.builder.update(&plan_card_key(&request_id), plan_block(&request_id, &input, state));
                }
                // No live card (a stored history): the plan as it was decided.
                None => {
                    let id = format!("plan-{}", result.tool_use_id);
                    self.builder.add(&turn_id, Some(&plan_card_key(&id)), plan_block(&id, &input, state));
                }
            }
            return;
        }
        let Some(site) = self.tools.get(&result.tool_use_id).cloned() else { return };
        let status = if result.is_error { ToolStatus::Error } else { ToolStatus::Success };
        if site.kind == ToolKind::SubAgent {
            // docs/90 an agent started in the background answers at
            // once that it runs; it is done when the CLI says it ended. A
            // stored history never says so: its answer ends the card.
            let launched = result.detail.as_ref().and_then(|detail| detail.get("status")).and_then(serde_json::Value::as_str) == Some("async_launched");
            if self.live && launched {
                if let Some(card) = self.agents.get_mut(&result.tool_use_id) {
                    card.background = true;
                }
                return;
            }
            return self.apply_agent_result(&result.tool_use_id, &site, status);
        }
        let block = finish_tool_block(
            &site.kind,
            site.verbs,
            &site.target,
            &site.name,
            &site.params,
            &result.tool_use_id,
            result,
        );
        // Live, the card carries how long the call took, measured from
        // its `tool_use`; a replay keeps the filed block as is. A
        // result-carried duration (terminal runs) always wins — the wall
        // gap only fills an unset one.
        let block = if self.live { with_tool_duration(block, wall_ms_since(site.started)) } else { block };
        self.builder.update(&tool_key(&result.tool_use_id), block);
        self.settle_gated(&site.kind, result);
        self.held.retain(|held| held != &result.tool_use_id);
        self.release_held();
    }

    /// Settle the approval that gated the call `result` answers, if one did:
    /// the main thread's calls and a sub-agent's alike.
    fn settle_gated(&mut self, kind: &ToolKind, result: &ToolResult) {
        let Some(request_id) = self.tool_approvals.get(&result.tool_use_id).cloned() else { return };
        let exit_code = match kind {
            ToolKind::Shell => parse_exit_code(&result.text).unwrap_or(i32::from(result.is_error)),
            _ => i32::from(result.is_error),
        };
        let duration_ms = self.approval_duration_ms(&request_id);
        let state = match self.for_session.contains(&request_id) {
            true => ApprovalState::AllowedForSession { exit_code, duration_ms },
            false => ApprovalState::AllowedOnce { exit_code, duration_ms },
        };
        if result.is_error && self.denied.contains(&request_id) {
            self.resolve_approval_card(&request_id, ApprovalState::Denied);
        } else if result.is_error {
            self.update_approval_state(&request_id, state);
        } else {
            self.resolve_approval_card(&request_id, state);
        }
    }

    /// The person's press reached Claude Code: an allowed card's buttons go
    /// now, not when the command ends, so a second press cannot find the
    /// request gone and read "withdrew it". A refusal reads Denied at
    /// its own result. The deltas to emit.
    pub fn pressed(&mut self, request_id: &str, choice: &str) -> Vec<Delta> {
        // Its result may have beaten this: only a card still waiting moves.
        let waiting = matches!(
            self.builder.block(&transcript_core::builder::approval_key(request_id)),
            Some(Block::Approval { state: ApprovalState::Pending, .. })
        );
        if choice != "deny" && waiting {
            self.builder.approval_restated(request_id, ApprovalState::Approving);
        }
        self.builder.take()
    }

    /// Whether `request` gates a call of a background sub-agent, which goes
    /// on waiting for the answer after the turn that launched it has ended.
    fn outlives_turn(&self, request: &ApprovalRequest) -> bool {
        self.agents.values().any(|card| {
            card.background && card.status == ToolStatus::Running && card.nested_tools.contains_key(&request.tool_use_id)
        })
    }

    /// Refine the turn's todo card from one TaskCreate/TaskUpdate/TodoWrite
    /// call: the first call opens the card, every later call rewrites it
    /// wholesale in place.
    ///
    /// The card spans the CLI turn's many assistant messages: one card per
    /// turn, refined by every call (an update to an earlier turn's card is
    /// exactly how tool results already address older cards). A new CLI
    /// turn has no open turns left — its first call always opens a fresh
    /// card.
    fn apply_todo_call(&mut self, turn_id: &str, tool_id: &str, name: &str, input: &serde_json::Value) {
        // The card to refine: this turn's own, else any card on a
        // still-open turn. `None` means no card is open anywhere — this
        // call opens one.
        let key = if self.todos.contains_key(turn_id) {
            Some(turn_id.to_owned())
        } else {
            self.todos.keys().find(|card| self.open.iter().any(|turn| &turn == card)).cloned()
        };
        let is_new = key.is_none();
        let key = key.unwrap_or_else(|| turn_id.to_owned());
        let items = self.todos.entry(key.clone()).or_default();
        apply_todo_input(items, tool_id, name, input);
        let block = todo_block(items);
        if is_new {
            self.builder.add(&key, Some(&todo_key(&key)), block);
        } else {
            self.builder.update(&todo_key(&key), block);
        }
    }

    /// Refine the turn's todo card from one todo-call result: TaskCreate
    /// names the task's real id, TaskUpdate moves its state. A result for
    /// a call the fold never saw refines nothing.
    fn apply_todo_result(&mut self, result: &ToolResult) {
        let detail = result.detail.as_ref();
        // The card this call belongs to: the one still holding its
        // provisional tool-use key, or the one already holding its task id.
        let str_at = |value: Option<&serde_json::Value>| value.and_then(serde_json::Value::as_str).map(str::to_owned);
        let task_id = str_at(detail.and_then(|detail| detail.get("task")).and_then(|task| task.get("id")))
            .or_else(|| str_at(detail.and_then(|detail| detail.get("taskId"))))
            .or_else(|| task_number_from(&result.text).map(str::to_owned));
        let change = str_at(detail.and_then(|detail| detail.get("statusChange")).and_then(|change| change.get("to")));
        let mut found = None;
        for (turn_id, items) in self.todos.iter_mut() {
            if let Some(entry) = items.iter_mut().find(|entry| Some(entry.key.as_str()) == task_id.as_deref()) {
                if let Some(change) = &change {
                    entry.state = todo_state(change);
                }
                found = Some(turn_id.clone());
                break;
            }
            // A creation result whose provisional key is still the
            // `tool_use` id: claim it for this task id.
            if let Some(entry) = items.iter_mut().find(|entry| entry.key == result.tool_use_id) {
                if let Some(id) = task_id.clone() {
                    entry.key = id;
                }
                found = Some(turn_id.clone());
                break;
            }
        }
        let Some(turn_id) = found else { return };
        let block = todo_block(&self.todos[&turn_id]);
        self.builder.update(&todo_key(&turn_id), block);
    }

    /// Buffer one sub-agent message's blocks into its `Agent` card: no
    /// deltas here — a live fold redraws the card after the frame
    /// ([`Self::refresh_agents`]); a replay draws it when the agent answers,
    /// or at turn end when the agent is still running async.
    fn apply_subagent_blocks(&mut self, agent_id: &str, blocks: &[ContentBlock]) {
        // Frames out of order (or a fixture starting mid-agent): a buffer
        // so the blocks land somewhere owned.
        let card = self.agents.entry(agent_id.to_owned()).or_insert_with(|| AgentCard {
            status: ToolStatus::Running,
            blocks: Vec::new(),
            nested_tools: HashMap::new(),
            flushed: false,
            refreshed: None,
            background: false,
        });
        for block in blocks {
            match block {
                // Redacted thinking stays out of the nested card too: an
                // empty trace with a spinner is noise wherever it renders.
                ContentBlock::Thinking { text } if text.trim().is_empty() => {}
                ContentBlock::Thinking { text } => card.blocks.push(Block::Thinking {
                    text: text.clone(),
                    elapsed_ms: 0,
                    summary: None,
                    state: ThinkingState::Done,
                }),
                ContentBlock::Text { text } => card.blocks.push(Block::Text { text: text.clone(), streaming: false }),
                ContentBlock::ToolUse { id, name, input } => {
                    let site = tool_card(id, name, input);
                    card.nested_tools.insert(id.clone(), NestedSite {
                        index: card.blocks.len(),
                        kind: site.kind,
                        verbs: site.verbs,
                        target: site.target,
                        name: name.clone(),
                        params: site.params,
                    });
                    card.blocks.push(site.block);
                }
                ContentBlock::Other { .. } => {}
            }
        }
        card.flushed = false;
    }

    /// Complete one nested tool card inside its `Agent` card's buffer. An
    /// id the buffer never saw completes nothing — it is not promoted to
    /// the main transcript, or a stray id would forge a card there.
    fn apply_nested_result(&mut self, agent_id: &str, result: &ToolResult) {
        let kind = self.agents.get(agent_id).and_then(|card| card.nested_tools.get(&result.tool_use_id)).map(|site| site.kind.clone());
        self.settle_gated(&kind.unwrap_or(ToolKind::Shell), result);
        let Some(card) = self.agents.get_mut(agent_id) else { return };
        let Some(site) = card.nested_tools.get(&result.tool_use_id) else { return };
        let block = finish_tool_block(
            &site.kind,
            site.verbs,
            &site.target,
            &site.name,
            &site.params,
            &result.tool_use_id,
            result,
        );
        if let Some(slot) = card.blocks.get_mut(site.index) {
            *slot = block;
        }
        card.flushed = false;
    }

    /// Complete the `Agent` card with its buffered nested transcript: one
    /// nested assistant turn carrying every block the sub-agent produced.
    /// Marks the buffer flushed, so the turn-end pass leaves it alone.
    fn apply_agent_result(&mut self, tool_id: &str, site: &ToolSite, status: ToolStatus) {
        let Some(card) = self.agents.get_mut(tool_id) else { return };
        card.status = status;
        card.flushed = true;
        let block = agent_block(tool_id, site, status, &card.blocks);
        self.builder.update(&tool_key(tool_id), block);
    }

    /// Flush every unflushed non-empty agent buffer into its card, ahead
    /// of the turn finish: the async agent outlives the turn, and without
    /// this its buffered work would never render.
    fn flush_agents(&mut self) {
        for (id, card) in self.agents.iter_mut() {
            if card.flushed || card.blocks.is_empty() {
                continue;
            }
            card.flushed = true;
            if let Some(site) = self.tools.get(id) {
                self.builder.update(&tool_key(id), agent_block(id, site, card.status, &card.blocks));
            }
        }
    }

    /// docs/90 7.5: Claude's native plan mode ends by asking to run
    /// `ExitPlanMode`. That ask is Baaz's plan card — the plan's steps with
    /// Accept / Refine / Reject — not a generic "Use ExitPlanMode?" card:
    /// the card's id is the request's, so the app answers it as this
    /// approval (Accept allows it and the CLI leaves plan mode; Refine and
    /// Reject deny it with the person's note). It waits like any other ask
    /// (pending, the app's tap); the tool's result settles it.
    fn apply_plan_request(&mut self, request: &ApprovalRequest) {
        if !self.pending.iter().any(|queued| queued.request_id == request.request_id) {
            self.pending.push(request.clone());
        }
        if self.carded_plans.values().any(|carded| carded == &request.request_id) {
            return;
        }
        let turn_id = self.control_turn(&request.request_id);
        // The call's own input when it arrived first, else the request's.
        let input = match self.plan_tool_uses.get(&request.tool_use_id) {
            Some((_, input)) => input.clone(),
            None => {
                self.plan_tool_uses.insert(request.tool_use_id.clone(), (turn_id.clone(), request.input.clone()));
                request.input.clone()
            }
        };
        self.carded_plans.insert(request.tool_use_id.clone(), request.request_id.clone());
        self.builder.add(&turn_id, Some(&plan_card_key(&request.request_id)), plan_block(&request.request_id, &input, PlanState::Proposed));
    }

    /// Queue a `can_use_tool` request as pending and card it. The card rides
    /// the running turn; with no turn open (a bare control exchange) a turn
    /// keyed by the request itself opens so the card is never dangling.
    ///
    /// A repeat request for an already-carded id cards nothing twice: the
    /// card moves only when the tool's result or the turn's denials
    /// resolve it, never on a re-request.
    fn apply_approval(&mut self, request: &ApprovalRequest) {
        if !self.pending.iter().any(|queued| queued.request_id == request.request_id) {
            self.pending.push(request.clone());
        }
        if self.builder.approval_open(&request.request_id) {
            return;
        }
        let turn_id = self.control_turn(&request.request_id);
        self.builder.approval_raised(&turn_id, approval_card(request, &self.session_cwd));
        if !request.tool_use_id.is_empty() {
            self.tool_approvals.insert(request.tool_use_id.clone(), request.request_id.clone());
        }
        // B12: the ask time for the settled card's real duration.
        // Bounded: a request that never settles must not grow the fold.
        if self.approval_started.len() < 256 {
            self.approval_started.insert(request.request_id.clone(), Instant::now());
        }
        // The gated call has not run: its open card (when the `tool_use`
        // arrived first) drops from Running to Pending, so no spinner ever
        // reads done beside the waiting approval.
        if let Some(block) =
            self.tools.get(&request.tool_use_id).and_then(|site| gated_tool_block(&request.tool_use_id, site, ToolStatus::Pending))
        {
            self.builder.update(&tool_key(&request.tool_use_id), block);
        }
        self.held.retain(|held| held != &request.tool_use_id);
        // Every other call still drawn running waits behind this ask.
        let mut open: Vec<String> = self
            .tools
            .keys()
            .filter(|id| **id != request.tool_use_id && self.reads_running(id))
            .cloned()
            .collect();
        open.sort();
        for id in open {
            self.hold(&id);
        }
    }

    /// Whether the call's card is on the transcript and still reads Running.
    fn reads_running(&self, tool_use_id: &str) -> bool {
        matches!(self.builder.block(&tool_key(tool_use_id)), Some(Block::ToolCall { status: ToolStatus::Running, .. }))
    }

    /// Draw a call that has not asked for itself as waiting behind a parked
    /// ask (see `held`). Kinds with no gated face (a sub-agent, a web
    /// call) keep their own card as is.
    fn hold(&mut self, tool_use_id: &str) {
        if self.tool_approvals.contains_key(tool_use_id) || self.held.iter().any(|held| held == tool_use_id) {
            return;
        }
        let Some(block) = self.tools.get(tool_use_id).and_then(|site| gated_tool_block(tool_use_id, site, ToolStatus::Pending))
        else {
            return;
        };
        self.builder.update(&tool_key(tool_use_id), block);
        self.held.push(tool_use_id.to_owned());
    }

    /// Nothing waits on the person any more: every held call that has not
    /// answered or asked for itself is on its way again (it runs, or its
    /// own ask comes next and draws it waiting once more).
    fn release_held(&mut self) {
        if !self.pending.is_empty() {
            return;
        }
        for id in std::mem::take(&mut self.held) {
            let still_waiting =
                matches!(self.builder.block(&tool_key(&id)), Some(Block::ToolCall { status: ToolStatus::Pending, .. }));
            if !still_waiting || self.tool_approvals.contains_key(&id) {
                continue;
            }
            if let Some(block) = self.tools.get(&id).and_then(|site| gated_tool_block(&id, site, ToolStatus::Running)) {
                self.builder.update(&tool_key(&id), block);
            }
        }
    }

    /// Take a decided request off the answerable queue (when the frames
    /// outran the decision bookkeeping it is still there).
    fn unqueue(&mut self, request_id: &str) {
        self.pending.retain(|queued| queued.request_id != request_id);
    }

    /// Re-face one carded approval without consuming its join: an error
    /// tool result means the command ran and failed, so the card reads
    /// allowed-with-exit-code now — while a later `permission_denials`
    /// can still correct it to denied through the kept join. The request
    /// moves off the answerable queue, so a failed tool is never offered
    /// for a decision; a repeat for an already-settled id is a no-op.
    fn update_approval_state(&mut self, request_id: &str, state: ApprovalState) {
        if self.builder.approval_restated(request_id, state) {
            self.unqueue(request_id);
        }
    }

    /// B12: wall-clock milliseconds since the approval was asked: the
    /// settled card's real duration. Zero when the ask was never timed
    /// (an old replay), never a guess.
    fn approval_duration_ms(&self, request_id: &str) -> u64 {
        self.approval_started.get(request_id).map(|start| wall_ms_since(*start)).unwrap_or(0)
    }

    /// Settle one carded approval to its decided state: the only thing that
    /// ever moves the card after the press. A repeat resolution for an
    /// already-settled id is a no-op.
    fn resolve_approval_card(&mut self, request_id: &str, state: ApprovalState) {
        if !self.builder.approval_resolved(request_id, state) {
            return;
        }
        self.approval_started.remove(request_id);
        self.tool_approvals.retain(|_, held| held != request_id);
        self.unqueue(request_id);
    }

    /// Record an unrecognised control subtype, queue it for an explicit
    /// decision, and card it. The card is the surfacing: without it the
    /// decision would vanish inside the noise. The queue is the handling:
    /// without it no code path could answer the request and the child
    /// would hang.
    fn apply_unknown_control(&mut self, request_id: &str, subtype: &str, raw: &serde_json::Value) {
        if !self.unknown_control.iter().any(|(known, _)| known == request_id) {
            self.unknown_control.push((request_id.to_owned(), subtype.to_owned()));
        }
        if !self.pending_unknown.iter().any(|queued| queued.request_id == request_id) {
            self.pending_unknown.push(UnknownControlRequest {
                request_id: request_id.to_owned(),
                subtype: subtype.to_owned(),
                raw: raw.clone(),
            });
        }
        let turn_id = self.control_turn(request_id);
        let card = Block::Generic {
            kind: format!("control-request:{subtype}"),
            status: "pending".into(),
            text: format!("control_request {request_id} subtype {subtype:?}: {raw}"),
        };
        self.builder.add(&turn_id, None, card);
    }

    /// Card an `AskUserQuestion` call: one question card per question, in the
    /// running turn. A call carrying no questions falls back to the approval
    /// card, so the child is never left waiting on nothing.
    fn apply_ask(&mut self, request: &ApprovalRequest) {
        if self.asks.iter().any(|ask| ask.request.request_id == request.request_id) {
            return;
        }
        let questions = ask_questions(&request.input);
        if questions.is_empty() {
            return self.apply_approval(request);
        }
        let turn_id = self.control_turn(&request.request_id);
        for (index, question) in questions.iter().enumerate() {
            let id = ask_block_id(&request.request_id, index);
            self.builder.question_raised(&turn_id, &id, ask_block(&request.request_id, index, question, None));
        }
        self.carded_asks.insert(request.tool_use_id.clone());
        self.asks.push(AskPrompt { request: request.clone(), questions, answers: BTreeMap::new() });
    }

    /// The question cards still waiting, as `(block id, headline)`.
    pub fn pending_asks(&self) -> Vec<(String, String)> {
        let mut out = Vec::new();
        for ask in &self.asks {
            for (index, question) in ask.questions.iter().enumerate() {
                if !ask.answers.contains_key(&index) {
                    out.push((ask_block_id(&ask.request.request_id, index), question.text.clone()));
                }
            }
        }
        out
    }

    /// Answer one question card. Its card settles now; once every question of
    /// the call has an answer the call's `control_response` comes back to send
    /// (`answers` keyed by question text, several picks joined by ", ", as the
    /// CLI expects). `None` when no waiting card has this id.
    pub fn answer_ask(&mut self, block_id: &str, reply: AskReply) -> Option<AskStep> {
        let (at, index) = self.asks.iter().enumerate().find_map(|(at, ask)| {
            (0..ask.questions.len())
                .find(|index| ask_block_id(&ask.request.request_id, *index) == block_id)
                .map(|index| (at, index))
        })?;
        let ask = &mut self.asks[at];
        let question = ask.questions[index].clone();
        let (text, answer) = match reply {
            AskReply::Picked(labels) => {
                let selected: Vec<usize> =
                    labels.iter().filter_map(|label| question.options.iter().position(|(l, _)| l == label)).collect();
                (labels.join(", "), aui_protocol::Answer { selected, other: None })
            }
            AskReply::Text(words) => (words.clone(), aui_protocol::Answer { selected: Vec::new(), other: Some(words) }),
        };
        ask.answers.insert(index, text);
        let card = ask_block(&ask.request.request_id, index, &question, Some(answer));
        let mut step = AskStep::default();
        if ask.answers.len() == ask.questions.len() {
            let ask = self.asks.remove(at);
            let answers: serde_json::Map<String, serde_json::Value> = ask
                .questions
                .iter()
                .enumerate()
                .map(|(index, question)| {
                    (question.text.clone(), serde_json::Value::String(ask.answers.get(&index).cloned().unwrap_or_default()))
                })
                .collect();
            let mut input = ask.request.input.clone();
            input["answers"] = serde_json::Value::Object(answers);
            step.line = Some(crate::frame::encode_control_allow_with(&ask.request.request_id, input));
        }
        self.builder.question_answered(block_id, card);
        step.deltas = self.builder.take();
        Some(step)
    }

    /// Decline a question card: the whole call is refused with `message`, and
    /// every card of it settles as the person's Skip (an answer with neither a
    /// pick nor words, as Muse settles one).
    pub fn dismiss_ask(&mut self, block_id: &str, message: &str) -> Option<AskStep> {
        let at = self.asks.iter().position(|ask| {
            (0..ask.questions.len()).any(|index| ask_block_id(&ask.request.request_id, index) == block_id)
        })?;
        let ask = self.asks.remove(at);
        for (index, question) in ask.questions.iter().enumerate() {
            let answer = aui_protocol::Answer::default();
            let card = ask_block(&ask.request.request_id, index, question, Some(answer));
            self.builder.question_answered(&ask_block_id(&ask.request.request_id, index), card);
        }
        let line = Some(crate::frame::encode_control_deny(&ask.request.request_id, message));
        Some(AskStep { deltas: self.builder.take(), line })
    }

    /// The turn hosting a control-channel card: the running assistant turn
    /// when one is open, else a fresh turn keyed by `key` so the card lands
    /// somewhere the transcript owns.
    fn control_turn(&mut self, key: &str) -> String {
        if let Some(open) = self.assistant_turn.clone() {
            return open;
        }
        self.open.push(key.to_owned());
        // Live control turns start now, like assistant turns; replays
        // keep `None`.
        self.builder.open_turn(key, self.live.then(epoch_ms_now));
        key.to_owned()
    }

    /// docs/90 7.1: end `turn_id` on the person's Stop row, once.
    fn mark_stopped(&mut self, turn_id: &str) {
        if self.stop_marked.as_deref() == Some(turn_id) {
            return;
        }
        self.settle_streaming();
        self.stop_marked = Some(turn_id.to_owned());
        let marker = Block::Marker { kind: MarkerKind::TurnCancelled, text: provider::facts::STOPPED_TEXT.to_owned() };
        self.builder.add(turn_id, None, marker);
    }
}

/// The key prefix of a turn that is a compaction Baaz asked for. The app knows a compaction by its content (a lone
/// `ContextCompacted` marker), not by this key.
pub const COMPACTION_TURN_PREFIX: &str = "compaction-";

/// The one row a compaction shows ([`provider::facts::compaction_text`]).
pub fn compaction_text(pre_tokens: u64, post_tokens: Option<u64>) -> String {
    provider::facts::compaction_text(pre_tokens, post_tokens)
}

/// Claude Code's question tool.
pub const ASK_TOOL: &str = "AskUserQuestion";

/// Claude Code's tool for leaving its own plan mode (docs/90 7.5).
pub const PLAN_TOOL: &str = "ExitPlanMode";

fn plan_card_key(id: &str) -> String {
    format!("plan:{id}")
}

/// The plan an `ExitPlanMode` call proposes: its `plan` text, else the
/// plan file its input names (any `.md` path it carries), read as written.
pub fn exit_plan_text(input: &serde_json::Value) -> String {
    if let Some(plan) = input.get("plan").and_then(serde_json::Value::as_str).filter(|plan| !plan.trim().is_empty()) {
        return plan.to_owned();
    }
    input
        .as_object()
        .into_iter()
        .flat_map(|fields| fields.values())
        .filter_map(serde_json::Value::as_str)
        .filter(|value| value.ends_with(".md"))
        .find_map(|path| std::fs::read_to_string(path).ok())
        .unwrap_or_default()
}

/// The plan card for an `ExitPlanMode` call: its steps, read the way every
/// plan is ([`provider::plan::steps`]).
fn plan_block(id: &str, input: &serde_json::Value, state: PlanState) -> Block {
    let (items, sections) = provider::plan::steps(&exit_plan_text(input));
    Block::Plan { id: id.to_owned(), items, sections, state }
}

/// One question of an `AskUserQuestion` call.
#[derive(Clone, Debug, PartialEq)]
pub struct AskQuestion {
    /// The question text: what the answers map is keyed by.
    pub text: String,
    /// The short chip label above it.
    pub header: String,
    /// Several options may be picked.
    pub multi: bool,
    /// `(label, description)` per option, in order.
    pub options: Vec<(String, String)>,
}

/// An `AskUserQuestion` call waiting on the person.
#[derive(Clone, Debug)]
pub struct AskPrompt {
    /// The request its answers go back on.
    pub request: ApprovalRequest,
    /// The questions, in order.
    pub questions: Vec<AskQuestion>,
    /// Answers gathered so far, by question index: the text sent back.
    pub answers: BTreeMap<usize, String>,
}

/// One question card's block id: `ask-<request>-<index>`. No `:`: the app
/// splits block keys on it.
pub fn ask_block_id(request_id: &str, index: usize) -> String {
    format!("ask-{}-{index}", request_id.replace(':', "_"))
}

/// The questions an `AskUserQuestion` input carries; empty when it carries none.
pub fn ask_questions(input: &serde_json::Value) -> Vec<AskQuestion> {
    let text = |value: &serde_json::Value, key: &str| value.get(key).and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
    input
        .get("questions")
        .and_then(serde_json::Value::as_array)
        .map(|questions| {
            questions
                .iter()
                .map(|question| AskQuestion {
                    text: text(question, "question"),
                    header: text(question, "header"),
                    multi: question.get("multiSelect").and_then(serde_json::Value::as_bool).unwrap_or(false),
                    options: question
                        .get("options")
                        .and_then(serde_json::Value::as_array)
                        .map(|options| options.iter().map(|option| (text(option, "label"), text(option, "description"))).collect())
                        .unwrap_or_default(),
                })
                .collect()
        })
        .unwrap_or_default()
}

/// What a stored `AskUserQuestion` result says the person did, one answer per
/// question. The CLI reads the answers back as `"<question>"="<answer>"`,
/// comma separated; a refused call was skipped on the card, or stopped under
/// it when the CLI's own refusal is there instead of Baaz's.
fn stored_answers(questions: &[AskQuestion], result: &ToolResult) -> Vec<aui_protocol::Answer> {
    if result.is_error {
        let stopped = result.text.starts_with("The user doesn't want to proceed");
        let other = stopped.then(|| provider::facts::QUESTION_STOPPED_TEXT.to_owned());
        return questions.iter().map(|_| aui_protocol::Answer { selected: Vec::new(), other: other.clone() }).collect();
    }
    let marks: Vec<String> = questions.iter().map(|question| format!("\"{}\"=\"", question.text)).collect();
    questions
        .iter()
        .zip(&marks)
        .map(|(question, mark)| {
            let Some(from) = result.text.find(mark.as_str()).map(|at| at + mark.len()) else { return aui_protocol::Answer::default() };
            let rest = &result.text[from..];
            let next = marks.iter().filter_map(|mark| rest.find(&format!("\", {mark}"))).min();
            let words = &rest[..next.or_else(|| rest.rfind("\". ")).or_else(|| rest.rfind('"')).unwrap_or(rest.len())];
            let pick = |label: &str| question.options.iter().position(|(option, _)| option == label);
            let picked = pick(words).map(|at| vec![at]).or_else(|| words.split(", ").map(pick).collect());
            match picked {
                Some(selected) => aui_protocol::Answer { selected, other: None },
                None => aui_protocol::Answer { selected: Vec::new(), other: Some(words.to_owned()) },
            }
        })
        .collect()
}

/// What the person gave for one question card.
#[derive(Clone, Debug, PartialEq)]
pub enum AskReply {
    /// Option labels picked (one for a single-pick question).
    Picked(Vec<String>),
    /// Their own words.
    Text(String),
}

/// What answering one card does.
#[derive(Debug, Default)]
pub struct AskStep {
    /// The card's settled face.
    pub deltas: Vec<Delta>,
    /// The `control_response` to send, once every question has an answer.
    pub line: Option<String>,
}

/// One question card of an `AskUserQuestion` call.
fn ask_block(request_id: &str, index: usize, question: &AskQuestion, answer: Option<aui_protocol::Answer>) -> Block {
    Block::Question {
        id: ask_block_id(request_id, index),
        header: question.header.clone(),
        prompt: question.text.clone(),
        subtitle: String::new(),
        options: question
            .options
            .iter()
            .enumerate()
            .map(|(at, (label, description))| aui_protocol::QuestionOption {
                label: label.clone(),
                description: description.clone(),
                key: (at + 1).to_string(),
                preview: None,
            })
            .collect(),
        multi: question.multi,
        allow_other: false,
        answer,
        timeout_ms: None,
    }
}

/// Render one explicit human decision as the `control_response` line
/// answering `request`. Pure: the caller writes the line to the child's
/// stdin.
///
/// Only the card's own choices decide: `"allow"` answers
/// `{"behavior":"allow","updatedInput":{}}`, `"deny"` answers
/// `{"behavior":"deny","message":…}` with `feedback` as the reason (or a
/// default when none was given). Anything else is rejected with the offered
/// choices named. There is no default — a decision nobody made produces no
/// answer line at all.
pub fn decide_approval(
    request: &ApprovalRequest,
    choice: &str,
    feedback: Option<&str>,
) -> Result<String, ProviderError> {
    match choice {
        "allow" => Ok(crate::frame::encode_control_allow(&request.request_id)),
        ALLOW_FOR_SESSION if is_push(request) => Ok(crate::frame::encode_control_allow(&request.request_id)),
        "deny" => Ok(crate::frame::encode_control_deny(
            &request.request_id,
            &denied_by_the_person(feedback),
        )),
        other => Err(ProviderError::Rejected {
            reason: format!(
                "unknown approval choice {other:?} for {}: offer \"allow\" or \"deny\"",
                request.request_id
            ),
        }),
    }
}

/// What a denied call is told. The person's words alone read as the tool's
/// own error ("No force pushes" was reported as the remote refusing the push), so they always come after who said them.
fn denied_by_the_person(feedback: Option<&str>) -> String {
    match feedback.map(str::trim).filter(|words| !words.is_empty()) {
        Some(words) => format!("{} They said: {words}", crate::frame::DENY_WITHOUT_REASON),
        None => crate::frame::DENY_WITHOUT_REASON.to_owned(),
    }
}

/// Render one explicit human decision answering an unknown-subtype control
/// request. Same wire shape as [`decide_approval`] — a refusal (`"deny"`
/// with the human's reason) is the expected default, `"allow"` the
/// deliberate override — because the child waits on a `control_response`
/// naming the `request_id`, whatever the subtype was.
pub fn decide_unknown_approval(
    request: &UnknownControlRequest,
    choice: &str,
    feedback: Option<&str>,
) -> Result<String, ProviderError> {
    match choice {
        "allow" => Ok(crate::frame::encode_control_allow(&request.request_id)),
        "deny" => Ok(crate::frame::encode_control_deny(
            &request.request_id,
            &denied_by_the_person(feedback),
        )),
        other => Err(ProviderError::Rejected {
            reason: format!(
                "unknown approval choice {other:?} for {}: offer \"allow\" or \"deny\"",
                request.request_id
            ),
        }),
    }
}

/// One input field as plain text, for faces that name a single value.
fn approval_field(request: &ApprovalRequest, key: &str) -> String {
    request
        .input
        .get(key)
        .and_then(|value| match value {
            serde_json::Value::String(text) => Some(text.clone()),
            _ => None,
        })
        .unwrap_or_default()
}

/// The input's remaining scalar fields as `k=v` pairs, capped: the compact
/// argument list for tools with no richer face. Keys already surfaced by
/// the caller stay out, so the card never says the path twice.
fn compact_args(request: &ApprovalRequest, skip: &[&str]) -> String {
    let mut pairs = Vec::new();
    if let Some(object) = request.input.as_object() {
        for (key, value) in object {
            if skip.contains(&key.as_str()) {
                continue;
            }
            let rendered = match value {
                serde_json::Value::String(text) => {
                    if text.chars().count() > 80 {
                        format!("{}…", text.chars().take(79).collect::<String>())
                    } else {
                        text.clone()
                    }
                }
                serde_json::Value::Null => continue,
                other => other.to_string(),
            };
            pairs.push(format!("{key}={rendered}"));
            if pairs.len() >= 4 {
                break;
            }
        }
    }
    pairs.join(", ")
}

/// The child's ask (`decision_reason`) appended under a face that already
/// says what: why the child is asking, when it said why.
fn with_ask(mut face: String, request: &ApprovalRequest) -> String {
    if !request.decision_reason.trim().is_empty() {
        if !face.is_empty() {
            face.push('\n');
        }
        face.push_str(request.decision_reason.trim());
    }
    face
}

/// The `(command, reason, cwd)` face of a `can_use_tool` request, per tool:
/// Bash names the command and where it would run; the file tools name the
/// path ([`approval_changes`] carries what would change); fetchers
/// name the URL; MCP tools name server/tool with compact args. The
/// fallback names the child's own description with compact args — still
/// never the raw input JSON, and never a wire id.
fn approval_face(request: &ApprovalRequest, session_cwd: &str) -> (String, String, String) {
    let cwd = session_cwd.to_owned();
    let fallback_command =
        if !request.description.trim().is_empty() {
            request.description.trim().to_owned()
        } else {
            approval_headline(request)
        };
    match request.tool_name.as_str() {
        "Bash" => {
            let command = approval_field(request, "command");
            let command = if command.trim().is_empty() { fallback_command } else { command };
            let reason = with_ask(command.clone(), request);
            (command, reason, cwd)
        }
        "Write" | "Edit" | "MultiEdit" => {
            let path = approval_field(request, "file_path");
            let path = if path.trim().is_empty() { fallback_command.clone() } else { path };
            (path.clone(), with_ask(path, request), cwd)
        }
        "Read" => {
            let path = approval_field(request, "file_path");
            let path = if path.trim().is_empty() { fallback_command.clone() } else { path };
            (path.clone(), with_ask(path, request), cwd)
        }
        "WebFetch" => {
            let url = approval_field(request, "url");
            let url = if url.trim().is_empty() { fallback_command.clone() } else { url };
            (url.clone(), with_ask(url, request), cwd)
        }
        "WebSearch" => {
            let query = approval_field(request, "query");
            let query = if query.trim().is_empty() { fallback_command.clone() } else { query };
            (query.clone(), with_ask(query, request), cwd)
        }
        _ => {
            // A terminal run asks with its command alone, never as the raw `baaz · Terminal Run
            // (mcp__baaz__terminal_run)` request the generic MCP face
            // would print (D51).
            if terminal_tool_name(&request.tool_name).as_deref() == Some("terminal_run") {
                let command = approval_field(request, "command");
                let command = if command.trim().is_empty() { fallback_command.clone() } else { command.trim().to_owned() };
                return (command.clone(), with_ask(command, request), cwd);
            }
            if request.mcp_server.is_some() || request.tool_name.starts_with("mcp__") {
                let server = request.mcp_server.clone().unwrap_or_default();
                let head = if server.is_empty() {
                    approval_headline(request)
                } else {
                    format!("{server} · {}", approval_headline(request))
                };
                let args = compact_args(request, &[]);
                // No bare duplication: the head already rides the command
                // line, so an arg-less call says what it allows in words.
                let reason = if args.is_empty() {
                    if server.is_empty() {
                        format!("Allow {}", approval_headline(request))
                    } else {
                        format!("Allow {} via MCP server {server}", approval_headline(request))
                    }
                } else {
                    format!("{head}\n{args}")
                };
                let (server, tool) = mcp_split(&request.tool_name).unwrap_or((server, request.tool_name.clone()));
                (approval::call_subject(&server, &tool, &request.input), with_ask(reason, request), cwd)
            } else {
                let args = compact_args(request, &[]);
                let reason = if !request.decision_reason.trim().is_empty() {
                    request.decision_reason.trim().to_owned()
                } else {
                    args
                };
                (fallback_command, reason, cwd)
            }
        }
    }
}

/// What a Write, Edit or MultiEdit ask would do to its file, from its own
/// input; nothing for any other tool.
fn approval_changes(request: &ApprovalRequest) -> Vec<Diff> {
    let path = approval_field(request, "file_path");
    let edit = |of: &serde_json::Value| {
        let text = |key: &str| of.get(key).and_then(serde_json::Value::as_str).unwrap_or_default().to_owned();
        (text("old_string"), text("new_string"))
    };
    let edits = match request.tool_name.as_str() {
        "Write" => return vec![diff::pending(&path, &[(None, &approval_field(request, "content"))])],
        "Edit" => vec![edit(&request.input)],
        "MultiEdit" => request.input.get("edits").and_then(|edits| edits.as_array()).into_iter().flatten().map(edit).collect(),
        _ => return Vec::new(),
    };
    let edits: Vec<(Option<&str>, &str)> = edits.iter().map(|(old, new)| (Some(old.as_str()), new.as_str())).collect();
    vec![diff::pending(&path, &edits)]
}

/// The card's body kind, from the tool on the wire: Bash (and the terminal
/// executor) reads as a command, the write/edit family as a file write,
/// and everything else — reads, fetchers, MCP tools — as other.
fn approval_body_kind(tool_name: &str) -> ApprovalBodyKind {
    match tool_name {
        "Bash" => ApprovalBodyKind::Command,
        "Write" | "Edit" | "MultiEdit" | "NotebookEdit" => ApprovalBodyKind::FileWrite,
        _ if terminal_tool_name(tool_name).is_some() => ApprovalBodyKind::Command,
        _ => ApprovalBodyKind::Other,
    }
}

/// The choice id of "This session" on a push's card.
pub const ALLOW_FOR_SESSION: &str = "allow-for-session";

/// Whether `request` is a push "This session" may answer: one that only adds
/// ([`provider::shell_guard::Push::Plain`]; a force push asks every time),
/// with no git alias in it, which only the hook has looked up.
pub fn is_push(request: &ApprovalRequest) -> bool {
    use provider::shell_guard::{alias_names, push_in, Push};
    let command = approval_field(request, "command");
    matches!(request.tool_name.as_str(), "Bash" | "Monitor") && push_in(&command, &|_| None) == Some(Push::Plain) && alias_names(&command, &|_| None).is_empty()
}

/// What `request`'s card offers: [`approval_choices`], and for a push
/// "This session" too (docs/90 11.8): Baaz itself put that ask up and keeps
/// the answer in the fold, so it needs nothing from the wire.
fn choices_for(request: &ApprovalRequest) -> Vec<aui_protocol::ApprovalChoice> {
    let mut choices = approval_choices();
    if is_push(request) {
        choices.insert(1, provider::ApprovalAnswer::ThisSession.choice(ALLOW_FOR_SESSION));
    }
    choices
}

/// A `can_use_tool` answer in the one vocabulary: Once
/// (`"allow"`) and Deny (`"deny"`, with a note for the model). This
/// session and Always here are absent: the CLI's `permission_suggestions`
/// would carry them back as `updatedPermissions`, but no answer of that
/// shape was ever probed, and a card never offers what the wire was not
/// seen to carry (a push's card is the exception: [`choices_for`]).
pub fn approval_choices() -> Vec<aui_protocol::ApprovalChoice> {
    let mut deny = provider::ApprovalAnswer::Deny.choice("deny");
    deny.accepts_feedback = true;
    vec![provider::ApprovalAnswer::Once.choice("allow"), deny]
}

/// What an unknown control subtype can be answered with: the same allow /
/// deny pair the adapter answers every control request with, as Once and
/// Deny.
fn unknown_control_options() -> Vec<provider::ApprovalOption> {
    provider::ApprovalOption::of_choices(&approval_choices())
}

/// The transcript card for a `can_use_tool` request: a pending approval the
/// person resolves through `DecideApproval` with the card's
/// [`approval_choices`].
///
/// The face is per tool, never the raw input JSON: the command line names
/// what would run, the reason says it in the tool's own terms, and no
/// wire id (`toolu_…`, `request_id`) ever reaches user-facing text.
fn approval_card(request: &ApprovalRequest, session_cwd: &str) -> Block {
    let (command, reason, cwd) = approval_face(request, session_cwd);
    let mut capabilities = Vec::new();
    for name in request.suggestions.iter().flat_map(|suggestion| &suggestion.tool_names) {
        if !capabilities.contains(name) {
            capabilities.push(name.clone());
        }
    }
    let choices = choices_for(request);
    let body_kind = approval_body_kind(&request.tool_name);
    let mut card = approval::card(&request.request_id, &request.tool_name, command, reason, cwd, body_kind, choices);
    if let Block::Approval { capabilities: slot, rule, .. } = &mut card {
        *rule = capabilities.first().cloned();
        *slot = capabilities;
    }
    approval::with_changes(card, approval_changes(request))
}

struct ToolCard {
    kind: ToolKind,
    verbs: Verbs,
    target: String,
    params: Vec<(String, String)>,
    block: Block,
}

/// The opening card for a `tool_use` block: shell for `Bash`, the file
/// cards, search, web, sub-agent and terminal cards, MCP for
/// `mcp__<server>__<tool>`, and the mandated [`Block::Generic`] fallback
/// for anything else (a richer card would be a guess). Every opening card
/// reads its present verb: the call has not run yet, and past tense
/// beside a spinner reads done while an approval may still be gating it.
/// docs/90 7.7: what a tool call's input says so far, from the JSON
/// streamed for it: every top-level string field already closed, and the
/// one still being written (its key and its text so far). Anything that is
/// not a string is skipped; nothing here fails on a cut-off piece.
fn partial_input(json: &str) -> (serde_json::Map<String, serde_json::Value>, Option<(String, String)>) {
    let mut fields = serde_json::Map::new();
    let mut chars = json.chars().peekable();
    if !chars.by_ref().any(|c| c == '{') {
        return (fields, None);
    }
    let skip_blank = |chars: &mut std::iter::Peekable<std::str::Chars>| {
        while chars.peek().is_some_and(|c| c.is_whitespace() || *c == ',') {
            chars.next();
        }
    };
    loop {
        skip_blank(&mut chars);
        if chars.next() != Some('"') {
            return (fields, None);
        }
        let (key, closed) = read_json_string(&mut chars);
        if !closed {
            return (fields, None);
        }
        while chars.peek().is_some_and(|c| c.is_whitespace()) {
            chars.next();
        }
        if chars.next() != Some(':') {
            return (fields, None);
        }
        while chars.peek().is_some_and(|c| c.is_whitespace()) {
            chars.next();
        }
        match chars.peek() {
            None => return (fields, None),
            Some('"') => {
                chars.next();
                let (value, closed) = read_json_string(&mut chars);
                if !closed {
                    return (fields, Some((key, value)));
                }
                fields.insert(key, serde_json::Value::String(value));
            }
            Some(_) => {
                // A number, a flag, an object or a list: skipped whole.
                let mut depth = 0usize;
                loop {
                    match chars.peek().copied() {
                        None => return (fields, None),
                        Some('"') => {
                            chars.next();
                            if !read_json_string(&mut chars).1 {
                                return (fields, None);
                            }
                        }
                        Some('{' | '[') => {
                            depth += 1;
                            chars.next();
                        }
                        Some('}' | ']') if depth > 0 => {
                            depth -= 1;
                            chars.next();
                        }
                        Some(',' | '}') if depth == 0 => break,
                        Some(_) => {
                            chars.next();
                        }
                    }
                }
            }
        }
    }
}

/// One JSON string's text after its opening quote, unescaped as far as it
/// goes, and whether its closing quote came.
fn read_json_string(chars: &mut std::iter::Peekable<std::str::Chars>) -> (String, bool) {
    let mut text = String::new();
    while let Some(c) = chars.next() {
        match c {
            '"' => return (text, true),
            '\\' => match chars.next() {
                Some('n') => text.push('\n'),
                Some('t') => text.push('\t'),
                Some('r') => text.push('\r'),
                Some('u') => {
                    let hex: String = chars.by_ref().take(4).collect();
                    match u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32) {
                        Some(c) if hex.len() == 4 => text.push(c),
                        _ => return (text, false),
                    }
                }
                Some(other) => text.push(other),
                None => return (text, false),
            },
            other => text.push(other),
        }
    }
    (text, false)
}

/// The lines a streaming Write or Edit has written so far (its `content` or
/// `new_string`, closed or still open); 0 for any other tool.
fn streamed_lines(
    name: &str,
    fields: &serde_json::Map<String, serde_json::Value>,
    open: Option<&(String, String)>,
) -> usize {
    let key = match name {
        "Write" => "content",
        "Edit" => "new_string",
        _ => return 0,
    };
    match (fields.get(key).and_then(serde_json::Value::as_str), open) {
        (Some(text), _) => text.lines().count(),
        (None, Some((open_key, text))) if open_key == key => text.lines().count(),
        _ => 0,
    }
}

fn tool_card(id: &str, name: &str, input: &serde_json::Value) -> ToolCard {
    let params = input
        .as_object()
        .map(|object| {
            object
                .iter()
                .map(|(key, value)| {
                    let rendered = match value {
                        serde_json::Value::String(text) => text.clone(),
                        other => other.to_string(),
                    };
                    (key.clone(), rendered)
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    // The first non-blank of `keys` in the input, else the tool's name.
    let field = |keys: &[&str]| {
        keys.iter()
            .filter_map(|key| input.get(*key).and_then(serde_json::Value::as_str))
            .next()
            .unwrap_or(name)
            .to_owned()
    };
    let generic = |text: String| ToolCard {
        kind: ToolKind::Search,
        verbs: Verbs::fixed(""),
        target: String::new(),
        params: Vec::new(),
        block: Block::Generic { kind: name.to_owned(), status: "running".into(), text },
    };
    let shell_body = || ToolBody::Shell { output_lines: Vec::new(), exit_code: None, live: true };
    // docs/90 6.7: a call whose input the model wrote as broken
    // JSON reaches the stream as `{"__unparsedToolInput": {raw, len}}` and
    // the CLI answers it with an InputValidationError; the agent then tries
    // again. The card says so in words — never the raw key or the broken
    // text as its title.
    if unparsed_input(input) {
        if let Some((server, tool)) = mcp_split(name) {
            let kind = ToolKind::Mcp { server, tool };
            let body = ToolBody::Mcp { params: Vec::new(), result_json: String::new() };
            let target = UNPARSED_TITLE.to_owned();
            let verbs = Verbs::of(&kind);
            let block = ToolEvent::new(id, kind.clone(), target.clone(), ToolStatus::Running).verbs(verbs).body(body).block();
            return ToolCard { kind, verbs, target, params: Vec::new(), block };
        }
        return generic(UNPARSED_TITLE.to_owned());
    }
    let (kind, verbs, target, body) = match name {
        "Bash" => (ToolKind::Shell, Verbs::of(&ToolKind::Shell), field(&["command"]), shell_body()),
        // File cards: the header names the path; the body (diff, line
        // count) lands when the result's structured detail arrives.
        "Write" => (ToolKind::Write, Verbs::of(&ToolKind::Write), field(&["file_path"]), ToolBody::None),
        "Edit" => (ToolKind::Edit, Verbs::of(&ToolKind::Edit), field(&["file_path"]), ToolBody::None),
        "Read" => (ToolKind::Read, Verbs::of(&ToolKind::Read), field(&["file_path"]), ToolBody::None),
        // A skill invocation: the quiet "Loaded skill `name`" row, the same
        // one `read_skill` folds to on the muse lane (D63). The tool's input
        // names the skill under `skill`; without one the card names the tool
        // rather than guessing.
        "Skill" => (ToolKind::Read, Verbs::fixed("Loaded skill"), field(&["skill"]), ToolBody::None),
        // A sub-agent delegation: the card nests the agent's own blocks
        // (routed by `parent_tool_use_id`) once they arrive.
        "Agent" => {
            let text = |key: &str| input.get(key).and_then(serde_json::Value::as_str).unwrap_or("");
            let target = match (text("subagent_type"), text("description")) {
                ("", "") => name.to_owned(),
                (agent_type, "") => agent_type.to_owned(),
                ("", description) => description.to_owned(),
                (agent_type, description) => format!("{agent_type}: {description}"),
            };
            (ToolKind::SubAgent, Verbs::of(&ToolKind::SubAgent), target, ToolBody::SubAgent { turns: Vec::new() })
        }
        // A baaz terminal tool call opens as a shell card with the
        // command in the header (D51): the result completes it to "Ran
        // in terminal" with the tab, the exit and the output.
        _ if terminal_tool_name(name).is_some() => {
            let (verbs, target) = terminal_call(&terminal_tool_name(name).unwrap_or_default(), input);
            (ToolKind::Shell, verbs, target, shell_body())
        }
        // B12: one-line search cards instead of the generic dump: the
        // header names the query and the body stays header-only (chevron),
        // never the result listing.
        "Grep" | "Glob" => {
            (ToolKind::Search, Verbs::of(&ToolKind::Search), field(&["pattern", "query"]), ToolBody::None)
        }
        // The CLI's lookup of its own tools; `select:A,B` is its query for
        // tools by name, which the row lists plainly.
        "ToolSearch" => {
            let query = field(&["query"]);
            let target = query.strip_prefix("select:").map(|names| names.split(',').map(str::trim).collect::<Vec<_>>().join(", "));
            (ToolKind::Search, Verbs::fixed("Looked up tools"), target.unwrap_or(query), ToolBody::None)
        }
        // B12: one-line web cards: the header names the URL or query, and
        // the page text never inlines — it opens in the pane on demand.
        "WebFetch" => (ToolKind::Web, Verbs::of(&ToolKind::Web), field(&["url"]), ToolBody::None),
        "WebSearch" => (ToolKind::Web, Verbs::WEB_SEARCH, field(&["query"]), ToolBody::None),
        // B12: a notebook edit is an edit: the header names the file, and
        // the result's detail (when structured) completes the diff.
        "NotebookEdit" => (ToolKind::Edit, Verbs::of(&ToolKind::Edit), field(&["file_path"]), ToolBody::None),
        // docs/90 7.9: Baaz's own screenshot is a Browser card with
        // the picture in it, not an MCP row.
        _ if is_screenshot_tool(name) => {
            let body = ToolBody::Browser { action: String::new(), screenshot: None, caption: None };
            (ToolKind::Browser, Verbs::SCREENSHOT, String::new(), body)
        }
        _ => {
            if let Some((server, tool)) = mcp_split(name) {
                let kind = ToolKind::Mcp { server: server.clone(), tool: tool.clone() };
                let body = ToolBody::Mcp { params: params.clone(), result_json: String::new() };
                (kind.clone(), Verbs::of(&kind), format!("{server} · {tool}"), body)
            } else if name == "Artifact" {
                // B12fix: the Artifact tool reads as a one-line summary
                // card, never the generic dump: the opening names the
                // titled thing, or nothing until the result lands. The
                // transcript formats the detail (`Artifact · published …`);
                // the body never inlines.
                let detail = ["title", "url", "id"]
                    .iter()
                    .filter_map(|key| input.get(*key).and_then(serde_json::Value::as_str))
                    .find(|value| !value.trim().is_empty())
                    .unwrap_or("");
                return generic(detail.to_owned());
            } else if params.is_empty() {
                return generic(format!("{name} called"));
            } else {
                let pairs = params.iter().map(|(key, value)| format!("{key}={value}")).collect::<Vec<_>>();
                return generic(format!("{name} called ({})", pairs.join(", ")));
            }
        }
    };
    let block = ToolEvent::new(id, kind.clone(), target.clone(), ToolStatus::Running).verbs(verbs).body(body).block();
    ToolCard { kind, verbs, target, params, block }
}

/// What a tool card reads when its call's input was not valid JSON (docs/90
/// 6.7): the CLI refuses the call and the agent sends it again.
pub const UNPARSED_TITLE: &str = "The call's input was not valid JSON \u{2014} retried";

/// Whether `input` is the CLI's stand-in for a tool input the model wrote
/// as broken JSON: exactly one key, `__unparsedToolInput`, holding `{raw,
/// len}`.
pub fn unparsed_input(input: &serde_json::Value) -> bool {
    input.as_object().is_some_and(|object| object.len() == 1 && object.get("__unparsedToolInput").is_some_and(serde_json::Value::is_object))
}

/// B12fix: the Artifact tool's raw detail for its one-line summary card:
/// the titled thing its params named (title, url, id), else the result's
/// first line. The transcript formats it (`Artifact · published …` or
/// `Artifact · quickstart`); the artifact body never inlines.
fn artifact_detail(params: &[(String, String)], result_text: &str) -> String {
    if let Some(named) = ["title", "url", "id"]
        .iter()
        .filter_map(|key| params.iter().find(|(name, _)| name == key))
        .map(|(_, value)| value.trim())
        .find(|value| !value.is_empty())
    {
        return named.to_owned();
    }
    one_line(result_text)
}

/// Rebuild an open tool card in its gated state: `Pending` with its opening
/// verb while the approval waits, `Cancelled` reading "Denied" once the
/// turn's denials confirm it never ran. Nothing is invented — the shape is
/// the opening card's, minus any live output (nothing ran, so nothing
/// streams). SubAgent cards are left alone (`None`): their nested
/// transcript is the truth about them, not the gate.
fn gated_tool_block(tool_use_id: &str, site: &ToolSite, status: ToolStatus) -> Option<Block> {
    let body = match &site.kind {
        ToolKind::Shell => ToolBody::Shell { output_lines: Vec::new(), exit_code: None, live: false },
        ToolKind::Edit | ToolKind::Write | ToolKind::Read => ToolBody::None,
        ToolKind::Mcp { .. } => ToolBody::Mcp { params: site.params.clone(), result_json: String::new() },
        _ => return None,
    };
    let card = ToolEvent::new(tool_use_id, site.kind.clone(), site.target.clone(), status).verbs(site.verbs);
    Some(card.body(body).block())
}

/// Whether `name` is Baaz's own `browser_screenshot` (docs/90 7.9).
fn is_screenshot_tool(name: &str) -> bool {
    mcp_split(name).is_some_and(|(server, tool)| server == crate::terminal::SERVER_NAME && tool == "browser_screenshot")
}

/// Split `mcp__<server>__<tool>`; anything else is not an MCP name.
fn mcp_split(name: &str) -> Option<(String, String)> {
    let rest = name.strip_prefix("mcp__")?;
    let (server, tool) = rest.split_once("__")?;
    if server.is_empty() || tool.is_empty() {
        return None;
    }
    Some((server.to_owned(), tool.to_owned()))
}

/// Decode and fold one NDJSON line, then emit its provider events.
/// Blank lines and invalid JSON are skipped. The live child locks its
/// shared fold around this step, and [`pump_reader`] calls it per line.
pub fn step_line(fold: &mut ClaudeFold, line: &str, emit: &mut impl FnMut(ProviderEvent)) {
    provider::step::emit_line(line, crate::frame::decode_line, |frame| line_step(fold, frame), emit);
}

fn line_step(fold: &mut ClaudeFold, frame: Frame) -> Option<provider::step::LineStep> {
    // docs/90 11.8: pushes were allowed for this session, so this one is
    // answered here: no card, no tap.
    if let Frame::ControlRequest(request) = &frame {
        if fold.pushes_allowed && is_push(request) {
            fold.answers.push(crate::frame::encode_control_allow(&request.request_id));
            return None;
        }
    }
    let session_id =
        frame.session_id().map(str::to_owned).or_else(|| fold.session_id().map(str::to_owned));
    // A permission request the child waits on: the transcript card arrives
    // through the fold below, and this tap tells the app a human decision is
    // owed. Nothing here answers it — answering is an explicit
    // `DecideApproval` carrying one of the card's own choices.
    let tap = match &frame {
        Frame::ControlRequest(request) if request.tool_name == ASK_TOOL && !ask_questions(&request.input).is_empty() => {
            Some(ProviderEvent::QuestionRaised {
                session_id: session_id.clone().unwrap_or_default(),
                question_id: ask_block_id(&request.request_id, 0),
                headline: ask_questions(&request.input).first().map(|q| q.text.clone()).unwrap_or_default(),
            })
        }
        Frame::ControlRequest(request) => Some(ProviderEvent::ApprovalRequested {
            session_id: session_id.clone().unwrap_or_default(),
            approval_id: request.request_id.clone(),
            headline: approval_headline(request),
            options: provider::ApprovalOption::of_choices(&choices_for(request)),
        }),
        // An unknown subtype waits on a decision too: the row must say so,
        // not only the card.
        Frame::ControlUnknown { request_id, subtype, .. } => Some(ProviderEvent::ApprovalRequested {
            session_id: session_id.clone().unwrap_or_default(),
            approval_id: request_id.clone(),
            headline: format!("Waiting on a request Baaz does not know ({subtype})"),
            options: unknown_control_options(),
        }),
        _ => None,
    };
    // The mode the child reports (`init`, a `status` frame, a control
    // answer) is the chip's truth: announced only when it moved, and only
    // for a named session.
    let reported =
        frame.reported_permission_mode().and_then(crate::argv::permission_mode_from_claude);
    // Its own plan mode, entered by the toggle or left by the agent once its
    // plan is approved: announced only when it moved.
    let plan_moved = frame
        .reported_permission_mode()
        .map(|wire| wire == crate::PLAN_PERMISSION_MODE)
        .filter(|on| fold.note_plan_mode(*on));
    let mut step = provider::step::LineStep::new(session_id.clone());
    step.deltas = fold.apply(&frame);
    // An acknowledged turn found its streamed id: announced before the
    // deltas that carry it, so the app maps the ack's id first.
    if let Some(session_id) = session_id.as_ref() {
        for (accepted, turn_id) in fold.take_turn_aliases() {
            step.before.push(ProviderEvent::TurnIdentified { session_id: session_id.clone(), accepted, turn_id });
        }
    }
    let outcome = match &frame {
        Frame::TurnResult { .. } if std::mem::take(&mut fold.stopping) => {
            Some(provider::facts::TurnOutcome::Interrupted)
        }
        Frame::TurnResult { failure: Some(message), .. } => {
            Some(provider::facts::TurnOutcome::Failed { message: Some(message.clone()), signed_out: false })
        }
        _ => None,
    };
    step.settled = outcome.and_then(|outcome| {
        let turn_id = step.deltas.iter().rev().find_map(|delta| match delta {
            Delta::TurnFinished { turn_id, .. } => Some(turn_id.clone()),
            _ => None,
        })?;
        Some((turn_id, outcome))
    });
    step.after.extend(tap);
    if let Frame::ControlRequest(request) = &frame {
        if fold.outlives_turn(request) {
            step.after.push(ProviderEvent::ApprovalOutlivesTurn {
                session_id: session_id.clone().unwrap_or_default(),
                approval_id: request.request_id.clone(),
            });
        }
    }
    if let Frame::Assistant { message_id, signed_out: true, .. } = &frame {
        step.signed_out(message_id.clone(), crate::registry::DESCRIPTOR.label);
    }
    if let Frame::TurnResult { context: Some((used, window)), .. } = &frame {
        step.context = Some(provider::facts::ContextReading::measured(*used, *window));
    }
    // Its own skills, named by `init`: the `/` menu lists these on this
    // provider, never another provider's.
    if let (Frame::Init(init), Some(session_id)) = (&frame, session_id.clone()) {
        let skills = init
            .skills
            .iter()
            .map(|name| provider::facts::ProviderSkill { name: name.clone(), description: None })
            .collect();
        step.after.push(ProviderEvent::SkillsListed { session_id, skills });
    }
    if let (Some(on), Some(session_id)) = (plan_moved, session_id.clone()) {
        step.after.push(ProviderEvent::PlanModeChanged { session_id, on });
    }
    step.reported_mode(reported, None, &mut fold.permission_mode);
    Some(step)
}

/// docs/90 7.5: a recording of Claude Code's stream-json stdout, folded with
/// no child the way the live pump folds it ([`step_line`], replay timing):
/// what `--replay` opens. `None` unless it is this wire's — its `init` line
/// and no other wire's envelope (`_dir`, `jsonrpc`). `#` lines are comments.
pub fn replay_recording(text: &str) -> Option<provider::Replay> {
    let lines: Vec<&str> = text.lines().map(str::trim).filter(|line| !line.is_empty() && !line.starts_with('#')).collect();
    let init = lines.iter().any(|line| {
        serde_json::from_str::<serde_json::Value>(line)
            .is_ok_and(|value| value["type"] == "system" && value["subtype"] == "init")
    });
    let foreign = lines.iter().any(|line| line.contains("\"_dir\"") || line.contains("\"jsonrpc\""));
    if !init || foreign {
        return None;
    }
    let mut fold = ClaudeFold::new();
    let mut events = Vec::new();
    for line in lines {
        step_line(&mut fold, line, &mut |event| events.push(event));
    }
    Some(provider::Replay { session_id: fold.session_id().map(str::to_owned), sent: Vec::new(), events })
}

/// Read NDJSON frames from `reader` and emit every [`ProviderEvent`].
/// Each line goes through [`step_line`]. Reading stops at EOF or a read error.
pub fn pump_reader<R: BufRead>(reader: R, fold: &mut ClaudeFold, mut emit: impl FnMut(ProviderEvent)) {
    for line in reader.lines() {
        let Ok(line) = line else { break };
        step_line(fold, &line, &mut emit);
    }
}

#[cfg(test)]
mod tests;
