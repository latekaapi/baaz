//! The projection `aui_protocol::Turn → WireTurn` (spec §1.2): whole turns,
//! bounded, independent of the view's positional deltas and of aui's tags.
//!
//! Bounds: thinking keeps its first [`THINKING_CHARS`] characters, a tool's
//! output its last [`OUTPUT_TAIL`] bytes, and a whole turn fits
//! [`FRAME_CAP`] once serialised — the largest tool outputs are cut first,
//! then the largest texts, and the turn says `truncated`.

use aui_protocol::{
    ActivityState, ApprovalState, Block, DiffKind, MarkerKind, PlanState, StepState, TodoState, ToolBody,
    ToolCall, ToolStatus, Turn,
};

use crate::wire::{CardState, Role, ToolState, WireBlock, WireFileChange, WireTodo, WireTool, WireTurn};

/// The plaintext frame cap: no message serialises bigger.
pub const FRAME_CAP: usize = 96 * 1024;
/// Room kept for the message around one turn (a `sess_delta` or
/// `sess_snapshot` with its header): a projected turn fits in
/// [`FRAME_CAP`] minus this.
pub const WRAPPER_ROOM: usize = 4 * 1024;
/// The most one projected turn serialises to.
pub const TURN_CAP: usize = FRAME_CAP - WRAPPER_ROOM;
/// The most tool output a block carries: its tail.
pub const OUTPUT_TAIL: usize = 4 * 1024;
/// The most thinking a block carries: its head, in characters.
pub const THINKING_CHARS: usize = 400;
/// The most an approval's or question's detail carries.
pub const DETAIL_CAP: usize = 2 * 1024;

/// Project one turn.
pub fn project_turn(turn: &Turn) -> WireTurn {
    let mut wire = match turn {
        Turn::User { id, text, timestamp, .. } => WireTurn {
            id: id.clone(),
            role: Role::User,
            at: *timestamp,
            finished: true,
            failed: false,
            truncated: false,
            blocks: vec![WireBlock::Text { text: text.clone() }],
        },
        Turn::Assistant { id, blocks, timestamp, .. } => {
            let mut wire_blocks: Vec<WireBlock> = blocks.iter().map(project_block).collect();
            let files = changed_files(blocks);
            if !files.is_empty() {
                wire_blocks.push(WireBlock::FileChanges { files });
            }
            WireTurn {
                id: id.clone(),
                role: Role::Assistant,
                at: *timestamp,
                finished: blocks.iter().all(settled),
                failed: blocks.iter().any(|b| matches!(b, Block::Error { .. })),
                truncated: false,
                blocks: wire_blocks,
            }
        }
    };
    fit(&mut wire);
    wire
}

/// Whether a block is done moving: nothing streams, runs or waits.
fn settled(block: &Block) -> bool {
    match block {
        Block::Text { streaming, .. } => !streaming,
        Block::ToolCall { status, .. } => !matches!(status, ToolStatus::Pending | ToolStatus::Running),
        Block::ToolGroup { state, .. } | Block::Activity { state, .. } => *state != ActivityState::Working,
        Block::Approval { state, .. } => !matches!(state, ApprovalState::Pending | ApprovalState::Approving),
        Block::Question { answer, .. } => answer.is_some(),
        Block::Plan { state, .. } => *state != PlanState::Proposed,
        _ => true,
    }
}

