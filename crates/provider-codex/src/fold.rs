//! Decoded frames into render-ready deltas.
//!
//! RENDERING LANES: **`item/agentMessage/delta` grows the message while it is
//! written; `item/completed` is its last word** (docs/90 F-255: a 2000-word
//! answer used to be a minute of "Working…" and then the whole text at once).
//! Both address one block, filed under the item's id ([`message_key`]), so
//! there is no second lane to double-render: the completed item replaces the
//! streamed block with its whole `text`, in place.
//!
//! What a message without a completion leaves:
//!
//! * the turn was interrupted (`interrupt.jsonl`): the streamed text stays,
//!   settled as written;
//! * a steer made Codex abandon it and answer again under a new item id
//!   (`steer.jsonl`): it leaves when the new answer starts, or when the turn
//!   completes having closed another answer. Codex keeps no trace of it
//!   either, so a reopened session reads the same.
//!
//! `item/started` is carried, not rendered — except a `commandExecution`
//! start, which opens the command's running shell card so the wait reads as
//! running, never hung; the completion updates that same card in place.
//!
//! The agreement test: folding a fixture with its `item/agentMessage/delta`
//! lines stripped ends on the same transcript as folding it whole, and a
//! dedicated test proves the interrupted turn's streamed text survives.
//!
//! What the fold emits, per frame (every block through the shared
//! [`TranscriptBuilder`], which owns positions: a card is addressed by the
//! wire's item id, never by an index this fold keeps):
//!
//! * `item/agentMessage/delta`: one [`Delta::TurnStarted`] per unseen turn
//!   id, a [`Block::Text`] (`streaming: true`) for the first chunk and a
//!   [`Delta::TextDelta`] for each later one.
//! * `item/completed` with an `agentMessage` (non-empty text): that block
//!   with its complete text (`streaming: false`), added when no chunk came.
//! * `item/completed` with a `userMessage`: one [`Delta::TurnStarted`] with a
//!   [`Turn::User`] per unseen item id.
//! * `item/completed` with `reasoning` (non-empty): a [`Block::Thinking`].
//! * `item/completed` with `commandExecution`: a [`Block::ToolCall`] shell
//!   card (`Success` on `completed` plus exit 0, `Error` on `completed`
//!   otherwise or on `failed`, `Cancelled` on `declined`, `Running` while
//!   `inProgress`; an unknown future status fails closed to `Error`, never
//!   back to a spinner).
//! * `item/completed` with anything else: a [`Block::Generic`] carrying the
//!   wire kind, status, and text — carried, never dropped.
//! * `turn/plan/updated`: the turn's plan as one [`Block::Todo`] — the same
//!   plan/todo block Claude Code's TodoWrite produces. The first update
//!   adds the card; every later update rewrites it wholesale in place
//!   (replace, never append), so four updates still render one card
//!   showing the latest statuses.
//! * `turn/completed`: one [`Delta::TurnFinished`] per started turn, keyed on
//!   the wire turn id, with the turn's own tokens (the thread total's
//!   difference across the turn, never one request's `last`) and
//!   `cost_usd: 0.0` — the neutral unknown default, never a measurement:
//!   the protocol reports tokens, never money, and there is deliberately no
//!   cost field on [`crate::frame::TokenUsage`].
//! * `thread/tokenUsage/updated`: recorded against `(thread_id, turn_id)`;
//!   no deltas. `account/rateLimits/updated`: the account snapshot; no
//!   deltas. Everything else: no deltas.

use std::collections::HashMap;
use std::time::Instant;

use aui_protocol::{
    Answer, ApprovalBodyKind, ApprovalState, Attachment, AttachmentKind,
    Block, Delta, Diff, DiffStat, Hunk, MarkerKind, PermissionMode, Provider, ThinkingState, TodoItem,
    ToolBody, ToolKind, ToolStatus, Turn, TurnMeta, UploadState,
};
use provider::ProviderEvent;
use serde_json::Value;
use transcript_core::approval;
use transcript_core::builder::tool_key;
use transcript_core::tool::{split_lines, terminal_call, terminal_event, terminal_target, TerminalAnswer};
use transcript_core::{diff, is_terminal_tool, wall_ms_since, ToolEvent, TranscriptBuilder, Verbs};

pub use crate::account::AccountSnapshot;
use crate::child::{
    ApprovalKind, FileChangeApprovalParams, MCP_ELICITATION_ID_PREFIX,
    PermissionsApprovalParams, elicitation_is_tool_approval, permission_mode_from_codex,
};
use crate::frame::{decode_thread_item, AsyncQuestion, FileChangeEntry, Frame, Item, Notification, TokenCounts};
pub use transcript_core::{TERMINAL_RAN_VERB, TERMINAL_RUNNING_VERB};

/// Whether an `mcpToolCall` error refuses the call rather than failing
/// it: the wire reports a declined elicitation as a failed call with a
/// rejection message (`user rejected MCP tool call`), and the card must
/// read denied — never a success tick, never a forged run. A cancel
/// reports no rejection message, so the match covers its tokens too;
/// the recorded press (see [`CodexFold::record_decision`]) still wins
/// over this text fallback.
fn is_mcp_rejection(message: &str) -> bool {
    let message = message.to_lowercase();
    ["reject", "declin", "cancel", "abort", "denied"].iter().any(|token| message.contains(token))
}

/// The tool a non-terminal MCP call's approval names, `server/tool` (Baaz
/// titles the card by the tool's part).
fn mcp_card_kind(server: &str, tool: &str) -> String {
    if tool.is_empty() {
        if server.is_empty() { "MCP tool".to_owned() } else { server.to_owned() }
    } else if server.is_empty() {
        tool.to_owned()
    } else {
        format!("{server}/{tool}")
    }
}

/// The joined `text` content of an `mcpToolCall` result
/// (`McpToolCallResult.content[]`): what a terminal tool's JSON answer
/// rides in. `None` when the call reported no text — never an empty
/// string standing in for output.
fn mcp_result_text(result: &Value) -> Option<String> {
    let mut text = String::new();
    for item in result.get("content")?.as_array()? {
        if item.get("type").and_then(Value::as_str) == Some("text") {
            text.push_str(item.get("text").and_then(Value::as_str).unwrap_or_default());
        }
    }
    (!text.is_empty()).then_some(text)
}

/// The exit code an `mcpToolCall` item reports, when it reports one: a
/// terminal tool's answer parsed for `exit_code`. `None` for anything
/// else — never 0 by assumption.
fn mcp_exit_code(item: &Item) -> Option<i32> {
    let text = item.mcp_result().and_then(mcp_result_text)?;
    TerminalAnswer::parse(&text)?.exit_code
}

/// One baaz terminal `mcpToolCall` as its shell card (D51): the header
/// names the call's command (never the tool, never raw JSON), the body
/// is the run's output, and the status is the wire's — a rejected call
/// reads denied, a failed one failed, a still-open one running. Only a
/// clean `completed` reads success, and a nonzero exit code fails it
/// closed to error.
fn terminal_mcp_card(item: &Item) -> (ToolStatus, Block) {
    let (verbs, target) = terminal_call(item.mcp_tool(), item.mcp_arguments());
    let text = item.mcp_result().and_then(mcp_result_text);
    let answer = text.as_deref().and_then(TerminalAnswer::parse).unwrap_or_default();
    let rejected = item.mcp_error().is_some_and(is_mcp_rejection);
    let status = match (item.status(), item.mcp_error()) {
        ("inProgress", _) => ToolStatus::Running,
        (_, Some(_)) if rejected => ToolStatus::Cancelled,
        (_, Some(_)) => ToolStatus::Error,
        ("completed", None) => match answer.exit_code {
            Some(0) | None => ToolStatus::Success,
            Some(_) => ToolStatus::Error,
        },
        // `failed` without an error message, and any unknown future
        // status: failed closed to error, never back to a spinner.
        _ => ToolStatus::Error,
    };
    let output_lines = match (&status, answer.output_lines) {
        (_, Some(lines)) => lines,
        (ToolStatus::Running, None) => Vec::new(),
        (_, None) => text.as_deref().or(item.mcp_error()).map(split_lines).unwrap_or_default(),
    };
    let duration_ms = item.mcp_duration_ms().or(answer.duration_ms);
    let target = if verbs == Verbs::TERMINAL { terminal_target(target, answer.tab.as_deref()) } else { target };
    let card = terminal_event(item.id(), verbs, target, status, output_lines, answer.exit_code, duration_ms);
    (status, card.block())
}

/// Any other `mcpToolCall` as the MCP card every provider's calls draw: what
/// it was called with, and its answer, or its refusal or failure in words.
/// Never a success the wire did not report.
fn mcp_card(item: &Item) -> (ToolStatus, Block) {
    let (server, tool) = (item.mcp_server().to_owned(), item.mcp_tool().to_owned());
    let status = match (item.status(), item.mcp_error()) {
        ("inProgress", _) => ToolStatus::Running,
        (_, Some(error)) if is_mcp_rejection(error) => ToolStatus::Cancelled,
        ("completed", None) => ToolStatus::Success,
        _ => ToolStatus::Error,
    };
    let answer = item.mcp_error().map(str::to_owned).or_else(|| item.mcp_result().and_then(mcp_result_text)).unwrap_or_default();
    let target = [server.as_str(), tool.as_str()].iter().filter(|part| !part.is_empty()).copied().collect::<Vec<_>>().join(" \u{b7} ");
    let card = ToolEvent::new(item.id(), ToolKind::Mcp { server, tool }, target, status)
        .body(ToolBody::Mcp { params: approval::call_params(item.mcp_arguments()), result_json: answer })
        .duration(item.mcp_duration_ms());
    (status, card.block())
}

/// The `(server, tool)` an MCP tool-call elicitation gates, parsed out
/// of Codex's own gate message: `Allow the <server> MCP server to run
/// tool "<tool>"?`. Strict — anything else is not a gate this fold
/// names a tool for — and the server must equal the request's
/// `serverName`, so a mismatched message never mislabels the call.
pub(crate) fn parse_tool_gate(server_name: &str, message: &str) -> Option<(String, String)> {
    let rest = message.strip_prefix("Allow the ")?;
    let (server, rest) = rest.split_once(" MCP server to run tool \"")?;
    let tool = rest.strip_suffix('?').filter(|rest| rest.ends_with('"'))?;
    let tool = tool.strip_suffix('"')?;
    if server.trim().is_empty()
        || server != server_name
        || tool.trim().is_empty()
        || tool.contains('"')
    {
        return None;
    }
    Some((server.to_owned(), tool.to_owned()))
}

/// One `commandExecution` item as its shell card, shared by the running
/// card `item/started` opens and the update its completion lands in
/// place: the same status, verb, exit and body either way, so a command
/// never renders as two different cards. `live` reads running — the pill
/// and the elapsed belong to the open execution, never the finished one.
fn command_execution_block(item: &Item) -> (ToolEvent, ToolStatus, Option<i32>) {
    // Every `CommandExecutionStatus` in the schema, named: the wire status
    // is a plain string, so a future CLI version can send a fifth value
    // no arm names — that unknown fails closed to `Error`, never back to
    // a spinner that never stops.
    let status = match (item.status(), item.exit_code()) {
        ("inProgress", _) => ToolStatus::Running,
        ("completed", Some(0)) => ToolStatus::Success,
        ("completed", _) => ToolStatus::Error,
        ("failed", _) => ToolStatus::Error,
        ("declined", _) => ToolStatus::Cancelled,
        (_unknown, _) => ToolStatus::Error,
    };
    let exit_code = item.exit_code().and_then(|code| i32::try_from(code).ok());
    // B12: the wire's own duration when reported, so the pill reads real
    // elapsed instead of a missing clock.
    let duration_ms = item.command_duration_ms();
    // B12: a read-only command folds to a read/search card off its
    // `commandActions` — "Read notes.txt", "Searched for gamma" — never
    // a shell card for work that never shelled. Mixed commands stay
    // shell: one card per command.
    if let Some(event) = read_search_block(item, status, duration_ms) {
        return (event, status, exit_code);
    }
    let output_lines = item.aggregated_output().map(split_lines).unwrap_or_default();
    let event = ToolEvent::new(item.id(), ToolKind::Shell, display_command(item.command()), status)
        .duration(duration_ms)
        .body(ToolBody::Shell { output_lines, exit_code, live: matches!(status, ToolStatus::Running) });
    (event, status, exit_code)
}

/// B12: a read-only `commandExecution` as a read/search card, from its
/// `commandActions`: all reads (or listings) read, all searches search.
/// Anything else — mixed, unknown, action-less, or a failed or denied
/// run — stays shell (`None`): a failure keeps its error card with the
/// run's output, never a quiet label over lost stderr.
fn read_search_block(item: &Item, status: ToolStatus, duration_ms: Option<u64>) -> Option<ToolEvent> {
    if !matches!(status, ToolStatus::Success | ToolStatus::Running) {
        return None;
    }
    let actions = item.command_actions();
    if actions.is_empty() {
        return None;
    }
    let mut reads = 0;
    let mut searches = 0;
    for action in actions {
        match action.action_type.as_str() {
            "read" | "listFiles" => reads += 1,
            "search" => searches += 1,
            _ => return None,
        }
    }
    let kind = match (reads, searches) {
        (1.., 0) => ToolKind::Read,
        (0, 1..) => ToolKind::Search,
        _ => return None,
    };
    let non_empty = |field: &str| (!field.trim().is_empty()).then(|| field.to_owned());
    let target = if matches!(kind, ToolKind::Read) {
        actions
            .iter()
            .find_map(|action| non_empty(&action.path))
            .or_else(|| actions.iter().find_map(|action| non_empty(&action.name)))
    } else {
        actions
            .iter()
            .find_map(|action| non_empty(&action.query))
            .or_else(|| actions.iter().find_map(|action| non_empty(&action.path)))
    }
    .unwrap_or_else(|| display_command(item.command()));
    Some(ToolEvent::new(item.id(), kind, target, status).duration(duration_ms))
}

/// The model's command with the runner unwrapped: the server wraps what
/// the model asked for in `<shell> -c '<inner>'` (single- or
/// double-quoted), and the card titles the inner command — the wrapper
/// is how it ran, not what was asked. Unwraps one layer only; anything
/// else renders verbatim, and the full wrapper stays in the fixture.
fn display_command(command: &str) -> String {
    let Some(arg) = shell_wrapper_arg(command) else { return command.to_owned() };
    // The wrapper takes exactly one argument: anything that is not one
    // shell word (extra words, trailing garbage, unterminated quotes) is
    // not a clean wrapper invocation — leave the whole command verbatim
    // rather than guessing which half the model meant.
    parse_shell_word(arg)
        .filter(|(_, rest)| rest.is_empty())
        .map(|(word, _)| word)
        .unwrap_or_else(|| command.to_owned())
}

/// The single argument of a `-c` wrapper invocation, when `command` is
/// one: `<shell> (-c | -lc) <arg>` where the shell is `sh`, `bash`, or
/// `zsh` with an optional `/bin/` prefix. A command that merely starts
/// with a shell path but is not a `-c` wrapper (`/bin/zsh script.sh`)
/// is not unwrapped.
fn shell_wrapper_arg(command: &str) -> Option<&str> {
    // Longest prefixes first so `/bin/` never shadows the bare name.
    for shell in ["/bin/bash", "/bin/zsh", "/bin/sh", "bash", "zsh", "sh"] {
        for flag in ["-lc", "-c"] {
            let prefix = format!("{shell} {flag} ");
            if let Some(arg) = command.strip_prefix(prefix.as_str()) {
                return Some(arg);
            }
        }
    }
    None
}

/// Parse one POSIX shell word from the front of `input`, returning the
/// word's value plus the unparsed remainder. Single quotes carry
/// everything literally (so `'it'\''s'` is `it's`); inside double quotes
/// a backslash escapes only `"`, `\`, `$`, `` ` ``, and newline (so
/// `"a\"b"` is `a"b`); elsewhere a backslash escapes the next byte.
/// An unterminated quote is not a word — `None`.
fn parse_shell_word(input: &str) -> Option<(String, &str)> {
    let mut word = String::new();
    let mut chars = input.char_indices().peekable();
    match chars.peek() {
        Some((_, first)) if !first.is_whitespace() => {}
        _ => return None,
    }
    // The unparsed remainder: the whitespace run where the word stopped,
    // or empty when the word ran to the end of the string.
    let mut rest = "";
    while let Some((index, char)) = chars.next() {
        if char.is_whitespace() {
            rest = &input[index..];
            break;
        }
        match char {
            '\'' => {
                let mut closed = false;
                for (_, char) in chars.by_ref() {
                    if char == '\'' {
                        closed = true;
                        break;
                    }
                    word.push(char);
                }
                if !closed {
                    return None;
                }
            }
            '"' => {
                let mut closed = false;
                let mut escaped = false;
                for (_, char) in chars.by_ref() {
                    if escaped {
                        // Inside double quotes a backslash escapes only
                        // `"`, `\`, `$`, backtick, and newline; otherwise
                        // both bytes survive.
                        if !matches!(char, '"' | '\\' | '$' | '`' | '\n') {
                            word.push('\\');
                        }
                        word.push(char);
                        escaped = false;
                    } else if char == '\\' {
                        escaped = true;
                    } else if char == '"' {
                        closed = true;
                        break;
                    } else {
                        word.push(char);
                    }
                }
                if !closed {
                    return None;
                }
            }
            '\\' => {
                // A trailing backslash escapes nothing: not a word.
                let (_, next) = chars.next()?;
                word.push(next);
            }
            char => word.push(char),
        }
    }
    Some((word, rest))
}

/// A `fileChange`'s display hunks: `add` content as all-addition rows, a
/// unified diff one hunk per `@@` header, numbered from it (a diff without
/// one from 1).
fn file_change_hunks(changes: &[FileChangeEntry]) -> Vec<Hunk> {
    let mut hunks = Vec::new();
    for change in changes {
        let header = format!("@@ {} @@", change.path);
        if change.kind == "add" {
            hunks.push(Hunk { header, lines: diff::addition_lines(&change.diff) });
            continue;
        }
        let lines: Vec<&str> = change.diff.lines().collect();
        let mut starts: Vec<usize> = (0..lines.len()).filter(|&i| hunk_starts(lines[i]).is_some()).collect();
        if starts.first() != Some(&0) {
            starts.insert(0, 0);
        }
        for (n, &from) in starts.iter().enumerate() {
            let to = starts.get(n + 1).copied().unwrap_or(lines.len());
            let (skip, old, new) = lines.get(from).and_then(|line| hunk_starts(line)).map_or((0, 1, 1), |(old, new)| (1, old, new));
            hunks.push(Hunk { header: header.clone(), lines: diff::hunk_lines(lines[from + skip..to].iter().copied(), old, new, false) });
        }
    }
    hunks
}

/// The `(old, new)` first lines a `@@ -a,b +c,d @@` header names.
fn hunk_starts(line: &str) -> Option<(u32, u32)> {
    let (old, new) = line.strip_prefix("@@ -")?.split_once(" +")?;
    let first = |side: &str| side.split([',', ' ']).next()?.parse().ok();
    Some((first(old)?, first(new)?))
}

/// The `+N/−N` chip over one `fileChange` item's own change entries.
/// `files` is the entry count, never a line count.
fn file_change_stat(changes: &[FileChangeEntry]) -> DiffStat {
    let hunks = file_change_hunks(changes);
    diff::stat(hunks.iter().map(|hunk| hunk.lines.as_slice()), changes.len() as u64)
}

/// The `fileChange` item as one display diff (see [`file_change_hunks`]).
fn file_change_diff(path: &str, changes: &[FileChangeEntry]) -> Diff {
    let hunks = file_change_hunks(changes);
    let stat = diff::stat(hunks.iter().map(|hunk| hunk.lines.as_slice()), 0);
    Diff { path: path.to_owned(), hunks, added: stat.added as u32, removed: stat.removed as u32 }
}

/// What a `fileChange` ask would change, one diff per file.
fn file_change_diffs(changes: &[FileChangeEntry]) -> Vec<Diff> {
    changes.iter().map(|change| file_change_diff(&change.path, std::slice::from_ref(change))).collect()
}

/// A pending MCP tool-call elicitation's card, keyed by the gated call's
/// `(turn, server, tool)` triple: the elicitation names no item id, so
/// its `mcpToolCall` item cannot address the card directly, and the
/// triple is the join the item settles through. The first pending
/// elicitation for a triple wins.
type ElicitationSite = String;

/// The person's pressed choice on one approval card, remembered when the
/// adapter answers so the completing item settles from the press rather
/// than the wire's error text. A cancel reports no rejection message,
/// so without this the card would read allowed after "Deny and stop".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PersonDecision {
    Accept,
    AcceptForSession,
    Decline,
    Cancel,
    Unknown,
}

impl PersonDecision {
    fn from_choice(choice: &str) -> Self {
        match choice {
            "accept" => PersonDecision::Accept,
            "accept-for-session" => PersonDecision::AcceptForSession,
            "decline" => PersonDecision::Decline,
            "cancel" => PersonDecision::Cancel,
            _ => PersonDecision::Unknown,
        }
    }
}

/// The answers a Codex approval takes, in the one vocabulary (docs/82
/// 5.5): Once (`accept`) and Deny (`decline`) everywhere, and — with
/// `for_session`, the command and file-change lanes — This session
/// (`accept-for-session`). The ids ride `DecideApproval` verbatim: the
/// adapter answers exactly these on each lane, so the card declares
/// exactly these. The elicitation response schema admits no scope, and a
/// card must never offer what the wire cannot carry. Always here is
/// absent: nothing Codex persists is reachable from this protocol. Deny
/// and stop (`cancel`) is not an answer in the vocabulary — Stop stops the
/// turn.
pub fn codex_choices(for_session: bool) -> Vec<aui_protocol::ApprovalChoice> {
    let mut choices = vec![provider::ApprovalAnswer::Once.choice("accept")];
    if for_session {
        choices.push(provider::ApprovalAnswer::ThisSession.choice("accept-for-session"));
    }
    choices.push(provider::ApprovalAnswer::Deny.choice("decline"));
    choices
}

/// The id of an approval card (empty for any other block).
fn approval_id_of(card: &Block) -> &str {
    match card {
        Block::Approval { id, .. } => id,
        _ => "",
    }
}

/// Whether a command ask takes "This session" (`acceptForSession`), so its
/// card may offer it (rule 13, docs/90 2.11 F-110). When its
/// `availableDecisions` lists it, yes. A plain command ask (`kind`
/// `command`, or none from an older server) takes it although the list
/// never names it: probed twice on codex-cli 0.172.0 (docs/90-evidence 2.6
/// control run, 2.11 G0) — under `untrusted` the list is accept, the prefix
/// amendment and cancel, and an `acceptForSession` answer runs the command
/// and stops the thread asking again (`decline`, also unlisted, is
/// honoured too: the list is what a client "may present", not what the
/// server takes). Any other kind — `writeStdin`, `humanCommand` (the schema:
/// "only accept, decline and cancel are valid"), one not known yet — offers
/// it only when listed.
fn takes_accept_for_session(params: &Value) -> bool {
    let listed = params
        .get("availableDecisions")
        .and_then(Value::as_array)
        .is_some_and(|decisions| decisions.iter().any(|decision| decision.as_str() == Some("acceptForSession")));
    let plain_command = matches!(params.get("kind").and_then(Value::as_str), None | Some("command"));
    listed || plain_command
}

/// The two grants an `item/permissions/requestApproval` can be answered
/// with: what was requested, for this turn (Once) or this session. The
/// choice id IS the answer shape (`{permissions, scope}`).
pub fn permission_choices(permissions: &Value) -> Vec<aui_protocol::ApprovalChoice> {
    let grant = |scope: &str| serde_json::json!({ "permissions": permissions, "scope": scope }).to_string();
    vec![
        provider::ApprovalAnswer::Once.choice(grant("turn")),
        provider::ApprovalAnswer::ThisSession.choice(grant("session")),
    ]
}

/// A failed turn's card words: the kind its typed `codexErrorInfo` (or
/// upstream status) names — a usage limit or a 429 is a rate limit — then
/// the server's message.
fn failure_card_words(failure: Option<&crate::frame::TurnFailure>) -> (transcript_core::failure::FailureKind, String) {
    use transcript_core::failure::FailureKind;
    let Some(failure) = failure else { return (FailureKind::Other, String::new()) };
    let kind = match (failure.info.as_deref(), failure.http_status) {
        (_, Some(429)) | (Some("usageLimitExceeded" | "sessionBudgetExceeded"), _) => FailureKind::RateLimited,
        (Some("contextWindowExceeded"), _) => FailureKind::ContextFull,
        (Some("serverOverloaded" | "internalServerError"), _) | (_, Some(500..=599)) => FailureKind::Unavailable,
        (Some(name), _) if name.ends_with("ConnectionFailed") || name == "responseStreamDisconnected" => {
            FailureKind::Unavailable
        }
        _ => FailureKind::from_words(&failure.message),
    };
    (kind, failure.message.clone())
}

/// The card kind that closes a turn whose `codex app-server` died under it
/// ([`CodexFold::abandon_live_turn`]): an error block naming the exit.
pub const CHILD_EXITED_CARD: &str = "codex-child-exited";

/// Why an approval card the dead child raised reads "Not run — …".
const CODEX_STOPPED: &str = "Codex stopped";
/// Why a card whose item Codex declined with no press from the person reads
/// "Not run — …".
const CODEX_WITHDREW: &str = "Codex withdrew it";
/// Why an unanswered card of a stopped turn reads "Not run — …".
const TURN_STOPPED: &str = "Turn stopped";

/// The key one message's block is filed under, from its first chunk to its
/// completion: the turn and the item, as a replayed history may number its
/// items per turn.
fn message_key(turn_id: &str, item_id: &str) -> String {
    format!("message:{turn_id}:{item_id}")
}

/// The key the turn's plan card is filed under.
fn plan_key(turn_id: &str) -> String {
    format!("plan:{turn_id}")
}

/// How a card nobody can answer any more settles: `Denied` only when
/// the person pressed decline (or deny-and-stop) on it; otherwise
/// `Cancelled` with `reason` — the ask was abandoned, not refused.
fn abandoned_state(pressed: &HashMap<String, PersonDecision>, approval_id: &str, reason: &str) -> ApprovalState {
    let refused = matches!(pressed.get(approval_id), Some(PersonDecision::Decline | PersonDecision::Cancel));
    approval::abandoned(refused, reason)
}

/// The fold: decoded frames in, [`Delta`]s out.
///
/// Stateful only where the wire is relational: `(thread_id, turn_id)` →
/// per-turn tokens (usage arrives on its own notification, after the
/// text), the joins approvals settle through, the server-minted session
/// mapping. Where a card sits is the [`TranscriptBuilder`]'s business: the
/// fold names cards by item id (`tool:<item>`, `approval:<item>`,
/// `plan:<turn>`).
#[derive(Clone, Debug, Default)]
pub struct CodexFold {
    /// The context the latest model request carried (`last.totalTokens`),
    /// and the turn it was reported for; plus the one before, from an
    /// earlier turn: a compaction's "before" (docs/85 10.4) — its own
    /// update arrives first and already reads the compacted size.
    context_now: Option<(String, u64)>,
    context_before: Option<u64>,
    session_id: Option<String>,
    thread_id: Option<String>,
    model: Option<String>,
    /// The approval mode last reported or picked, when known: what a new
    /// report is compared against, so only a move is announced.
    permission_mode: Option<PermissionMode>,
    /// The transcript: positions, open cards, open approvals.
    builder: TranscriptBuilder,
    /// The questions the live turn asked and still waits on, by message
    /// (docs/90 F-274), the one to tell the app about, and the answers on
    /// their way: their echoes are the cards' own words.
    asks: Vec<AsyncAsk>,
    raised_ask: Option<(String, String)>,
    answer_echoes: Vec<String>,
    /// The messages still being written, as `(turn_id, item_id)`: a chunk
    /// drew them and no `item/completed` has closed them yet.
    open_messages: Vec<(String, String)>,
    /// What the person's Stop cut off, as `(thread_id, text)`, until the pump
    /// hands it back to Codex ([`Self::take_cut_off`], docs/90 F-257).
    cut_off: Option<(String, String)>,
    /// Full submitted text → the bubble text (`SubmitInput.display_text`):
    /// the provider echoes the whole input, so the user turn shows the
    /// short text instead. Recorded before `turn/start` is written, so an
    /// echo that beats the answer still finds it (docs/81 B PM-10). The
    /// turn-keyed map below wins when the echo names its turn; this one
    /// covers echoes that do not, and echoes that arrive first.
    display_by_text: HashMap<String, String>,
    /// Turn id from the submit ack → the bubble text: the join the submit
    /// creates. Recorded when `turn/start` answers, read when the turn's
    /// `userMessage` item completes (live and `thread/resume` alike).
    display_by_turn: HashMap<String, String>,
    /// Turns that already closed an `agentMessage` through `item/completed`
    /// (docs/90 F-096): a message still open at a normal `turn/completed` is
    /// text Codex abandoned (a steer restarted the answer), never text to
    /// keep.
    answered_turns: std::collections::HashSet<String>,
    /// Per `(thread, turn)`: the thread's total before the turn's first
    /// usage update, and its total at the latest one. The turn's figure is
    /// the difference ([`Self::usage_for`]).
    usage: HashMap<(String, String), (TokenCounts, TokenCounts)>,
    account: AccountSnapshot,
    current_turn: Option<String>,
    /// The turn `turn/started` opened and no `turn/completed` has closed
    /// yet: what [`CodexFold::abandon_live_turn`] closes when the child
    /// dies under it.
    live_turn: Option<String>,
    /// docs/90 7.1: the live turn's ask — its `userMessage` item id and
    /// bubble text — while the turn runs, so a Stop before anything came
    /// back can take the ask out and hand its words back. Cleared at the
    /// turn's end.
    live_ask: Option<(String, String, String)>,
    /// docs/90 7.1: the words a retracted ask handed back, for the step to
    /// report once ([`Self::take_restored_prompt`]).
    restored_prompt: Option<String>,
    /// History turn ids already folded from a `thread/resume` response, so
    /// a second resume folds nothing twice. Live turns never land here —
    /// a resumed turn is completed, and the server never re-emits it.
    resumed_turns: std::collections::HashSet<String>,
    /// Wire item id → the `fileChange` item's `changes` as its
    /// `item/started` reported them. The `item/fileChange/requestApproval`
    /// names no path and no diff — both ride the item — so the approval
    /// reads this back to face its card with the paths and a bounded
    /// diff preview. Dropped when the item completes; bounded at 64.
    file_changes: HashMap<String, Vec<FileChangeEntry>>,
    /// `(turn, server, tool)` → the pending MCP tool-call elicitation
    /// gating that call (its card's approval id). The elicitation names
    /// no item id, so this is the join its `mcpToolCall` item settles
    /// through.
    elicitation_sites: HashMap<(String, String, String), ElicitationSite>,
    /// Approval id → the person's pressed choice, recorded when the
    /// adapter answers (`DecideApproval`). The completing item settles
    /// from this first; the error-text match is only the fallback when
    /// no press was recorded. Consumed on settle and bounded, so a gate
    /// that never completes cannot grow it.
    decisions: HashMap<String, PersonDecision>,
    /// Approval id → the person's press for every other (command, file)
    /// approval: those settle from their item's own completion, and this
    /// only tells a person's decline from an ask nobody answered — a card
    /// the turn or the child abandoned reads `Cancelled` ("Not run — …"),
    /// never `Denied`. Kept apart from `decisions` so it can never crowd
    /// out an elicitation; consumed when the card settles, bounded.
    pressed: HashMap<String, PersonDecision>,
    /// Asks carded and not yet answered, oldest first. Codex takes the
    /// answers to one turn's asks in the order it raised them: an answer to
    /// a later ask does nothing while an earlier one waits (probed,
    /// `docs/90-evidence/2.11/probe.md`, F-110 — two code-mode commands, the
    /// later one answered first, ran only once the earlier was answered). So
    /// one ask is up at a time, and the rest wait in `held`.
    ///
    /// Per thread (docs/90 2.11b): a native subagent is a thread of its own,
    /// and its asks never wait behind the lead's, nor the lead's behind its.
    /// Entries are `(thread, approval id)`.
    awaiting: Vec<(String, String)>,
    /// Asks raised behind an unanswered one of their thread, oldest first:
    /// `(thread, turn, card)`, carded when everything before them is
    /// answered.
    held: Vec<(String, String, Block)>,
    /// The server request id each carded or held ask arrived under → its
    /// approval id: what `serverRequest/resolved` names when Codex settles
    /// an ask itself (2.11b).
    asked: HashMap<String, String>,
    /// The session's own thread (set by the adapter; else the first
    /// `thread/started`): a native subagent's thread is any other.
    root_thread: Option<String>,
    /// A subagent turn → the session turn it runs under (2.11b): its frames
    /// fold into that turn, so the lead's turn is not taken over — the app
    /// read the lead idle when the subagent's turn ended.
    turn_alias: HashMap<String, String>,
    /// The session workspace (`thread/start` cwd): what an MCP
    /// elicitation approval names as its cwd, since the gated tool runs
    /// there and the request itself names none.
    workspace: Option<String>,
    /// B12: reasoning item id → when its `item/started` arrived: the
    /// arrival clock for traces the wire never times. Bounded at 64;
    /// dropped when the item completes.
    reasoning_started: HashMap<String, Instant>,
    /// docs/90 7.2 (F-111): native subagent thread → its card in the
    /// lead's turn, with the fold its own items go through. Ordered so a
    /// turn's end settles them in a fixed order. Bounded at 64.
    subagents: std::collections::BTreeMap<String, Subagent>,
}

