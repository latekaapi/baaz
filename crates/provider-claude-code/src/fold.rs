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
//!   nothing left waiting (docs/90 2.10, F-094).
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

/// The [`Block::Generic`] kind carrying "the child's stream ended
/// mid-turn": the turn it lands on is finished right after it, so the
/// transcript says why the turn stopped and the session can send again
/// (the next turn relaunches with `--resume`). Its text names the cause.
pub const CHILD_EXITED_CARD: &str = "claude-child-exited";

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
        // docs/90 7.9 (F-067): the screenshot the bridge kept, shown in the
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

/// docs/90 7.2 (F-053 part 3): the least time between two live redraws of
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

/// docs/90 7.7 (F-018): a tool call whose input is still streaming: its card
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
    text: String,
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
    /// is the difference (docs/81 B D-1). Back to zero when a process
    /// starts ([`Self::note_new_process`]).
    cost_baseline: f64,
    /// Stop asked the child to interrupt (docs/82 0.8): the error `result`
    /// that ends the turn is the person's stop, settled `Interrupted` —
    /// never `Failed`. Cleared by that result.
    stopping: bool,
    /// docs/90 7.1: the turn the person's Stop already ended on its one
    /// "Stopped" row, so the CLI's interrupt note and the `result` that
    /// follow it (either order) never draw a second. A new ask clears it.
    stop_marked: Option<String>,
    /// The turn a `/compact` Baaz sent runs as (docs/85 10.4): opened by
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
    /// docs/90 7.5 (F-027): `ExitPlanMode` tool uses, drawn as the plan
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
    /// Whether the child last reported its own `plan` mode (docs/82 5.5):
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
    /// docs/90 11.8 (F-125): the person allowed pushes for this session on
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
    /// docs/90 2.10 (F-094): `tool_use` ids drawn waiting (Pending) behind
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
    /// answering now. The CLI echoes the uuid a stdin line carries (probed
    /// live 2026-10-16, claude 2.1.276: two lines, two echoes with their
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

    /// A `get_usage` reading the adapter confirmed (docs/85 16.1): kept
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

    /// Open the turn a `/compact` runs as (docs/85 10.4): a turn of its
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

    /// docs/90 7.2 (F-053 part 3): on a live fold, draw each running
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
            // docs/90 7.1 (F-012): the CLI's own "[Request interrupted by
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
                            // F-127: a skipped question is said by its own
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
                // offers Retry (docs/82 5.5). The person's own Stop is not a
                // failure (docs/82 0.8). With no turn open (an error before
                // any message) a control turn carries the card, never lost.
                // docs/90 7.1: the person's Stop ends the turn that had
                // already said something on its one "Stopped" row; what
                // streamed stays. A Stop before anything opened a turn
                // leaves nothing here (the app retracts that ask).
                if self.stopping {
                    // A question still waiting can no longer be answered
                    // (docs/90 11.9, F-146).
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
            // its card settles, so a late decision finds nothing (PM-15).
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

    /// The turn a main-thread `assistant` message belongs to: the open one
    /// when a turn is running, else a fresh turn keyed by this first
    /// message's id. The id is content, not timing — the same first message
    /// opens the same turn on the live fold and on the history replay, so
    /// the ledger key agrees and a reopen adds no rows.
    ///
    /// A message seen before with no turn open is a repeat after its turn
    /// closed: it addresses its old turn without announcing a second one,
    /// exactly as the per-message fold did.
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
                self.streaming.push(StreamingText { turn_id, key, index: *index, text: String::new() });
            }
            StreamPiece::TextDelta { index, text } => {
                let Some(held) = self.streaming.iter_mut().rev().find(|held| held.index == *index) else { return };
                held.text.push_str(text);
                let (key, so_far) = (held.key.clone(), held.text.clone());
                self.builder.update(&key, Block::Text { text: so_far, streaming: true });
            }
            // docs/90 7.7 (F-018): a tool call's card is up from its block's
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
            self.builder.update(&held.key, Block::Text { text: held.text, streaming: false });
        }
    }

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
        // docs/90 7.12 (F-147): the call's own ask came before its complete
        // block (the CLI asks from its streaming executor while the message
        // is still open): it is waiting on the person, never "live".
        let own_ask = self.tool_approvals.get(id).is_some_and(|request| self.pending.iter().any(|queued| &queued.request_id == request));
        if own_ask {
            if let Some(block) = self.tools.get(id).and_then(|site| gated_tool_block(id, site, ToolStatus::Pending)) {
                self.builder.update(&tool_key(id), block);
            }
            return;
        }
        // A call arriving while an ask is parked queues behind it (F-094).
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
        // docs/90 7.10 (F-048): a history that ends on an ask nothing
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
    /// answer (docs/90 11.9, F-146).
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
    /// with a [`CHILD_EXITED_CARD`] naming `reason` there. The answerable
    /// queues empty: a late decision must find nothing to answer.
    fn abandon_asks(&mut self, why: &str, card_turn: Option<&str>, reason: &str) {
        self.settle_asks(|_| true);
        let settled = self.builder.open_approvals().to_vec();
        let denied = &self.denied;
        self.builder.abandon(card_turn, CHILD_EXITED_CARD, reason, |id| {
            approval::abandoned(denied.contains(id), why)
        });
        for request_id in settled {
            self.approval_started.remove(&request_id);
            self.tool_approvals.retain(|_, held| held != &request_id);
        }
        self.pending.clear();
        self.pending_unknown.clear();
    }

    /// A relaunch replaced the child (docs/81 B PM-14): the asks the old
    /// one raised can never be answered on the new one, so they leave the
    /// answerable queue and their cards settle "Not run — Claude Code
    /// restarted" (denied when the person denied them). Without this a
    /// late decision was written to the new child under the old id.
    pub fn drop_pending_asks(&mut self) -> Vec<Delta> {
        self.abandon_asks("Claude Code restarted", None, "");
        self.builder.take()
    }

    /// Stop's fallback (docs/82 0.8): the child is being ended on purpose,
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
    /// [`CHILD_EXITED_CARD`] error block naming `reason`, then every open
    /// turn finishes. Nothing open means nothing to say: an idle child
    /// that exits needs no card. LIVE-STREAM ONLY: the pump calls this
    /// once, at end of stream.
    pub fn abandon_live_turns(&mut self, reason: &str) -> Vec<Delta> {
        // The child that would have answered the waiting submissions is
        // gone: none of them will ever open a turn on it.
        self.forget_submissions();
        // Its background agents went with it (docs/90 F-356).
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
            // answered, skipped or stopped (docs/90 F-265).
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
            // docs/90 F-356: an agent started in the background answers at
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
    /// the main thread's calls and a sub-agent's alike (F-358).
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
    /// request gone and read "withdrew it" (F-358). A refusal reads Denied at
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

    /// docs/90 7.5 (F-027): Claude's native plan mode ends by asking to run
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
        // Every other call still drawn running waits behind this ask (F-094).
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

/// The key prefix of a turn that is a compaction Baaz asked for (docs/85
/// 10.4). The app knows a compaction by its content (a lone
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
/// own error ("No force pushes" was reported as the remote refusing the push,
/// F-167), so they always come after who said them.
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

/// A `can_use_tool` answer in the one vocabulary (docs/82 5.5): Once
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
    // docs/90 6.7 (F-136): a call whose input the model wrote as broken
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
        // docs/90 7.9 (F-067): Baaz's own screenshot is a Browser card with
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
/// len}` (claude 2.1.276; seen live at Gate 5b on a ~4 KB `delegate` brief).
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

/// Read NDJSON frames from `reader` — the child's stdout in production, a
/// fixture file in tests — and call `emit` for every [`ProviderEvent`).
///
/// This is the ONE stream path: the child lane and the fixture tests both
/// come through here, so a test that folds a fixture exercises the same
/// decode-and-fold the live child does. Blank lines are skipped; a line
/// that is not JSON is skipped rather than killing the pump (a torn final
/// line from a dying child must not lose the turn before it).
/// Fold one raw line: skip blanks and torn JSON, decode, fold, emit.
/// The per-line unit of [`pump_reader`], factored out so the live child —
/// which shares its fold under a mutex for `ReadAccount` — runs the same
/// decode-and-fold per line while locking only around that line.
pub fn step_line(fold: &mut ClaudeFold, line: &str, emit: &mut impl FnMut(ProviderEvent)) {
    if line.trim().is_empty() {
        return;
    }
    let Ok(frame) = crate::frame::decode_line(line) else { return };
    // docs/90 11.8: pushes were allowed for this session, so this one is
    // answered here: no card, no tap.
    if let Frame::ControlRequest(request) = &frame {
        if fold.pushes_allowed && is_push(request) {
            fold.answers.push(crate::frame::encode_control_allow(&request.request_id));
            return;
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
        // not only the card (docs/81 B PM-15).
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
    // plan is approved: announced only when it moved (docs/82 5.5).
    let plan_moved = frame
        .reported_permission_mode()
        .map(|wire| wire == crate::PLAN_PERMISSION_MODE)
        .filter(|on| fold.note_plan_mode(*on));
    let deltas = fold.apply(&frame);
    // An acknowledged turn found its streamed id: announced before the
    // deltas that carry it, so the app maps the ack's id first.
    if let Some(session_id) = session_id.as_ref() {
        for (accepted, turn_id) in fold.take_turn_aliases() {
            emit(ProviderEvent::TurnIdentified { session_id: session_id.clone(), accepted, turn_id });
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
    let settled = outcome.and_then(|outcome| {
        let turn_id = deltas.iter().rev().find_map(|delta| match delta {
            Delta::TurnFinished { turn_id, .. } => Some(turn_id.clone()),
            _ => None,
        })?;
        Some((turn_id, outcome))
    });
    if !deltas.is_empty() {
        emit(ProviderEvent::Deltas { session_id: session_id.clone(), deltas });
    }
    if let (Some((turn_id, outcome)), Some(session_id)) = (settled, session_id.clone()) {
        emit(ProviderEvent::TurnSettled { session_id, turn_id, outcome });
    }
    if let Some(tap) = tap {
        emit(tap);
    }
    if let Frame::ControlRequest(request) = &frame {
        if fold.outlives_turn(request) {
            emit(ProviderEvent::ApprovalOutlivesTurn {
                session_id: session_id.clone().unwrap_or_default(),
                approval_id: request.request_id.clone(),
            });
        }
    }
    if let (Frame::Assistant { message_id, signed_out: true, .. }, Some(session_id)) = (&frame, session_id.clone()) {
        emit(ProviderEvent::TurnSettled {
            session_id,
            turn_id: message_id.clone(),
            outcome: provider::facts::TurnOutcome::Failed {
                message: Some("Claude Code is signed out.".into()),
                signed_out: true,
            },
        });
    }
    // The context the turn ended on, against the model's window (docs/82
    // 5.5): the meter reads it; nothing else in the side is tracked here.
    if let (Frame::TurnResult { context: Some((used, window)), .. }, Some(session_id)) = (&frame, session_id.clone()) {
        let side = provider::facts::SessionSide {
            context: Some(provider::facts::ContextReading::measured(*used, *window)),
            ..Default::default()
        };
        emit(ProviderEvent::SessionFacts { session_id, side });
    }
    // Its own skills, named by `init`: the `/` menu lists these on this
    // provider, never another provider's (docs/82 5.5).
    if let (Frame::Init(init), Some(session_id)) = (&frame, session_id.clone()) {
        let skills = init
            .skills
            .iter()
            .map(|name| provider::facts::ProviderSkill { name: name.clone(), description: None })
            .collect();
        emit(ProviderEvent::SkillsListed { session_id, skills });
    }
    if let (Some(on), Some(session_id)) = (plan_moved, session_id.clone()) {
        emit(ProviderEvent::PlanModeChanged { session_id, on });
    }
    if let (Some(mode), Some(session_id)) = (reported, session_id) {
        if fold.note_permission_mode(mode) {
            emit(ProviderEvent::ApprovalModeChanged { session_id, mode });
        }
    }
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

/// Fold a whole stream: [`step_line`] per line until EOF or a broken pipe.
pub fn pump_reader<R: BufRead>(reader: R, fold: &mut ClaudeFold, mut emit: impl FnMut(ProviderEvent)) {
    for line in reader.lines() {
        let Ok(line) = line else { break };
        step_line(fold, &line, &mut emit);
    }
}

#[cfg(test)]
mod tests {
    /// D5 B5: Claude Code's typed `authentication_failed` (the SDK's
    /// `SDKAssistantMessage.error`) settles the turn with the sign-in hint;
    /// the same words in a reply's text never do.
    #[test]
    fn a_typed_authentication_failure_settles_the_turn_signed_out() {
        let mut fold = ClaudeFold::new();
        let mut events = Vec::new();
        let line = r#"{"type":"assistant","session_id":"s1","uuid":"u1","error":"authentication_failed","message":{"id":"msg_1","role":"assistant","content":[{"type":"text","text":"Invalid API key · Please run /login"}]}}"#;
        step_line(&mut fold, line, &mut |event| events.push(event));
        assert!(events.iter().any(|event| matches!(event,
            ProviderEvent::TurnSettled { session_id, turn_id, outcome: provider::facts::TurnOutcome::Failed { signed_out: true, .. } }
                if session_id == "s1" && turn_id == "msg_1")), "{events:?}");
        let mut quiet = Vec::new();
        let words = r#"{"type":"assistant","session_id":"s1","uuid":"u2","message":{"id":"msg_2","role":"assistant","content":[{"type":"text","text":"authentication_failed is a string"}]}}"#;
        step_line(&mut fold, words, &mut |event| quiet.push(event));
        assert!(!quiet.iter().any(|event| matches!(event, ProviderEvent::TurnSettled { .. })), "text is not a signal");
    }

    use super::*;
    use aui_protocol::DiffKind;
    use crate::frame::decode_line;

    /// docs/90 7.1: every "Stopped" row in the fold's transcript, and
    /// every user bubble's text.
    fn stopped_rows_and_bubbles(fold: &ClaudeFold) -> (Vec<String>, Vec<String>) {
        let turns = &fold.builder.session().turns;
        let rows = turns
            .iter()
            .flat_map(|turn| turn.blocks().to_vec())
            .filter_map(|block| match block {
                Block::Marker { kind: MarkerKind::TurnCancelled, text } => Some(text),
                _ => None,
            })
            .collect();
        let bubbles = turns
            .iter()
            .filter_map(|turn| match turn {
                Turn::User { text, .. } => Some(text.clone()),
                _ => None,
            })
            .collect();
        (rows, bubbles)
    }

    #[test]
    fn a_result_field_in_tool_input_does_not_consume_stop() {
        let mut fold = ClaudeFold::new();
        let mut events = Vec::new();
        let assistant = r#"{"type":"assistant","session_id":"s","message":{"id":"m","content":[{"type":"text","text":"Working"}]}}"#;
        step_line(&mut fold, assistant, &mut |event| events.push(event));
        fold.note_stopping();
        let tool = r#"{"type":"assistant","session_id":"s","message":{"id":"m","content":[{"type":"tool_use","id":"tool","name":"report","input":{"result":"pending"}}]}}"#;
        step_line(&mut fold, tool, &mut |event| events.push(event));
        assert!(!events.iter().any(|event| matches!(event, ProviderEvent::TurnSettled { .. })));
        let result = r#"{"type":"result","session_id":"s","is_error":true,"result":"interrupted"}"#;
        step_line(&mut fold, result, &mut |event| events.push(event));
        assert!(events.iter().any(|event| matches!(event, ProviderEvent::TurnSettled {
            turn_id, outcome: provider::facts::TurnOutcome::Interrupted, ..
        } if turn_id == "m")), "{events:?}");
        assert_eq!(stopped_rows_and_bubbles(&fold).0, ["Stopped"]);
        assert!(!fold.builder.session().turns.iter().flat_map(Turn::blocks)
            .any(|block| matches!(block, Block::Error { .. })));
    }

    /// docs/90 7.1 (F-012, F-127): the person's Stop on Claude Code. After
    /// the reply began, the `result` ends the turn with what streamed kept
    /// and one "Stopped" row; the CLI's `[Request interrupted by user]`
    /// line — before or after that `result` — is never the person's bubble
    /// and never a second row. Stop's fallback (the child ended) draws the
    /// same row. A Stop before anything opened a turn draws nothing here:
    /// the app's early stop retracts that ask (`settle_early_stop`).
    #[test]
    fn a_stop_keeps_what_streamed_on_one_stopped_row_and_the_interrupt_note_is_no_bubble() {
        let note = r#"{"type":"user","session_id":"s","uuid":"note-1","message":{"role":"user","content":[{"type":"text","text":"[Request interrupted by user]"}]}}"#;
        let lines = fixture_lines("interrupt.jsonl");
        let result_at = lines.iter().position(|line| line.contains("\"type\":\"result\"")).expect("the stop's result");
        // The result after the note, and the note after the result.
        for note_first in [true, false] {
            let (mut fold, _) = fold_lines(&lines[..result_at]);
            fold.note_stopping();
            let mut tail: Vec<String> = lines[result_at..].to_vec();
            tail.insert(if note_first { 0 } else { 1 }, note.to_owned());
            for line in &tail {
                fold.apply(&decode_line(line).expect("decodes"));
            }
            let (rows, bubbles) = stopped_rows_and_bubbles(&fold);
            assert_eq!(rows, vec!["Stopped".to_owned()], "one row (note first: {note_first})");
            assert!(!bubbles.iter().any(|text| text.contains("interrupted")), "no bubble: {bubbles:?}");
            assert!(
                fold.builder.session().turns.iter().flat_map(|turn| turn.blocks().to_vec()).any(|block| matches!(block, Block::Text { text, .. } if text == "PROBE_OK")),
                "what streamed stays"
            );
            assert!(!fold.has_live_turn(), "the turn ended");
        }
        // Stop's fallback, mid-reply: the same one row.
        let (mut fold, _) = fold_lines(&lines[..result_at]);
        let (_, stopped) = fold.interrupt_live_turns();
        assert!(!stopped.is_empty());
        assert_eq!(stopped_rows_and_bubbles(&fold).0, vec!["Stopped".to_owned()]);
        // Before anything opened a turn: nothing to mark, nothing live.
        let first_reply = lines.iter().position(|line| line.contains("\"type\":\"assistant\"")).expect("a reply");
        let (mut fold, _) = fold_lines(&lines[..first_reply]);
        assert!(!fold.has_live_turn(), "Stop finds nothing open; the app retracts the ask");
        fold.set_live(true);
        fold.apply(&decode_line(note).expect("decodes"));
        assert!(stopped_rows_and_bubbles(&fold).0.is_empty(), "a live note with nothing open draws nothing");
    }

    /// docs/90 7.1: a stored history keeps its stops as the same row: a
    /// turn that answered ends on "Stopped"; an ask stopped before any
    /// answer gets the row on its own. The note is never a bubble, and the
    /// next ask is still its own turn. A person's message that merely
    /// mentions the phrase stays their bubble.
    #[test]
    fn a_stored_stop_reads_as_the_stopped_row() {
        let user = |uuid: &str, text: &str| format!(r#"{{"type":"user","sessionId":"s","uuid":"{uuid}","message":{{"role":"user","content":[{{"type":"text","text":"{text}"}}]}}}}"#);
        let reply = |id: &str, text: &str| format!(r#"{{"type":"assistant","sessionId":"s","uuid":"a-{id}","message":{{"id":"{id}","role":"assistant","model":"claude-haiku-4-5","content":[{{"type":"text","text":"{text}"}}]}}}}"#);
        let lines = vec![
            user("u1", "write an essay"),
            reply("m1", "The first paragraph"),
            user("n1", "[Request interrupted by user]"),
            user("u2", "never mind"),
            user("n2", "[Request interrupted by user for tool use]"),
            user("u3", "what does [Request interrupted by user] mean?"),
            reply("m3", "It is the note Claude Code writes"),
        ];
        let (mut fold, _) = fold_lines(&lines);
        fold.finish_stored_turns();
        let (rows, bubbles) = stopped_rows_and_bubbles(&fold);
        assert_eq!(rows, vec!["Stopped".to_owned(), "Stopped".to_owned()]);
        assert_eq!(bubbles, vec!["write an essay", "never mind", "what does [Request interrupted by user] mean?"]);
        let turns = &fold.builder.session().turns;
        let first = turns.iter().find(|turn| turn.id() == "m1").expect("the stopped reply");
        // docs/90 7.10: a history cut off after its last ask says so.
        let (mut cut, _) = fold_lines(&[user("u9", "write a story")]);
        cut.finish_stored_turns();
        let rows: Vec<String> = cut.builder.session().turns.iter().flat_map(|turn| turn.blocks().to_vec()).filter_map(|block| match block {
            Block::Marker { kind: MarkerKind::TurnCancelled, text } => Some(text),
            _ => None,
        }).collect();
        assert_eq!(rows, vec![provider::facts::QUIT_TEXT.to_owned()]);
        assert!(matches!(first.blocks().last(), Some(Block::Marker { kind: MarkerKind::TurnCancelled, .. })), "the row ends the reply it stopped");
    }

    /// F-127: Skip on a question card is said by the card; the turn's
    /// `permission_denials` entry for the question tool adds no
    /// "permission-denial" row. Another tool's bare denial still cards.
    #[test]
    fn a_skipped_question_draws_no_permission_denial_row() {
        let result = |tool: &str| {
            serde_json::json!({
                "type": "result",
                "session_id": "s",
                "permission_denials": [{ "tool_name": tool, "tool_use_id": "toolu_1" }],
            })
            .to_string()
        };
        let generic = |deltas: &[Delta]| {
            deltas.iter().any(|delta| matches!(delta, Delta::BlockAdded { block: Block::Generic { kind, .. }, .. } if kind == "permission-denial"))
        };
        let mut fold = ClaudeFold::new();
        let deltas = fold.apply(&decode_line(&result(ASK_TOOL)).expect("decodes"));
        assert!(!generic(&deltas), "{deltas:?}");
        let mut fold = ClaudeFold::new();
        let deltas = fold.apply(&decode_line(&result("Bash")).expect("decodes"));
        assert!(generic(&deltas), "{deltas:?}");
    }

    fn fixture_lines(name: &str) -> Vec<String> {
        let path = format!("{}/../../fixtures/claude-code/{name}", env!("CARGO_MANIFEST_DIR"));
        std::fs::read_to_string(path).expect("fixture reads").lines().map(str::to_owned).collect()
    }

    fn fold_lines(lines: &[String]) -> (ClaudeFold, Vec<Delta>) {
        let mut fold = ClaudeFold::new();
        let mut deltas = Vec::new();
        for line in lines {
            deltas.extend(fold.apply(&decode_line(line).expect("decodes")));
        }
        (fold, deltas)
    }

    /// The same fold with the live stream opted in: tool starts and turn
    /// starts take wall-clock readings.
    fn live_fold_lines(lines: &[String]) -> (ClaudeFold, Vec<Delta>) {
        let mut fold = ClaudeFold::new();
        fold.set_live(true);
        let mut deltas = Vec::new();
        for line in lines {
            deltas.extend(fold.apply(&decode_line(line).expect("decodes")));
        }
        (fold, deltas)
    }

    fn text_of(block: &Block) -> Option<&str> {
        match block {
            Block::Text { text, .. } => Some(text),
            _ => None,
        }
    }

    fn replay(name: &str) -> (ClaudeFold, Vec<Delta>) {
        fold_lines(&fixture_lines(name))
    }

    /// The line index just past the n-th `can_use_tool` control request
    /// (1-based): the point in the replay where n asks wait and nothing
    /// later has answered or run yet.
    fn nth_control_request(lines: &[String], n: usize) -> Option<usize> {
        let mut seen = 0;
        lines
            .iter()
            .position(|line| {
                let is_ask = serde_json::from_str::<serde_json::Value>(line)
                    .ok()
                    .map(|value| {
                        value.get("type").and_then(|kind| kind.as_str()) == Some("control_request")
                            && value
                                .get("request")
                                .and_then(|request| request.get("subtype"))
                                .and_then(|subtype| subtype.as_str())
                                == Some("can_use_tool")
                    })
                    .unwrap_or(false);
                if is_ask {
                    seen += 1;
                    seen == n
                } else {
                    false
                }
            })
            .map(|index| index + 1)
    }

    fn user_turns(deltas: &[Delta]) -> Vec<(&str, usize)> {
        deltas
            .iter()
            .filter_map(|delta| match delta {
                Delta::TurnStarted {
                    turn: Turn::User { text, attachments, .. },
                    ..
                } => Some((text.as_str(), attachments.len())),
                _ => None,
            })
            .collect()
    }

    fn finished_metas(deltas: &[Delta]) -> Vec<TurnMeta> {
        deltas
            .iter()
            .filter_map(|delta| match delta {
                Delta::TurnFinished { meta, .. } => Some(meta.clone()),
                _ => None,
            })
            .collect()
    }

    fn tool_updates(deltas: &[Delta]) -> Vec<Block> {
        deltas
            .iter()
            .filter_map(|delta| match delta {
                Delta::BlockUpdated { block, .. } => Some(block.clone()),
                _ => None,
            })
            .collect()
    }

    /// A submit carrying `display_text` bubbles the short text, not the
    /// whole replayed echo; without one the echo renders as before. The
    /// first fold teaches the replayed message's uuid, so a stored
    /// history replayed through a seeded fold still shows the short text.
    #[test]
    fn submit_display_text_replaces_the_replayed_bubble() {
        fn echo(uuid: &str, text: &str) -> Frame {
            Frame::UserText {
                session_id: "s".to_owned(),
                uuid: uuid.to_owned(),
                text: text.to_owned(),
                images: Vec::new(),
            }
        }
        let full = "Continuing a session handed off from Muse. Context follows.\n## Original goal\nRename Ledger to Journal";
        let short = "Handed off from Muse: Rename Ledger to Journal (1 recent turns, 0 open todos, 0 files touched)";
        // With display_text the replayed echo bubbles the short text, and
        // the uuid join learns it.
        let mut fold = ClaudeFold::new();
        fold.record_display_text(full, short);
        let deltas = fold.apply(&echo("u-1", full));
        assert_eq!(user_texts(&deltas), [short]);
        assert_eq!(
            fold.display_by_uuid.get("u-1").map(String::as_str),
            Some(short),
            "the replayed message's uuid keeps the short text"
        );
        // Without display_text the echo renders whole, as before.
        let mut fold = ClaudeFold::new();
        let deltas = fold.apply(&echo("u-2", full));
        assert_eq!(user_texts(&deltas), [full]);
        // A seeded replay fold (what `stored_history` builds after a
        // restart) still bubbles the short text for the same echo.
        let mut live = ClaudeFold::new();
        live.record_display_text(full, short);
        let mut replay = ClaudeFold::new();
        replay.set_display_overrides(live.display_overrides());
        let deltas = replay.apply(&echo("u-1", full));
        assert_eq!(user_texts(&deltas), [short]);
        // An identical display records nothing: the typed text stands.
        let mut fold = ClaudeFold::new();
        fold.record_display_text(full, full);
        let deltas = fold.apply(&echo("u-3", full));
        assert_eq!(user_texts(&deltas), [full]);
    }

    /// Defect 1, pinned on `edit.jsonl`: the replayed prompt echo folds
    /// to exactly one user turn carrying the submitted text. Removing the
    /// `UserText` arm (or the `--replay-user-messages` flag that produces
    /// the echo) fails this — the turn would show tools and reply with no
    /// bubble for what the person sent.
    #[test]
    fn user_echo_folds_to_exactly_one_user_turn() {
        let (_, deltas) = replay("edit.jsonl");
        let users = user_turns(&deltas);
        assert_eq!(users.len(), 1, "one submitted prompt, one bubble");
        assert!(users[0].0.contains("greet.txt"), "the prompt text: {}", users[0].0);
        assert_eq!(users[0].1, 0, "no attachments on this turn");
    }

    fn resume_segments() -> (Vec<String>, Vec<String>) {
        // `resume-replay.jsonl` is two child runs concatenated: two turns,
        // quit, resume, one more turn. The split is the resume's
        // `SessionStart:resume` hook — everything before is history,
        // everything after is the resumed child's stream.
        let lines = fixture_lines("resume-replay.jsonl");
        let at = lines
            .iter()
            .position(|line| line.contains("\"hook_name\":\"SessionStart:resume\""))
            .expect("the resume run starts with its own SessionStart hook");
        (lines[..at].to_vec(), lines[at..].to_vec())
    }

    fn user_texts(deltas: &[Delta]) -> Vec<&str> {
        user_turns(deltas).iter().map(|(text, _)| *text).collect()
    }

    /// `resume-replay.jsonl` (captured live: two turns, quit, resume, one
    /// more turn, all with `--replay-user-messages`): the folded session
    /// shows each user turn exactly once — history plus the new turn.
    #[test]
    fn resume_replay_folds_each_user_turn_exactly_once() {
        let (history, resumed) = resume_segments();
        // The capture's own finding, pinned: the resumed child re-emits
        // only the new turn. If a future CLI replays history on resume,
        // this fails first — revisit the seeding, not the assertion.
        let resumed_folded = fold_lines(&resumed);
        let resumed_users = user_texts(&resumed_folded.1);
        assert_eq!(resumed_users, ["Say R3"], "no history re-emitted: {resumed_users:?}");
        // And the whole session — history plus the new turn — bubbles
        // each prompt exactly once.
        let mut all = history.clone();
        all.extend(resumed.clone());
        let folded = fold_lines(&all);
        let users = user_texts(&folded.1);
        assert_eq!(users, ["Say R1", "Say R2", "Say R3"], "each turn once: {users:?}");
    }

    /// The seeded resume: history the adapter already showed (the stored
    /// transcript carries the same uuids the stream repeats — proven by
    /// the capture) is pre-marked, so the resumed stream cannot bubble it
    /// again, while the new turn still bubbles. Without the seeding the
    /// repeated echo would mint a second bubble for the same uuid.
    #[test]
    fn resume_seed_drops_repeated_history_echo_keeps_new_turn() {
        let (history, resumed) = resume_segments();
        let history_uuids: Vec<String> = history
            .iter()
            .filter_map(|line| decode_line(line).ok())
            .filter_map(|frame| match frame {
                Frame::UserText { uuid, .. } => Some(uuid),
                _ => None,
            })
            .collect();
        assert_eq!(history_uuids.len(), 2, "history holds R1 and R2");
        // Unseeded control: the resume stream bubbles its new turn — the
        // flag is load-bearing here (a flagless resume emits no echo at
        // all, probed live as R4). Seeding must not break this.
        let unseeded_folded = fold_lines(&resumed);
        let unseeded = user_texts(&unseeded_folded.1);
        assert_eq!(unseeded, ["Say R3"], "the new turn bubbles: {unseeded:?}");
        // Seeded with history: the repeated R1/R2 echoes (same uuids
        // the stored transcript carries) render nothing — history was
        // already shown elsewhere — while R3, never seen, still bubbles
        // exactly once.
        let mut fold = ClaudeFold::new();
        for uuid in &history_uuids {
            fold.mark_user_echo_seen(uuid);
        }
        fold.mark_user_echo_seen("");
        let mut deltas = Vec::new();
        for line in history.iter().chain(resumed.iter()) {
            deltas.extend(fold.apply(&decode_line(line).expect("decodes")));
        }
        assert_eq!(user_texts(&deltas), ["Say R3"], "seeded history stays silent");
        // And when history already covers everything (the stored file
        // written after the new turn landed), the repeated stream echoes
        // bubble nothing at all — but the assistant's reply still renders.
        let mut covered = ClaudeFold::new();
        for line in resumed.iter() {
            if let Ok(Frame::UserText { uuid, .. }) = decode_line(line) {
                covered.mark_user_echo_seen(&uuid);
            }
        }
        let mut redeltas = Vec::new();
        for line in &resumed {
            redeltas.extend(covered.apply(&decode_line(line).expect("decodes")));
        }
        assert!(
            user_texts(&redeltas).is_empty(),
            "covered history never re-bubbles"
        );
        let texts: Vec<&str> = redeltas
            .iter()
            .filter_map(|delta| match delta {
                Delta::BlockAdded { block, .. } => text_of(block),
                _ => None,
            })
            .collect();
        assert!(texts.contains(&"R3"), "the reply survives the seeding: {texts:?}");
    }

    /// Defect 4, pinned on `basic.jsonl` (a pre-replay capture, so no
    /// bubble is involved): the billed prompt is bare input PLUS both
    /// cache legs. `input_tokens` alone reads 10 for a ~30k prompt; the
    /// fold sums all three into `tokens_in` while keeping the cache legs
    /// informational (never added on top — that double-counts).
    #[test]
    fn tokens_in_sums_bare_input_and_both_cache_legs() {
        let (_, deltas) = replay("basic.jsonl");
        let metas = finished_metas(&deltas);
        assert!(!metas.is_empty(), "the turn finishes with a footer");
        for meta in &metas {
            assert_eq!(meta.tokens_in, 10 + 21448 + 8165, "the whole billed prompt");
            assert_eq!(meta.cache_read_tokens, Some(21448));
            assert_eq!(meta.cache_write_tokens, Some(8165));
            assert_eq!(meta.tokens_out, 57);
        }
    }

    /// `edit.jsonl`: Write then Edit fold to file cards with server-honest
    /// diff chips — `+1/−0` for the creation, `+2/−1` for the edit — and
    /// both approvals on the wire precede their runs: mid-replay both asks
    /// wait, and the full replay settles both cards to allowed as their
    /// tools run.
    #[test]
    fn edit_fixture_folds_write_and_edit_cards_with_diff_stats() {
        let lines = fixture_lines("edit.jsonl");
        let write_asked_at = nth_control_request(&lines, 1).expect("the Write ask on the wire");
        let (fold, _) = fold_lines(&lines[..write_asked_at]);
        assert_eq!(fold.pending_approvals().len(), 1, "Write asked");
        let edit_asked_at = nth_control_request(&lines, 2).expect("two asks on the wire");
        let (fold, _) = fold_lines(&lines[..edit_asked_at]);
        // The Write already ran, so only the Edit still waits: settling
        // follows each run, never the end of the turn.
        assert_eq!(fold.pending_approvals().len(), 1, "Write settled, Edit asked");
        let (fold, deltas) = replay("edit.jsonl");
        assert!(fold.pending_approvals().is_empty(), "both asks settled as their tools ran");
        let allowed = deltas
            .iter()
            .filter(|delta| {
                matches!(
                    delta,
                    Delta::BlockUpdated { block: Block::Approval { state: ApprovalState::AllowedOnce { .. }, .. }, .. }
                )
            })
            .count();
        assert_eq!(allowed, 2, "Write allowed, Edit allowed");
        let updated = tool_updates(&deltas);
        // The waiting flip lands before each completion, so the last
        // update per card is the one that ran.
        let write = updated.iter().rev().find_map(|block| match block {
            Block::ToolCall { kind: ToolKind::Write, target, status, body, diff_stat, .. } => {
                Some((target.clone(), *status, body.clone(), *diff_stat))
            }
            _ => None,
        }).expect("the Write card completes");
        assert!(write.0.ends_with("greet.txt"), "target: {}", write.0);
        assert_eq!(write.1, ToolStatus::Success);
        assert!(matches!(write.2, ToolBody::Edit { .. }), "created content as a diff");
        assert_eq!(
            write.3.map(|stat| (stat.added, stat.removed, stat.files)),
            Some((1, 0, 1)),
            "one line created"
        );
        let edit = updated.iter().rev().find_map(|block| match block {
            Block::ToolCall { kind: ToolKind::Edit, target, status, body, diff_stat, .. } => {
                Some((target.clone(), *status, body.clone(), *diff_stat))
            }
            _ => None,
        }).expect("the Edit card completes");
        assert!(edit.0.ends_with("greet.txt"), "target: {}", edit.0);
        assert_eq!(edit.1, ToolStatus::Success);
        match &edit.2 {
            ToolBody::Edit { diff } => {
                let rows: Vec<String> = diff
                    .hunks
                    .iter()
                    .flat_map(|hunk| hunk.lines.iter())
                    .map(|line| {
                        let prefix = match line.kind {
                            DiffKind::Add => "+",
                            DiffKind::Del => "-",
                            DiffKind::Context => " ",
                        };
                        format!("{prefix}{}", line.text)
                    })
                    .collect();
                assert!(rows.contains(&"-hi there".to_owned()), "rows: {rows:?}");
                assert!(rows.contains(&"+hello there".to_owned()), "rows: {rows:?}");
                assert!(rows.contains(&"+bye".to_owned()), "rows: {rows:?}");
            }
            other => panic!("the Edit body is a diff, got {other:?}"),
        }
        assert_eq!(
            edit.3.map(|stat| (stat.added, stat.removed, stat.files)),
            Some((2, 1, 1)),
            "+2/−1 chip"
        );
    }

    /// `read-search.jsonl`: the Read card counts the wire's own `numLines`
    /// and the grep run keeps its output on a shell card.
    #[test]
    fn read_search_fixture_folds_read_card_and_shell_search() {
        let (_, deltas) = replay("read-search.jsonl");
        let updated = tool_updates(&deltas);
        let read = updated.iter().find_map(|block| match block {
            Block::ToolCall { kind: ToolKind::Read, target, body, .. } => {
                Some((target.clone(), body.clone()))
            }
            _ => None,
        }).expect("the Read card completes");
        assert!(read.0.ends_with("notes.txt"), "target: {}", read.0);
        assert!(
            matches!(read.1, ToolBody::Read { lines: 3, .. }),
            "the wire's own line count: {read:?}"
        );
        let shell = updated.iter().find_map(|block| match block {
            Block::ToolCall {
                kind: ToolKind::Shell, target, status, body, ..
            } => Some((target.clone(), *status, body.clone())),
            _ => None,
        }).expect("the grep run completes");
        assert!(shell.0.contains("grep"), "the model's command: {}", shell.0);
        assert_eq!(shell.1, ToolStatus::Success);
        match &shell.2 {
            ToolBody::Shell { output_lines, exit_code, .. } => {
                assert_eq!(output_lines, &["3:gamma"]);
                assert_eq!(*exit_code, None, "success carries no exit prefix");
            }
            other => panic!("a shell body, got {other:?}"),
        }
    }

    /// `error.jsonl`: the failing run folds to an `Error` card with the
    /// CLI's own exit code parsed off its `Exit code N` prefix, and the
    /// turn still finishes. The wire asks first, so the card waits as
    /// `Pending` beside the approval before the error completes it —
    /// pending while gated, error only once it ran and failed.
    #[test]
    fn error_fixture_marks_shell_error_with_exit_code() {
        let (_, deltas) = replay("error.jsonl");
        let updated = tool_updates(&deltas);
        let shells: Vec<_> = updated
            .iter()
            .filter_map(|block| match block {
                Block::ToolCall {
                    kind: ToolKind::Shell, target, status, body, ..
                } => Some((target.clone(), *status, body.clone())),
                _ => None,
            })
            .collect();
        assert!(
            shells.iter().any(|(_, status, _)| *status == ToolStatus::Pending),
            "the gated run waits before it fails: {shells:?}"
        );
        let shell = shells.last().expect("the failed run completes its card");
        assert_eq!(shell.0, "ls /nonexistent-dir-xyz-123");
        assert_eq!(shell.1, ToolStatus::Error);
        match &shell.2 {
            ToolBody::Shell { output_lines, exit_code, .. } => {
                assert!(output_lines.iter().any(|line| line.contains("No such file")),
                    "stderr survives: {output_lines:?}");
                assert_eq!(*exit_code, Some(1), "parsed off the Exit code prefix");
            }
            other => panic!("a shell body, got {other:?}"),
        }
        assert!(!finished_metas(&deltas).is_empty(), "the turn still finishes");
    }

    /// B5: `error.jsonl` — the approved Bash run fails. The allow press
    /// settles nothing by itself; the error result settles the card to
    /// allowed-with-exit-code rather than leaving it pending forever, the
    /// tool card reads error, and nothing waits afterwards. A denial on
    /// the result frame still corrects the card to denied.
    #[test]
    fn approved_then_failed_command_ends_failed_not_pending() {
        let lines = fixture_lines("error.jsonl");
        let asked_at = nth_control_request(&lines, 1).expect("the Bash ask on the wire");
        let (mut fold, _) = fold_lines(&lines[..asked_at]);
        assert_eq!(fold.pending_approvals().len(), 1, "the Bash ask waits");
        let request = fold.pending_approvals()[0].clone();
        assert_eq!(request.tool_name, "Bash");
        // The press settles nothing: take the allow, then run the rest of
        // the capture — the failed result settles the card.
        fold.take_approval(&request.request_id).expect("the ask is answerable");
        let mut rest = Vec::new();
        for line in &lines[asked_at..] {
            rest.extend(fold.apply(&decode_line(line).expect("decodes")));
        }
        assert!(
            rest.iter().any(|delta| matches!(
                delta,
                Delta::BlockUpdated { block: Block::Approval { state: ApprovalState::AllowedOnce { exit_code: 1, .. }, .. }, .. }
            )),
            "the failed run settles the card failed-marked"
        );
        assert!(
            rest.iter().any(|delta| matches!(
                delta,
                Delta::BlockUpdated { block: Block::ToolCall { kind: ToolKind::Shell, status: ToolStatus::Error, .. }, .. }
            )),
            "the failed run completes its card as an error"
        );
        assert!(fold.pending_approvals().is_empty(), "nothing waits after the failed run");
        // A denial arriving after the error still wins: the error settle
        // kept the join for exactly this correction.
        let denied = serde_json::json!({
            "type": "result",
            "session_id": "denied-late",
            "permission_denials": [{
                "tool_name": request.tool_name,
                "tool_use_id": request.tool_use_id,
            }],
        })
        .to_string();
        let late: Vec<Delta> = fold.apply(&decode_line(&denied).expect("decodes"));
        assert!(
            late.iter().any(|delta| matches!(
                delta,
                Delta::BlockUpdated { block: Block::Approval { state: ApprovalState::Denied, .. }, .. }
            )),
            "the late denial still corrects the card to denied"
        );
    }

    /// A command the host DENIED settles its card Denied when its error
    /// result arrives — never "Allowed once · exit 1" until the turn's
    /// result frame corrects it.
    #[test]
    fn a_host_denied_command_settles_denied_on_its_error_result() {
        let lines = fixture_lines("error.jsonl");
        let asked_at = nth_control_request(&lines, 1).expect("the Bash ask on the wire");
        let (mut fold, _) = fold_lines(&lines[..asked_at]);
        let request = fold.pending_approvals()[0].clone();
        fold.take_approval(&request.request_id).expect("the ask is answerable");
        fold.note_denied(&request.request_id, Some("too risky"));
        let mut rest = Vec::new();
        for line in &lines[asked_at..] {
            rest.extend(fold.apply(&decode_line(line).expect("decodes")));
        }
        let states: Vec<&ApprovalState> = rest
            .iter()
            .filter_map(|delta| match delta {
                Delta::BlockUpdated { block: Block::Approval { state, .. }, .. } => Some(state),
                _ => None,
            })
            .collect();
        assert!(states.iter().any(|state| matches!(state, ApprovalState::Denied)), "the card settles denied: {states:?}");
        assert!(
            !states.iter().any(|state| matches!(state, ApprovalState::AllowedOnce { .. })),
            "a denied command never reads allowed: {states:?}"
        );
        let quoted = |delta: &Delta| matches!(delta, Delta::BlockUpdated { block: Block::Approval { state: ApprovalState::Denied, feedback: Some(words), .. }, .. } if words == "too risky");
        assert!(rest.iter().any(quoted), "the settled row quotes the person (F-190)");
    }

    /// `error.jsonl`: the Bash `can_use_tool` ask cards as a command — the
    /// `$ ` prompt face — while the Write ask in `approval-default.jsonl`
    /// cards as a file write (asserted in
    /// `approval_default_fixture_cards_pending_approval_then_runs`).
    #[test]
    fn bash_approval_cards_command_body_kind() {
        let (_, deltas) = replay("error.jsonl");
        let cards: Vec<Block> = deltas
            .iter()
            .filter_map(|delta| match delta {
                Delta::BlockAdded { block: card @ Block::Approval { .. }, .. } => {
                    Some(card.clone())
                }
                _ => None,
            })
            .collect();
        assert!(!cards.is_empty(), "the Bash ask cards on the transcript");
        match &cards[0] {
            Block::Approval { tool, body_kind, .. } => {
                assert_eq!(tool, "Bash");
                assert_eq!(*body_kind, ApprovalBodyKind::Command, "a Bash ask reads as a command");
            }
            other => panic!("an approval card, got {other:?}"),
        }
    }

    /// `todo.jsonl`: three TaskCreate calls plus their status moves fold
    /// to exactly one `Todo` card — opened once, rewritten after — ending
    /// with all three rows done.
    #[test]
    fn todo_fixture_keeps_one_todo_card_with_three_done_items() {
        let (_, deltas) = replay("todo.jsonl");
        let added = deltas
            .iter()
            .filter(|delta| matches!(
                delta, Delta::BlockAdded { block: Block::Todo { .. }, .. }
            ))
            .count();
        assert_eq!(added, 1, "one card no matter how many calls refine it");
        let todos: Vec<Vec<TodoItem>> = deltas
            .iter()
            .filter_map(|delta| match delta {
                Delta::BlockAdded { block: Block::Todo { items }, .. }
                | Delta::BlockUpdated { block: Block::Todo { items }, .. } => {
                    Some(items.clone())
                }
                _ => None,
            })
            .collect();
        assert!(!todos.is_empty(), "the card renders");
        let last = todos.last().expect("a card rendered");
        assert_eq!(last.len(), 3, "three tracked tasks");
        for item in last {
            assert_eq!(item.state, TodoState::Done, "row done: {}", item.label);
        }
        let labels: Vec<&str> = last.iter().map(|item| item.label.as_str()).collect();
        for want in ["List files", "Read notes.txt", "Summarize contents"] {
            assert!(labels.contains(&want), "row present: {labels:?}");
        }
        // And the work itself still cards: the list-files Bash run and
        // the notes Read completed beside the plan.
        assert!(
            tool_updates(&deltas).iter().any(|block| matches!(
                block, Block::ToolCall { kind: ToolKind::Shell, status: ToolStatus::Success, .. }
            )),
            "the plan's work still renders"
        );
    }

    /// `subagent.jsonl`: the `Agent` delegation nests the sub-agent's own
    /// blocks — its Read of notes.txt, completed — inside one `SubAgent`
    /// card, flushed before the turn finishes (the agent still runs
    /// async when the turn ends).
    #[test]
    fn subagent_fixture_nests_transcript_in_agent_card() {
        let (_, deltas) = replay("subagent.jsonl");
        let agents: Vec<Block> = deltas
            .iter()
            .filter_map(|delta| match delta {
                Delta::BlockUpdated {
                    block: nested @ Block::ToolCall { kind: ToolKind::SubAgent, .. },
                    ..
                } => Some(nested.clone()),
                _ => None,
            })
            .collect();
        assert!(!agents.is_empty(), "the delegation card completes");
        let last = agents.last().expect("a card completed");
        match last {
            Block::ToolCall { verb, target, body: ToolBody::SubAgent { turns }, .. } => {
                assert_eq!(verb, "Delegated");
                assert!(target.contains("Explore"), "target: {target}");
                assert_eq!(turns.len(), 1, "one nested turn");
                let nested_read = turns[0].blocks().iter().any(|block| matches!(
                    block,
                    Block::ToolCall { kind: ToolKind::Read, status: ToolStatus::Success, .. }
                ));
                assert!(nested_read, "the nested Read completed inside the card");
            }
            other => panic!("a SubAgent card, got {other:?}"),
        }
        // The flush lands before the finish: without it the async
        // agent's buffered work would never render.
        let finish_at = deltas
            .iter()
            .position(|delta| matches!(delta, Delta::TurnFinished { .. }))
            .expect("the turn finishes");
        let agent_update_at = deltas
            .iter()
            .position(|delta| matches!(
                delta,
                Delta::BlockUpdated {
                    block: Block::ToolCall { kind: ToolKind::SubAgent, .. },
                    ..
                }
            ))
            .expect("the card flushed");
        assert!(agent_update_at < finish_at, "nested work renders before the finish");
    }

    /// docs/90 5.14 (F-131, F-053): `synthetic-subagents.jsonl`, hand-written
    /// in the shape of the live session (three foreground `Agent` calls in
    /// parallel), with what the CLI streams inside each sub-agent: its
    /// prompt and a reminder as `user` text lines carrying
    /// `parent_tool_use_id`. Those were drawn as the person's bubbles, and
    /// each one ended the running turn (Send, no Working line) while the
    /// sub-agents ran. Now: the person's own echo is the only bubble; the
    /// parent turn opens once and finishes once, at its `result`; each
    /// sub-agent's work is in its own `Agent` card, completed.
    #[test]
    fn subagent_prompts_are_no_bubble_and_no_turn_boundary() {
        let lines = fixture_lines("synthetic-subagents.jsonl");
        let result_at = lines.iter().position(|line| line.contains(r#""type":"result""#)).expect("a result line");
        let (_, before_result) = fold_lines(&lines[..result_at]);
        let (_, deltas) = fold_lines(&lines);
        assert_eq!(
            user_texts(&deltas),
            ["run 3 subagents in parallel to review these three folders (src, tests, scripts), use a cheap model for it, then combine what they found"],
            "only the person's own words bubble"
        );
        let finished = |deltas: &[Delta]| {
            deltas.iter().filter(|delta| matches!(delta, Delta::TurnFinished { .. })).count()
        };
        assert_eq!(finished(&before_result), 0, "nothing finishes the turn while the sub-agents run");
        assert_eq!(finished(&deltas), 1, "the parent's result finishes it, once");
        let assistant_turns = deltas
            .iter()
            .filter(|delta| matches!(delta, Delta::TurnStarted { turn: Turn::Assistant { .. } }))
            .count();
        assert_eq!(assistant_turns, 1, "one assistant turn: the answer after the sub-agents is the same turn");
        for folder in ["src", "tests", "scripts"] {
            let id = format!("toolu_f131_agent_{folder}");
            let card = deltas.iter().rev().find_map(|delta| match delta {
                Delta::BlockUpdated { block: card @ Block::ToolCall { kind: ToolKind::SubAgent, id: card_id, .. }, .. }
                    if *card_id == id => Some(card.clone()),
                _ => None,
            });
            match card {
                Some(Block::ToolCall { status, body: ToolBody::SubAgent { turns }, .. }) => {
                    assert_eq!(status, ToolStatus::Success, "{folder}: the card completes");
                    assert!(
                        turns.iter().all(|turn| matches!(turn, Turn::Assistant { .. })),
                        "{folder}: no person turn nests in the card"
                    );
                    let blocks: Vec<&Block> = turns.iter().flat_map(|turn| turn.blocks()).collect();
                    assert!(
                        blocks.iter().any(|block| matches!(block, Block::ToolCall { kind: ToolKind::Shell, status: ToolStatus::Success, .. })),
                        "{folder}: the sub-agent's command nests, completed"
                    );
                    assert!(
                        blocks.iter().any(|block| matches!(block, Block::Text { text, .. } if text.contains(&format!("{folder} review")))),
                        "{folder}: the sub-agent's report nests"
                    );
                }
                other => panic!("{folder}: a completed SubAgent card, got {other:?}"),
            }
        }
    }

    fn agent_tool_frame(message: &str, tool: &str) -> String {
        serde_json::json!({
            "type": "assistant",
            "message": {
                "id": message,
                "content": [{
                    "type": "tool_use",
                    "id": tool,
                    "name": "Agent",
                    "input": {"subagent_type": "Explore", "description": tool},
                }],
            },
            "session_id": "s",
            "uuid": format!("u-{message}"),
            "parent_tool_use_id": null,
        })
        .to_string()
    }

    fn nested_text_frame(tool: &str, text: &str) -> String {
        serde_json::json!({
            "type": "assistant",
            "message": {"id": format!("{tool}-nested"), "content": [{"type": "text", "text": text}]},
            "session_id": "s",
            "uuid": format!("u-{tool}-nested"),
            "parent_tool_use_id": tool,
        })
        .to_string()
    }

    /// docs/90 7.2 (F-053 part 3): a live sub-agent's card grows as its
    /// work arrives — running, with what it has done so far — instead of
    /// staying empty until it ends; redraws are throttled, and the agent's
    /// result still draws everything, done.
    #[test]
    fn a_running_subagents_card_grows_live_and_throttled() {
        fn agent_updates(deltas: &[Delta]) -> Vec<(ToolStatus, Vec<String>)> {
            deltas
                .iter()
                .filter_map(|delta| match delta {
                    Delta::BlockUpdated {
                        block: Block::ToolCall { kind: ToolKind::SubAgent, status, body: ToolBody::SubAgent { turns }, .. },
                        ..
                    } => {
                        let texts = turns
                            .iter()
                            .flat_map(|turn| match turn {
                                Turn::Assistant { blocks, .. } => blocks.iter().filter_map(text_of).map(str::to_owned).collect(),
                                _ => Vec::new(),
                            })
                            .collect();
                        Some((*status, texts))
                    }
                    _ => None,
                })
                .collect()
        }
        let mut fold = ClaudeFold::new();
        fold.set_live(true);
        let mut step = |line: String| fold.apply(&decode_line(&line).expect("decodes"));
        assert!(agent_updates(&step(agent_tool_frame("msg-1", "toolu_a"))).is_empty(), "the call draws the card itself");
        let first = agent_updates(&step(nested_text_frame("toolu_a", "reading src")));
        assert_eq!(first, [(ToolStatus::Running, vec!["reading src".to_owned()])], "the first nested block shows at once, running");
        let burst = agent_updates(&step(nested_text_frame("toolu_a", "reading tests")));
        assert!(burst.is_empty(), "a second block inside the throttle window waits: {burst:?}");
        std::thread::sleep(AGENT_REFRESH + std::time::Duration::from_millis(20));
        let later = agent_updates(&step(nested_text_frame("toolu_a", "reading scripts")));
        assert_eq!(
            later,
            [(ToolStatus::Running, vec!["reading src".to_owned(), "reading tests".to_owned(), "reading scripts".to_owned()])],
            "after the window the card shows everything so far, still running"
        );
        let result = serde_json::json!({
            "type": "user",
            "message": {"content": [{"type": "tool_result", "tool_use_id": "toolu_a", "content": "found three things"}]},
            "session_id": "s", "uuid": "u-res", "parent_tool_use_id": null,
        })
        .to_string();
        let done = agent_updates(&step(result));
        assert_eq!(done.len(), 1, "the result draws the card once: {done:?}");
        assert_eq!(done[0].0, ToolStatus::Success);
        assert_eq!(done[0].1.len(), 3);
        // A replay draws nothing until the result: no live redraws.
        let (_, replayed) = fold_lines(&[agent_tool_frame("msg-1", "toolu_a"), nested_text_frame("toolu_a", "reading src")]);
        assert!(agent_updates(&replayed).is_empty(), "a stored replay keeps drawing at the result only");
    }

    /// docs/90 F-356: an agent started in the background answers at once
    /// that it was launched. Its card runs on past the turn until the CLI
    /// says how it ended; a child that exits takes it along.
    #[test]
    fn a_background_agent_runs_until_the_cli_says_it_ended() {
        let launched = |id: &str| {
            serde_json::json!({
                "type": "user",
                "message": {"content": [{"type": "tool_result", "tool_use_id": id, "content": "Async agent launched successfully."}]},
                "session_id": "s", "uuid": format!("u-{id}"), "parent_tool_use_id": null,
                "tool_use_result": {"isAsync": true, "status": "async_launched"},
            })
            .to_string()
        };
        let ended = |id: &str, status: &str| {
            serde_json::json!({"type": "system", "subtype": "task_notification", "task_id": "t", "tool_use_id": id, "status": status, "session_id": "s"}).to_string()
        };
        let status_of = |fold: &ClaudeFold, wanted: &str| {
            fold.builder.session().turns.iter().find_map(|turn| match turn {
                Turn::Assistant { blocks, .. } => blocks.iter().find_map(|block| match block {
                    Block::ToolCall { id, status, .. } if id == wanted => Some(*status),
                    _ => None,
                }),
                _ => None,
            })
        };
        let mut fold = ClaudeFold::new();
        fold.set_live(true);
        for id in ["toolu_a", "toolu_b", "toolu_c"] {
            fold.apply(&decode_line(&agent_tool_frame("msg-1", id)).expect("decodes"));
            fold.apply(&decode_line(&launched(id)).expect("decodes"));
            assert_eq!(status_of(&fold, id), Some(ToolStatus::Running), "launched is not done");
        }
        fold.apply(&decode_line(&ended("toolu_a", "completed")).expect("decodes"));
        fold.apply(&decode_line(&ended("toolu_b", "failed")).expect("decodes"));
        assert_eq!([status_of(&fold, "toolu_a"), status_of(&fold, "toolu_b")], [Some(ToolStatus::Success), Some(ToolStatus::Error)]);
        assert_eq!(status_of(&fold, "toolu_c"), Some(ToolStatus::Running));
        fold.abandon_live_turns("the process exited");
        assert_eq!(status_of(&fold, "toolu_c"), Some(ToolStatus::Cancelled), "it went with the child");
        // A stored history never says an agent ended: launched ends its card.
        let (stored, _) = fold_lines(&[agent_tool_frame("msg-1", "toolu_a"), launched("toolu_a")]);
        assert_eq!(status_of(&stored, "toolu_a"), Some(ToolStatus::Success));
    }

    /// docs/90 F-358: a background sub-agent's ask stays answerable past its
    /// launching turn, reads Approving on the press, and its result settles it.
    #[test]
    fn a_background_agents_ask_settles_with_its_own_result() {
        let launched = serde_json::json!({
            "type": "user",
            "message": {"content": [{"type": "tool_result", "tool_use_id": "toolu_a", "content": "Async agent launched successfully."}]},
            "session_id": "s", "uuid": "u", "parent_tool_use_id": null,
            "tool_use_result": {"isAsync": true, "status": "async_launched"},
        });
        let call = serde_json::json!({
            "type": "assistant", "parent_tool_use_id": "toolu_a", "session_id": "s",
            "message": {"id": "msg-sub", "model": "m", "content": [{"type": "tool_use", "id": "toolu_n", "name": "Bash", "input": {"command": "pnpm test"}}]},
        });
        let ask = |tool: &str, request: &str| {
            serde_json::json!({
                "type": "control_request", "request_id": request,
                "request": {"subtype": "can_use_tool", "tool_name": "Bash", "tool_use_id": tool, "input": {"command": "pnpm test"}},
            })
        };
        let answer = serde_json::json!({
            "type": "user", "parent_tool_use_id": "toolu_a", "session_id": "s", "uuid": "u2",
            "message": {"content": [{"type": "tool_result", "tool_use_id": "toolu_n", "content": "45 passed"}]},
        });
        let mut fold = ClaudeFold::new();
        fold.set_live(true);
        let outliving = std::cell::RefCell::new(Vec::new());
        let feed = |fold: &mut ClaudeFold, line: String| {
            step_line(fold, &line, &mut |event| {
                if let ProviderEvent::ApprovalOutlivesTurn { approval_id, .. } = event {
                    outliving.borrow_mut().push(approval_id);
                }
            });
        };
        feed(&mut fold, agent_tool_frame("msg-1", "toolu_a"));
        feed(&mut fold, launched.to_string());
        feed(&mut fold, call.to_string());
        feed(&mut fold, ask("toolu_n", "req-n").to_string());
        feed(&mut fold, ask("toolu_main", "req-main").to_string());
        assert_eq!(*outliving.borrow(), ["req-n"], "only the background agent's ask outlives the turn");
        let state = |fold: &ClaudeFold| match fold.builder.block(&transcript_core::builder::approval_key("req-n")) {
            Some(Block::Approval { state, .. }) => state.clone(),
            other => panic!("no card: {other:?}"),
        };
        assert!(fold.take_approval("req-n").is_some());
        assert!(!fold.pressed("req-n", "allow").is_empty());
        assert_eq!(state(&fold), ApprovalState::Approving);
        feed(&mut fold, answer.to_string());
        assert!(matches!(state(&fold), ApprovalState::AllowedOnce { exit_code: 0, .. }), "{:?}", state(&fold));
        assert!(fold.pressed("req-n", "allow").is_empty(), "a late press moves nothing");
    }

    /// Two (and three) concurrent subagents flush in tool-use id order,
    /// not hash order: the turn-end pass used to iterate a `HashMap`, so
    /// the card sequence depended on the hasher. Each id set below runs
    /// in one fresh fold and must come out sorted — over many distinct
    /// id sets a hash-ordered flush could not stay sorted every time.
    #[test]
    fn concurrent_subagents_flush_in_id_order() {
        for tools in [
            vec!["toolu_02", "toolu_01"],
            vec!["toolu_zz", "toolu_aa"],
            vec!["toolu_c", "toolu_a", "toolu_b"],
            vec!["toolu_10", "toolu_9"],
        ] {
            let mut fold = ClaudeFold::new();
            let mut deltas = Vec::new();
            // One message opens every delegation; each agent buffers one
            // nested text block; the turn ends with all agents still
            // running, so the flush — not an agent result — renders them.
            for &tool in &tools {
                let line = agent_tool_frame("msg-1", tool);
                deltas.extend(fold.apply(&decode_line(&line).expect("decodes")));
            }
            for &tool in &tools {
                let line = nested_text_frame(tool, &format!("work from {tool}"));
                deltas.extend(fold.apply(&decode_line(&line).expect("decodes")));
            }
            let end = decode_line(r#"{"type":"result","session_id":"s"}"#).expect("decodes");
            deltas.extend(fold.apply(&end));
            let flushed: Vec<&str> = deltas
                .iter()
                .filter_map(|delta| match delta {
                    Delta::BlockUpdated {
                        block: Block::ToolCall { id, kind: ToolKind::SubAgent, .. },
                        ..
                    } => Some(id.as_str()),
                    _ => None,
                })
                .collect();
            let mut sorted = tools.clone();
            sorted.sort_unstable();
            assert_eq!(flushed, sorted, "flush order is id order for {tools:?}");
        }
    }

    /// The todo-result fan-out resolves deterministically: two cards from
    /// two turns hold the same provisional key (a replayed `tool_use` id),
    /// and the creation result renames exactly the card whose message
    /// sorts first. Over many message-id pairs a hash-ordered scan could
    /// not pick the first-sorted card every time.
    #[test]
    fn todo_result_fanout_resolves_first_sorted_card() {
        for (later, earlier) in [
            ("msg-b", "msg-a"),
            ("msg-2", "msg-10"),
            ("msg-zzz", "msg-aaa"),
            ("msg-k", "msg-c"),
        ] {
            let mut fold = ClaudeFold::new();
            let mut deltas = Vec::new();
            for message in [later, earlier] {
                let line = serde_json::json!({
                    "type": "assistant",
                    "message": {
                        "id": message,
                        "content": [{
                            "type": "tool_use",
                            "id": "toolu_shared",
                            "name": "TaskCreate",
                            "input": {"subject": message},
                        }],
                    },
                    "session_id": "s",
                    "uuid": format!("u-{message}"),
                    "parent_tool_use_id": null,
                })
                .to_string();
                deltas.extend(fold.apply(&decode_line(&line).expect("decodes")));
                // Close the turn so the next call opens a second card
                // rather than refining the first.
                let end =
                    decode_line(r#"{"type":"result","session_id":"s"}"#).expect("decodes");
                deltas.extend(fold.apply(&end));
            }
            let result = serde_json::json!({
                "type": "user",
                "message": {
                    "role": "user",
                    "content": [{
                        "type": "tool_result",
                        "tool_use_id": "toolu_shared",
                        "content": "Task #7 created successfully: shared",
                    }],
                },
                "session_id": "s",
                "uuid": "u-result",
                "parent_tool_use_id": null,
            })
            .to_string();
            deltas.extend(fold.apply(&decode_line(&result).expect("decodes")));
            let updated: Vec<&str> = deltas
                .iter()
                .filter_map(|delta| match delta {
                    Delta::BlockUpdated { turn_id, block: Block::Todo { .. }, .. } => {
                        Some(turn_id.as_str())
                    }
                    _ => None,
                })
                .collect();
            assert_eq!(updated, [earlier], "the first-sorted card wins for {later}/{earlier}");
        }
    }

    /// `thinking.jsonl` (sonnet, 8-puzzle): the thinking *text* is
    /// signature-only on this wire (empty), so no thinking block folds —
    /// an empty "Thought for 0.0 s" shell is noise — and the footer counts
    /// the reasoning the wire reports: 262 thinking tokens, with the whole
    /// billed prompt in `tokens_in`. The count carries the evidence the
    /// redacted trace cannot. Remove the empty-text skip and an empty
    /// thinking card folds again.
    #[test]
    fn thinking_fixture_skips_empty_thinking_but_counts_reasoning() {
        let (_, deltas) = replay("thinking.jsonl");
        let thinking =
            deltas.iter().filter(|delta| matches!(
                delta, Delta::BlockAdded { block: Block::Thinking { .. }, .. }
            )).count();
        assert_eq!(thinking, 0, "redacted thinking folds to no block");
        let metas = finished_metas(&deltas);
        assert!(!metas.is_empty());
        for meta in &metas {
            assert_eq!(meta.reasoning_tokens, 262, "the wire's thinking count");
            assert_eq!(meta.tokens_in, 2 + 44200, "bare input plus cache creation");
            assert_eq!(meta.cache_write_tokens, Some(44200));
        }
    }

    /// `approval-default.jsonl`: the Write approval cards as pending with
    /// its own allow/deny choices, and after the allow the write runs to
    /// a completed card — the transcript shows ask-then-run, not just run.
    /// The decision itself settles nothing: the card moves only when the
    /// write's result lands.
    #[test]
    fn approval_default_fixture_cards_pending_approval_then_runs() {
        let lines = fixture_lines("approval-default.jsonl");
        let asked_at = nth_control_request(&lines, 1).expect("the Write ask on the wire");
        let (mut fold, ask_deltas) = fold_lines(&lines[..asked_at]);
        // The ask waits, exactly as the live child waits for its answer.
        // Deciding it must mint the same answer the capture sent.
        assert_eq!(fold.pending_approvals().len(), 1, "the Write ask waits");
        let request = fold.pending_approvals()[0].clone();
        assert_eq!(request.tool_name, "Write");
        let minted = crate::fold::decide_approval(&request, "allow", None)
            .expect("allow is the card's own choice");
        let sent = fixture_lines("approval-default.jsonl")
            .iter()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .filter_map(|line| line.get("frame").cloned())
            .find(|frame| {
                frame
                    .get("response")
                    .and_then(|response| response.get("request_id"))
                    .and_then(serde_json::Value::as_str)
                    == Some(request.request_id.as_str())
            })
            .expect("the capture answered this request");
        let minted_value: serde_json::Value =
            serde_json::from_str(&minted).expect("the minted answer is JSON");
        assert_eq!(&minted_value, &sent, "the decision matches the live answer");
        let approvals: Vec<Block> = ask_deltas
            .iter()
            .filter_map(|delta| match delta {
                Delta::BlockAdded { block: card @ Block::Approval { .. }, .. } => {
                    Some(card.clone())
                }
                _ => None,
            })
            .collect();
        assert_eq!(approvals.len(), 1, "one asked approval, one card");
        match &approvals[0] {
            Block::Approval { tool, state, choices, command, reason, cwd, body_kind, changes, .. } => {
                assert_eq!(tool, "Write");
                assert_eq!(*body_kind, ApprovalBodyKind::FileWrite, "a Write ask reads as a file write");
                assert_eq!(*state, ApprovalState::Pending);
                assert!(
                    choices.iter().any(|choice| choice.id == "allow")
                        && choices.iter().any(|choice| choice.id == "deny"),
                    "the card's own choices"
                );
                // The Write face names the path and carries the content —
                // never the raw input JSON, never a wire id — and where it
                // would run.
                assert_eq!(command, "/tmp/w4b/outside-claude.txt", "the path, not JSON");
                assert!(changes[0].hunks[0].lines.iter().any(|line| line.text.contains("APPROVED")), "the content: {changes:?}");
                assert!(!reason.contains("toolu_"), "no wire ids: {reason}");
                assert!(!reason.contains('{'), "no raw JSON: {reason}");
                assert!(!cwd.is_empty(), "the card names where the tool would run");
            }
            other => panic!("an approval card, got {other:?}"),
        }
        // The press itself settles nothing: take the decision, then run
        // the rest of the capture — the write's result settles the card.
        fold.take_approval(&request.request_id).expect("the ask is answerable");
        let mut rest = Vec::new();
        for line in &lines[asked_at..] {
            rest.extend(fold.apply(&decode_line(line).expect("decodes")));
        }
        assert!(
            rest.iter().any(|delta| matches!(
                delta,
                Delta::BlockUpdated { block: Block::Approval { state: ApprovalState::AllowedOnce { .. }, .. }, .. }
            )),
            "the write's result settles the decided card to allowed"
        );
        assert!(fold.pending_approvals().is_empty(), "nothing waits after the run");
        let write_done = rest
            .iter()
            .filter_map(|delta| match delta {
                Delta::BlockUpdated { block, .. } => Some(block),
                _ => None,
            })
            .chain(tool_updates(&rest).iter())
            .any(|block| matches!(
                block,
                Block::ToolCall {
                    kind: ToolKind::Write, status: ToolStatus::Success, diff_stat: Some(_), ..
                }
            ));
        assert!(write_done, "the allowed write completed with its chip");
    }

    /// `image.jsonl`: the echoed image part folds into the user turn as
    /// an image attachment, and the turn answers what it saw.
    #[test]
    fn image_fixture_accepts_image_part_on_user_turn() {
        let (_, deltas) = replay("image.jsonl");
        let users = user_turns(&deltas);
        assert_eq!(users.len(), 1);
        assert!(users[0].0.contains("three words"), "the prompt text: {}", users[0].0);
        let attachments: Vec<Attachment> = deltas
            .iter()
            .filter_map(|delta| match delta {
                Delta::TurnStarted { turn: Turn::User { attachments, .. } } => {
                    Some(attachments.clone())
                }
                _ => None,
            })
            .flatten()
            .collect();
        assert_eq!(attachments.len(), 1, "the attached PNG rides the turn");
        assert_eq!(attachments[0].name, "image-1");
        assert!(matches!(attachments[0].kind, AttachmentKind::Image));
        let rendered: Vec<&str> = deltas
            .iter()
            .filter_map(|delta| match delta {
                Delta::BlockAdded { block, .. } => text_of(block),
                _ => None,
            })
            .collect();
        assert!(
            rendered.iter().any(|text| text.contains("Bright green square")),
            "the turn saw the image: {rendered:?}"
        );
    }

    /// THE AGREEMENT TEST. `partial.jsonl` carries both lanes (deltas plus
    /// `assistant` repeats); `basic.jsonl` carries only `assistant`. Folding
    /// `partial.jsonl` with its `stream_event` lines stripped must yield
    /// deltas identical to folding it whole — the ignored lane changes
    /// nothing — and `basic.jsonl` must fold to its complete message through
    /// the same lane. That is "agree modulo streaming granularity": the two
    /// lanes describe the same content, and the fold renders it once.
    #[test]
    fn partial_and_basic_agree_modulo_streaming_granularity() {
        let partial = fixture_lines("partial.jsonl");
        let (whole_fold, whole) = fold_lines(&partial);
        let stripped: Vec<String> = partial
            .iter()
            .filter(|line| {
                serde_json::from_str::<serde_json::Value>(line)
                    .ok()
                    .and_then(|value| {
                        value.get("type").and_then(serde_json::Value::as_str).map(str::to_owned)
                    })
                    .as_deref()
                    != Some("stream_event")
            })
            .cloned()
            .collect();
        assert!(
            stripped.len() < partial.len(),
            "partial.jsonl must actually contain stream_event lines"
        );
        let (stripped_fold, _) = fold_lines(&stripped);
        // The stream lane changes how the transcript GROWS (a text block is
        // streamed, then replaced by its complete block), never what it ENDS as.
        assert_eq!(
            serde_json::to_value(whole_fold.builder.session()).expect("session serializes"),
            serde_json::to_value(stripped_fold.builder.session()).expect("session serializes"),
            "the stream_event lane must not change the finished transcript"
        );
        assert!(
            whole.iter().any(|delta| matches!(delta, Delta::BlockAdded { block: Block::Text { streaming: true, .. }, .. })),
            "the answer's text is streamed while it is written"
        );
        assert!(
            whole_fold.builder.session().turns.iter().flat_map(|turn| turn.blocks()).all(|block| !matches!(block, Block::Text { streaming: true, .. })),
            "no block is left streaming once the turn ended"
        );

        let (_, basic) = fold_lines(&fixture_lines("basic.jsonl"));
        let texts: Vec<&str> = basic
            .iter()
            .filter_map(|delta| match delta {
                Delta::BlockAdded { block, .. } => text_of(block),
                _ => None,
            })
            .collect();
        assert_eq!(texts, ["PROBE_OK"], "basic renders its whole message, no deltas needed");
        for delta in &basic {
            if let Delta::BlockAdded { block: Block::Text { streaming, .. }, .. } = delta {
                assert!(!streaming, "assistant-lane blocks are complete, never streaming");
            }
        }
    }

    /// NO DOUBLE RENDER. Every `assistant` frame's content appears exactly
    /// once in the folded transcript, although `stream_event` frames
    /// describe the same content a second time. Redacted (empty) thinking
    /// folds to no block at all, so those holes leave the count.
    #[test]
    fn partial_renders_each_assistant_message_exactly_once() {
        let partial = fixture_lines("partial.jsonl");
        let is_empty_thinking = |block: &serde_json::Value| {
            block.get("type").and_then(|kind| kind.as_str()) == Some("thinking")
                && block.get("thinking").and_then(|text| text.as_str()).is_some_and(|text| text.trim().is_empty())
        };
        let assistant_blocks: usize = partial
            .iter()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .filter(|value| {
                value.get("type").and_then(serde_json::Value::as_str) == Some("assistant")
            })
            .map(|value| {
                value
                    .get("message")
                    .and_then(|message| message.get("content"))
                    .and_then(serde_json::Value::as_array)
                    .map(|content| content.iter().filter(|block| !is_empty_thinking(block)).count())
                    .unwrap_or(0)
            })
            .sum();
        let (_, deltas) = fold_lines(&partial);
        // A streamed text block is added empty and grows; it is the SAME block
        // the complete one replaces, so it is not an extra render.
        let added = deltas
            .iter()
            .filter(|d| matches!(d, Delta::BlockAdded { .. }) && !matches!(d, Delta::BlockAdded { block: Block::Text { streaming: true, .. }, .. }))
            .count();
        let streamed = deltas.iter().filter(|d| matches!(d, Delta::BlockAdded { block: Block::Text { streaming: true, .. }, .. })).count();
        assert_eq!(
            added + streamed, assistant_blocks,
            "one rendered block per assistant content block (a streamed text block IS its complete block) — no lane doubles it"
        );
        let (final_fold, _) = fold_lines(&partial);
        let finished_texts = final_fold.builder.session().turns.iter().flat_map(|turn| turn.blocks()).filter(|block| matches!(block, Block::Text { text, .. } if text == "DONE")).count();
        assert_eq!(finished_texts, 1, "the DONE message is in the finished transcript once");

        let dones = deltas
            .iter()
            .filter(|delta| match delta {
                // Streamed first, then completed in place: one finished block.
                Delta::BlockUpdated { block: Block::Text { text, streaming: false }, .. } => text == "DONE",
                Delta::BlockAdded { block: Block::Text { text, streaming: false }, .. } => text == "DONE",
                _ => false,
            })
            .count();
        assert_eq!(dones, 1, "the DONE message renders exactly once");
        let bashes = deltas
            .iter()
            .filter(|delta| {
                matches!(
                    delta,
                    Delta::BlockAdded {
                        block: Block::ToolCall { kind: ToolKind::Shell, .. },
                        ..
                    }
                )
            })
            .count();
        assert_eq!(bashes, 1, "the Bash call renders exactly once");
    }

    #[test]
    fn tool_results_complete_their_cards() {
        let (_, deltas) = fold_lines(&fixture_lines("partial.jsonl"));
        let completed = deltas
            .iter()
            .filter(|delta| {
                matches!(
                    delta,
                    Delta::BlockUpdated {
                        block: Block::ToolCall { status: ToolStatus::Success, .. },
                        ..
                    }
                )
            })
            .count();
        assert_eq!(completed, 1, "the Bash result completes its card");
        let outputs: Vec<String> = deltas
            .iter()
            .filter_map(|delta| match delta {
                Delta::BlockUpdated {
                    block:
                        Block::ToolCall {
                            body: ToolBody::Shell { output_lines, .. },
                            ..
                        },
                    ..
                } => Some(output_lines.join("\n")),
                _ => None,
            })
            .collect();
        // docs/90 7.7: the card is up from the call's block start and
        // redrawn as its input streams (no output yet); the result fills it.
        assert_eq!(outputs.last().map(String::as_str), Some("HELLO_FROM_TOOL"));
        assert!(outputs[..outputs.len() - 1].iter().all(String::is_empty), "{outputs:?}");
    }

    /// docs/90 7.7 (F-018): a long Write shows as it is written — its card
    /// is up (running) at the block's start, names its file as soon as the
    /// path has streamed and counts the lines written so far — and the
    /// complete block replaces that card in place (one card, never two).
    #[test]
    fn a_streaming_write_shows_its_file_and_lines_as_they_arrive() {
        let event = |event: serde_json::Value| {
            serde_json::json!({"type": "stream_event", "event": event, "session_id": "s", "parent_tool_use_id": null, "uuid": "u"}).to_string()
        };
        let piece = |json: &str| event(serde_json::json!({"type": "content_block_delta", "index": 1, "delta": {"type": "input_json_delta", "partial_json": json}}));
        let lines = [
            event(serde_json::json!({"type": "message_start", "message": {"id": "msg-w"}})),
            event(serde_json::json!({"type": "content_block_start", "index": 1, "content_block": {"type": "tool_use", "id": "toolu_w", "name": "Write", "input": {}}})),
            piece("{\"file_path\": \"/w/essay"),
            piece(".md\", \"content\": \"# Calm\\n\\nInterfaces"),
            piece(" that wait.\\nThird line"),
            piece("\\u00e9\"}"),
        ];
        let mut fold = ClaudeFold::new();
        fold.set_live(true);
        let mut seen: Vec<(bool, String, ToolStatus, Option<u64>)> = Vec::new();
        for line in &lines {
            for delta in fold.apply(&decode_line(line).expect("decodes")) {
                match delta {
                    Delta::BlockAdded { block: Block::ToolCall { target, status, diff_stat, .. }, .. } => seen.push((true, target, status, diff_stat.map(|stat| stat.added))),
                    Delta::BlockUpdated { block: Block::ToolCall { target, status, diff_stat, .. }, .. } => seen.push((false, target, status, diff_stat.map(|stat| stat.added))),
                    _ => {}
                }
            }
        }
        assert!(seen[0].0, "the card is up at the block's start: {seen:?}");
        assert_eq!(seen[0].2, ToolStatus::Running);
        let last = seen.last().expect("redrawn as it streams");
        assert_eq!((last.1.as_str(), last.3), ("/w/essay.md", Some(4)), "the file and the lines written so far: {seen:?}");
        assert!(seen.iter().any(|row| row.1 == "/w/essay.md" && row.3 == Some(3)), "it grows: {seen:?}");
        let complete = serde_json::json!({
            "type": "assistant",
            "message": {"id": "msg-w", "content": [{"type": "tool_use", "id": "toolu_w", "name": "Write", "input": {"file_path": "/w/essay.md", "content": "# Calm\n\nInterfaces that wait.\nThird line"}}]},
            "session_id": "s", "uuid": "u-w", "parent_tool_use_id": null,
        })
        .to_string();
        let done = fold.apply(&decode_line(&complete).expect("decodes"));
        assert!(!done.iter().any(|delta| matches!(delta, Delta::BlockAdded { block: Block::ToolCall { .. }, .. })), "the complete block replaces the card: {done:?}");
        assert!(done.iter().any(|delta| matches!(delta, Delta::BlockUpdated { block: Block::ToolCall { target, .. }, .. } if target == "/w/essay.md")));
        assert_eq!(fold.builder.session().turns.iter().map(|turn| turn.blocks().len()).sum::<usize>(), 1, "one card");
    }

    #[test]
    fn a_partial_tool_input_reads_what_has_closed_so_far() {
        let (fields, open) = partial_input(r#"{"file_path": "/a\"b.md", "replace_all": false, "edits": [{"x": "}"}], "content": "one\ntw"#);
        assert_eq!(fields.get("file_path").and_then(serde_json::Value::as_str), Some("/a\"b.md"));
        assert_eq!(fields.len(), 1, "only closed strings: {fields:?}");
        assert_eq!(open, Some(("content".to_owned(), "one\ntw".to_owned())));
        assert_eq!(partial_input("").0.len(), 0);
        assert_eq!(partial_input("{\"comm").0.len(), 0);
    }

    /// docs/90 7.9 (F-067): Baaz's own `browser_screenshot` folds into a
    /// Browser card — running "Take a screenshot", then "Took a screenshot"
    /// with the kept picture in it, named by its file — never a collapsed
    /// "baaz · browser_screenshot" row.
    #[test]
    fn a_baaz_screenshot_is_a_browser_card_with_the_picture() {
        let call = serde_json::json!({
            "type": "assistant",
            "message": {"id": "msg-shot", "content": [{"type": "tool_use", "id": "toolu_shot", "name": "mcp__baaz__browser_screenshot", "input": {}}]},
            "session_id": "s", "uuid": "u-shot", "parent_tool_use_id": null,
        })
        .to_string();
        let text = format!("{}/state/agent-shots/s/shot-01.png. {}", mcp_bridge::browser::SCREENSHOT_SAVED, mcp_bridge::browser::SCREENSHOT_SHOWN);
        let result = serde_json::json!({
            "type": "user",
            "message": {"content": [{"type": "tool_result", "tool_use_id": "toolu_shot", "content": [
                {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "iVBORw0KGgo="}},
                {"type": "text", "text": text},
            ]}]},
            "session_id": "s", "uuid": "u-res", "parent_tool_use_id": null,
        })
        .to_string();
        let (_, deltas) = fold_lines(&[call, result]);
        let cards: Vec<(String, String, ToolStatus, ToolBody)> = deltas
            .iter()
            .filter_map(|delta| match delta {
                Delta::BlockAdded { block, .. } | Delta::BlockUpdated { block, .. } => match block {
                    Block::ToolCall { kind: ToolKind::Browser, verb, target, status, body, .. } => Some((verb.clone(), target.clone(), *status, body.clone())),
                    Block::ToolCall { kind, .. } => panic!("a Browser card, not {kind:?}"),
                    _ => None,
                },
                _ => None,
            })
            .collect();
        assert_eq!(cards.first().map(|card| (card.0.as_str(), card.2)), Some(("Take a screenshot", ToolStatus::Running)));
        let (verb, target, status, body) = cards.last().expect("settled");
        assert_eq!((verb.as_str(), target.as_str(), *status), ("Took a screenshot", "shot-01.png", ToolStatus::Success));
        assert_eq!(body, &ToolBody::Browser { action: String::new(), screenshot: Some("/state/agent-shots/s/shot-01.png".to_owned()), caption: None });
    }

    #[test]
    fn mcp_tool_names_split_into_server_and_tool() {
        let (_, deltas) = fold_lines(&fixture_lines("mcp.jsonl"));
        let mut mcps = Vec::new();
        for delta in &deltas {
            if let Delta::BlockAdded {
                block: Block::ToolCall { kind: ToolKind::Mcp { server, tool }, .. },
                ..
            } = delta
            {
                mcps.push(format!("{server}::{tool}"));
            }
        }
        assert_eq!(mcps, ["baazprobe::baaz_ping"]);
        // B12: ToolSearch is a one-line search card (header names the
        // query), never the generic dump.
        let searches = deltas
            .iter()
            .filter(|delta| matches!(
                delta,
                Delta::BlockAdded { block: Block::ToolCall { kind: ToolKind::Search, .. }, .. }
            ))
            .count();
        assert_eq!(searches, 1);
    }

    /// docs/90 6.7 (F-136): a `delegate` whose input the model wrote as
    /// broken JSON (the CLI's `__unparsedToolInput` stand-in, refused with
    /// an InputValidationError) draws as one plain sentence, never the raw
    /// key or the broken brief.
    #[test]
    fn a_call_with_broken_json_input_reads_as_a_sentence_not_its_raw_input() {
        let session = "unparsed-1";
        let raw = "{\"provider\": \"codex\", \"task\": \"Add a \\\"D";
        let lines = vec![
            serde_json::json!({
                "type": "assistant",
                "message": {
                    "model": "m", "id": "msg_1", "type": "message", "role": "assistant",
                    "content": [{
                        "type": "tool_use", "id": "toolu_bad1",
                        "name": "mcp__baaz__delegate",
                        "input": {"__unparsedToolInput": {"raw": raw, "len": 4096}},
                    }],
                },
                "parent_tool_use_id": null, "session_id": session,
                "uuid": "u-1", "timestamp": "2026-12-01T00:00:00.000Z", "request_id": "req_1",
            })
            .to_string(),
            serde_json::json!({
                "type": "user",
                "message": {"role": "user", "content": [{
                    "type": "tool_result", "tool_use_id": "toolu_bad1", "is_error": true,
                    "content": "<tool_use_error>InputValidationError: mcp__baaz__delegate was called with input that could not be parsed as JSON</tool_use_error>",
                }]},
                "parent_tool_use_id": null, "session_id": session,
                "uuid": "u-2", "timestamp": "2026-12-01T00:00:01.000Z",
            })
            .to_string(),
        ];
        let (_, deltas) = fold_lines(&lines);
        let cards: Vec<(String, Vec<(String, String)>)> = deltas
            .iter()
            .filter_map(|delta| match delta {
                Delta::BlockAdded { block: Block::ToolCall { target, body: ToolBody::Mcp { params, .. }, .. }, .. }
                | Delta::BlockUpdated { block: Block::ToolCall { target, body: ToolBody::Mcp { params, .. }, .. }, .. } => Some((target.clone(), params.clone())),
                _ => None,
            })
            .collect();
        assert!(!cards.is_empty(), "{deltas:#?}");
        for (target, params) in &cards {
            assert_eq!(target, UNPARSED_TITLE);
            assert!(params.is_empty(), "no raw input: {params:?}");
        }
        assert!(unparsed_input(&serde_json::json!({"__unparsedToolInput": {"raw": "x", "len": 1}})));
        assert!(!unparsed_input(&serde_json::json!({"task": "x"})), "a real input is not");
    }

    /// A `terminal_run` tool_use opens a shell card naming the command —
    /// never the raw `mcp__baaz__terminal_run` request — and its result
    /// completes it to "Ran in terminal · command · tab" with the run's
    /// output, exit and duration (D51).
    #[test]
    fn a_baaz_terminal_run_folds_to_a_shell_card_not_raw_json() {
        let session = "terminal-1";
        let lines = vec![
            serde_json::json!({
                "type": "assistant",
                "message": {
                    "model": "m", "id": "msg_1", "type": "message", "role": "assistant",
                    "content": [{
                        "type": "tool_use", "id": "toolu_term1",
                        "name": "mcp__baaz__terminal_run",
                        "input": {"command": "echo hi", "tab": "auto", "wait": "exit"},
                    }],
                },
                "parent_tool_use_id": null, "session_id": session,
                "uuid": "u-1", "timestamp": "2026-09-27T00:00:00.000Z", "request_id": "req_1",
            })
            .to_string(),
            serde_json::json!({
                "type": "user",
                "message": {
                    "role": "user",
                    "content": [{
                        "type": "tool_result", "tool_use_id": "toolu_term1",
                        "content": [{
                            "type": "text",
                            "text": "{\"tab\":\"t1\",\"block\":\"t1:0\",\"status\":\"exited\",\"exit_code\":0,\"duration_ms\":42,\"output\":\"hi\\n\",\"truncated_bytes\":0,\"cursor\":\"c:9\"}",
                        }],
                    }],
                },
                "parent_tool_use_id": null, "session_id": session,
                "uuid": "u-2", "timestamp": "2026-09-27T00:00:01.000Z",
            })
            .to_string(),
        ];
        let (_, deltas) = fold_lines(&lines);
        let opened = deltas
            .iter()
            .filter_map(|delta| match delta {
                Delta::BlockAdded { block: Block::ToolCall { kind, verb, target, status, .. }, .. } => {
                    Some((kind.clone(), verb.clone(), target.clone(), *status))
                }
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(
            opened,
            [(
                ToolKind::Shell,
                TERMINAL_RUNNING_VERB.to_owned(),
                "echo hi".to_owned(),
                ToolStatus::Running
            )],
            "the terminal call opens as a running shell card naming the command"
        );
        let completed = deltas
            .iter()
            .filter_map(|delta| match delta {
                Delta::BlockUpdated { block: Block::ToolCall { verb, target, status, duration_ms, body, .. }, .. } => {
                    Some((verb.clone(), target.clone(), *status, *duration_ms, body.clone()))
                }
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(completed.len(), 1, "the result completes the card");
        let (verb, target, status, duration_ms, body) = &completed[0];
        assert_eq!(verb, TERMINAL_RAN_VERB);
        assert_eq!(target, "echo hi · t1", "the command plus the tab label");
        assert_eq!(*status, ToolStatus::Success);
        assert_eq!(*duration_ms, Some(42));
        match body {
            ToolBody::Shell { output_lines, exit_code, live } => {
                assert_eq!(output_lines, &["hi".to_owned()]);
                assert_eq!(*exit_code, Some(0));
                assert!(!live);
            }
            body => panic!("a shell body, not {body:?}"),
        }
    }

    /// Q1: on the live fold a `tool_use` followed by its result completes
    /// to a card with a measured `duration_ms`; the replay fold keeps
    /// the filed `None`, so reopened history reads as it was.
    #[test]
    fn live_tool_result_carries_a_measured_duration() {
        let session = "q1-duration";
        let lines = vec![
            serde_json::json!({
                "type": "assistant",
                "message": {
                    "model": "m", "id": "msg_1", "type": "message", "role": "assistant",
                    "content": [{
                        "type": "tool_use", "id": "toolu_q1",
                        "name": "Bash",
                        "input": {"command": "cargo test"},
                    }],
                },
                "parent_tool_use_id": null, "session_id": session,
                "uuid": "u-1", "timestamp": "2026-09-27T00:00:00.000Z", "request_id": "req_1",
            })
            .to_string(),
            serde_json::json!({
                "type": "user",
                "message": {
                    "role": "user",
                    "content": [{
                        "type": "tool_result", "tool_use_id": "toolu_q1",
                        "content": [{"type": "text", "text": "ok"}],
                    }],
                },
                "parent_tool_use_id": null, "session_id": session,
                "uuid": "u-2", "timestamp": "2026-09-27T00:00:01.000Z",
            })
            .to_string(),
        ];
        let (_, live) = live_fold_lines(&lines);
        let completed = live
            .iter()
            .filter_map(|delta| match delta {
                Delta::BlockUpdated { block: Block::ToolCall { duration_ms, .. }, .. } => {
                    Some(*duration_ms)
                }
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(completed.len(), 1, "the result completes the card");
        assert!(completed[0].is_some(), "live measures the call: {completed:?}");
        let (_, replayed) = fold_lines(&lines);
        let completed = replayed
            .iter()
            .filter_map(|delta| match delta {
                Delta::BlockUpdated { block: Block::ToolCall { duration_ms, .. }, .. } => {
                    Some(*duration_ms)
                }
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(completed, [None], "replay keeps the filed None: {completed:?}");
    }

    /// Q1b: an approved command's measured `duration_ms` excludes the
    /// approval wait — the run starts at the decision, not at the
    /// `tool_use`. A command approved after 3 minutes reads seconds,
    /// never "3m 2s".
    #[test]
    fn approved_commands_measure_from_the_decision() {
        let session = "q1b-approval-duration";
        let tool_use = serde_json::json!({
            "type": "assistant",
            "message": {
                "model": "m", "id": "msg_1", "type": "message", "role": "assistant",
                "content": [{
                    "type": "tool_use", "id": "toolu_q1b",
                    "name": "Bash",
                    "input": {"command": "sleep 2"},
                }],
            },
            "parent_tool_use_id": null, "session_id": session,
            "uuid": "u-1", "timestamp": "2026-09-27T00:00:00.000Z", "request_id": "req_1",
        })
        .to_string();
        let result = serde_json::json!({
            "type": "user",
            "message": {
                "role": "user",
                "content": [{
                    "type": "tool_result", "tool_use_id": "toolu_q1b",
                    "content": [{"type": "text", "text": "ok"}],
                }],
            },
            "parent_tool_use_id": null, "session_id": session,
            "uuid": "u-2", "timestamp": "2026-09-27T00:03:02.000Z",
        })
        .to_string();
        let mut fold = ClaudeFold::new();
        fold.set_live(true);
        fold.apply(&decode_line(&tool_use).expect("decodes"));
        // The person takes 3 minutes to approve: the card waited that long.
        fold.tools.get_mut("toolu_q1b").expect("the tool_use cards").started =
            std::time::Instant::now()
                .checked_sub(std::time::Duration::from_secs(180))
                .expect("backdates");
        fold.apply(&Frame::ControlRequest(ApprovalRequest {
            request_id: "req-q1b".to_owned(),
            tool_name: "Bash".to_owned(),
            display_name: "Bash".to_owned(),
            mcp_server: None,
            input: serde_json::json!({"command": "sleep 2"}),
            description: String::new(),
            decision_reason: String::new(),
            tool_use_id: "toolu_q1b".to_owned(),
            suggestions: Vec::new(),
        }));
        fold.take_approval("req-q1b").expect("answerable");
        let settled = fold.apply(&decode_line(&result).expect("decodes"));
        let durations = settled
            .iter()
            .filter_map(|delta| match delta {
                Delta::BlockUpdated { block: Block::ToolCall { duration_ms, .. }, .. } => {
                    Some(*duration_ms)
                }
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(durations.len(), 1, "the result completes the card");
        let measured = durations[0].expect("live measures the call");
        assert!(measured < 60_000, "the 3-minute wait is excluded, got {measured} ms");
        assert!(
            settled.iter().any(|delta| matches!(
                delta,
                Delta::BlockUpdated { block: Block::Approval { state: ApprovalState::AllowedOnce { .. }, .. }, .. }
            )),
            "the result still settles the decided card to allowed"
        );
    }

    /// Q1: a live assistant turn starts stamped (its rows tick from
    /// there); a replayed turn keeps `None`, as today.
    #[test]
    fn live_turns_start_stamped_while_replays_stay_unstamped() {
        let line = serde_json::json!({
            "type": "assistant",
            "message": {
                "model": "m", "id": "msg_live", "type": "message", "role": "assistant",
                "content": [{"type": "text", "text": "hi"}],
            },
            "parent_tool_use_id": null, "session_id": "q1-stamp",
            "uuid": "u-1", "timestamp": "2026-09-27T00:00:00.000Z", "request_id": "req_1",
        })
        .to_string();
        let (_, live) = live_fold_lines(std::slice::from_ref(&line));
        let stamped = live
            .iter()
            .filter_map(|delta| match delta {
                Delta::TurnStarted { turn: Turn::Assistant { timestamp, .. } } => Some(*timestamp),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(stamped.len(), 1, "the turn announces once");
        assert!(stamped[0].is_some(), "live stamps the turn start: {stamped:?}");
        let (_, replayed) = fold_lines(&[line]);
        let stamped = replayed
            .iter()
            .filter_map(|delta| match delta {
                Delta::TurnStarted { turn: Turn::Assistant { timestamp, .. } } => Some(*timestamp),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(stamped, [None], "replay keeps None: {stamped:?}");
    }

    /// docs/90 2.10 (F-094): Claude asks for two Bash calls at once. Each
    /// `can_use_tool` request gets its own pending card, in arrival order,
    /// and neither gated row reads Running while it waits.
    #[test]
    fn two_parked_permission_requests_each_get_a_card() {
        let tool_use = |id: &str, command: &str| {
            serde_json::json!({
                "type": "assistant",
                "message": {"id": "msg-two", "content": [{
                    "type": "tool_use", "id": id, "name": "Bash",
                    "input": {"command": command, "description": command},
                }]},
                "session_id": "s", "uuid": format!("u-{id}"), "parent_tool_use_id": null,
            })
            .to_string()
        };
        let ask = |request: &str, id: &str, command: &str| {
            serde_json::json!({
                "type": "control_request",
                "request_id": request,
                "request": {
                    "subtype": "can_use_tool", "tool_name": "Bash",
                    "input": {"command": command, "description": command},
                    "permission_suggestions": [], "tool_use_id": id,
                },
            })
            .to_string()
        };
        let lines = vec![
            tool_use("toolu_a", "cat plugins.json"),
            tool_use("toolu_b", "git fetch"),
            ask("req_a", "toolu_a", "cat plugins.json"),
            ask("req_b", "toolu_b", "git fetch"),
        ];
        let (fold, deltas) = live_fold_lines(&lines);
        let pending: Vec<&str> = fold.pending_approvals().iter().map(|r| r.request_id.as_str()).collect();
        assert_eq!(pending, ["req_a", "req_b"], "both wait, in arrival order");
        let cards: Vec<&str> = deltas
            .iter()
            .filter_map(|delta| match delta {
                Delta::BlockAdded { block: Block::Approval { id, state: ApprovalState::Pending, .. }, .. } => Some(id.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(cards, ["req_a", "req_b"], "one card each, in arrival order: {deltas:?}");
        for id in ["toolu_a", "toolu_b"] {
            let last = deltas.iter().rev().find_map(|delta| match delta {
                Delta::BlockAdded { block: Block::ToolCall { id: tool, status, .. }, .. }
                | Delta::BlockUpdated { block: Block::ToolCall { id: tool, status, .. }, .. }
                    if tool == id =>
                {
                    Some(*status)
                }
                _ => None,
            });
            assert_eq!(last, Some(ToolStatus::Pending), "{id} waits, never Running");
        }
    }

    /// docs/90 2.10 (F-094 as recorded): Claude asked for two Bash calls at
    /// once and parked only the first — the CLI asks for a call that is not
    /// safe to run alongside another only after the one before it is
    /// answered. The second call waits behind the person's answer, so its
    /// row reads waiting (Pending), never Running; when the first call's
    /// result comes back it runs, or asks for itself with its own card.
    #[test]
    fn a_call_queued_behind_a_parked_ask_reads_waiting() {
        let tool_use = |id: &str, command: &str| {
            serde_json::json!({
                "type": "assistant",
                "message": {"id": "msg-two", "content": [{
                    "type": "tool_use", "id": id, "name": "Bash",
                    "input": {"command": command, "description": command},
                }]},
                "session_id": "s", "uuid": format!("u-{id}"), "parent_tool_use_id": null,
            })
            .to_string()
        };
        let ask = |request: &str, id: &str, command: &str| {
            serde_json::json!({
                "type": "control_request",
                "request_id": request,
                "request": {
                    "subtype": "can_use_tool", "tool_name": "Bash",
                    "input": {"command": command, "description": command},
                    "permission_suggestions": [], "tool_use_id": id,
                },
            })
            .to_string()
        };
        let result = |id: &str| {
            serde_json::json!({
                "type": "user",
                "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": id, "content": "ok"}]},
                "session_id": "s", "uuid": format!("r-{id}"), "parent_tool_use_id": null,
            })
            .to_string()
        };
        let status_of = |deltas: &[Delta], id: &str| {
            deltas.iter().rev().find_map(|delta| match delta {
                Delta::BlockAdded { block: Block::ToolCall { id: tool, status, .. }, .. }
                | Delta::BlockUpdated { block: Block::ToolCall { id: tool, status, .. }, .. }
                    if tool == id =>
                {
                    Some(*status)
                }
                _ => None,
            })
        };
        let lines = vec![
            tool_use("toolu_a", "cat plugins.json"),
            tool_use("toolu_b", "git fetch"),
            ask("req_a", "toolu_a", "cat plugins.json"),
        ];
        let (mut fold, mut deltas) = live_fold_lines(&lines);
        assert_eq!(status_of(&deltas, "toolu_a"), Some(ToolStatus::Pending), "the asked call waits on its card");
        assert_eq!(status_of(&deltas, "toolu_b"), Some(ToolStatus::Pending), "the queued call waits too, never Running");
        // A call that arrives while the ask is parked waits as well.
        deltas.extend(fold.apply(&decode_line(&tool_use("toolu_c", "ls")).expect("decodes")));
        assert_eq!(status_of(&deltas, "toolu_c"), Some(ToolStatus::Pending), "a later call waits behind the ask");
        // Answered: the first call's result comes back; the queued ones
        // are on their way again (they run, or ask for themselves).
        fold.take_approval("req_a").expect("the ask is answerable");
        let mut after = fold.apply(&decode_line(&result("toolu_a")).expect("decodes"));
        assert_eq!(status_of(&after, "toolu_b"), Some(ToolStatus::Running), "released once nothing waits on the person");
        assert_eq!(status_of(&after, "toolu_c"), Some(ToolStatus::Running));
        // The second asks for itself: its own card, its row waits again.
        after.extend(fold.apply(&decode_line(&ask("req_b", "toolu_b", "git fetch")).expect("decodes")));
        assert_eq!(status_of(&after, "toolu_b"), Some(ToolStatus::Pending));
        assert!(
            after.iter().any(|delta| matches!(delta, Delta::BlockAdded { block: Block::Approval { id, .. }, .. } if id == "req_b")),
            "its own card"
        );
    }

    /// The `terminal_run` approval asks with the command itself, never "baaz · Terminal Run (mcp__baaz__terminal_run)" (D51).
    #[test]
    fn a_terminal_run_approval_names_the_command() {
        let lines = vec![
            serde_json::json!({
                "type": "control_request",
                "request_id": "req_ask_1",
                "request": {
                    "subtype": "can_use_tool",
                    "tool_name": "mcp__baaz__terminal_run",
                    "mcp_server": {"name": "baaz", "source": "dynamic"},
                    "display_name": "Terminal Run",
                    "input": {"command": "echo hi", "tab": "auto"},
                    "permission_suggestions": [],
                    "tool_use_id": "toolu_term1",
                },
            })
            .to_string(),
        ];
        let (fold, deltas) = fold_lines(&lines);
        assert_eq!(fold.pending_approvals().len(), 1, "the ask waits");
        let commands = deltas
            .iter()
            .filter_map(|delta| match delta {
                Delta::BlockAdded { block: Block::Approval { command, .. }, .. } => Some(command.clone()),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(commands, ["echo hi".to_owned()]);
    }

    #[test]
    fn bidi_finishes_two_turns_with_costed_metas() {
        let (_, deltas) = fold_lines(&fixture_lines("bidi.jsonl"));
        let finished: Vec<&TurnMeta> = deltas
            .iter()
            .filter_map(|delta| match delta {
                Delta::TurnFinished { meta, .. } => Some(meta),
                _ => None,
            })
            .collect();
        assert_eq!(finished.len(), 2, "two result frames finish two turns");
        for meta in finished {
            assert!(meta.cost_usd > 0.0);
            assert!(meta.tokens_out > 0);
        }
    }

    /// Q2: the finished turn names the model that answered. The result's
    /// `modelUsage` lists the Haiku sub-call first, but the assistant
    /// message answered on Opus — so the turn's meta reads Opus, and the
    /// session model is untouched by the result.
    #[test]
    fn finished_turn_names_the_answering_model_not_the_subcall() {
        let lines = [
            r#"{"type":"system","subtype":"init","session_id":"s","model":"opus","cwd":"/tmp","tools":[]}"#.to_owned(),
            r#"{"type":"assistant","session_id":"s","uuid":"u-1","message":{"id":"msg-1","model":"claude-opus-4-1-20250822","content":[{"type":"text","text":"done"}]}}"#.to_owned(),
            r#"{"type":"result","session_id":"s","result":"done","usage":{"input_tokens":10,"output_tokens":510},"total_cost_usd":0.01,"duration_ms":100,"model":null,"modelUsage":{"claude-haiku-4-5-20251001":{"inputTokens":5,"outputTokens":500},"claude-opus-4-1-20250822":{"inputTokens":5,"outputTokens":10}}}"#.to_owned(),
        ];
        let (fold, deltas) = fold_lines(&lines);
        let metas = finished_metas(&deltas);
        assert_eq!(metas.len(), 1, "one result finishes one turn");
        assert_eq!(metas[0].model, "claude-opus-4-1-20250822");
        assert_eq!(fold.model(), Some("opus"), "the result never rewrites the session model");
    }

    /// Q2b: a `<synthetic>` assistant message never becomes the turn
    /// model. The message carries the placeholder while the result's
    /// `modelUsage` names Opus — so the finished turn reads Opus, falling
    /// back to the next source; with no result model at all it falls
    /// further back to the session's init model.
    #[test]
    fn synthetic_message_model_falls_back_to_the_next_source() {
        let lines = [
            r#"{"type":"system","subtype":"init","session_id":"s","model":"opus","cwd":"/tmp","tools":[]}"#.to_owned(),
            r#"{"type":"assistant","session_id":"s","uuid":"u-1","message":{"id":"msg-1","model":"<synthetic>","content":[{"type":"text","text":"done"}]}}"#.to_owned(),
            r#"{"type":"result","session_id":"s","result":"done","usage":{"input_tokens":10,"output_tokens":10},"total_cost_usd":0.01,"duration_ms":100,"model":null,"modelUsage":{"claude-opus-4-1-20250822":{"inputTokens":5,"outputTokens":10}}}"#.to_owned(),
        ];
        let (fold, deltas) = fold_lines(&lines);
        let metas = finished_metas(&deltas);
        assert_eq!(metas.len(), 1, "one result finishes one turn");
        assert_eq!(
            metas[0].model, "claude-opus-4-1-20250822",
            "the placeholder never claims the turn, drew {:?}",
            metas[0].model
        );
        assert_eq!(fold.model(), Some("opus"), "the result never rewrites the session model");
        let lines = [
            r#"{"type":"system","subtype":"init","session_id":"s","model":"opus","cwd":"/tmp","tools":[]}"#.to_owned(),
            r#"{"type":"assistant","session_id":"s","uuid":"u-1","message":{"id":"msg-1","model":"<synthetic>","content":[{"type":"text","text":"done"}]}}"#.to_owned(),
            r#"{"type":"result","session_id":"s","result":"done","usage":{"input_tokens":10,"output_tokens":10},"total_cost_usd":0.01,"duration_ms":100}"#.to_owned(),
        ];
        let (_, deltas) = fold_lines(&lines);
        let metas = finished_metas(&deltas);
        assert_eq!(metas.len(), 1, "one result finishes one turn");
        assert_eq!(
            metas[0].model, "opus",
            "with no model anywhere the init model answers, drew {:?}",
            metas[0].model
        );
    }

    #[test]
    fn pump_reader_is_the_shared_stream_path() {
        // The fixture tests must exercise the same code path the child
        // does: fold the file through `pump_reader` and compare against the
        // direct fold above.
        let path = format!("{}/../../fixtures/claude-code/partial.jsonl", env!("CARGO_MANIFEST_DIR"));
        let file = std::fs::File::open(path).expect("fixture reads");
        let mut fold = ClaudeFold::new();
        let mut events = Vec::new();
        pump_reader(std::io::BufReader::new(file), &mut fold, |event| events.push(event));
        let via_pump: Vec<Delta> = events
            .into_iter()
            .flat_map(|event| match event {
                ProviderEvent::Deltas { deltas, .. } => deltas,
                _ => Vec::new(),
            })
            .collect();
        let (_, direct) = fold_lines(&fixture_lines("partial.jsonl"));
        assert_eq!(via_pump, direct);
        // Every emitted event names the fixture's session.
        let file = std::fs::File::open(format!(
            "{}/../../fixtures/claude-code/partial.jsonl",
            env!("CARGO_MANIFEST_DIR")
        ))
        .expect("fixture reads");
        let mut fold = ClaudeFold::new();
        pump_reader(std::io::BufReader::new(file), &mut fold, |event| {
            if let ProviderEvent::Deltas { session_id, .. } = event {
                assert_eq!(session_id.as_deref(), Some("96b540fe-c0a9-4347-9106-d1eb0e88ac49"));
            }
        });
    }

    fn permission_child_lines() -> Vec<String> {
        let path = format!(
            "{}/../../fixtures/claude-code/permission.jsonl",
            env!("CARGO_MANIFEST_DIR")
        );
        std::fs::read_to_string(path)
            .expect("fixture reads")
            .lines()
            .filter_map(|line| {
                let value: serde_json::Value =
                    serde_json::from_str(line).expect("fixture is JSON");
                // Host-sent envelope lines are answers, not child output.
                if value.get("_dir").is_some() { None } else { Some(line.to_owned()) }
            })
            .collect()
    }

    /// THE HANG TEST, fold half. Replaying the child's side of the fixture
    /// must leave the permission request pending with a card on the
    /// transcript: a reader that only folded `assistant`/`stream_event`
    /// would leave nothing pending, and the child would wait forever.
    /// Deciding moves the request off the answerable queue exactly once
    /// without moving the card; the PONG result then settles the card to
    /// allowed — decided never means resolved.
    #[test]
    fn permission_request_stays_pending_until_decided() {
        let lines = permission_child_lines();
        let asked_at = nth_control_request(&lines, 1).expect("the ask on the wire");
        let (mut fold, _) = fold_lines(&lines[..asked_at]);
        let request_id = {
            let pending = fold.pending_approvals();
            assert_eq!(pending.len(), 1, "the can_use_tool request must surface, not fold away");
            let request = &pending[0];
            assert_eq!(request.tool_name, "mcp__baaz__ping");
            assert_eq!(request.tool_use_id, "toolu_01CPKoR3sS6ZvHfqgQtJWZU5");
            request.request_id.clone()
        };
        // The card is on the transcript too: a pending approval, not prose.
        let (_, ask_deltas) = fold_lines(&lines[..asked_at]);
        let cards = ask_deltas
            .iter()
            .filter(|delta| {
                matches!(
                    delta,
                    Delta::BlockAdded {
                        block: Block::Approval { state: aui_protocol::ApprovalState::Pending, .. },
                        ..
                    }
                )
            })
            .count();
        assert_eq!(cards, 1, "one pending approval card on the transcript");
        // Deciding takes it off the pending set exactly once — and moves
        // no card: the decision queues the answer line, nothing more.
        let taken = fold.take_approval(&request_id);
        assert!(taken.is_some());
        assert!(fold.pending_approvals().is_empty());
        assert!(fold.take_approval(&request_id).is_none());
        let mut settled = Vec::new();
        for line in &lines[asked_at..] {
            settled.extend(fold.apply(&decode_line(line).expect("decodes")));
        }
        assert!(
            settled.iter().any(|delta| matches!(
                delta,
                Delta::BlockUpdated { block: Block::Approval { state: ApprovalState::AllowedOnce { .. }, .. }, .. }
            )),
            "the PONG result settles the decided card to allowed: {settled:?}"
        );
        assert!(
            !settled.iter().any(|delta| matches!(
                delta,
                Delta::BlockAdded { block: Block::Approval { .. }, .. }
            )),
            "settling updates the card, never cards twice"
        );
    }

    /// Decisions are explicit and typed: allow and deny render their wire
    /// lines, anything else is rejected with the offered choices named.
    #[test]
    fn decisions_are_explicit_allow_or_deny() {
        let lines = permission_child_lines();
        let asked_at = nth_control_request(&lines, 1).expect("the ask on the wire");
        let (fold, _) = fold_lines(&lines[..asked_at]);
        let request = fold.pending_approvals()[0].clone();
        let allow = decide_approval(&request, "allow", None).expect("allow decides");
        let written: serde_json::Value = serde_json::from_str(&allow).expect("encodes JSON");
        assert_eq!(
            written
                .get("response")
                .and_then(|response| response.get("response"))
                .and_then(|response| response.get("behavior"))
                .and_then(serde_json::Value::as_str),
            Some("allow")
        );
        // An empty reason (Deny, then Send with nothing typed) must never
        // reach the CLI as an empty message: the API rejects the empty error
        // tool_result and the turn dies with a 400.
        for blank in [Some(""), Some("   ")] {
            let line = decide_approval(&request, "deny", blank).expect("blank deny decides");
            let written: serde_json::Value = serde_json::from_str(&line).expect("encodes JSON");
            assert_eq!(
                written.pointer("/response/response/message").and_then(serde_json::Value::as_str),
                Some(crate::frame::DENY_WITHOUT_REASON)
            );
        }
        let deny = decide_approval(&request, "deny", Some("too risky")).expect("deny decides");
        let written: serde_json::Value = serde_json::from_str(&deny).expect("encodes JSON");
        assert_eq!(
            written
                .get("response")
                .and_then(|response| response.get("response"))
                .and_then(|response| response.get("message"))
                .and_then(serde_json::Value::as_str),
            Some("The user denied this tool call. They said: too risky")
        );
        let error = decide_approval(&request, "maybe", None).expect_err("no third choice");
        assert!(error.to_string().contains("allow"));
    }

    /// An unrecognised control subtype is recorded and carded — surfaced in
    /// the transcript, never dropped, never panicked on.
    #[test]
    fn unknown_control_subtype_is_surfaced_not_dropped() {
        let mut fold = ClaudeFold::new();
        let frame = decode_line(
            r#"{"type":"control_request","request_id":"req-x","request":{"subtype":"frobnicate"}}"#,
        )
        .expect("decodes");
        let deltas = fold.apply(&frame);
        assert_eq!(fold.unknown_control(), &[("req-x".to_owned(), "frobnicate".to_owned())]);
        assert!(
            deltas.iter().any(|delta| matches!(
                delta,
                Delta::BlockAdded { block: Block::Generic { kind, .. }, .. }
                if kind.contains("frobnicate")
            )),
            "the unknown subtype must appear on the transcript: {deltas:?}"
        );
        // …and it never lands in the pending set: nothing known to decide.
        assert!(fold.pending_approvals().is_empty());
    }

    /// The permission turn's `result` frame finishes with the provider's
    /// real cost in the footer meta — never the muse `0.0` literal.
    #[test]
    fn permission_turn_finishes_with_real_cost() {
        let (_, deltas) = fold_lines(&permission_child_lines());
        let metas: Vec<&TurnMeta> = deltas
            .iter()
            .filter_map(|delta| match delta {
                Delta::TurnFinished { meta, .. } => Some(meta),
                _ => None,
            })
            .collect();
        assert!(!metas.is_empty(), "the result frame finishes turns");
        let last = metas.last().expect("a finish");
        assert!(
            (last.cost_usd - 0.0188967).abs() < 1e-9,
            "real total_cost_usd in the meta: {}",
            last.cost_usd
        );
        // The PONG tool result still completes its MCP card.
        let pongs = deltas
            .iter()
            .filter(|delta| match delta {
                Delta::BlockUpdated {
                    block:
                        Block::ToolCall {
                            body: ToolBody::Mcp { result_json, .. },
                            status: ToolStatus::Success,
                            ..
                        },
                    ..
                } => result_json.contains("PONG"),
                _ => false,
            })
            .count();
        assert_eq!(pongs, 1, "the allowed tool's PONG completes its card");
    }

    /// A `result` carrying denials with no turn open still cards them: the
    /// card opens its own turn rather than vanishing. Pinned to the real
    /// deny capture — the refusal the owner actually saw — never a
    /// hand-written literal whose names could drift off the wire.
    #[test]
    fn result_denials_card_when_no_turn_open() {
        let result_line = fixture_lines("permission-deny.jsonl")
            .iter()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .filter(|value| value.get("_dir").is_none())
            .find(|value| {
                value.get("type").and_then(serde_json::Value::as_str) == Some("result")
            })
            .expect("the deny fixture carries a child result frame")
            .to_string();
        let frame = decode_line(&result_line).expect("decodes");
        match &frame {
            crate::frame::Frame::TurnResult { permission_denials, total_cost_usd, .. } => {
                assert!(
                    (total_cost_usd - 0.0696295).abs() < 1e-9,
                    "real cost, not 0.0: {total_cost_usd}"
                );
                assert_eq!(
                    permission_denials,
                    &vec![crate::frame::PermissionDenial {
                        tool_name: "mcp__baaz__ping".into(),
                        tool_use_id: "toolu_01XqHeZeKksDmhf4miPM8P5C".into(),
                        tool_input: serde_json::json!({}),
                    }]
                );
            }
            other => panic!("result must decode, got {other:?}"),
        }
        // No turn open: a bare result, the path the old code dropped.
        let mut fold = ClaudeFold::new();
        let deltas = fold.apply(&frame);
        assert!(
            deltas.iter().any(|delta| matches!(
                delta,
                Delta::BlockAdded { block: Block::Generic { kind, status, .. }, .. }
                if kind == "permission-denial" && status == "denied"
            )),
            "the denial must card even with no turn open: {deltas:?}"
        );
        // No wire ids in user-facing text: the card names the refused
        // tool, never its `toolu_…` id.
        assert!(
            deltas.iter().any(|delta| match delta {
                Delta::BlockAdded {
                    block: Block::Generic { text, .. },
                    ..
                } => text.contains("mcp__baaz__ping") && !text.contains("toolu_"),
                _ => false,
            }),
            "the card names the refused tool, never its id: {deltas:?}"
        );
        assert!(
            deltas.iter().any(|delta| matches!(delta, Delta::TurnStarted { .. })),
            "a synthetic turn opens so the card is never dangling: {deltas:?}"
        );
        assert!(
            deltas.iter().any(|delta| matches!(delta, Delta::TurnFinished { .. })),
            "the synthetic turn still finishes with its costed meta: {deltas:?}"
        );
    }

    /// An unknown control subtype is answerable: it queues for a decision,
    /// the caller decides, a `control_response` line is minted, and the
    /// claim runs exactly once.
    #[test]
    fn unknown_control_request_can_be_answered() {
        let mut fold = ClaudeFold::new();
        let frame = decode_line(
            r#"{"type":"control_request","request_id":"req-x","request":{"subtype":"frobnicate"}}"#,
        )
        .expect("decodes");
        let deltas = fold.apply(&frame);
        assert!(
            deltas.iter().any(|delta| matches!(
                delta,
                Delta::BlockAdded { block: Block::Generic { kind, .. }, .. }
                if kind.contains("frobnicate")
            )),
            "the unknown subtype must appear on the transcript: {deltas:?}"
        );
        assert_eq!(fold.pending_unknown().len(), 1, "the request must queue, not just card");
        assert_eq!(fold.pending_unknown()[0].request_id, "req-x");
        assert_eq!(fold.pending_unknown()[0].subtype, "frobnicate");
        let request = fold.take_unknown("req-x").expect("a received request is answerable");
        let line =
            decide_unknown_approval(&request, "deny", Some("no such tool")).expect("refusal mints");
        let written: serde_json::Value = serde_json::from_str(&line).expect("encodes JSON");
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
        assert!(fold.take_unknown("req-x").is_none(), "claimed exactly once");
        assert!(fold.pending_unknown().is_empty());
        let error = decide_unknown_approval(&request, "maybe", None).expect_err("no third choice");
        assert!(error.to_string().contains("allow"));
    }

    /// W8 helpers: the assistant turns a replay opened, and how each one
    /// finished.
    fn assistant_ids(deltas: &[Delta]) -> Vec<&str> {
        deltas
            .iter()
            .filter_map(|delta| match delta {
                Delta::TurnStarted { turn: Turn::Assistant { id, .. } } => Some(id.as_str()),
                _ => None,
            })
            .collect()
    }

    fn finishes(deltas: &[Delta]) -> Vec<(&str, &TurnMeta)> {
        deltas
            .iter()
            .filter_map(|delta| match delta {
                Delta::TurnFinished { turn_id, meta } => Some((turn_id.as_str(), meta)),
                _ => None,
            })
            .collect()
    }

    /// The first `assistant` message id in a fixture: the turn id a
    /// single-turn fold must open, live and on replay alike.
    fn first_message_id(lines: &[String]) -> String {
        lines
            .iter()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .filter(|value| {
                value.get("type").and_then(serde_json::Value::as_str) == Some("assistant")
            })
            .filter_map(|value| {
                value
                    .get("message")
                    .and_then(|message| message.get("id"))
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned)
            })
            .next()
            .expect("the fixture carries an assistant message")
    }

    /// The `result` frames in a fixture, in order, as the totals the fold
    /// must report exactly once per turn: `(tokens_in, tokens_out,
    /// reasoning, cost, model, duration_ms)`.
    fn result_totals(lines: &[String]) -> Vec<(u64, u64, u64, f64, String, u64)> {
        lines
            .iter()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .filter(|value| {
                value.get("type").and_then(serde_json::Value::as_str) == Some("result")
            })
            .map(|value| {
                let usage = value.get("usage").cloned().unwrap_or(serde_json::Value::Null);
                let uint = |key: &str| usage.get(key).and_then(serde_json::Value::as_u64).unwrap_or(0);
                let tokens_in = uint("input_tokens")
                    + uint("cache_read_input_tokens")
                    + uint("cache_creation_input_tokens");
                let reasoning = usage
                    .get("output_tokens_details")
                    .and_then(|details| details.get("thinking_tokens"))
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or(0);
                let model = value
                    .get("modelUsage")
                    .and_then(serde_json::Value::as_object)
                    .and_then(|usage| usage.keys().next().cloned())
                    .unwrap_or_default();
                (
                    tokens_in,
                    uint("output_tokens"),
                    reasoning,
                    value.get("total_cost_usd").and_then(serde_json::Value::as_f64).unwrap_or(0.0),
                    model,
                    value.get("duration_ms").and_then(serde_json::Value::as_u64).unwrap_or(0),
                )
            })
            .collect()
    }

    /// W8, defect 1: one user turn is one assistant turn. Each
    /// multi-message fixture opens exactly one assistant turn — keyed by
    /// its first message — and finishes exactly that turn. Folding one
    /// turn per message (the old arms) opens three on `edit.jsonl`.
    #[test]
    fn one_user_turn_is_one_assistant_turn() {
        for name in ["edit.jsonl", "approval-default.jsonl", "todo.jsonl", "subagent.jsonl"] {
            let lines = fixture_lines(name);
            let (_, deltas) = fold_lines(&lines);
            let starts = assistant_ids(&deltas);
            let done = finishes(&deltas);
            assert_eq!(starts.len(), 1, "{name}: one assistant turn opens");
            assert_eq!(done.len(), 1, "{name}: one assistant turn finishes");
            assert_eq!(starts[0], done[0].0, "{name}: the finish closes the open turn");
            assert_eq!(
                starts[0],
                first_message_id(&lines),
                "{name}: the turn id is the first message, live and on replay"
            );
        }
    }

    /// W8, defect 2: the turn's totals land once. Each finished meta equals
    /// its `result` frame's usage — never copied into several turns, never
    /// summed across messages.
    #[test]
    fn turn_totals_equal_the_result_frame_once() {
        for name in ["edit.jsonl", "approval-default.jsonl", "todo.jsonl", "subagent.jsonl"] {
            let lines = fixture_lines(name);
            let (_, deltas) = fold_lines(&lines);
            let done = finishes(&deltas);
            let want = result_totals(&lines);
            assert_eq!(want.len(), 1, "{name}: one result frame");
            assert_eq!(done.len(), 1, "{name}: one finish carries it");
            let meta = done[0].1;
            assert_eq!(meta.tokens_in, want[0].0, "{name}: whole billed prompt, once");
            assert_eq!(meta.tokens_out, want[0].1, "{name}: completions, once");
            assert_eq!(meta.reasoning_tokens, want[0].2, "{name}: reasoning, once");
            assert!(
                (meta.cost_usd - want[0].3).abs() < 1e-9,
                "{name}: real cost {}",
                meta.cost_usd
            );
            assert_eq!(meta.model, want[0].4, "{name}: result model");
            assert_eq!(meta.duration_ms, want[0].5, "{name}: wall clock");
        }
    }

    /// W8, defect 3 (fold half): history replays under the live turn's id.
    /// Folding a turn's user+assistant lines and closing with
    /// `finish_stored_turns` finishes the same id the live fold (with the
    /// `result` frame) finished — so the ledger's no-op-on-replay insert
    /// sees one key, not two.
    #[test]
    fn history_replay_reuses_the_live_turn_id() {
        let lines = fixture_lines("edit.jsonl");
        let (_, live) = fold_lines(&lines);
        let live_done = finishes(&live);
        assert_eq!(live_done.len(), 1);
        let stored: Vec<String> = lines
            .iter()
            .filter(|line| {
                serde_json::from_str::<serde_json::Value>(line)
                    .ok()
                    .and_then(|value| {
                        value.get("type").and_then(serde_json::Value::as_str).map(str::to_owned)
                    })
                    .as_deref()
                    != Some("result")
            })
            .cloned()
            .collect();
        let mut fold = ClaudeFold::new();
        let mut replayed = Vec::new();
        for line in &stored {
            replayed.extend(fold.apply(&decode_line(line).expect("decodes")));
        }
        replayed.extend(fold.finish_stored_turns());
        let replay_done = finishes(&replayed);
        assert_eq!(replay_done.len(), 1, "the replayed turn closes once");
        assert_eq!(
            replay_done[0].0, live_done[0].0,
            "replay reuses the live turn id or the ledger doubles"
        );
    }

    /// W8, stored-history boundary: a fresh prompt echo closes the still
    /// open turn, so replaying two turns without `result` frames still
    /// folds to two turns. Without the echo close the second turn's blocks
    /// join the first and only `finish_stored_turns` ever finishes.
    #[test]
    fn a_new_prompt_closes_the_previous_turn() {
        fn echo(uuid: &str, text: &str) -> String {
            serde_json::json!({
                "type": "user",
                "message": {"role": "user", "content": [{"type": "text", "text": text}]},
                "session_id": "s",
                "uuid": uuid,
            })
            .to_string()
        }
        fn reply(message: &str, text: &str) -> String {
            serde_json::json!({
                "type": "assistant",
                "message": {"id": message, "content": [{"type": "text", "text": text}]},
                "session_id": "s",
                "uuid": format!("u-{message}"),
                "parent_tool_use_id": null,
            })
            .to_string()
        }
        let mut fold = ClaudeFold::new();
        let mut deltas = Vec::new();
        for line in [echo("u-1", "first"), reply("msg-1", "one"), echo("u-2", "second"), reply("msg-2", "two")] {
            deltas.extend(fold.apply(&decode_line(&line).expect("decodes")));
        }
        // The second echo already closed the first turn, before any
        // `finish_stored_turns`.
        let done = finishes(&deltas);
        assert_eq!(done.len(), 1, "the echo closes the previous turn: {deltas:?}");
        assert_eq!(done[0].0, "msg-1");
        let echo_at = deltas
            .iter()
            .position(|delta| matches!(
                delta,
                Delta::TurnStarted { turn: Turn::User { id, .. } } if id == "u-2"
            ))
            .expect("the second bubble");
        let finish_at = deltas
            .iter()
            .position(|delta| matches!(delta, Delta::TurnFinished { .. }))
            .expect("the close");
        assert!(finish_at < echo_at, "close lands before the next bubble");
        deltas.extend(fold.finish_stored_turns());
        let done = finishes(&deltas);
        assert_eq!(done.len(), 2, "both turns close");
        assert_ne!(done[0].0, done[1].0, "distinct turns, distinct ids");
    }

    /// W8, three turns live (`resume-replay.jsonl`): three echoes, three
    /// assistant turns, three finishes — each finish carrying its own
    /// `result` frame's tokens, in order, and its own share of the cost.
    #[test]
    fn three_live_turns_finish_three_times_with_own_totals() {
        let lines = fixture_lines("resume-replay.jsonl");
        let (_, deltas) = fold_lines(&lines);
        assert_eq!(user_turns(&deltas).len(), 3, "three prompts bubble");
        let starts = assistant_ids(&deltas);
        assert_eq!(starts.len(), 3, "three assistant turns open");
        let done = finishes(&deltas);
        assert_eq!(done.len(), 3, "three assistant turns finish");
        for (start, (id, _)) in starts.iter().zip(done.iter()) {
            assert_eq!(start, id, "each finish closes its own turn");
        }
        let want = result_totals(&lines);
        assert_eq!(want.len(), 3, "three result frames");
        for ((_, meta), total) in done.iter().zip(want.iter()) {
            assert_eq!(meta.tokens_in, total.0, "each turn billed once");
            assert_eq!(meta.tokens_out, total.1);
        }
        // docs/81 B D-1: `total_cost_usd` is the process's running total.
        // Turns 1 and 2 share a process (0.32916, then 0.36583 in all);
        // turn 3 is a resumed process (0.02443). Each turn records its own.
        let costs: Vec<f64> = done.iter().map(|(_, meta)| (meta.cost_usd * 1e5).round() / 1e5).collect();
        assert_eq!(costs, vec![0.32916, 0.03667, 0.02443]);
    }

    /// W8, defect 5 (structural half): a turn whose thinking rendered keeps
    /// its trace and its count on the same turn — the condition that
    /// selects the library's plain `N reasoning` cell over the silent one.
    /// (Redacted empty thinking still folds to nothing; see
    /// `thinking_fixture_skips_empty_thinking_but_counts_reasoning`.)
    #[test]
    fn visible_thinking_and_reasoning_share_one_turn() {
        let thinking = serde_json::json!({
            "type": "assistant",
            "message": {"id": "msg-1", "content": [
                {"type": "thinking", "thinking": "let me think"},
                {"type": "tool_use", "id": "toolu_1", "name": "Bash", "input": {"command": "true"}},
            ]},
            "session_id": "s",
            "uuid": "u-1",
            "parent_tool_use_id": null,
        })
        .to_string();
        let answered = serde_json::json!({
            "type": "user",
            "message": {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "toolu_1", "content": "ok"},
            ]},
            "session_id": "s",
            "uuid": "u-2",
            "parent_tool_use_id": null,
        })
        .to_string();
        let said = serde_json::json!({
            "type": "assistant",
            "message": {"id": "msg-2", "content": [{"type": "text", "text": "DONE"}]},
            "session_id": "s",
            "uuid": "u-3",
            "parent_tool_use_id": null,
        })
        .to_string();
        let end = serde_json::json!({
            "type": "result",
            "session_id": "s",
            "result": "DONE",
            "usage": {"input_tokens": 5, "output_tokens": 7,
                      "output_tokens_details": {"thinking_tokens": 87}},
            "total_cost_usd": 0.01,
            "duration_ms": 1000,
            "modelUsage": {"m": {}},
        })
        .to_string();
        let mut fold = ClaudeFold::new();
        let mut deltas = Vec::new();
        for line in [&thinking, &answered, &said, &end] {
            deltas.extend(fold.apply(&decode_line(line).expect("decodes")));
        }
        let starts = assistant_ids(&deltas);
        assert_eq!(starts, ["msg-1"], "one turn across both messages");
        let thinking_on_turn: Vec<&str> = deltas
            .iter()
            .filter_map(|delta| match delta {
                Delta::BlockAdded { turn_id, block: Block::Thinking { .. } } => Some(turn_id.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(thinking_on_turn, ["msg-1"], "the trace renders on the turn");
        let done = finishes(&deltas);
        assert_eq!(done.len(), 1);
        assert_eq!(done[0].0, "msg-1");
        assert_eq!(done[0].1.reasoning_tokens, 87, "the count lands on the same turn");
    }

    #[test]
    fn a_skill_call_folds_to_the_quiet_row() {
        // Claude Code's `Skill` tool invokes a skill by name under `skill`:
        // it folds to the same quiet row `read_skill` folds to (D63).
        let card = tool_card("t-1", "Skill", &serde_json::json!({"skill": "decoction"}));
        assert_eq!(card.kind, ToolKind::Read);
        assert_eq!(card.verbs.present, "Loaded skill");
        assert_eq!(card.target, "decoction");
        match card.block {
            Block::ToolCall { kind: ToolKind::Read, verb, target, .. } => {
                assert_eq!(verb, "Loaded skill");
                assert_eq!(target, "decoction");
            }
            block => panic!("a Skill call folded to {block:?}"),
        }
        // Without a skill name the card names the tool, never a guess.
        let card = tool_card("t-2", "Skill", &serde_json::json!({}));
        assert_eq!(card.target, "Skill");
    }

    /// B12: an `isMeta` skill body never becomes a user bubble and never
    /// splits the assistant turn: the `Skill` call's quiet row is the
    /// whole story, and the turn stays one.
    #[test]
    fn an_ismeta_skill_body_is_a_chip_not_a_bubble() {
        let lines = vec![
            r#"{"type":"assistant","message":{"id":"msg-1","content":[{"type":"tool_use","id":"toolu-skill","name":"Skill","input":{"skill":"plan"}}]},"uuid":"u-1","session_id":"s"}"#.to_owned(),
            r##"{"type":"user","message":{"role":"user","content":[{"type":"text","text":"# Skill: plan\nDo the thing."}]},"uuid":"u-2","session_id":"s","isMeta":true}"##.to_owned(),
            r#"{"type":"assistant","message":{"id":"msg-1","content":[{"type":"text","text":"On it."}]},"uuid":"u-3","session_id":"s"}"#.to_owned(),
        ];
        let (fold, deltas) = fold_lines(&lines);
        let bubbles: Vec<&str> = deltas
            .iter()
            .filter_map(|delta| match delta {
                Delta::TurnStarted { turn: Turn::User { text, .. }, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert!(bubbles.is_empty(), "no user bubble for the skill body: {bubbles:?}");
        let _ = fold;
        let assistant_starts = deltas
            .iter()
            .filter(|delta| matches!(delta, Delta::TurnStarted { turn: Turn::Assistant { .. }, .. }))
            .count();
        assert_eq!(assistant_starts, 1, "one assistant turn, never split");
        assert!(
            deltas.iter().any(|delta| matches!(
                delta,
                Delta::BlockAdded { block: Block::ToolCall { verb, .. }, .. } if verb == "Loaded skill"
            )),
            "the quiet skill row still lands: {deltas:?}"
        );
    }

    /// B12: unmodelled tools get one-line summaries, not the generic dump:
    /// Grep/ToolSearch search, WebFetch fetches, and the fallback keeps
    /// the result's first line only.
    #[test]
    fn unmodelled_tools_get_one_line_summaries() {
        let card = tool_card("g-1", "Grep", &serde_json::json!({"pattern": "fold_finished"}));
        assert_eq!(card.kind, ToolKind::Search);
        assert_eq!((card.verbs.present, card.target.as_str()), ("Search", "fold_finished"));
        let card = tool_card("w-1", "WebFetch", &serde_json::json!({"url": "https://example.com"}));
        assert_eq!(card.kind, ToolKind::Web);
        assert_eq!((card.verbs.present, card.target.as_str()), ("Fetch", "https://example.com"));
        let finished = finish_tool_block(
            &ToolKind::Web,
            Verbs::of(&ToolKind::Web),
            "https://example.com",
            "WebFetch",
            &[],
            "w-1",
            &ToolResult {
                tool_use_id: "w-1".to_owned(),
                text: "the page".to_owned(),
                is_error: false,
                detail: None,
            },
        );
        assert!(
            matches!(&finished, Block::ToolCall { kind: ToolKind::Web, verb, .. } if verb == "Fetched"),
            "past tense on completion: {finished:?}"
        );
        let finished = finish_tool_block(
            &ToolKind::Search,
            Verbs::of(&ToolKind::Search),
            "mcp",
            "ToolSearch",
            &[],
            "t-1",
            &ToolResult {
                tool_use_id: "t-1".to_owned(),
                text: "tools".to_owned(),
                is_error: false,
                detail: Some(serde_json::json!({"matches": [1, 2, 3]})),
            },
        );
        assert!(
            matches!(&finished, Block::ToolCall { target, .. } if target == "mcp · 3 tools"),
            "the count lands on the header: {finished:?}"
        );
        assert_eq!(one_line("first\nsecond\nthird"), "first");
        assert!(one_line(&"x".repeat(200)).ends_with('…'));
    }

    /// B12fix: the Artifact tool folds to a one-line summary, never the
    /// generic dump: the opening names the titled input, the completion
    /// names the result, and the body never inlines.
    #[test]
    fn artifact_tools_fold_to_a_one_line_summary() {
        let card = tool_card("a-1", "Artifact", &serde_json::json!({"title": "My Launch Post"}));
        match card.block {
            Block::Generic { kind, text, .. } => {
                assert_eq!(kind, "Artifact");
                assert_eq!(text, "My Launch Post");
            }
            block => panic!("an Artifact call folded to {block:?}"),
        }
        let finished = finish_tool_block(
            &ToolKind::Search,
            Verbs::fixed(""),
            "",
            "Artifact",
            &[],
            "a-1",
            &ToolResult {
                tool_use_id: "a-1".to_owned(),
                text: "https://example.com/a\n<the whole artifact>".to_owned(),
                is_error: false,
                detail: None,
            },
        );
        match finished {
            Block::Generic { kind, text, .. } => {
                assert_eq!(kind, "Artifact");
                assert_eq!(text, "https://example.com/a");
            }
            block => panic!("an Artifact result folded to {block:?}"),
        }
        assert_eq!(artifact_detail(&[], ""), "");
    }

    /// B12: a thinking line's duration is the gap to the next line's
    /// timestamp (5 ms here), not a frozen zero. (`thinking.jsonl`
    /// cannot carry this: its thinking text is empty, so it correctly
    /// folds to nothing — the redacted kind — and the gap is built from
    /// two timestamped lines instead.)
    #[test]
    fn thinking_elapsed_comes_from_fixture_timings() {
        let lines = vec![
            r#"{"type":"assistant","message":{"id":"msg-1","content":[{"type":"thinking","thinking":"weigh the moves","signature":"sig"}]},"uuid":"u-1","session_id":"s","timestamp":"2026-09-26T13:52:50.742Z"}"#.to_owned(),
            r#"{"type":"assistant","message":{"id":"msg-1","content":[{"type":"text","text":"DONE"}]},"uuid":"u-2","session_id":"s","timestamp":"2026-09-26T13:52:50.747Z"}"#.to_owned(),
        ];
        let (_, deltas) = fold_lines(&lines);
        let resolved: Vec<u64> = deltas
            .iter()
            .filter_map(|delta| match delta {
                Delta::BlockUpdated { block: Block::Thinking { elapsed_ms, .. }, .. } => {
                    Some(*elapsed_ms)
                }
                _ => None,
            })
            .collect();
        assert_eq!(resolved, [5], "the 5 ms gap between the fixture's lines: {resolved:?}");
    }

    /// B12: the timestamp parser reads the wire's own clock — checked
    /// against independently computed Unix milliseconds.
    #[test]
    fn timestamps_parse_to_unix_milliseconds() {
        use crate::frame::timestamp_ms;
        let at = |stamp: &str| {
            timestamp_ms(&serde_json::json!({"timestamp": stamp})).expect("parses")
        };
        assert_eq!(at("2026-09-26T13:53:14.384Z"), 1_790_430_794_384);
        assert_eq!(at("2026-09-26T16:23:38.909Z"), 1_790_439_818_909);
        assert_eq!(at("2026-01-01T00:00:00Z"), 1_767_225_600_000);
        assert_eq!(at("2026-09-26T13:53:14+02:00"), 1_790_423_594_000);
        assert_eq!(timestamp_ms(&serde_json::json!({})), None);
        assert_eq!(timestamp_ms(&serde_json::json!({"timestamp": "not-a-time"})), None);
    }

    /// docs/85 10.4: a `/compact` Baaz sent folds to one turn holding one
    /// row, "Context compacted · 29k → 1.9k", closed by the `result` that
    /// follows — from the frames recorded live on 25 Nov 2026
    /// (`fixtures/claude-code/compact.jsonl`). The summary the CLI hands
    /// the model and its `<local-command-stdout>` echo never bubble.
    #[test]
    fn a_compaction_folds_to_one_marker_row() {
        let lines = fixture_lines("compact.jsonl");
        let mut fold = ClaudeFold::new();
        let mut deltas = fold.begin_compaction("compact-echo");
        for line in &lines {
            deltas.extend(fold.apply(&crate::frame::decode_line(line).expect("decodes")));
        }
        let session = fold.builder.session();
        assert_eq!(session.turns.len(), 1, "one turn: {:?}", session.turns);
        let blocks = match &session.turns[0] {
            Turn::Assistant { id, blocks, .. } => {
                assert!(id.starts_with(COMPACTION_TURN_PREFIX), "{id}");
                blocks.clone()
            }
            other => panic!("expected the compaction turn, got {other:?}"),
        };
        assert_eq!(
            blocks,
            vec![Block::Marker { kind: MarkerKind::ContextCompacted, text: "Context compacted \u{b7} 29k \u{2192} 1.9k".into() }]
        );
        assert!(deltas.iter().any(|delta| matches!(delta, Delta::TurnFinished { .. })), "the result closes it");
        assert!(!fold.turn_open(), "nothing left open");
    }

    /// The submit ack's turn id is not the id the turn streams under (the
    /// first API message id, which history replays under too): each
    /// acknowledged submission pairs with the next turn to open, in order,
    /// and a submission whose turn never spoke does not claim the next
    /// one's. Three live turns (`resume-replay.jsonl`), three acks.
    #[test]
    fn acknowledged_submissions_pair_with_the_turns_they_open() {
        let lines = fixture_lines("resume-replay.jsonl");
        let mut fold = ClaudeFold::new();
        // r-0's turn ended with a bare result before speaking.
        fold.note_submission("r-0");
        let bare = serde_json::json!({
            "type": "result", "session_id": "s", "result": "",
            "usage": {"input_tokens": 0, "output_tokens": 0}, "duration_ms": 1,
        })
        .to_string();
        fold.apply(&decode_line(&bare).expect("decodes"));
        assert!(fold.take_turn_aliases().is_empty(), "nothing opened");
        for accepted in ["r-1", "r-2", "r-3"] {
            fold.note_submission(accepted);
        }
        let mut deltas = Vec::new();
        let mut aliases = Vec::new();
        for line in &lines {
            deltas.extend(fold.apply(&decode_line(line).expect("decodes")));
            aliases.extend(fold.take_turn_aliases());
        }
        let starts = assistant_ids(&deltas);
        assert_eq!(starts.len(), 3);
        let want: Vec<(String, String)> = ["r-1", "r-2", "r-3"]
            .iter()
            .zip(&starts)
            .map(|(accepted, streamed)| (accepted.to_string(), streamed.to_string()))
            .collect();
        assert_eq!(aliases, want, "each ack names the turn it opened, once");
        // The turn ids themselves stay the message ids: the ledger key a
        // reopen's replay reproduces.
        assert!(starts.iter().all(|id| id.starts_with("msg")), "{starts:?}");
    }

    fn echo(uuid: &str, text: &str) -> String {
        serde_json::json!({
            "type": "user", "isReplay": true, "session_id": "s", "uuid": uuid, "parent_tool_use_id": null,
            "message": {"role": "user", "content": [{"type": "text", "text": text}]},
        })
        .to_string()
    }

    fn reply(message_id: &str) -> String {
        serde_json::json!({
            "type": "assistant", "session_id": "s", "uuid": format!("a-{message_id}"), "parent_tool_use_id": null,
            "message": {"id": message_id, "content": [{"type": "text", "text": "ok"}]},
        })
        .to_string()
    }

    fn result_line() -> String {
        serde_json::json!({
            "type": "result", "session_id": "s", "result": "ok",
            "usage": {"input_tokens": 1, "output_tokens": 1}, "duration_ms": 1,
        })
        .to_string()
    }

    fn pair_lines(fold: &mut ClaudeFold, lines: &[String]) -> Vec<(String, String)> {
        let mut aliases = Vec::new();
        for line in lines {
            fold.apply(&decode_line(line).expect("decodes"));
            aliases.extend(fold.take_turn_aliases());
        }
        aliases
    }

    /// A steer the CLI answers with a turn and a `result` of its own (the
    /// shape probed live 2026-10-16) closes the steer: the queued submit
    /// behind it still names its own turn, by the uuid its echo repeats.
    #[test]
    fn a_steer_answered_on_its_own_never_claims_a_queued_submit() {
        let mut fold = ClaudeFold::new();
        fold.note_submission_line("t-1", "u-1");
        let mut aliases = pair_lines(&mut fold, &[echo("u-1", "first"), reply("msg-1")]);
        // Mid-turn: a steer, then a queued submit.
        fold.note_steer("u-steer");
        fold.note_submission_line("t-2", "u-2");
        aliases.extend(pair_lines(
            &mut fold,
            &[
                result_line(),
                echo("u-steer", "steer"),
                reply("msg-steer"),
                result_line(),
                echo("u-2", "second"),
                reply("msg-2"),
                result_line(),
            ],
        ));
        assert_eq!(
            aliases,
            [("t-1".to_owned(), "msg-1".to_owned()), ("t-2".to_owned(), "msg-2".to_owned())],
            "the steer's turn names no ack"
        );
        assert!(!fold.has_submissions(), "every line closed");
    }

    /// A steer the CLI folds into the running turn (echoed mid-turn, no
    /// turn of its own) closes with that turn's `result`, so the next
    /// submit pairs with the next turn.
    #[test]
    fn a_steer_folded_into_the_running_turn_closes_with_it() {
        let mut fold = ClaudeFold::new();
        fold.note_submission_line("t-1", "u-1");
        let mut aliases = pair_lines(&mut fold, &[echo("u-1", "first"), reply("msg-1")]);
        fold.note_steer("u-steer");
        aliases.extend(pair_lines(&mut fold, &[echo("u-steer", "steer"), reply("msg-1"), result_line()]));
        assert!(!fold.has_submissions(), "the turn and the steer it absorbed both closed");
        fold.note_submission_line("t-2", "u-2");
        aliases.extend(pair_lines(&mut fold, &[echo("u-2", "second"), reply("msg-2"), result_line()]));
        assert_eq!(aliases, [("t-1".to_owned(), "msg-1".to_owned()), ("t-2".to_owned(), "msg-2".to_owned())]);
    }

    /// `step_line` announces the alias before the deltas that carry the
    /// streamed id, so the app maps the ack's id first.
    /// docs/90 7.5 (F-027): Claude's native plan mode ends on Baaz's plan
    /// card. The `ExitPlanMode` call draws no tool row; its `can_use_tool`
    /// ask is the plan card (the plan's steps, its id the ask's), waiting
    /// like any ask and named "Plan ready for review" on the row; the
    /// person's allow settles it accepted, a deny rejected. A stored
    /// history draws the decided plan at the result; a plan given only as
    /// a file is read from it. The frames are written in the shape of the
    /// recorded `AskUserQuestion` ask (no ExitPlanMode stream was recorded).
    #[test]
    fn exit_plan_mode_is_the_plan_card_and_its_answer_settles_it() {
        let call = |input: serde_json::Value| {
            serde_json::json!({
                "type": "assistant",
                "message": {"id": "msg-plan", "content": [{"type": "tool_use", "id": "toolu_plan", "name": "ExitPlanMode", "input": input}]},
                "session_id": "s", "uuid": "u-plan", "parent_tool_use_id": null,
            })
            .to_string()
        };
        let ask = |input: serde_json::Value| {
            serde_json::json!({
                "type": "control_request", "request_id": "req-plan",
                "request": {"subtype": "can_use_tool", "tool_name": "ExitPlanMode", "display_name": "ExitPlanMode", "input": input, "tool_use_id": "toolu_plan"},
            })
            .to_string()
        };
        let result = |is_error: bool| {
            serde_json::json!({
                "type": "user",
                "message": {"content": [{"type": "tool_result", "tool_use_id": "toolu_plan", "content": if is_error { "denied" } else { "User has approved your plan." }, "is_error": is_error}]},
                "session_id": "s", "uuid": "u-res", "parent_tool_use_id": null,
            })
            .to_string()
        };
        let plans = |deltas: &[Delta]| -> Vec<(String, Vec<String>, PlanState)> {
            deltas
                .iter()
                .filter_map(|delta| match delta {
                    Delta::BlockAdded { block: Block::Plan { id, items, state, .. }, .. }
                    | Delta::BlockUpdated { block: Block::Plan { id, items, state, .. }, .. } => Some((id.clone(), items.clone(), *state)),
                    _ => None,
                })
                .collect()
        };
        let input = serde_json::json!({"plan": "## Change it\n1. Edit the parser\n2. Run the tests"});
        let steps = vec!["Edit the parser".to_owned(), "Run the tests".to_owned()];
        for (allow, settled) in [(true, PlanState::Accepted), (false, PlanState::Rejected)] {
            let mut fold = ClaudeFold::new();
            fold.set_live(true);
            let mut asked = fold.apply(&decode_line(&call(input.clone())).expect("decodes"));
            let mut tap = Vec::new();
            step_line(&mut fold, &ask(input.clone()), &mut |event| match event {
                ProviderEvent::Deltas { deltas, .. } => asked.extend(deltas),
                ProviderEvent::ApprovalRequested { headline, .. } => tap.push(headline),
                _ => {}
            });
            assert_eq!(plans(&asked), [("req-plan".to_owned(), steps.clone(), PlanState::Proposed)], "the ask is the plan card");
            assert!(!asked.iter().any(|delta| matches!(delta, Delta::BlockAdded { block: Block::ToolCall { .. } | Block::Approval { .. }, .. })), "no tool row, no generic approval: {asked:?}");
            assert_eq!(tap, ["Plan ready for review"]);
            let request = fold.take_approval("req-plan").expect("the plan waits on the person");
            let line = decide_approval(&request, if allow { "allow" } else { "deny" }, (!allow).then_some(provider::plan::REJECT_NOTE)).expect("answers");
            assert!(line.contains(if allow { "\"allow\"" } else { "rejected this plan" }), "{line}");
            let done = fold.apply(&decode_line(&result(!allow)).expect("decodes"));
            assert_eq!(plans(&done), [("req-plan".to_owned(), steps.clone(), settled)]);
        }
        // A stored history: the decided plan, at the result.
        let (_, stored) = fold_lines(&[call(input.clone()), result(false)]);
        assert_eq!(plans(&stored), [("plan-toolu_plan".to_owned(), steps.clone(), PlanState::Accepted)]);
        assert!(!stored.iter().any(|delta| matches!(delta, Delta::BlockAdded { block: Block::ToolCall { .. }, .. })));
        // A plan named only by its file.
        let dir = std::env::temp_dir().join(format!("baaz-exit-plan-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let file = dir.join("plan.md");
        std::fs::write(&file, "- Read the file\n- Write the fix").expect("plan file");
        let by_file = serde_json::json!({"planFilePath": file.to_string_lossy()});
        let (_, stored) = fold_lines(&[call(by_file), result(false)]);
        assert_eq!(plans(&stored)[0].1, ["Read the file", "Write the fix"]);
        let _ = std::fs::remove_dir_all(&dir);
        // The capture fixture (`--replay`, the `plan-approval-card` entry):
        // Claude's own recording reads as Claude's, the plan card up with its
        // sections, waiting on the person.
        let text = fixture_lines("synthetic-plan-approval.jsonl").join("\n");
        let replay = replay_recording(&text).expect("a Claude recording replays");
        let mut waiting = Vec::new();
        let mut folded = Vec::new();
        for event in replay.events {
            match event {
                ProviderEvent::Deltas { deltas, .. } => folded.extend(deltas),
                ProviderEvent::ApprovalRequested { approval_id, .. } => waiting.push(approval_id),
                _ => {}
            }
        }
        let carded = plans(&folded);
        assert_eq!(carded.len(), 1);
        assert_eq!((carded[0].1.len(), carded[0].2), (5, PlanState::Proposed));
        assert_eq!(waiting, [carded[0].0.clone()], "the card's id is the ask the app answers");
        assert!(replay_recording("{\"jsonrpc\":\"2.0\",\"method\":\"x\"}").is_none(), "another wire's recording is not Claude's");
    }

    /// docs/90 7.12 (F-147): in Claude's own plan mode a gated tool's ask
    /// is the ordinary approval card. The session reports `plan`, the Bash
    /// call streams (7.7's block-start card), completes, and its
    /// `can_use_tool` ask arrives: the card is raised, the row is told, the
    /// call reads waiting, and the person's answer is a line for the CLI.
    /// An `ExitPlanMode` ask in the same session is still the plan card.
    #[test]
    fn a_tool_ask_in_plan_mode_draws_its_approval_card() {
        let event = |event: serde_json::Value| {
            serde_json::json!({"type": "stream_event", "event": event, "session_id": "s", "parent_tool_use_id": null, "uuid": "u"}).to_string()
        };
        let piece = |json: &str| event(serde_json::json!({"type": "content_block_delta", "index": 1, "delta": {"type": "input_json_delta", "partial_json": json}}));
        let command = "find ~ -maxdepth 4 -iname \"*todo*\" -not -path \"*/node_modules/*\"";
        let input = serde_json::json!({"command": command, "description": "Find todo apps"});
        let status = r#"{"type":"system","subtype":"status","status":null,"permissionMode":"plan","session_id":"s"}"#.to_owned();
        let streamed = [
            event(serde_json::json!({"type": "message_start", "message": {"id": "msg-find"}})),
            event(serde_json::json!({"type": "content_block_start", "index": 1, "content_block": {"type": "tool_use", "id": "toolu_find", "name": "Bash", "input": {}}})),
            piece("{\"command\": \"find ~ -maxdepth 4 -iname \\\"*todo*\\\""),
            piece(" -not -path \\\"*/node_modules/*\\\"\", \"description\": \"Find todo apps\"}"),
            event(serde_json::json!({"type": "content_block_stop", "index": 1})),
        ];
        let complete = serde_json::json!({
            "type": "assistant",
            "message": {"id": "msg-find", "content": [{"type": "tool_use", "id": "toolu_find", "name": "Bash", "input": input}]},
            "session_id": "s", "uuid": "u-find", "parent_tool_use_id": null,
        })
        .to_string();
        let ask = serde_json::json!({
            "type": "control_request", "request_id": "req-find",
            "request": {"subtype": "can_use_tool", "tool_name": "Bash", "display_name": "Bash", "input": input, "tool_use_id": "toolu_find"},
        })
        .to_string();
        // The ask after the complete block, and before it (the CLI's
        // streaming executor can ask while the message is still open).
        for ask_first in [false, true] {
            let tail = if ask_first { [ask.clone(), complete.clone()] } else { [complete.clone(), ask.clone()] };
            let lines: Vec<String> = std::iter::once(status.clone()).chain(streamed.iter().cloned()).chain(tail).collect();
            let mut fold = ClaudeFold::new();
            fold.set_live(true);
            let mut deltas = Vec::new();
            let mut asked = Vec::new();
            for line in &lines {
                step_line(&mut fold, line, &mut |event| match event {
                    ProviderEvent::Deltas { deltas: more, .. } => deltas.extend(more),
                    ProviderEvent::ApprovalRequested { approval_id, .. } => asked.push(approval_id),
                    _ => {}
                });
            }
            assert!(fold.plan_mode, "the session is in plan mode");
            let cards: Vec<&Block> = deltas
                .iter()
                .filter_map(|delta| match delta {
                    Delta::BlockAdded { block: block @ Block::Approval { .. }, .. } => Some(block),
                    _ => None,
                })
                .collect();
            assert_eq!(cards.len(), 1, "ask first {ask_first}: the ask draws its approval card: {deltas:?}");
            assert!(matches!(cards[0], Block::Approval { id, state: ApprovalState::Pending, .. } if id == "req-find"), "{:?}", cards[0]);
            assert_eq!(asked, ["req-find"], "the row is told a decision is owed");
            assert!(
                matches!(fold.builder.block(&tool_key("toolu_find")), Some(Block::ToolCall { status: ToolStatus::Pending, .. })),
                "ask first {ask_first}: the call reads waiting, not live: {:?}",
                fold.builder.block(&tool_key("toolu_find"))
            );
            let request = fold.take_approval("req-find").expect("the ask waits on the person");
            let line = decide_approval(&request, "allow", None).expect("answers");
            assert!(line.contains("req-find") && line.contains("\"allow\""), "{line}");
        }
        let mut fold = ClaudeFold::new();
        fold.set_live(true);
        step_line(&mut fold, &status, &mut |_| {});
        // The plan's own end in the same session is still the plan card.
        let plan = serde_json::json!({
            "type": "control_request", "request_id": "req-plan",
            "request": {"subtype": "can_use_tool", "tool_name": "ExitPlanMode", "input": {"plan": "1. Move the store\n2. Run the tests"}, "tool_use_id": "toolu_plan"},
        })
        .to_string();
        let mut planned = Vec::new();
        step_line(&mut fold, &plan, &mut |event| {
            if let ProviderEvent::Deltas { deltas, .. } = event {
                planned.extend(deltas);
            }
        });
        assert!(planned.iter().any(|delta| matches!(delta, Delta::BlockAdded { block: Block::Plan { id, .. }, .. } if id == "req-plan")), "{planned:?}");
        assert!(!planned.iter().any(|delta| matches!(delta, Delta::BlockAdded { block: Block::Approval { .. }, .. })), "{planned:?}");
    }

    fn ask_request_line(request_id: &str, questions: serde_json::Value) -> String {
        serde_json::json!({
            "type": "control_request",
            "request_id": request_id,
            "request": {
                "subtype": "can_use_tool",
                "tool_name": "AskUserQuestion",
                "input": {"questions": questions},
                "tool_use_id": "toolu_ask",
            },
        })
        .to_string()
    }

    fn two_questions() -> serde_json::Value {
        serde_json::json!([
            {"question": "Which database?", "header": "DB", "multiSelect": false,
             "options": [{"label": "SQLite", "description": "One file"}, {"label": "Postgres", "description": "A server"}]},
            {"question": "Which extras?", "header": "Extras", "multiSelect": true,
             "options": [{"label": "Auth", "description": ""}, {"label": "Search", "description": ""}]}
        ])
    }

    /// Claude Code hands AskUserQuestion to the host in every permission mode
    /// (owner 2026-11-07: an Allow/Deny card under Full access). It is a question
    /// card per question, raised as a question, never an approval.
    #[test]
    fn ask_user_question_is_question_cards_not_an_approval() {
        let mut fold = ClaudeFold::new();
        fold.set_session_id("s");
        let mut events = Vec::new();
        step_line(&mut fold, &ask_request_line("req-1", two_questions()), &mut |event| events.push(event));
        assert!(fold.pending_approvals().is_empty(), "no approval is queued");
        let blocks: Vec<&Block> = events
            .iter()
            .filter_map(|event| match event {
                ProviderEvent::Deltas { deltas, .. } => Some(deltas),
                _ => None,
            })
            .flatten()
            .filter_map(|delta| match delta {
                Delta::BlockAdded { block, .. } => Some(block),
                _ => None,
            })
            .collect();
        assert_eq!(blocks.len(), 2, "{blocks:?}");
        assert!(matches!(blocks[0], Block::Question { prompt, multi: false, options, .. } if prompt == "Which database?" && options.len() == 2));
        assert!(matches!(blocks[1], Block::Question { multi: true, .. }));
        assert!(events.iter().any(|event| matches!(event, ProviderEvent::QuestionRaised { .. })));
        assert!(!events.iter().any(|event| matches!(event, ProviderEvent::ApprovalRequested { .. })));
        assert_eq!(fold.pending_asks().len(), 2);
    }

    /// docs/90 F-265: a stored history has no control request. The call comes
    /// back as the questions and what the person did with them, never a tool
    /// card with nothing on it.
    #[test]
    fn a_stored_ask_comes_back_as_its_answered_questions() {
        let mut fold = ClaudeFold::new();
        let mut blocks = Vec::new();
        for line in fixture_lines("ask-user-question.jsonl") {
            if line.contains("\"control_request\"") || line.contains("\"control_response\"") {
                continue;
            }
            step_line(&mut fold, &line, &mut |event| {
                if let ProviderEvent::Deltas { deltas, .. } = event {
                    blocks.extend(deltas.into_iter().filter_map(|delta| match delta {
                        Delta::BlockAdded { block, .. } => Some(block),
                        _ => None,
                    }));
                }
            });
        }
        assert!(
            matches!(&blocks[0], Block::Question { prompt, answer: Some(answer), .. } if prompt == "Which colour do you prefer?" && answer.selected == [1]),
            "{blocks:?}"
        );
        assert!(fold.pending_asks().is_empty(), "nothing waits");

        let questions = ask_questions(&serde_json::json!({ "questions": two_questions() }));
        let result = |text: &str, is_error| ToolResult { tool_use_id: "t".into(), text: text.into(), is_error, detail: None };
        let read = |text: &str, is_error| stored_answers(&questions, &result(text, is_error));
        let answers = read(
            "Your questions have been answered: \"Which database?\"=\"a \"fast\" one, small\", \"Which extras?\"=\"Auth, Search\". You can now continue with these answers in mind.",
            false,
        );
        assert_eq!(answers[0].other.as_deref(), Some("a \"fast\" one, small"));
        assert_eq!(answers[1].selected, [0, 1]);
        let skipped = read("The person skipped this.", true);
        assert!(skipped.iter().all(|answer| *answer == aui_protocol::Answer::default()), "{skipped:?}");
        let stopped = read("The user doesn't want to proceed with this tool use.", true);
        assert!(stopped.iter().all(|answer| answer.other.as_deref() == Some(provider::facts::QUESTION_STOPPED_TEXT)), "{stopped:?}");
    }

    /// The live record (claude 2.1.276, 7 Nov 2026, `ask-user-question.jsonl`):
    /// the card's answer is byte-for-byte the reply the CLI accepted — its
    /// tool result reads the pick back and the model answers with it.
    #[test]
    fn the_live_ask_record_answers_the_way_the_cli_accepted() {
        let lines = fixture_lines("ask-user-question.jsonl");
        let mut fold = ClaudeFold::new();
        let mut accepted = None;
        let mut sent = None;
        let mut blocks = Vec::new();
        for line in &lines {
            let value: serde_json::Value = serde_json::from_str(line).expect("json");
            if value["type"] == "control_response" {
                accepted = Some(value);
                continue;
            }
            step_line(&mut fold, line, &mut |event| {
                if let ProviderEvent::Deltas { deltas, .. } = event {
                    for delta in deltas {
                        if let Delta::BlockAdded { block, .. } = delta {
                            blocks.push(block);
                        }
                    }
                }
            });
            if value["type"] == "control_request" {
                let request = value["request_id"].as_str().expect("id");
                let step = fold
                    .answer_ask(&ask_block_id(request, 0), AskReply::Picked(vec!["Blue".into()]))
                    .expect("the card answers");
                sent = step.line;
            }
        }
        let sent: serde_json::Value = serde_json::from_str(&sent.expect("one reply line")).expect("json");
        assert_eq!(Some(sent), accepted, "the reply is the one the CLI accepted");
        assert!(fold.pending_asks().is_empty(), "nothing left open");
        let kinds: Vec<String> = blocks.iter().map(|b| format!("{b:?}").chars().take(90).collect()).collect();
        assert_eq!(blocks.len(), 2, "one question card and the reply, no tool card: {kinds:#?}");
        assert!(matches!(blocks[0], Block::Question { .. }), "{kinds:#?}");
    }

    /// Answers go back once, together, as the tool's input: keyed by question
    /// text, several picks joined by ", ".
    #[test]
    fn the_answers_go_back_together_as_the_tools_input() {
        let mut fold = ClaudeFold::new();
        fold.set_session_id("s");
        step_line(&mut fold, &ask_request_line("req-1", two_questions()), &mut |_| {});
        let first = fold.answer_ask(&ask_block_id("req-1", 0), AskReply::Picked(vec!["Postgres".into()])).unwrap();
        assert!(first.line.is_none(), "one of two answered: nothing sent yet");
        assert!(matches!(&first.deltas[0], Delta::BlockUpdated { block: Block::Question { answer: Some(a), .. }, .. } if a.selected == vec![1]));
        let second =
            fold.answer_ask(&ask_block_id("req-1", 1), AskReply::Picked(vec!["Auth".into(), "Search".into()])).unwrap();
        let line: serde_json::Value = serde_json::from_str(second.line.as_deref().expect("complete: sent")).unwrap();
        let response = &line["response"]["response"];
        assert_eq!(line["response"]["request_id"], "req-1");
        assert_eq!(response["behavior"], "allow");
        assert_eq!(response["updatedInput"]["answers"]["Which database?"], "Postgres");
        assert_eq!(response["updatedInput"]["answers"]["Which extras?"], "Auth, Search");
        assert_eq!(response["updatedInput"]["questions"], two_questions(), "the questions ride back unchanged");
        assert!(fold.pending_asks().is_empty());
        assert!(fold.answer_ask(&ask_block_id("req-1", 0), AskReply::Picked(vec!["SQLite".into()])).is_none(), "answered once");
    }

    /// Declining refuses the whole call, and every card says so.
    #[test]
    fn declining_refuses_the_call() {
        let mut fold = ClaudeFold::new();
        fold.set_session_id("s");
        step_line(&mut fold, &ask_request_line("req-2", two_questions()), &mut |_| {});
        let step = fold.dismiss_ask(&ask_block_id("req-2", 1), "No thanks").unwrap();
        assert_eq!(step.deltas.len(), 2);
        assert_eq!(ask_answers(&fold), vec![Some(aui_protocol::Answer::default()); 2], "a Skip has neither a pick nor words (F-127)");
        let line: serde_json::Value = serde_json::from_str(step.line.as_deref().unwrap()).unwrap();
        assert_eq!(line["response"]["response"]["behavior"], "deny");
        assert_eq!(line["response"]["response"]["message"], "No thanks");
    }

    /// Each question card's answer, in transcript order.
    fn ask_answers(fold: &ClaudeFold) -> Vec<Option<aui_protocol::Answer>> {
        let blocks = fold.builder.session().turns.iter().flat_map(|turn| turn.blocks().to_vec());
        blocks.filter_map(|block| match block {
            Block::Question { answer, .. } => Some(answer),
            _ => None,
        }).collect()
    }

    /// docs/90 11.9 (F-146): whatever ends the turn — the Stop's result, the
    /// child's own withdrawal, Stop's fallback, a lost child — a question
    /// still waiting under it settles as not answered, and one already
    /// answered keeps its answer.
    #[test]
    fn a_turn_that_ends_settles_its_waiting_questions() {
        let not_answered = Some(aui_protocol::Answer { selected: Vec::new(), other: Some(provider::facts::QUESTION_STOPPED_TEXT.to_owned()) });
        let result = r#"{"type":"result","subtype":"error_during_execution","is_error":true,"session_id":"s","duration_ms":5,"usage":{}}"#;
        for ending in ["stop", "withdrawn", "fallback", "lost"] {
            let mut fold = ClaudeFold::new();
            fold.set_session_id("s");
            step_line(&mut fold, &ask_request_line("req-1", two_questions()), &mut |_| {});
            fold.answer_ask(&ask_block_id("req-1", 0), AskReply::Picked(vec!["Postgres".into()])).expect("the first answer");
            assert_eq!(ask_answers(&fold)[1], None, "the second waits");
            match ending {
                "stop" => {
                    fold.note_stopping();
                    step_line(&mut fold, result, &mut |_| {});
                }
                "withdrawn" => step_line(&mut fold, r#"{"type":"control_cancel_request","request_id":"req-1"}"#, &mut |_| {}),
                "fallback" => {
                    fold.interrupt_live_turns();
                }
                _ => {
                    fold.abandon_live_turns("the process exited");
                }
            }
            let answers = ask_answers(&fold);
            assert_eq!(answers[0].as_ref().map(|answer| answer.other.clone()), Some(None), "{ending}: the pick stays");
            assert_eq!(answers[1], not_answered, "{ending}");
            assert!(fold.pending_asks().is_empty(), "{ending}: nothing left to answer");
        }
    }

    /// A call with no questions in it still reaches the person, as an approval.
    #[test]
    fn an_ask_with_no_questions_falls_back_to_an_approval() {
        let mut fold = ClaudeFold::new();
        fold.set_session_id("s");
        step_line(&mut fold, &ask_request_line("req-3", serde_json::json!([])), &mut |_| {});
        assert_eq!(fold.pending_approvals().len(), 1);
    }

    #[test]
    fn step_line_announces_the_streamed_turn_before_its_deltas() {
        let mut fold = ClaudeFold::new();
        fold.set_session_id("s");
        fold.note_submission("r-1");
        let reply = serde_json::json!({
            "type": "assistant",
            "message": {"id": "msg-9", "content": [{"type": "text", "text": "hi"}]},
            "session_id": "s", "uuid": "u-9", "parent_tool_use_id": null,
        })
        .to_string();
        let mut events = Vec::new();
        step_line(&mut fold, &reply, &mut |event| events.push(event));
        assert!(
            matches!(
                events.as_slice(),
                [ProviderEvent::TurnIdentified { session_id, accepted, turn_id }, ProviderEvent::Deltas { .. }]
                if session_id == "s" && accepted == "r-1" && turn_id == "msg-9"
            ),
            "{events:?}"
        );
    }

}
