//! Turning the folded session into transcript elements.
//!
//! Everything here is a pure function of `aui_protocol` data: a [`Turn`] or a
//! [`Block`] in, an element out, with the collapsed/expanded state of the
//! foldable cards handed in by the view and toggles handed back through one
//! closure. No component in here holds state or touches the wire — the fold is
//! the only source of truth, and the view re-renders it whole every frame.
//!
//! The approval and question cards are **live**: a choice
//! becomes `approval/decide`, an answer becomes `userInput/answer`, and both go
//! out through [`Cards`], which the session view fills in. A replayed capture
//! wires them up too — opening a preview and picking an option are local, and a
//! command that would reach the wire is refused with a banner rather than
//! quietly doing nothing.

use mcp_bridge::names;
use std::cell::RefCell;
use aui_tokens::TextRole;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use aui::transcript::{
    activity_group, answered_row, approval_card, assistant_turn, error_card, generic_item_card,
    goal_card, live_activity_row, marker_row, plan_card,
    question_card, thinking_block, todo_list, tool_card,
    tool_group, turn_fold, user_turn, AssistantTurnAction, GenericItemIntent,
    LinkTarget, MessageSelection, QuestionOutcome, SpanEvent,
    ToolCardIntent, ToolGroupData, ToolGroupIntent, TurnFoldIntent, UserTurnAction,
};
use aui_protocol::{
    ActivityState, Answer, ApprovalState, Block, Diff, DiffKind, DiffLine, HandoffState, Hunk, MarkerKind,
    PlanSection, PlanState, Step, ThinkingState, ToolBody, ToolCall, ToolKind, ToolStatus, Turn, TurnMeta,
};
use aui_icons::IconName;
use aui_motion::stream_reveal;
use gpui::{div, prelude::*, px, AnyElement, App, ElementId, SharedString, Window};
use gpui_kit::base::v_flex;
use crate::providers::{ProviderId, ProviderMark as _};
use crate::session::own_ask::desktop_card;

/// The library's batch for a sent turn's annotations.
fn annotation_batch(sent: &crate::sent::SentAnnotations) -> aui::transcript::AnnotationBatch {
    aui::transcript::AnnotationBatch {
        screenshot: sent.screenshot.clone(),
        size: sent.size,
        address: sent.address.clone(),
        notes: sent
            .notes
            .iter()
            .map(|n| aui::transcript::AnnotationNote { index: n.index, at: n.at, selector: n.selector.clone(), note: n.note.clone() })
            .collect(),
    }
}

/// What Baaz's own card for landing unproven work is filed under.
pub(crate) const UNPROVEN_LAND: &str = "task_land_unproven";

/// The question an approval title asks, per tool: what the tool would do,
/// not what the last tool did. A tool the table does not name asks by its
/// body kind (a command runs, a file is written), else by its name.
fn approval_question(kind: aui_protocol::ApprovalBodyKind, tool: &str) -> String {
    match tool {
        "Bash" => "Run this command".to_owned(),
        "Write" => "Write this file".to_owned(),
        "Edit" | "MultiEdit" => "Edit this file".to_owned(),
        "Read" => "Read this file".to_owned(),
        "WebFetch" => "Fetch this URL".to_owned(),
        "WebSearch" => transcript_core::Verbs::WEB_SEARCH.present.to_owned(),
        "Permissions" => "Change permissions".to_owned(),
        tool if is_terminal_tool_name(tool) => "Run this command in the terminal".to_owned(),
        UNPROVEN_LAND => "Bring in work that did not pass its check".to_owned(),
        tool if desktop_card(tool).is_some() => desktop_card(tool).map_or_else(String::new, |(question, _)| question.to_owned()),
        other => match kind {
            aui_protocol::ApprovalBodyKind::Command => "Run this command".to_owned(),
            aui_protocol::ApprovalBodyKind::FileWrite => "Write this file".to_owned(),
            aui_protocol::ApprovalBodyKind::Other => {
                let does = tool_does(other);
                does.chars().next().map(|first| first.to_uppercase().collect::<String>() + &does[first.len_utf8()..]).unwrap_or_default()
            }
        },
    }
}

/// What the call of a tool with no command, file or address of its own does,
/// in words: one of Baaz's own, or another MCP server's by its name
/// and whose it is.
fn tool_does(tool: &str) -> String {
    let (server, name) = transcript_core::approval::mcp_name(tool);
    if matches!(server, "baaz" | "") {
        let own = match name {
            names::BROWSER_ACT => "click or type on a web page",
            names::BROWSER_RUN => "run a script on a web page",
            names::BROWSER_TABS | names::BROWSER_NAVIGATE => "open a web page",
            names::BROWSER_FETCH => "fetch a web page",
            names::BROWSER_EMULATE => "show a web page at another size",
            names::BROWSER_UPLOAD => "upload a file to a web page",
            names::BROWSER_ASK => "ask you on a web page",
            names::MEMORY_SAVE | names::MEMORY_EDIT => "change the project's memory",
            names::CHANGES_REVERT => "undo changes to files",
            names::CHANGES_COMMENT => "comment on changes",
            names::CHANGES_COMMIT => "commit its changes",
            names::SKILLS_ADD => "add a skill",
            names::DELEGATE => "start another agent",
            names::TASK_SEND => "message an agent it started",
            names::TASK_STOP => "stop an agent it started",
            names::TASK_LAND => "bring in an agent's work",
            names::SESSION_SEND => "message another session",
            names::SESSION_WATCH => "watch another session",
            names::SESSION_NEW => "open a new session",
            names::SESSION_RENAME => "rename this session",
            names::SESSION_COMPACT => "shorten this session's history",
            names::SESSION_ARCHIVE => "archive this session",
            names::SESSION_CONTINUE_IN => "continue this session elsewhere",
            mcp_bridge::TOOL_RUN | mcp_bridge::TOOL_SEARCH => "use one of Baaz's tools",
            UNPROVEN_LAND => "use a worker's change",
            tool => desktop_card(tool).map_or("", |(_, what)| what),
        };
        if !own.is_empty() {
            return own.to_owned();
        }
    }
    let name = name.replace('_', " ");
    if server.is_empty() { format!("use {name}") } else { format!("use {name} from {server}") }
}

/// Whether `tool` names a baaz terminal tool on any lane: the muse lane's
/// bare `terminal_*` names and the Claude Code lane's `mcp__baaz__`
/// prefix. The approval title asks what the tool would do, so both
/// spellings map to the terminal verb.
fn is_terminal_tool_name(tool: &str) -> bool {
    transcript_core::is_terminal_tool(tool.strip_prefix("mcp__baaz__").unwrap_or(tool))
}

/// The pending question for one approval card: what is asked, never which
/// provider asks ("Write this file?") — the same words on
/// every provider.
pub fn approval_title(kind: aui_protocol::ApprovalBodyKind, tool: &str) -> String {
    format!("{}?", approval_question(kind, tool))
}

/// What a collapsible card needs from the view: which cards the person has
/// toggled away from their default, and where a click on a header goes.
///
/// The set holds **overrides**, not open cards, so a card whose default changes
/// under it — a reasoning trace collapses the moment it finishes — still honours
/// a person who opened it by hand.
pub struct Folds {
    pub terminal_asks: crate::session::own_ask::TerminalAsks,
    /// Keys (`"<turn id>:<block index>"`) of the cards toggled by hand.
    ///
    /// Shared, not copied: every one of these maps is read by the frame and
    /// written only by an intent, so a steady-state frame takes a refcount
    /// rather than rebuilding a collection per turn (finding `performance-3`).
    pub toggled: Rc<HashSet<String>>,
    /// Called with the key of the card whose header was clicked.
    pub toggle: ToggleHandler,
    /// Called when a plan card's action row is used. `None` renders the plan
    /// card read-only, which is what a replayed transcript wants.
    pub plan: Option<PlanHandler>,
    /// The live approval and question wiring. `None` renders both read-only.
    pub cards: Option<Cards>,
    /// Session id → the label the sidebar shows for it, so a `ForkedFrom`
    /// marker can name the session it came from rather than its uuid.
    pub titles: Rc<HashMap<String, String>>,
    /// Tool block id → what its truncated server-side output offers. Only
    /// blocks whose item carried `truncated: true` with an `outputRef` appear
    /// here; every other tool card keeps the plain fold toggle.
    pub full_output: Rc<HashMap<String, FullOutput>>,
    /// "Show full output" on a truncated tool card: the block's id, out. The
    /// card never fetches itself — the app pages `item/readOutput` on a
    /// background task and replaces the body on the server's result.
    pub show_full_output: Option<CardHandler>,
    /// D6 (docs/43 §2.9): a shell card's "N more lines" opens the full
    /// output as a view pushed on the right pane, instead of unfolding in
    /// place.
    pub open_output: Option<OutputHandler>,
    /// Draw the cards settled rather than entering, for a `--screenshot` run
    /// that renders a few frames and quits.
    pub at_rest: bool,
    /// The clock a frame formats turn ages against, read once per frame
    /// ([`transcript_now_ms`]) so one frame formats once.
    pub now_ms: u64,
    /// Turn ids whose copy button shows the success check: the app sets the
    /// id on the copy intent and clears it after the library's `COPY_HOLD`
    /// (`aui::transcript::COPY_HOLD`), which the code-block header honours
    /// on its own. Empty almost always, so the steady-state frame clones
    /// nothing per turn.
    pub copied: Rc<HashSet<String>>,
    /// Link clicks from markdown bodies (C5): URLs and workspace paths.
    pub link: Option<TurnLinkHandler>,
    /// Bottom-row actions on assistant turns, keyed by turn id (C6).
    pub assistant_action: Option<AssistantActionHandler>,
    /// Bottom-row actions on user turns: turn id plus its text (C6).
    pub user_action: Option<UserActionHandler>,
    /// user turns offer Branch (the provider forks), and how
    /// many branches start at each message, by its turn id.
    /// Edit is "edit and resend from here", a branch through the answer
    /// before the message (A-038), so it is offered with Branch only, and
    /// never on the session's first message (`first_message`), which has
    /// no answer before it.
    pub branchable: bool,
    pub first_message: Option<String>,
    pub branches: Rc<HashMap<String, u32>>,
    /// docs/87 18.9: the session's folder is not a git repository, so its
    /// branches share it; the count says so.
    pub branches_share_folder: bool,
    /// What each turn currently holds spanned, by turn id (C8b). Per turn
    /// because the library scopes cell keys to the markdown view that
    /// rendered them — one shared span would light up every turn at once.
    /// The markdown source is carried alongside so the map can be shared
    /// straight from the view rather than re-collected each frame. Keyed,
    /// not positional, so a span survives the transcript scrolling mid-drag.
    pub span_held: Rc<HashMap<String, (String, MessageSelection)>>,
    /// Span events out of the turns: turn id, that turn's markdown source,
    /// and the event, for the turn's drag session (C8b).
    pub span_event: Option<SpanEventHandler>,
    /// Tool-group header and per-call intents, keyed by the group's fold key (C8).
    pub tool_group: Option<ToolGroupActionHandler>,
    /// D51 live mirror: tool-call id → the block's last lines and whether
    /// it is still running, snapshotted once per frame by the session view
    /// from the terminal host. Empty under `--replay` (no host), where
    /// the card renders the folded result text instead.
    pub terminal_mirror: Rc<HashMap<String, TerminalMirror>>,
    /// Whether any terminal card's tab is still busy this frame: the
    /// session view holds one animation frame while true, so the mirror
    /// tracks arriving output — one repaint per frame, none once settled.
    pub terminal_live: bool,
    /// Skill loads, by skill name: the scope the landed catalog reports, so
    /// the quiet row reads "Loaded skill `name` · scope" (D63). Empty when
    /// the catalog knows no such skill — the scope is omitted, never
    /// guessed.
    pub skill_scopes: Rc<HashMap<String, String>>,
    /// A skill row's tap: the skill name, out to the Skills page. `None`
    /// renders the row read-only.
    pub open_skill: Option<SkillOpenHandler>,
    /// The live handoff wiring: the card's two intents. `None` renders the
    /// card read-only.
    pub handoff: Option<HandoffCards>,
    /// The destination marker's back-link to the source session. `None`
    /// renders the marker without its link.
    pub handoff_back: Option<HandoffBack>,
    /// docs/90 10.5: opens a session by id — a branch's first row links
    /// back to its source with it. `None` renders the row without its link.
    pub open_source: Option<CardHandler>,
    /// The session's workspace root, for shortening file-card paths
    /// through [`display_path`]. Display only: the blocks keep their full
    /// targets, so clicks, reveals and run-in-terminal are unchanged.
    pub workspace_root: String,
    /// B12: whether settled assistant turns fold their work behind one
    /// turn-fold row (default on). Off leaves every run expanded after
    /// settle, for people auditing agents live. The persisted Settings
    /// switch lives outside this module's scope: the view fills this from
    /// the layout global ([`crate::layout::LayoutGlobal::get`]) every frame.
    pub fold_finished_turns: bool,
    /// B12: the turn fold's `+N −M` chip: the turn id, out to the Changes
    /// view scoped to that turn (or the session without a per-turn
    /// checkpoint). `None` draws the chip without its tap.
    pub open_turn_diff: Option<CardHandler>,
    /// D4: what each user turn was sent with (pictures, files, quotation,
    /// annotation batch), by turn id — Baaz's own record (`crate::sent`).
    pub sent: Rc<HashMap<String, crate::sent::SentItem>>,
    /// D4: a sent picture or file was pressed: its path, out to the right
    /// pane (a picture previews, a file is revealed in Files).
    pub open_attachment: Option<CardHandler>,
    /// D4: a quote at the top of a bubble was pressed: the id of the turn it
    /// was quoted from, to scroll back to.
    pub scroll_to_turn: Option<QuoteClickHandler>,
    /// A sent quote's source span flashing now (docs/43 §0): its turn, the
    /// span, and the tint's strength (1 → 0). Painted where the turn holds
    /// no selection of its own.
    pub span_flash: Option<(String, MessageSelection, f32)>,
    /// Q1b: tool-call id → the wall time (epoch ms) its block first
    /// appeared: the session view's own map, shared (not copied) into
    /// every frame — a copy per frame grew with the session (docs/90
    /// 6.8). Live
    /// run rows tick from the run's first member start, never from summed
    /// durations; unknown ids fall back to the turn timestamp.
    pub tool_starts: Rc<HashMap<String, u64>>,
    /// the turns (by checkpoint ref component) whose fold row
    /// offers "Undo turn", and its tap (the turn id, out). `None` while
    /// nothing can be undone (a turn running, no checkpoints, a replay): no
    /// action is drawn.
    pub undo_turn: Option<(Rc<HashSet<String>>, CardHandler)>,
    /// turn id → the quiet note drawn under that undone turn.
    pub undone: Rc<HashMap<String, String>>,
    /// the find bar's marks by markdown view — a user turn's
    /// id, an assistant text block's [`block_key`]. Empty while the bar is
    /// closed (one shared map, nothing per frame).
    pub find_marks: Rc<HashMap<String, Rc<Vec<aui::transcript::FindMark>>>>,
}

/// Every tool-call id in `turns`, group members included, in turn order.
fn each_tool_call_id<'a>(turns: &'a [Rc<Turn>], mut f: impl FnMut(&'a str)) {
    for turn in turns {
        let Turn::Assistant { blocks, .. } = turn.as_ref() else { continue };
        for block in blocks {
            match block {
                Block::ToolCall { id, .. } => f(id),
                Block::ToolGroup { calls, .. } => calls.iter().for_each(|call| f(&call.id)),
                _ => {}
            }
        }
    }
}

/// [`refresh_tool_starts`] for the turns a streaming refresh rebuilt: new
/// calls get their first-seen time, and nothing is forgotten (the kept
/// turns above still hold theirs; a removal takes the full refresh).
///
/// The map is shared with the frame's [`Folds`] (docs/90 6.8): it is
/// written — and so copied, while a frame still holds it — only when a
/// call is new, never on a chunk that only grew text.
pub fn note_tool_starts(turns: &[Rc<Turn>], starts: &mut Rc<HashMap<String, u64>>, now_ms: u64) {
    each_tool_call_id(turns, |id| {
        if !starts.contains_key(id) {
            Rc::make_mut(starts).insert(id.to_owned(), now_ms);
        }
    });
}

/// Q1b: stamp first-seen wall times for every tool-call id in `turns`
/// (group members included) and drop ids that left the transcript, so the
/// map stays bounded by what is on screen. The session view calls this
/// where applied deltas materialise, with the frame's own clock. Like
/// [`note_tool_starts`], the shared map is written only when something
/// is new or gone.
pub fn refresh_tool_starts(turns: &[Rc<Turn>], starts: &mut Rc<HashMap<String, u64>>, now_ms: u64) {
    let mut seen = HashSet::new();
    each_tool_call_id(turns, |id| {
        seen.insert(id);
        if !starts.contains_key(id) {
            Rc::make_mut(starts).insert(id.to_owned(), now_ms);
        }
    });
    if starts.keys().any(|id| !seen.contains(id.as_str())) {
        Rc::make_mut(starts).retain(|id, _| seen.contains(id.as_str()));
    }
}

/// What a handoff card needs to talk back: "Open the new session" opens
/// the destination by id, "Cancel" aborts the move by the card's block id.
pub struct HandoffCards {
    /// Open a session by id: the marker's destination session.
    pub open: CardHandler,
    /// Cancel a move still in progress: the block's own id.
    pub cancel: CardHandler,
}

/// The destination marker's way back to the source session.
pub struct HandoffBack {
    /// The source session the link opens.
    pub source: String,
    /// Open it.
    pub open: CardHandler,
}

/// Whether a tool card is a skill load: a Read card whose verb is the
/// "Loaded skill" both folds mint (D63). The name is the card's target.
pub fn skill_load_name(call: &ToolCall) -> Option<&str> {
    match (&call.kind, call.verb.as_str(), call.target.trim()) {
        (ToolKind::Read, "Loaded skill", target) if !target.is_empty() => Some(target),
        _ => None,
    }
}

/// One frame's live mirror of a terminal tab's block (D51): the block's
/// last lines for the card body, and whether the tab is still busy.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TerminalMirror {
    /// The block's last lines, oldest first — at most
    /// [`TERMINAL_MIRROR_LINES`].
    pub lines: Vec<String>,
    /// The tab still holds a running block: the card keeps its live pill
    /// and the view keeps looking for new lines.
    pub live: bool,
}

/// How many of the block's last lines the terminal card mirrors (D51).
pub const TERMINAL_MIRROR_LINES: usize = 6;