/// docs/90 7.2 (F-111): one native Codex subagent (a `spawn_agent` child
/// thread), drawn as one `SubAgent` card in the lead's turn. Its own turn
/// and items fold through a fold of their own — rooted at its thread — so
/// the card carries what the lead's transcript would have drawn for them,
/// nested and labelled as the subagent's, and the lead's own answer stays
/// last in its turn.
#[derive(Clone, Debug)]
struct Subagent {
    /// The card's block id (the spawn item's id, else `subagent-<thread>`).
    id: String,
    /// What the card names: the agent's path, its task's first line, or
    /// [`SUBAGENT_TARGET`].
    target: String,
    status: ToolStatus,
    /// The lead turn the card sits in.
    turn_id: String,
    /// The subagent thread's own fold.
    fold: Box<CodexFold>,
}

/// What a subagent card names before anything says more.
const SUBAGENT_TARGET: &str = "Subagent";

/// The builder key of subagent `thread`'s card.
fn subagent_key(thread: &str) -> String {
    format!("subagent:{thread}")
}

/// A subagent's card: running until its own turn ends, carrying every
/// assistant turn its thread folded.
fn subagent_block(sub: &Subagent) -> Block {
    let turns = sub.fold.builder.session().turns.iter().filter(|turn| matches!(turn, Turn::Assistant { .. })).cloned().collect();
    ToolEvent::new(&sub.id, ToolKind::SubAgent, sub.target.clone(), sub.status)
        .body(ToolBody::SubAgent { turns })
        .block()
}

/// The first line of a subagent's task, cut to a card header's length.
fn task_line(text: &str) -> String {
    let line = text.lines().map(str::trim).find(|line| !line.is_empty()).unwrap_or_default();
    match line.char_indices().nth(80) {
        Some((at, _)) => format!("{}\u{2026}", &line[..at]),
        None => line.to_owned(),
    }
}

/// A collab call that is not a spawn, in words (docs/90 7.2): the raw
/// item type read as a label (F-111's addendum).
fn collab_label(tool: &str) -> String {
    match tool {
        "wait" | "waitAgent" | "wait_agent" => "Waited for subagents".to_owned(),
        "sendInput" | "send_input" | "sendMessage" | "send_message" => "Messaged a subagent".to_owned(),
        "closeAgent" | "close_agent" => "Closed a subagent".to_owned(),
        "resumeAgent" | "resume_agent" => "Resumed a subagent".to_owned(),
        "" => "Subagent call".to_owned(),
        other => format!("Subagent call · {other}"),
    }
}

/// docs/90 7.7: the card an item that is work draws — `running` at its
/// start, settled at its end: a web search as "Searched the web · <query>"
/// (F-016), a file change and an MCP call as their own cards, and a kind
/// this build does not know under its own type name with its best words.
/// `None` for an item that draws no card (a nameless one).
/// The words `answers` gives the card `id`, if any.
fn given<'a>(answers: &'a [(String, String)], id: &str) -> Option<&'a str> {
    answers.iter().find(|(card, _)| card == id).map(|(_, words)| words.trim()).filter(|words| !words.is_empty())
}

/// A message of the live turn that asks the person something and goes on
/// working: its turn, its text and its questions.
#[derive(Clone, Debug)]
struct AsyncAsk {
    turn_id: String,
    item_id: String,
    text: String,
    questions: Vec<AsyncQuestion>,
}

impl AsyncAsk {
    /// No `:`: the app splits block keys on it.
    fn card_id(&self, index: usize) -> String {
        format!("ask-{}-{index}", self.item_id.replace(':', "_"))
    }

    fn has_card(&self, card: &str) -> bool {
        (0..self.questions.len()).any(|index| self.card_id(index) == card)
    }

    fn card(&self, index: usize, answer: Option<Answer>) -> Block {
        let question = &self.questions[index];
        Block::Question {
            id: self.card_id(index),
            header: String::new(),
            prompt: question.title.clone(),
            subtitle: String::new(),
            options: question
                .options
                .iter()
                .enumerate()
                .map(|(at, label)| aui_protocol::QuestionOption { label: label.clone(), description: String::new(), key: (at + 1).to_string(), preview: None })
                .collect(),
            multi: false,
            allow_other: false,
            answer,
            timeout_ms: None,
        }
    }
}

fn item_card(item: &Item, running: bool) -> Option<Block> {
    match item.kind() {
        "webSearch" => {
            let status = if running { ToolStatus::Running } else { ToolStatus::Success };
            let target = if item.text().is_empty() { item.web_url().to_owned() } else { item.text().to_owned() };
            let results = match item.web_url() {
                "" => Vec::new(),
                url => vec![aui_protocol::WebResult {
                    title: url.to_owned(),
                    url: url.to_owned(),
                    domain: url.split("//").nth(1).and_then(|rest| rest.split('/').next()).unwrap_or_default().to_owned(),
                }],
            };
            Some(
                ToolEvent::new(item.id(), ToolKind::Web, target, status)
                    .verbs(Verbs::WEB_SEARCH)
                    .body(ToolBody::Web { results, hidden: 0 })
                    .block(),
            )
        }
        "imageGeneration" => {
            let (path, failure) = item.picture();
            let status = match item.status() {
                _ if running => ToolStatus::Running,
                _ if !failure.is_empty() => ToolStatus::Error,
                "failed" | "incomplete" => ToolStatus::Error,
                _ => ToolStatus::Success,
            };
            let name = path.rsplit('/').next().unwrap_or_default();
            let target = if failure.is_empty() { name } else { failure };
            let body = if path.is_empty() { ToolBody::None } else { ToolBody::Browser { action: String::new(), screenshot: Some(path.to_owned()), caption: None } };
            Some(ToolEvent::new(item.id(), ToolKind::Browser, target.to_owned(), status).verbs(Verbs::PICTURE).body(body).block())
        }
        "imageView" => {
            let status = if running { ToolStatus::Running } else { ToolStatus::Success };
            let target = item.picture().0.to_owned();
            Some(ToolEvent::new(item.id(), ToolKind::Read, target, status).verbs(Verbs::fixed("Looked at")).body(ToolBody::Read { lines: 0, output_lines: Vec::new() }).block())
        }
        "fileChange" if running => {
            let changes = item.changes();
            let is_write = !changes.is_empty() && changes.iter().all(|change| change.kind == "add");
            let kind = if is_write { ToolKind::Write } else { ToolKind::Edit };
            let path = changes.first().map(|change| change.path.clone()).unwrap_or_default();
            Some(ToolEvent::new(item.id(), kind, path.clone(), ToolStatus::Running).body(ToolBody::Edit { diff: file_change_diff(&path, changes) }).block())
        }
        "mcpToolCall" if running => {
            let (server, tool) = (item.mcp_server(), item.mcp_tool());
            if server == crate::terminal::SERVER_NAME && is_terminal_tool(tool) {
                return Some(terminal_mcp_card(item).1);
            }
            if let Some((_, card)) = screenshot_card(item, true) {
                return Some(card);
            }
            Some(mcp_card(item).1)
        }
        "" => None,
        kind => {
            let status = match (item.status(), running) {
                ("", true) => "inProgress",
                ("", false) => "completed",
                (status, _) => status,
            };
            Some(Block::Generic { kind: kind.to_owned(), status: status.to_owned(), text: item.text().to_owned() })
        }
    }
}