fn project_block(block: &Block) -> WireBlock {
    match block {
        Block::Text { text, .. } => WireBlock::Text { text: text.clone() },
        Block::Thinking { text, summary, .. } => {
            let source = if text.trim().is_empty() { summary.as_deref().unwrap_or_default() } else { text };
            WireBlock::Thinking { text: source.chars().take(THINKING_CHARS).collect() }
        }
        Block::ToolCall { .. } => match block.as_tool_call() {
            Some(call) => WireBlock::Tool(project_tool(&call)),
            None => WireBlock::Generic { title: "Tool".into() },
        },
        Block::ToolGroup { calls, summary, .. } => {
            WireBlock::ToolGroup { summary: summary.clone(), tools: calls.iter().map(project_tool).collect() }
        }
        Block::Activity { steps, summary, .. } => WireBlock::ToolGroup {
            summary: summary.clone(),
            tools: steps
                .iter()
                .map(|step| WireTool {
                    verb: step.verb.clone(),
                    title: step.target.clone(),
                    status: match step.state {
                        StepState::Pending => ToolState::Pending,
                        StepState::Running => ToolState::Running,
                        StepState::Done => ToolState::Success,
                        StepState::Failed => ToolState::Error,
                    },
                    output_tail: tail(step.result.as_deref().unwrap_or_default(), OUTPUT_TAIL),
                })
                .collect(),
        },
        Block::Approval { id, tool, command, reason, state, .. } => WireBlock::Approval {
            id: id.clone(),
            headline: approval_headline(tool, reason),
            detail: head(command, DETAIL_CAP),
            state: card_state(state),
        },
        Block::Question { id, header, prompt, options, multi, answer, .. } => WireBlock::Question {
            id: id.clone(),
            prompt: if prompt.trim().is_empty() { header.clone() } else { head(prompt, DETAIL_CAP) },
            choices: options.iter().map(|o| o.label.clone()).collect(),
            multi: *multi,
            answered: answer.is_some(),
        },
        Block::Plan { id, items, state, .. } => WireBlock::Plan {
            id: id.clone(),
            items: items.clone(),
            state: match state {
                PlanState::Proposed => "proposed",
                PlanState::Accepted => "accepted",
                PlanState::Rejected => "rejected",
            }
            .into(),
        },
        Block::Todo { items } => WireBlock::Todo {
            items: items
                .iter()
                .map(|item| WireTodo {
                    label: item.label.clone(),
                    state: match item.state {
                        TodoState::Pending => "pending",
                        TodoState::Running => "running",
                        TodoState::Done => "done",
                    }
                    .into(),
                })
                .collect(),
        },
        Block::Error { title, detail, .. } => WireBlock::Error { title: title.clone(), detail: head(detail, DETAIL_CAP) },
        Block::Goal { objective, status, .. } => WireBlock::Goal { objective: objective.clone(), status: status.clone() },
        Block::Marker { kind, text } => WireBlock::Marker { text: marker_text(kind, text) },
        Block::Handoff { to_model, .. } => WireBlock::Marker { text: format!("Handed off to {to_model}") },
        Block::Generic { kind, text, .. } => {
            WireBlock::Generic { title: if text.trim().is_empty() { kind.clone() } else { head(text, 200) } }
        }
    }
}

pub(crate) fn approval_headline(tool: &str, reason: &str) -> String {
    let reason = reason.trim();
    if reason.is_empty() {
        format!("Allow {tool}?")
    } else {
        head(reason, 200)
    }
}

fn marker_text(kind: &MarkerKind, text: &str) -> String {
    if !text.trim().is_empty() {
        return text.to_owned();
    }
    match kind {
        MarkerKind::SessionStarted => "Session started",
        MarkerKind::HandOff { .. } => "Handed off",
        MarkerKind::ContextCompacted => "Context compacted",
        MarkerKind::PermissionModeChanged { .. } => "Permission mode changed",
        MarkerKind::TurnCancelled => "Stopped",
        MarkerKind::TurnRetracted => "Retracted",
        MarkerKind::ViewGap => "Earlier turns not shown",
        MarkerKind::ForkedFrom => "Forked",
    }
    .into()
}

fn card_state(state: &ApprovalState) -> CardState {
    match state {
        ApprovalState::Pending | ApprovalState::Approving => CardState::Pending,
        ApprovalState::AllowedOnce { .. } | ApprovalState::AllowedForSession { .. } | ApprovalState::AutoAllowed { .. } => {
            CardState::Allowed
        }
        ApprovalState::Denied | ApprovalState::AutoDenied { .. } => CardState::Denied,
        ApprovalState::Cancelled { .. } => CardState::Cancelled,
    }
}

fn project_tool(call: &ToolCall) -> WireTool {
    WireTool {
        verb: call.verb.clone(),
        title: call.target.clone(),
        status: match call.status {
            ToolStatus::Pending => ToolState::Pending,
            ToolStatus::Running => ToolState::Running,
            ToolStatus::Success => ToolState::Success,
            ToolStatus::Error => ToolState::Error,
            ToolStatus::Cancelled => ToolState::Cancelled,
        },
        output_tail: tail(&tool_output(&call.body), OUTPUT_TAIL),
    }
}

/// A tool's output as text, the way the card would show it.
fn tool_output(body: &ToolBody) -> String {
    match body {
        ToolBody::Shell { output_lines, .. } => output_lines.join("\n"),
        ToolBody::Read { output_lines, .. } => output_lines.join("\n"),
        ToolBody::Edit { diff } => diff
            .hunks
            .iter()
            .flat_map(|hunk| {
                std::iter::once(hunk.header.clone()).chain(hunk.lines.iter().map(|line| {
                    let mark = match line.kind {
                        DiffKind::Add => '+',
                        DiffKind::Del => '-',
                        DiffKind::Context => ' ',
                    };
                    format!("{mark}{}", line.text)
                }))
            })
            .collect::<Vec<_>>()
            .join("\n"),
        ToolBody::Search { hits } => {
            hits.iter().map(|h| format!("{}:{} {}", h.path, h.line, h.snippet)).collect::<Vec<_>>().join("\n")
        }
        ToolBody::Web { results, .. } => results.iter().map(|r| format!("{} — {}", r.title, r.url)).collect::<Vec<_>>().join("\n"),
        ToolBody::Browser { action, caption, .. } => caption.clone().unwrap_or_else(|| action.clone()),
        ToolBody::SubAgent { turns } => format!("{} turns", turns.len()),
        ToolBody::Mcp { result_json, .. } => result_json.clone(),
        ToolBody::None => String::new(),
    }
}