/// A skill row's tap: the skill name, out. The view emits it as
/// [`crate::session::SessionEvent::OpenSkill`]; the application opens the
/// Skills page on that skill.
pub type SkillOpenHandler = Rc<dyn Fn(String, &mut Window, &mut App)>;

/// Whether a tool call is a terminal tool call (D51): a shell card whose
/// verb is the folds' terminal verb, on every lane. Only these cards get
/// the live mirror.
pub fn is_terminal_card(call: &ToolCall) -> bool {
    matches!(&call.kind, ToolKind::Shell)
        && (call.verb == TERMINAL_RUNNING_VERB || call.verb == TERMINAL_RAN_VERB)
}

/// The opening verb every lane's fold gives a terminal card.
pub const TERMINAL_RUNNING_VERB: &str = "Running in terminal";

/// The settled verb every lane's fold gives a terminal card.
pub const TERMINAL_RAN_VERB: &str = "Ran in terminal";

/// The tab a terminal target names (`"<command> · t1"`), when the result
/// named one. The suffix is the only channel the frozen tool-call shape
/// leaves the fold, so the parse is strict — a trailing `· t<digits>` —
/// and anything else is no tab rather than a wrong one.
pub fn terminal_tab_id(target: &str) -> Option<String> {
    let (_, tab) = target.rsplit_once('·')?;
    let tab = tab.trim();
    if tab.len() > 1 && tab.starts_with('t') && tab[1..].chars().all(|c| c.is_ascii_digit()) {
        Some(tab.to_owned())
    } else {
        None
    }
}

/// The command a terminal target ran: the target short of the tab suffix,
/// for matching the tab's block to mirror.
pub fn terminal_command(target: &str) -> String {
    match target.rsplit_once('·') {
        Some((command, tab)) if terminal_tab_id(target).is_some_and(|id| id == tab.trim()) => {
            command.trim_end().to_owned()
        }
        _ => target.to_owned(),
    }
}

/// X2: a Write/Edit card whose diff changes more than this many lines
/// starts closed (header + diffstat visible, body hidden); smaller edits
/// keep the open default. Changed lines are added + removed rows —
/// context rows are not changes.
pub const BIG_EDIT_CHANGED_LINES: usize = 12;

/// X2: an opened big diff draws at most this many rows of its first hunk,
/// then a final `… N more lines` row. The stored block keeps the whole
/// diff; only the copy handed to the card is cut.
pub const DIFF_DISPLAY_CAP: usize = 40;

/// X2: a shell card's header names at most this many characters of the
/// command's first line; the block keeps the whole command.
pub const COMMAND_TARGET_CHARS: usize = 160;

/// X2: whether a lone tool card starts open. A Write/Edit card with more
/// than [`BIG_EDIT_CHANGED_LINES`] changed lines starts closed — a
/// 233-line file write is a wall of text nobody asked to re-read — and so
/// does a tool server's call that worked; small edits and every other card
/// start open. The toggle
/// still persists through `folds` either way, so a person can open what
/// starts closed.
pub fn default_open(call: &ToolCall) -> bool {
    match &call.body {
        ToolBody::Edit { diff } => changed_lines(diff) <= BIG_EDIT_CHANGED_LINES,
        // What a tool was handed and answered is JSON for the agent: a click
        // away. One that failed says why.
        ToolBody::Mcp { .. } => call_failed(call),
        _ => true,
    }
}

/// The changed rows of a diff: every non-context row of every hunk.
fn changed_lines(diff: &Diff) -> usize {
    diff.hunks
        .iter()
        .flat_map(|hunk| hunk.lines.iter())
        .filter(|line| !matches!(line.kind, DiffKind::Context))
        .count()
}

/// X2: the diff a card actually draws: the first `cap` rows of the first
/// hunk, plus a final muted `… N more lines` context row when rows were
/// cut (`N` counts the first hunk's dropped rows; later hunks are kept).
/// Short diffs come back unchanged. The input is never mutated — the
/// caller draws this copy and the stored block keeps the full diff. aui
/// v0.3.1 offers no line-level "show all" affordance (its fold row only
/// covers further hunks), so the truncation plus the count is the whole
/// affordance for now.
pub fn display_diff(diff: &Diff, cap: usize) -> Diff {
    // Only an over-long FIRST hunk is cut; every later hunk stays, so the
    // library's own fold row still reaches them. Cutting at the first hunk
    // regardless dropped hunks 2..N of every multi-hunk edit (X2 review).
    let Some(first) = diff.hunks.first() else { return diff.clone() };
    if first.lines.len() <= cap {
        return diff.clone();
    }
    let omitted = first.lines.len() - cap;
    let mut lines: Vec<DiffLine> = first.lines.iter().take(cap).cloned().collect();
    lines.push(DiffLine {
        kind: DiffKind::Context,
        old_no: None,
        new_no: None,
        text: format!("\u{2026} {omitted} more lines"),
    });
    let mut hunks = vec![Hunk { header: first.header.clone(), lines }];
    hunks.extend(diff.hunks.iter().skip(1).cloned());
    Diff {
        path: diff.path.clone(),
        hunks,
        added: diff.added,
        removed: diff.removed,
    }
}

/// B8c: the [`session_edited_paths`] cache key the Changes pane holds on the
/// session view: (turn count, last turn's blocks, a sub-agent's own counted
/// in). No whole-session scan, so the shell render skips the O(all blocks)
/// walk on frames that do not show Changes, and on steady frames where the
/// key stands still.
pub fn edited_paths_cache_key(turns: &[Turn]) -> (usize, usize) {
    fn blocks_in(turn: &Turn) -> usize {
        let Turn::Assistant { blocks, .. } = turn else { return 0 };
        let nested = |body: &ToolBody| match body {
            ToolBody::SubAgent { turns } => turns.iter().map(blocks_in).sum(),
            _ => 0,
        };
        let inside: usize = blocks
            .iter()
            .map(|block| match block {
                Block::ToolCall { body, .. } => nested(body),
                Block::ToolGroup { calls, .. } => calls.iter().map(|call| nested(&call.body)).sum(),
                _ => 0,
            })
            .sum();
        blocks.len() + inside
    }
    (turns.len(), turns.last().map(blocks_in).unwrap_or(0))
}

/// D6: the files one assistant turn edited (its fold row's `+N −M` chip
/// opens these in Changes), in edit order.
pub fn turn_edited_paths(turns: &[Turn], turn_id: &str) -> Vec<String> {
    turns.iter().find(|t| t.id() == turn_id).map(|t| session_edited_paths(std::slice::from_ref(t))).unwrap_or_default()
}