/// docs/90 7.9 (F-067): Baaz's own `browser_screenshot` call as a Browser
/// card with the kept picture in it (named by the result's own line,
/// [`mcp_bridge::browser::screenshot_path`]), not an MCP row; `None` for
/// any other call. A refused or failed call reads so, with no picture.
fn screenshot_card(item: &Item, running: bool) -> Option<(ToolStatus, Block)> {
    if item.mcp_server() != crate::terminal::SERVER_NAME || item.mcp_tool() != "browser_screenshot" {
        return None;
    }
    let status = match item.status() {
        _ if running => ToolStatus::Running,
        "inProgress" => ToolStatus::Running,
        "completed" if item.mcp_error().is_none() => ToolStatus::Success,
        _ => ToolStatus::Error,
    };
    let text: String = item
        .mcp_result()
        .and_then(|result| result.get("content"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|part| part.get("text").and_then(Value::as_str))
        .collect::<Vec<_>>()
        .join("\n");
    let shot = mcp_bridge::browser::screenshot_path(&text).map(str::to_owned);
    let file = shot.as_deref().and_then(|path| path.rsplit('/').next()).unwrap_or_default().to_owned();
    let card = ToolEvent::new(item.id(), ToolKind::Browser, file, status)
        .verbs(Verbs::SCREENSHOT)
        .body(ToolBody::Browser { action: String::new(), screenshot: shot, caption: None })
        .duration(item.mcp_duration_ms())
        .block();
    Some((status, card))
}

/// Whether a collab call starts subagents.
fn is_spawn(tool: &str) -> bool {
    matches!(tool, "spawnAgent" | "spawn_agent")
}

impl CodexFold {
    /// An empty fold.
    pub fn new() -> Self {
        Self { builder: TranscriptBuilder::new(Provider::Codex), ..Self::default() }
    }

    /// The server-minted session id, once `thread/started` has been seen.
    pub fn session_id(&self) -> Option<&str> {
        self.session_id.as_deref()
    }

    /// The approval mode last reported or picked, when known.
    pub fn permission_mode(&self) -> Option<PermissionMode> {
        self.permission_mode
    }

    /// Record `mode` as the one in effect; `true` when that is a move.
    pub fn note_permission_mode(&mut self, mode: PermissionMode) -> bool {
        self.permission_mode.replace(mode) != Some(mode)
    }

    /// The latest turn id seen on `turn/started`, if any.
    pub fn current_turn(&self) -> Option<&str> {
        self.current_turn.as_deref()
    }

    /// Whether a turn is running now: started and not yet completed or
    /// abandoned (`current_turn` keeps the last turn's id after it ends).
    /// What a compact-now waits on.
    pub fn turn_running(&self) -> bool {
        self.live_turn.is_some()
    }

    /// docs/90 7.1: the words a Stop before the first reply handed back,
    /// once.
    pub fn take_restored_prompt(&mut self) -> Option<String> {
        self.restored_prompt.take()
    }

    /// The child died (docs/71 §2): settle every approval card it raised as
    /// cancelled ("Not run — Codex stopped"; `Denied` only where the person
    /// pressed decline) — nothing will ever answer them — and close the turn
    /// it was running with a [`CHILD_EXITED_CARD`] naming `reason`, the way
    /// an interrupted `turn/completed` would (but with no "Stopped" row: a
    /// lost child is not the person's Stop). Nothing open folds to nothing.
    pub fn abandon_live_turn(&mut self, reason: &str) -> Vec<Delta> {
        let turn_id = self.live_turn.take();
        if let Some(turn_id) = &turn_id {
            self.builder.open_turn(turn_id, None);
        }
        self.flush_held();
        let settled = self.builder.open_approvals().to_vec();
        let pressed = &self.pressed;
        self.builder.abandon(turn_id.as_deref(), CHILD_EXITED_CARD, reason, |id| {
            abandoned_state(pressed, id, CODEX_STOPPED)
        });
        self.pressed.retain(|id, _| !settled.contains(id));
        self.elicitation_sites.clear();
        if let Some(turn_id) = turn_id {
            let thread_id = self.thread_id.clone().unwrap_or_default();
            // A lost child is not the person's Stop: no "Stopped" row.
            self.finish_turn(
                &Notification::TurnCompleted {
                    thread_id,
                    turn_id,
                    status: "interrupted".into(),
                    duration_ms: 0,
                    failure: None,
                },
                false,
            );
        }
        self.builder.take()
    }

    /// The message a Stop cut off, once. Codex records only that the turn was
    /// aborted, never the words it had said (docs/90 F-257): "continue from
    /// where you stopped" started the essay again until they are handed back.
    pub(crate) fn take_cut_off(&mut self) -> Option<(String, String)> {
        self.cut_off.take()
    }

    /// Remember the effective model (from `model/list` or the turn params):
    /// it lands in the [`TurnMeta`] footer.
    pub fn set_model(&mut self, model: &str) {
        self.model = Some(model.to_owned());
    }

    /// Remember the session workspace (`thread/start` cwd): an MCP
    /// elicitation approval names this as its cwd, since the gated tool
    /// runs there and the request itself names none. Empty records
    /// nothing, so a missing workspace never blanks a known one.
    pub fn set_workspace(&mut self, workspace: &str) {
        if !workspace.trim().is_empty() {
            self.workspace = Some(workspace.to_owned());
        }
    }

    /// Remember the person's pressed choice for one approval id: called
    /// when the adapter answers (`DecideApproval`), so the completing
    /// item settles the card from the press. The press itself only moves
    /// the card once the answer is written ([`Self::decided`]).
    pub fn record_decision(&mut self, approval_id: &str, choice: &str) {
        // Only elicitation gates settle from the recorded press; every
        // other approval settles through its own completion, and keeping
        // their presses would fill the bounded map until it refused the
        // elicitations it exists for.
        if approval_id.is_empty() {
            return;
        }
        if !approval_id.starts_with(MCP_ELICITATION_ID_PREFIX) {
            if self.pressed.len() < 64 || self.pressed.contains_key(approval_id) {
                self.pressed.insert(approval_id.to_owned(), PersonDecision::from_choice(choice));
            }
            return;
        }
        if self.decisions.len() >= 64 && !self.decisions.contains_key(approval_id) {
            return;
        }
        self.decisions.insert(approval_id.to_owned(), PersonDecision::from_choice(choice));
    }

    /// The person's press reached Codex (the adapter wrote the answer): the
    /// card's buttons go now, not when the item ends (docs/90 2.11, F-110 —
    /// in code mode a pressed command's completion can wait on a sibling's
    /// ask, and a second press on the still-live card read "Codex withdrew
    /// it"). An allow reads Approving until the run settles it; a deny or
    /// deny-and-stop is Denied at once, and the declined completion then
    /// moves nothing. A permissions grant (its choice is the JSON answer)
    /// settles as before. The deltas to emit.
    pub fn decided(&mut self, approval_id: &str, choice: &str) -> Vec<Delta> {
        match PersonDecision::from_choice(choice) {
            PersonDecision::Accept | PersonDecision::AcceptForSession => {
                self.builder.approval_restated(approval_id, ApprovalState::Approving);
            }
            PersonDecision::Decline | PersonDecision::Cancel => {
                self.builder.approval_resolved(approval_id, ApprovalState::Denied);
            }
            PersonDecision::Unknown => {}
        }
        self.ask_answered(approval_id);
        self.builder.take()
    }

    /// Take back a press recorded by [`Self::record_decision`] whose answer
    /// never reached the child (the write failed): nobody decided it.
    pub fn forget_decision(&mut self, approval_id: &str) {
        self.pressed.remove(approval_id);
        self.decisions.remove(approval_id);
    }

    /// Remember the bubble text for a submit carrying `display_text`.
    /// `turn_id` is the submit ack's turn — the join the submit creates;
    /// `full_text` is the model-visible input the echo carries back. An
    /// empty display, or one identical to the input, records nothing, so
    /// the typed text renders as before.
    pub fn record_display_text(&mut self, turn_id: Option<&str>, full_text: &str, display: &str) {
        if display.is_empty() || display == full_text {
            return;
        }
        if full_text.len() > 131_072 {
            return;
        }
        if let Some(turn_id) = turn_id.filter(|id| !id.is_empty()) {
            if self.display_by_turn.len() < 64 {
                self.display_by_turn.insert(turn_id.to_owned(), display.to_owned());
            }
        }
        if self.display_by_text.len() < 64 {
            self.display_by_text.insert(full_text.to_owned(), display.to_owned());
        }
    }

    /// The turn's own figure for `(thread_id, turn_id)`: the thread total
    /// at its latest update minus the total before its first — every model
    /// request the turn made, not only the last (docs/81 B F-7).
    pub fn usage_for(&self, thread_id: &str, turn_id: &str) -> Option<TokenCounts> {
        self.usage
            .get(&(thread_id.to_owned(), turn_id.to_owned()))
            .map(|(before, latest)| latest.minus(before))
    }

    /// The latest account reading (see [`AccountSnapshot`]).
    pub fn account(&self) -> &AccountSnapshot {
        &self.account
    }

    /// Fold an `account/rateLimits/read` answer into the account snapshot:
    /// the same object the `account/rateLimits/updated` push carries, so
    /// one observe path serves the lane's connect-time read and the live
    /// pushes alike.
    pub fn observe_rate_limits(&mut self, result: &Value) {
        self.account.observe(result);
    }

    /// Fold one resumed history turn's items plus its completion into
    /// render-ready deltas. Each history turn renders exactly like its
    /// live twin: every item through the same [`Self::apply_item`] lane
    /// an `item/completed` notification takes, then one [`Delta`] finish
    /// with the adapter's model in its footer (history turns carry no
    /// per-turn usage). A turn id already resumed folds to nothing, so
    /// repeating the resume never duplicates history — and a new turn
    /// afterwards appends after it, never inside it.
    ///
    /// Call with the adapter's model already set ([`Self::set_model`]):
    /// the finish footer reads it.
    pub fn apply_resume_turns(&mut self, thread_id: &str, turns: &[Value]) -> Vec<Delta> {
        for turn in turns {
            let turn_id = turn.get("id").and_then(Value::as_str).unwrap_or_default().to_owned();
            if turn_id.is_empty() || !self.resumed_turns.insert(turn_id.clone()) {
                continue;
            }
            // What a resume reports for its last turn is that turn's last
            // request, not the turn: a 686k turn reopened as 49k. No figure
            // rather than that one.
            self.usage.remove(&(thread_id.to_owned(), turn_id.clone()));
            for item in turn.get("items").and_then(Value::as_array).into_iter().flatten() {
                self.apply_notification(&Notification::ItemCompleted {
                    thread_id: thread_id.to_owned(),
                    turn_id: turn_id.clone(),
                    item: decode_thread_item(item),
                });
            }
            self.apply_notification(&Notification::TurnCompleted {
                thread_id: thread_id.to_owned(),
                turn_id: turn_id.clone(),
                status: turn.get("status").and_then(Value::as_str).unwrap_or("completed").to_owned(),
                duration_ms: turn.get("durationMs").and_then(Value::as_u64).unwrap_or(0),
                failure: crate::frame::TurnFailure::decode(turn),
            });
        }
        self.builder.take()
    }

    /// Fold one decoded frame into render-ready deltas. Notifications
    /// render as the transcript; a server approval request cards its
    /// pending approval (the pump still routes the request itself — the
    /// answerable record and the tap — through [`crate::child`]).
    /// Anything else contributes nothing here.
    pub fn apply(&mut self, frame: &Frame) -> Vec<Delta> {
        if self.nest_subagent(frame) {
            return self.builder.take();
        }
        let Some(frame) = self.alias_subagent(frame) else { return self.builder.take() };
        match &frame {
            Frame::Notification(Notification::ServerRequestResolved { request_id, .. }) => self.request_resolved(request_id),
            Frame::Notification(notification) => self.apply_notification(notification),
            Frame::Request { id, method, params } => self.request(method, params, id),
            Frame::Response { .. } | Frame::ResponseError { .. } => {}
        }
        self.builder.take()
    }

    /// Fold one server request (see [`Self::request`]) into its deltas.
    pub fn apply_request(&mut self, method: &str, params: &Value, id: &Value) -> Vec<Delta> {
        self.request(method, params, id);
        self.builder.take()
    }

    /// Fold one server approval request into its pending approval card.
    /// Non-approval requests contribute nothing: our own calls are the
    /// pump's routing business, never the transcript's. An
    /// `mcp_tool_call` elicitation cards the same inline approval every
    /// other gate gets; any other elicitation cards nothing — it stays a
    /// question on the answerable surface, never a forged approval.
    fn request(&mut self, method: &str, params: &Value, id: &Value) {
        if method == "mcpServer/elicitation/request" {
            if elicitation_is_tool_approval(params) {
                self.apply_mcp_elicitation(params, id);
            }
            return;
        }
        match ApprovalKind::from_method(method) {
            Some(ApprovalKind::Command) => self.apply_command_approval(params, id),
            Some(ApprovalKind::FileChange) => self.apply_file_change_approval(params, id),
            Some(ApprovalKind::Permissions) => self.apply_permissions_approval(params, id),
            Some(ApprovalKind::McpElicitation) | Some(ApprovalKind::Unknown) => {
                self.apply_unknown_approval(method, params)
            }
            None => {}
        }
    }

    /// Card one approval request on its turn — or, while an earlier ask is
    /// still unanswered, hold it until that one is (see `awaiting`): a card
    /// is up only when pressing it takes effect (rule 13). A repeat request
    /// for an already-carded or held item cards nothing twice — a
    /// re-request never moves the card.
    fn card_approval(&mut self, params: &Value, request_id: &Value, turn_id: &str, card: Block) {
        let Block::Approval { id, .. } = &card else { return };
        if id.is_empty() || self.builder.approval_open(id) || self.held.iter().any(|(_, _, held)| approval_id_of(held) == id) {
            return;
        }
        if !request_id.is_null() && self.asked.len() < 256 {
            self.asked.insert(request_id.to_string(), id.clone());
        }
        let thread = params.get("threadId").and_then(Value::as_str).unwrap_or_default().to_owned();
        if self.awaiting.iter().any(|(waiting, _)| *waiting == thread) {
            self.held.push((thread, turn_id.to_owned(), card));
            return;
        }
        self.raise_approval(&thread, turn_id, card);
    }

    fn raise_approval(&mut self, thread: &str, turn_id: &str, card: Block) {
        let Block::Approval { id, .. } = &card else { return };
        self.awaiting.push((thread.to_owned(), id.clone()));
        self.builder.open_turn(turn_id, None);
        self.builder.approval_raised(turn_id, card);
    }

    /// `id` is answered, settled or gone: it waits no more, and the oldest
    /// ask held behind it on its thread comes up.
    fn ask_answered(&mut self, id: &str) {
        let Some(at) = self.awaiting.iter().position(|(_, waiting)| waiting == id) else { return };
        let (thread, _) = self.awaiting.remove(at);
        if let Some(next) = self.held.iter().position(|(held_thread, _, _)| *held_thread == thread) {
            let (thread, turn_id, card) = self.held.remove(next);
            self.raise_approval(&thread, &turn_id, card);
        }
    }

    /// A held ask that settles before its turn came (its item ended, the
    /// turn stopped, Codex withdrew it) is carded first, so the transcript
    /// still shows it.
    fn unhold(&mut self, id: &str) {
        if let Some(at) = self.held.iter().position(|(_, _, held)| approval_id_of(held) == id) {
            let (_, turn_id, card) = self.held.remove(at);
            self.builder.open_turn(&turn_id, None);
            self.builder.approval_raised(&turn_id, card);
        }
    }

    /// Every held ask, carded as it stands: the turn is over (or the child
    /// gone), so nothing is answered in order any more.
    fn flush_held(&mut self) {
        for (_, turn_id, card) in std::mem::take(&mut self.held) {
            self.builder.open_turn(&turn_id, None);
            self.builder.approval_raised(&turn_id, card);
        }
        self.awaiting.clear();
    }

    /// `serverRequest/resolved` (2.11b): Codex settled request `request_id`.
    /// After the person's answer that is the answer landing — the card
    /// already moved. With no press, Codex withdrew it (a stopped
    /// subagent's ask, an interrupted turn's): the card reads "Not run —
    /// Codex withdrew it" and stops holding the asks behind it.
    fn request_resolved(&mut self, request_id: &Value) {
        let Some(id) = self.asked.remove(&request_id.to_string()) else { return };
        let pressed = self.pressed.contains_key(&id) || self.decisions.contains_key(&id);
        let waiting = self.awaiting.iter().any(|(_, waiting)| *waiting == id) || self.held.iter().any(|(_, _, held)| approval_id_of(held) == id);
        if pressed || !waiting {
            return;
        }
        // Restated, not settled: a recorded session (or an answer from
        // outside this fold) can still end the item, and its completion
        // then gives the verdict.
        self.unhold(&id);
        self.builder.approval_restated(&id, ApprovalState::Cancelled { reason: Some(CODEX_WITHDREW.to_owned()) });
        self.ask_answered(&id);
    }

    /// Tell the fold the session's own thread (the adapter's, at open or
    /// resume): turns of any other thread are a native subagent's.
    pub fn set_root_thread(&mut self, thread_id: &str) {
        if !thread_id.is_empty() {
            self.root_thread = Some(thread_id.to_owned());
        }
    }

    /// docs/90 7.2 (F-111): a native subagent thread's own turn and items
    /// go into its card in the lead's turn (opened here, in the lead's
    /// running turn, when no spawn item named the thread first), never
    /// into the lead's transcript: before, they drew as the lead's own
    /// words — its final message under the lead's answer. The card is
    /// redrawn only when its thread's fold changed (a whole item, or the
    /// subagent's turn ending), never per streamed chunk. Its asks still
    /// card in the lead's turn ([`Self::alias_subagent`]), and its items'
    /// ends still settle them. The task the lead handed it is no bubble; it
    /// names a card nothing else named. Returns whether the frame was taken.
    fn nest_subagent(&mut self, frame: &Frame) -> bool {
        let Frame::Notification(notification) = frame else { return false };
        let (Some(thread), Some(root)) = (notification.thread_id(), self.root_thread.as_deref()) else { return false };
        if thread == root {
            return false;
        }
        let thread = thread.to_owned();
        let known = self.subagents.contains_key(&thread);
        match notification {
            Notification::TurnStarted { turn_id, .. } => {
                if !known {
                    let Some(live) = self.live_turn.clone() else { return false };
                    self.open_subagent(&thread, &live, &format!("subagent-{thread}"), "");
                }
                let Some(sub) = self.subagents.get_mut(&thread) else { return false };
                sub.status = ToolStatus::Running;
                let lead = sub.turn_id.clone();
                if self.turn_alias.len() < 64 {
                    self.turn_alias.insert(turn_id.clone(), lead);
                }
            }
            Notification::TurnCompleted { turn_id, status, .. } if known => {
                self.turn_alias.remove(turn_id);
                if let Some(sub) = self.subagents.get_mut(&thread) {
                    sub.status = match status.as_str() {
                        "completed" => ToolStatus::Success,
                        "interrupted" | "cancelled" => ToolStatus::Cancelled,
                        _ => ToolStatus::Error,
                    };
                }
            }
            Notification::ItemStarted { item, .. } | Notification::ItemCompleted { item, .. } if known => {
                if item.kind() == "userMessage" {
                    if let Some(sub) = self.subagents.get_mut(&thread).filter(|sub| sub.target == SUBAGENT_TARGET) {
                        let line = task_line(item.text());
                        if !line.is_empty() {
                            sub.target = line;
                            self.draw_subagent(&thread);
                        }
                    }
                    return true;
                }
                // The subagent telling its parent it is done: the card's
                // own end says that.
                if item.kind() == "subAgentActivity" && item.activity_kind() != "started" {
                    return true;
                }
                let lead = self.subagents[&thread].turn_id.clone();
                if matches!(notification, Notification::ItemStarted { .. }) {
                    self.remember_gate(item);
                } else {
                    self.settle_item_gate(&lead, item);
                }
            }
            Notification::AgentMessageDelta { .. } | Notification::PlanUpdated { .. } | Notification::TurnDiff { .. } if known => {}
            _ => return false,
        }
        let Some(sub) = self.subagents.get_mut(&thread) else { return true };
        let changed = !sub.fold.apply(frame).is_empty();
        if changed || matches!(notification, Notification::TurnStarted { .. } | Notification::TurnCompleted { .. }) {
            self.draw_subagent(&thread);
        }
        true
    }

    /// Open subagent `thread`'s card in `turn_id` — once: a spawn item
    /// that names a thread already carded only renames its card.
    fn open_subagent(&mut self, thread: &str, turn_id: &str, id: &str, target: &str) {
        if let Some(sub) = self.subagents.get_mut(thread) {
            if !target.is_empty() && sub.target != target {
                sub.target = target.to_owned();
                self.draw_subagent(thread);
            }
            return;
        }
        if self.subagents.len() >= 64 {
            return;
        }
        let mut fold = CodexFold::new();
        fold.set_root_thread(thread);
        let target = if target.is_empty() { SUBAGENT_TARGET.to_owned() } else { target.to_owned() };
        let sub = Subagent { id: id.to_owned(), target, status: ToolStatus::Running, turn_id: turn_id.to_owned(), fold: Box::new(fold) };
        self.builder.open_turn(turn_id, None);
        self.builder.add(turn_id, Some(&subagent_key(thread)), subagent_block(&sub));
        self.subagents.insert(thread.to_owned(), sub);
    }

    fn draw_subagent(&mut self, thread: &str) {
        let Some(sub) = self.subagents.get(thread) else { return };
        let block = subagent_block(sub);
        self.builder.update(&subagent_key(thread), block);
    }

    /// The lead's turn `turn_id` ended `status`: a subagent card in it
    /// still running stops with it when the turn was stopped or failed —
    /// nothing will end it otherwise — and its open commands settle.
    fn settle_subagents(&mut self, turn_id: &str, status: &str) {
        let end = match status {
            "interrupted" | "cancelled" => ToolStatus::Cancelled,
            "failed" => ToolStatus::Error,
            _ => return,
        };
        let threads: Vec<String> = self
            .subagents
            .iter()
            .filter(|(_, sub)| sub.turn_id == turn_id && sub.status == ToolStatus::Running)
            .map(|(thread, _)| thread.clone())
            .collect();
        for thread in threads {
            if let Some(sub) = self.subagents.get_mut(&thread) {
                sub.status = end;
                if let Some(own) = sub.fold.live_turn.clone() {
                    sub.fold.settle_running_commands(&own, status);
                    sub.fold.builder.take();
                }
            }
            self.draw_subagent(&thread);
        }
    }

    /// What an item's start tells the lead about an ask it may raise: a
    /// file change's diff, which its approval card shows.
    fn remember_gate(&mut self, item: &Item) {
        let changes = item.changes();
        if item.kind() == "fileChange" && !changes.is_empty() && self.file_changes.len() < 64 {
            self.file_changes.insert(item.id().to_owned(), changes.to_owned());
        }
    }

    /// An item's end settles the approval that gated it (in `turn_id`):
    /// allowed when it ran (even when it then failed), denied or withdrawn
    /// when it completed declined without running. A running item settles
    /// nothing.
    fn settle_item_gate(&mut self, turn_id: &str, item: &Item) {
        match item.kind() {
            "commandExecution" => {
                let (_, status, exit_code) = command_execution_block(item);
                if matches!(status, ToolStatus::Running) {
                    return;
                }
                let state = match status {
                    // Declined on the wire: the person's decline when
                    // they pressed one, else an ask Codex dropped.
                    ToolStatus::Cancelled => abandoned_state(&self.pressed, item.id(), CODEX_WITHDREW),
                    // B12: the approved run's own duration when the
                    // wire reported one — the card reads what the
                    // command took, never a frozen zero beside it.
                    _ => ApprovalState::AllowedOnce {
                        exit_code: exit_code.unwrap_or(i32::from(matches!(status, ToolStatus::Error))),
                        duration_ms: item.command_duration_ms().unwrap_or(0),
                    },
                };
                self.resolve_approval(item.id(), state);
            }
            "fileChange" => {
                let state = match item.status() {
                    "inProgress" => return,
                    "declined" => abandoned_state(&self.pressed, item.id(), CODEX_WITHDREW),
                    _ => ApprovalState::AllowedOnce { exit_code: 0, duration_ms: 0 },
                };
                self.file_changes.remove(item.id());
                self.resolve_approval(item.id(), state);
            }
            "mcpToolCall" if item.status() != "inProgress" => {
                let (server, tool) = (item.mcp_server().to_owned(), item.mcp_tool().to_owned());
                self.settle_mcp_elicitation(turn_id, &server, &tool, item);
            }
            _ => {}
        }
    }

    /// A subagent's frame, folded into the session turn it runs under
    /// (2.11b): its `turn/started` and `turn/completed` are not the
    /// session's lifecycle (the app took the subagent's start as the
    /// running turn and its end as the lead going idle, while the lead's
    /// turn ran on); its items and asks land in the lead's running turn.
    /// Returns the frame to fold — rewritten when a turn id moved — or
    /// `None` to drop it. Anything not a known subagent's passes as it is.
    fn alias_subagent(&mut self, frame: &Frame) -> Option<Frame> {
        let (Some(root), Some(live)) = (self.root_thread.clone(), self.live_turn.clone()) else { return Some(frame.clone()) };
        match frame {
            Frame::Notification(Notification::TurnStarted { thread_id, turn_id, .. }) if *thread_id != root && *turn_id != live => {
                if self.turn_alias.len() < 64 {
                    self.turn_alias.insert(turn_id.clone(), live);
                }
                None
            }
            Frame::Notification(Notification::TurnCompleted { turn_id, .. }) if self.turn_alias.contains_key(turn_id) => {
                self.turn_alias.remove(turn_id);
                None
            }
            // The task the lead handed its subagent echoes as the subagent's
            // user message: not the person's words, and a user turn there
            // would push the lead's later blocks out of sight above it.
            Frame::Notification(Notification::ItemStarted { turn_id, item, .. } | Notification::ItemCompleted { turn_id, item, .. })
                if item.kind() == "userMessage" && self.turn_alias.contains_key(turn_id) =>
            {
                None
            }
            Frame::Notification(notification) => {
                let alias = notification.turn_id().and_then(|turn| self.turn_alias.get(turn)).cloned();
                match alias {
                    Some(alias) => Some(Frame::Notification(notification.with_turn_id(&alias))),
                    None => Some(frame.clone()),
                }
            }
            Frame::Request { id, method, params } => {
                let alias = params.get("turnId").and_then(Value::as_str).and_then(|turn| self.turn_alias.get(turn)).cloned();
                match alias {
                    Some(alias) => {
                        let mut params = params.clone();
                        params["turnId"] = Value::String(alias);
                        Some(Frame::Request { id: id.clone(), method: method.clone(), params })
                    }
                    None => Some(frame.clone()),
                }
            }
            _ => Some(frame.clone()),
        }
    }

    /// Settle one carded approval to its decided state, from the item's
    /// end (the press only took its buttons, [`Self::decided`]). A repeat
    /// resolution for an already-settled item is a no-op.
    /// Settle a command or file-change card. An allow the person gave with
    /// "This session" (`acceptForSession`) settles as
    /// [`ApprovalState::AllowedForSession`] — "Allowed for this session",
    /// never "Allowed once" (docs/90 2.6, F-062): the face says the like of
    /// it will not ask again in this session.
    fn resolve_approval(&mut self, item_id: &str, state: ApprovalState) {
        let for_session = matches!(self.pressed.remove(item_id), Some(PersonDecision::AcceptForSession));
        let state = match state {
            ApprovalState::AllowedOnce { exit_code, duration_ms } if for_session => {
                ApprovalState::AllowedForSession { exit_code, duration_ms }
            }
            other => other,
        };
        self.unhold(item_id);
        self.builder.approval_resolved(item_id, state);
        self.ask_answered(item_id);
    }

    /// The owning turn of an approval request: the request's own turn, else
    /// the latest turn seen. `None` means the request names no turn and no
    /// turn ever opened — nothing to host the card.
    fn approval_turn(&self, params: &Value) -> Option<String> {
        let turn = params.get("turnId").and_then(Value::as_str).unwrap_or("");
        if !turn.is_empty() {
            return Some(turn.to_owned());
        }
        self.current_turn.clone()
    }

    /// `item/commandExecution/requestApproval`: the command with its cwd
    /// and the model's reason — the command card's face, never raw JSON.
    fn apply_command_approval(&mut self, params: &Value, request_id: &Value) {
        let field = |key: &str| params.get(key).and_then(Value::as_str).unwrap_or_default();
        let Some(turn_id) = self.approval_turn(params) else { return };
        let command = field("command");
        let target = if command.trim().is_empty() { "a command".to_owned() } else { display_command(command) };
        let reason = field("reason");
        let reason = if reason.trim().is_empty() { "The model did not say why." } else { reason };
        let card = approval::card(
            field("itemId"),
            "Bash",
            target,
            reason,
            field("cwd"),
            ApprovalBodyKind::Command,
            codex_choices(takes_accept_for_session(params)),
        );
        self.card_approval(params, request_id, &turn_id, card);
    }

    /// `item/fileChange/requestApproval`: the request itself names no path
    /// and no diff — both rode the item's `item/started`, remembered by
    /// item id — so the pending card faces with the path (one file) or
    /// "N files" (several) plus the model's reason when it gave one, and
    /// carries each file's diff. An ask for an item never seen keeps the honest
    /// text: the reason, or that the model said nothing.
    fn apply_file_change_approval(&mut self, params: &Value, request_id: &Value) {
        let decoded = FileChangeApprovalParams::decode(params);
        let Some(turn_id) = self.approval_turn(params) else { return };
        let field = |key: &str| params.get(key).and_then(Value::as_str).unwrap_or_default().to_owned();
        let (item_id, reason) = match &decoded {
            Some(decoded) => (decoded.item_id.clone(), decoded.reason.clone().unwrap_or_default()),
            None => (field("itemId"), field("reason")),
        };
        let grant = decoded.as_ref().and_then(|decoded| decoded.grant_root.clone()).unwrap_or_default();
        let grant = grant.trim();
        let remembered = self.file_changes.get(&item_id).filter(|changes| !changes.is_empty()).cloned();
        let mut shown = Vec::new();
        let (command, reason) = match remembered {
            Some(changes) => {
                let command =
                    if changes.len() == 1 { changes[0].path.clone() } else { format!("{} files", changes.len()) };
                let mut parts = Vec::new();
                if !reason.trim().is_empty() {
                    parts.push(reason);
                } else if !grant.is_empty() {
                    parts.push(format!("Write access under {grant}"));
                }
                shown = file_change_diffs(&changes);
                (command, parts.join("\n"))
            }
            None => {
                let command = if grant.is_empty() { "File change".to_owned() } else { grant.to_owned() };
                let reason = match (reason.trim().is_empty(), grant.is_empty()) {
                    (false, _) => reason,
                    (true, true) => "The model did not say why.".to_owned(),
                    (true, false) => format!("Write access under {grant}"),
                };
                (command, reason)
            }
        };
        let card =
            approval::card(&item_id, "Edit", command, reason, "", ApprovalBodyKind::FileWrite, codex_choices(true));
        self.card_approval(params, request_id, &turn_id, approval::with_changes(card, shown));
    }

    /// `item/permissions/requestApproval`: the lane takes no `decision`
    /// token — only a JSON grant — so the card offers exactly the two
    /// grants the adapter can answer: what was requested, scoped to this
    /// turn or this session. The choice id IS the answer shape, riding
    /// `DecideApproval` verbatim.
    fn apply_permissions_approval(&mut self, params: &Value, request_id: &Value) {
        let Some(decoded) = PermissionsApprovalParams::decode(params) else { return };
        let Some(turn_id) = self.approval_turn(params) else { return };
        let mut lines = Vec::new();
        if let Some(reason) = decoded.reason.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            lines.push(reason.to_owned());
        }
        lines.push(format!("Applies to {}", decoded.cwd));
        if let Some(object) = decoded.permissions.as_object() {
            let mut keys: Vec<&str> = object.keys().take(5).map(String::as_str).collect();
            if object.len() > keys.len() {
                keys.push("…");
            }
            if !keys.is_empty() {
                lines.push(format!("Requests {}", keys.join(", ")));
            }
        }
        let choices = permission_choices(&decoded.permissions);
        let card = approval::card(
            &decoded.item_id,
            "Permissions",
            "Permissions grant",
            lines.join("\n"),
            decoded.cwd.clone(),
            ApprovalBodyKind::Other,
            choices,
        );
        self.card_approval(params, request_id, &turn_id, card);
    }

    /// An `mcp_tool_call` elicitation: the gate Codex puts in front of the
    /// model's MCP tool calls. It cards the same inline approval every
    /// other gate gets — provider-aware title through the card's tool,
    /// the gated command, Allow/Deny number-key choices — and the
    /// completing `mcpToolCall` item settles it: allowed when the call
    /// ran, denied when the call reports it rejected. The approval id is
    /// the pump's prefixed elicitation id, so the press routes back
    /// through the adapter to this exact server request.
    fn apply_mcp_elicitation(&mut self, params: &Value, id: &Value) {
        let Some(turn_id) = self.approval_turn(params) else { return };
        let approval_id = format!("{MCP_ELICITATION_ID_PREFIX}{id}");
        let server = params.get("serverName").and_then(Value::as_str).unwrap_or_default();
        let message = params.get("message").and_then(Value::as_str).unwrap_or_default();
        let meta = params.get("_meta");
        let tool_params = meta.and_then(|meta| meta.get("tool_params")).filter(|params| params.is_object());
        let (gated_server, gated_tool) =
            parse_tool_gate(server, message).unwrap_or((server.to_owned(), String::new()));
        // The terminal face needs the bare tool name: it is what the
        // approval title reads for its verb. Anything else rides
        // server-qualified, so the card never invents a tool it was not
        // told.
        let terminal = gated_server == crate::terminal::SERVER_NAME && is_terminal_tool(&gated_tool);
        let tool = if terminal { gated_tool.clone() } else { mcp_card_kind(server, &gated_tool) };
        let command = tool_params
            .and_then(|params| params.get("command"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|command| !command.is_empty())
            .map(str::to_owned)
            .filter(|_| terminal)
            .unwrap_or_else(|| approval::call_subject(&gated_server, &gated_tool, tool_params.unwrap_or(&Value::Null)));
        let mut reason = message.to_owned();
        if reason.trim().is_empty() {
            reason = format!("Allow the {server} MCP tool call?");
        }
        let description = meta
            .and_then(|meta| meta.get("tool_description"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|description| !description.is_empty() && *description != message);
        if let Some(description) = description {
            reason.push('\n');
            reason.push_str(description);
        }
        let cwd = self.workspace.clone().unwrap_or_default();
        let card =
            approval::card(&approval_id, &tool, command, reason, cwd, ApprovalBodyKind::Other, codex_choices(false));
        self.card_approval(params, id, &turn_id, card);
        // The join its item settles through: first pending elicitation
        // for the triple wins, and a repeat request for an already-carded
        // id keeps the first — a re-request never moves the card.
        self.elicitation_sites.entry((turn_id, gated_server, gated_tool)).or_insert(approval_id);
    }

    /// Settle one pending MCP tool-call elicitation from the person's
    /// pressed choice first: accept reads allowed once, decline and
    /// cancel read denied (`ApprovalState` carries no stopped state, so
    /// "Deny and stop" settles `Denied` like a deny). Only when no press
    /// was recorded does the call's error text decide — denied when it
    /// reports a refusal, allowed when the call ran (even when it then
    /// failed). The join is the `(turn, server, tool)` triple the
    /// elicitation indexed; a call whose triple names nothing pending
    /// settles the turn's oldest instead, so a gate the message parse
    /// could not name still clears.
    fn settle_mcp_elicitation(&mut self, turn_id: &str, server: &str, tool: &str, item: &Item) {
        let key = (turn_id.to_owned(), server.to_owned(), tool.to_owned());
        let key = if self.elicitation_sites.contains_key(&key) {
            key
        } else {
            match self.elicitation_sites.keys().find(|key| key.0 == turn_id).cloned() {
                Some(key) => key,
                None => return,
            }
        };
        let Some(approval_id) = self.elicitation_sites.remove(&key) else { return };
        let allowed_once = || ApprovalState::AllowedOnce {
            exit_code: mcp_exit_code(item).unwrap_or(0),
            duration_ms: item.mcp_duration_ms().unwrap_or(0),
        };
        let state = match self.decisions.remove(&approval_id) {
            Some(PersonDecision::Accept) | Some(PersonDecision::AcceptForSession) => allowed_once(),
            Some(PersonDecision::Decline) | Some(PersonDecision::Cancel) => ApprovalState::Denied,
            Some(PersonDecision::Unknown) | None if item.mcp_error().is_some_and(is_mcp_rejection) => {
                ApprovalState::Denied
            }
            Some(PersonDecision::Unknown) | None => allowed_once(),
        };
        self.resolve_approval(&approval_id, state);
    }

    /// A future `*requestApproval` kind: surfaced as a pending marker, never
    /// a forged approval — no choice shape exists for it, and inventing one
    /// would answer blind. The pump's tap still records it answerable-side.
    fn apply_unknown_approval(&mut self, method: &str, params: &Value) {
        let Some(turn_id) = self.approval_turn(params) else { return };
        self.builder.open_turn(&turn_id, None);
        let text =
            format!("Codex asked for an approval Baaz does not know how to answer ({method}), so it was declined.");
        self.builder.add(&turn_id, None, Block::Generic { kind: "codex-approval".into(), status: "error".into(), text });
    }

    fn apply_notification(&mut self, notification: &Notification) {
        match notification {
            Notification::ThreadStarted { .. } => {
                // A native subagent's thread starts on the same connection:
                // it never becomes the session's thread (2.11b).
                let thread = notification.thread_id().map(str::to_owned);
                if self.root_thread.is_some() && self.root_thread != thread {
                    return;
                }
                self.root_thread = thread.clone();
                self.thread_id = thread;
                self.session_id = notification.session_id().map(str::to_owned);
            }
            Notification::TurnStarted { .. } => {
                self.current_turn = notification.turn_id().map(str::to_owned);
                self.live_turn = self.current_turn.clone();
                // Open the assistant turn the moment Codex starts (X1),
                // not at its first completed item: the view goes running
                // on this start, so a long-silent turn reads as working,
                // never hung. Idempotent — the first item's open is then a
                // no-op — so the final transcript keeps one assistant turn
                // per user turn.
                if let Some(turn_id) = notification.turn_id() {
                    self.builder.open_turn(turn_id, None);
                }
            }
            Notification::TokenUsage { .. } => {
                if let (Some(turn), Some(usage)) = (notification.turn_id(), notification.usage()) {
                    let same_turn = self.context_now.as_ref().is_some_and(|(at, _)| at == turn);
                    if !same_turn {
                        self.context_before = self.context_now.as_ref().map(|(_, tokens)| *tokens);
                    }
                    self.context_now = Some((turn.to_owned(), usage.last.total_tokens));
                }
                if let (Some(thread), Some(turn), Some(usage)) =
                    (notification.thread_id(), notification.turn_id(), notification.usage())
                {
                    // The first update of a turn fixes where it started;
                    // each later one moves its end. Summing `last` would
                    // also work but double-counts a repeated update.
                    let entry = self
                        .usage
                        .entry((thread.to_owned(), turn.to_owned()))
                        .or_insert_with(|| (usage.total_before(), usage.total.clone()));
                    entry.1 = usage.total.clone();
                }
            }
            Notification::RateLimitsUpdated { .. } => {
                if let Some(params) = notification.rate_limit_params() {
                    self.account.observe(params);
                }
            }
            Notification::ItemStarted { .. } => self.remember_item(notification),
            Notification::ItemCompleted { .. } => self.apply_item(notification),
            Notification::PlanUpdated { .. } => self.apply_plan(notification),
            Notification::AgentMessageDelta { turn_id, item_id, delta, .. } => {
                self.grow_message(turn_id, item_id, delta);
            }
            Notification::TurnCompleted { .. } => self.finish_turn(notification, true),
            // Status, MCP, error, warning, resolved, and unknown kinds move
            // no transcript.
            _ => {}
        }
    }

    /// Refine the turn's plan card from one `turn/plan/updated`: the first
    /// update opens the card, every later update rewrites it wholesale —
    /// replace, never append — so four updates still render one card. An
    /// empty plan opens nothing (but still clears a card already open).
    fn apply_plan(&mut self, notification: &Notification) {
        let (Some(turn_id), Some(plan)) = (notification.turn_id(), notification.plan()) else { return };
        let items = plan
            .iter()
            .map(|step| TodoItem {
                label: step.step.clone(),
                state: transcript_core::todo::todo_state(&step.status),
                elapsed_ms: None,
            })
            .collect();
        let (key, card) = (plan_key(turn_id), Block::Todo { items });
        if !self.builder.update(&key, card.clone()) && !plan.is_empty() {
            self.builder.open_turn(turn_id, None);
            self.builder.add(turn_id, Some(&key), card);
        }
    }

    /// One streamed chunk of a message: its block appears with the first and
    /// grows with the rest. The first chunk of a new message takes out one
    /// the same turn left unfinished: a steer made Codex start over.
    fn grow_message(&mut self, turn_id: &str, item_id: &str, delta: &str) {
        if delta.is_empty() {
            return;
        }
        let key = message_key(turn_id, item_id);
        if self.open_messages.iter().any(|(turn, item)| turn == turn_id && item == item_id) {
            self.builder.append(&key, transcript_core::builder::Stream::Text, delta);
            return;
        }
        // A chunk after its message closed says nothing new.
        if self.builder.block(&key).is_some() {
            return;
        }
        self.drop_open_messages(turn_id);
        self.open_messages.push((turn_id.to_owned(), item_id.to_owned()));
        self.builder.open_turn(turn_id, None);
        self.builder.add(turn_id, Some(&key), Block::Text { text: delta.to_owned(), streaming: true });
    }

    /// `turn_id`'s messages still being written, taken off the open list.
    fn take_open_messages(&mut self, turn_id: &str) -> Vec<String> {
        let (mine, kept): (Vec<_>, Vec<_>) =
            std::mem::take(&mut self.open_messages).into_iter().partition(|(turn, _)| turn == turn_id);
        self.open_messages = kept;
        mine.into_iter().map(|(turn, item)| message_key(&turn, &item)).collect()
    }

    /// Take out the messages `turn_id` started and abandoned.
    fn drop_open_messages(&mut self, turn_id: &str) {
        for key in self.take_open_messages(turn_id) {
            self.builder.remove(&key);
        }
    }

    /// Card the questions one message asks, one card each.
    fn raise_ask(&mut self, turn_id: &str, item_id: &str, text: &str, questions: &[AsyncQuestion]) {
        if self.asks.iter().any(|ask| ask.item_id == item_id) {
            return;
        }
        let ask = AsyncAsk { turn_id: turn_id.to_owned(), item_id: item_id.to_owned(), text: text.to_owned(), questions: questions.to_vec() };
        self.builder.open_turn(turn_id, None);
        for index in 0..ask.questions.len() {
            self.builder.question_raised(turn_id, &ask.card_id(index), ask.card(index, None));
        }
        self.raised_ask = Some((ask.card_id(0), ask.questions[0].title.clone()));
        self.asks.push(ask);
    }

    /// The first card and question of a message just carded, once.
    pub fn take_raised_ask(&mut self) -> Option<(String, String)> {
        self.raised_ask.take()
    }

    /// The question cards still waiting, as `(card id, question)`.
    pub fn pending_asks(&self) -> Vec<(String, String)> {
        self.asks
            .iter()
            .flat_map(|ask| ask.questions.iter().enumerate().map(|(index, question)| (ask.card_id(index), question.title.clone())))
            .collect()
    }

    /// The message that answers every waiting question, and the turn it
    /// steers into: `None` for one that ended on its questions, whose answer
    /// starts the next turn. Nothing when `card` is none of them. `answers`
    /// are keyed by card id; a question without one is a skip.
    pub fn answer_message(&self, card: &str, answers: &[(String, String)]) -> Option<(Option<String>, String)> {
        let turn = self.asks.iter().find(|ask| ask.has_card(card))?.turn_id.clone();
        let turn = (self.live_turn.as_deref() == Some(turn.as_str())).then_some(turn);
        let asked: Vec<(&str, Option<&str>)> = self
            .asks
            .iter()
            .flat_map(|ask| ask.questions.iter().enumerate().map(|(index, question)| (question.title.as_str(), given(answers, &ask.card_id(index)))))
            .collect();
        if asked.iter().all(|(_, words)| words.is_none()) {
            return Some((turn, "I'd rather not answer that. Use your best judgement and carry on.".to_owned()));
        }
        let words = asked.iter().map(|(title, words)| format!("{title}\n{}", words.unwrap_or("(skipped: use your judgement)"))).collect::<Vec<_>>();
        Some((turn, words.join("\n\n")))
    }

    /// The answer `words` is on its way: the cards settle as what was given,
    /// and its echo draws nothing (an answer that starts a turn has no turn
    /// to be read in but its cards').
    pub fn answered_asks(&mut self, answers: &[(String, String)], words: &str) -> Vec<Delta> {
        for ask in std::mem::take(&mut self.asks) {
            for (index, question) in ask.questions.iter().enumerate() {
                let id = ask.card_id(index);
                let answer = match given(answers, &id) {
                    Some(words) => match question.options.iter().position(|option| option == words) {
                        Some(picked) => Answer { selected: vec![picked], other: None },
                        None => Answer { selected: Vec::new(), other: Some(words.to_owned()) },
                    },
                    None => Answer::default(),
                };
                self.builder.question_answered(&id, ask.card(index, Some(answer)));
            }
        }
        self.answer_echoes.push(words.to_owned());
        self.builder.take()
    }

    /// Nobody answers the waiting questions on their cards any more: each
    /// message stands as the text it came with. A card settles first, so
    /// whoever counts waiting cards hears it.
    fn dissolve_asks(&mut self) {
        for ask in std::mem::take(&mut self.asks) {
            for index in (0..ask.questions.len()).rev() {
                let id = ask.card_id(index);
                self.builder.question_answered(&id, ask.card(index, Some(Answer::default())));
                match index {
                    0 => self.builder.update(&transcript_core::builder::question_key(&id), Block::Text { text: ask.text.clone(), streaming: false }),
                    _ => self.builder.remove(&transcript_core::builder::question_key(&id)),
                };
            }
        }
    }

    /// End the block under `key` as written.
    fn settle_message(&mut self, key: &str) {
        self.builder.modify(key, |block| {
            if let Block::Text { streaming, .. } = block {
                *streaming = false;
            }
        });
    }

    /// Whether `item_id`'s command card is open and running.
    fn command_running(&self, item_id: &str) -> bool {
        matches!(self.builder.block(&tool_key(item_id)), Some(Block::ToolCall { status: ToolStatus::Running, .. }))
    }

    /// Carry one started item's `fileChange` changes by item id, so the
    /// `item/fileChange/requestApproval` that follows can face its card
    /// with the paths and the diff. Carried, never rendered: no deltas.
    /// A started `commandExecution` is more than memory: it opens the
    /// command's running shell card (live pill, elapsed) right away, and
    /// the completion updates that same card in place — one card per
    /// command, running in between. A start for a command already running
    /// (a re-delivered start) cards nothing twice.
    /// An item started. docs/90 7.7 (F-016, F-018): every item that is
    /// work — a command, a web search, a file change, an MCP call, a kind
    /// this build does not know — draws its running card now, not when it
    /// completes (12 s of bare "Working…" before the first card); its
    /// completion replaces that card in place. Words (messages, reasoning)
    /// and subagent plumbing draw on completion as before.
    fn remember_item(&mut self, notification: &Notification) {
        let (Some(turn_id), Some(item)) = (notification.turn_id(), notification.item()) else { return };
        if item.kind() == "commandExecution" {
            if !self.command_running(item.id()) {
                self.builder.open_turn(turn_id, None);
                self.builder.tool_started(turn_id, command_execution_block(item).0);
            }
            return;
        }
        self.remember_gate(item);
        match item.kind() {
            // B12: the arrival clock for reasoning the wire never times.
            // Bounded like every other per-item map here.
            "reasoning" if self.reasoning_started.len() < 64 => {
                self.reasoning_started.insert(item.id().to_owned(), Instant::now());
            }
            "agentMessage" | "userMessage" | "reasoning" | "contextCompaction" | "subAgentActivity" | "collabAgentToolCall" | "sleep" => {}
            _ => {
                if self.builder.block(&tool_key(item.id())).is_none() {
                    if let Some(card) = item_card(item, true) {
                        self.builder.open_turn(turn_id, None);
                        self.builder.add(turn_id, Some(&tool_key(item.id())), card);
                    }
                }
            }
        }
    }

    fn apply_item(&mut self, notification: &Notification) {
        let (Some(turn_id), Some(item)) = (notification.turn_id(), notification.item()) else { return };
        match item.kind() {
            // Codex waiting on the clock, most often for an answer: the
            // turn's "Working…" says as much.
            "sleep" => {}
            // `thread/compact/start`'s one item (probed live 25 Nov 2026,
            // docs/85-evidence/10.4): one row on its turn, "Context
            // compacted · 13k → 4.9k" — before from the previous turn's
            // last request, after from this turn's.
            "contextCompaction" => {
                let after = self.context_now.as_ref().filter(|(at, _)| at == turn_id).map(|(_, tokens)| *tokens);
                let text = match (self.context_before, after) {
                    (Some(before), after) => provider::facts::compaction_text(before, after),
                    (None, _) => "Context compacted".to_owned(),
                };
                self.builder.open_turn(turn_id, None);
                self.builder.add(turn_id, None, Block::Marker { kind: MarkerKind::ContextCompacted, text });
            }
            "agentMessage" => {
                let key = message_key(turn_id, item.id());
                self.open_messages.retain(|(turn, open)| !(turn == turn_id && open == item.id()));
                if item.text().is_empty() {
                    self.settle_message(&key);
                    return;
                }
                // Whatever the turn left unfinished before this answer.
                self.drop_open_messages(turn_id);
                // Questions the live turn asks are cards; stored ones, and
                // ones nobody answers on their cards, are the message's text.
                if !item.questions().is_empty() && self.live_turn.as_deref() == Some(turn_id) {
                    self.raise_ask(turn_id, item.id(), item.text(), item.questions());
                    return;
                }
                if self.answered_turns.len() >= 256 {
                    self.answered_turns.clear();
                }
                self.answered_turns.insert(turn_id.to_owned());
                self.builder.open_turn(turn_id, None);
                self.builder.upsert(turn_id, &key, Block::Text { text: item.text().to_owned(), streaming: false });
            }
            "userMessage" => {
                // The echo carries the whole submitted input; a submit
                // that recorded `display_text` shows the short text
                // instead, while the model still received the full text.
                if self.builder.has_turn(item.id()) {
                    return;
                }
                let full = item.text();
                if let Some(at) = self.answer_echoes.iter().position(|sent| sent == full) {
                    self.answer_echoes.remove(at);
                    return;
                }
                // The person wrote instead of answering on the cards: their
                // message is the answer.
                if self.live_turn.as_deref() == Some(turn_id) {
                    self.dissolve_asks();
                }
                // docs/90 F-095: the submit's bubble text names the turn's
                // first echo only — a steer echoed later in the same turn
                // shows its own words (or its own recorded display text).
                let by_turn = self.display_by_turn.remove(turn_id);
                let text = by_turn
                    .as_ref()
                    .or_else(|| self.display_by_text.get(full))
                    .map_or(full, String::as_str)
                    .to_owned();
                let attachments = item
                    .attachments()
                    .iter()
                    .map(|attachment| Attachment {
                        name: attachment.name.clone(),
                        kind: AttachmentKind::Image,
                        size_bytes: None,
                        meta: None,
                        state: UploadState::Ready,
                        // The image the person sent, for the turn's 64 px
                        // tile (D4).
                        path: attachment.path.clone(),
                        quote_of: None,
                    })
                    .collect();
                if self.live_turn.as_deref() == Some(turn_id) && self.live_ask.is_none() {
                    self.live_ask = Some((turn_id.to_owned(), item.id().to_owned(), text.clone()));
                }
                self.builder.push(Delta::TurnStarted {
                    turn: Turn::User {
                        id: item.id().to_owned(),
                        text,
                        attachments,
                        mentions: Vec::new(),
                        timestamp: None,
                    },
                });
            }
            "reasoning" => {
                if item.text().is_empty() {
                    return;
                }
                // B12: the wire's own elapsed when it timed both ends;
                // else the arrival clock from `item/started`; else
                // unknown — never a frozen zero claimed as measured.
                let started = self.reasoning_started.remove(item.id());
                let elapsed_ms = item
                    .reasoning_elapsed_ms()
                    .unwrap_or_else(|| started.map(wall_ms_since).unwrap_or(0));
                self.builder.open_turn(turn_id, None);
                self.builder.add(
                    turn_id,
                    None,
                    Block::Thinking {
                        text: item.text().to_owned(),
                        elapsed_ms,
                        summary: None,
                        state: ThinkingState::Done,
                    },
                );
            }
            "commandExecution" => {
                self.builder.open_turn(turn_id, None);
                let (event, _, _) = command_execution_block(item);
                // A completion for a card `item/started` already opened
                // updates it in place — one card per command, running in
                // between — while a completion with no start behind it
                // (history, a missed start) appends and files the card for
                // any later frame of the same item.
                self.builder.tool_finished(turn_id, event);
                // A terminal completion settles the approval that gated this
                // item (a failed run with no exit code still reads failed:
                // the approval never reports a clean zero it never saw).
                self.settle_item_gate(turn_id, item);
            }
            "fileChange" => {
                self.builder.open_turn(turn_id, None);
                // Same fail-closed status rule as shell: only a clean
                // `completed` reads as success.
                let status = match item.status() {
                    "inProgress" => ToolStatus::Running,
                    "completed" => ToolStatus::Success,
                    "declined" => ToolStatus::Cancelled,
                    _unknown => ToolStatus::Error,
                };
                let changes = item.changes();
                let is_write = !changes.is_empty() && changes.iter().all(|change| change.kind == "add");
                let kind = if is_write { ToolKind::Write } else { ToolKind::Edit };
                let path = changes.first().map(|change| change.path.clone()).unwrap_or_default();
                // Pending while open, done once finished, denied when the
                // approval refused it — the verb table's rule, the same as
                // shell cards.
                let card = ToolEvent::new(item.id(), kind, path.clone(), status)
                    .body(ToolBody::Edit { diff: file_change_diff(&path, changes) })
                    .diff_stat(Some(file_change_stat(changes)));
                // docs/90 7.7: the card its start drew, replaced in place.
                self.builder.upsert(turn_id, &tool_key(item.id()), card.block());
                // A terminal completion settles the approval that gated this
                // change, the way executions settle theirs, and drops the
                // remembered `item/started` changes — the ask is answered.
                self.settle_item_gate(turn_id, item);
            }
            // docs/90 7.2 (F-111): a delegation that names its thread opens
            // that subagent's card; the thread's own items fill it
            // ([`Self::nest_subagent`]). A marker for a thread already
            // carded adds nothing.
            "subAgentActivity" if item.activity_kind() == "started" && !item.agent_threads().is_empty() => {
                for thread in item.agent_threads() {
                    let target = if item.agent_path().is_empty() { String::new() } else { item.agent_path().to_owned() };
                    self.open_subagent(thread, turn_id, item.id(), &target);
                }
            }
            "subAgentActivity" if item.agent_threads().iter().any(|thread| self.subagents.contains_key(*thread)) => {}
            "subAgentActivity" => {
                self.builder.open_turn(turn_id, None);
                // A marker that names no thread: one marker, one card —
                // markers carry distinct item ids even for one delegation,
                // so joining them by id would forge what the wire keeps
                // apart; such a card carries the delegation, never a
                // forged transcript.
                let status =
                    if item.activity_kind() == "started" { ToolStatus::Running } else { ToolStatus::Success };
                let card = ToolEvent::new(item.id(), ToolKind::SubAgent, item.agent_path(), status)
                    .body(ToolBody::SubAgent { turns: Vec::new() });
                self.builder.add(turn_id, None, card.block());
            }
            // docs/90 7.2: a spawn opens one card per new subagent thread,
            // named by its task; the rest of the plumbing (wait, messages,
            // close) is one quiet line in words, never the raw item type.
            "collabAgentToolCall" if is_spawn(item.tool()) && !item.agent_threads().is_empty() => {
                let (prompt, model) = item.collab_prompt();
                let mut target = task_line(prompt);
                if !model.is_empty() {
                    target = if target.is_empty() { model.to_owned() } else { format!("{target} · {model}") };
                }
                let threads: Vec<String> = item.agent_threads().into_iter().map(str::to_owned).collect();
                for (n, thread) in threads.iter().enumerate() {
                    let id = if n == 0 { item.id().to_owned() } else { format!("{}-{n}", item.id()) };
                    self.open_subagent(thread, turn_id, &id, &target);
                }
            }
            "collabAgentToolCall" => {
                self.builder.open_turn(turn_id, None);
                let (prompt, _) = item.collab_prompt();
                let card = Block::Generic { kind: collab_label(item.tool()), status: item.status().to_owned(), text: prompt.to_owned() };
                self.builder.add(turn_id, None, card);
            }
            "mcpToolCall" => self.apply_mcp_tool_call(turn_id, item),
            // docs/90 7.7 (F-016): a web search, and any kind this build
            // does not know (its own type name and best words, never a bare
            // "other"), replace the card their start drew.
            _ => {
                let Some(card) = item_card(item, false) else { return };
                self.builder.open_turn(turn_id, None);
                self.builder.upsert(turn_id, &tool_key(item.id()), card);
            }
        }
    }

    /// One completed `mcpToolCall`: a terminal shell card for a baaz
    /// terminal tool — the command from the call's arguments, the run's
    /// output as the body — and an MCP card for anything
    /// else. A rejected call reads denied, a failed one failed: never a
    /// success tick for a call that never ran. A settled (non-running)
    /// call settles the elicitation that gated it, allowed when the
    /// call ran and denied when it reports it rejected.
    fn apply_mcp_tool_call(&mut self, turn_id: &str, item: &Item) {
        self.builder.open_turn(turn_id, None);
        let (server, tool) = (item.mcp_server(), item.mcp_tool());
        let (status, card) = if server == crate::terminal::SERVER_NAME && is_terminal_tool(tool) {
            terminal_mcp_card(item)
        } else if let Some(card) = screenshot_card(item, false) {
            card
        } else {
            mcp_card(item)
        };
        // docs/90 7.7: the card its start drew, replaced in place.
        self.builder.upsert(turn_id, &tool_key(item.id()), card);
        if !matches!(status, ToolStatus::Running) {
            self.settle_mcp_elicitation(turn_id, server, tool, item);
        }
    }

    /// Settle every command card of `turn_id` that never completed: an
    /// interrupted, cancelled, or crashed turn sends no `item/completed`
    /// for its open executions, and without this the cards spin forever.
    /// Interrupted/cancelled reads cancelled; anything else fails closed
    /// to error — success is only ever read off the item's own
    /// completion, never assumed from the turn ending.
    fn settle_running_commands(&mut self, turn_id: &str, turn_status: &str) {
        let normalized = turn_status.to_ascii_lowercase();
        let end = if normalized.contains("interrupt") || normalized.contains("cancel") {
            ToolStatus::Cancelled
        } else {
            ToolStatus::Error
        };
        for item_id in self.builder.running_tools(turn_id) {
            // The gate settles with the run: a stopped turn leaves an
            // approved run stopped (failed-marked), a declined one denied and
            // an unanswered one cancelled ("Not run — turn stopped");
            // failed-marked (never a clean zero) otherwise.
            let approved = matches!(
                self.pressed.get(&item_id),
                Some(PersonDecision::Accept | PersonDecision::AcceptForSession)
            );
            // A run the person allowed never reads "Denied" (docs/90 2.11:
            // two commands pressed Once read Denied after Stop): stopped
            // under it, it is failed-marked like its approval.
            let card_end = if end == ToolStatus::Cancelled && approved { ToolStatus::Error } else { end };
            self.builder.modify(&tool_key(&item_id), |card| {
                if let Block::ToolCall { status, verb, body, kind, .. } = card {
                    *status = card_end;
                    *verb = Verbs::retense(kind, verb, card_end);
                    if let ToolBody::Shell { live, .. } = body {
                        *live = false;
                    }
                }
            });
            let state = if end == ToolStatus::Cancelled && !approved {
                abandoned_state(&self.pressed, &item_id, TURN_STOPPED)
            } else {
                ApprovalState::AllowedOnce { exit_code: 1, duration_ms: 0 }
            };
            self.resolve_approval(&item_id, state);
        }
    }

    /// `from_wire`: the turn's own `turn/completed` (live or a resumed
    /// history's), whose `interrupted` status is the person's Stop — never
    /// a lost child's settle.
    fn finish_turn(&mut self, notification: &Notification, from_wire: bool) {
        let Some(turn_id) = notification.turn_id() else { return };
        let was_live = self.live_turn.as_deref() == Some(turn_id);
        // A turn that ends on its questions leaves them to answer (AT-J1:
        // "grill me"): the answer is the next message. Stopped or failed, it
        // asks nothing more.
        let ended = from_wire && notification.completed_status() == Some("completed");
        if !ended && self.asks.iter().any(|ask| ask.turn_id == turn_id) {
            self.dissolve_asks();
        }
        if was_live {
            self.live_turn = None;
        }
        let ask = self.live_ask.take_if(|(turn, _, _)| turn == turn_id);
        // Asks held behind an unanswered one come up as they stand: the
        // turn's end settles them below like any open card.
        self.flush_held();
        // Close the turn's still-open executions first: their cards must
        // stop spinning even on a turn that carried no other content.
        self.settle_running_commands(turn_id, notification.completed_status().unwrap_or("completed"));
        // docs/90 7.2: and its subagents, when the turn was stopped.
        self.settle_subagents(turn_id, notification.completed_status().unwrap_or("completed"));
        // An allowed card whose item never started or ended reads Approving
        // (docs/90 2.11); the turn's end is the last word it will get, so it
        // settles like an approved run the turn stopped under: failed-marked,
        // never a clean zero it never saw.
        let allowed: Vec<String> = self
            .builder
            .open_approvals()
            .iter()
            .filter(|id| {
                let press = self.pressed.get(*id).or_else(|| self.decisions.get(*id));
                matches!(press, Some(PersonDecision::Accept | PersonDecision::AcceptForSession))
            })
            .cloned()
            .collect();
        for id in allowed {
            self.decisions.remove(&id);
            self.resolve_approval(&id, ApprovalState::AllowedOnce { exit_code: 1, duration_ms: 0 });
        }
        // Messages no `item/completed` closed. The interrupted path never
        // sends one for the message being written: it stays, as written.
        // docs/90 F-096: a turn that completed normally and closed its
        // answer leaves only a stream a steer made Codex abandon (recorded:
        // `steer.jsonl`), which Codex itself never kept.
        let answered = self.answered_turns.remove(turn_id);
        if answered && notification.completed_status() == Some("completed") {
            self.drop_open_messages(turn_id);
        }
        let stopped = from_wire && matches!(notification.completed_status(), Some("interrupted" | "cancelled"));
        let mut cut_off = Vec::new();
        for key in self.take_open_messages(turn_id) {
            self.settle_message(&key);
            if let Some(Block::Text { text, .. }) = self.builder.block(&key) {
                cut_off.push(text.clone());
            }
        }
        if let (true, true, Some(thread)) = (stopped && was_live, !cut_off.is_empty(), notification.thread_id()) {
            self.cut_off = Some((thread.to_owned(), cut_off.join("\n\n")));
        }
        // A failed turn cards its failure — a rate limit included — so the
        // transcript shows it and offers Retry (docs/82 5.5), even on a turn
        // that said nothing before it failed.
        if let Notification::TurnCompleted { status, failure, .. } = notification {
            if status == "failed" {
                let (kind, message) = failure_card_words(failure.as_ref());
                self.builder.open_turn(turn_id, None);
                self.builder.add(turn_id, None, transcript_core::failure::card(kind, &message));
            }
        }
        // docs/90 7.1 (F-017): the person's Stop. A turn that already said
        // something keeps it and ends on one "Stopped" row; a live turn
        // stopped before anything came back is retracted — its ask leaves
        // and the words go back to the composer.
        if stopped {
            let spoke = matches!(self.builder.session().turn(turn_id), Some(Turn::Assistant { blocks, .. }) if !blocks.is_empty());
            if spoke {
                let marker = Block::Marker { kind: MarkerKind::TurnCancelled, text: provider::facts::STOPPED_TEXT.to_owned() };
                self.builder.add(turn_id, None, marker);
            } else if let (true, Some((_, item_id, text))) = (was_live, ask) {
                self.builder.remove_turn(&item_id);
                self.builder.remove_turn(turn_id);
                self.restored_prompt = Some(text);
                return;
            }
        }
        if !self.builder.has_turn(turn_id) {
            // No content lane ever opened this turn and no deltas survived
            // it: finishing it would mint an empty turn the transcript never
            // had.
            return;
        }
        let thread_id = notification.thread_id().unwrap_or_default();
        let last = self.usage_for(thread_id, turn_id).unwrap_or_default();
        let meta = TurnMeta {
            model: self.model.clone().unwrap_or_default(),
            duration_ms: notification.duration_ms().unwrap_or(0),
            tokens_in: last.input_tokens,
            tokens_out: last.output_tokens,
            reasoning_tokens: last.reasoning_output_tokens,
            // No cost field exists anywhere in this protocol: 0.0 is the
            // neutral unknown default, never a measurement.
            cost_usd: 0.0,
            cache_read_tokens: None,
            cache_write_tokens: None,
            cached_tokens: last.cached_input_tokens,
        };
        self.builder.finish_turn(turn_id, meta);
    }
}

/// Fold one raw live line: skip blanks and torn JSON, decode, fold, emit.
///
/// Notifications render the transcript and server approval requests card
/// their pending approvals; responses are the pump's routing business and
/// contribute nothing. The per-line unit of the live pump, factored out so
/// the fixture tests exercise the same decode-and-fold.
pub fn step_line(fold: &mut CodexFold, line: &str, emit: &mut impl FnMut(ProviderEvent)) {
    if line.trim().is_empty() {
        return;
    }
    let Ok(frame) = crate::frame::decode_line(line) else { return };
    if !matches!(frame, Frame::Notification(_) | Frame::Request { .. }) {
        return;
    }
    let session_id = fold.session_id().map(str::to_owned).or_else(|| match &frame {
        Frame::Notification(notification) => notification.thread_id().map(str::to_owned),
        Frame::Request { params, .. } => {
            params.get("threadId").and_then(Value::as_str).map(str::to_owned)
        }
        _ => None,
    });
    // `thread/settings/updated` restates what the thread now runs under
    // (captured in `fixtures/codex/thinking.jsonl` after a per-turn
    // override): its policy and sandbox are the chip's truth, announced
    // only when they moved.
    let (reported, settings_thread) = match &frame {
        Frame::Notification(Notification::Unknown { method, params })
            if method == "thread/settings/updated" =>
        {
            let mode = params.get("threadSettings").and_then(|settings| {
                permission_mode_from_codex(settings.get("approvalPolicy")?, settings.get("sandboxPolicy"))
            });
            (mode, params.get("threadId").and_then(Value::as_str).map(str::to_owned))
        }
        _ => (None, None),
    };
    // docs/87 18.10: Codex's own goal state (`thread/goal/updated`,
    // captured live in docs/85 15.1: active, blocked, complete). "Still
    // working" (`active`) says nothing new, and it arrives with every
    // token-count tick, so only another status goes up.
    let goal_status = match &frame {
        Frame::Notification(Notification::Unknown { method, params }) if method == "thread/goal/updated" => params
            .pointer("/goal/status")
            .and_then(Value::as_str)
            .filter(|status| *status != "active")
            .map(|status| (status.to_owned(), params.get("threadId").and_then(Value::as_str).map(str::to_owned))),
        _ => None,
    };
    if let Some((status, Some(session_id))) = goal_status.map(|(status, thread)| (status, session_id.clone().or(thread))) {
        emit(ProviderEvent::GoalStatus { session_id, status });
    }
    // docs/90 3.6: every tick's `tokensUsed`, so the goal pill moves while
    // one long turn works (F-062: "0 tokens" for 19 minutes).
    let goal_tokens = match &frame {
        Frame::Notification(Notification::Unknown { method, params }) if method == "thread/goal/updated" => params
            .pointer("/goal/tokensUsed")
            .and_then(Value::as_u64)
            .map(|tokens| (tokens, params.get("threadId").and_then(Value::as_str).map(str::to_owned))),
        _ => None,
    };
    if let Some((tokens_used, Some(session_id))) = goal_tokens.map(|(tokens, thread)| (tokens, session_id.clone().or(thread))) {
        emit(ProviderEvent::GoalProgress { session_id, tokens_used });
    }
    let deltas = fold.apply(&frame);
    if !deltas.is_empty() {
        emit(ProviderEvent::Deltas { session_id: session_id.clone(), deltas });
    }
    if let (Some((question_id, headline)), Some(session_id)) = (fold.take_raised_ask(), session_id.clone()) {
        emit(ProviderEvent::QuestionRaised { session_id, question_id, headline });
    }
    // docs/90 7.1: a Stop before the first reply retracted its ask.
    if let (Some(text), Some(session_id)) = (fold.take_restored_prompt(), session_id.clone()) {
        emit(ProviderEvent::PromptRestored { session_id, turn_id: None, text });
    }
    // The context the next request carries: the latest request's tokens
    // against the model's window (docs/82 5.5). `last` covers one request,
    // which is exactly what the next one starts from.
    if let (Frame::Notification(Notification::TokenUsage { usage, .. }), Some(session_id)) = (&frame, session_id.clone()) {
        let window = Some(usage.model_context_window);
        let side = provider::facts::SessionSide {
            context: Some(provider::facts::ContextReading::measured(usage.last.total_tokens, window)),
            ..Default::default()
        };
        emit(ProviderEvent::SessionFacts { session_id, side });
    }
    // A typed refused credential (`codexErrorInfo: unauthorized` / 401)
    // ends the turn with the sign-in hint the app turns into its signed-out
    // banner (D5 B5).
    if let (Frame::Notification(Notification::ErrorNotice { signed_out: true, .. }), Some(session_id)) =
        (&frame, session_id.clone())
    {
        emit(ProviderEvent::TurnSettled {
            session_id,
            turn_id: fold.current_turn().unwrap_or_default().to_owned(),
            outcome: provider::facts::TurnOutcome::Failed {
                message: Some("Codex is signed out.".into()),
                signed_out: true,
            },
        });
    }
    // A turn that completed `failed` settles failed, with the turn's own
    // error words: the row's "Failed" stands on this (docs/71 §6).
    if let (Frame::Notification(Notification::TurnCompleted { status, turn_id, .. }), Some(session_id)) =
        (&frame, session_id.clone())
    {
        if status == "failed" {
            let message = serde_json::from_str::<Value>(line).ok().and_then(|value| {
                value
                    .pointer("/params/turn/error/message")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            });
            emit(ProviderEvent::TurnSettled {
                session_id,
                turn_id: turn_id.clone(),
                outcome: provider::facts::TurnOutcome::Failed {
                    message: Some(message.unwrap_or_else(|| "The turn failed.".into())),
                    signed_out: false,
                },
            });
        }
    }
    if let (Some(mode), Some(session_id)) = (reported, session_id.or(settings_thread)) {
        if fold.note_permission_mode(mode) {
            emit(ProviderEvent::ApprovalModeChanged { session_id, mode });
        }
    }
}

/// Whether a recorded envelope line is an `item/agentMessage/delta` frame:
/// the ignored lane the agreement test strips.
#[cfg(test)]
fn is_agent_delta(line: &str) -> bool {
    serde_json::from_str::<Value>(line)
        .ok()
        .and_then(|envelope| envelope.get("frame").cloned())
        .and_then(|frame| frame.get("method").and_then(Value::as_str).map(str::to_owned))
        .as_deref()
        == Some("item/agentMessage/delta")
}

#[cfg(test)]
mod tests {
    /// docs/71 §2: the child died mid-turn with an approval carded — the
    /// card settles as refused and the turn closes with the exit named,
    /// once; with nothing open the abandon folds to nothing.
    #[test]
    fn a_dead_child_settles_its_cards_and_closes_its_turn() {
        let mut fold = CodexFold::new();
        let mut events = Vec::new();
        let lines = [
            r#"{"method":"thread/started","params":{"thread":{"id":"th-1","sessionId":"th-1"}}}"#,
            r#"{"method":"turn/started","params":{"threadId":"th-1","turn":{"id":"turn-1","items":[],"status":"inProgress"}}}"#,
            r#"{"id":0,"method":"item/commandExecution/requestApproval","params":{"threadId":"th-1","turnId":"turn-1","itemId":"exec-1","command":"rm -rf x","reason":"cleanup"}}"#,
        ];
        for line in lines {
            step_line(&mut fold, line, &mut |event| events.push(event));
        }
        let deltas = fold.abandon_live_turn("the agent process exited");
        // Nobody answered it: not run, never the person's denial (S4).
        assert!(deltas.iter().any(|delta| matches!(delta,
            Delta::BlockUpdated { block: Block::Approval { state: ApprovalState::Cancelled { reason: Some(reason) }, .. }, .. }
                if reason == CODEX_STOPPED)), "{deltas:?}");
        assert!(deltas.iter().any(|delta| matches!(delta,
            Delta::BlockAdded { block: Block::Generic { kind, .. }, .. } if kind == CHILD_EXITED_CARD)));
        assert!(matches!(deltas.last(), Some(Delta::TurnFinished { turn_id, .. }) if turn_id == "turn-1"));
        assert!(fold.abandon_live_turn("again").is_empty(), "nothing open twice");
        // A card the person declined before the child died stays Denied.
        let mut fold = CodexFold::new();
        for line in lines {
            step_line(&mut fold, line, &mut |_| {});
        }
        fold.record_decision("exec-1", "decline");
        let deltas = fold.abandon_live_turn("the agent process exited");
        assert!(deltas.iter().any(|delta| matches!(delta,
            Delta::BlockUpdated { block: Block::Approval { state: ApprovalState::Denied, .. }, .. })), "{deltas:?}");
    }

    /// docs/71 §6: a `turn/completed` that failed settles `Failed` with the
    /// turn's own error words, after its finish.
    #[test]
    fn a_failed_turn_settles_failed_with_its_words() {
        let mut fold = CodexFold::new();
        let mut events = Vec::new();
        for line in [
            r#"{"method":"thread/started","params":{"thread":{"id":"th-1","sessionId":"th-1"}}}"#,
            r#"{"method":"turn/started","params":{"threadId":"th-1","turn":{"id":"turn-1","items":[],"status":"inProgress"}}}"#,
            r#"{"method":"turn/completed","params":{"threadId":"th-1","turn":{"id":"turn-1","items":[],"status":"failed","error":{"message":"stream disconnected"}}}}"#,
        ] {
            step_line(&mut fold, line, &mut |event| events.push(event));
        }
        assert!(matches!(events.last(), Some(ProviderEvent::TurnSettled {
            outcome: provider::facts::TurnOutcome::Failed { message: Some(message), signed_out: false }, ..
        }) if message == "stream disconnected"), "{events:?}");
    }

    /// D5 B5: Codex's typed refused credential — `codexErrorInfo:
    /// "unauthorized"` or an HTTP 401 on a connection variant — settles the
    /// turn with the sign-in hint; other errors do not.
    #[test]
    fn a_typed_unauthorized_error_settles_the_turn_signed_out() {
        let mut fold = CodexFold::new();
        let mut events = Vec::new();
        let line = r#"{"method":"error","params":{"threadId":"t1","turnId":"turn-1","willRetry":false,"error":{"message":"401 Unauthorized","codexErrorInfo":"unauthorized"}}}"#;
        step_line(&mut fold, line, &mut |event| events.push(event));
        assert!(events.iter().any(|event| matches!(event,
            ProviderEvent::TurnSettled { outcome: provider::facts::TurnOutcome::Failed { signed_out: true, .. }, .. })), "{events:?}");
        assert!(crate::frame::error_info_signed_out(&serde_json::json!({
            "message": "x", "codexErrorInfo": {"responseStreamConnectionFailed": {"httpStatusCode": 401}}
        })));
        assert!(!crate::frame::error_info_signed_out(&serde_json::json!({
            "message": "x", "codexErrorInfo": "usageLimitExceeded"
        })));
        let mut quiet = Vec::new();
        let other = r#"{"method":"error","params":{"threadId":"t1","turnId":"turn-1","willRetry":false,"error":{"message":"unauthorized words only","codexErrorInfo":"serverOverloaded"}}}"#;
        step_line(&mut fold, other, &mut |event| quiet.push(event));
        assert!(!quiet.iter().any(|event| matches!(event, ProviderEvent::TurnSettled { .. })));
    }

    use super::*;
    use aui_protocol::TodoState;
    use crate::frame::decode_envelope;

    fn fixture_lines(name: &str) -> Vec<String> {
        let path = format!("{}/../../fixtures/codex/{name}", env!("CARGO_MANIFEST_DIR"));
        std::fs::read_to_string(path).expect("fixture reads").lines().map(str::to_owned).collect()
    }

    /// Replay every frame in `name` — both directions, in order — and return
    /// the folded deltas. Client frames contribute nothing; the assertion is
    /// that the whole file replays without loss and folds to its transcript.
    fn replay(name: &str) -> (CodexFold, Vec<Delta>) {
        let mut fold = CodexFold::new();
        let mut deltas = Vec::new();
        for line in fixture_lines(name) {
            let (_, frame) = decode_envelope(&line).expect("fixture decodes");
            deltas.extend(fold.apply(&frame));
        }
        (fold, deltas)
    }

    /// docs/90 7.1 (F-017): the person's Stop on Codex. Before the first
    /// reply the turn is retracted — the ask leaves the transcript and its
    /// words come back (`PromptRestored`); after it, what streamed stays
    /// and the turn ends on one "Stopped" row. A lost child's settle is
    /// not a Stop and draws no row.
    #[test]
    fn a_stop_before_the_first_reply_retracts_and_after_it_keeps_the_partial_on_one_stopped_row() {
        let lines = fixture_lines("interrupt.jsonl");
        let stopped_rows = |fold: &CodexFold| -> usize {
            fold.builder
                .session()
                .turns
                .iter()
                .flat_map(|turn| turn.blocks().to_vec())
                .filter(|block| matches!(block, Block::Marker { kind: MarkerKind::TurnCancelled, text } if text == "Stopped"))
                .count()
        };
        let asked = lines
            .iter()
            .position(|line| line.contains("\"item/completed\"") && line.contains("\"userMessage\""))
            .expect("the ask's echo");
        let completed: Value = serde_json::from_str(lines.last().expect("the stop")).expect("json");
        let completed = completed["frame"].to_string();
        let mut fold = CodexFold::new();
        for line in &lines[..=asked] {
            let (_, frame) = decode_envelope(line).expect("decodes");
            fold.apply(&frame);
        }
        let mut events = Vec::new();
        step_line(&mut fold, &completed, &mut |event| events.push(event));
        assert!(
            events.iter().any(|event| matches!(event, ProviderEvent::PromptRestored { text, .. } if text.starts_with("Count slowly"))),
            "the words come back: {events:?}"
        );
        assert!(fold.builder.session().turns.is_empty(), "the ask and its empty reply left: {:?}", fold.builder.session().turns);
        assert_eq!(stopped_rows(&fold), 0);

        let (fold, deltas) = replay("interrupt.jsonl");
        assert_eq!(stopped_rows(&fold), 1, "one Stopped row");
        assert!(texts(&deltas).iter().any(|text| text.starts_with("1 — Starting gently.")), "what streamed stays");
        assert!(fold.builder.session().turns.iter().any(|turn| matches!(turn, Turn::User { .. })), "the ask stays sent");

        // A lost child mid-reply: its card, no Stopped row.
        let streamed = lines.iter().rposition(|line| line.contains("agentMessage/delta")).expect("a delta");
        let mut fold = CodexFold::new();
        for line in &lines[..=streamed] {
            let (_, frame) = decode_envelope(line).expect("decodes");
            fold.apply(&frame);
        }
        fold.abandon_live_turn("gone");
        assert_eq!(stopped_rows(&fold), 0, "a lost child is not a Stop");
    }

    /// The words on screen once `deltas` have landed: streamed chunks joined,
    /// abandoned messages gone.
    fn texts(deltas: &[Delta]) -> Vec<String> {
        let mut landed = TranscriptBuilder::new(Provider::Codex);
        for delta in deltas {
            landed.push(delta.clone());
        }
        landed
            .session()
            .turns
            .iter()
            .filter(|turn| matches!(turn, Turn::Assistant { .. }))
            .flat_map(|turn| turn.blocks())
            .filter_map(|block| match block {
                Block::Text { text, streaming: false } => Some(text.clone()),
                _ => None,
            })
            .collect()
    }

    /// docs/85 10.4: `thread/compact/start` folds to one row on its own
    /// turn — "Context compacted · 13k → 4.9k", before from the previous
    /// turn's last request, after from the compaction turn's — from frames
    /// recorded live on 25 Nov 2026 (`fixtures/codex/compact.jsonl`).
    #[test]
    fn a_compaction_folds_to_one_marker_row() {
        let (fold, deltas) = replay("compact.jsonl");
        let markers: Vec<&str> = deltas
            .iter()
            .filter_map(|delta| match delta {
                Delta::BlockAdded { block: Block::Marker { kind: MarkerKind::ContextCompacted, text }, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(markers, ["Context compacted \u{b7} 13k \u{2192} 4.9k"]);
        let compaction_turn = fold
            .builder
            .session()
            .turns
            .iter()
            .find_map(|turn| match turn {
                Turn::Assistant { blocks, .. } if blocks.iter().any(|block| matches!(block, Block::Marker { .. })) => Some(blocks.clone()),
                _ => None,
            })
            .expect("a compaction turn");
        assert_eq!(compaction_turn.len(), 1, "the row stands alone on its turn: {compaction_turn:?}");
        assert!(!fold.turn_running(), "every turn settled");
    }

    #[test]
    fn basic_replays_end_to_end() {
        let (fold, deltas) = replay("basic.jsonl");
        assert_eq!(
            fold.session_id(),
            Some("01a0d344-59b2-7513-a297-f3015556bce1"),
            "the server-minted session id is stored, never assumed"
        );
        assert_eq!(texts(&deltas), ["READY"], "the turn renders its whole message once");
        let started = deltas.iter().filter(|d| matches!(d, Delta::TurnStarted { .. })).count();
        assert_eq!(started, 2, "one user turn plus one assistant turn");
        let finished: Vec<&TurnMeta> = deltas
            .iter()
            .filter_map(|delta| match delta {
                Delta::TurnFinished { meta, .. } => Some(meta),
                _ => None,
            })
            .collect();
        assert_eq!(finished.len(), 1, "the completed turn finishes once");
        let meta = finished[0];
        assert_eq!(meta.tokens_in, 14918, "per-turn input comes from last, not total");
        assert_eq!(meta.tokens_out, 5);
        assert_eq!(meta.reasoning_tokens, 0);
        assert_eq!(meta.cached_tokens, 10624);
        assert_eq!(meta.duration_ms, 6048);
    }

    /// THE AGREEMENT TEST. The normal-path fixtures carry both lanes
    /// (incremental deltas plus completed repeats); folding one with its
    /// `item/agentMessage/delta` lines stripped must end on the transcript
    /// folding it whole ends on. That is "agree modulo streaming
    /// granularity": the two lanes describe the same content, and the fold
    /// renders it once.
    ///
    /// `interrupt.jsonl` is deliberately NOT in this loop: its streamed text
    /// exists ONLY on the delta lane (no `item/completed` ever closes the
    /// message), so stripping the deltas provably changes its transcript.
    /// The next test pins that survival instead.
    #[test]
    fn delta_and_completed_lanes_agree() {
        for name in [
            "basic.jsonl",
            "approval.jsonl",
            "edit.jsonl",
            "read-search.jsonl",
            "thinking.jsonl",
            "todo.jsonl",
            "subagent.jsonl",
            "approval-default.jsonl",
            "error.jsonl",
            "image.jsonl",
            "resume.jsonl",
        ] {
            let lines = fixture_lines(name);
            let (whole, _) = replay(name);
            let stripped: Vec<String> =
                lines.iter().filter(|line| !is_agent_delta(line)).cloned().collect();
            assert!(
                stripped.len() < lines.len(),
                "{name} must actually contain delta lines"
            );
            let mut fold = CodexFold::new();
            for line in &stripped {
                let (_, frame) = decode_envelope(line).expect("fixture decodes");
                fold.apply(&frame);
            }
            assert_eq!(
                whole.builder.session().turns,
                fold.builder.session().turns,
                "{name}: the chunks must not change the finished transcript"
            );
        }
    }

    /// NO DOUBLE RENDER. The completed text appears exactly once although the
    /// delta lane describes the same content a second time.
    #[test]
    fn each_completed_message_renders_exactly_once() {
        let (_, deltas) = replay("basic.jsonl");
        let readies = texts(&deltas).iter().filter(|text| *text == "READY").count();
        assert_eq!(readies, 1, "READY renders exactly once");
    }

    /// docs/90 1.4, F-095, F-096 (recorded live 30 Nov 2026, codex-cli
    /// 0.172.0, `steer.jsonl`): a turn steered twice mid-answer. Codex echoes
    /// each steer as a `userMessage` of the same turn, and the stream it
    /// abandoned and the answer it finished share one `agentMessage` item
    /// id; only the finished answer completes. The fold shows each steer in
    /// its own words — even when the turn's first submit recorded a bubble
    /// text — and the finished answer once, never the abandoned stream.
    #[test]
    fn a_steered_turn_folds_its_steers_and_only_its_final_answer() {
        let mut fold = CodexFold::new();
        let turn = "01a22c83-987d-79f2-9975-f67e0ca5032c";
        fold.record_display_text(Some(turn), "write a 600 word essay with Baaz's notice", "write a 600 word essay");
        let mut deltas = Vec::new();
        for line in fixture_lines("steer.jsonl") {
            let (_, frame) = decode_envelope(&line).expect("fixture decodes");
            deltas.extend(fold.apply(&frame));
        }
        let users: Vec<&str> = deltas
            .iter()
            .filter_map(|d| match d {
                Delta::TurnStarted { turn: Turn::User { text, .. } } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(users, ["write a 600 word essay", "actually, make it bullet points only", "and give it a short title"]);
        let answers = texts(&deltas);
        assert_eq!(answers.len(), 1, "one answer, not the abandoned stream too: {answers:?}");
        assert!(answers[0].starts_with("# More Trees, Better Streets"), "the finished bullet answer");
        assert_eq!(deltas.iter().filter(|d| matches!(d, Delta::TurnFinished { .. })).count(), 1);
    }

    /// docs/90 F-274 (recorded live 3 Dec 2026, codex-cli 0.172.0,
    /// `async-questions.jsonl`): Codex asks two questions and goes on
    /// working. Each is a card the app can answer; the answer is one message
    /// that steers the turn, drawn once, as the cards. F-275: the `sleep` it
    /// waits in draws nothing.
    #[test]
    fn questions_a_turn_goes_on_past_are_cards_until_answered() {
        let shown = |fold: &CodexFold| fold.builder.session().turns.iter().flat_map(|turn| turn.blocks()).cloned().collect::<Vec<_>>();
        let cards = |blocks: &[Block]| {
            blocks
                .iter()
                .filter_map(|block| match block {
                    Block::Question { prompt, options, answer, .. } => Some((prompt.clone(), options.iter().map(|o| o.label.clone()).collect::<Vec<_>>(), answer.clone())),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        let lines: Vec<String> = fixture_lines("async-questions.jsonl")
            .iter()
            .map(|line| serde_json::from_str::<Value>(line).expect("json")["frame"].to_string())
            .collect();
        let steered = lines.iter().position(|line| line.contains("userMessage") && line.contains("Name: Kite")).expect("the person's answer");
        let mut asked = CodexFold::new();
        let mut events = Vec::new();
        for line in &lines[..steered] {
            step_line(&mut asked, line, &mut |event| events.push(event));
        }
        let raised: Vec<_> = events.iter().filter_map(|event| match event { ProviderEvent::QuestionRaised { question_id, headline, .. } => Some((question_id.clone(), headline.clone())), _ => None }).collect();
        let [(first, headline)] = &raised[..] else { panic!("told once: {raised:?}") };
        assert!(!first.contains(':'), "the app splits block keys on it");
        assert_eq!(headline, "Which colour should I use: red or blue?");
        let blocks = shown(&asked);
        assert_eq!(cards(&blocks), [
            ("Which colour should I use: red or blue?".to_owned(), vec!["Red".to_owned(), "Blue".to_owned()], None),
            ("What name should I use for the app?".to_owned(), Vec::new(), None),
        ]);
        assert_eq!(blocks.len(), 2, "no text beside the cards and no card for the wait: {blocks:?}");
        let pending = asked.pending_asks();
        assert_eq!(pending.len(), 2);

        // Answered on the cards: one message, and no bubble for its echo.
        let answers = [(pending[0].0.clone(), "Blue".to_owned()), (pending[1].0.clone(), "Kite".to_owned())];
        let (_, words) = asked.answer_message(first, &answers).expect("waiting");
        assert_eq!(words, "Which colour should I use: red or blue?\nBlue\n\nWhat name should I use for the app?\nKite");
        asked.answered_asks(&answers, &words);
        let echo = lines[steered].replace("Which colour? Blue\\nName: Kite", &words.replace('\n', "\\n"));
        assert_ne!(echo, lines[steered]);
        let users = asked.builder.session().turns.iter().filter(|turn| matches!(turn, Turn::User { .. })).count();
        for line in std::iter::once(&echo).chain(&lines[steered + 2..]) {
            step_line(&mut asked, line, &mut |_| {});
        }
        assert_eq!(asked.builder.session().turns.iter().filter(|turn| matches!(turn, Turn::User { .. })).count(), users, "the cards are the answer");
        let given: Vec<_> = cards(&shown(&asked)).into_iter().map(|(_, _, answer)| answer).collect();
        assert_eq!(given, [Some(Answer { selected: vec![1], other: None }), Some(Answer { selected: Vec::new(), other: Some("Kite".to_owned()) })]);
        assert!(asked.answer_message(first, &answers).is_none(), "answered once");

        // The turn ends on them (AT-J1): still cards, and the answer is the
        // next message instead of a steer. A message written in the composer
        // after that answers them too.
        let done = r#"{"method":"turn/completed","params":{"threadId":"th","turn":{"id":"TURN","status":"completed","items":[]}}}"#;
        let mut ended = CodexFold::new();
        for line in &lines[..steered] {
            step_line(&mut ended, line, &mut |_| {});
        }
        let (Some(turn), _) = ended.answer_message(first, &answers).expect("waiting") else { panic!("a live turn is steered") };
        step_line(&mut ended, &done.replace("TURN", &turn), &mut |_| {});
        assert_eq!(cards(&shown(&ended)).len(), 2);
        assert_eq!(ended.answer_message(first, &answers), Some((None, words.clone())), "nothing left to steer");
        for line in [
            r#"{"method":"turn/started","params":{"threadId":"th","turn":{"id":"t-next","status":"inProgress","items":[]}}}"#,
            r#"{"method":"item/completed","params":{"threadId":"th","turnId":"t-next","item":{"type":"userMessage","id":"u-next","clientId":null,"content":[{"type":"text","text":"red, and call it Kite","text_elements":[]}]}}}"#,
        ] {
            step_line(&mut ended, line, &mut |_| {});
        }
        assert!(cards(&shown(&ended)).is_empty() && ended.pending_asks().is_empty(), "written instead");

        // Answered in the composer, or never: the message stands as text.
        let (_, deltas) = replay("async-questions.jsonl");
        assert!(deltas.iter().any(|delta| matches!(delta, Delta::BlockUpdated { block: Block::Question { answer: Some(_), .. }, .. })), "the app hears it no longer waits");
        let mut written = CodexFold::new();
        for line in &lines {
            step_line(&mut written, line, &mut |_| {});
        }
        let blocks = shown(&written);
        assert!(cards(&blocks).is_empty(), "{blocks:?}");
        assert!(blocks.iter().any(|block| matches!(block, Block::Text { text, streaming: false } if text.starts_with("Which colour should I use") && text.ends_with("for the app?"))), "{blocks:?}");
        assert!(written.pending_asks().is_empty());
    }

    /// docs/90 F-255 (Phase 6, live: a 2000-word answer read "Working…" for
    /// a minute and landed whole): the message is on screen from its first
    /// chunk, grows with each one, and its completion settles that same
    /// block. A steer's new answer takes the abandoned one's place as soon
    /// as it starts.
    #[test]
    fn a_message_is_drawn_as_it_is_written() {
        let mut fold = CodexFold::new();
        let mut deltas = Vec::new();
        let (mut grew, mut replaced, mut settled) = (0, 0, 0);
        for line in fixture_lines("steer.jsonl") {
            let (_, frame) = decode_envelope(&line).expect("fixture decodes");
            let step = fold.apply(&frame);
            for delta in &step {
                match delta {
                    Delta::BlockAdded { block: Block::Text { streaming, .. }, .. } => assert!(streaming, "a message starts streaming"),
                    Delta::TextDelta { .. } => grew += 1,
                    Delta::BlockRemoved { .. } => replaced += 1,
                    Delta::BlockUpdated { block: Block::Text { streaming: false, .. }, .. } => settled += 1,
                    _ => {}
                }
            }
            if replaced == 0 && grew == 100 {
                let shown: Vec<_> = fold.builder.session().turns.iter().flat_map(|turn| turn.blocks()).collect();
                assert!(matches!(shown.last(), Some(Block::Text { text, streaming: true }) if text.len() > 300), "on screen while it streams: {shown:?}");
            }
            deltas.extend(step);
        }
        assert!(grew > 600, "each later chunk grows the block: {grew}");
        assert_eq!((replaced, settled), (1, 1), "the abandoned message leaves; the answer settles in place");
        assert!(fold.open_messages.is_empty());
        assert_eq!(texts(&deltas).len(), 1);
    }

    /// THE INTERRUPTION TEST. `interrupt.jsonl` streams 374 delta chunks of
    /// real text and then ends at `turn/completed` with `status:"interrupted"`
    /// — no `item/completed` ever closes the assistant message. The turn must
    /// still render what it produced: without the fallback lane this replay
    /// folds to a lone user turn, not even a `TurnFinished`.
    #[test]
    fn interrupted_turn_renders_streamed_text() {
        let (_, deltas) = replay("interrupt.jsonl");
        let rendered: String = texts(&deltas).join("");
        assert!(
            rendered.contains("1 — Starting gently."),
            "the first streamed chunk survives: {rendered:.120}…"
        );
        assert!(
            rendered.contains("69 — One"),
            "the last streamed chunk survives: …{tail}",
            tail = rendered.chars().rev().take(120).collect::<String>()
        );
        let finished =
            deltas.iter().filter(|d| matches!(d, Delta::TurnFinished { .. })).count();
        assert_eq!(finished, 1, "the interrupted turn still finishes once");
        let started =
            deltas.iter().filter(|d| matches!(d, Delta::TurnStarted { .. })).count();
        assert_eq!(started, 2, "one user turn plus one assistant turn");
    }

    /// docs/90 F-257: the words a Stop cut off are offered once for Codex,
    /// with the thread they belong to; a lost child's settle and a turn that
    /// ended by itself offer nothing.
    #[test]
    fn the_words_a_stop_cut_off_are_offered_once() {
        let (mut fold, deltas) = replay("interrupt.jsonl");
        let (thread, words) = fold.take_cut_off().expect("a stopped reply");
        assert_eq!(Some(thread.as_str()), fold.session_id());
        assert_eq!(texts(&deltas).last(), Some(&words));
        assert!(fold.take_cut_off().is_none(), "once");
        for name in ["basic.jsonl", "steer.jsonl"] {
            assert!(replay(name).0.take_cut_off().is_none(), "{name}: nothing was cut off");
        }
        let lines = fixture_lines("interrupt.jsonl");
        let mut lost = CodexFold::new();
        for line in &lines[..lines.len() - 1] {
            lost.apply(&decode_envelope(line).expect("fixture decodes").1);
        }
        lost.abandon_live_turn("the session child exited");
        assert!(lost.take_cut_off().is_none(), "there is no child to hand them to");
    }

    /// Stripping the delta lane from the interrupted turn provably loses its
    /// only content — the mirror of the agreement test above.
    #[test]
    fn interrupted_turn_without_deltas_renders_nothing() {
        let lines = fixture_lines("interrupt.jsonl");
        let stripped: Vec<String> =
            lines.iter().filter(|line| !is_agent_delta(line)).cloned().collect();
        assert!(stripped.len() < lines.len(), "the fixture must carry delta lines");
        let mut fold = CodexFold::new();
        let mut without_deltas = Vec::new();
        for line in &stripped {
            let (_, frame) = decode_envelope(line).expect("fixture decodes");
            without_deltas.extend(fold.apply(&frame));
        }
        assert!(
            texts(&without_deltas).is_empty(),
            "no completed lane, no content — the delta lane was the only copy"
        );
    }

    #[test]
    fn a_turn_with_two_requests_counts_both() {
        // approval.jsonl updates usage twice for one turn: two model
        // requests (last 14293, then 14352; total 14293, then 28645). The
        // turn is both requests — 28645 — not the last one alone (the old
        // reading, docs/81 B F-7), and not the sum of the totals (42938).
        let lines = fixture_lines("approval.jsonl");
        let mut fold = CodexFold::new();
        let mut seen = Vec::new();
        for line in &lines {
            let (_, frame) = decode_envelope(line).expect("fixture decodes");
            if let Frame::Notification(notification) = &frame {
                if notification.usage().is_some() {
                    seen.push((
                        notification.thread_id().unwrap_or_default().to_owned(),
                        notification.turn_id().unwrap_or_default().to_owned(),
                    ));
                }
            }
            fold.apply(&frame);
        }
        assert_eq!(seen.len(), 2, "two usage updates pin the split");
        let (thread_id, turn_id) = &seen[1];
        let turn = fold.usage_for(thread_id, turn_id).expect("usage recorded");
        assert_eq!(turn.total_tokens, 28645, "both requests of the turn");
        // And the raw notification proves total differs: the trap is real.
        let raw_total = lines
            .iter()
            .filter_map(|line| decode_envelope(line).ok())
            .filter_map(|(_, frame)| match frame {
                Frame::Notification(notification) => {
                    notification.usage().map(|usage| usage.total.total_tokens)
                }
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(raw_total, [14293, 28645], "cumulative totals, never summed");
    }

    /// docs/81 B F-7: a tool-using turn makes several model requests and
    /// Codex sends one usage update per request; `edit.jsonl` has three for
    /// one turn (`last` out 110, 72, 5; `total` out 110, 182, 187). The turn
    /// is 187 output tokens, not the last request's 5.
    #[test]
    fn a_turns_usage_counts_every_request_it_made() {
        let lines: Vec<String> = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../fixtures/codex/edit.jsonl"
        ))
        .expect("fixture")
        .lines()
        .map(str::to_owned)
        .collect();
        let mut fold = CodexFold::new();
        let mut key = None;
        for line in &lines {
            let Ok((_, frame)) = decode_envelope(line) else { continue };
            if let Frame::Notification(notification) = &frame {
                if notification.usage().is_some() {
                    key = Some((
                        notification.thread_id().unwrap_or_default().to_owned(),
                        notification.turn_id().unwrap_or_default().to_owned(),
                    ));
                }
            }
            fold.apply(&frame);
        }
        let (thread, turn) = key.expect("a usage update");
        let usage = fold.usage_for(&thread, &turn).expect("usage recorded");
        assert_eq!(usage.output_tokens, 187);
        assert_eq!(usage.input_tokens, 45_194);
    }

    /// A resumed thread tells its last turn's last request before its turns
    /// are read; it is not that turn's figure.
    #[test]
    fn a_resumed_turn_takes_no_figure_from_the_resumes_own_update() {
        let mut fold = CodexFold::new();
        let update = serde_json::json!({"method": "thread/tokenUsage/updated", "params": {"threadId": "t", "turnId": "a", "tokenUsage": {
            "total": {"totalTokens": 1000, "inputTokens": 900, "cachedInputTokens": 0, "outputTokens": 100, "reasoningOutputTokens": 0},
            "last": {"totalTokens": 50, "inputTokens": 45, "cachedInputTokens": 0, "outputTokens": 5, "reasoningOutputTokens": 0}}}});
        fold.apply(&crate::frame::decode_value(&update).expect("decodes"));
        assert!(fold.usage_for("t", "a").is_some(), "the update is read");
        let turn = serde_json::json!({"id": "a", "status": "completed", "items": [{"type": "agentMessage", "id": "m", "text": "Done."}]});
        let deltas = fold.apply_resume_turns("t", &[turn]);
        let meta = deltas.iter().find_map(|delta| match delta { Delta::TurnFinished { meta, .. } => Some(meta), _ => None }).expect("finishes");
        assert_eq!(meta.tokens_in, 0);
    }

    /// THE RESUME TEST. `resume.jsonl` records a thread started, one
    /// turn, a fresh child, `thread/resume` by id, and one more turn. The
    /// adapter folds history ONLY from the resume response's
    /// `thread.turns[]` and live frames ONLY from the pump after it — the
    /// pre-resume stream belonged to a dead child. Replay the file the
    /// same way: skip everything up to the resume answer, fold the
    /// history turns from it, then fold the later live frames. Each turn
    /// renders once, the new turn appends after history, the finish
    /// footers name the resumed model, and repeating the resume folds
    /// nothing twice.
    #[test]
    fn resume_fixture_folds_history_once_then_appends_the_new_turn() {
        use crate::child::{resume_ids, resume_turns};

        let lines = fixture_lines("resume.jsonl");
        let mut fold = CodexFold::new();
        let mut deltas = Vec::new();
        let mut resumed = false;
        let mut history_turns = 0;
        for line in &lines {
            let (_, frame) = decode_envelope(line).expect("fixture decodes");
            if !resumed {
                if let Frame::Response { id, result } = &frame {
                    if id.as_u64() == Some(102) {
                        let (thread_id, session_id, model) =
                            resume_ids(result).expect("resume answers thread ids");
                        assert_eq!(
                            thread_id, session_id,
                            "a fresh thread mints equal ids"
                        );
                        assert_eq!(model, "gpt-5.6-sol", "the resumed model is known");
                        fold.set_model(&model);
                        let turns = resume_turns(result);
                        history_turns = turns.len();
                        deltas.extend(fold.apply_resume_turns(&thread_id, &turns));
                        resumed = true;
                    }
                }
                continue;
            }
            deltas.extend(fold.apply(&frame));
        }
        assert!(resumed, "the fixture must carry the thread/resume answer");
        assert_eq!(history_turns, 1, "one history turn resumes");
        // History first: the R1 prompt, its answer, and its finish.
        let users: Vec<&str> = deltas
            .iter()
            .filter_map(|delta| match delta {
                Delta::TurnStarted { turn: Turn::User { text, .. } } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(
            users,
            ["Say R1 and nothing else", "Say R2 and nothing else"],
            "history prompt then the new prompt, each once: {users:?}"
        );
        assert_eq!(
            texts(&deltas),
            ["R1", "R2"],
            "history answer then the new answer, each once"
        );
        let finished: Vec<&TurnMeta> = deltas
            .iter()
            .filter_map(|delta| match delta {
                Delta::TurnFinished { meta, .. } => Some(meta),
                _ => None,
            })
            .collect();
        assert_eq!(finished.len(), 2, "history turn and new turn both finish");
        for meta in &finished {
            assert_eq!(meta.model, "gpt-5.6-sol", "footers name the resumed model");
        }
        // Repeating the resume folds nothing twice.
        let mut replay = Vec::new();
        for line in &lines {
            let (_, frame) = decode_envelope(line).expect("fixture decodes");
            if let Frame::Response { id, result } = &frame {
                if id.as_u64() == Some(102) {
                    let (thread_id, _, _) = resume_ids(result).expect("resume parses");
                    replay.extend(fold.apply_resume_turns(&thread_id, &resume_turns(result)));
                }
            }
        }
        assert!(replay.is_empty(), "a second resume replays nothing: {replay:?}");
    }

    #[test]
    fn rate_limit_pushes_feed_the_account_snapshot() {
        // Through the real fold: `CodexFold::apply_notification`'s
        // `RateLimitsUpdated` arm is what feeds the snapshot. Calling
        // `AccountSnapshot::observe` directly would pass even with that arm
        // deleted.
        assert!(
            CodexFold::new().account().label().is_none(),
            "no reading seen, no login claimed"
        );
        let (fold, _) = replay("basic.jsonl");
        let label = fold.account().label().expect("a push was seen");
        assert!(label.contains("19%"), "live meter label: {label}");
    }

    #[test]
    fn pushes_and_read_answers_feed_one_structured_report() {
        // The card's shape, not a label: window lengths label the
        // windows, percents scale to fractions, resets ride along — from
        // a push and from a bare `account/rateLimits/read` answer alike.
        let mut snapshot = AccountSnapshot::default();
        assert!(snapshot.usage_report().is_none(), "no reading, no report");
        snapshot.observe(&serde_json::json!({
            "rateLimits": {
                "planType": "prolite",
                "primary": {"usedPercent": 19, "windowDurationMins": 10080, "resetsAt": 1790588038},
                "secondary": {"usedPercent": 50, "windowDurationMins": 300, "resetsAt": 1790187000}
            }
        }));
        let report = snapshot.usage_report().expect("a push was seen");
        assert_eq!(report.plan.as_deref(), Some("prolite"));
        assert_eq!(report.windows.len(), 2);
        assert_eq!(report.windows[0].label, "Weekly");
        assert!((report.windows[0].used_fraction - 0.19).abs() < 1e-9);
        assert_eq!(report.windows[1].label, "Session · 5h");
        assert!((report.windows[1].used_fraction - 0.50).abs() < 1e-9);
        // The read answer carries the same object bare, without the
        // push's `rateLimits` wrapping.
        let mut bare = AccountSnapshot::default();
        bare.observe(&serde_json::json!({
            "planType": "prolite",
            "primary": {"usedPercent": 85, "windowDurationMins": 10080, "resetsAt": 1790588038},
            "secondary": null
        }));
        let report = bare.usage_report().expect("a read was seen");
        assert_eq!(report.windows.len(), 1);
        assert_eq!(report.windows[0].label, "Weekly");
    }

    /// Every `CommandExecutionStatus` in the schema maps off the spinner:
    /// `failed` and `declined` must never render as still-executing.
    #[test]
    fn failed_and_declined_commands_do_not_spin() {
        fn fold_status(status: &str) -> ToolStatus {
            let line = format!(
                r#"{{"method":"item/completed","params":{{"threadId":"t","turnId":"u","item":{{"type":"commandExecution","id":"exec-1","command":"ls","status":"{status}","exitCode":1}}}}}}"#
            );
            let frame = crate::frame::decode_line(&line).expect("synthetic line decodes");
            let mut fold = CodexFold::new();
            let deltas = fold.apply(&frame);
            deltas
                .iter()
                .find_map(|delta| match delta {
                    Delta::BlockAdded { block: Block::ToolCall { status, .. }, .. } => {
                        Some(*status)
                    }
                    _ => None,
                })
                .expect("a command execution folds to a shell card")
        }
        assert_eq!(fold_status("failed"), ToolStatus::Error);
        assert_eq!(fold_status("declined"), ToolStatus::Cancelled);
        assert_eq!(fold_status("inProgress"), ToolStatus::Running);
        assert_eq!(fold_status("completed"), ToolStatus::Error, "exit 1 is not success");
    }

    /// Reasoning items in the schema's object shape fold to thinking blocks:
    /// with the extractor fixed, the reasoning arm is reachable again.
    #[test]
    fn reasoning_items_fold_to_thinking_blocks() {
        let line = r#"{"method":"item/completed","params":{"threadId":"t","turnId":"u","item":{"type":"reasoning","id":"rs_1","summary":[{"type":"summary_text","text":"planned"}],"content":[{"type":"reasoning_text","text":"trace"}]}}}"#;
        let frame = crate::frame::decode_line(line).expect("synthetic line decodes");
        let mut fold = CodexFold::new();
        let deltas = fold.apply(&frame);
        let thinking: Vec<&str> = deltas
            .iter()
            .filter_map(|delta| match delta {
                Delta::BlockAdded { block: Block::Thinking { text, .. }, .. } => {
                    Some(text.as_str())
                }
                _ => None,
            })
            .collect();
        assert_eq!(thinking, ["plannedtrace"], "summary plus content, joined");
    }

    /// B12fix: Codex reasoning timing reaches the thinking card: the
    /// wire's own span (`completedAtMs` past `startedAtMs`) when it timed
    /// both ends, else the arrival clock from `item/started` — never a
    /// frozen zero claimed as measured.
    #[test]
    fn reasoning_wire_timing_reaches_thinking_elapsed() {
        let line = r#"{"method":"item/completed","params":{"threadId":"t","turnId":"u","item":{"type":"reasoning","id":"rs_t","summary":[{"type":"summary_text","text":"planned"}],"content":[{"type":"reasoning_text","text":"trace"}],"startedAtMs":1000,"completedAtMs":6500}}}"#;
        let frame = crate::frame::decode_line(line).expect("synthetic line decodes");
        let mut fold = CodexFold::new();
        let deltas = fold.apply(&frame);
        let elapsed: Vec<u64> = deltas
            .iter()
            .filter_map(|delta| match delta {
                Delta::BlockAdded { block: Block::Thinking { elapsed_ms, .. }, .. } => Some(*elapsed_ms),
                _ => None,
            })
            .collect();
        assert_eq!(elapsed, [5_500], "the wire's 5.5 s span reaches the card: {elapsed:?}");
    }

    /// Final shell-card state under the running-card change: `item/started`
    /// adds the card as running and the completion updates it in place
    /// (`BlockUpdated`), so the final face is the last add-or-update per
    /// card id — one entry per card, never one per delta.
    fn shell_cards(deltas: &[Delta]) -> Vec<(ToolStatus, String, Vec<String>, Option<i32>)> {
        use std::collections::HashMap;
        let mut order: Vec<String> = Vec::new();
        let mut final_state: HashMap<String, (ToolStatus, String, Vec<String>, Option<i32>)> =
            HashMap::new();
        for delta in deltas {
            let block = match delta {
                Delta::BlockAdded { block, .. } | Delta::BlockUpdated { block, .. } => block,
                _ => continue,
            };
            if let Block::ToolCall {
                id,
                kind: ToolKind::Shell,
                status,
                target,
                body: ToolBody::Shell { output_lines, exit_code, .. },
                ..
            } = block
            {
                if !final_state.contains_key(id) {
                    order.push(id.clone());
                }
                final_state.insert(
                    id.clone(),
                    (*status, target.clone(), output_lines.clone(), *exit_code),
                );
            }
        }
        order
            .into_iter()
            .filter_map(|id| final_state.remove(&id))
            .collect()
    }

    fn assistant_texts(deltas: &[Delta]) -> Vec<String> {
        texts(deltas)
    }

    /// Defects 2 and 3, pinned on `read-search.jsonl`: the card titles
    /// the model's inner command (no `/bin/zsh -lc` wrapper) and shows
    /// the run's captured output. Removing either fold arm fails this:
    /// the wrapper strip or the `aggregatedOutput` join.
    #[test]
    fn shell_card_shows_inner_command_with_captured_output() {
        let (_, deltas) = replay("read-search.jsonl");
        let shells = shell_cards(&deltas);
        assert_eq!(shells.len(), 1, "one executed command, one card");
        let (status, target, output, exit_code) = &shells[0];
        assert_eq!(*status, ToolStatus::Success);
        assert!(
            !target.contains("/bin/zsh"),
            "the wrapper stays out of the title: {target}"
        );
        assert!(target.contains("rg"), "the model's command survives: {target}");
        assert_eq!(output, &["hello", "world", "./data.txt:3:gamma"]);
        assert_eq!(*exit_code, Some(0));
    }

    /// The `-c` wrapper unwraps one layer with POSIX quote rules, across
    /// the shells the server uses — and nothing else. Removing the parser
    /// (or the shell list) fails this: the naive first/last-byte strip
    /// mangles the `'\''` idiom and `\"` escapes.
    #[test]
    fn display_command_unwraps_one_wrapper_layer_with_posix_quotes() {
        // Single-quoted inner, all known shells and both flags.
        for command in [
            "/bin/zsh -lc 'rg --files -g foo'",
            "/bin/bash -lc 'rg --files -g foo'",
            "bash -lc 'rg --files -g foo'",
            "sh -c 'rg --files -g foo'",
            "zsh -lc 'rg --files -g foo'",
            "/bin/zsh -c 'rg --files -g foo'",
        ] {
            assert_eq!(display_command(command), "rg --files -g foo", "{command}");
        }
        // The standard '\'' idiom: quote, end, escaped quote, quote.
        assert_eq!(
            display_command("/bin/zsh -lc 'echo it'\\''s fine'"),
            "echo it's fine"
        );
        // Double-quote escapes unescape; other backslashes survive.
        assert_eq!(display_command("/bin/zsh -lc \"rg \\\"quoted\\\"\""), "rg \"quoted\"");
        assert_eq!(
            display_command("/bin/zsh -lc \"rg --files -g '*'\""),
            "rg --files -g '*'"
        );
        // Anything else renders verbatim: a command that merely starts
        // with a shell path but is not a `-c` wrapper, an unknown shell,
        // a bare command, extra words after the single argument, and an
        // unterminated quote (not a word, never guessed).
        for verbatim in [
            "/bin/zsh script.sh",
            "/bin/zsh -l",
            "dash -c 'ls'",
            "ls /nonexistent-dir-xyz-123",
            "/bin/zsh -lc 'a' 'b'",
            "/bin/zsh -lc 'unterminated",
        ] {
            assert_eq!(display_command(verbatim), verbatim, "{verbatim}");
        }
    }

    /// The `error.jsonl` turn: a failed run folds to an `Error` card
    /// carrying the daemon's own stderr, and the agent's reaction still
    /// renders.
    #[test]
    fn failed_command_folds_to_error_card_with_output() {
        let (_, deltas) = replay("error.jsonl");
        let shells = shell_cards(&deltas);
        assert_eq!(shells.len(), 1);
        let (status, target, output, _) = &shells[0];
        assert_eq!(*status, ToolStatus::Error);
        assert_eq!(target, "ls /nonexistent-dir-xyz-123");
        assert!(output.iter().any(|line| line.contains("No such file")),
            "stderr survives: {output:?}");
        assert!(
            assistant_texts(&deltas).iter().any(|text| text == "DONE"),
            "the turn still answers"
        );
    }

    /// `edit.jsonl`: the `fileChange` item folds to a Wrote card with a
    /// `+2/−0` chip, and the wire shows the approval that preceded it —
    /// a `fileChange/requestApproval` the client accepted, then the
    /// completed change. The fold cards both: the pending approval faces
    /// with the path and the diff its `item/started` already reported,
    /// and the completed change below it.
    #[test]
    fn file_change_folds_to_write_card_with_diff_stat() {
        let (_, deltas) = replay("edit.jsonl");
        // docs/90 7.7: the card is up (running) from `item/started` and the
        // completion replaces it in place: one card added, the last face
        // settled.
        let added = deltas
            .iter()
            .filter(|delta| matches!(delta, Delta::BlockAdded { block: Block::ToolCall { kind: ToolKind::Write, .. }, .. }))
            .count();
        assert_eq!(added, 1, "one file change, one card");
        let writes: Vec<_> = deltas
            .iter()
            .filter_map(|delta| match delta {
                Delta::BlockAdded { block, .. } | Delta::BlockUpdated { block, .. } => match block {
                    Block::ToolCall { kind: ToolKind::Write, target, status, body: ToolBody::Edit { diff }, diff_stat, .. } => {
                        Some((target.clone(), *status, diff.clone(), *diff_stat))
                    }
                    _ => None,
                },
                _ => None,
            })
            .collect();
        assert_eq!(writes[0].1, ToolStatus::Running, "running from its start");
        let (target, status, diff, stat) = writes.last().expect("the settled card");
        assert!(target.ends_with("greet-codex.txt"), "target: {target}");
        assert_eq!(*status, ToolStatus::Success);
        let stat = stat.expect("the chip counts ride the card");
        assert_eq!((stat.added, stat.removed, stat.files), (2, 0, 1));
        assert_eq!((diff.added, diff.removed), (2, 0));
        // The approval round trip is on the wire beside it.
        let lines = fixture_lines("edit.jsonl");
        let asked = lines.iter().filter(|line| {
            line.contains("item/fileChange/requestApproval")
                && line.contains("server->client")
        }).count();
        let accepted = lines.iter().filter(|line| {
            line.contains("client->server")
                && line.contains("\"decision\"")
                && line.contains("\"accept\"")
        }).count();
        assert_eq!((asked, accepted), (1, 1), "asked once, accepted once");
    }

    /// `thinking.jsonl`: the client turn carries the `effort: "max"`
    /// override, and the per-turn footer counts the reasoning the wire
    /// reports. The reasoning items themselves arrive empty — no thinking
    /// text exists on this wire even at max effort — so no `Thinking`
    /// block is forged from nothing.
    #[test]
    fn thinking_effort_recorded_and_reasoning_counted() {
        let lines = fixture_lines("thinking.jsonl");
        let effort = lines
            .iter()
            .filter_map(|line| decode_envelope(line).ok())
            .filter_map(|(_, frame)| match frame {
                Frame::Request { method, params, .. } => {
                    (method == "turn/start").then(|| {
                        params.get("effort").and_then(Value::as_str).map(str::to_owned)
                    }).flatten()
                }
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(effort, ["max"], "the override rides turn/start");
        let (_, deltas) = replay("thinking.jsonl");
        let thinking =
            deltas.iter().filter(|d| matches!(d, Delta::BlockAdded { block: Block::Thinking { .. }, .. })).count();
        assert_eq!(thinking, 0, "empty reasoning items render nothing");
        let finished: Vec<&TurnMeta> = deltas
            .iter()
            .filter_map(|delta| match delta {
                Delta::TurnFinished { meta, .. } => Some(meta),
                _ => None,
            })
            .collect();
        assert_eq!(finished.len(), 1);
        assert!(
            finished[0].reasoning_tokens > 0,
            "the wire's reasoning count reaches the footer"
        );
    }

    /// `todo.jsonl`: four `turn/plan/updated` frames fold to exactly one
    /// `Todo` card — added once, rewritten wholesale on each later update
    /// — ending with the final statuses. Removing the plan arm fails this:
    /// the updates would render as prose alone with no structured block.
    #[test]
    fn todo_plan_updates_replace_one_structured_card() {
        let (_, deltas) = replay("todo.jsonl");
        let added: Vec<&Vec<TodoItem>> = deltas
            .iter()
            .filter_map(|delta| match delta {
                Delta::BlockAdded { block: Block::Todo { items }, .. } => Some(items),
                _ => None,
            })
            .collect();
        assert_eq!(added.len(), 1, "four updates, one card: {deltas:?}");
        assert_eq!(
            added[0].iter().map(|item| item.label.as_str()).collect::<Vec<_>>(),
            ["List files", "Read notes.txt", "Summarize contents"]
        );
        // The added card is the FIRST update's snapshot: "List files" is
        // already running, the rest still pending.
        assert_eq!(
            added[0].iter().map(|item| item.state).collect::<Vec<_>>(),
            [TodoState::Running, TodoState::Pending, TodoState::Pending]
        );
        let updated: Vec<(&str, usize, &Vec<TodoItem>)> = deltas
            .iter()
            .filter_map(|delta| match delta {
                Delta::BlockUpdated {
                    turn_id,
                    block_index,
                    block: Block::Todo { items },
                } => Some((turn_id.as_str(), *block_index, items)),
                _ => None,
            })
            .collect();
        assert_eq!(updated.len(), 3, "updates two through four rewrite: {updated:?}");
        // The LAST rewrite carries the latest statuses: every step done.
        // Replace, never append — the first update's `inProgress` is gone,
        // not stacked under a second card.
        assert!(
            updated[2].2.iter().all(|item| item.state == TodoState::Done),
            "the final update completes every step: {:?}",
            updated[2].2
        );
        // Every rewrite addresses the added card's own index on the same
        // turn: a rewrite anywhere else would fork the transcript.
        let added_at = deltas
            .iter()
            .position(|delta| {
                matches!(delta, Delta::BlockAdded { block: Block::Todo { .. }, .. })
            })
            .expect("the card is added");
        let (added_turn, added_index) = match &deltas[added_at] {
            Delta::BlockAdded { turn_id, .. } => (turn_id.clone(), {
                deltas[..added_at]
                    .iter()
                    .filter(|delta| {
                        matches!(delta, Delta::BlockAdded { turn_id: id, .. } if id == turn_id)
                    })
                    .count()
            }),
            _ => unreachable!(),
        };
        for (turn_id, block_index, _) in &updated {
            assert_eq!(*turn_id, added_turn, "same turn");
            assert_eq!(*block_index, added_index, "same card");
        }
        // The model's own progress prose still renders beside the card —
        // the card structures the plan, it does not silence the commentary.
        let rendered = assistant_texts(&deltas).join("\n");
        assert!(rendered.contains("DONE"), "the turn still answers");
    }

    /// `subagent.jsonl` (docs/90 7.2, F-111): the delegation opens one
    /// `SubAgent` card, named by its path; the subagent thread's own words
    /// and command fill that card — never the lead's transcript — and the
    /// card ends done with the subagent's turn. The subagent reporting back
    /// to its parent adds no second card, and the `wait` plumbing reads in
    /// words, not as the raw item type.
    #[test]
    fn subagent_delegations_card_with_paths() {
        let (fold, deltas) = replay("subagent.jsonl");
        let added: Vec<_> = deltas
            .iter()
            .filter_map(|delta| match delta {
                Delta::BlockAdded { block: Block::ToolCall { kind: ToolKind::SubAgent, target, status, .. }, .. } => {
                    Some((target.clone(), *status))
                }
                _ => None,
            })
            .collect();
        assert_eq!(added, [("/root/read_notes".to_owned(), ToolStatus::Running)], "one card per subagent");
        let session = fold.builder.session();
        let lead: Vec<&Block> = session
            .turns
            .iter()
            .flat_map(|turn| match turn {
                Turn::Assistant { blocks, .. } => blocks.iter().collect(),
                _ => Vec::new(),
            })
            .collect();
        let card = lead
            .iter()
            .find_map(|block| match block {
                Block::ToolCall { kind: ToolKind::SubAgent, status, body: ToolBody::SubAgent { turns }, .. } => Some((*status, turns)),
                _ => None,
            })
            .expect("the subagent's card");
        assert_eq!(card.0, ToolStatus::Success, "done with the subagent's own turn");
        let nested: Vec<&Block> = card
            .1
            .iter()
            .flat_map(|turn| match turn {
                Turn::Assistant { blocks, .. } => blocks.iter().collect(),
                _ => Vec::new(),
            })
            .collect();
        assert!(nested.iter().any(|block| matches!(block, Block::Text { text, .. } if text == "hello\nworld")), "its answer is in its card: {nested:?}");
        assert!(nested.iter().any(|block| matches!(block, Block::ToolCall { kind: ToolKind::Read, .. })), "its command (a read) is in its card");
        assert!(
            !lead.iter().any(|block| matches!(block, Block::Text { text, .. } if text.contains("hello"))),
            "the subagent's words are not the lead's"
        );
        assert!(!lead.iter().any(|block| matches!(block, Block::ToolCall { kind: ToolKind::Read | ToolKind::Shell, .. })), "nor its command");
        let generics: Vec<&str> = lead
            .iter()
            .filter_map(|block| match block {
                Block::Generic { kind, .. } => Some(kind.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(generics, ["Waited for subagents"], "the wait call reads in words");
    }

    /// `approval-default.jsonl`: the default profile asks before writing
    /// outside the workspace — the request carries the model's own
    /// reason — and after the accept the write completes and the turn
    /// answers.
    #[test]
    fn approval_default_flow_asks_then_runs() {
        let lines = fixture_lines("approval-default.jsonl");
        let reasons: Vec<String> = lines
            .iter()
            .filter_map(|line| decode_envelope(line).ok())
            .filter_map(|(_, frame)| match frame {
                Frame::Request { method, params, .. } => {
                    (method == "item/commandExecution/requestApproval").then(|| {
                        params.get("reason").and_then(Value::as_str).map(str::to_owned)
                    }).flatten()
                }
                _ => None,
            })
            .collect();
        assert_eq!(reasons.len(), 1);
        assert!(
            reasons[0].contains("outside-codex.txt"),
            "the model's own justification: {}",
            reasons[0]
        );
        let (_, deltas) = replay("approval-default.jsonl");
        let shells = shell_cards(&deltas);
        assert!(
            shells.iter().any(|(status, target, _, _)| {
                *status == ToolStatus::Success && target.contains("outside-codex.txt")
            }),
            "the approved write ran: {shells:?}"
        );
        assert!(
            assistant_texts(&deltas).iter().any(|text| text == "DONE"),
            "the turn still answers"
        );
    }

    /// `image.jsonl`: the echoed `localImage` reference folds into the
    /// user turn as an image attachment, and the turn answers.
    #[test]
    fn image_part_accepted_as_user_attachment() {
        let (_, deltas) = replay("image.jsonl");
        let users: Vec<_> = deltas
            .iter()
            .filter_map(|delta| match delta {
                Delta::TurnStarted { turn: Turn::User { text, attachments, .. } } => {
                    Some((text.clone(), attachments.clone()))
                }
                _ => None,
            })
            .collect();
        assert_eq!(users.len(), 1);
        assert!(users[0].0.contains("three words"));
        assert_eq!(users[0].1.len(), 1, "the attached PNG rides the turn");
        assert_eq!(users[0].1[0].name, "tiny.png");
        assert!(matches!(users[0].1[0].kind, AttachmentKind::Image));
        assert!(
            assistant_texts(&deltas).iter().any(|text| text.contains("DONE")),
            "the turn saw the image and answered"
        );
    }

    /// A submit carrying `display_text` bubbles the short text, not the
    /// whole echoed input; without one the echo renders as before.
    #[test]
    fn submit_display_text_replaces_the_echoed_bubble() {
        fn user_completed(turn_id: &str, item_id: &str, text: &str) -> String {
            serde_json::json!({
                "_dir": "server->client",
                "frame": {
                    "method": "item/completed",
                    "params": {
                        "item": {
                            "type": "userMessage",
                            "id": item_id,
                            "clientId": null,
                            "content": [{"type": "text", "text": text, "text_elements": []}],
                        },
                        "threadId": "thread-1",
                        "turnId": turn_id,
                        "completedAtMs": 1790250868,
                    },
                },
            })
            .to_string()
        }
        fn user_texts(deltas: &[Delta]) -> Vec<String> {
            deltas
                .iter()
                .filter_map(|delta| match delta {
                    Delta::TurnStarted { turn: Turn::User { text, .. } } => Some(text.clone()),
                    _ => None,
                })
                .collect()
        }
        let full = "Continuing a session handed off from Claude Code. Context follows.\n## Original goal\nRename Ledger to Journal";
        let short = "Handed off from Claude Code: Rename Ledger to Journal (1 recent turns, 0 open todos, 0 files touched)";
        // Keyed by the turn the submit creates: the ack's turn id wins.
        let mut fold = CodexFold::new();
        fold.record_display_text(Some("turn-1"), full, short);
        let (_, frame) =
            decode_envelope(&user_completed("turn-1", "item-1", full)).expect("envelope decodes");
        assert_eq!(user_texts(&fold.apply(&frame)), [short]);
        // Without a display text the echoed input renders whole, as before.
        let mut fold = CodexFold::new();
        let (_, frame) =
            decode_envelope(&user_completed("turn-9", "item-9", full)).expect("envelope decodes");
        assert_eq!(user_texts(&fold.apply(&frame)), [full]);
        // The text key covers an echo naming an unrecorded turn.
        let mut fold = CodexFold::new();
        fold.record_display_text(None, full, short);
        let (_, frame) =
            decode_envelope(&user_completed("turn-other", "item-2", full)).expect("envelope decodes");
        assert_eq!(user_texts(&fold.apply(&frame)), [short]);
        // An identical display records nothing: the typed text stands.
        let mut fold = CodexFold::new();
        fold.record_display_text(Some("turn-3"), full, full);
        let (_, frame) =
            decode_envelope(&user_completed("turn-3", "item-3", full)).expect("envelope decodes");
        assert_eq!(user_texts(&fold.apply(&frame)), [full]);
    }

    /// X1: `turn/started` alone opens the assistant turn, so the view
    /// goes running the moment Codex starts — not at its first completed
    /// item. Repeating the start opens nothing twice.
    #[test]
    fn turn_started_alone_opens_the_assistant_turn() {
        fn started(turn_id: &str) -> String {
            serde_json::json!({
                "_dir": "server->client",
                "frame": {
                    "method": "turn/started",
                    "params": {
                        "threadId": "thread-1",
                        "turn": {"id": turn_id, "status": "inProgress"},
                    },
                },
            })
            .to_string()
        }
        let mut fold = CodexFold::new();
        let (_, frame) = decode_envelope(&started("turn-1")).expect("envelope decodes");
        let deltas = fold.apply(&frame);
        assert_eq!(deltas.len(), 1, "the start opens one turn, drew {deltas:?}");
        match &deltas[0] {
            Delta::TurnStarted { turn: Turn::Assistant { id, .. } } => {
                assert_eq!(id, "turn-1", "the open turn owns the started turn id");
            }
            other => panic!("a start must open the assistant turn, opened {other:?}"),
        }
        assert_eq!(fold.current_turn(), Some("turn-1"), "the start names the current turn");
        let (_, frame) = decode_envelope(&started("turn-1")).expect("envelope decodes");
        assert!(fold.apply(&frame).is_empty(), "a re-delivered start opens nothing twice");
    }

    /// `turn/diff/updated` is carried, never rendered: folding those
    /// lines alone yields no deltas.
    #[test]
    fn turn_diff_moves_no_transcript() {
        let lines = fixture_lines("edit.jsonl");
        let mut fold = CodexFold::new();
        let mut deltas = Vec::new();
        let mut count = 0;
        for line in &lines {
            let (_, frame) = decode_envelope(line).expect("fixture decodes");
            if matches!(
                frame,
                Frame::Notification(Notification::TurnDiff { .. })
            ) {
                count += 1;
                deltas.extend(fold.apply(&frame));
            }
        }
        assert!(count > 0, "the fixture must carry turn/diff/updated");
        assert!(deltas.is_empty(), "carried, never rendered");
    }

    /// Fold fixture lines up to (and including) the n-th server approval
    /// request: the point where the ask waits and nothing later has
    /// answered or run yet. Returns the fold, its deltas so far, and the
    /// index the rest of the replay continues from.
    fn fold_until_approval(lines: &[String], n: usize) -> (CodexFold, Vec<Delta>, usize) {
        let mut fold = CodexFold::new();
        let mut deltas = Vec::new();
        let mut seen = 0;
        for (index, line) in lines.iter().enumerate() {
            let (_, frame) = decode_envelope(line).expect("fixture decodes");
            let is_ask = matches!(&frame, Frame::Request { method, .. } if method.contains("requestApproval"));
            deltas.extend(fold.apply(&frame));
            if is_ask {
                seen += 1;
                if seen == n {
                    return (fold, deltas, index + 1);
                }
            }
        }
        panic!("fewer than {n} approval requests");
    }

    /// One pending approval card from `deltas`, when exactly one was added.
    fn added_approval(deltas: &[Delta]) -> Block {
        let mut cards: Vec<Block> = deltas
            .iter()
            .filter_map(|delta| match delta {
                Delta::BlockAdded { block: card @ Block::Approval { .. }, .. } => {
                    Some(card.clone())
                }
                _ => None,
            })
            .collect();
        assert_eq!(cards.len(), 1, "one asked approval, one card: {deltas:?}");
        cards.pop().expect("counted")
    }

    /// `approval-default.jsonl`: the command approval cards as pending with
    /// the four decision tokens — command + cwd + the model's reason, never
    /// raw JSON, never an item id — and the accept settles it to allowed as
    /// the write runs. The ask itself moves no card; a press that reached
    /// Codex takes the buttons (`a_pressed_choice_settles_the_card_at_once`)
    /// and the completing item settles the verdict.
    #[test]
    fn command_approval_cards_pending_face_then_settles_on_completion() {
        let lines = fixture_lines("approval-default.jsonl");
        let (mut fold, ask, rest_at) = fold_until_approval(&lines, 1);
        match added_approval(&ask) {
            Block::Approval { tool, command, reason, cwd, state, choices, body_kind, .. } => {
                assert_eq!(tool, "Bash");
                assert_eq!(body_kind, ApprovalBodyKind::Command, "a shell ask reads as a command");
                assert_eq!(state, ApprovalState::Pending);
                assert!(command.contains("outside-codex.txt"), "the inner command: {command}");
                assert!(!command.contains("/bin/zsh"), "the wrapper stays out: {command}");
                assert_eq!(cwd, "/tmp/w4b/work");
                assert!(reason.contains("outside-codex.txt"), "the model's reason: {reason}");
                assert!(!reason.contains("exec-"), "no item ids: {reason}");
                assert!(!reason.contains('{'), "no raw JSON: {reason}");
                let ids: Vec<&str> = choices.iter().map(|choice| choice.id.as_str()).collect();
                assert_eq!(
                    ids,
                    ["accept", "accept-for-session", "decline"],
                    "the lane's answers in the one vocabulary (docs/82 5.5)"
                );
                let labels: Vec<&str> =
                    choices.iter().map(|choice| choice.label.as_str()).collect();
                assert_eq!(labels, ["Once", "This session", "Deny"]);
            }
            other => panic!("an approval card, got {other:?}"),
        }
        assert!(
            !ask.iter().any(|delta| matches!(
                delta,
                Delta::BlockUpdated { block: Block::Approval { .. }, .. }
            )),
            "the ask moves no card"
        );
        let mut rest = Vec::new();
        for line in &lines[rest_at..] {
            let (_, frame) = decode_envelope(line).expect("fixture decodes");
            rest.extend(fold.apply(&frame));
        }
        let settled: Vec<&Delta> = rest
            .iter()
            .filter(|delta| {
                matches!(
                    delta,
                    Delta::BlockUpdated { block: Block::Approval { state: ApprovalState::AllowedOnce { .. }, .. }, .. }
                )
            })
            .collect();
        assert_eq!(settled.len(), 1, "the completion settles the card, once");
        let cards: Vec<&Delta> = ask
            .iter()
            .chain(rest.iter())
            .filter(|delta| matches!(delta, Delta::BlockAdded { block: Block::Approval { .. }, .. }))
            .collect();
        assert_eq!(cards.len(), 1, "settling updates the card, never cards twice");
        assert!(
            ask.iter().chain(rest.iter()).any(|delta| matches!(
                delta,
                Delta::BlockAdded {
                    block: Block::ToolCall { kind: ToolKind::Shell, status: ToolStatus::Success, .. },
                    ..
                }
                | Delta::BlockUpdated {
                    block: Block::ToolCall { kind: ToolKind::Shell, status: ToolStatus::Success, .. },
                    ..
                }
            )),
            "the approved write ran"
        );
    }

    #[test]
    fn a_unified_diff_is_numbered_from_its_own_headers() {
        let change = FileChangeEntry { path: "a.rs".into(), kind: "update".into(), diff: "@@ -3,2 +3,2 @@\n keep\n-old\n+new\n@@ -20 +20,2 @@ fn x\n keep\n+more\n".into() };
        let hunks = file_change_hunks(&[change]);
        assert_eq!(hunks.len(), 2);
        assert_eq!((hunks[0].lines.len(), hunks[0].lines[1].old_no), (3, Some(4)), "no header row: {hunks:?}");
        assert_eq!(hunks[1].lines[1].new_no, Some(21));
    }

    /// `edit.jsonl`: the `fileChange` request itself names no path and
    /// no diff, but its item's `item/started` arrived first with both —
    /// so the pending card faces with the path and carries the
    /// diff, and the completing change settles it to allowed with the
    /// path and the diff on the card below. An ask for an item never
    /// seen keeps the honest reasonless text.
    #[test]
    fn file_change_approval_cards_honestly_then_settles_with_diff() {
        let lines = fixture_lines("edit.jsonl");
        let (mut fold, ask, rest_at) = fold_until_approval(&lines, 1);
        match added_approval(&ask) {
            Block::Approval { tool, command, reason, state, choices, body_kind, changes, .. } => {
                assert_eq!(tool, "Edit");
                assert_eq!(body_kind, ApprovalBodyKind::FileWrite, "a file-change ask reads as a file write");
                assert_eq!(state, ApprovalState::Pending);
                assert!(
                    command.ends_with("greet-codex.txt"),
                    "the remembered path faces the card: {command}"
                );
                assert_eq!((changes.len(), changes[0].added, changes[0].removed), (1, 2, 0), "the card carries the change");
                assert!(changes[0].hunks[0].lines.iter().any(|line| line.text == "hello there"), "{changes:?}");
                assert!(
                    !reason.contains("did not say why"),
                    "a previewed ask no longer pleads ignorance: {reason}"
                );
                assert_eq!(choices.len(), 3, "Once, This session, Deny: the lane's answers in the one vocabulary");
            }
            other => panic!("an approval card, got {other:?}"),
        }
        let mut rest = Vec::new();
        for line in &lines[rest_at..] {
            let (_, frame) = decode_envelope(line).expect("fixture decodes");
            rest.extend(fold.apply(&frame));
        }
        assert!(
            rest.iter().any(|delta| matches!(
                delta,
                Delta::BlockUpdated { block: Block::Approval { state: ApprovalState::AllowedOnce { .. }, .. }, .. }
            )),
            "the completing change settles the card to allowed"
        );
        assert!(
            rest.iter().any(|delta| matches!(
                delta,
                Delta::BlockAdded { block: Block::ToolCall { kind: ToolKind::Write, status: ToolStatus::Success, .. }, .. }
                    | Delta::BlockUpdated { block: Block::ToolCall { kind: ToolKind::Write, status: ToolStatus::Success, .. }, .. }
            )),
            "the path and the diff land on the Wrote card below"
        );
    }

    /// Two remembered files face as "2 files" and carry both diffs whole
    /// (the card folds a long one). Without the `item/started` memory the same ask would
    /// card a bare "File change" — that is the assertion that fails
    /// before the change.
    #[test]
    fn file_change_approval_carries_each_files_diff() {
        let long_add: String =
            (1..=50).map(|n| format!("line {n}")).collect::<Vec<_>>().join("\n");
        let started = serde_json::json!({
            "method": "item/started",
            "params": {
                "threadId": "th", "turnId": "t-1",
                "item": {
                    "type": "fileChange", "id": "fc-2", "status": "inProgress",
                    "changes": [
                        {"path": "/tmp/w/a.txt", "kind": {"type": "add"}, "diff": long_add},
                        {"path": "/tmp/w/b.txt", "kind": "modify",
                         "diff": "@@ -1,2 +1,2 @@\n-old\n+new\n ctx\n"},
                    ],
                },
            },
        })
        .to_string();
        let ask = serde_json::json!({
            "id": 7,
            "method": "item/fileChange/requestApproval",
            "params": {
                "threadId": "th", "turnId": "t-1", "itemId": "fc-2",
                "startedAtMs": 1, "reason": "Please?", "grantRoot": null,
            },
        })
        .to_string();
        let mut fold = CodexFold::new();
        let mut deltas = Vec::new();
        for line in [&started, &ask] {
            let frame = crate::frame::decode_line(line).expect("synthetic frame decodes");
            deltas.extend(fold.apply(&frame));
        }
        match added_approval(&deltas) {
            Block::Approval { command, reason, changes, .. } => {
                assert_eq!(command, "2 files", "two files face as a count: {command}");
                assert_eq!(reason, "Please?", "the model's reason alone");
                let files: Vec<_> = changes.iter().map(|diff| (diff.path.as_str(), diff.added, diff.removed)).collect();
                assert_eq!(files, [("/tmp/w/a.txt", 50, 0), ("/tmp/w/b.txt", 1, 1)]);
            }
            other => panic!("an approval card, got {other:?}"),
        }
        // The completion drops the memory: a re-ask for the settled item
        // falls back to the honest reasonless text.
        let completed = serde_json::json!({
            "method": "item/completed",
            "params": {
                "threadId": "th", "turnId": "t-1",
                "item": {
                    "type": "fileChange", "id": "fc-2", "status": "completed",
                    "changes": [
                        {"path": "/tmp/w/a.txt", "kind": {"type": "add"}, "diff": long_add},
                    ],
                },
            },
        })
        .to_string();
        let frame = crate::frame::decode_line(&completed).expect("completion decodes");
        deltas.extend(fold.apply(&frame));
        let frame = crate::frame::decode_line(&ask).expect("ask decodes");
        let reasked = fold.apply(&frame);
        match added_approval(&reasked) {
            Block::Approval { command, reason, .. } => {
                assert_eq!(command, "File change", "the memory is dropped: {command}");
                assert!(
                    reason.contains("Please?"),
                    "the re-ask keeps only its own reason: {reason}"
                );
            }
            other => panic!("an approval card, got {other:?}"),
        }
    }

    /// The fold contributes exactly one approval surface: `step_line` over
    /// a `requestApproval` emits the card delta and never the tap — the
    /// tap is the pump's routing business, and emitting both would double
    /// every ask.
    #[test]
    fn folding_an_approval_request_emits_the_card_never_the_tap() {
        let envelope = fixture_lines("approval-default.jsonl")
            .into_iter()
            .find(|line| line.contains("item/commandExecution/requestApproval"))
            .expect("the ask on the wire");
        // The fixture records `{"_dir", "frame"}` envelopes; the live
        // `step_line` folds bare JSON-RPC frames, so the test hands it
        // the frame the envelope carries — feeding the envelope itself
        // decodes to nothing and cards nothing.
        let frame: Value = serde_json::from_str(&envelope).expect("fixture is JSON");
        let line = frame.get("frame").expect("envelope carries a frame").to_string();
        let mut fold = CodexFold::new();
        let mut events = Vec::new();
        step_line(&mut fold, &line, &mut |event| events.push(event));
        let cards = events
            .iter()
            .filter_map(|event| match event {
                ProviderEvent::Deltas { deltas, .. } => Some(deltas),
                _ => None,
            })
            .flatten()
            .filter(|delta| matches!(delta, Delta::BlockAdded { block: Block::Approval { .. }, .. }))
            .count();
        assert_eq!(cards, 1, "one ask, one card");
        assert!(
            !events.iter().any(|event| matches!(
                event,
                ProviderEvent::ApprovalRequested { .. }
            )),
            "the fold never taps: {events:?}"
        );
    }

    /// A gated execution reads pending ("Run") while open, done ("Ran")
    /// once finished, and denied ("Denied") when the approval refused it —
    /// and each terminal state settles the card the ask opened.
    #[test]
    fn gated_executions_read_pending_until_finished_or_denied() {
        fn request(item: &str) -> String {
            serde_json::json!({
                "id": 9,
                "method": "item/commandExecution/requestApproval",
                "params": {
                    "threadId": "th", "turnId": "t-1", "itemId": item,
                    "reason": "Run it?", "command": "make check", "cwd": "/tmp/work",
                },
            })
            .to_string()
        }
        fn completed(item: &str, status: &str) -> Frame {
            // The wire always carries `exitCode` on a finished execution
            // (see `approval-default.jsonl`); a completion without one is
            // not a clean finish, and the fold fails it closed to `Error`.
            let line = serde_json::json!({
                "method": "item/completed",
                "params": {
                    "threadId": "th", "turnId": "t-1",
                    "item": {"type": "commandExecution", "id": item, "command": "make check", "status": status, "exitCode": 0},
                },
            })
            .to_string();
            crate::frame::decode_line(&line).expect("synthetic completion decodes")
        }
        // Still open: the card reads pending and the approval waits.
        let mut fold = CodexFold::new();
        let frame = crate::frame::decode_line(&request("exec-1")).expect("ask decodes");
        let mut deltas = fold.apply(&frame);
        deltas.extend(fold.apply(&completed("exec-1", "inProgress")));
        let verbs: Vec<(&str, ToolStatus)> = deltas
            .iter()
            .filter_map(|delta| match delta {
                Delta::BlockAdded {
                    block: Block::ToolCall { kind: ToolKind::Shell, verb, status, .. },
                    ..
                } => Some((verb.as_str(), *status)),
                _ => None,
            })
            .collect();
        assert_eq!(verbs, [("Run", ToolStatus::Running)], "pending while open: {verbs:?}");
        assert!(
            !deltas.iter().any(|delta| matches!(
                delta,
                Delta::BlockUpdated { block: Block::Approval { .. }, .. }
            )),
            "an open execution settles nothing"
        );
        // Finished: the open card updates in place to done (never a
        // second card for the same command), and the approval settles.
        deltas.extend(fold.apply(&completed("exec-1", "completed")));
        assert!(
            deltas.iter().any(|delta| matches!(
                delta,
                Delta::BlockUpdated {
                    block: Block::ToolCall { kind: ToolKind::Shell, verb, status: ToolStatus::Success, .. },
                    ..
                } if verb == "Ran"
            )),
            "done updates the running card in place"
        );
        assert!(
            deltas.iter().any(|delta| matches!(
                delta,
                Delta::BlockUpdated { block: Block::Approval { state: ApprovalState::AllowedOnce { .. }, .. }, .. }
            )),
            "the finish settles the card to allowed"
        );
        // Declined by the person: denied verb and card, no run.
        let mut fold = CodexFold::new();
        let frame = crate::frame::decode_line(&request("exec-2")).expect("ask decodes");
        let mut deltas = fold.apply(&frame);
        fold.record_decision("exec-2", "decline");
        deltas.extend(fold.apply(&completed("exec-2", "declined")));
        assert!(
            deltas.iter().any(|delta| matches!(
                delta,
                Delta::BlockAdded {
                    block: Block::ToolCall { kind: ToolKind::Shell, verb, status: ToolStatus::Cancelled, .. },
                    ..
                } if verb == "Denied"
            )),
            "a refused execution reads denied"
        );
        assert!(
            deltas.iter().any(|delta| matches!(
                delta,
                Delta::BlockUpdated { block: Block::Approval { state: ApprovalState::Denied, .. }, .. }
            )),
            "the decline settles the card to denied"
        );
        // Declined with no press from the person (S4): an ask Codex
        // dropped reads not-run, never a denial nobody made.
        let mut fold = CodexFold::new();
        let frame = crate::frame::decode_line(&request("exec-3")).expect("ask decodes");
        let mut deltas = fold.apply(&frame);
        deltas.extend(fold.apply(&completed("exec-3", "declined")));
        assert!(
            deltas.iter().any(|delta| matches!(
                delta,
                Delta::BlockUpdated { block: Block::Approval { state: ApprovalState::Cancelled { reason: Some(reason) }, .. }, .. }
                    if reason == CODEX_WITHDREW
            )),
            "an unanswered decline settles not-run: {deltas:?}"
        );
    }

    /// docs/90 2.6 (F-062): a This session press (`acceptForSession`)
    /// settles the card as "Allowed for this session", never "Allowed
    /// once"; an Allow (`accept`) still settles allowed once. Commands and
    /// file changes alike, and a stopped turn keeps the press's face.
    #[test]
    fn accept_for_session_settles_allowed_for_this_session() {
        fn request(method: &str, item: &str) -> Frame {
            let line = serde_json::json!({
                "id": 9,
                "method": method,
                "params": {
                    "threadId": "th", "turnId": "t-1", "itemId": item,
                    "reason": "Run it?", "command": "npm --version", "cwd": "/tmp/work",
                },
            })
            .to_string();
            crate::frame::decode_line(&line).expect("ask decodes")
        }
        fn completed(item: serde_json::Value) -> Frame {
            let line = serde_json::json!({
                "method": "item/completed",
                "params": {"threadId": "th", "turnId": "t-1", "item": item},
            })
            .to_string();
            crate::frame::decode_line(&line).expect("synthetic completion decodes")
        }
        fn settled(deltas: &[Delta]) -> Vec<ApprovalState> {
            deltas
                .iter()
                .filter_map(|delta| match delta {
                    Delta::BlockUpdated { block: Block::Approval { state, .. }, .. } if *state != ApprovalState::Pending => {
                        Some(state.clone())
                    }
                    _ => None,
                })
                .collect()
        }
        let command = |item: &str| {
            serde_json::json!({"type": "commandExecution", "id": item, "command": "npm --version",
                               "status": "completed", "exitCode": 0, "durationMs": 40})
        };
        for (choice, for_session) in [("accept-for-session", true), ("accept", false)] {
            let mut fold = CodexFold::new();
            let mut deltas = fold.apply(&request("item/commandExecution/requestApproval", "exec-1"));
            fold.record_decision("exec-1", choice);
            deltas.extend(fold.apply(&completed(command("exec-1"))));
            let states = settled(&deltas);
            let want = if for_session {
                ApprovalState::AllowedForSession { exit_code: 0, duration_ms: 40 }
            } else {
                ApprovalState::AllowedOnce { exit_code: 0, duration_ms: 40 }
            };
            assert_eq!(states, [want], "{choice}: {states:?}");
        }
        // A file change pressed This session.
        let mut fold = CodexFold::new();
        let mut deltas = fold.apply(&request("item/fileChange/requestApproval", "edit-1"));
        fold.record_decision("edit-1", "accept-for-session");
        deltas.extend(fold.apply(&completed(serde_json::json!({
            "type": "fileChange", "id": "edit-1", "status": "completed",
            "changes": [{"path": "/tmp/work/a.txt", "kind": "add", "diff": "hi"}],
        }))));
        assert!(
            settled(&deltas).iter().any(|state| matches!(state, ApprovalState::AllowedForSession { .. })),
            "a file change pressed This session reads so: {deltas:?}"
        );
        // Pressed This session, then the turn stopped under the run: still
        // the press's face (failed-marked, as every stopped approved run).
        let mut fold = CodexFold::new();
        let started = crate::frame::decode_line(
            &serde_json::json!({
                "method": "turn/started",
                "params": {"threadId": "th", "turn": {"id": "t-1", "status": "inProgress", "items": []}},
            })
            .to_string(),
        )
        .expect("turn start decodes");
        let mut deltas = fold.apply(&started);
        deltas.extend(fold.apply(&request("item/commandExecution/requestApproval", "exec-2")));
        fold.record_decision("exec-2", "accept-for-session");
        let mut running = command("exec-2");
        running["status"] = "inProgress".into();
        let start_item = crate::frame::decode_line(
            &serde_json::json!({"method": "item/started", "params": {"threadId": "th", "turnId": "t-1", "item": running}})
                .to_string(),
        )
        .expect("item start decodes");
        deltas.extend(fold.apply(&start_item));
        let interrupted = crate::frame::decode_line(
            &serde_json::json!({
                "method": "turn/completed",
                "params": {"threadId": "th", "turn": {"id": "t-1", "status": "interrupted", "items": []}},
            })
            .to_string(),
        )
        .expect("turn end decodes");
        deltas.extend(fold.apply(&interrupted));
        assert!(
            settled(&deltas).iter().any(|state| matches!(state, ApprovalState::AllowedForSession { exit_code: 1, .. })),
            "a stopped run pressed This session keeps its face: {:?}",
            settled(&deltas)
        );
        // docs/90 2.11: and its command card never reads "Denied".
        let last_tool = deltas.iter().rev().find_map(|delta| match delta {
            Delta::BlockUpdated { block: Block::ToolCall { status, verb, .. }, .. } => Some((*status, verb.clone())),
            _ => None,
        });
        assert!(
            matches!(&last_tool, Some((ToolStatus::Error, verb)) if verb != "Denied"),
            "an allowed run the turn stopped is failed-marked, not denied: {last_tool:?}"
        );
    }

    /// A synthetic Codex frame for the docs/90 2.11 tests.
    fn frame_of(value: serde_json::Value) -> Frame {
        crate::frame::decode_line(&value.to_string()).expect("synthetic frame decodes")
    }

    /// The choice ids on the one approval card `deltas` added.
    fn card_choice_ids(deltas: &[Delta]) -> Vec<String> {
        match added_approval(deltas) {
            Block::Approval { choices, .. } => choices.into_iter().map(|choice| choice.id).collect(),
            other => panic!("an approval card, got {other:?}"),
        }
    }

    /// docs/90 2.11 (F-110, rule 13): "This session" is offered where Codex
    /// takes it. A plain command ask takes `acceptForSession` although its
    /// `availableDecisions` never lists it (probed twice: 2.6's control run
    /// and 2.11's G0 — the list omits `decline` too, and both are honoured),
    /// so its card keeps Once · This session · Deny. Any other kind of ask
    /// (`writeStdin`, `humanCommand`, which the schema says takes only
    /// accept, decline and cancel, or a kind not known yet) offers it only
    /// when the request lists it.
    #[test]
    fn a_codex_card_offers_only_what_the_request_accepts() {
        let ask = |kind: Option<&str>, available: serde_json::Value| {
            let mut params = serde_json::json!({
                "threadId": "th", "turnId": "t-1", "itemId": "exec-1",
                "command": "npm --version", "cwd": "/tmp/work", "availableDecisions": available,
            });
            if let Some(kind) = kind {
                params["kind"] = kind.into();
            }
            CodexFold::new().apply(&frame_of(serde_json::json!({
                "id": 7, "method": "item/commandExecution/requestApproval", "params": params,
            })))
        };
        let untrusted = serde_json::json!(["accept", {"acceptWithExecpolicyAmendment": {"execpolicy_amendment": ["npm", "--version"]}}, "cancel"]);
        let with_session = ["accept", "accept-for-session", "decline"];
        let without = ["accept", "decline"];
        assert_eq!(card_choice_ids(&ask(None, untrusted.clone())), with_session, "a plain command takes This session off the list");
        assert_eq!(card_choice_ids(&ask(Some("command"), untrusted.clone())), with_session);
        assert_eq!(card_choice_ids(&ask(None, serde_json::Value::Null)), with_session, "an older server lists nothing");
        assert_eq!(card_choice_ids(&ask(Some("writeStdin"), untrusted.clone())), without, "not listed, not offered");
        assert_eq!(card_choice_ids(&ask(Some("humanCommand"), serde_json::json!(["accept", "decline", "cancel"]))), without);
        assert_eq!(card_choice_ids(&ask(Some("somethingNew"), serde_json::Value::Null)), without);
        assert_eq!(
            card_choice_ids(&ask(Some("writeStdin"), serde_json::json!(["accept", "acceptForSession", "cancel"]))),
            with_session,
            "listed, offered"
        );
    }

    /// docs/90 2.11 (F-110): a press that reached Codex settles the card at
    /// once — its buttons go — rather than when the item ends, which in
    /// code mode can be long after (the H1 rollout: a pressed command's
    /// completion came 44 s later, when its sibling's ask was answered, and
    /// a second press on the still-live card read "Codex withdrew it"). An
    /// allow reads Approving until the run ends; a deny is Denied at once;
    /// an allowed ask whose item never completes settles with its turn.
    #[test]
    fn a_pressed_choice_settles_the_card_at_once() {
        let ask = |item: &str| {
            frame_of(serde_json::json!({
                "id": 7, "method": "item/commandExecution/requestApproval",
                "params": {"threadId": "th", "turnId": "t-1", "itemId": item, "command": "cat notes.md", "cwd": "/tmp/work"},
            }))
        };
        let completed = |item: &str, status: &str| {
            frame_of(serde_json::json!({
                "method": "item/completed",
                "params": {"threadId": "th", "turnId": "t-1", "item": {
                    "type": "commandExecution", "id": item, "command": "cat notes.md",
                    "status": status, "exitCode": 0, "durationMs": 12}},
            }))
        };
        let states = |deltas: &[Delta]| -> Vec<ApprovalState> {
            deltas
                .iter()
                .filter_map(|delta| match delta {
                    Delta::BlockUpdated { block: Block::Approval { state, .. }, .. } => Some(state.clone()),
                    _ => None,
                })
                .collect()
        };
        let mut fold = CodexFold::new();
        fold.apply(&frame_of(serde_json::json!({
            "method": "turn/started",
            "params": {"threadId": "th", "turn": {"id": "t-1", "status": "inProgress", "items": []}},
        })));
        // This session: Approving now, "Allowed for this session" at the end.
        fold.apply(&ask("exec-1"));
        fold.record_decision("exec-1", "accept-for-session");
        let pressed = fold.decided("exec-1", "accept-for-session");
        assert_eq!(states(&pressed), [ApprovalState::Approving], "the press settles the card's buttons at once");
        let done = fold.apply(&completed("exec-1", "completed"));
        assert_eq!(states(&done), [ApprovalState::AllowedForSession { exit_code: 0, duration_ms: 12 }]);
        // Deny: Denied at once; the declined completion moves nothing.
        fold.apply(&ask("exec-2"));
        fold.record_decision("exec-2", "decline");
        assert_eq!(states(&fold.decided("exec-2", "decline")), [ApprovalState::Denied]);
        assert_eq!(states(&fold.apply(&completed("exec-2", "declined"))), Vec::<ApprovalState>::new());
        // Once, and the item never completes: the turn's end settles it,
        // never a spinner left behind.
        fold.apply(&ask("exec-3"));
        fold.record_decision("exec-3", "accept");
        assert_eq!(states(&fold.decided("exec-3", "accept")), [ApprovalState::Approving]);
        let end = fold.apply(&frame_of(serde_json::json!({
            "method": "turn/completed",
            "params": {"threadId": "th", "turn": {"id": "t-1", "status": "completed", "items": []}},
        })));
        let ended = states(&end);
        assert!(
            ended.iter().any(|state| matches!(state, ApprovalState::AllowedOnce { .. })),
            "the turn's end settles an allowed card whose item never ended: {ended:?}"
        );
        assert!(!fold.builder.approval_open("exec-3"), "nothing left open");
    }

    /// docs/90 2.11 (F-110, S0): Codex takes one turn's answers in the
    /// order it asked (probed: a later code-mode command answered first ran
    /// only when the earlier one was answered; live, two cards pressed Once
    /// behind an unseen first ask never ran). So one ask is up at a time: the
    /// next is carded once the one before is answered, and a turn's end
    /// cards whatever is still held.
    #[test]
    fn codex_asks_come_up_one_at_a_time_in_the_order_codex_takes_them() {
        let ask = |rid: u64, item: &str| {
            frame_of(serde_json::json!({
                "id": rid, "method": "item/commandExecution/requestApproval",
                "params": {"threadId": "th", "turnId": "t-1", "itemId": item, "command": format!("run {item}"), "cwd": "/w"},
            }))
        };
        let carded = |deltas: &[Delta]| -> Vec<String> {
            deltas
                .iter()
                .filter_map(|delta| match delta {
                    Delta::BlockAdded { block: Block::Approval { id, .. }, .. } => Some(id.clone()),
                    _ => None,
                })
                .collect()
        };
        let mut fold = CodexFold::new();
        fold.apply(&frame_of(serde_json::json!({
            "method": "turn/started",
            "params": {"threadId": "th", "turn": {"id": "t-1", "status": "inProgress", "items": []}},
        })));
        let mut up = carded(&fold.apply(&ask(0, "exec-a")));
        up.extend(carded(&fold.apply(&ask(1, "exec-b"))));
        up.extend(carded(&fold.apply(&ask(2, "exec-c"))));
        assert_eq!(up, ["exec-a"], "only the ask Codex takes first is up");
        fold.record_decision("exec-a", "accept");
        assert_eq!(carded(&fold.decided("exec-a", "accept")), ["exec-b"], "answering it brings the next");
        fold.record_decision("exec-b", "decline");
        assert_eq!(carded(&fold.decided("exec-b", "decline")), ["exec-c"]);
        // A turn that ends with asks still held cards them, so the stop
        // settles them like any open card.
        let mut fold = CodexFold::new();
        fold.apply(&ask(0, "exec-a"));
        fold.apply(&ask(1, "exec-b"));
        let end = fold.apply(&frame_of(serde_json::json!({
            "method": "turn/completed",
            "params": {"threadId": "th", "turn": {"id": "t-1", "status": "interrupted", "items": []}},
        })));
        assert_eq!(carded(&end), ["exec-b"], "the held ask is carded at the turn's end");
    }

    /// docs/90 2.11b: the frames of session `01a22dd6…` (live, bundle
    /// 37c8dc3f), in order. A Codex lead in Ask spawns a native subagent
    /// (thread `S`); the subagent's file change asks; the lead interrupts
    /// the subagent, Codex settles that ask itself
    /// (`serverRequest/resolved`, no answer); the lead's own asks follow.
    /// Then: the subagent's turn never stands in for the lead's (no start
    /// or finish of its own — the app read the lead idle while its turn ran
    /// and the person's next message became a new turn, the later card
    /// landing out of sight above it); the withdrawn ask reads "Not run —
    /// Codex withdrew it" and holds nothing; each lead ask comes up.
    #[test]
    fn a_subagents_turn_and_withdrawn_ask_never_hide_the_leads_asks() {
        let f = |v: serde_json::Value| frame_of(v);
        let started = |thread: &str, turn: &str| f(serde_json::json!({"method": "turn/started", "params": {"threadId": thread, "turn": {"id": turn, "status": "inProgress", "items": []}}}));
        let completed = |thread: &str, turn: &str| f(serde_json::json!({"method": "turn/completed", "params": {"threadId": thread, "turn": {"id": turn, "status": "interrupted", "items": []}}}));
        let cmd = |rid: u64, thread: &str, turn: &str, item: &str| f(serde_json::json!({"id": rid, "method": "item/commandExecution/requestApproval", "params": {"threadId": thread, "turnId": turn, "itemId": item, "command": "x", "cwd": "/w"}}));
        let patch = |rid: u64, thread: &str, turn: &str, item: &str| f(serde_json::json!({"id": rid, "method": "item/fileChange/requestApproval", "params": {"threadId": thread, "turnId": turn, "itemId": item}}));
        let tool = |rid: u64, thread: &str, turn: &str| f(serde_json::json!({"id": rid, "method": "mcpServer/elicitation/request", "params": {"threadId": thread, "turnId": turn, "serverName": "baaz", "mode": "form", "message": "Allow the baaz MCP server to run tool \"task_stop\"?", "_meta": {"codex_approval_kind": "mcp_tool_call", "tool_name": "task_stop"}, "requestedSchema": {"type": "object", "properties": {}}}}));
        let resolved = |thread: &str, rid: u64| f(serde_json::json!({"method": "serverRequest/resolved", "params": {"threadId": thread, "requestId": rid}}));
        let carded = |deltas: &[Delta]| -> Vec<(String, String)> {
            deltas.iter().filter_map(|delta| match delta {
                Delta::BlockAdded { turn_id, block: Block::Approval { id, .. }, .. } => Some((turn_id.clone(), id.clone())),
                _ => None,
            }).collect()
        };
        let lifecycle = |deltas: &[Delta]| -> Vec<String> {
            deltas.iter().filter_map(|delta| match delta {
                Delta::TurnStarted { turn: Turn::Assistant { id, .. } } => Some(format!("start {id}")),
                Delta::TurnFinished { turn_id, .. } => Some(format!("finish {turn_id}")),
                _ => None,
            }).collect()
        };
        let card_state = |deltas: &[Delta], want: &str| -> Option<ApprovalState> {
            deltas.iter().rev().find_map(|delta| match delta {
                Delta::BlockUpdated { block: Block::Approval { id, state, .. }, .. } if id == want => Some(state.clone()),
                _ => None,
            })
        };
        let mut fold = CodexFold::new();
        fold.set_root_thread("L");
        let mut all = fold.apply(&started("L", "T"));
        all.extend(fold.apply(&cmd(0, "L", "T", "e0")));
        fold.record_decision("e0", "accept");
        all.extend(fold.decided("e0", "accept"));
        // The subagent: its own thread and turn.
        let sub_start = fold.apply(&started("S", "ST"));
        assert_eq!(lifecycle(&sub_start), Vec::<String>::new(), "a subagent's turn is not a turn of the session");
        // A lead ask and a subagent ask at once: neither waits on the other.
        let mut both = fold.apply(&cmd(2, "L", "T", "e2"));
        both.extend(fold.apply(&patch(3, "S", "ST", "e3")));
        assert_eq!(carded(&both), [("T".to_owned(), "e2".to_owned()), ("T".to_owned(), "e3".to_owned())], "one thread never holds another's ask; the subagent's lands in the lead's turn");
        fold.record_decision("e2", "accept");
        all.extend(fold.decided("e2", "accept"));
        // The lead stops the subagent: Codex settles its ask unanswered.
        let mut stop = fold.apply(&completed("S", "ST"));
        stop.extend(fold.apply(&resolved("S", 3)));
        assert_eq!(lifecycle(&stop), Vec::<String>::new(), "the subagent's end does not end the lead's turn");
        assert_eq!(card_state(&stop, "e3"), Some(ApprovalState::Cancelled { reason: Some("Codex withdrew it".to_owned()) }));
        // The lead's later asks come up, in its turn.
        assert_eq!(carded(&fold.apply(&tool(4, "L", "T"))), [("T".to_owned(), "mcp-elicitation-4".to_owned())]);
        fold.record_decision("mcp-elicitation-4", "accept");
        fold.decided("mcp-elicitation-4", "accept");
        assert_eq!(carded(&fold.apply(&cmd(5, "L", "T", "e5"))), [("T".to_owned(), "e5".to_owned())]);
        fold.record_decision("e5", "decline");
        fold.decided("e5", "decline");
        assert_eq!(carded(&fold.apply(&tool(6, "L", "T"))), [("T".to_owned(), "mcp-elicitation-6".to_owned())]);
        // An answered ask holds nothing: resolving it after the press moves no card.
        assert_eq!(card_state(&fold.apply(&resolved("L", 5)), "e5"), None);
    }

    /// docs/90 5.14 (F-131's Codex side): the task a lead hands its native
    /// `spawn_agent` subagent echoes as that subagent thread's
    /// `userMessage`. It is not the person's words: no bubble, and the
    /// lead's turn neither finishes nor restarts around it. The lead
    /// thread's own echo still bubbles.
    #[test]
    fn a_subagents_task_echo_is_no_bubble_and_no_turn_boundary() {
        let f = |v: serde_json::Value| frame_of(v);
        let started = |thread: &str, turn: &str| f(serde_json::json!({"method": "turn/started", "params": {"threadId": thread, "turn": {"id": turn, "status": "inProgress", "items": []}}}));
        let echo = |thread: &str, turn: &str, item: &str, text: &str| f(serde_json::json!({"method": "item/completed", "params": {"threadId": thread, "turnId": turn, "item": {"type": "userMessage", "id": item, "clientId": null, "content": [{"type": "text", "text": text, "text_elements": []}]}}}));
        let bubbles = |deltas: &[Delta]| -> Vec<String> {
            deltas.iter().filter_map(|delta| match delta {
                Delta::TurnStarted { turn: Turn::User { text, .. } } => Some(text.clone()),
                _ => None,
            }).collect()
        };
        let finishes = |deltas: &[Delta]| deltas.iter().filter(|delta| matches!(delta, Delta::TurnFinished { .. })).count();
        let mut fold = CodexFold::new();
        fold.set_root_thread("L");
        let mut lead = fold.apply(&started("L", "T"));
        lead.extend(fold.apply(&echo("L", "T", "u-lead", "review src, tests and scripts with subagents")));
        assert_eq!(bubbles(&lead), ["review src, tests and scripts with subagents"], "the person's own echo bubbles");
        let mut sub = fold.apply(&started("S", "ST"));
        sub.extend(fold.apply(&echo("S", "ST", "u-sub", "You are reviewing the src/ folder")));
        assert_eq!(bubbles(&sub), Vec::<String>::new(), "the subagent's task is not the person's bubble");
        assert_eq!(finishes(&sub), 0, "the lead's turn runs on");
    }

    /// docs/90 7.2 (F-111, U6 on Codex): "run 3 subagents in parallel …
    /// then combine". The lead's `spawnAgent` call names three child
    /// threads; each child's words and commands land in its own card under
    /// the lead's turn (named by its task), not as answers of their own;
    /// a child no spawn item named still gets a card (named by its task);
    /// each card ends with its child; the lead's combined answer is the
    /// turn's last block; a child's command ask still cards in the lead's
    /// turn and its end settles it. Stopping the lead stops a card still
    /// running.
    #[test]
    fn codex_subagents_nest_under_the_leads_turn_and_its_answer_comes_last() {
        let f = |v: serde_json::Value| frame_of(v);
        let started = |thread: &str, turn: &str| f(serde_json::json!({"method": "turn/started", "params": {"threadId": thread, "turn": {"id": turn, "status": "inProgress", "items": []}}}));
        let completed = |thread: &str, turn: &str, status: &str| f(serde_json::json!({"method": "turn/completed", "params": {"threadId": thread, "turn": {"id": turn, "status": status, "items": []}}}));
        let item = |thread: &str, turn: &str, item: serde_json::Value| f(serde_json::json!({"method": "item/completed", "params": {"threadId": thread, "turnId": turn, "item": item}}));
        let say = |id: &str, text: &str| serde_json::json!({"type": "agentMessage", "id": id, "text": text, "phase": "final_answer"});
        let run = |id: &str| serde_json::json!({"type": "commandExecution", "id": id, "command": "ls", "status": "completed", "exitCode": 0, "aggregatedOutput": "", "durationMs": 3});
        let task = |id: &str, text: &str| serde_json::json!({"type": "userMessage", "id": id, "clientId": null, "content": [{"type": "text", "text": text, "text_elements": []}]});
        let mut fold = CodexFold::new();
        fold.set_root_thread("L");
        fold.apply(&started("L", "T"));
        fold.apply(&item("L", "T", task("u-lead", "run 3 subagents in parallel to review src, tests and scripts")));
        fold.apply(&item("L", "T", serde_json::json!({
            "type": "collabAgentToolCall", "id": "call_spawn", "tool": "spawnAgent", "status": "completed",
            "senderThreadId": "L", "receiverThreadIds": ["A", "B"], "prompt": "Review the src/ folder\nReport issues", "model": "gpt-mini",
            "reasoningEffort": null, "agentsStates": {},
        })));
        for (thread, turn) in [("A", "TA"), ("B", "TB"), ("C", "TC")] {
            fold.apply(&started(thread, turn));
            fold.apply(&item(thread, turn, task(&format!("u-{thread}"), &format!("Review the {thread} folder"))));
        }
        // B's command asks: the card is in the lead's turn.
        let ask = fold.apply(&f(serde_json::json!({"id": 7, "method": "item/commandExecution/requestApproval", "params": {"threadId": "B", "turnId": "TB", "itemId": "eB", "command": "ls", "cwd": "/w"}})));
        assert!(ask.iter().any(|delta| matches!(delta, Delta::BlockAdded { turn_id, block: Block::Approval { id, .. }, .. } if turn_id == "T" && id == "eB")), "a child's ask cards in the lead's turn");
        fold.record_decision("eB", "accept");
        fold.decided("eB", "accept");
        for (thread, turn) in [("A", "TA"), ("B", "TB"), ("C", "TC")] {
            fold.apply(&item(thread, turn, run(&format!("e{thread}"))));
            fold.apply(&item(thread, turn, say(&format!("m-{thread}"), &format!("{thread}: two issues"))));
            fold.apply(&completed(thread, turn, "completed"));
        }
        fold.apply(&item("L", "T", serde_json::json!({"type": "collabAgentToolCall", "id": "call_wait", "tool": "wait", "status": "completed", "senderThreadId": "L", "receiverThreadIds": ["A", "B", "C"], "prompt": null, "model": null, "agentsStates": {}})));
        fold.apply(&item("L", "T", say("m-lead", "Combined: six issues")));
        fold.apply(&completed("L", "T", "completed"));
        let session = fold.builder.session();
        let turns: Vec<&Turn> = session.turns.iter().collect();
        assert_eq!(turns.iter().filter(|turn| matches!(turn, Turn::Assistant { .. })).count(), 1, "one assistant turn: the lead's");
        assert_eq!(turns.iter().filter(|turn| matches!(turn, Turn::User { .. })).count(), 1, "one bubble: the person's");
        let Some(Turn::Assistant { blocks, .. }) = session.turn("T") else { panic!("the lead's turn") };
        let cards: Vec<(String, ToolStatus, Vec<String>)> = blocks
            .iter()
            .filter_map(|block| match block {
                Block::ToolCall { kind: ToolKind::SubAgent, target, status, body: ToolBody::SubAgent { turns }, .. } => {
                    let inner = turns
                        .iter()
                        .flat_map(|turn| match turn {
                            Turn::Assistant { blocks, .. } => blocks.clone(),
                            _ => Vec::new(),
                        })
                        .map(|block| match block {
                            Block::Text { text, .. } => text,
                            Block::ToolCall { verb, .. } => format!("tool {verb}"),
                            other => format!("{other:?}"),
                        })
                        .collect();
                    Some((target.clone(), *status, inner))
                }
                _ => None,
            })
            .collect();
        let work = |thread: &str| vec!["tool Ran".to_owned(), format!("{thread}: two issues")];
        assert_eq!(
            cards,
            [
                ("Review the src/ folder · gpt-mini".to_owned(), ToolStatus::Success, work("A")),
                ("Review the src/ folder · gpt-mini".to_owned(), ToolStatus::Success, work("B")),
                ("Review the C folder".to_owned(), ToolStatus::Success, work("C")),
            ],
            "a card per child, its command and words inside"
        );
        assert!(matches!(blocks.last(), Some(Block::Text { text, .. }) if text == "Combined: six issues"), "the lead's answer is last: {:?}", blocks.last());
        assert!(!blocks.iter().any(|block| matches!(block, Block::Text { text, .. } if text.contains("two issues"))), "no child's words are the lead's");
        assert!(blocks.iter().any(|block| matches!(block, Block::Approval { id, state: ApprovalState::AllowedOnce { .. }, .. } if id == "eB")), "the child's command settled its ask");
        assert!(blocks.iter().any(|block| matches!(block, Block::Generic { kind, .. } if kind == "Waited for subagents")));
        // A stopped lead stops a card still running.
        let mut fold = CodexFold::new();
        fold.set_root_thread("L");
        fold.apply(&started("L", "T2"));
        fold.apply(&started("D", "TD"));
        let stop = fold.apply(&completed("L", "T2", "interrupted"));
        assert!(stop.iter().any(|delta| matches!(delta, Delta::BlockUpdated { block: Block::ToolCall { kind: ToolKind::SubAgent, status: ToolStatus::Cancelled, .. }, .. })), "the running card stops with the lead");
    }

    /// docs/90 7.7 (F-016): a web search draws "Search the web · <query>"
    /// running from `item/started` and "Searched the web" when it ends —
    /// one card, never an empty "other"; a kind this build does not know
    /// keeps its own name and best words, also from its start; a search the
    /// turn's end leaves open stops spinning.
    #[test]
    fn codex_work_shows_from_its_start_and_a_web_search_reads_in_words() {
        let f = |v: serde_json::Value| frame_of(v);
        let item = |method: &str, item: serde_json::Value| f(serde_json::json!({"method": method, "params": {"threadId": "th", "turnId": "t-1", "item": item}}));
        let cards = |deltas: &[Delta]| -> Vec<(bool, String, String, String)> {
            deltas
                .iter()
                .filter_map(|delta| {
                    let (added, block) = match delta {
                        Delta::BlockAdded { block, .. } => (true, block),
                        Delta::BlockUpdated { block, .. } => (false, block),
                        _ => return None,
                    };
                    match block {
                        Block::ToolCall { verb, target, status, .. } => Some((added, verb.clone(), target.clone(), format!("{status:?}"))),
                        Block::Generic { kind, status, text } => Some((added, kind.clone(), text.clone(), status.clone())),
                        _ => None,
                    }
                })
                .collect()
        };
        let mut fold = CodexFold::new();
        fold.set_root_thread("th");
        fold.apply(&f(serde_json::json!({"method": "turn/started", "params": {"threadId": "th", "turn": {"id": "t-1", "status": "inProgress", "items": []}}})));
        let search = serde_json::json!({"type": "webSearch", "id": "ws_1", "query": "calm interface design"});
        let started = cards(&fold.apply(&item("item/started", search.clone())));
        assert_eq!(started, [(true, "Search the web".to_owned(), "calm interface design".to_owned(), "Running".to_owned())]);
        let done = cards(&fold.apply(&item("item/completed", search)));
        assert_eq!(done, [(false, "Searched the web".to_owned(), "calm interface design".to_owned(), "Success".to_owned())], "the same card, settled");
        let novel = serde_json::json!({"type": "someNewKind", "id": "ig_1", "status": "inProgress", "prompt": "a calm landscape"});
        let started = cards(&fold.apply(&item("item/started", novel)));
        assert_eq!(started, [(true, "someNewKind".to_owned(), "a calm landscape".to_owned(), "inProgress".to_owned())], "its own name and words, never \"other\"");
        let finished = cards(&fold.apply(&item("item/completed", serde_json::json!({"type": "someNewKind", "id": "ig_1", "status": "completed", "prompt": "a calm landscape"}))));
        assert_eq!(finished, [(false, "someNewKind".to_owned(), "a calm landscape".to_owned(), "completed".to_owned())]);
        // An action-only search (no top-level query) still names what it searched.
        let by_action = serde_json::json!({"type": "webSearch", "id": "ws_2", "query": "", "action": {"type": "search", "query": "gpui list virtualization"}});
        assert_eq!(cards(&fold.apply(&item("item/started", by_action)))[0].2, "gpui list virtualization");
        let end = fold.apply(&f(serde_json::json!({"method": "turn/completed", "params": {"threadId": "th", "turn": {"id": "t-1", "status": "completed", "items": []}}})));
        assert!(
            end.iter().any(|delta| matches!(delta, Delta::BlockUpdated { block: Block::ToolCall { id, status, .. }, .. } if id == "ws_2" && *status != ToolStatus::Running)),
            "a search the turn's end leaves open stops spinning"
        );
    }

    /// A picture Codex makes is a card with the picture in it, and one it
    /// looks at is a read by its path: both were rows named by their wire
    /// type, "imageGeneration completed" (seen live 2026-12-03).
    #[test]
    fn a_picture_codex_makes_is_shown_and_one_it_looks_at_is_a_read() {
        let mut fold = CodexFold::new();
        fold.apply(&frame_of(serde_json::json!({"method": "turn/started", "params": {"threadId": "th", "turn": {"id": "t-1", "status": "inProgress", "items": []}}})));
        let mut run = |method: &str, item: serde_json::Value| {
            let deltas = fold.apply(&frame_of(serde_json::json!({"method": method, "params": {"threadId": "th", "turnId": "t-1", "item": item}})));
            deltas
                .iter()
                .find_map(|delta| match delta {
                    Delta::BlockAdded { block: Block::ToolCall { kind, verb, target, status, body, .. }, .. }
                    | Delta::BlockUpdated { block: Block::ToolCall { kind, verb, target, status, body, .. }, .. } => Some((kind.clone(), verb.clone(), target.clone(), *status, body.clone())),
                    _ => None,
                })
                .expect("a card")
        };
        let started = run("item/started", serde_json::json!({"type": "imageGeneration", "id": "ig", "status": "in_progress", "result": ""}));
        assert_eq!((started.1.as_str(), started.3), ("Make a picture", ToolStatus::Running));
        let made = run("item/completed", serde_json::json!({"type": "imageGeneration", "id": "ig", "status": "completed", "result": "iVBOR", "savedPath": "/g/pot.png", "failure": null}));
        assert_eq!((made.0, made.1.as_str(), made.2.as_str(), made.3), (ToolKind::Browser, "Made a picture", "pot.png", ToolStatus::Success));
        assert_eq!(made.4, ToolBody::Browser { action: String::new(), screenshot: Some("/g/pot.png".to_owned()), caption: None });
        let failed = run("item/completed", serde_json::json!({"type": "imageGeneration", "id": "ig2", "status": "failed", "result": "", "failure": {"message": "refused"}}));
        assert_eq!((failed.2.as_str(), failed.3), ("refused", ToolStatus::Error));
        let seen = run("item/completed", serde_json::json!({"type": "imageView", "id": "iv", "path": "/w/poster.png"}));
        assert_eq!((seen.0, seen.1.as_str(), seen.2.as_str(), seen.3), (ToolKind::Read, "Looked at", "/w/poster.png", ToolStatus::Success));
    }

    /// docs/90 7.9 (F-067): Baaz's own `browser_screenshot` on Codex folds
    /// into the same Browser card — running from `item/started`, then the
    /// kept picture in it, named by its file — never an MCP row.
    #[test]
    fn a_baaz_screenshot_is_a_browser_card_with_the_picture() {
        let item = |method: &str, status: &str, result: serde_json::Value| {
            frame_of(serde_json::json!({"method": method, "params": {"threadId": "th", "turnId": "t-1", "item": {
                "type": "mcpToolCall", "id": "call_shot", "server": "baaz", "tool": "browser_screenshot", "status": status,
                "arguments": {}, "result": result, "error": null, "durationMs": 420,
            }}}))
        };
        let text = format!("{}/state/agent-shots/s/shot-02.png. {}", mcp_bridge::browser::SCREENSHOT_SAVED, mcp_bridge::browser::SCREENSHOT_SHOWN);
        let mut fold = CodexFold::new();
        fold.apply(&frame_of(serde_json::json!({"method": "turn/started", "params": {"threadId": "th", "turn": {"id": "t-1", "status": "inProgress", "items": []}}})));
        let mut deltas = fold.apply(&item("item/started", "inProgress", serde_json::Value::Null));
        deltas.extend(fold.apply(&item("item/completed", "completed", serde_json::json!({"content": [
            {"type": "image", "data": "iVBORw0KGgo=", "mimeType": "image/png"},
            {"type": "text", "text": text},
        ]}))));
        let cards: Vec<(bool, String, String, ToolStatus, ToolBody)> = deltas
            .iter()
            .filter_map(|delta| match delta {
                Delta::BlockAdded { block: Block::ToolCall { kind: ToolKind::Browser, verb, target, status, body, .. }, .. } => Some((true, verb.clone(), target.clone(), *status, body.clone())),
                Delta::BlockUpdated { block: Block::ToolCall { kind: ToolKind::Browser, verb, target, status, body, .. }, .. } => Some((false, verb.clone(), target.clone(), *status, body.clone())),
                Delta::BlockAdded { block: Block::Generic { kind, .. }, .. } => panic!("a Browser card, not a {kind} row"),
                _ => None,
            })
            .collect();
        assert_eq!(cards.iter().filter(|card| card.0).count(), 1, "one card: {cards:?}");
        assert_eq!((cards[0].1.as_str(), cards[0].3), ("Take a screenshot", ToolStatus::Running));
        let last = cards.last().expect("settled");
        assert_eq!((last.1.as_str(), last.2.as_str(), last.3), ("Took a screenshot", "shot-02.png", ToolStatus::Success));
        assert_eq!(last.4, ToolBody::Browser { action: String::new(), screenshot: Some("/state/agent-shots/s/shot-02.png".to_owned()), caption: None });
    }

    /// docs/90 2.11b: a held ask Codex withdraws before its turn comes is
    /// carded settled ("Not run — Codex withdrew it"), and the ask behind
    /// it comes up; one Codex withdraws while it is up stops holding the
    /// next.
    #[test]
    fn an_ask_codex_withdraws_stops_holding_the_next() {
        let ask = |rid: u64, item: &str| {
            frame_of(serde_json::json!({"id": rid, "method": "item/commandExecution/requestApproval",
                "params": {"threadId": "L", "turnId": "T", "itemId": item, "command": "x", "cwd": "/w"}}))
        };
        let resolved = |rid: u64| frame_of(serde_json::json!({"method": "serverRequest/resolved", "params": {"threadId": "L", "requestId": rid}}));
        let added = |deltas: &[Delta]| -> Vec<String> {
            deltas.iter().filter_map(|delta| match delta {
                Delta::BlockAdded { block: Block::Approval { id, .. }, .. } => Some(id.clone()),
                _ => None,
            }).collect()
        };
        let mut fold = CodexFold::new();
        fold.apply(&ask(0, "a"));
        fold.apply(&ask(1, "b"));
        fold.apply(&ask(2, "c"));
        assert_eq!(added(&fold.apply(&resolved(0))), ["b"], "the withdrawn first ask lets the next come up");
        // "c" is held; Codex withdraws it: it is carded as settled.
        let gone = fold.apply(&resolved(2));
        assert_eq!(added(&gone), ["c"]);
        assert!(gone.iter().any(|delta| matches!(delta, Delta::BlockUpdated { block: Block::Approval { id, state: ApprovalState::Cancelled { .. }, .. }, .. } if id == "c")));
        assert!(fold.awaiting.iter().any(|(_, id)| id == "b") && !fold.awaiting.iter().any(|(_, id)| id == "c"));
    }

    /// B5: a `commandExecution` `item/started` opens the command's
    /// running shell card (live pill) right away, and the completion
    /// updates that same card in place — one card per command, running
    /// in between. A re-delivered start cards nothing twice.
    #[test]
    fn started_command_cards_running_then_completes_in_place() {
        fn started(item: &str) -> Frame {
            let line = serde_json::json!({
                "method": "item/started",
                "params": {
                    "threadId": "th", "turnId": "t-9",
                    "item": {"type": "commandExecution", "id": item, "command": "make check", "status": "inProgress"},
                },
            })
            .to_string();
            crate::frame::decode_line(&line).expect("synthetic start decodes")
        }
        fn completed(item: &str) -> Frame {
            let line = serde_json::json!({
                "method": "item/completed",
                "params": {
                    "threadId": "th", "turnId": "t-9",
                    "item": {"type": "commandExecution", "id": item, "command": "make check", "status": "completed", "exitCode": 0, "aggregatedOutput": "ok\n"},
                },
            })
            .to_string();
            crate::frame::decode_line(&line).expect("synthetic completion decodes")
        }
        fn shell_cards(deltas: &[Delta]) -> Vec<(String, ToolStatus, bool)> {
            deltas
                .iter()
                .filter_map(|delta| match delta {
                    Delta::BlockAdded {
                        block:
                            Block::ToolCall {
                                kind: ToolKind::Shell,
                                verb,
                                status,
                                body: ToolBody::Shell { live, .. },
                                ..
                            },
                        ..
                    } => Some((verb.clone(), *status, *live)),
                    _ => None,
                })
                .collect()
        }
        let mut fold = CodexFold::new();
        let mut deltas = fold.apply(&started("exec-9"));
        assert_eq!(
            shell_cards(&deltas),
            [("Run".to_owned(), ToolStatus::Running, true)],
            "the start opens one live running card: {deltas:?}"
        );
        // A re-delivered start cards nothing twice.
        deltas.extend(fold.apply(&started("exec-9")));
        assert_eq!(shell_cards(&deltas).len(), 1, "one command, one card: {deltas:?}");
        // The completion updates that card in place — no second card.
        deltas.extend(fold.apply(&completed("exec-9")));
        assert_eq!(shell_cards(&deltas).len(), 1, "the finish adds no card: {deltas:?}");
        assert!(
            deltas.iter().any(|delta| matches!(
                delta,
                Delta::BlockUpdated {
                    block:
                        Block::ToolCall {
                            kind: ToolKind::Shell,
                            verb,
                            status: ToolStatus::Success,
                            body: ToolBody::Shell { live: false, .. },
                            ..
                        },
                    ..
                } if verb == "Ran"
            )),
            "the finish updates the running card to done: {deltas:?}"
        );
    }

    /// B5fix2: `started` then `turn/completed` interrupted settles the
    /// still-running card in place (cancelled, pill off) and drops the map
    /// entry — no card spins forever, nothing leaks.
    #[test]
    fn interrupted_turn_settles_running_commands_and_clears_the_map() {
        fn started(turn: &str, item: &str) -> Frame {
            let line = serde_json::json!({
                "method": "item/started",
                "params": {
                    "threadId": "th", "turnId": turn,
                    "item": {"type": "commandExecution", "id": item, "command": "make check", "status": "inProgress"},
                },
            })
            .to_string();
            crate::frame::decode_line(&line).expect("synthetic start decodes")
        }
        fn finished(turn: &str, status: &str) -> Frame {
            let line = serde_json::json!({
                "method": "turn/completed",
                "params": {
                    "threadId": "th",
                    "turn": {"id": turn, "status": status, "durationMs": 5},
                },
            })
            .to_string();
            crate::frame::decode_line(&line).expect("synthetic turn end decodes")
        }
        let mut fold = CodexFold::new();
        let mut deltas = fold.apply(&started("t-1", "exec-1"));
        assert_eq!(fold.builder.running_tools("t-1").len(), 1, "the start records the live card");
        deltas.extend(fold.apply(&finished("t-1", "interrupted")));
        assert!(
            fold.builder.running_tools("t-1").is_empty(),
            "the interrupted turn drops the live entry"
        );
        let added = deltas
            .iter()
            .filter(|delta| matches!(
                delta,
                Delta::BlockAdded { block: Block::ToolCall { kind: ToolKind::Shell, .. }, .. }
            ))
            .count();
        assert_eq!(added, 1, "one command, one card: {deltas:?}");
        assert!(
            deltas.iter().any(|delta| matches!(
                delta,
                Delta::BlockUpdated {
                    block:
                        Block::ToolCall {
                            kind: ToolKind::Shell,
                            status: ToolStatus::Cancelled,
                            body: ToolBody::Shell { live: false, .. },
                            ..
                        },
                    ..
                }
            )),
            "the interrupted turn settles the card cancelled with the pill off: {deltas:?}"
        );
        // The final face per card is settled, never live: the last
        // add-or-update wins, so a still-spinning card would surface here.
        for (status, _, _, _) in shell_cards(&deltas) {
            assert_ne!(
                status,
                ToolStatus::Running,
                "no card still reads live after the turn ends: {deltas:?}"
            );
        }
        // A failed turn fails its open cards closed instead of cancelling them.
        let mut fold = CodexFold::new();
        let mut deltas = fold.apply(&started("t-2", "exec-2"));
        deltas.extend(fold.apply(&finished("t-2", "failed")));
        assert!(
            fold.builder.running_tools("t-2").is_empty(),
            "the failed turn drops the live entry too"
        );
        assert!(
            deltas.iter().any(|delta| matches!(
                delta,
                Delta::BlockUpdated {
                    block: Block::ToolCall { kind: ToolKind::Shell, status: ToolStatus::Error, .. },
                    ..
                }
            )),
            "the failed turn settles the card failed: {deltas:?}"
        );
    }

    /// B5fix2: 70 interrupted commands across turns card exactly once each
    /// and leave nothing live — the per-turn settle clears the map, so no
    /// entry leaks and no later completion can card twice.
    #[test]
    fn interrupted_commands_across_turns_never_duplicate_a_card() {
        let mut fold = CodexFold::new();
        let mut deltas = Vec::new();
        for i in 0..70 {
            let turn = format!("t-{i}");
            let item = format!("exec-{i}");
            for (method, params) in [
                (
                    "item/started",
                    serde_json::json!({
                        "threadId": "th", "turnId": turn,
                        "item": {"type": "commandExecution", "id": item, "command": "make check", "status": "inProgress"},
                    }),
                ),
                (
                    "turn/completed",
                    serde_json::json!({
                        "threadId": "th",
                        "turn": {"id": turn, "status": "interrupted", "durationMs": 1},
                    }),
                ),
            ] {
                let line = serde_json::json!({"method": method, "params": params}).to_string();
                let frame = crate::frame::decode_line(&line).expect("synthetic frame decodes");
                deltas.extend(fold.apply(&frame));
            }
        }
        assert!(
            (0..70).all(|i| fold.builder.running_tools(&format!("t-{i}")).is_empty()),
            "every interrupted turn drops its entries"
        );
        let mut cards: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
        for delta in &deltas {
            if let Delta::BlockAdded {
                block: Block::ToolCall { kind: ToolKind::Shell, id, .. },
                ..
            } = delta
            {
                *cards.entry(id.clone()).or_default() += 1;
            }
        }
        assert_eq!(cards.len(), 70, "seventy commands, seventy cards: {cards:?}");
        assert!(
            cards.values().all(|count| *count == 1),
            "no command cards twice: {cards:?}"
        );
        for (status, _, _, _) in shell_cards(&deltas) {
            assert_eq!(
                status,
                ToolStatus::Cancelled,
                "every interrupted card settles cancelled"
            );
        }
    }

    /// B5fix2: a failed command with no exit code still reads failed on the
    /// approval card — never a clean zero the run never reported.
    #[test]
    fn failed_command_without_exit_code_marks_the_approval_failed() {
        fn request(item: &str) -> String {
            serde_json::json!({
                "id": 9,
                "method": "item/commandExecution/requestApproval",
                "params": {
                    "threadId": "th", "turnId": "t-1", "itemId": item,
                    "reason": "Run it?", "command": "make check", "cwd": "/tmp/work",
                },
            })
            .to_string()
        }
        // No `exitCode`: the wire said the run failed and nothing more.
        let line = serde_json::json!({
            "method": "item/completed",
            "params": {
                "threadId": "th", "turnId": "t-1",
                "item": {"type": "commandExecution", "id": "exec-f", "command": "make check", "status": "failed"},
            },
        })
        .to_string();
        let mut fold = CodexFold::new();
        let frame = crate::frame::decode_line(&request("exec-f")).expect("ask decodes");
        let mut deltas = fold.apply(&frame);
        let frame = crate::frame::decode_line(&line).expect("synthetic completion decodes");
        deltas.extend(fold.apply(&frame));
        // No start opened a card, so the completion cards it directly
        // (BlockAdded); the face still reads failed either way.
        assert!(
            deltas.iter().any(|delta| matches!(
                delta,
                Delta::BlockAdded { block: Block::ToolCall { kind: ToolKind::Shell, status: ToolStatus::Error, .. }, .. }
                | Delta::BlockUpdated { block: Block::ToolCall { kind: ToolKind::Shell, status: ToolStatus::Error, .. }, .. }
            )),
            "the shell card reads failed: {deltas:?}"
        );
        let mut exits = deltas.iter().filter_map(|delta| match delta {
            Delta::BlockUpdated {
                block: Block::Approval { state: ApprovalState::AllowedOnce { exit_code, .. }, .. },
                ..
            } => Some(*exit_code),
            _ => None,
        });
        assert_eq!(
            exits.next(),
            Some(1),
            "a failed run with no exit code marks the card failed, never zero: {deltas:?}"
        );
    }

    /// T3b, `mcp-terminal.jsonl`: the live MCP tool-call gate. The
    /// `mcpServer/elicitation/request` cards the same inline approval
    /// every other gate gets — the gated command, the terminal tool
    /// face, exactly the three answers the wire carries — and the
    /// refused `mcpToolCall` settles it denied while the call itself
    /// reads denied under its own command. Remove the elicitation arm
    /// and no card lands; restore the forged-success fallback and the
    /// refused call reads success under `terminal`.
    #[test]
    fn mcp_tool_call_gate_cards_answerable_and_refusal_reads_denied() {
        let (_, deltas) = replay("mcp-terminal.jsonl");
        let cards: Vec<_> = deltas
            .iter()
            .filter_map(|delta| match delta {
                Delta::BlockAdded { block: card @ Block::Approval { .. }, .. } => Some(card),
                _ => None,
            })
            .collect();
        assert_eq!(cards.len(), 1, "one gate, one card: {deltas:?}");
        match cards[0] {
            Block::Approval { id, tool, command, choices, state, .. } => {
                assert_eq!(
                    id, "mcp-elicitation-0",
                    "the pump's prefixed elicitation id, so the press routes back"
                );
                assert_eq!(tool, "terminal_run", "the terminal face, for the title verb");
                assert_eq!(
                    command, "echo hi-from-codex",
                    "the gated command, from the call's arguments"
                );
                assert_eq!(*state, ApprovalState::Pending);
                let ids: Vec<&str> =
                    choices.iter().map(|choice| choice.id.as_str()).collect();
                assert_eq!(
                    ids,
                    ["accept", "decline"],
                    "Once and Deny: what the wire carries — no session scope"
                );
            }
            other => panic!("an approval card, got {other:?}"),
        }
        // The refused call: denied under its own command, never success
        // under `terminal`.
        // docs/90 7.7: one card, up from the call's start, its last face
        // the refusal.
        let added = deltas
            .iter()
            .filter(|delta| matches!(delta, Delta::BlockAdded { block: Block::ToolCall { kind: ToolKind::Shell, .. }, .. }))
            .count();
        assert_eq!(added, 1, "one MCP call, one card");
        let denied: Vec<_> = deltas
            .iter()
            .filter_map(|delta| match delta {
                Delta::BlockAdded { block, .. } | Delta::BlockUpdated { block, .. } => match block {
                    Block::ToolCall { kind: ToolKind::Shell, verb, target, status, body, .. } => {
                        Some((verb.clone(), target.clone(), *status, body.clone()))
                    }
                    _ => None,
                },
                _ => None,
            })
            .collect();
        let (verb, target, status, body) = denied.last().expect("the settled card");
        assert_eq!(verb, "Denied");
        assert_eq!(*status, ToolStatus::Cancelled);
        assert_eq!(target, "echo hi-from-codex");
        match body {
            ToolBody::Shell { output_lines, .. } => assert!(
                output_lines.iter().any(|line| line.contains("rejected")),
                "the refusal reads on the card: {output_lines:?}"
            ),
            body => panic!("a shell body, not {body:?}"),
        }
        // And the gate settles denied with it.
        assert!(
            deltas.iter().any(|delta| matches!(
                delta,
                Delta::BlockUpdated {
                    block: Block::Approval { id, state: ApprovalState::Denied, .. },
                    ..
                } if id == "mcp-elicitation-0"
            )),
            "the refusal settles the gate to denied"
        );
    }

    /// A browser-tool gate through the real fold: card the elicitation,
    /// record the person's press as the adapter would on `DecideApproval`,
    /// then complete the gated call. Helpers for the press-first tests.
    fn browser_gate() -> serde_json::Value {
        serde_json::json!({
            "threadId": "t",
            "turnId": "u",
            "serverName": "baaz",
            "message": "Allow the baaz MCP server to run tool \"browser_open\"?",
            "mode": "tool",
            "requestedSchema": {},
            "_meta": {"codex_approval_kind": "mcp_tool_call"},
        })
    }

    fn browser_call_completed(error: &str) -> Frame {
        let line = serde_json::json!({
            "method": "item/completed",
            "params": {
                "threadId": "t",
                "turnId": "u",
                "item": {
                    "type": "mcpToolCall",
                    "id": "exec-2",
                    "server": "baaz",
                    "tool": "browser_open",
                    "status": "failed",
                    "arguments": {"url": "https://example.com"},
                    "error": {"message": error},
                    "result": null,
                    "durationMs": 7,
                },
            },
        })
        .to_string();
        crate::frame::decode_line(&line).expect("synthetic line decodes")
    }

    fn settled_state(deltas: &[Delta], id: &str) -> Option<ApprovalState> {
        deltas.iter().find_map(|delta| match delta {
            Delta::BlockUpdated { block: Block::Approval { id: card_id, state, .. }, .. }
                if card_id == id =>
            {
                Some(state.clone())
            }
            _ => None,
        })
    }

    /// "Deny and stop" settles denied even though a cancel reports no
    /// rejection message: the recorded press decides, not the error text.
    #[test]
    fn recorded_cancel_settles_denied_without_rejection_text() {
        let mut fold = CodexFold::new();
        fold.set_workspace("/tmp/work");
        let carded = fold.apply_request(
            "mcpServer/elicitation/request",
            &browser_gate(),
            &serde_json::json!(0),
        );
        assert!(
            carded.iter().any(|delta| matches!(
                delta,
                Delta::BlockAdded { block: Block::Approval { id, .. }, .. } if id == "mcp-elicitation-0"
            )),
            "the gate cards: {carded:?}"
        );
        fold.record_decision("mcp-elicitation-0", "cancel");
        let mut deltas = fold.apply(&browser_call_completed("the bridge exploded"));
        deltas.extend(carded);
        assert_eq!(
            settled_state(&deltas, "mcp-elicitation-0"),
            Some(ApprovalState::Denied),
            "a cancel press reads denied: {deltas:?}"
        );
    }

    /// A deny press settles denied even when the wire carries no refusal
    /// wording at all.
    #[test]
    fn recorded_decline_settles_denied_without_rejection_text() {
        let mut fold = CodexFold::new();
        fold.set_workspace("/tmp/work");
        fold.apply_request(
            "mcpServer/elicitation/request",
            &browser_gate(),
            &serde_json::json!(0),
        );
        fold.record_decision("mcp-elicitation-0", "decline");
        let deltas = fold.apply(&browser_call_completed("boom"));
        assert_eq!(
            settled_state(&deltas, "mcp-elicitation-0"),
            Some(ApprovalState::Denied),
            "a deny press reads denied: {deltas:?}"
        );
    }

    /// An allow press settles allowed even when the error text sounds
    /// like a refusal: the press outranks the text fallback.
    #[test]
    fn recorded_accept_settles_allowed_despite_rejection_text() {
        let mut fold = CodexFold::new();
        fold.set_workspace("/tmp/work");
        fold.apply_request(
            "mcpServer/elicitation/request",
            &browser_gate(),
            &serde_json::json!(0),
        );
        fold.record_decision("mcp-elicitation-0", "accept");
        let deltas = fold.apply(&browser_call_completed("user rejected MCP tool call"));
        assert!(
            matches!(
                settled_state(&deltas, "mcp-elicitation-0"),
                Some(ApprovalState::AllowedOnce { .. })
            ),
            "an allow press reads allowed once: {deltas:?}"
        );
    }

    /// Command and file-change presses are never kept: a long session of
    /// ordinary approvals must not fill the bounded map and starve the
    /// elicitation press that follows them.
    #[test]
    fn ordinary_approval_presses_never_crowd_out_an_elicitation_press() {
        let mut fold = CodexFold::new();
        fold.set_workspace("/tmp/work");
        for n in 0..200 {
            fold.record_decision(&format!("exec-{n}"), "accept");
        }
        assert!(fold.decisions.is_empty(), "non-elicitation presses are not recorded");
        fold.apply_request(
            "mcpServer/elicitation/request",
            &browser_gate(),
            &serde_json::json!(0),
        );
        fold.record_decision("mcp-elicitation-0", "cancel");
        let deltas = fold.apply(&browser_call_completed("tool call failed"));
        assert!(
            matches!(settled_state(&deltas, "mcp-elicitation-0"), Some(ApprovalState::Denied)),
            "the cancel press still settles denied after 200 ordinary approvals: {deltas:?}"
        );
    }

    /// With no recorded press the widened error-text fallback still
    /// catches a cancel the wire reports only as cancelled.
    #[test]
    fn unrecorded_cancel_text_still_denies() {
        let mut fold = CodexFold::new();
        fold.set_workspace("/tmp/work");
        fold.apply_request(
            "mcpServer/elicitation/request",
            &browser_gate(),
            &serde_json::json!(0),
        );
        let deltas = fold.apply(&browser_call_completed("the request was cancelled by the user"));
        assert_eq!(
            settled_state(&deltas, "mcp-elicitation-0"),
            Some(ApprovalState::Denied),
            "cancel wording reads denied without a recorded press: {deltas:?}"
        );
    }

    /// A failed browser-tool call is an MCP card like every provider's: what
    /// it was called with and why it failed, never a bare `mcpToolCall`.
    #[test]
    fn a_failed_browser_call_shows_its_arguments_and_its_failure() {
        let mut fold = CodexFold::new();
        let deltas = fold.apply(&browser_call_completed("boom"));
        assert!(
            deltas.iter().any(|delta| matches!(
                delta,
                Delta::BlockAdded { block: Block::ToolCall { kind: ToolKind::Mcp { server, tool }, status: ToolStatus::Error, body: ToolBody::Mcp { params, result_json }, .. }, .. }
                    if server == "baaz" && tool == "browser_open" && params == &[("url".to_owned(), "https://example.com".to_owned())] && result_json == "boom"
            )),
            "an MCP card with its call and its failure: {deltas:?}"
        );
        assert!(
            !deltas.iter().any(|delta| matches!(
                delta,
                Delta::BlockAdded { block: Block::Generic { kind, .. }, .. } if kind == "mcpToolCall"
            )),
            "no bare mcpToolCall title: {deltas:?}"
        );
    }

    /// The elicitation approval names the session workspace as its cwd:
    /// the request carries none, and an empty one would header `Runs in`
    /// with nothing after it.
    #[test]
    fn mcp_approval_names_workspace_cwd() {
        let mut fold = CodexFold::new();
        fold.set_workspace("/tmp/work");
        let deltas = fold.apply_request(
            "mcpServer/elicitation/request",
            &browser_gate(),
            &serde_json::json!(0),
        );
        let cwd = deltas
            .iter()
            .find_map(|delta| match delta {
                Delta::BlockAdded { block: Block::Approval { cwd, .. }, .. } => Some(cwd.clone()),
                _ => None,
            })
            .expect("the gate cards an approval");
        assert_eq!(cwd, "/tmp/work", "the workspace stands in for the missing cwd");
    }

    /// One synthetic `mcpToolCall` per outcome, through the real fold: a
    /// clean terminal run reads success with its output and exit code, a
    /// nonzero exit fails closed, a still-open call reads running, and a
    /// non-terminal call is carried generic with its wire status — never
    /// raw JSON, never a forged success.
    #[test]
    fn mcp_tool_call_outcomes_fold_honestly() {
        fn completed(
            status: &str,
            arguments: serde_json::Value,
            error: Option<&str>,
            result: Option<serde_json::Value>,
        ) -> Frame {
            let line = serde_json::json!({
                "method": "item/completed",
                "params": {
                    "threadId": "t",
                    "turnId": "u",
                    "item": {
                        "type": "mcpToolCall",
                        "id": "exec-1",
                        "server": "baaz",
                        "tool": "terminal_run",
                        "status": status,
                        "arguments": arguments,
                        "error": error.map(|message| serde_json::json!({"message": message})).unwrap_or(serde_json::Value::Null),
                        "result": result.unwrap_or(serde_json::Value::Null),
                        "durationMs": 7,
                    },
                },
            })
            .to_string();
            crate::frame::decode_line(&line).expect("synthetic line decodes")
        }
        fn terminal_result(output: &str, exit_code: i32) -> serde_json::Value {
            serde_json::json!({
                "content": [{
                    "type": "text",
                    "text": serde_json::json!({
                        "tab": "t1", "block": "t1:0", "status": "exited",
                        "exit_code": exit_code, "duration_ms": 42, "output": output,
                    })
                    .to_string(),
                }],
            })
        }
        fn shell_of(frame: &Frame) -> (String, String, ToolStatus, ToolBody) {
            let mut fold = CodexFold::new();
            let deltas = fold.apply(frame);
            deltas
                .iter()
                .find_map(|delta| match delta {
                    Delta::BlockAdded {
                        block:
                            Block::ToolCall { verb, target, status, body, .. },
                        ..
                    } => Some((verb.clone(), target.clone(), *status, body.clone())),
                    _ => None,
                })
                .expect("an mcpToolCall folds to a shell card")
        }
        let args = serde_json::json!({"command": "echo hi", "wait": "exit"});
        // Clean run: success, command plus tab, output and exit code.
        let (verb, target, status, body) =
            shell_of(&completed("completed", args.clone(), None, Some(terminal_result("hi\n", 0))));
        assert_eq!(verb, TERMINAL_RAN_VERB);
        assert_eq!(target, "echo hi · t1");
        assert_eq!(status, ToolStatus::Success);
        match body {
            ToolBody::Shell { output_lines, exit_code, live } => {
                assert_eq!(output_lines, ["hi"]);
                assert_eq!(exit_code, Some(0));
                assert!(!live);
            }
            body => panic!("a shell body, not {body:?}"),
        }
        // Nonzero exit: the same card, failed closed.
        let (_, _, status, _) =
            shell_of(&completed("completed", args.clone(), None, Some(terminal_result("", 3))));
        assert_eq!(status, ToolStatus::Error, "exit 3 is not success");
        // Still open: running, never done.
        let (verb, _, status, _) = shell_of(&completed("inProgress", args.clone(), None, None));
        assert_eq!(verb, TERMINAL_RUNNING_VERB);
        assert_eq!(status, ToolStatus::Running);
        // Failed without a refusal message: error, and the error is the body.
        let (verb, target, status, body) =
            shell_of(&completed("failed", args.clone(), Some("the bridge exploded"), None));
        assert_eq!(verb, TERMINAL_RAN_VERB);
        assert_eq!(target, "echo hi");
        assert_eq!(status, ToolStatus::Error);
        match body {
            ToolBody::Shell { output_lines, exit_code, .. } => {
                assert!(output_lines.iter().any(|line| line.contains("exploded")));
                assert_eq!(exit_code, None, "no exit code was reported");
            }
            body => panic!("a shell body, not {body:?}"),
        }
        // A call naming no command names its tool, never a guess.
        let (verb, target, status, _) = shell_of(&completed(
            "completed",
            serde_json::json!({"tab": "auto"}),
            None,
            None,
        ));
        assert_eq!((verb.as_str(), target.as_str(), status), ("Ran in terminal", "terminal_run", ToolStatus::Success));
    }

    /// A non-baaz `mcpToolCall` is carried, never forged: its wire status
    /// survives, its message rides the card, and the card titles
    /// `server/tool` — no raw result JSON, no `mcpToolCall` title, and
    /// a failure never reads success.
    #[test]
    fn foreign_mcp_tool_calls_are_carried_never_forged() {
        let line = serde_json::json!({
            "method": "item/completed",
            "params": {
                "threadId": "t",
                "turnId": "u",
                "item": {
                    "type": "mcpToolCall",
                    "id": "exec-9",
                    "server": "other",
                    "tool": "thing",
                    "status": "failed",
                    "arguments": {"x": 1},
                    "error": {"message": "boom"},
                    "result": null,
                    "durationMs": null,
                },
            },
        })
        .to_string();
        let frame = crate::frame::decode_line(&line).expect("synthetic line decodes");
        let mut fold = CodexFold::new();
        let deltas = fold.apply(&frame);
        assert!(
            deltas.iter().any(|delta| matches!(
                delta,
                Delta::BlockAdded {
                    block: Block::ToolCall { kind: ToolKind::Mcp { server, .. }, status: ToolStatus::Error, body: ToolBody::Mcp { result_json, .. }, .. },
                    ..
                } if server == "other" && result_json == "boom"
            )),
            "carried with its status and message: {deltas:?}"
        );
        assert!(
            !deltas.iter().any(|delta| matches!(
                delta,
                Delta::BlockAdded {
                    block: Block::ToolCall { status: ToolStatus::Success, .. },
                    ..
                }
            )),
            "no forged success"
        );
    }

    /// The elicitation gate parses Codex's own message strictly: the
    /// live shape names `(server, tool)`, anything else names nothing —
    /// and a server that disagrees with the request never mislabels.
    #[test]
    fn tool_gate_parses_strictly() {
        assert_eq!(
            parse_tool_gate("baaz", "Allow the baaz MCP server to run tool \"terminal_run\"?"),
            Some(("baaz".to_owned(), "terminal_run".to_owned()))
        );
        assert_eq!(parse_tool_gate("baaz", "Fill the form"), None);
        assert_eq!(
            parse_tool_gate("baaz", "Allow the other MCP server to run tool \"terminal_run\"?"),
            None,
            "a mismatched server never mislabels"
        );
        assert_eq!(
            parse_tool_gate("baaz", "Allow the baaz MCP server to run tool \"\"?"),
            None,
            "no empty tool"
        );
    }

    /// An elicitation that gates no tool call cards nothing: genuine
    /// input stays a question on the answerable surface, never a forged
    /// approval.
    #[test]
    fn non_tool_elicitations_card_nothing() {
        let params = serde_json::json!({
            "threadId": "t",
            "turnId": "u",
            "serverName": "s",
            "message": "Fill the form",
            "mode": "form",
            "requestedSchema": {},
        });
        let mut fold = CodexFold::new();
        assert!(
            fold.apply_request("mcpServer/elicitation/request", &params, &serde_json::json!(7)).is_empty()
        );
    }

    /// Approval fixture command executions fold to one shell card, completed
    /// with exit 0.
    #[test]
    fn command_executions_fold_to_shell_cards() {
        let (_, deltas) = replay("approval.jsonl");
        // Final state per card: the start adds it running, the completion
        // updates it in place — so read the last add-or-update per card id.
        let mut order: Vec<String> = Vec::new();
        let mut final_state: std::collections::HashMap<String, (ToolStatus, String, Option<i32>)> =
            std::collections::HashMap::new();
        for delta in &deltas {
            let block = match delta {
                Delta::BlockAdded { block, .. } | Delta::BlockUpdated { block, .. } => block,
                _ => continue,
            };
            if let Block::ToolCall {
                id,
                kind: ToolKind::Shell,
                status,
                target,
                body: ToolBody::Shell { exit_code, .. },
                ..
            } = block
            {
                if !final_state.contains_key(id) {
                    order.push(id.clone());
                }
                final_state.insert(id.clone(), (*status, target.clone(), *exit_code));
            }
        }
        let shells: Vec<(ToolStatus, String, Option<i32>)> = order
            .into_iter()
            .filter_map(|id| final_state.remove(&id))
            .collect();
        assert_eq!(shells.len(), 1, "one executed command, one card");
        assert_eq!(shells[0].0, ToolStatus::Success);
        assert_eq!(shells[0].2, Some(0));
        assert!(shells[0].1.contains("baaz_probe_write.txt"), "target: {}", shells[0].1);
    }

    /// B12: `commandActions` label read-only commands. All reads (or
    /// listings) fold to a Read card naming the path; all searches to a
    /// Search card naming the query; mixed or action-less commands stay
    /// shell — one card per command either way.
    #[test]
    fn read_only_commands_fold_off_command_actions() {
        use crate::frame::CommandAction;
        fn action(action_type: &str, name: &str, path: &str, query: &str) -> CommandAction {
            CommandAction {
                action_type: action_type.to_owned(),
                command: String::new(),
                name: name.to_owned(),
                path: path.to_owned(),
                query: query.to_owned(),
            }
        }
        fn execution(actions: Vec<CommandAction>) -> Item {
            Item::CommandExecution {
                id: "exec-1".to_owned(),
                command: "/bin/zsh -lc 'rg gamma'".to_owned(),
                status: "completed".to_owned(),
                exit_code: Some(0),
                aggregated_output: None,
                duration_ms: Some(120),
                actions,
            }
        }
        fn face(item: &Item) -> (ToolKind, String, String) {
            match command_execution_block(item).0.block() {
                Block::ToolCall { kind, verb, target, .. } => (kind, verb, target),
                block => panic!("a command folds to a tool card: {block:?}"),
            }
        }
        let (kind, verb, target) = face(&execution(vec![
            action("read", "notes.txt", "/tmp/work/notes.txt", ""),
            action("listFiles", "", "/tmp/work", ""),
        ]));
        assert_eq!(kind, ToolKind::Read);
        assert_eq!(verb, "Read");
        assert_eq!(target, "/tmp/work/notes.txt");
        let (kind, verb, target) = face(&execution(vec![action("search", "", "", "gamma")]));
        assert_eq!(kind, ToolKind::Search);
        assert_eq!(verb, "Searched");
        assert_eq!(target, "gamma");
        let (kind, verb, _) = face(&execution(vec![
            action("read", "notes.txt", "/tmp/work/notes.txt", ""),
            action("search", "", "", "gamma"),
        ]));
        assert_eq!(kind, ToolKind::Shell, "mixed commands stay shell");
        assert_eq!(verb, "Ran");
        let (kind, verb, _) = face(&execution(Vec::new()));
        assert_eq!(kind, ToolKind::Shell, "action-less commands stay shell");
        assert_eq!(verb, "Ran");
        // A failed listing keeps its shell error card with the run's
        // output — never a quiet read label over lost stderr
        // (`error.jsonl`: `ls` on a missing dir).
        let failed = Item::CommandExecution {
            id: "exec-9".to_owned(),
            command: "/bin/zsh -lc 'ls /nonexistent-dir-xyz-123'".to_owned(),
            status: "failed".to_owned(),
            exit_code: None,
            aggregated_output: Some("ls: No such file".to_owned()),
            duration_ms: None,
            actions: vec![action("listFiles", "", "nonexistent-dir-xyz-123", "")],
        };
        let (kind, _, target) = face(&failed);
        assert_eq!(kind, ToolKind::Shell, "failures keep their error card");
        assert!(target.contains("ls"), "the failed command stays titled: {target}");
    }

    #[test]
    fn thread_settings_updates_fold_into_the_mode_once() {
        // `fixtures/codex/thinking.jsonl` carries the server restating the
        // thread's settings after a per-turn override.
        let line = fixture_lines("thinking.jsonl")
            .into_iter()
            .find(|line| line.contains("thread/settings/updated"))
            .expect("a settings line");
        let envelope: Value = serde_json::from_str(&line).expect("json");
        let frame = envelope["frame"].to_string();
        let mut fold = CodexFold::new();
        let mut events = Vec::new();
        step_line(&mut fold, &frame, &mut |event| events.push(event));
        step_line(&mut fold, &frame, &mut |event| events.push(event));
        let modes: Vec<_> = events
            .into_iter()
            .filter_map(|event| match event {
                ProviderEvent::ApprovalModeChanged { mode, .. } => Some(mode),
                _ => None,
            })
            .collect();
        assert_eq!(modes, vec![PermissionMode::OnRequest], "on-request, announced once");
    }

    /// docs/90 3.6: every `thread/goal/updated` carries the goal's
    /// `tokensUsed`, active ticks included, so the pill moves mid-turn.
    #[test]
    fn goal_updates_report_their_tokens_on_every_tick() {
        let mut fold = CodexFold::new();
        let mut events = Vec::new();
        for line in fixture_lines("goal-updated.ndjson") {
            let envelope: Value = serde_json::from_str(&line).expect("json");
            step_line(&mut fold, &envelope["frame"].to_string(), &mut |event| events.push(event));
        }
        let ticks: Vec<u64> = events
            .into_iter()
            .filter_map(|event| match event {
                ProviderEvent::GoalProgress { tokens_used, .. } => Some(tokens_used),
                _ => None,
            })
            .collect();
        assert_eq!(ticks, vec![3721, 3721, 4252]);
    }

    /// docs/87 18.10: Codex's own goal state reaches the app, except the
    /// "still working" status that rides every token tick. Fixture:
    /// `goal-updated.ndjson` (active and complete captured live in 15.1;
    /// blocked is that frame with the schema's `blocked` status).
    #[test]
    fn goal_updates_report_every_status_but_active() {
        let mut fold = CodexFold::new();
        let mut events = Vec::new();
        for line in fixture_lines("goal-updated.ndjson") {
            let envelope: Value = serde_json::from_str(&line).expect("json");
            step_line(&mut fold, &envelope["frame"].to_string(), &mut |event| events.push(event));
        }
        let statuses: Vec<(String, String)> = events
            .into_iter()
            .filter_map(|event| match event {
                ProviderEvent::GoalStatus { session_id, status } => Some((session_id, status)),
                _ => None,
            })
            .collect();
        let thread = "01a212d5-6bb3-7f72-89a1-d54d205112a4".to_owned();
        assert_eq!(statuses, vec![(thread.clone(), "blocked".to_owned()), (thread, "complete".to_owned())]);
    }
}