/// The files a turn's edits changed, merged by path, in first-seen order.
fn changed_files(blocks: &[Block]) -> Vec<WireFileChange> {
    let mut files: Vec<WireFileChange> = Vec::new();
    let mut note = |path: &str, kind: &str, plus: u32, minus: u32| match files.iter_mut().find(|f| f.path == path) {
        Some(file) => {
            file.plus += plus;
            file.minus += minus;
        }
        None => files.push(WireFileChange { path: path.into(), kind: kind.into(), plus, minus }),
    };
    let calls = blocks.iter().flat_map(|block| match block {
        Block::ToolCall { .. } => block.as_tool_call().into_iter().collect::<Vec<_>>(),
        Block::ToolGroup { calls, .. } => calls.clone(),
        _ => Vec::new(),
    });
    for call in calls {
        if let ToolBody::Edit { diff } = &call.body {
            if call.status != ToolStatus::Error && call.status != ToolStatus::Cancelled {
                note(&diff.path, "modified", diff.added, diff.removed);
            }
        }
    }
    for block in blocks {
        if let Block::Approval { changes, .. } = block {
            for diff in changes {
                note(&diff.path, "modified", diff.added, diff.removed);
            }
        }
    }
    files
}

/// The last `max` bytes of `text`, on a char boundary.
fn tail(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_owned();
    }
    let mut start = text.len() - max;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    text[start..].to_owned()
}

/// The first `max` bytes of `text`, on a char boundary.
pub(crate) fn head(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_owned();
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}

fn size(turn: &WireTurn) -> usize {
    serde_json::to_vec(turn).map_or(usize::MAX, |bytes| bytes.len())
}

/// Every cuttable string in a turn: tool outputs first (class 0), then texts
/// (class 1).
fn cuttables(turn: &mut WireTurn) -> Vec<(u8, &mut String)> {
    let mut out = Vec::new();
    for block in &mut turn.blocks {
        match block {
            WireBlock::Tool(tool) => out.push((0, &mut tool.output_tail)),
            WireBlock::ToolGroup { tools, .. } => out.extend(tools.iter_mut().map(|t| (0, &mut t.output_tail))),
            WireBlock::Text { text } | WireBlock::Thinking { text } => out.push((1, text)),
            _ => {}
        }
    }
    out
}

/// Cut the turn to [`TURN_CAP`]: halve the largest tool output, again and
/// again, then the largest text when no tool output is left to cut, and last
/// replace the largest remaining blocks by a short card.
fn fit(turn: &mut WireTurn) {
    let mut over = size(turn).saturating_sub(TURN_CAP);
    while over > 0 {
        let mut parts = cuttables(turn);
        let class = if parts.iter().any(|(c, s)| *c == 0 && !s.is_empty()) { 0 } else { 1 };
        let largest = parts.iter_mut().filter(|(c, _)| *c == class).max_by_key(|(_, s)| s.len()).filter(|(_, s)| !s.is_empty());
        let Some((_, largest)) = largest else {
            drop(parts);
            replace_largest_block(turn);
            over = size(turn).saturating_sub(TURN_CAP);
            if !turn.blocks.iter().any(|b| !matches!(b, WireBlock::Generic { .. })) {
                break;
            }
            continue;
        };
        // Cut what is over, but at most half of this string per step, so the
        // largest outputs shrink first and smaller ones are left alone.
        let len = largest.len();
        let keep = (len / 2).max(len.saturating_sub(over + 64));
        let kept = if class == 0 { tail(largest, keep) } else { head(largest, keep) };
        **largest = kept;
        turn.truncated = true;
        let now = size(turn).saturating_sub(TURN_CAP);
        over = now;
    }
}

/// Replace the largest block that is not already a cut card by one.
fn replace_largest_block(turn: &mut WireTurn) {
    let largest = turn
        .blocks
        .iter()
        .enumerate()
        .filter(|(_, b)| !matches!(b, WireBlock::Generic { .. }))
        .max_by_key(|(_, b)| serde_json::to_vec(b).map_or(0, |v| v.len()))
        .map(|(i, _)| i);
    if let Some(i) = largest {
        turn.blocks[i] = WireBlock::Generic { title: "Too large to show here".into() };
        turn.truncated = true;
    }
}