/// B8b: the files these turns edited, in edit order: every Edit/Write tool
/// block's target, lone calls and grouped calls alike, a sub-agent's where
/// its own call stands (docs/90 11.7). Every lane folds its edit-family
/// tools — `apply_patch` included — to [`ToolKind::Edit`]/[`ToolKind::Write`],
/// so the kind is the whole filter; blank targets are skipped and repeats
/// keep their first position. What this cannot see (a shell edit, an MCP
/// tool) the Changes pane takes from the session's checkpoint.
pub fn session_edited_paths(turns: &[Turn]) -> Vec<String> {
    fn walk(turns: &[Turn], push: &mut impl FnMut(&ToolKind, &str)) {
        for turn in turns {
            let Turn::Assistant { blocks, .. } = turn else { continue };
            for block in blocks {
                match block {
                    Block::ToolCall { kind, target, body, .. } => {
                        push(kind, target);
                        if let ToolBody::SubAgent { turns } = body {
                            walk(turns, push);
                        }
                    }
                    Block::ToolGroup { calls, .. } => {
                        for call in calls {
                            push(&call.kind, &call.target);
                            if let ToolBody::SubAgent { turns } = &call.body {
                                walk(turns, push);
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    let mut seen = HashSet::new();
    let mut ordered = Vec::new();
    walk(turns, &mut |kind, target| {
        if !matches!(kind, ToolKind::Edit | ToolKind::Write) {
            return;
        }
        let path = target.trim();
        if path.is_empty() || !seen.insert(path.to_owned()) {
            return;
        }
        ordered.push(path.to_owned());
    });
    ordered
}

/// The files each agent turn's calls name, by turn id: `None` when
/// one of them may have touched any file — a command, an MCP server's tool,
/// an agent whose own calls are not here, a patch of several files.
pub fn turn_calls(turns: &[Turn]) -> crate::right_scopes::TurnCalls {
    fn call(kind: &ToolKind, target: &str, body: &ToolBody, files: u64, named: &mut Vec<String>) -> bool {
        match kind {
            ToolKind::Read | ToolKind::Search | ToolKind::Web | ToolKind::Browser => true,
            ToolKind::Edit | ToolKind::Write if files <= 1 && !target.trim().is_empty() => {
                named.push(target.trim().to_owned());
                true
            }
            ToolKind::SubAgent => matches!(body, ToolBody::SubAgent { turns } if !turns.is_empty() && turns.iter().all(|turn| calls(turn, named))),
            ToolKind::Shell | ToolKind::Edit | ToolKind::Write | ToolKind::Mcp { .. } => false,
        }
    }
    fn calls(turn: &Turn, named: &mut Vec<String>) -> bool {
        let Turn::Assistant { blocks, .. } = turn else { return true };
        let files = |stat: &Option<aui::protocol::DiffStat>| stat.as_ref().map_or(1, |stat| stat.files);
        blocks.iter().all(|block| match block {
            Block::ToolCall { kind, target, body, diff_stat, .. } => call(kind, target, body, files(diff_stat), named),
            Block::ToolGroup { calls, .. } => calls.iter().all(|one| call(&one.kind, &one.target, &one.body, files(&one.diff_stat), named)),
            Block::Activity { .. } => false,
            _ => true,
        })
    }
    let agents = turns.iter().filter(|turn| matches!(turn, Turn::Assistant { .. }));
    agents.map(|turn| {
        let mut named = Vec::new();
        let all = calls(turn, &mut named);
        (turn.id().to_owned(), all.then_some(named))
    }).collect()
}

/// Z6b: a file-card path for display. Inside the session's workspace
/// root it reads relative to the root (`crates/baaz/src/app.rs`); outside
/// it stays absolute but abbreviates `$HOME` to `~`. A sibling directory
/// sharing a string prefix (`/a/harness-int` vs root `/a/harness`) is
/// outside: the check is component-wise, through [`std::path::Path`].
/// Anything else — relative targets, patterns, blank — passes through
/// untouched. Display only: clicks and reveals keep the full path.
pub fn display_path(path: &str, workspace_root: &str, home: &str) -> String {
    let candidate = std::path::Path::new(path);
    if candidate.is_absolute() {
        let root = std::path::Path::new(workspace_root);
        // An empty root (a session with no workspace) or `/` contains every
        // absolute path; neither is a workspace to be relative to.
        let has_root = root.is_absolute() && root.parent().is_some();
        if let Some(relative) = has_root.then(|| candidate.strip_prefix(root).ok()).flatten() {
            if !relative.as_os_str().is_empty() {
                return relative.to_string_lossy().into_owned();
            }
            // The root itself: there is no relative remainder to show.
            return path.to_owned();
        }
        if !home.is_empty() {
            // `Path::strip_prefix` consumes the separator, so the
            // remainder is already relative (`other/file.rs`).
            if let Ok(rest) = candidate.strip_prefix(home) {
                if rest.as_os_str().is_empty() {
                    return "~".to_owned();
                }
                return format!("~/{}", rest.to_string_lossy());
            }
        }
    }
    path.to_owned()
}

/// The process `$HOME`, or empty when unset — the [`display_path`]
/// abbreviation then simply never fires.
fn home_dir() -> String {
    std::env::var_os("HOME").map(|home| home.to_string_lossy().into_owned()).unwrap_or_default()
}

/// A command in one line: several plain lines are several commands, joined
/// by `;` (a failed `curl` stood under "Ran ls -la"). A heredoc, an
/// open quote or a continued line ends it: what follows is not a command.
fn command_line(command: &str) -> String {
    let mut shown: Vec<&str> = Vec::new();
    for line in command.lines().map(str::trim).filter(|line| !line.is_empty()) {
        shown.push(line);
        let open_quote = ['\'', '"', '`'].iter().any(|quote| line.matches(*quote).count() % 2 == 1);
        if line.contains("<<") || line.ends_with('\\') || open_quote {
            break;
        }
    }
    shown.join("; ")
}

/// X2: the header target a shell card shows: the command in one line
/// ([`command_line`]), capped at [`COMMAND_TARGET_CHARS`] characters with `…`. A shell
/// heredoc otherwise makes the whole script the card's title. The block
/// keeps the full command — run-in-terminal still runs it whole. Z6b: a
/// non-shell card's target is a file path, shown through [`display_path`]
/// against the session workspace — the block keeps the full target, so
/// reveals and the terminal tab lookup still see the whole path. Covers
/// every lane: Codex, Claude Code and muse shell cards all render through
/// `tool_call_card`.
pub fn display_target(call: &ToolCall, workspace_root: &str, home: &str) -> String {
    if !matches!(call.kind, ToolKind::Shell) {
        return display_path(&call.target, workspace_root, home);
    }
    let first = command_line(&call.target);
    if first.chars().count() > COMMAND_TARGET_CHARS {
        let mut short: String = first.chars().take(COMMAND_TARGET_CHARS).collect();
        short.push('…');
        short
    } else {
        first
    }
}

/// A markdown link click: the target the library parsed out.
pub type TurnLinkHandler = Rc<dyn Fn(LinkTarget, &mut Window, &mut App)>;

/// An assistant turn's bottom-row action: the turn's id and what was pressed.
pub type AssistantActionHandler = Rc<dyn Fn(String, AssistantTurnAction, &mut Window, &mut App)>;

/// A user turn's bottom-row action: the turn's id, its text, and what was pressed.
pub type UserActionHandler = Rc<dyn Fn(String, String, UserTurnAction, &mut Window, &mut App)>;

/// A turn's span event: the turn's id, that turn's markdown source (so ⌘C
/// slices the exact view the person dragged in), and the event itself —
/// presses, hovers, releases and word/paragraph picks (C8b).
pub type SpanEventHandler = Rc<dyn Fn(String, String, SpanEvent, &mut Window, &mut App)>;

/// A tool group's intent: the group's fold key and what it asked for.
pub type ToolGroupActionHandler = Rc<dyn Fn(String, ToolGroupIntent, &mut Window, &mut App)>;

/// What a card header click reports: the key of the card that was clicked.
pub type ToggleHandler = Rc<dyn Fn(String, &mut Window, &mut App)>;

/// What the person chose on a plan card (spec §3.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlanAction {
    /// Restore the previous approval mode and implement the plan.
    Accept,
    /// Keep plan mode and go back to the composer.
    Refine,
    /// Restore the previous approval mode and do nothing else.
    Reject,
}

/// Called with the plan block's id and the action taken.
pub type PlanHandler = Rc<dyn Fn(String, PlanAction, &mut Window, &mut App)>;

/// An intent that names one card and nothing else: the block's id, out.
///
/// "Continue", "Skip", "Explain instead" and "Retry" all have this shape — the
/// card is the whole argument, because which card it was is the only thing the
/// app needs in order to know what to send.
pub type CardHandler = Rc<dyn Fn(String, &mut Window, &mut App)>;
/// A sent quote was pressed: its source turn and its words.
pub type QuoteClickHandler = Rc<dyn Fn(String, String, &mut Window, &mut App)>;

/// What the full-output view needs from a shell card.
#[derive(Clone, Debug)]
pub struct OutputOpen {
    /// The tool block's id (the full output is fetched by it).
    pub block_id: String,
    /// The command as it ran.
    pub command: String,
    pub exit: Option<i32>,
    pub duration_ms: Option<u64>,
    /// The lines the card holds (the whole output unless truncated).
    pub lines: Vec<String>,
    /// Still running.
    pub live: bool,
    /// The provider holds more than the card does.
    pub fetchable: bool,
}

/// Opens a card's full output.
pub type OutputHandler = Rc<dyn Fn(OutputOpen, &mut Window, &mut App)>;

/// An intent that names a card and a row inside it: `(block id, index)`.
///
/// An option was clicked; an option's preview was toggled.
pub type RowHandler = Rc<dyn Fn(String, usize, &mut Window, &mut App)>;

/// What a tool card offers when the server truncated its visible output but
/// kept the full bytes under an `outputRef`.
#[derive(Clone)]
pub struct FullOutput {
    /// The fold holds the item's `outputRef`, so a fetch would serve bytes.
    pub fetchable: bool,
    /// The fetch the app runs, and what it returned.
    pub state: FullOutputState,
}

/// Where a truncated tool card's full-output fetch stands.
#[derive(Clone)]
pub enum FullOutputState {
    /// Nothing fetched yet; the fold row fetches.
    Idle,
    /// Pages are arriving on the app's background task.
    Fetching,
    /// The server's bytes, as lines, with whether the 2 MiB cap cut them.
    Ready {
        lines: Vec<String>,
        capped: bool,
    },
}

/// A server-minted approval choice was pressed:
/// `(approvalId, choiceId, feedback)`.
pub type ChooseHandler = Rc<dyn Fn(String, String, Option<String>, &mut Window, &mut App)>;

/// Open (`Some(choiceId)`) or close (`None`) an approval's feedback field, by
/// `approvalId`.
pub type FeedbackToggleHandler = Rc<dyn Fn(String, Option<String>, &mut Window, &mut App)>;

/// Everything a pending approval or question card needs to be answerable.
///
/// It is one struct rather than a dozen parameters because the two cards share
/// the same shape: some state the app owns (what is selected, which field is
/// open), one element the app owns (the text field), and a handful of intents
/// out. The two `RefCell<Option<AnyElement>>` slots are the fields themselves:
/// only one card can have one open at a time, so the first card that matches
/// takes it.
pub struct Cards {
    /// A server-minted choice was pressed: `(approvalId, choiceId, feedback)`.
    pub choose: ChooseHandler,
    /// Open (`Some(choiceId)`) or close (`None`) an approval's feedback field.
    pub feedback_toggle: FeedbackToggleHandler,
    /// Which approval has a feedback field open, and for which choice.
    pub feedback_open: Option<(String, String)>,
    /// That field. Taken by the card that owns it.
    pub feedback_slot: RefCell<Option<AnyElement>>,
    /// What the field currently holds, so "Send" can carry it.
    pub feedback_text: String,
    /// An option row was clicked: `(question block id, option index)`.
    pub select: RowHandler,
    /// What is selected on each pending question, by block id.
    pub selections: HashMap<String, Vec<usize>>,
    /// An option's preview chevron: `(question block id, option index)`.
    pub toggle_preview: RowHandler,
    /// Which previews are open, by block id.
    pub previews: HashMap<String, Vec<usize>>,
    /// "Continue" on a question: its block id.
    pub answer: CardHandler,
    /// "Skip" on a question: its block id.
    pub skip: CardHandler,
    /// "Explain instead": the question's block id, or the confirmation of an
    /// already-open field.
    pub clarify: CardHandler,
    /// Which question has its clarification field open.
    pub clarify_open: Option<String>,
    /// That field.
    pub clarify_slot: RefCell<Option<AnyElement>>,
    /// How long each pending question has left, by block id, against how long
    /// it was given. The app ticks the clock; the card only draws it.
    pub countdowns: HashMap<String, (u64, u64)>,
    /// D4 wizard: a several-question prompt shows one question at a time.
    /// By block id, the question's step and whether it is the current one;
    /// a pending sibling that is not current draws nothing.
    pub wizard: HashMap<String, (aui::transcript::Wizard, bool)>,
    /// "Back" in a wizard: the block id of the question showing.
    pub back: CardHandler,
    /// "Retry" on an error card: the id of the turn that failed.
    pub retry: CardHandler,
    /// Remembered prompts eligible for a manual retry. Empty during an automatic retry.
    pub retryable_turns: HashSet<String>,
}

impl Folds {
    /// Whether the card at `key` is open, given what it does by default.
    fn open(&self, key: &str, default_open: bool) -> bool {
        default_open != self.toggled.contains(key)
    }
}

/// The key that identifies one block for folding and for its element id.
pub fn block_key(turn_id: &str, index: usize) -> String {
    format!("{turn_id}:{index}")
}

/// B12: the key that identifies one settled turn's fold row: the header
/// toggle and the row mapping share it, so expanding and row counts agree.
pub fn fold_key(turn_id: &str) -> String {
    format!("{turn_id}:fold")
}

/// B12: the key that identifies one live run's row: the run starting at
/// block `start` of `turn_id`.
pub fn live_key(turn_id: &str, start: usize) -> String {
    format!("{turn_id}:live:{start}")
}

/// B12: what a settled assistant turn folds to: one header row summarising
/// the work, the final answer outside it, and the kept-visible kinds
/// (denied approvals, unrecovered failures, answered questions,
/// plans/todos, handoff dividers/cards) staying out with the answer.
/// B12fix: cached per turn (see [`fold_plan_cached`]), so it is `Clone`.
#[derive(Clone, Debug)]
pub struct FoldPlan {
    /// Files read (read-family tool calls, group members included).
    pub reads: u32,
    /// Files edited or written, wherever they are: the fold row shows
    /// [`FoldPlan::work_in`], the session folder's share.
    pub edits: u32,
    /// Shell commands run.
    pub commands: u32,
    /// The turn's wall-clock time, from its meta.
    pub elapsed_ms: u64,
    /// Summed `+` lines over the turn's diff stats.
    pub diff_added: u64,
    /// Summed `−` lines over the turn's diff stats.
    pub diff_removed: u64,
    /// Each counted edit whose target is an absolute path, with its `+`
    /// and `−` lines: [`FoldPlan::work_in`] takes away those outside the
    /// session's folder (Claude Code's plan file, A-041).
    pub absolute_edits: Vec<(String, u64, u64)>,
    /// Block indices hidden while the fold is closed, in turn order:
    /// tool cards, groups, thinking, and interim prose.
    pub folded: Vec<usize>,
    /// Block indices that stay visible while closed, in turn order.
    pub visible: Vec<usize>,
    /// The final answer's block index: the last non-blank text block.
    /// Rendered after the fold, never inside it.
    pub answer: Option<usize>,
}

impl FoldPlan {
    /// The fold row's edits and diff lines for a session in `folder`: only
    /// files in it count. An empty `folder` (none known) counts them all.
    pub fn work_in(&self, folder: &str) -> (u32, u64, u64) {
        let mut work = (self.edits, self.diff_added, self.diff_removed);
        if folder.is_empty() {
            return work;
        }
        let folder = std::path::Path::new(folder);
        for (target, added, removed) in &self.absolute_edits {
            if !std::path::Path::new(target).starts_with(folder) {
                work.0 = work.0.saturating_sub(1);
                work.1 = work.1.saturating_sub(*added);
                work.2 = work.2.saturating_sub(*removed);
            }
        }
        work
    }
}

/// B12: whether an approval card stays visible after settle: only a
/// granted approval folds away. Pending, approving (stuck), denied and
/// refused approvals shaped the answer, so they stay out.
fn approval_folds(state: &ApprovalState) -> bool {
    matches!(state, ApprovalState::AllowedOnce { .. } | ApprovalState::AllowedForSession { .. } | ApprovalState::AutoAllowed { .. })
}

/// B12: count one tool call's family for the fold summary — only work
/// that happened: a call that succeeded, or a command that ran and exited
/// non-zero. A denied command or a write the mode refused did nothing,
/// and the summary read `ran 1 command` / `edited 1` for them; they stay visible as their own failed cards instead.
fn count_call(plan: &mut FoldPlan, call: &ToolCall) {
    let ran = match call.status {
        ToolStatus::Success => true,
        ToolStatus::Error => matches!(call.body, aui_protocol::ToolBody::Shell { exit_code: Some(_), .. }),
        _ => false,
    };
    if !ran {
        return;
    }
    let (added, removed) = call.diff_stat.as_ref().map_or((0, 0), |stat| (stat.added, stat.removed));
    match &call.kind {
        ToolKind::Read => plan.reads += 1,
        ToolKind::Edit | ToolKind::Write => {
            plan.edits += 1;
            if call.target.trim().starts_with('/') {
                plan.absolute_edits.push((call.target.trim().to_owned(), added, removed));
            }
        }
        // Answering a prompt or reading a tab ran no command.
        ToolKind::Shell if transcript_core::Verbs::is_terminal_other(&call.verb) => {}
        ToolKind::Shell => plan.commands += 1,
        _ => {}
    }
    plan.diff_added += added;
    plan.diff_removed += removed;
}

/// B12: whether a tool call keeps its own row even inside a settled turn:
/// an error or cancelled call is an unrecovered failure until proven
/// otherwise, so it stays visible.
fn call_failed(call: &ToolCall) -> bool {
    matches!(call.status, ToolStatus::Error | ToolStatus::Cancelled)
}

/// docs/90 7.9: an agent's screenshot is something to look at, not
/// work to count: its card (the picture in it) stays out of the fold.
/// Past [`SHOTS_SHOWN`] the earlier ones fold: a turn that took twelve
/// would stand three screens above its own answer.
fn shows_screenshot(call: &ToolCall) -> bool {
    matches!(&call.body, ToolBody::Browser { screenshot: Some(_), .. })
}

/// What a desktop screenshot's card says once its kept file is gone: the
/// driver keeps a session's pictures a day (`desktop_core::server::KEEP_IMAGES_FOR`).
pub(crate) const SHOT_REMOVED: &str = "Image removed after a day";

/// A finished desktop screenshot whose file under `desktop-runs/` is gone
/// was pruned: its card says so instead of drawing an empty stand-in with
/// nothing to open. Browser shots, kept elsewhere, are left as they are.
fn note_a_pruned_shot(body: &mut ToolBody, status: ToolStatus) {
    if matches!(status, ToolStatus::Pending | ToolStatus::Running) {
        return;
    }
    if let ToolBody::Browser { screenshot: Some(path), caption, .. } = body {
        let pruned = std::path::Path::new(path.as_str()).components().any(|part| part.as_os_str() == "desktop-runs") && !std::path::Path::new(path.as_str()).is_file();
        if pruned && caption.is_none() {
            *caption = Some(SHOT_REMOVED.to_owned());
        }
    }
}

/// How many of a finished turn's screenshots stay out of its fold: the last
/// ones, which show the end state.
const SHOTS_SHOWN: usize = 3;

/// docs/90 a `!` line is the person's own and they asked to see what
/// it printed: never counted as the agent's work, never folded. `$` is the
/// face both Muse's session shell and Baaz's own line take.
fn persons_shell_line(call: &ToolCall) -> bool {
    matches!(call.kind, ToolKind::Shell) && call.verb == "$"
}

/// a memory note saved or removed, or past sessions found,
/// is an outcome the person should see: its row stays out of the fold.
fn memory_outcome(call: &ToolCall) -> bool {
    if native_memory_note(call) {
        return true;
    }
    let ToolKind::Mcp { tool, .. } = &call.kind else { return false };
    let tool = tool.rsplit("__").next().unwrap_or(tool);
    call.status == ToolStatus::Success && matches!(tool, "memory_save" | "memory_edit" | "session_search")
}

/// docs/90 a provider's own subagent can outlive the turn that
/// started it. While it works its row stays in view: the turn's fold said
/// "Worked for 9 s" and the chat looked finished.
fn agent_at_work(call: &ToolCall) -> bool {
    matches!(call.kind, ToolKind::SubAgent) && call.status == ToolStatus::Running
}

/// docs/90 a worker's answer stands in its chat as its words, not
/// inside a closed row: "Full answer" in the lead's reply opened a chat that
/// only said "Reported." `None` when the worker wrote the answer out as well
/// (a text of its own at least half as long): then the report is work.
fn shown_report(blocks: &[Block], index: usize) -> Option<String> {
    let result = crate::tool_words::reported_result(&blocks.get(index)?.as_tool_call()?)?;
    let said = blocks.iter().any(|block| matches!(block, Block::Text { text, .. } if text.len() * 2 >= result.len()));
    (!said).then_some(result)
}

/// docs/90 6.5: a successful Write or Edit of a note in a project's
/// shared memory folder (Claude's own auto-memory, which every agent in
/// the project shares), told by the path's shape.
fn native_memory_note(call: &ToolCall) -> bool {
    call.status == ToolStatus::Success
        && matches!(call.kind, ToolKind::Write | ToolKind::Edit)
        && baaz_core::memory::is_shared_note_path(std::path::Path::new(&call.target))
}

/// B12fix: an empty Thinking block takes no row at all — live or
/// settled, folded or open. The folds already refuse to mint one (a
/// redacted trace is signature without utterance); this is the
/// transcript side of the same rule, for blocks built by hand.
pub fn is_empty_thinking(block: &Block) -> bool {
    matches!(block, Block::Thinking { text, .. } if text.trim().is_empty())
}

/// B12fix: what identifies a tool call for recovery: the tool's family
/// and what it worked on. A failed call followed later in the turn by a
/// successful call with the same identity recovered — the retry is the
/// visible outcome, so the failure folds.
fn tool_identity(call: &ToolCall) -> (std::mem::Discriminant<ToolKind>, &str, &str) {
    (std::mem::discriminant(&call.kind), call.verb.as_str(), call.target.as_str())
}

/// B12fix: whether a failed top-level tool call recovered later in the
/// turn: a successful call with the same tool identity sits past it.
/// Recovered failures fold; unrecovered ones stay visible. A page that would
/// not be read is no failure of the work once another is (docs/90
/// five refused fetches stood over a finished answer).
fn recovered_failure(blocks: &[Block], index: usize, call: &ToolCall) -> bool {
    let identity = tool_identity(call);
    let (reading, looking) = (reads_a_page(call), looks_around(call));
    blocks.iter().skip(index + 1).filter_map(|block| block.as_tool_call()).any(|later| {
        later.status == ToolStatus::Success && (tool_identity(&later) == identity || looking || (reading && reads_a_page(&later)))
    })
}

/// Whether `call` is a command that only looks (`cat brief.md; ls AGENTS.md`):
/// a file it did not find is an answer, not a failure of the work, once the
/// agent went on. A command this cannot read through is not.
fn looks_around(call: &ToolCall) -> bool {
    if !matches!(call.body, ToolBody::Shell { .. }) {
        return false;
    }
    // Quoted text is an argument: a pattern's `|` or `>` is no operator.
    let mut bare = String::new();
    let mut quote = None;
    for c in call.target.chars() {
        match quote {
            Some(open) if c == open => quote = None,
            Some('"') if matches!(c, '$' | '`') => return false,
            Some(_) => {}
            None if matches!(c, '"' | '\'') => quote = Some(c),
            None => bare.push(c),
        }
    }
    let bare = bare.replace("2>/dev/null", " ").replace("2>&1", " ");
    if quote.is_some() || bare.contains(['>', '<', '`', '$', '(']) {
        return false;
    }
    let mut steps = bare.split([';', '|', '&', '\n']).map(str::trim).filter(|step| !step.is_empty()).peekable();
    steps.peek().is_some()
        && steps.all(|step| {
            let mut words = step.split_whitespace();
            match words.next() {
                Some("cat" | "cd" | "echo" | "file" | "grep" | "head" | "ls" | "pwd" | "rg" | "stat" | "tail" | "test" | "true" | "wc" | "which") => true,
                Some("git") => matches!(words.next(), Some("status" | "log" | "diff" | "show" | "ls-files" | "rev-parse")),
                Some("sed") => words.next() == Some("-n"),
                _ => false,
            }
        })
}

/// Whether `call` is an agent reading the web with Baaz's browser.
fn reads_a_page(call: &ToolCall) -> bool {
    matches!(&call.kind, ToolKind::Mcp { server, tool } if server == "baaz" && matches!(tool.as_str(), "browser_fetch" | "browser_read" | "browser_navigate"))
}

/// A final reply this short leans on what was said before it.
const SHORT_ANSWER_CHARS: usize = 160;
/// Prose shorter than this before the answer is narration ("Let me
/// check…"), which folds with the work.
const LEAD_MIN_CHARS: usize = 80;

/// The prose block that stays beside a short answer (A-049): the reply to
/// "tell me the file names" said them in a block before its last tool call
/// ("Created notes2.md and data2.csv…") and closed on "Both files are
/// untracked…", so the fold hid the answer. When the final answer is short
/// and the last earlier prose block says more than it (and more than a
/// line of narration), that block stays visible too.
fn answer_lead(blocks: &[Block], answer: Option<usize>) -> Option<usize> {
    let answer = answer?;
    let Some(Block::Text { text: last, .. }) = blocks.get(answer) else { return None };
    let last = last.trim().chars().count();
    if last > SHORT_ANSWER_CHARS {
        return None;
    }
    blocks[..answer].iter().enumerate().rev().find_map(|(index, block)| match block {
        Block::Text { text, .. } if !text.trim().is_empty() => Some((index, text.trim().chars().count())),
        _ => None,
    })
    .filter(|(_, len)| *len > last && *len >= LEAD_MIN_CHARS)
    .map(|(index, _)| index)
}

/// B12: the fold plan for one assistant turn, or `None` when the turn gets
/// no fold row: user turns, and assistant turns with no tool activity
/// (a fold must hide something).
///
/// B12fix answer rule: the answer is the trailing Text block(s) after the
/// last non-Text block. A turn ending on prose answers with its last
/// non-blank trailing text (earlier trailing texts stay out with it); a
/// turn ending on a tool or an error has no separate answer — the last
/// non-blank Text stays visible in its original position along with the
/// ending failure. The old rule (last non-empty Text anywhere) put the
/// answer before kept-visible blocks that came after it. A short answer
/// keeps a substantive prose block before it visible too ([`answer_lead`]).
pub fn fold_plan(turn: &Turn) -> Option<FoldPlan> {
    let Turn::Assistant { blocks, meta, .. } = turn else { return None };
    if !blocks.iter().any(|block| match block {
        Block::ToolCall { .. } => block.as_tool_call().is_some_and(|call| !persons_shell_line(&call)),
        Block::ToolGroup { .. } => true,
        _ => false,
    }) {
        return None;
    }
    let mut plan = FoldPlan {
        reads: 0,
        edits: 0,
        commands: 0,
        elapsed_ms: meta.duration_ms,
        diff_added: 0,
        diff_removed: 0,
        absolute_edits: Vec::new(),
        folded: Vec::new(),
        visible: Vec::new(),
        answer: None,
    };
    // Where the prose tail starts: past the last non-Text block. `None`
    // is an all-text turn, which returns `None` above (no tool activity),
    // so the tail always has a head here.
    let last_non_text = blocks.iter().rposition(|block| !matches!(block, Block::Text { .. }));
    let ends_on_text = matches!(blocks.last(), Some(Block::Text { .. }));
    // The last non-blank Text anywhere: the answer candidate when the
    // turn ends on prose, the kept-visible prose when it ends on a tool.
    let last_text = blocks.iter().enumerate().rev().find_map(|(index, block)| match block {
        Block::Text { text, .. } if !text.trim().is_empty() => Some(index),
        _ => None,
    });
    if ends_on_text {
        // The final answer: the last text block with anything to say. An
        // all-blank tail is not an answer — it folds away with the work.
        plan.answer = last_text;
    }
    let lead = answer_lead(blocks, plan.answer);
    // Q1c: one covered call per approval card, hidden in every turn
    // state — the approval card stands for it. The command still counts
    // (it ran or was attempted), so the header stays honest; it takes
    // no folded or visible row, settled or live.
    let covers = approval_pairs(blocks);
    let covered = covered_blocks(blocks);
    // An approval whose call then failed stays out of the fold: the call
    // itself is hidden, so the card is the only place the failure shows.
    let failed_cards: HashSet<usize> = covers
        .iter()
        .filter(|(_, call)| {
            blocks[*call]
                .as_tool_call()
                .is_some_and(|tool| call_failed(&tool) && !recovered_failure(blocks, *call, &tool))
        })
        .map(|(card, _)| *card)
        .collect();
    for (index, block) in blocks.iter().enumerate() {
        if Some(index) == plan.answer {
            continue;
        }
        // An empty Thinking block takes no row: excluded from both lists,
        // so neither the closed mapping nor the open one addresses it.
        if is_empty_thinking(block) {
            continue;
        }
        match block {
            Block::ToolCall { .. } => {
                let call = block.as_tool_call().expect("matched ToolCall");
                if persons_shell_line(&call) {
                    plan.visible.push(index);
                    continue;
                }
                count_call(&mut plan, &call);
                if covered.contains(&index) {
                    continue;
                }
                if (call_failed(&call) && !recovered_failure(blocks, index, &call)) || memory_outcome(&call) || shows_screenshot(&call) || shown_report(blocks, index).is_some() || agent_at_work(&call) {
                    plan.visible.push(index);
                } else {
                    plan.folded.push(index);
                }
            }
            Block::ToolGroup { calls, .. } => {
                for call in calls {
                    count_call(&mut plan, call);
                }
                // A group with a failed call stays visible (collapsed, so
                // its header and preview name the failure): the fold row
                // counts reads/edits/commands only and would hide it.
                if calls.iter().any(call_failed) {
                    plan.visible.push(index);
                } else {
                    plan.folded.push(index);
                }
            }
            block if compact_exit(block).is_some() => plan.folded.push(index),
            Block::Thinking { .. } | Block::Generic { .. } => {
                plan.folded.push(index);
            }
            Block::Text { text, .. } => {
                if text.trim().is_empty() {
                    plan.folded.push(index);
                } else if Some(index) == lead {
                    plan.visible.push(index);
                } else if ends_on_text {
                    // Trailing prose stays out with the answer; interim
                    // prose (before the tail's head) folds.
                    let in_tail = last_non_text.is_none_or(|head| index > head);
                    if in_tail {
                        plan.visible.push(index);
                    } else {
                        plan.folded.push(index);
                    }
                } else {
                    // No answer: only the last Text stays visible, in its
                    // original position with the ending failure; earlier
                    // prose folds.
                    if Some(index) == last_text {
                        plan.visible.push(index);
                    } else {
                        plan.folded.push(index);
                    }
                }
            }
            Block::Approval { .. } if covered.contains(&index) => {}
            Block::Approval { state, .. } => {
                if approval_folds(state) && !failed_cards.contains(&index) {
                    plan.folded.push(index);
                } else {
                    plan.visible.push(index);
                }
            }
            // Kept visible after settle: failures, answered questions,
            // plans/todos, handoff dividers/cards, activity and summaries.
            Block::Error { .. }
            | Block::Question { .. }
            | Block::Plan { .. }
            | Block::Todo { .. }
            | Block::Marker { .. }
            | Block::Handoff { .. }
            | Block::Activity { .. }
            | Block::Goal { .. } => plan.visible.push(index),
        }
    }
    let shots: Vec<usize> = plan
        .visible
        .iter()
        .copied()
        .filter(|&index| blocks[index].as_tool_call().is_some_and(|call| shows_screenshot(&call) && !call_failed(&call)))
        .collect();
    if let Some(earlier) = shots.len().checked_sub(SHOTS_SHOWN).filter(|&earlier| earlier > 0) {
        let earlier = &shots[..earlier];
        plan.visible.retain(|index| !earlier.contains(index));
        plan.folded.extend(earlier);
        plan.folded.sort_unstable();
    }
    Some(plan)
}

/// B12fix: a cheap fingerprint of a turn's blocks, so the cached fold
/// plan notices in-place updates (a running call settling, a failure
/// landing) that keep the block count: kind per index, failure state,
/// and text length. Part of the cache key beside the specified four.
fn blocks_fingerprint(blocks: &[Block]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for block in blocks {
        match block {
            Block::ToolCall { .. } => {
                let call = block.as_tool_call().expect("matched ToolCall");
                0u8.hash(&mut hasher);
                tool_identity(&call).hash(&mut hasher);
                (call_failed(&call) as u8).hash(&mut hasher);
                (memory_outcome(&call) as u8).hash(&mut hasher);
                crate::tool_words::reported_result(&call).is_some().hash(&mut hasher);
                agent_at_work(&call).hash(&mut hasher);
            }
            Block::ToolGroup { calls, .. } => {
                1u8.hash(&mut hasher);
                calls.len().hash(&mut hasher);
                calls.iter().filter(|call| call_failed(call)).count().hash(&mut hasher);
            }
            Block::Thinking { text, .. } => {
                2u8.hash(&mut hasher);
                text.len().hash(&mut hasher);
            }
            Block::Text { text, .. } => {
                3u8.hash(&mut hasher);
                text.len().hash(&mut hasher);
            }
            Block::Approval { state, .. } => {
                4u8.hash(&mut hasher);
                approval_folds(state).hash(&mut hasher);
            }
            other => {
                5u8.hash(&mut hasher);
                std::mem::discriminant(other).hash(&mut hasher);
            }
        }
    }
    hasher.finish()
}

/// B12fix: the cached fold plan for one assistant turn: `None` for turns
/// with no plan, exactly like [`fold_plan`]. Keyed by turn id, block
/// count, busyness (settled or live), the fold's toggled state, and a
/// fingerprint of the blocks — so steady-state rebuilds skip the walk
/// while an in-place update (a settle, a failure) still re-plans. Bounded:
/// past the cap the least recently used half is dropped.
/// B12fix: what the per-turn fold cache holds, keyed by turn id, block
/// count, busyness, toggled state and block fingerprint.
type FoldCache = HashMap<(String, usize, bool, bool, u64), (Option<FoldPlan>, u64)>;

pub fn fold_plan_cached(turn: &Turn, settled: bool, toggled: &HashSet<String>) -> Option<FoldPlan> {
    use std::cell::RefCell;
    use std::collections::HashMap;
    thread_local! {
        static FOLD_CACHE: RefCell<FoldCache> = RefCell::new(HashMap::new());
        static FOLD_CLOCK: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    }
    const FOLD_CACHE_CAP: usize = 512;
    let Turn::Assistant { id, blocks, .. } = turn else { return None };
    let key = (
        id.clone(),
        blocks.len(),
        settled,
        toggled.contains(&fold_key(id)),
        blocks_fingerprint(blocks),
    );
    let now = FOLD_CLOCK.with(|clock| {
        clock.set(clock.get() + 1);
        clock.get()
    });
    let hit = FOLD_CACHE.with(|cache| {
        cache.borrow_mut().get_mut(&key).map(|(plan, used)| {
            *used = now;
            plan.clone()
        })
    });
    if let Some(hit) = hit {
        return hit;
    }
    let plan = fold_plan(turn);
    FOLD_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        if cache.len() >= FOLD_CACHE_CAP {
            // Least recently used half out, not the whole cache: clearing
            // made every frame of a long transcript a miss once more than
            // the cap's turns had been seen.
            let mut ages: Vec<u64> = cache.values().map(|(_, used)| *used).collect();
            ages.sort_unstable();
            let cutoff = ages[ages.len() / 2];
            cache.retain(|_, (_, used)| *used > cutoff);
        }
        cache.insert(key, (plan.clone(), now));
    });
    plan
}

/// B12: one live run of tool calls: consecutive quiet calls with no prose
/// between them, drawn as one [`live_activity_row`] naming the current
/// (last) call.
pub struct LiveRun {
    /// The run's block indices, in turn order; the current call is last.
    pub blocks: Vec<usize>,
    /// Waiting, a present-tense action, or the finished action.
    pub verb: String,
    /// What the current call works on.
    pub target: String,
    /// Whether the current call is a command, whose target is drawn as it
    /// is; another's path reads relative to the session's folder, as on its
    /// settled card ([`display_path`]).
    pub command: bool,
    /// Calls before the current one in the run.
    pub earlier: usize,
    /// The run's wall-clock time, saturating at the frame's clock.
    pub elapsed_ms: u64,
    /// Spin and tick only while working without a pending decision.
    pub running: bool,
    /// A row awaiting the person shows neither a spinner nor a check.
    pub waiting: bool,
}

/// B12: present-tense verb and target naming one tool call on a live row.
///
/// Q1: the progressive verb ("Running") names only a call still in
/// flight. A finished call reads in its settled tense — the card's own
/// verb, which every fold writes past-tense on completion ("Ran",
/// "Searched", "Read") — so a finished shell never reads "Running".
///
/// docs/90 2.10: a call waiting on the person (Pending: its own
/// card, or queued behind another call's card) reads "Waiting to …",
/// never "Running" and never its past tense.
pub fn run_verb_target(call: &ToolCall) -> (String, String) {
    if let Some((verb, target)) = crate::tool_words::own_tool_words(call) {
        let waits = call.status == ToolStatus::Pending && crate::tool_words::terminal_input(call).is_some();
        return (if waits { "Waiting".into() } else { verb }, target);
    }
    if call.status == ToolStatus::Pending {
        let verb = match &call.kind {
            ToolKind::Shell => "Waiting to run",
            ToolKind::Read => "Waiting to read",
            ToolKind::Edit => "Waiting to edit",
            ToolKind::Write => "Waiting to write",
            _ => "Waiting",
        };
        return (verb.to_owned(), call.target.clone());
    }
    if call.status != ToolStatus::Running || transcript_core::Verbs::is_terminal_other(&call.verb) {
        return (call.verb.clone(), call.target.clone());
    }
    let target = call.target.clone();
    let verb = match &call.kind {
        ToolKind::Read => "Reading",
        ToolKind::Search => "Searching",
        ToolKind::Shell => "Running",
        ToolKind::Edit => "Editing",
        ToolKind::Write => "Writing",
        ToolKind::Web => "Loading",
        ToolKind::Browser => "Browsing",
        ToolKind::SubAgent => "Delegating",
        ToolKind::Mcp { .. } => "Using",
    };
    (verb.to_owned(), target)
}

/// B12fix: whether a tool call joins a live run: quiet reads, searches
/// and MCP calls. Edits, sub-agent delegations and failures keep their
/// own cards because the person may act on them. Shells join unless they
/// are still running past the ~2 s line — a finished command (even a slow
/// one) joins the run; only a command RUNNING long gets its own card, so
/// the wait reads as running, never hung.
fn call_joins_run(call: &ToolCall) -> bool {
    if call_failed(call) || crate::tool_words::reported_result(call).is_some() {
        return false;
    }
    match &call.kind {
        ToolKind::Read | ToolKind::Search | ToolKind::Mcp { .. } => true,
        ToolKind::Shell => {
            !(call.status == ToolStatus::Running && call.duration_ms.is_some_and(|ms| ms > 2_000))
        }
        ToolKind::Edit | ToolKind::Write | ToolKind::Web | ToolKind::Browser | ToolKind::SubAgent => {
            false
        }
    }
}

/// B12fix: whether a tool group joins a live run: every member joins on
/// its own. A group with an edit, a failure or a long-running command
/// keeps its own card; a quiet group (the muse lane's read runs) folds
/// into the run like its members would.
fn group_joins_run(calls: &[ToolCall]) -> bool {
    !calls.is_empty() && calls.iter().all(call_joins_run)
}

/// Q1: whether an approval card already shows a shell call's command, so
/// the call earns no separate live run row beside it. The card carries
/// its own request id, never the tool call's, so the join is the exact
/// command text.
fn approval_covers(approval_command: &str, target: &str) -> bool {
    let target = target.trim();
    if target.is_empty() {
        return false;
    }
    approval_command.trim() == target
}

/// Whether the approval card `card` asked for the call in `block`: the same
/// id (Codex files both under the item), the same command, or the same file
/// for an edit.
fn asked_for(card: &Block, block: Option<&Block>) -> bool {
    let Block::Approval { id, tool, command, body_kind, .. } = card else { return false };
    let Some(call) = block.and_then(|block| block.as_tool_call()) else { return false };
    if !id.is_empty() && *id == call.id {
        return true;
    }
    match &call.kind {
        ToolKind::Shell => approval_covers(command, &call.target),
        ToolKind::Edit | ToolKind::Write => *body_kind == aui_protocol::ApprovalBodyKind::FileWrite && same_file(command, &call.target),
        // A card names the tool in its CLI's own spelling: `baaz/browser_run`,
        // `mcp__baaz__browser_run`, or the tool alone.
        ToolKind::Mcp { tool: called, .. } => {
            tool.strip_suffix(called.as_str()).is_some_and(|head| head.is_empty() || head.ends_with('/') || head.ends_with("__"))
        }
        _ => false,
    }
}

/// Whether two ways of writing a path name one file: the same words, or one
/// is the other's end.
fn same_file(a: &str, b: &str) -> bool {
    let (a, b) = (a.trim(), b.trim());
    let ends = |long: &str, short: &str| long.strip_suffix(short).is_some_and(|head| head.ends_with('/'));
    !a.is_empty() && !b.is_empty() && (a == b || ends(a, b) || ends(b, a))
}

/// Q1b: the block indices an approval and its call leave out, one of each
/// pair: a call and the card that asked for it are one row. The card
/// stands for the call, except that an allowed edit or tool is its own row,
/// with its changed lines or its result, and the card goes.
///
/// Each approval covers a single call: the nearest matching call at or
/// before the card (the live wire cards the `tool_use` before its
/// `can_use_tool`) else the first matching call after it. A later re-run of
/// the same command matches no unconsumed approval, so it keeps its own row.
fn covered_blocks(blocks: &[Block]) -> HashSet<usize> {
    approval_pairs(blocks).into_iter().map(|(card, call)| if call_shows(blocks, card, call) { card } else { call }).collect()
}

/// Whether the pair is an edit or a tool the person (or a rule) allowed.
fn call_shows(blocks: &[Block], card: usize, call: usize) -> bool {
    matches!(&blocks[card], Block::Approval { state, .. } if approval_folds(state))
        && blocks[call].as_tool_call().is_some_and(|call| matches!(call.kind, ToolKind::Edit | ToolKind::Write | ToolKind::Mcp { .. }))
}

/// [`covered_blocks`]'s `(approval index, call index)` pairs, so the fold
/// can tell which card stands for which call.
fn approval_pairs(blocks: &[Block]) -> Vec<(usize, usize)> {
    let mut taken = HashSet::new();
    let mut pairs = Vec::new();
    for (at, card) in blocks.iter().enumerate().filter(|(_, block)| matches!(block, Block::Approval { .. })) {
        let hit = (0..at)
            .rev()
            .chain(at + 1..blocks.len())
            .find(|index| !taken.contains(index) && asked_for(card, blocks.get(*index)));
        if let Some(index) = hit {
            taken.insert(index);
            pairs.push((at, index));
        }
    }
    pairs
}

/// B12fix: partition one turn's blocks into live runs: maximal runs of
/// consecutive joinable tool calls — quiet calls and quiet groups, even a
/// lone one, which still earns the live row. Edits, failures,
/// long-running commands and prose break the run and render as their own
/// rows. Only live turns collapse; settled turns fold instead (see
/// [`fold_plan`]).
pub fn live_runs(turn: &Turn, now_ms: u64, starts: &HashMap<String, u64>) -> Vec<LiveRun> {
    live_runs_with_asks(turn, now_ms, starts, &Default::default())
}

pub(crate) fn live_runs_with_asks(turn: &Turn, now_ms: u64, starts: &HashMap<String, u64>, asks: &crate::session::own_ask::TerminalAsks) -> Vec<LiveRun> {
    let Turn::Assistant { blocks, timestamp, .. } = turn else { return Vec::new() };
    // Q1b: one covered call per approval card, hidden outright — the card
    // is the row, never a second card beside it, and the hidden call
    // splits no run around itself.
    let covered = covered_blocks(blocks);
    let mut runs = Vec::new();
    let mut current: Vec<usize> = Vec::new();
    let flush = |current: &mut Vec<usize>, runs: &mut Vec<LiveRun>| {
        if current.is_empty() {
            return;
        }
        let blocks_taken = std::mem::take(current);
        let mut run_ms = 0u64;
        let mut counted_to = 0u64;
        let mut running = false;
        let mut live_call: Option<ToolCall> = None;
        let mut last_call: Option<ToolCall> = None;
        let mut first_id: Option<String> = None;
        for index in &blocks_taken {
            let member: Vec<ToolCall> = match blocks.get(*index) {
                Some(Block::ToolCall { .. }) => {
                    vec![blocks[*index].as_tool_call().expect("matched ToolCall")]
                }
                Some(Block::ToolGroup { calls, .. }) => calls.clone(),
                _ => Vec::new(),
            };
            for call in member {
                if first_id.is_none() {
                    first_id = Some(call.id.clone());
                }
                // Q1b: a finished member contributes its measured duration;
                // an unmeasured finished call contributes nothing.
                // calls that ran side by side count their time once.
                let took = call.duration_ms.unwrap_or(0);
                run_ms = run_ms.saturating_add(match starts.get(&call.id) {
                    Some(start) => {
                        let end = start.saturating_add(took);
                        let more = end.saturating_sub(counted_to.max(*start));
                        counted_to = counted_to.max(end);
                        more
                    }
                    None => took,
                });
                if call.status == ToolStatus::Running {
                    running = true;
                    live_call = Some(call.clone());
                }
                last_call = Some(call);
            }
        }
        let Some(last) = last_call else { return };
        if running {
            // Q1b: a run with anything still in flight ticks from the
            // run's first member start — never the turn start plus
            // measured durations, which reads older than the turn itself.
            // Unknown ids fall back to the turn timestamp, and the tick
            // never exceeds the turn's own age.
            let first_start = first_id
                .as_deref()
                .and_then(|id| starts.get(id).copied())
                .or(*timestamp)
                .unwrap_or(now_ms);
            run_ms = now_ms.saturating_sub(first_start);
            if let Some(sent) = timestamp {
                run_ms = run_ms.min(now_ms.saturating_sub(*sent));
            }
        }
        // The last call still in flight speaks for the row; all finished
        // reads the last call's settled (past-tense) verb.
        let speaker = live_call.unwrap_or(last);
        let (verb, target) = run_verb_target(&speaker);
        let waiting = speaker.status == ToolStatus::Pending || asks.waiting(&speaker);
        runs.push(LiveRun {
            earlier: blocks_taken.len() - 1,
            blocks: blocks_taken,
            verb: if waiting && running { "Waiting".into() } else { verb },
            target,
            command: matches!(speaker.kind, ToolKind::Shell),
            elapsed_ms: run_ms,
            running: running && !waiting,
            waiting,
        });
    };
    for (index, block) in blocks.iter().enumerate() {
        // A covered call is no row at all: hidden like an empty Thinking
        // block, splitting no run around itself.
        if covered.contains(&index) {
            continue;
        }
        // An empty Thinking block takes no row and breaks no run: it is
        // not a row at all, so the run flows around it.
        if is_empty_thinking(block) {
            continue;
        }
        let joins = match block {
            Block::ToolCall { .. } => {
                block.as_tool_call().is_some_and(|call| call_joins_run(&call))
            }
            Block::ToolGroup { calls, .. } => group_joins_run(calls),
            _ => false,
        };
        if joins {
            current.push(index);
        } else {
            flush(&mut current, &mut runs);
        }
    }
    flush(&mut current, &mut runs);
    runs
}

/// B12: one addressable row of a mapped turn: the row counts and the row
/// renderer share this, so a click and a count never disagree. Selection
/// is per turn id (the library's [`aui::transcript::turn_span_selected_text`]), not per row, so
/// folding moves rows without moving spans.
pub enum TurnSlot {
    /// The settled fold's header row.
    FoldHeader,
    /// One live run's collapsed row: the run's block indices.
    LiveRun(Vec<usize>),
    /// One block's own row.
    Block(usize),
}

/// B12fix: the block indices of a turn that take rows: every block but
/// an empty Thinking block, which takes no row at all (live or settled).
/// Q1c: and but an approval-covered tool call — the approval card stands
/// for it in every state (live, settled-folded, settled-expanded, and
/// folding off), so it takes no row or card anywhere.
fn shown_indices(blocks: &[Block]) -> Vec<usize> {
    let covered = covered_blocks(blocks);
    blocks
        .iter()
        .enumerate()
        .filter(|(index, block)| !covered.contains(index) && !is_empty_thinking(block))
        .map(|(index, _)| index)
        .collect()
}

/// Q1b: the block indices that take rows on a LIVE turn: shown blocks
/// minus the approval-covered calls, which render no row or card at all
/// (the approval card stands for them). Q1c: settled turns share the
/// same exclusion through [`shown_indices`] — the fold owns them, and
/// the open and folding-off mappings walk the same indices.
fn live_shown_indices(blocks: &[Block]) -> Vec<usize> {
    shown_indices(blocks)
}

/// B12: how many rows a turn occupies under folding: the unfolded count
/// ([`turn_rows`]) except for a settled turn with a fold plan (header +
/// visible + answer, or header + everything when open) and a live turn
/// with collapsed runs. `toggled` carries the person's open overrides;
/// `fold_enabled` is the "Fold finished turns" setting (default on).
/// B12fix: empty Thinking blocks take no row in any state, and the plan
/// comes from the per-turn cache.
pub fn turn_mapped_rows(
    turn: &Turn,
    settled: bool,
    toggled: &HashSet<String>,
    fold_enabled: bool,
) -> usize {
    let Turn::Assistant { id, blocks, .. } = turn else { return turn_rows(turn) };
    let shown = shown_indices(blocks).len();
    if settled && fold_enabled {
        if let Some(plan) = fold_plan_cached(turn, settled, toggled) {
            let open = toggled.contains(&fold_key(id));
            if open {
                return 1 + shown;
            }
            return 1 + plan.visible.len() + usize::from(plan.answer.is_some());
        }
        return shown;
    }
    if !settled {
        // Q1b: the live mapping hides covered calls outright, so it
        // counts and walks the live-shown indices — never `shown`.
        let live_shown = live_shown_indices(blocks).len();
        let runs = live_runs(turn, 0, &HashMap::new());
        if runs.is_empty() {
            return live_shown;
        }
        let mut rows = live_shown;
        for run in &runs {
            let open = toggled.contains(&live_key(id, run.blocks[0]));
            rows -= run.blocks.len();
            rows += if open { 1 + run.blocks.len() } else { 1 };
        }
        return rows;
    }
    shown
}

/// B12: which slot row `row` of a mapped turn is: the single mapping the
/// row counts ([`turn_mapped_rows`]) and [`turn_row`] share. `None` is a
/// stale row past the mapping — a list one frame ahead of its cache —
/// and renders nothing, like the old past-`turn_rows` guard.
pub fn turn_slot_at(
    turn: &Turn,
    settled: bool,
    toggled: &HashSet<String>,
    fold_enabled: bool,
    row: usize,
) -> Option<TurnSlot> {
    let Turn::Assistant { id, blocks, .. } = turn else {
        return (row == 0).then_some(TurnSlot::Block(0));
    };
    // B12fix: rows only ever address shown blocks — an empty Thinking
    // block is skipped in every walk below, live or settled.
    let shown = shown_indices(blocks);
    if settled && fold_enabled {
        if let Some(plan) = fold_plan_cached(turn, settled, toggled) {
            let open = toggled.contains(&fold_key(id));
            if open {
                if row == 0 {
                    return Some(TurnSlot::FoldHeader);
                }
                let inner = row - 1;
                if inner < shown.len() {
                    return Some(TurnSlot::Block(shown[inner]));
                }
                return None;
            }
            if row == 0 {
                return Some(TurnSlot::FoldHeader);
            }
            // B12fix: the closed fold keeps original order among the
            // visible blocks and the answer — the answer reads where the
            // turn put it, not appended after kept-visible blocks that
            // came after it.
            let mut slots: Vec<usize> = plan.visible.clone();
            if let Some(answer) = plan.answer {
                if !slots.contains(&answer) {
                    slots.push(answer);
                }
            }
            slots.sort_unstable();
            if row - 1 < slots.len() {
                return Some(TurnSlot::Block(slots[row - 1]));
            }
            return None;
        }
        if row < shown.len() {
            return Some(TurnSlot::Block(shown[row]));
        }
        return None;
    }
    if !settled {
        // Q1b: covered calls take no row — the walk below is over the
        // live-shown indices, in which every run member lines up.
        let live_shown = live_shown_indices(blocks);
        let runs = live_runs(turn, 0, &HashMap::new());
        if !runs.is_empty() {
            // Walk the shown blocks, collapsing closed runs to one row and
            // expanding open runs to header + members.
            let mut at = 0usize;
            let mut run_at: HashMap<usize, &LiveRun> = HashMap::new();
            for run in &runs {
                run_at.insert(run.blocks[0], run);
            }
            let mut shown_at = 0usize;
            while shown_at < live_shown.len() {
                let index = live_shown[shown_at];
                if let Some(run) = run_at.get(&index) {
                    let open = toggled.contains(&live_key(id, run.blocks[0]));
                    if at == row {
                        return Some(TurnSlot::LiveRun(run.blocks.clone()));
                    }
                    at += 1;
                    if open {
                        if row >= at && row < at + run.blocks.len() {
                            return Some(TurnSlot::Block(run.blocks[row - at]));
                        }
                        at += run.blocks.len();
                    }
                    shown_at += run.blocks.len();
                } else {
                    if at == row {
                        return Some(TurnSlot::Block(index));
                    }
                    at += 1;
                    shown_at += 1;
                }
            }
            return None;
        }
        if row < live_shown.len() {
            return Some(TurnSlot::Block(live_shown[row]));
        }
        return None;
    }
    // Q1c: settled with folding off — one row per shown block, no
    // header. Covered calls take no row here either (see
    // [`shown_indices`]), so [`turn_mapped_rows`] and this mapping
    // agree instead of leaving blank rows.
    if row < shown.len() {
        return Some(TurnSlot::Block(shown[row]));
    }
    None
}

/// The footer model cell: a Claude Code wire id reads humanised
/// (`claude-haiku-4-5-20251001` → `Haiku 4.5`), never raw. Only
/// `claude-`-prefixed ids map — every other lane's model cells pass
/// through exactly as before.
pub(crate) fn footer_model_label(model: &str) -> String {
    if model.starts_with("claude-") {
        crate::providers::claude_code_model_label(model)
    } else {
        model.to_owned()
    }
}

/// The clock a frame formats turn ages against: wall time, except under
/// `BAAZ_DETERMINISTIC=1`, where it is the newest reported timestamp in
/// the data — so a `--replay … --screenshot` capture reads the same words
/// run to run however old the fixture is. The same discipline as
/// [`crate::sidebar::grouping_now`], the sibling formatter's clock.
pub fn transcript_now_ms(turns: &[Rc<Turn>]) -> u64 {
    if crate::runtime::clock().is_frozen() {
        turns
            .iter()
            .filter_map(|turn| turn.timestamp())
            .max()
            .unwrap_or_else(wall_now_ms)
    } else {
        wall_now_ms()
    }
}

/// Wall time as Unix milliseconds. The fallback when no turn reported a
/// timestamp, and the whole clock outside deterministic captures.
fn wall_now_ms() -> u64 {
    chrono::Local::now().timestamp_millis().max(0) as u64
}

/// The age caption for a turn with a reported timestamp, else `None` — a
/// turn the wire never timed draws no caption and keeps its old height.
fn turn_age(timestamp: Option<u64>, now_ms: u64) -> Option<String> {
    timestamp.map(|sent| crate::clock::relative_time(sent, now_ms, crate::clock::AgeStyle::Transcript))
}

/// How many transcript rows a turn occupies: one for the person's bubble;
/// one per block of an assistant reply, plus Baaz's own footer row
/// on a silent turn.
///
/// The virtual list is one item per **row**, not per turn (see
/// `SessionView::sync_virtual_list`): a real turn can run to hundreds of
/// blocks, and a list item is laid out whole every frame it is visible, so
/// per-turn items made a frame cost what the biggest visible turn cost.
pub fn turn_rows(turn: &Turn) -> usize {
    match turn {
        Turn::User { .. } => 1,
        Turn::Assistant { blocks, .. } => blocks.len(),
    }
}

/// Render one row of a turn — see [`turn_rows`] for what a row is.
///
/// `settled` is false only for the newest turn, so history does not replay the
/// reveal animation when the window opens or a session is resumed. A `row`
/// past [`turn_rows`] renders nothing, so a list that is one frame ahead of
/// its cache never panics.
pub fn turn_row(turn: &Turn, row: usize, settled: bool, folds: &Folds, window: &mut Window, cx: &mut App) -> AnyElement {
    match turn {
        Turn::User { id, text, timestamp, attachments, .. } => {
            if row != 0 {
                return div().into_any_element();
            }
            // docs/90 5.4: words Baaz, a lead or another session
            // sent are not the person's bubble — one line saying who sent
            // them, no Edit, no Branch.
            if let Some((origin, body)) = baaz_core::origin::parse(text) {
                return origin_row(id, &origin, body, folds, cx);
            }
            // D4: what went out with the turn — Baaz's own record first (it
            // keeps the pictures' paths), else what the wire echoed.
            let sent = folds.sent.get(id);
            let shown: Vec<aui_protocol::Attachment> = sent.map(|item| item.attachments.clone()).unwrap_or_else(|| attachments.clone());
            // An annotation turn draws its batch, then only the words the
            // person added to it; selecting in them
            // reads those words.
            let mut batches: Vec<_> = sent.into_iter().flat_map(|item| item.annotation_batches()).collect();
            let words = if batches.is_empty() { baaz_core::attachments::unframed(text).to_owned() } else {
                batches.iter().fold(text.clone(), |words, batch| crate::browser::annotation_words(&words, batch))
            };
            let batch = batches.pop();
            let mut turn = user_turn(SharedString::from(id.clone()), words.clone())
                .attachments(shown.clone())
                .annotations(batch.map(annotation_batch));
            if let Some(open) = &folds.open_attachment {
                let open = open.clone();
                turn = turn.on_attachment(move |index, window, cx| {
                    if let Some(path) = shown.get(index).and_then(|a| a.path.clone()) {
                        open(path, window, cx);
                    }
                });
            }
            if let Some(scroll) = &folds.scroll_to_turn {
                let scroll = scroll.clone();
                turn = turn.on_quote(move |source, words, window, cx| scroll(source, words, window, cx));
            }
            // The how-long-ago caption under the bubble, beside the action
            // rail. A turn the wire never timed draws no caption and keeps
            // its old height.
            if let Some(age) = turn_age(*timestamp, folds.now_ms) {
                turn = turn.age(age);
            }
            if folds.copied.contains(id) {
                turn = turn.copied(true);
            }
            // Branch from here, where the provider forks; the
            // count of branches started at this message under its bubble.
            // Edit branches too (A-038): where the provider cannot, or
            // before the first message, there is nothing to edit into.
            turn = match (folds.branchable, folds.first_message.as_deref() == Some(id.as_str())) {
                (true, false) => turn.actions(&[UserTurnAction::Edit, UserTurnAction::Copy, UserTurnAction::Branch]),
                (true, true) => turn.actions(&[UserTurnAction::Copy, UserTurnAction::Branch]),
                (false, _) => turn.actions(&[UserTurnAction::Copy]),
            };
            if let Some(n) = folds.branches.get(id).copied().filter(|n| *n > 0) {
                let count = if n == 1 { "1 branch".to_owned() } else { format!("{n} branches") };
                let words = if folds.branches_share_folder { format!("{count} · same folder") } else { count };
                turn = turn.branches(Some(words.into()));
            }
            if let Some(on_link) = &folds.link {
                let on_link = on_link.clone();
                turn = turn.on_link(move |target, window, cx| on_link(target, window, cx));
            }
            // The turn's own held span, if any (C8b): every turn gets
            // only its own, because cell keys repeat across turns. The
            // span path replaces the legacy single-cell selection — a drag
            // that starts in one paragraph and ends in another, or in a
            // code block, highlights everything between.
            turn = match (folds.span_held.get(id), folds.span_flash.as_ref().filter(|(t, _, _)| t == id)) {
                (None, Some((_, span, strength))) => turn.span_selection(Some(span)).span_strength(*strength),
                (held, _) => turn.span_selection(held.map(|(_, held)| held)),
            };
            turn = turn.find_marks(folds.find_marks.get(id).cloned());
            if let Some(on_event) = &folds.span_event {
                let on_event = on_event.clone();
                let (turn_id, source) = (id.clone(), words.clone());
                turn = turn.on_span_event(move |event, window, cx| {
                    on_event(turn_id.clone(), source.clone(), event, window, cx);
                });
            }
            if let Some(act) = &folds.user_action {
                let act = act.clone();
                let (turn_id, body) = (id.clone(), text.clone());
                turn = turn
                    .on_action(move |action, window, cx| act(turn_id.clone(), body.clone(), action, window, cx));
            }
            // A plain block parent, not a flex row: aui's user column is
            // `w_full` capped at 78% with `ml_auto`, which only resolves
            // to a definite, right-anchored width as a block child. As a
            // flex item the column shrink-wraps and the bubble inside
            // clips to a few characters (aui v0.3.x `ml_auto` addition).
            let mut row = div().w_full();
            for (index, batch) in batches.into_iter().enumerate() {
                row = row.child(user_turn(SharedString::from(format!("{id}-annotations-{index}")), "")
                    .actions(&[]).annotations(Some(annotation_batch(batch))));
            }
            row.child(turn).into_any_element()
        }
        Turn::Assistant { id, blocks, meta, timestamp, .. } => {
            // B12: rows go through the shared slot mapping, so counts and
            // clicks agree whether the fold is open or closed, live or
            // settled. A stale row past the mapping renders nothing, like
            // the old past-`turn_rows` guard.
            let answer = fold_plan_cached(turn, settled, &folds.toggled).and_then(|plan| plan.answer);
            // Every answer's footer is the library's hover rail — a turn
            // that billed reasoning without showing any says so there
            // (`N reasoning`), never in an always-on row of its own.
            let library_meta = Some(meta);
            let render_block = |index: usize, window: &mut Window, cx: &mut App| {
                let Some(b) = blocks.get(index) else {
                    return div().into_any_element();
                };
                let key = block_key(id, index);
                let reveal = stream_reveal(ElementId::from(SharedString::from(key.clone())), row, settled, window, cx);
                // The turn's closing text block carries the token footer;
                // under a fold that is the final answer wherever it sits.
                let last = answer.map_or(index == blocks.len().saturating_sub(1), |a| a == index);
                let body = match shown_report(blocks, index) {
                    Some(result) => {
                        let marks = folds.find_marks.get(&key).cloned();
                        text_card(ElementId::from(SharedString::from(key.clone())), &key, id, &result, false, last, library_meta, *timestamp, folds, marks)
                    }
                    None => block(&key, id, b, last, words_follow(blocks, index), library_meta, *timestamp, folds, cx),
                };
                div().w_full().relative().top(reveal.offset_y).opacity(reveal.opacity).child(body).into_any_element()
            };
            match turn_slot_at(turn, settled, &folds.toggled, folds.fold_finished_turns, row) {
                Some(TurnSlot::FoldHeader) => {
                    let plan = fold_plan_cached(turn, settled, &folds.toggled).expect("header implies a plan");
                    let open = folds.open(&fold_key(id), false);
                    fold_header_row(id, &plan, open, folds, cx)
                }
                Some(TurnSlot::LiveRun(indices)) => {
                    let start = indices.first().copied().unwrap_or(0);
                    let open = folds.open(&live_key(id, start), false);
                    match live_runs_with_asks(turn, folds.now_ms, &folds.tool_starts, &folds.terminal_asks)
                        .into_iter()
                        .find(|run| run.blocks.first() == Some(&start))
                    {
                        Some(run) => live_run_row(id, &run, run_tail(blocks, &run), open, folds),
                        None => render_block(start, window, cx),
                    }
                }
                Some(TurnSlot::Block(index)) => render_block(index, window, cx),
                None => div().into_any_element(),
            }
        }
    }
}

/// B12: one settled turn's fold header row: "Worked for 2m 14s · read 12
/// files, edited 3, ran 5 commands" with the `+N −M` chip opening
/// Changes. The header toggles the fold; the chip opens the turn's diff.
/// The library owns the row's roles and labels; only the two intents are
/// wired — plus, on a turn Undo can act on, the quiet text
/// action "Undo turn" at the row's right end, shown while the row is hovered
/// (its box always laid out, so nothing shifts under the pointer).
fn fold_header_row(turn_id: &str, plan: &FoldPlan, open: bool, folds: &Folds, cx: &App) -> AnyElement {
    use aui_protocol::DiffStat;
    let id = ElementId::from(SharedString::from(format!("{turn_id}:fold")));
    // Only the session's folder's files count (A-041).
    let (edits, added, removed) = plan.work_in(&folds.workspace_root);
    let diff = (added + removed > 0).then_some(DiffStat { added, removed, files: 0 });
    let toggle = folds.toggle.clone();
    let key = fold_key(turn_id);
    let open_diff = folds.open_turn_diff.clone();
    let undo = folds.undo_turn.as_ref().filter(|(offered, _)| offered.contains(&crate::checkpoints::component(turn_id))).map(|(_, undo)| undo.clone());
    let fold = {
        let turn_id = turn_id.to_owned();
        turn_fold(id, plan.elapsed_ms, plan.reads, edits, plan.commands)
            .diff_stat(diff)
            .open(open)
            .on_intent(move |intent, window, cx| match intent {
                TurnFoldIntent::Toggle => toggle(key.clone(), window, cx),
                TurnFoldIntent::OpenDiff => {
                    if let Some(open_diff) = &open_diff {
                        open_diff(turn_id.clone(), window, cx);
                    }
                }
            })
    };
    let Some(undo) = undo else { return fold.into_any_element() };
    use aui::interact::PaintHover as _;
    let turn_id = turn_id.to_owned();
    let action = aui::workbench::text_action(ElementId::from(SharedString::from(format!("{turn_id}:undo"))), "Undo turn", None, aui_tokens::scale::H_SM, cx)
        .aria_label("Undo this turn")
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            undo(turn_id.clone(), window, cx);
        });
    div()
        .relative()
        .w_full()
        .hover_group()
        .child(fold)
        .child(div().absolute().top_0().right_0().h(aui::transcript::quiet_row_h(cx)).flex().items_center().reveal_on_hover(false).child(action))
        .into_any_element()
}

/// the quiet note under an undone turn ("Turn undone · 2
/// files restored"): one line, `t-caption`, `fg-muted`, on the quiet
/// rows' height and bleed. Not interactive.
pub fn undone_note(text: &str, cx: &App) -> AnyElement {
    use aui_tokens::{ActiveAui, AuiStyled};
    let p = cx.aui().colors;
    div()
        .w_full()
        .h(aui::transcript::quiet_row_h(cx))
        .px(px(aui::transcript::QUIET_ROW_BLEED))
        .flex()
        .items_center()
        .text_role(TextRole::Caption, cx)
        .text_color(p.fg_muted)
        .child(text.to_owned())
        .into_any_element()
}

/// B12: one live run's collapsed row: the current call's verb and target
/// with "+N earlier" and the run's elapsed. Clicking expands to the run's
/// cards, which the row mapping then hosts as following rows.
/// The running shell call's newest non-empty output line, for the live
/// row's tail: the run's last block, while it is a shell call still going.
fn run_tail(blocks: &[Block], run: &LiveRun) -> Option<String> {
    if !run.running {
        return None;
    }
    let last = run.blocks.last().and_then(|index| blocks.get(*index))?;
    let Block::ToolCall { status: aui_protocol::ToolStatus::Running | aui_protocol::ToolStatus::Pending, body: ToolBody::Shell { output_lines, .. }, .. } = last else {
        return None;
    };
    output_lines.iter().rev().find(|line| !line.trim().is_empty()).map(|line| line.trim_end().to_owned())
}

fn live_run_row(turn_id: &str, run: &LiveRun, tail: Option<String>, open: bool, folds: &Folds) -> AnyElement {
    let start = run.blocks.first().copied().unwrap_or(0);
    let id = ElementId::from(SharedString::from(format!("{turn_id}:live:{start}")));
    let toggle = folds.toggle.clone();
    let key = live_key(turn_id, start);
    let target = if run.command { run.target.clone() } else { display_path(&run.target, &folds.workspace_root, &home_dir()) };
    live_activity_row(id, run.verb.clone(), target, run.earlier, run.elapsed_ms)
        .running(run.running)
        .waiting(run.waiting)
        .tail(tail.map(SharedString::from))
        .open(open)
        .on_toggle(move |_, window, cx| toggle(key.clone(), window, cx))
        .into_any_element()
}

/// An Artifact tool folds to a single line. It reads
/// `published <title or url>` when the result names what it made, else the tool's
/// own kind (`quickstart`). Pure, so the folds and the tests share it —
/// the card never inlines the artifact body.
pub fn artifact_summary_text(detail: &str) -> String {
    let detail = detail.trim();
    if detail.is_empty() {
        return "Artifact · quickstart".to_owned();
    }
    let first = detail.lines().next().unwrap_or("").trim();
    if first.is_empty() {
        return "Artifact · quickstart".to_owned();
    }
    format!("Artifact · published {first}")
}

/// B12: the fallback card for an unknown item kind: collapsed to a preview
/// by default, with a working chevron; open, its body unfolds in place
/// (D4: "N more lines" in the card, no hop to the pane).
fn generic_card(key: &str, id: ElementId, kind: &str, status: &str, text: &str, folds: &Folds) -> AnyElement {
    let toggle = folds.toggle.clone();
    let key = key.to_owned();
    generic_item_card(id, kind.to_owned(), status.to_owned(), text.to_owned())
        .open(folds.open(key.as_str(), false))
        .on_intent(move |intent, window, cx| match intent {
            GenericItemIntent::Toggle => toggle(key.clone(), window, cx),
        })
        .into_any_element()
}

// Keep the recovery action in the banner. Old and current records describe the reply.
const INTERRUPTED_REPLY: &str = "This reply was interrupted";
const STORED_CHILD_EXITS: [(&str, ProviderId); 2] = [
    ("codex-child-exited", ProviderId::Codex),
    ("claude-child-exited", ProviderId::ClaudeCode),
];

fn compact_exit(block: &Block) -> Option<(&str, &str)> {
    let (label, detail) = crate::transcripts::child_exit(block)?;
    STORED_CHILD_EXITS.iter().any(|(_, provider)| provider.label() == label).then_some((INTERRUPTED_REPLY, detail))
}

fn generic_header<'a>(kind: &'a str, status: &'a str) -> (&'a str, &'a str) {
    STORED_CHILD_EXITS.iter().find(|(stored, _)| kind == *stored)
        .map_or((kind, status), |_| (INTERRUPTED_REPLY, ""))
}

/// Whether the agent said anything after the block at `index`. Once true it
/// stays true while the turn grows, so a failed card closes once: the turn's
/// answer comes and goes as words and calls alternate, and the cards flipped
/// with it.
fn words_follow(blocks: &[Block], index: usize) -> bool {
    blocks[index..].iter().skip(1).any(|block| matches!(block, Block::Text { text, .. } if !text.trim().is_empty()))
}

/// One block of an assistant turn.
///
/// `last` and `meta` exist for one reason: the per-turn token footer belongs
/// under the reply, and [`assistant_turn`] is the component that draws it, so
/// the turn's closing text block is the one that carries the meta. `meta` is
/// `None` on a silent turn, which gets Baaz's own footer row instead
/// so the library must not draw a second footer underneath.
/// `answered` is a block with words of the agent's below it: a failure it
/// got past keeps its line and starts closed.
/// `timestamp` is the turn's wire time, carried so the closing block can sign
/// off with the same age caption the user bubble draws.
#[allow(clippy::too_many_arguments)]
fn block(
    key: &str,
    turn_id: &str,
    block: &Block,
    last: bool,
    answered: bool,
    meta: Option<&TurnMeta>,
    timestamp: Option<u64>,
    folds: &Folds,
    cx: &mut App,
) -> AnyElement {
    let id = ElementId::from(SharedString::from(key.to_owned()));
    match block {
        Block::Text { text, streaming } => {
            let marks = folds.find_marks.get(key).cloned();
            text_card(id, key, turn_id, text, *streaming, last, meta, timestamp, folds, marks)
        }
        Block::Thinking { text, elapsed_ms, summary, state } => {
            thinking_card(id, key, text, *elapsed_ms, summary.as_deref(), *state, folds)
                .unwrap_or_else(|| div().into_any_element())
        }
        Block::Activity { steps, summary, elapsed_ms, state } => {
            activity_card(id, key, steps, summary, *elapsed_ms, *state, folds)
        }
        Block::ToolCall { .. } => match block.as_tool_call() {
            Some(call) => match skill_load_name(&call) {
                Some(name) => skill_load_row(id, name, folds, cx),
                None => tool_call_card(key, turn_id, id, &call, answered, folds),
            },
            None => generic_card(key, id, "tool", "done", "", folds),
        },
        Block::ToolGroup { .. } => tool_group_card(id, key, block, folds),
        Block::Approval { .. } => approval_block_card(id, block, folds),
        Block::Question { .. } => question_block_card(id, block, folds),
        Block::Plan { id: plan_id, items, sections, state } => {
            plan_block_card(id, plan_id, items, sections, *state, folds)
        }
        Block::Todo { items } => {
            todo_list(id, items.clone()).open(folds.open(key, true)).on_toggle(fold_toggle(key, folds)).into_any_element()
        }
        Block::Error { title, detail, retryable } => {
            if let Some((label, text)) = compact_exit(block) {
                generic_card(key, id, label, "", text, folds)
            } else {
                error_block_card(id, turn_id, title, detail, *retryable, folds)
            }
        }
        Block::Goal { objective, status, percent_complete, current_work, next_work } => {
            goal_block_card(id, objective, status, *percent_complete, current_work.as_deref(), next_work.as_deref())
        }
        // MSP's item kinds are an open set and mandate exactly this fallback:
        // the kind, the status and the server's own one-line text — B12
        // collapsed to a preview with a working chevron and "Open full
        // text" into the right pane.
        // B12fix: the Artifact tool reads as a one-line summary card,
        // never the generic dump — the body opens in the pane on demand.
        Block::Generic { kind, status, text } if kind == "Artifact" => {
            generic_card(key, id, kind, status, &artifact_summary_text(text), folds)
        }
        Block::Generic { kind, status, text } => {
            let (kind, status) = generic_header(kind, status);
            generic_card(key, id, kind, status, text, folds)
        }
        Block::Marker { kind, text } => marker(id, kind, text, folds, cx),
        Block::Handoff { .. } => handoff_block_card(id, block, folds),
    }
}

/// A hand-off (D4; the owner retired the card, 2026-10-13): one marker row
/// with both providers' marks and where the move is; once the fresh session
/// exists, "Open the new session". The confirm dialog shows what crossed
/// over, once, before it happens.
fn handoff_block_card(id: ElementId, block: &Block, folds: &Folds) -> AnyElement {
    let Block::Handoff { id: handoff_id, from, to, to_model, state, destination_session, .. } = block else {
        return div().into_any_element();
    };
    let row = aui::transcript::handoff_marker(id, *from, *to, to_model, state);
    let in_progress = matches!(state, HandoffState::Requested | HandoffState::Quiescing | HandoffState::Checkpointed | HandoffState::Prepared);
    match (destination_session, &folds.handoff) {
        (Some(destination), Some(handoff)) if matches!(state, HandoffState::Activated) => {
            let (open, destination) = (handoff.open.clone(), destination.clone());
            row.link("Open the new session", move |_, window, cx| open(destination.clone(), window, cx)).into_any_element()
        }
        (_, Some(handoff)) if in_progress => {
            let (cancel, handoff_id) = (handoff.cancel.clone(), handoff_id.clone());
            row.link("Cancel", move |_, window, cx| cancel(handoff_id.clone(), window, cx)).into_any_element()
        }
        _ => row.into_any_element(),
    }
}

/// docs/90 5.4: a message the person did not write —
/// from Baaz, from the worker's lead, from another session — as one quiet
/// row: who sent it, then its first line; a click shows the whole message
/// and, when the sender is a session, a link to it. It carries no Edit and
/// no Branch: those are for the person's own words.
fn origin_row(id: &str, origin: &baaz_core::origin::Origin, body: &str, folds: &Folds, cx: &mut App) -> AnyElement {
    use aui_tokens::ActiveAui;
    let p = cx.aui().colors;
    let key = format!("{id}:origin");
    let open = folds.toggled.contains(&key);
    let who = origin.label();
    let first = baaz_core::origin::first_line(body).to_owned();
    let mut words = v_flex().w_full().gap(px(aui_tokens::scale::SP_2)).pb(px(aui_tokens::scale::SP_2)).text_color(p.fg_muted).child(div().w_full().whitespace_normal().child(body.to_owned()));
    if let (Some(sender), Some(handoff)) = (origin.session().map(str::to_owned), &folds.handoff) {
        let open_sender = handoff.open.clone();
        let label = match origin {
            baaz_core::origin::Origin::Lead { .. } => "Open your lead",
            _ => "Open the session that sent this",
        };
        words = words.child(
            aui::data::link(
                SharedString::from(format!("{id}:origin-sender")),
                label,
                aui::data::LinkStyle::Muted,
                &p,
                move |_, window, cx| open_sender(sender.clone(), window, cx),
            )
            .flex_none(),
        );
    }
    aui::transcript::quiet_row(SharedString::from(key.clone()), open)
        .part(div().flex_none().text_color(p.ink).child(who.clone()))
        .part(div().min_w_0().overflow_hidden().text_ellipsis().child(format!("· {first}")))
        .label(format!("{who}: {first}. Show the whole message."))
        .on_toggle(fold_toggle(&key, folds))
        .body(words)
        .into_any_element()
}

/// A skill load's quiet one-line row (D63): muted text, no card chrome, no
/// fold toggle — a load is a fact, not a conversation. Tapping it opens the
/// Skills page on that skill; without a handler it reads as plain text.
fn skill_load_row(id: ElementId, name: &str, folds: &Folds, cx: &mut App) -> AnyElement {
    use aui_tokens::{ActiveAui, AuiStyled};
    let p = cx.aui().colors;
    // D4 (docs/41 §2.4): a quiet status row — the spark glyph, "Loaded
    // skill", the name in mono, its source faint. A click opens the Skills
    // page on it (the owner kept the click, 2026-10-14), so it carries no
    // chevron.
    let scope = folds.skill_scopes.get(name).cloned();
    let mut row = aui::transcript::quiet_status_row(id, aui_icons::icon(IconName::Sparkle).size(px(14.0)).color(p.fg_muted))
        .part(div().flex_none().child("Loaded skill"))
        .part(div().flex_none().mono(TextRole::Caption, cx).child(name.to_owned()));
    if let Some(scope) = scope {
        row = row.part(div().flex_none().text_color(p.ink_4).child(format!("· {scope}")));
    }
    match &folds.open_skill {
        Some(open) => {
            let open = open.clone();
            let skill = name.to_owned();
            row.label(format!("Open skill {skill} in the Skills page."))
                .on_toggle(move |_, window, cx| open(skill.clone(), window, cx))
                .into_any_element()
        }
        None => row.into_any_element(),
    }
}

/// The fold toggle every collapsible card hangs off: one click, one key.
fn fold_toggle(key: &str, folds: &Folds) -> impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static {
    let toggle = folds.toggle.clone();
    let key = key.to_owned();
    move |_: &gpui::ClickEvent, window: &mut Window, cx: &mut App| toggle(key.clone(), window, cx)
}

/// The reply itself, and on the closing block the turn's footer and actions.
///
/// A finished turn signs off with its footer; a running one has no final
/// numbers to show yet, and neither has a turn the server measured nothing
/// for. A silent turn carries no library footer — `meta` is `None` there —
/// because Baaz draws its own row.
#[allow(clippy::too_many_arguments)]
fn text_card(
    id: ElementId,
    key: &str,
    turn_id: &str,
    text: &str,
    streaming: bool,
    last: bool,
    meta: Option<&TurnMeta>,
    timestamp: Option<u64>,
    folds: &Folds,
    find_marks: Option<Rc<Vec<aui::transcript::FindMark>>>,
) -> AnyElement {
    // D4: the hover rail (copy + footer) belongs to the message, so only
    // the closing block carries it; relative image paths resolve against
    // the workspace.
    let mut turn = assistant_turn(id.clone(), text.to_owned())
        .streaming(streaming)
        .rail(last)
        .find_marks(find_marks)
        .image_root((!folds.workspace_root.is_empty()).then(|| SharedString::from(folds.workspace_root.clone())))
        .code_links(code_link_probe(&folds.workspace_root));
    if let Some(meta) = meta {
        if last && !streaming && meta != &TurnMeta::default() {
            // The library draws the footer from the meta as handed over,
            // so the humanised label maps here in baaz — never a raw id.
            let mut mapped = meta.clone();
            mapped.model = footer_model_label(&mapped.model);
            turn = turn.meta(mapped);
        }
    }
    // The how-long-ago cell at the end of the footer, beside the action
    // rail — but only on the closing block, and never without a wire time,
    // so an untimed turn keeps its old footer and its old height. A silent
    // turn carries no library footer (`meta` is `None` there): its age rides
    // Baaz's own footer row instead, so it is not drawn twice.
    if last {
        if meta.is_some() {
            if let Some(age) = turn_age(timestamp, folds.now_ms) {
                turn = turn.age(age);
            }
        }
        if folds.copied.contains(turn_id) {
            turn = turn.copied(true);
        }
    }
    if let Some(on_link) = &folds.link {
        let on_link = on_link.clone();
        turn = turn.on_link(move |target, window, cx| on_link(target, window, cx));
    }
    // This block's own held span, if any (C8b). A turn holds several text
    // blocks and the library's span keys (`p0`…) restart in each, so the
    // span is held per block (A-033: keyed by the turn, a span over one
    // block's `p0` tinted its sibling's too while ⌘C copied only the
    // dragged block). The source that travels back is this block's text.
    // A sent quote's source flashes here once (docs/43 §0), fading.
    let owner = text_span_owner(turn_id, key);
    turn = match (folds.span_held.get(&owner), folds.span_flash.as_ref().filter(|(t, _, _)| *t == owner)) {
        (None, Some((_, span, strength))) => turn.span_selection(Some(span)).span_strength(*strength),
        (held, _) => turn.span_selection(held.map(|(_, held)| held)),
    };
    if let Some(on_event) = &folds.span_event {
        let on_event = on_event.clone();
        let source = text.to_owned();
        turn = turn.on_span_event(move |event, window, cx| {
            on_event(owner.clone(), source.clone(), event, window, cx);
        });
    }
    // The row belongs to the message, so only the closing block carries it.
    if last {
        if let Some(act) = &folds.assistant_action {
            let act = act.clone();
            let turn_id = turn_id.to_owned();
            turn = turn.on_action(move |action, window, cx| act(turn_id.clone(), action, window, cx));
        }
    }
    turn.into_any_element()
}

/// The reasoning trace: a live one stays open, a finished one collapses to
/// its summary until the person asks for it.
///
/// A trace with no text renders nothing: providers bill redacted thoughts
/// (a signature with no utterance) that must never become an empty
/// "Thought for 0.0 s" shell, on any lane.
fn thinking_card(
    id: ElementId,
    key: &str,
    text: &str,
    elapsed_ms: u64,
    summary: Option<&str>,
    state: ThinkingState,
    folds: &Folds,
) -> Option<AnyElement> {
    if text.trim().is_empty() {
        return None;
    }
    let done = state == ThinkingState::Done;
    // A trace nothing timed says no time rather than "0.0 s".
    let time = if elapsed_ms < 100 { SharedString::default() } else { elapsed(elapsed_ms) };
    let mut card = thinking_block(id, text.to_owned(), time, state)
        .expanded(folds.open(key, !done))
        .on_toggle(fold_toggle(key, folds));
    if let Some(summary) = summary {
        card = card.summary(summary.to_owned());
    }
    Some(card.into_any_element())
}

/// A run of small steps, folded to one line by default.
fn activity_card(
    id: ElementId,
    key: &str,
    steps: &[Step],
    summary: &str,
    elapsed_ms: u64,
    state: ActivityState,
    folds: &Folds,
) -> AnyElement {
    activity_group(id, steps.to_vec(), summary.to_owned(), elapsed(elapsed_ms), state)
        .open(folds.open(key, false))
        .on_toggle(fold_toggle(key, folds))
        .into_any_element()
}

/// A grouped run through the library's group card (C8): the header toggles
/// the group, and the open group renders every call as the full card the lone
/// `Block::ToolCall` would have shown — same toggles, same full-output
/// fetches, keyed stably per call.
/// Z6b: a grouped block's display copy: every call's header target — and
/// an Edit body diff's path — shortened through [`display_path`]. The
/// fold's own block is untouched: group intents carry the call index, so
/// reveals resolve the full target from the stored call.
fn display_group_block(block: &Block, workspace_root: &str, home: &str) -> Block {
    let Block::ToolGroup { calls, summary, state } = block else {
        return block.clone();
    };
    let calls = calls
        .iter()
        .map(|call| {
            let mut call = call.clone();
            if !matches!(call.kind, ToolKind::Shell) {
                call.target = display_path(&call.target, workspace_root, home);
            }
            if let Some((verb, target)) = crate::tool_words::own_tool_words(&call) {
                (call.verb, call.target) = (verb, target);
            }
            if let ToolBody::Edit { diff } = &mut call.body {
                diff.path = display_path(&diff.path, workspace_root, home);
            }
            call
        })
        .collect();
    Block::ToolGroup { calls, summary: summary.clone(), state: *state }
}

fn tool_group_card(id: ElementId, key: &str, block: &Block, folds: &Folds) -> AnyElement {
    let home = home_dir();
    let shown = display_group_block(block, &folds.workspace_root, &home);
    let Some(data) = ToolGroupData::from_block(&shown) else {
        return generic_card(key, id, "tool", "done", "", folds);
    };
    let mut group = tool_group(id, &data, folds.open(key, false));
    // Each call is a row of the one card (D4): its output opens like a lone
    // card's would, and its "N more lines" unfolds in place.
    for (index, call) in data.calls.iter().enumerate() {
        let row = format!("{key}:{index}");
        group = group
            .call_open(index, folds.open(&row, default_open(call)))
            .call_unfolded(index, folds.open(&unfold_key(&row), false));
    }
    if let Some(handler) = &folds.tool_group {
        let handler = handler.clone();
        let key = key.to_owned();
        group = group.on_intent(move |intent, window, cx| handler(key.clone(), intent, window, cx));
    }
    // A-032: a file call's path opens like a path link in prose, with the
    // path the call named (the drawn one is shortened).
    if let (Some(on_link), Block::ToolGroup { calls, .. }) = (folds.link.clone(), block) {
        let paths: Vec<Option<String>> = calls.iter().map(path_target).collect();
        for (index, path) in paths.iter().enumerate() {
            group = group.call_link(index, path.is_some());
        }
        group = group.on_target(move |index, _, window, cx| {
            if let Some(Some(path)) = paths.get(index) {
                on_link(LinkTarget::Path(path.clone()), window, cx);
            }
        });
    }
    group.into_any_element()
}

/// The pending approval's subtitle (docs/41 §2.6): what is wanted, where —
/// "The agent wants to run a shell command in acme-web". It names no
/// provider: the card is the same on every one.
pub fn approval_subtitle(kind: aui_protocol::ApprovalBodyKind, tool: &str, workspace_root: &str) -> String {
    let who = "The agent";
    let what = match kind {
        aui_protocol::ApprovalBodyKind::Command => "run a shell command".to_owned(),
        aui_protocol::ApprovalBodyKind::FileWrite => "write a file".to_owned(),
        aui_protocol::ApprovalBodyKind::Other => tool_does(tool),
    };
    let project = std::path::Path::new(workspace_root).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    // Which session it is for stands on the card, not this one's folder.
    if project.is_empty() || tool.ends_with("session_send") {
        format!("{who} wants to {what}")
    } else {
        format!("{who} wants to {what} in {project}")
    }
}

/// Why a card asks, when Baaz knows: its own says it, and one a
/// provider put up for a push Baaz stopped carries Baaz's words among its own
///. One the provider asks for itself says nothing of it, so the
/// command is read; only Baaz's own cards can say "every time".
fn why_it_asks(approval_id: &str, reason: &str, command: &str) -> Option<String> {
    use provider::shell_guard::Push;
    if approval_id.starts_with(crate::session::own_ask::OWN_PREFIX) {
        return (!reason.is_empty()).then(|| reason.to_owned());
    }
    [Push::Force, Push::Plain].into_iter().map(Push::reason).find(|why| reason.contains(why)).map(str::to_owned).or_else(|| {
        let why = provider::shell_guard::push_in(command, &|_| None)?.reason();
        Some(why.split_inclusive('.').next().unwrap_or(why).to_owned())
    })
}

/// What a card shows of a call to one of Baaz's own tools: while it
/// waits, what the call was given, with another session by its title — the
/// card's own title says what the tool does; once answered, one line of
/// words. Any other card's words are the call's own.
fn approval_shown(tool: &str, command: &str, state: &aui_protocol::ApprovalState, titles: &HashMap<String, String>) -> String {
    let (server, name) = transcript_core::approval::mcp_name(tool);
    let mut lines = command.lines();
    if !matches!(server, "baaz" | "") || lines.next().and_then(|first| first.rsplit(" \u{b7} ").next()) != Some(name) {
        return command.to_owned();
    }
    let given: Vec<String> = lines
        .map(|line| {
            let named = |id: &str| titles.get(id).cloned().unwrap_or_else(|| id.to_owned());
            if let Some(id) = line.strip_prefix("session: ") {
                return format!("session: {}", named(id.trim()));
            }
            // `session_watch` and `session_wait` take a list of them.
            match line.strip_prefix("sessions: ").and_then(|list| serde_json::from_str::<Vec<String>>(list).ok()) {
                Some(ids) => format!("sessions: {}", ids.iter().map(|id| named(id)).collect::<Vec<_>>().join(", ")),
                None => line.to_owned(),
            }
        })
        .collect();
    if *state == aui_protocol::ApprovalState::Pending && !given.is_empty() {
        return given.join("\n");
    }
    let first = given.first().map(|line| line.split_once(": ").map_or(line.as_str(), |(_, value)| value));
    [Some(tool_does(tool).as_str()), first].into_iter().flatten().collect::<Vec<_>>().join(" \u{b7} ")
}

/// One approval, with whatever the app has decided about it: the open
/// feedback field, its text, and the two intents the card raises.
fn approval_block_card(id: ElementId, block: &Block, folds: &Folds) -> AnyElement {
    let Block::Approval {
        id: approval_id,
        tool,
        command,
        reason,
        cwd,
        body_kind,
        state,
        rule,
        choices,
        stages,
        current_stage,
        badges,
        feedback,
        resolved_by,
        changes,
        ..
    } = block
    else {
        return div().into_any_element();
    };
    let shown = approval_shown(tool, command, state, &folds.titles);
    let mut card = approval_card(id, tool.clone(), shown, state.clone())
        .title(folds.terminal_asks.title(approval_id).unwrap_or_else(|| approval_title(*body_kind, tool)))
        .subtitle(why_it_asks(approval_id, reason, if *body_kind == aui_protocol::ApprovalBodyKind::Command { command.as_ref() } else { "" }).unwrap_or_else(|| approval_subtitle(*body_kind, tool, &folds.workspace_root)))
        .reason(reason.clone())
        .cwd(cwd.clone())
        .body_kind(*body_kind)
        .rule(rule.clone().unwrap_or_default())
        .choices(choices.clone())
        .stages(stages.clone(), *current_stage)
        .badges(*badges)
        .resolved_by(*resolved_by)
        .changes(changes.iter().cloned().map(|mut diff| {
            diff.path = display_path(&diff.path, &folds.workspace_root, &home_dir());
            diff
        }).collect());
    if folds.at_rest {
        card = card.at_rest();
    }
    if let Some(feedback) = feedback {
        card = card.feedback(feedback.clone());
    }
    let Some(cards) = &folds.cards else { return card.into_any_element() };
    let open_here = cards.feedback_open.as_ref().filter(|(a, _)| a == approval_id);
    if let Some((_, choice_id)) = open_here {
        card = card.feedback_open(Some(choice_id.clone())).feedback_text(cards.feedback_text.clone());
        if let Some(slot) = cards.feedback_slot.borrow_mut().take() {
            card = card.feedback_slot(slot);
        }
    }
    let choose = cards.choose.clone();
    let toggle_feedback = cards.feedback_toggle.clone();
    let (a, b) = (approval_id.clone(), approval_id.clone());
    card.on_choose(move |choice_id, feedback, window, cx| choose(a.clone(), choice_id, feedback, window, cx))
        .on_feedback_toggle(move |choice_id, window, cx| toggle_feedback(b.clone(), choice_id, window, cx))
        .into_any_element()
}

/// One question. An answered one is a settled row rather than a card.
fn question_block_card(id: ElementId, block: &Block, folds: &Folds) -> AnyElement {
    let Block::Question {
        id: question_id,
        header,
        prompt,
        subtitle,
        options,
        multi,
        allow_other,
        answer,
        timeout_ms,
    } = block
    else {
        return div().into_any_element();
    };
    if let Some(answer) = answer {
        return settled_row(id, header, prompt, options, answer);
    }
    let mut card = question_card(id, prompt.clone(), options)
        .header(header.clone())
        .subtitle(subtitle.clone())
        .multi(*multi)
        .allow_other(*allow_other);
    // The deadline is the block's, so the pill is drawn whether or not
    // anything is wired up to answer; the *countdown* below needs the app's
    // clock and replaces it.
    if let Some(total) = timeout_ms {
        card = card.timeout(*total, *total);
    }
    let Some(cards) = &folds.cards else { return card.into_any_element() };
    // D4: several questions are one card, one at a time (the owner's
    // wizard, 2026-10-13): a pending sibling that is not the current step
    // draws nothing; the current one carries the step, Back and Next.
    if let Some((wizard, current)) = cards.wizard.get(question_id) {
        if !*current {
            return div().into_any_element();
        }
        let back = cards.back.clone();
        let id = question_id.clone();
        card = card.wizard(Some(wizard.clone())).on_back(move |_, window, cx| back(id.clone(), window, cx));
    }
    if let Some(selected) = cards.selections.get(question_id) {
        card = card.selected(selected.clone());
    }
    if let Some(open) = cards.previews.get(question_id) {
        card = card.previews_open(open.clone());
    }
    // The card draws the pill; the clock is the app's, because MSP sends a
    // duration and never a deadline.
    if let Some((remaining, total)) = cards.countdowns.get(question_id) {
        card = card.timeout(*remaining, *total);
    }
    if cards.clarify_open.as_deref() == Some(question_id.as_str()) {
        card = card.clarify_open(true);
        if let Some(slot) = cards.clarify_slot.borrow_mut().take() {
            card = card.clarify_slot(slot);
        }
    }
    let (select, answer, skip, clarify, preview) = (
        cards.select.clone(),
        cards.answer.clone(),
        cards.skip.clone(),
        cards.clarify.clone(),
        cards.toggle_preview.clone(),
    );
    let ids = std::iter::repeat_n(question_id.clone(), 5).collect::<Vec<_>>();
    card.on_select({
        let id = ids[0].clone();
        move |index, window, cx| select(id.clone(), index, window, cx)
    })
    .on_toggle_preview({
        let id = ids[1].clone();
        move |index, window, cx| preview(id.clone(), index, window, cx)
    })
    .on_answer({
        let id = ids[2].clone();
        move |_, window, cx| answer(id.clone(), window, cx)
    })
    .on_skip({
        let id = ids[3].clone();
        move |_, window, cx| skip(id.clone(), window, cx)
    })
    .on_clarify({
        let id = ids[4].clone();
        move |_, window, cx| clarify(id.clone(), window, cx)
    })
    .into_any_element()
}

/// A plan, with its three decisions when something is wired up to take them.
fn plan_block_card(
    id: ElementId,
    plan_id: &str,
    items: &[String],
    sections: &[PlanSection],
    state: PlanState,
    folds: &Folds,
) -> AnyElement {
    // The fold stores plan steps as `String`; the card wants `SharedString`,
    // so this is the one conversion left, and it is the caller's now rather
    // than the component's (finding `library-hotpaths-8`).
    let items: Vec<SharedString> = items.iter().map(|item| SharedString::from(item.clone())).collect();
    let mut card = plan_card(id, &items).sections(sections.to_vec()).state(state);
    if let Some(handler) = folds.plan.clone() {
        let act = |action: PlanAction| {
            let handler = handler.clone();
            let plan_id = plan_id.to_owned();
            move |_: &gpui::ClickEvent, window: &mut Window, cx: &mut App| {
                handler(plan_id.clone(), action, window, cx)
            }
        };
        card = card
            .on_accept(act(PlanAction::Accept))
            .on_edit(act(PlanAction::Refine))
            .on_reject(act(PlanAction::Reject));
    }
    card.into_any_element()
}

/// Retry sends this turn's own input. Offer it only while its text is
/// available and the provider has no automatic retry underway.
fn error_block_card(
    id: ElementId,
    turn_id: &str,
    title: &str,
    detail: &str,
    retryable: bool,
    folds: &Folds,
) -> AnyElement {
    let mut card = error_card(id, title.to_owned(), detail.to_owned());
    if retryable {
        if let Some(cards) = &folds.cards {
            if cards.retryable_turns.contains(turn_id) {
                let retry = cards.retry.clone();
                let turn_id = turn_id.to_owned();
                card = card.on_retry(move |_, window, cx| retry(turn_id.clone(), window, cx));
            }
        }
    }
    card.into_any_element()
}

/// The long-running objective, with whatever work it has named.
fn goal_block_card(
    id: ElementId,
    objective: &str,
    status: &str,
    percent_complete: Option<f32>,
    current_work: Option<&str>,
    next_work: Option<&str>,
) -> AnyElement {
    let mut card = goal_card(id, objective.to_owned(), status.to_owned()).percent(percent_complete);
    if let Some(work) = current_work {
        card = card.current_work(work.to_owned());
    }
    if let Some(work) = next_work {
        card = card.next_work(work.to_owned());
    }
    card.into_any_element()
}

/// One tool invocation as its card: the body the lone `Block::ToolCall` would
/// have shown, with the same fold toggle and full-output fetch keyed by the
/// call's own id (so grouped calls behave like lone ones).
/// The span owner a tool card's output selects under: its turn and call,
/// so the output's one cell (`code0`) never shares a key with the turn's own
/// fences. [`output_owner_turn`] maps it back.
pub fn output_owner(turn_id: &str, call_id: &str) -> String {
    format!("{turn_id}{OUTPUT_OWNER}{call_id}")
}

const OUTPUT_OWNER: &str = "#output:";

/// The span owner of one text block of `turn_id` (`key` is the block's own
/// key): each block holds its own span, like a tool output.
const TEXT_OWNER: &str = "#text:";

pub fn text_span_owner(turn_id: &str, key: &str) -> String {
    format!("{turn_id}{TEXT_OWNER}{key}")
}

/// The turn a span owner belongs to: itself, or the turn of a tool output
/// or a text block.
pub fn output_owner_turn(owner: &str) -> &str {
    owner.split_once(OUTPUT_OWNER).or_else(|| owner.split_once(TEXT_OWNER)).map(|(turn, _)| turn).unwrap_or(owner)
}

/// A tool's output as the Markdown source its span is read from: one fence
/// around the drawn text, so copy and Quote slice it as a code block
/// (`code0`) with `lang`. The fence outgrows any backtick run inside.
pub fn output_source(text: &str, lang: &str) -> String {
    let longest = text.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat(longest.max(2) + 1);
    format!("{fence}{lang}\n{text}\n{fence}\n")
}

/// The selected range of a tool output's one cell, from a held span.
fn output_range(span: &MessageSelection) -> Option<std::ops::Range<usize>> {
    (span.anchor.cell == span.focus.cell).then(|| span.anchor.offset.min(span.focus.offset)..span.anchor.offset.max(span.focus.offset))
}

/// A Baaz session or memory tool's answer as one quiet row
/// instead of a tool card: "Saved to project memory · `<title>`" opening the
/// note, "Removed from project memory · `<title>`", and one row per found
/// session whose Open shows a read-only copy in the right pane. Any other
/// call, a failed one, or an answer that does not parse stays a card.
fn memory_tool_row(id: &ElementId, call: &ToolCall, folds: &Folds) -> Option<AnyElement> {
    // docs/90 6.5: a note Claude wrote or edited itself in the
    // project's shared memory folder is the same outcome as memory_save's.
    if native_memory_note(call) {
        let path = call.target.clone();
        let name = std::path::Path::new(&path).file_stem().and_then(|stem| stem.to_str()).unwrap_or_default().to_owned();
        let link = folds.link.clone();
        let open = move |_: &gpui::ClickEvent, window: &mut Window, cx: &mut App| {
            if let Some(link) = &link {
                link(LinkTarget::Path(path.clone()), window, cx);
            }
        };
        return Some(marker_row(id.clone()).glyph(IconName::File, None).text("Remembered for every agent in this project \u{b7} ").link(name, open).into_any_element());
    }
    let (ToolKind::Mcp { tool, .. }, ToolBody::Mcp { result_json, .. }) = (&call.kind, &call.body) else { return None };
    let tool = tool.rsplit("__").next().unwrap_or(tool);
    if call.status != ToolStatus::Success || !matches!(tool, "memory_save" | "memory_edit" | "session_search") {
        return None;
    }
    let answer = memory_answer(result_json)?;
    let field = |key: &str| answer.get(key).and_then(serde_json::Value::as_str).map(str::to_owned);
    let open = |path: String| {
        let link = folds.link.clone();
        move |_: &gpui::ClickEvent, window: &mut Window, cx: &mut App| {
            if let Some(link) = &link {
                link(LinkTarget::Path(path.clone()), window, cx);
            }
        }
    };
    let scope = field("scope").unwrap_or_else(|| "project memory".to_owned());
    match tool {
        "memory_save" => {
            let (title, path) = (field("saved")?, field("path")?);
            Some(marker_row(id.clone()).glyph(IconName::File, None).text(format!("Saved to {scope} \u{b7} ")).link(title, open(path)).into_any_element())
        }
        "memory_edit" => {
            if let Some(title) = field("removed") {
                return Some(marker_row(id.clone()).glyph(IconName::File, None).text(format!("Removed from {scope} \u{b7} ")).strong(title).into_any_element());
            }
            let (title, path) = (field("changed")?, field("path")?);
            Some(marker_row(id.clone()).glyph(IconName::File, None).text(format!("Updated in {scope} \u{b7} ")).link(title, open(path)).into_any_element())
        }
        _ => {
            let results = answer.get("results")?.as_array()?;
            if results.is_empty() {
                return Some(marker_row(id.clone()).glyph(IconName::Search, None).text("No past session matched").into_any_element());
            }
            let rows = results.iter().enumerate().map(|(index, result)| {
                let text = |key: &str| result.get(key).and_then(serde_json::Value::as_str).unwrap_or_default().to_owned();
                let label = crate::providers::ProviderId::parse_known(&text("provider")).map_or_else(|| text("provider"), |id| id.label().to_owned());
                let mut row = marker_row(ElementId::Name(format!("{id:?}-found-{index}").into()))
                    .glyph(IconName::Search, None)
                    .text("Found \u{b7} ")
                    .strong(text("title"))
                    .text(format!(" \u{b7} {label} \u{b7} {}", crate::usage_page::day_words(&text("date"), crate::usage_page::today())));
                // docs/90 8.5: Open selects the found session at
                // the hit; its read-only copy shows only when the session
                // cannot be opened.
                let session = text("session");
                if !session.is_empty() {
                    let copy = result.get("preview").and_then(serde_json::Value::as_str);
                    let found = baaz_core::origin::found_link(&session, &text("find"), copy);
                    let link = folds.link.clone();
                    row = row.text("  ").link("Open", move |_: &gpui::ClickEvent, window: &mut Window, cx: &mut App| {
                        if let Some(link) = &link {
                            link(LinkTarget::Url(found.clone()), window, cx);
                        }
                    });
                }
                row.into_any_element()
            });
            Some(v_flex().w_full().children(rows).into_any_element())
        }
    }
}

/// A bridge tool's answer as JSON: the result object itself, or the text
/// of an MCP content block holding it.
fn memory_answer(result_json: &str) -> Option<serde_json::Value> {
    let value: serde_json::Value = serde_json::from_str(result_json.trim()).ok()?;
    if value.is_object() && value.get("content").is_none() {
        return Some(value);
    }
    let text = value.pointer("/content/0/text").or_else(|| value.pointer("/0/text"))?.as_str()?;
    serde_json::from_str(text).ok()
}

/// The file a call read or wrote, when its header's target is one: what
/// the header's link opens (A-032). A command, a search or a web call has
/// none.
fn path_target(call: &ToolCall) -> Option<String> {
    let path = call.target.trim();
    (matches!(call.kind, ToolKind::Read | ToolKind::Edit | ToolKind::Write) && !path.is_empty() && !path.contains('\n')).then(|| path.to_owned())
}

fn tool_call_card(key: &str, turn_id: &str, id: ElementId, call: &ToolCall, answered: bool, folds: &Folds) -> AnyElement {
    if let Some(row) = memory_tool_row(&id, call, folds) {
        return row;
    }
    let block_id = call.id.clone();
    let full = folds.full_output.get(&block_id);
    let mut body = call.body.clone();
    // X2: an opened big diff is bounded — the display copy is cut to the
    // first hunk's first rows plus a count, while the stored block keeps
    // the whole diff.
    if let ToolBody::Edit { diff } = &body {
        let mut cut = display_diff(diff, DIFF_DISPLAY_CAP);
        cut.path = display_path(&cut.path, &folds.workspace_root, &home_dir());
        body = ToolBody::Edit { diff: cut };
    }
    // A fetched full output replaces the truncated visible text on the
    // server's result only: the card just renders what the fetch returned.
    if let (ToolBody::Shell { output_lines, .. }, Some(full)) = (&mut body, full) {
        if let FullOutputState::Ready { lines, capped } = &full.state {
            *output_lines = lines.clone();
            if *capped {
                output_lines.push(crate::full_output::CAPPED_MARKER.to_owned());
            }
        }
    }
    // D4: the "N more lines" row expands the body in place; on a truncated
    // card it also fetches the whole output (the fold flag flips either
    // way, so the fetched lines show unfolded).
    let (fetchable, idle) = full
        .map(|full| (full.fetchable, matches!(full.state, FullOutputState::Idle)))
        .unwrap_or((false, false));
    let show = folds.show_full_output.clone();
    let open_output = match (&call.body, folds.open_output.clone()) {
        (ToolBody::Shell { output_lines, exit_code, live, .. }, Some(open)) => Some((
            open,
            OutputOpen {
                block_id: block_id.clone(),
                command: call.target.clone(),
                exit: *exit_code,
                duration_ms: call.duration_ms,
                lines: output_lines.clone(),
                live: *live,
                fetchable,
            },
        )),
        _ => None,
    };
    // D51's terminal card: while the tab lives the body mirrors the
    // block's last lines from the frame's snapshot; once the tab is gone
    // (or under `--replay`, where the snapshot is empty) the card keeps
    // the folded result text.
    if is_terminal_card(call) {
        if let ToolBody::Shell { output_lines, live, .. } = &mut body {
            if let Some(mirror) = folds.terminal_mirror.get(&call.id).cloned() {
                *output_lines = mirror.lines;
                *live = mirror.live;
            }
        }
    }
    // D4 (docs/41 §2.5): an MCP call's verb is `server · tool`; its target
    // is the first parameter's value when the adapter repeated the verb.
    let own = crate::tool_words::own_tool_words(call);
    let (verb, target) = match (&call.kind, &call.body) {
        _ if own.is_some() => own.unwrap_or_default(),
        (ToolKind::Mcp { server, tool }, ToolBody::Mcp { params, .. }) => {
            let verb = format!("{server} · {tool}");
            let target = if call.target.trim().is_empty() || call.target == verb {
                params.first().map(|(_, value)| value.clone()).unwrap_or_default()
            } else {
                call.target.clone()
            };
            (verb, target)
        }
        _ => (call.verb.clone(), display_target(call, &folds.workspace_root, &home_dir())),
    };
    note_a_pruned_shot(&mut body, call.status);
    let unfold = unfold_key(key);
    let shown_body = body.clone();
    let (verb, status) = if folds.terminal_asks.waiting(call) { ("Waiting".into(), ToolStatus::Pending) } else { (verb, call.status) };
    let mut card = tool_card(id, verb, target, status, body)
        .duration_ms(call.duration_ms)
        .diff_stat(call.diff_stat)
        .open(folds.open(key, default_open(call) && !(answered && call_failed(call))))
        .unfolded(folds.open(&unfold, false));
    // A web result's title is the link (D4): it opens like a link in prose.
    // docs/90 7.9: a Browser card's kept screenshot hands its file's path,
    // which opens in the image view.
    if let Some(on_link) = folds.link.clone() {
        // A-032: a file call's path in the header opens like a path link.
        if let Some(path) = path_target(call) {
            let on_link = on_link.clone();
            card = card.on_target(move |_, window, cx| on_link(LinkTarget::Path(path.clone()), window, cx));
        }
        card = card.on_link(move |url, window, cx| {
            let target = if url.starts_with('/') { LinkTarget::Path(url) } else { LinkTarget::Url(url) };
            on_link(target, window, cx)
        });
    }
    // The output selects as one code cell (D6 follow-up; docs/43 §0): a
    // drag over a shell's output, or a read's, quotes as code.
    let output = match &shown_body {
        ToolBody::Shell { output_lines, .. } if !output_lines.is_empty() => Some((aui::transcript::output_text(output_lines, true), "shell".to_string())),
        ToolBody::Read { output_lines, .. } if !output_lines.is_empty() => {
            let lang = std::path::Path::new(&call.target).extension().map(|e| e.to_string_lossy().into_owned()).unwrap_or_default();
            Some((aui::transcript::output_text(output_lines, false), lang))
        }
        _ => None,
    };
    if let (Some((text, lang)), Some(on_event)) = (output, folds.span_event.clone()) {
        let owner = output_owner(turn_id, &call.id);
        let source = output_source(&text, &lang);
        // Its held span, else a sent quote's source flashing here, fading.
        let flash = folds.span_flash.as_ref().filter(|(o, _, _)| *o == owner && !folds.span_held.contains_key(&owner));
        let (range, strength) = match (folds.span_held.get(&owner), flash) {
            (Some((_, span)), _) => (output_range(span), 1.0),
            (None, Some((_, span, strength))) => (output_range(span), *strength),
            (None, None) => (None, 1.0),
        };
        card = card
            .selectable_output(aui::transcript::SelectionKey::new("code0"), range, None, move |event, window, cx| {
                on_event(owner.clone(), source.clone(), event, window, cx)
            })
            .output_selection_strength(strength);
    }
    card.on_intent({
        let toggle = folds.toggle.clone();
        let key = key.to_owned();
        move |intent, window, cx| match intent {
            ToolCardIntent::Unfold if open_output.is_some() => {
                if let Some((open, out)) = &open_output {
                    open(out.clone(), window, cx);
                }
            }
            ToolCardIntent::Unfold => {
                if fetchable && idle {
                    if let Some(show) = &show {
                        show(block_id.clone(), window, cx);
                    }
                }
                toggle(unfold.clone(), window, cx);
            }
            ToolCardIntent::Toggle => toggle(key.clone(), window, cx),
        }
    })
    .into_any_element()
}

/// The fold key of a card's "N more lines" row: the card's own key with a
/// suffix, so expanding the output in place persists like the card's own
/// toggle.
pub fn unfold_key(key: &str) -> String {
    format!("{key}:more")
}

/// The collapsed row a settled question leaves behind.
///
/// MSP settles a prompt six ways and only one of them is an answer, so the row
/// says which: an empty `Answer` after a cancel would otherwise read as
/// "Answered:" with nothing after it.
///
/// It reads the question too ("show the question as well
/// as the answer"): "Language — What is your favorite…" over "✓ Answered
/// `Python`".
fn settled_row(
    id: ElementId,
    header: &str,
    prompt: &str,
    options: &[aui_protocol::QuestionOption],
    answer: &Answer,
) -> AnyElement {
    let chips: Vec<SharedString> = answer
        .selected
        .iter()
        .filter_map(|i| options.get(*i))
        .map(|o| SharedString::from(o.label.clone()))
        .collect();
    let outcome = match (chips.is_empty(), &answer.other) {
        // The turn ended under it: nobody answered.
        (true, Some(text)) if text == provider::facts::QUESTION_STOPPED_TEXT => QuestionOutcome::Interrupted,
        // A settlement with free text and no chosen option is a clarification:
        // the person wrote instead of picking.
        (true, Some(text)) => QuestionOutcome::Clarified(SharedString::from(text.clone())),
        (true, None) => QuestionOutcome::Skipped,
        (false, _) => QuestionOutcome::Answered,
    };
    let mut chips = chips;
    chips.extend(answer.other.clone().filter(|_| outcome == QuestionOutcome::Answered).map(SharedString::from));
    answered_row(id, chips)
        .outcome(outcome)
        .question(aui::transcript::settled_question_text(header, prompt))
        .into_any_element()
}

/// A hairline marker row, tinted only where the marker carries a warning.
///
/// The tint is the design rules' one exception: status colour carries meaning,
/// so a retry and a hole in the transcript are warning-coloured and everything
/// else is the muted line iconography every other marker uses.
fn marker(id: ElementId, kind: &MarkerKind, text: &str, folds: &Folds, cx: &mut App) -> AnyElement {
    use aui_tokens::ActiveAui;
    let p = cx.aui().colors;
    let row = marker_row(id);
    match kind {
        // docs/90 3.2: the goal's stop rides this kind with its prefix
        // (`session::goals::GOAL_STOPPED_PREFIX`): "Goal stopped" and the
        // condition, said by Baaz in a row.
        MarkerKind::SessionStarted if text.starts_with(crate::session::goals::GOAL_STOPPED_PREFIX) => row
            .glyph(IconName::X, None)
            .text("Goal stopped ")
            .strong(text.trim_start_matches(crate::session::goals::GOAL_STOPPED_PREFIX).to_owned()),
        MarkerKind::SessionStarted => row.glyph(IconName::Clock, None).text(text.to_owned()),
        MarkerKind::ContextCompacted => row.text(text.to_owned()),
        // The fold's own text already ends in the mode's label, so the row does
        // not name it twice; the emphasis goes on the label inside the text.
        MarkerKind::PermissionModeChanged { mode } => {
            let head = text.strip_suffix(mode.label()).unwrap_or(text);
            row.glyph(IconName::Shield, Some(p.warning)).text(head.to_owned()).strong(mode.label())
        }
        // docs/90 7.1: the person's Stop reads "Stopped" on every provider
        // (`provider::facts::STOPPED_TEXT`); another cancellation says its
        // own sentence (a shutdown, a superseded turn).
        MarkerKind::TurnCancelled => row.glyph(IconName::X, None).text(text.to_owned()),
        MarkerKind::TurnRetracted => row.glyph(IconName::X, None).text("Prompt retracted"),
        // Two rows share this marker: the promise a `view/gap` makes, and the
        // withdrawal of it when the backfill gave up (finding
        // `client-adapter-7`). The promise's text names a raw cursor, which is
        // not for a reader; the withdrawal's names the reason, which is.
        MarkerKind::ViewGap if text.starts_with(provider::facts::BACKFILL_ABORTED_PREFIX) => row
            .glyph(IconName::X, Some(p.warning))
            .text("Backfill did not finish, so events may be missing above")
            .strong(text.trim_start_matches(provider::facts::BACKFILL_ABORTED_PREFIX).to_owned()),
        MarkerKind::ViewGap => row
            .glyph(IconName::Shield, Some(p.warning))
            .text("Some events were missed while disconnected"),
        // The fold knows the source session's id and nothing else; the sidebar
        // knows what it is called, so the title is joined in here.
        // docs/90 10.5: a branch's own first row also names the turn it
        // was cut at ("Forked from <id> at <turn>") and links back.
        MarkerKind::ForkedFrom => {
            let rest = text.strip_prefix("Forked from ").unwrap_or(text);
            let (source, at) = match rest.split_once(" at ") {
                Some((source, at)) => (source, Some(at)),
                None => (rest, None),
            };
            let label = folds.titles.get(source).cloned().unwrap_or_else(|| id_group(source));
            let row = match at {
                Some(at) => row.glyph(IconName::Git, None).text("Branched from ").strong(format!("{label} at \u{201c}{at}\u{201d}")),
                None => row.glyph(IconName::Git, None).text("Branched from ").strong(label),
            };
            match &folds.open_source {
                Some(open) => {
                    let (open, source) = (open.clone(), source.to_owned());
                    row.link("Open the source session", move |_, window, cx| open(source.clone(), window, cx))
                }
                None => row,
            }
        }
        // A handoff destination's origin marker: the quiet top line naming
        // where the session came from, with a link back to the source.
        // Without the back-link (a replayed transcript) the plain row
        // still says what happened.
        MarkerKind::HandOff { from, to } => {
            let row = row
                .hand_off(aui::transcript::HandOff {
                    from: (aui::transcript::provider_icon(*from), aui::composer::provider_display_name(aui::transcript::provider_icon(*from))),
                    to: (aui::transcript::provider_icon(*to), aui::composer::provider_display_name(aui::transcript::provider_icon(*to))),
                })
                .text(text.to_owned());
            match &folds.handoff_back {
                Some(back) => {
                    let (source, open) = (back.source.clone(), back.open.clone());
                    row.link("Open the source session", move |_, window, cx| {
                        open(source.clone(), window, cx)
                    })
                }
                None => row,
            }
        }
    }
    .into_any_element()
}

/// The first group of a uuid, which is what a session with no title is called
/// everywhere else in this app.
fn id_group(id: &str) -> String {
    id.split('-').next().unwrap_or(id).to_owned()
}

/// `12.4 s`, `1m 12s` — the library's own formatting, so every duration in
/// the app reads the same.
pub fn elapsed(ms: u64) -> SharedString {
    aui::transcript::format_duration(ms)
}

/// The empty transcript: what a brand-new session shows before the first turn.
///
/// `display` is the project's display name — a rename changes it without
/// touching the folder, so the caller resolves it rather than this function
/// deriving a folder name. `provider` is the session's own provider, whose
/// mark the tile wears; `hint` is the composer's own words (the session's
/// provider, or its configured agent by name), so the subtitle names
/// whoever the session runs on, never a hardcoded Muse.
pub fn empty_state(provider: crate::providers::ProviderId, display: &str, hint: &str, cx: &mut App) -> AnyElement {
    use aui_tokens::{ActiveAui, AuiStyled};
    let p = cx.aui().colors;
    // D4 (docs/41 §2.8): the mark on a 48 px Raised tile (radius 12, the
    // edge), the project's name as the title (600), the composer's own hint
    // in body muted; 40 px of padding above and below; no suggestion chips.
    v_flex()
        .size_full()
        .debug_selector(|| "session-hero".into())
        .items_center()
        .justify_center()
        .py(px(40.0))
        .child(
            div()
                .size(px(48.0))
                .rounded(px(12.0))
                .bg(p.surface_3)
                .border_1()
                .border_color(p.line)
                .flex()
                .items_center()
                .justify_center()
                .child(aui_icons::provider_mark(provider.icon()).size(px(24.0))),
        )
        .child(div().mt(px(12.0)).ui(TextRole::Title, cx).font_weight(gpui::FontWeight::SEMIBOLD).text_color(p.ink).child(display.to_owned()))
        .child(div().mt(px(6.0)).ui(TextRole::Body, cx).text_color(p.fg_muted).child(hint.to_owned()))
        .into_any_element()
}

/// A-003: the probe that links a file name in inline code (`report.md`, a
/// path with spaces) only when that file exists in the session's folder,
/// resolved as any link path is ([`crate::session::render::resolve_link_path`]).
/// Answers are kept a few seconds, so a frame stats each name at most once
/// in that time and a file the agent just wrote links soon after.
pub(crate) fn code_link_probe(workspace_root: &str) -> Option<aui::transcript::CodeLinkProbe> {
    if workspace_root.is_empty() {
        return None;
    }
    let root = std::path::PathBuf::from(workspace_root);
    Some(Rc::new(move |code: &str| {
        let exists = code_link_exists(&root, code);
        exists.then(|| code.to_owned())
    }))
}

/// Whether `code` names an existing file under `root`, cached per
/// (root, code) for `CODE_LINK_TTL`.
fn code_link_exists(root: &std::path::Path, code: &str) -> bool {
    thread_local! {
        static SEEN: std::cell::RefCell<HashMap<(std::path::PathBuf, String), (bool, std::time::Instant)>> = std::cell::RefCell::new(HashMap::new());
    }
    const CODE_LINK_TTL: std::time::Duration = std::time::Duration::from_secs(3);
    let key = (root.to_path_buf(), code.to_owned());
    if let Some(known) = SEEN.with(|seen| seen.borrow().get(&key).filter(|(_, at)| at.elapsed() < CODE_LINK_TTL).map(|(known, _)| *known)) {
        return known;
    }
    let exists = crate::session::render::resolve_link_path(root, code).is_file();
    SEEN.with(|seen| {
        let mut seen = seen.borrow_mut();
        if seen.len() > 512 {
            seen.clear();
        }
        seen.insert(key, (exists, std::time::Instant::now()));
    });
    exists
}

#[cfg(feature = "probe")]
#[cfg(test)]
mod tests;
