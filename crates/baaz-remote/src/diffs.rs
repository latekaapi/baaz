//! A session's diffs from its own turns (`diff_files` / `diff_file`): the
//! Edit and Write tool diffs that ran, and an approval's proposed `changes`
//! for a path no edit in that turn touched. One entry per path, bounded.

use aui_protocol::{Block, Diff, DiffKind, Session, ToolStatus};

use crate::project::FRAME_CAP;
use crate::wire::{DiffEntry, DiffHunk, DiffLine, DIFF_LINE_CAP};

/// The most paths one `diff_files` lists.
pub const FILES_CAP: usize = 500;
/// Room kept in a frame for the message around the files or hunks.
const ROOM: usize = 2 * 1024;
/// One diff line's text past this is cut: a minified file is one line.
pub const LINE_TEXT_CAP: usize = 1024;

/// The diffs one turn's blocks carry, in order: the edits that ran, then
/// the approval changes for paths none of them touched (a pending or
/// refused one, whose edit never ran).
pub fn turn_diffs(blocks: &[Block]) -> Vec<Diff> {
    let mut out: Vec<Diff> = Vec::new();
    let calls = blocks.iter().flat_map(|block| match block {
        Block::ToolCall { .. } => block.as_tool_call().into_iter().collect::<Vec<_>>(),
        Block::ToolGroup { calls, .. } => calls.clone(),
        _ => Vec::new(),
    });
    for call in calls {
        if let aui_protocol::ToolBody::Edit { diff } = call.body {
            if call.status != ToolStatus::Error && call.status != ToolStatus::Cancelled {
                out.push(diff);
            }
        }
    }
    let edited: Vec<String> = out.iter().map(|d| d.path.clone()).collect();
    for block in blocks {
        if let Block::Approval { changes, .. } = block {
            out.extend(changes.iter().filter(|d| !edited.contains(&d.path)).cloned());
        }
    }
    out
}

/// Every diff of the turn `turn_id`, or of the whole session.
fn session_diffs(session: &Session, turn_id: Option<&str>) -> Vec<Diff> {
    session.turns.iter().filter(|turn| turn_id.is_none_or(|id| turn.id() == id)).flat_map(|turn| turn_diffs(turn.blocks())).collect()
}

/// The paths changed, one entry each with its lines summed, in first-seen
/// order; at most [`FILES_CAP`], and within one frame.
pub fn files(session: &Session, turn_id: Option<&str>) -> Vec<DiffEntry> {
    let mut files: Vec<DiffEntry> = Vec::new();
    for diff in session_diffs(session, turn_id) {
        match files.iter_mut().find(|f| f.path == diff.path) {
            Some(file) => {
                file.plus += diff.added;
                file.minus += diff.removed;
            }
            None => files.push(DiffEntry { path: diff.path, kind: "modified".into(), plus: diff.added, minus: diff.removed }),
        }
    }
    let mut room = FRAME_CAP - ROOM;
    let mut kept = Vec::new();
    for file in files.into_iter().take(FILES_CAP) {
        let bytes = serde_json::to_vec(&file).map_or(0, |b| b.len()) + 1;
        if bytes > room {
            break;
        }
        room -= bytes;
        kept.push(file);
    }
    kept
}

/// One path's hunks across the turn or session, in order: at most
/// [`DIFF_LINE_CAP`] lines, each cut at [`LINE_TEXT_CAP`], within one frame.
pub fn file(session: &Session, turn_id: Option<&str>, path: &str) -> Vec<DiffHunk> {
    let mut lines_left = DIFF_LINE_CAP;
    let mut room = FRAME_CAP - ROOM;
    let mut hunks = Vec::new();
    'diffs: for diff in session_diffs(session, turn_id).into_iter().filter(|d| d.path == path) {
        for hunk in diff.hunks {
            let header = crate::project::head(&hunk.header, LINE_TEXT_CAP);
            let mut out = DiffHunk { lines: Vec::new(), header };
            room = room.saturating_sub(out.header.len() + 32);
            for line in hunk.lines {
                let text = crate::project::head(&line.text, LINE_TEXT_CAP);
                let bytes = text.len() + 24;
                if lines_left == 0 || bytes > room {
                    if !out.lines.is_empty() {
                        hunks.push(out);
                    }
                    break 'diffs;
                }
                lines_left -= 1;
                room -= bytes;
                let k = match line.kind {
                    DiffKind::Add => "+",
                    DiffKind::Del => "-",
                    DiffKind::Context => " ",
                };
                out.lines.push(DiffLine { k: k.into(), text });
            }
            if !out.lines.is_empty() {
                hunks.push(out);
            }
        }
    }
    hunks
}
