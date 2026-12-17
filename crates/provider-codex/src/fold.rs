//! Decoded frames into render-ready deltas.
//!
//! `item/agentMessage/delta` grows the message as it is written.
//! `item/completed` replaces that block's text in place. Both events
//! address the same block, keyed by the item id (`message_key`).
//!
//! What a message without a completion leaves:
//!
//! * the turn was interrupted (`interrupt.jsonl`): the streamed text stays,
//!   settled as written;
//! * a steer made Codex abandon it and answer again under a new item id
//!   (`steer.jsonl`): the person has read it, so it stays, settled as
//!   written, when the steer's echo arrives (A-022). Codex keeps no trace of
//!   it, so a reopened session shows only the answer that followed;
//! * a new answer that starts with no steer between, or a turn that
//!   completes having closed another answer: the unfinished one leaves.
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
    let is_read = matches!(kind, ToolKind::Read);
    let event = ToolEvent::new(item.id(), kind, target, status).duration(duration_ms);
    // A-032: a read carries what it read, so its card unfolds to the text
    // and counts lines instead of drawing an inert header with "0.0 s".
    if is_read {
        let output_lines = item.aggregated_output().map(split_lines).unwrap_or_default();
        return Some(event.body(ToolBody::Read { lines: output_lines.len(), output_lines }));
    }
    Some(event)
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

/// The answers a Codex approval takes, in the one vocabulary: Once (`accept`) and Deny (`decline`) everywhere, and — with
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
/// card may offer it. When its
/// `availableDecisions` lists it, yes. A plain command ask (`kind`
/// `command`, or none from an older server) takes it although the list
/// never names it. Under `untrusted` the list shows accept, prefix amendment
/// and cancel. An `acceptForSession` answer runs the command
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

#[derive(Clone, Debug, Default)]
struct HistoryTurn {
    completed: bool,
    replayed: bool,
}

fn finished_turn_status(status: &str) -> bool {
    matches!(status, "completed" | "interrupted" | "failed")
}

fn resumed_turn_metadata(turn: &Value) -> Option<(&str, &str)> {
    let id = turn.get("id")?.as_str().filter(|id| !id.is_empty())?;
    let status = turn.get("status").and_then(Value::as_str).unwrap_or("completed");
    Some((id, status))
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
    /// earlier turn: a compaction's "before" — its own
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
    /// (docs/90), the one to tell the app about, and the answers on
    /// their way: their echoes are the cards' own words.
    asks: Vec<AsyncAsk>,
    raised_ask: Option<(String, String)>,
    answer_echoes: Vec<String>,
    /// Answer echoes have no transcript bubble. Remember their wire identity for replays.
    suppressed_answers: std::collections::HashSet<(String, String)>,
    /// The messages still being written, as `(turn_id, item_id)`: a chunk
    /// drew them and no `item/completed` has closed them yet.
    open_messages: Vec<(String, String)>,
    /// What the person's Stop cut off, as `(thread_id, text)`, until the pump
    /// hands it back to Codex ([`Self::take_cut_off`], docs/90).
    cut_off: Option<(String, String)>,
    /// Full submitted text → the bubble text (`SubmitInput.display_text`):
    /// the provider echoes the whole input, so the user turn shows the
    /// short text instead. Recorded before `turn/start` is written, so an
    /// echo that beats the answer still finds it. The
    /// turn-keyed map below wins when the echo names its turn; this one
    /// covers echoes that do not, and echoes that arrive first.
    display_by_text: HashMap<String, String>,
    /// Turn id from the submit ack → the bubble text: the join the submit
    /// creates. Recorded when `turn/start` answers, read when the turn's
    /// `userMessage` item completes (live and `thread/resume` alike).
    display_by_turn: HashMap<String, String>,
    /// Turns that already closed an `agentMessage` through `item/completed`
    /// (docs/90): a message still open at a normal `turn/completed` is
    /// text Codex abandoned with no steer echoed after it, never text to
    /// keep. One a steer cut short was settled at the steer's echo and is
    /// no longer open (A-022).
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
    /// Server history by thread and turn id, including metadata-only resumes.
    history: HashMap<(String, String), HistoryTurn>,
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
    /// a later ask waits for every earlier one. Show one ask at a time and
    /// keep the rest in `held`.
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
    /// docs/90 7.2: native subagent thread → its card in the
    /// lead's turn, with the fold its own items go through. Ordered so a
    /// turn's end settles them in a fixed order. Bounded at 64.
    subagents: std::collections::BTreeMap<String, Subagent>,
}

/// docs/90 7.2: one native Codex subagent (a `spawn_agent` child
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
/// item type read as a label ('s addendum).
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

/// Render a work item's running or settled card. Searches, file changes
/// and MCP calls have dedicated cards. An unrecognised kind with a name
/// gets a generic card labelled with that kind.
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

/// docs/90 7.9: Baaz's own `browser_screenshot` (or `desktop_screenshot`,
/// another app's window) call as a Browser card with the kept picture in it (named by the result's own line,
/// [`mcp_bridge::browser::screenshot_path`]), not an MCP row; `None` for
/// any other call. A refused or failed call reads so, with no picture.
fn screenshot_card(item: &Item, running: bool) -> Option<(ToolStatus, Block)> {
    if item.mcp_server() != crate::terminal::SERVER_NAME || !matches!(item.mcp_tool(), "browser_screenshot" | "desktop_screenshot") {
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

    /// Whether the server has completed this turn on this specific thread.
    pub(crate) fn has_boundary(&self, thread: &str, turn: &str) -> bool {
        self.history.get(&(thread.to_owned(), turn.to_owned())).is_some_and(|known| known.completed)
    }

    /// Keep fork boundaries even when the caller already has the transcript.
    pub(crate) fn remember_resume_boundaries(&mut self, thread: &str, turns: &[Value]) {
        for (turn, status) in turns.iter().filter_map(resumed_turn_metadata) {
            if finished_turn_status(status) {
                self.history.entry((thread.to_owned(), turn.to_owned())).or_default().completed = true;
            }
        }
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
    /// it was running with an error card naming `reason`, the way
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
        self.builder.abandon_approvals(|id| {
            abandoned_state(pressed, id, CODEX_STOPPED)
        });
        if let Some(turn) = turn_id.as_deref() {
            self.builder.child_lost(turn, crate::registry::DESCRIPTOR.label, reason);
        }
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
    /// aborted, never the words it had said: "continue from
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
    /// card's buttons go now, not when the item ends (docs/90 2.11, —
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
    /// request the turn made, not only the last.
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
    /// live twin: every item through the same `Self::apply_item` lane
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
            let Some((turn_id, status)) = resumed_turn_metadata(turn) else { continue };
            let key = (thread_id.to_owned(), turn_id.to_owned());
            let known = self.history.entry(key.clone()).or_default();
            known.completed |= finished_turn_status(status);
            if std::mem::replace(&mut known.replayed, true) { continue; }
            // What a resume reports for its last turn is that turn's last
            // request, not the turn: a 686k turn reopened as 49k. No figure
            // rather than that one.
            self.usage.remove(&key);
            for item in turn.get("items").and_then(Value::as_array).into_iter().flatten() {
                self.apply_notification(&Notification::ItemCompleted {
                    thread_id: thread_id.to_owned(),
                    turn_id: turn_id.to_owned(),
                    item: decode_thread_item(item),
                });
            }
            self.apply_notification(&Notification::TurnCompleted {
                thread_id: thread_id.to_owned(),
                turn_id: turn_id.to_owned(),
                status: status.to_owned(),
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

    /// Fold one server request (see `Self::request`) into its deltas.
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
    /// is up only when pressing it takes effect. A repeat request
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

    /// docs/90 7.2: a native subagent thread's own turn and items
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
    /// never "Allowed once": the face says the like of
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
            Notification::TurnCompleted { thread_id, turn_id, status, .. } => {
                if finished_turn_status(status) {
                    self.history.entry((thread_id.clone(), turn_id.clone())).or_default().completed = true;
                }
                self.finish_turn(notification, true);
            }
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
    /// the same turn left unfinished with no steer between: Codex started
    /// over. One a steer cut short is already settled and stays (A-022).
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
    /// An item started. docs/90 7.7: every item that is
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
            // `thread/compact/start`'s one item: one row on its turn, "Context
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
                let full = item.text();
                let identity = (turn_id.to_owned(), item.id().to_owned());
                if self.suppressed_answers.contains(&identity) {
                    return;
                }
                if let Some(at) = self.answer_echoes.iter().position(|sent| sent == full) {
                    if !self.builder.has_turn(item.id()) {
                        self.answer_echoes.remove(at);
                        self.suppressed_answers.insert(identity);
                    }
                    return;
                }
                // docs/90 the submit's bubble text names the turn's
                // first echo only — a steer echoed later in the same turn
                // shows its own words (or its own recorded display text).
                let text = self.display_by_turn.get(turn_id)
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
                // A-022: a steer echoed while the turn is still writing an
                // answer. Codex discards that answer and starts again under
                // a new item id, but the person has read it: it ends here,
                // as written, above the steer, so the restart cannot take
                // it out. The turn's first echo comes before any answer and
                // finds nothing open.
                if !self.builder.has_turn(item.id()) {
                    for key in self.take_open_messages(turn_id) {
                        self.settle_message(&key);
                    }
                }
                let opened = self.builder.push(Delta::TurnStarted {
                    turn: Turn::User {
                        id: item.id().to_owned(),
                        text: text.clone(),
                        attachments,
                        mentions: Vec::new(),
                        timestamp: None,
                    },
                });
                if opened {
                    self.display_by_turn.remove(turn_id);
                    if self.live_turn.as_deref() == Some(turn_id) {
                        self.dissolve_asks();
                        self.live_ask.get_or_insert_with(|| (turn_id.to_owned(), item.id().to_owned(), text));
                    }
                }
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
            // docs/90 7.2: a delegation that names its thread opens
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
            // docs/90 7.7: a web search, and any kind this build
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
        let approved = |id: &str| matches!(self.pressed.get(id), Some(PersonDecision::Accept | PersonDecision::AcceptForSession));
        let settled = self.builder.settle_turn_tools(turn_id, transcript_core::builder::OpenTools::RunningKeyed, end, |id, _| approved(id));
        for (item_id, status) in settled {
            let state = if status == ToolStatus::Cancelled {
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
        // docs/90 a turn that completed normally and closed its
        // answer leaves only a stream Codex abandoned with no steer echoed
        // after it, which Codex itself never kept. A stream a steer cut
        // short (`steer.jsonl`) was settled at the echo and stays (A-022).
        // What is still open at a Stop is the answer after the last steer:
        // only that is cut off and handed back to Codex.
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
        // transcript shows it and offers Retry, even on a turn
        // that said nothing before it failed.
        if let Notification::TurnCompleted { status, failure, .. } = notification {
            if status == "failed" {
                let (kind, message) = failure_card_words(failure.as_ref());
                self.builder.open_turn(turn_id, None);
                self.builder.add(turn_id, None, transcript_core::failure::card(kind, &message));
            }
        }
        // docs/90 7.1: the person's Stop. A turn that already said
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
    provider::step::emit_line(line, crate::frame::decode_line, |frame| line_step(fold, frame, line), emit);
}

fn line_step(fold: &mut CodexFold, frame: Frame, line: &str) -> Option<provider::step::LineStep> {
    if !matches!(frame, Frame::Notification(_) | Frame::Request { .. }) {
        return None;
    }
    let session_id = fold.session_id().map(str::to_owned).or_else(|| match &frame {
        Frame::Notification(notification) => notification.thread_id().map(str::to_owned),
        Frame::Request { params, .. } => {
            params.get("threadId").and_then(Value::as_str).map(str::to_owned)
        }
        _ => None,
    });
    let mut step = provider::step::LineStep::new(session_id.clone());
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
    // Goal progress precedes transcript movement. Active status is a repeated tick.
    if let Frame::Notification(Notification::Unknown { method, params }) = &frame {
        if method == "thread/goal/updated" {
            if let Some(session_id) = session_id.as_deref().or_else(|| params.get("threadId").and_then(Value::as_str)) {
                if let Some(status) = params.pointer("/goal/status").and_then(Value::as_str).filter(|s| *s != "active") {
                    step.before.push(ProviderEvent::GoalStatus { session_id: session_id.to_owned(), status: status.to_owned() });
                }
                if let Some(tokens_used) = params.pointer("/goal/tokensUsed").and_then(Value::as_u64) {
                    step.before.push(ProviderEvent::GoalProgress { session_id: session_id.to_owned(), tokens_used });
                }
            }
        }
    }
    step.deltas = fold.apply(&frame);
    if let (Some((question_id, headline)), Some(session_id)) = (fold.take_raised_ask(), session_id.clone()) {
        step.after.push(ProviderEvent::QuestionRaised { session_id, question_id, headline });
    }
    // docs/90 7.1: a Stop before the first reply retracted its ask.
    if let (Some(text), Some(session_id)) = (fold.take_restored_prompt(), session_id.clone()) {
        step.after.push(ProviderEvent::PromptRestored { session_id, turn_id: None, text });
    }
    // The context the next request carries: the latest request's tokens
    // against the model's window. `last` covers one request,
    // which is exactly what the next one starts from.
    if let Frame::Notification(Notification::TokenUsage { usage, .. }) = &frame {
        step.context = Some(provider::facts::ContextReading::measured(usage.last.total_tokens, Some(usage.model_context_window)));
    }
    if let Frame::Notification(Notification::ErrorNotice { signed_out: true, .. }) = &frame {
        step.signed_out(fold.current_turn().unwrap_or_default().to_owned(), crate::registry::DESCRIPTOR.label);
    }
    if let Frame::Notification(Notification::TurnCompleted { status, turn_id, .. }) = &frame {
        if status == "failed" {
            let message = serde_json::from_str::<Value>(line).ok().and_then(|value| {
                value
                    .pointer("/params/turn/error/message")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            });
            step.settled = Some((turn_id.clone(), provider::facts::TurnOutcome::Failed {
                message: Some(message.unwrap_or_else(|| "The turn failed.".into())), signed_out: false,
            }));
        }
    }
    step.reported_mode(reported, settings_thread, &mut fold.permission_mode);
    Some(step)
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
mod tests;
