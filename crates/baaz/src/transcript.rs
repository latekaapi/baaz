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

/// What Baaz's own card for landing unproven work (F-199) is filed under.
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
/// in words (F-241): one of Baaz's own, or another MCP server's by its name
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
            _ => "",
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
/// provider asks ("Write this file?", docs/82 5.5) — the same words on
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
    /// docs/85 16.3: user turns offer Branch (the provider forks), and how
    /// many branches start at each message, by its turn id.
    pub branchable: bool,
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
    /// the layout global ([`crate::layout::Layout::get`]) every frame.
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
    /// docs/82 6.4: the turns (by checkpoint ref component) whose fold row
    /// offers "Undo turn", and its tap (the turn id, out). `None` while
    /// nothing can be undone (a turn running, no checkpoints, a replay): no
    /// action is drawn.
    pub undo_turn: Option<(Rc<HashSet<String>>, CardHandler)>,
    /// docs/82 6.4: turn id → the quiet note drawn under that undone turn.
    pub undone: Rc<HashMap<String, String>>,
    /// docs/82 7.5: the find bar's marks by markdown view — a user turn's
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
/// tool) the Changes pane takes from the session's checkpoint
/// ([`crate::right_scopes::ScopeState::session_paths`]).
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

/// The files each agent turn's calls name, by turn id (F-237): `None` when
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
/// by `;` (F-302: a failed `curl` stood under "Ran ls -la"). A heredoc, an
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
    /// Which failed turns still have their prompt text, so the button is only
    /// offered where pressing it would do something.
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
    /// Files edited or written.
    pub edits: u32,
    /// Shell commands run.
    pub commands: u32,
    /// The turn's wall-clock time, from its meta.
    pub elapsed_ms: u64,
    /// Summed `+` lines over the turn's diff stats.
    pub diff_added: u64,
    /// Summed `−` lines over the turn's diff stats.
    pub diff_removed: u64,
    /// Block indices hidden while the fold is closed, in turn order:
    /// tool cards, groups, thinking, and interim prose.
    pub folded: Vec<usize>,
    /// Block indices that stay visible while closed, in turn order.
    pub visible: Vec<usize>,
    /// The final answer's block index: the last non-blank text block.
    /// Rendered after the fold, never inside it.
    pub answer: Option<usize>,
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
/// and the summary read `ran 1 command` / `edited 1` for them (live
/// 2026-10-17); they stay visible as their own failed cards instead.
fn count_call(plan: &mut FoldPlan, call: &ToolCall) {
    let ran = match call.status {
        ToolStatus::Success => true,
        ToolStatus::Error => matches!(call.body, aui_protocol::ToolBody::Shell { exit_code: Some(_), .. }),
        _ => false,
    };
    if !ran {
        return;
    }
    match &call.kind {
        ToolKind::Read => plan.reads += 1,
        ToolKind::Edit | ToolKind::Write => plan.edits += 1,
        // F-309: answering a prompt or reading a tab ran no command.
        ToolKind::Shell if transcript_core::Verbs::is_terminal_other(&call.verb) => {}
        ToolKind::Shell => plan.commands += 1,
        _ => {}
    }
    if let Some(stat) = &call.diff_stat {
        plan.diff_added += stat.added;
        plan.diff_removed += stat.removed;
    }
}

/// B12: whether a tool call keeps its own row even inside a settled turn:
/// an error or cancelled call is an unrecovered failure until proven
/// otherwise, so it stays visible.
fn call_failed(call: &ToolCall) -> bool {
    matches!(call.status, ToolStatus::Error | ToolStatus::Cancelled)
}

/// docs/90 7.9 (F-067): an agent's screenshot is something to look at, not
/// work to count: its card (the picture in it) stays out of the fold.
/// Past [`SHOTS_SHOWN`] the earlier ones fold: a turn that took twelve
/// would stand three screens above its own answer.
fn shows_screenshot(call: &ToolCall) -> bool {
    matches!(&call.body, ToolBody::Browser { screenshot: Some(_), .. })
}

/// How many of a finished turn's screenshots stay out of its fold: the last
/// ones, which show the end state.
const SHOTS_SHOWN: usize = 3;

/// docs/90 F-259: a `!` line is the person's own and they asked to see what
/// it printed: never counted as the agent's work, never folded. `$` is the
/// face both Muse's session shell and Baaz's own line take.
fn persons_shell_line(call: &ToolCall) -> bool {
    matches!(call.kind, ToolKind::Shell) && call.verb == "$"
}

/// docs/85 12.3: a memory note saved or removed, or past sessions found,
/// is an outcome the person should see: its row stays out of the fold.
fn memory_outcome(call: &ToolCall) -> bool {
    if native_memory_note(call) {
        return true;
    }
    let ToolKind::Mcp { tool, .. } = &call.kind else { return false };
    let tool = tool.rsplit("__").next().unwrap_or(tool);
    call.status == ToolStatus::Success && matches!(tool, "memory_save" | "memory_edit" | "session_search")
}

/// docs/90 F-356: a provider's own subagent can outlive the turn that
/// started it. While it works its row stays in view: the turn's fold said
/// "Worked for 9 s" and the chat looked finished.
fn agent_at_work(call: &ToolCall) -> bool {
    matches!(call.kind, ToolKind::SubAgent) && call.status == ToolStatus::Running
}

/// docs/90 F-354: a worker's answer stands in its chat as its words, not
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
/// not be read is no failure of the work once another is (docs/90 F-279:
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
/// agent went on (docs/90 F-279). A command this cannot read through is not.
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
/// answer before kept-visible blocks that came after it.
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
            // the cap's turns had been seen (perf audit 2026-10-16).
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
    /// Verb naming the current call: present tense while in flight
    /// ("Running"), past tense once everything finished ("Ran").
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
    /// Whether any member call is still in flight: the row spins and
    /// ticks only then. An all-finished run reads past tense with its
    /// measured total.
    pub running: bool,
    /// Whether the named call waits on the person (it has not run): the row
    /// draws neither the spinner nor the done check (docs/90 11.9, F-108).
    pub waiting: bool,
}

/// B12: present-tense verb and target naming one tool call on a live row.
///
/// Q1: the progressive verb ("Running") names only a call still in
/// flight. A finished call reads in its settled tense — the card's own
/// verb, which every fold writes past-tense on completion ("Ran",
/// "Searched", "Read") — so a finished shell never reads "Running".
///
/// docs/90 2.10 (F-094): a call waiting on the person (Pending: its own
/// card, or queued behind another call's card) reads "Waiting to …",
/// never "Running" and never its past tense.
pub fn run_verb_target(call: &ToolCall) -> (String, String) {
    if let Some(words) = crate::tool_words::own_tool_words(call) {
        return words;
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
/// with its changed lines or its result, and the card goes (F-215).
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
                // F-355: calls that ran side by side count their time once.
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
        runs.push(LiveRun {
            earlier: blocks_taken.len() - 1,
            blocks: blocks_taken,
            verb,
            target,
            command: matches!(speaker.kind, ToolKind::Shell),
            elapsed_ms: run_ms,
            running,
            waiting: speaker.status == ToolStatus::Pending,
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
/// is per turn id (the library's [`turn_selected_text`]), not per row, so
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

/// How-long-ago words for a turn's timestamp: `just now`, `N minutes ago`,
/// `N hours ago`, `yesterday`, else the calendar date (`Sep 8`, with the
/// year when it is not this one).
///
/// The sibling of the sidebar's `elapsed_at` and the library's `format_age`:
/// the same explicit-clock discipline — the caller reads its clock once per
/// frame ([`transcript_now_ms`]) and hands both instants in, so one frame
/// formats once — the same quantisation against the same saturation (a stamp
/// from the future reads `just now`), with the words a caption needs.
pub fn relative_words(sent_ms: u64, now_ms: u64) -> String {
    let seconds = now_ms.saturating_sub(sent_ms) / 1000;
    match seconds {
        s if s < 60 => "just now".to_owned(),
        s if s < 3_600 => {
            let minutes = s / 60;
            if minutes == 1 {
                "1 minute ago".to_owned()
            } else {
                format!("{minutes} minutes ago")
            }
        }
        s if s < 86_400 => {
            let hours = s / 3_600;
            if hours == 1 {
                "1 hour ago".to_owned()
            } else {
                format!("{hours} hours ago")
            }
        }
        s if s < 172_800 => "yesterday".to_owned(),
        _ => {
            use chrono::{Datelike, TimeZone};
            let sent = chrono::Local.timestamp_millis_opt(sent_ms as i64).single();
            let now = chrono::Local.timestamp_millis_opt(now_ms as i64).single();
            match (sent, now) {
                (Some(sent), Some(now)) if sent.year() == now.year() => sent.format("%b %-d").to_string(),
                (Some(sent), Some(_)) => sent.format("%b %-d, %Y").to_string(),
                _ => "older".to_owned(),
            }
        }
    }
}

/// The age caption for a turn with a reported timestamp, else `None` — a
/// turn the wire never timed draws no caption and keeps its old height.
fn turn_age(timestamp: Option<u64>, now_ms: u64) -> Option<String> {
    timestamp.map(|sent| relative_words(sent, now_ms))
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
            // docs/90 5.4 (rule 35): words Baaz, a lead or another session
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
            // person added to it (docs/90 10.2, F-049); selecting in them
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
            // docs/85 16.3: Branch from here, where the provider forks; the
            // count of branches started at this message under its bubble.
            if folds.branchable {
                turn = turn.actions(&[UserTurnAction::Edit, UserTurnAction::Copy, UserTurnAction::Branch]);
            }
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
                        text_card(ElementId::from(SharedString::from(key.clone())), id, &result, false, last, library_meta, *timestamp, folds, marks)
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
                    match live_runs(turn, folds.now_ms, &folds.tool_starts)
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
/// wired — plus, on a turn Undo can act on (docs/82 6.4), the quiet text
/// action "Undo turn" at the row's right end, shown while the row is hovered
/// (its box always laid out, so nothing shifts under the pointer).
fn fold_header_row(turn_id: &str, plan: &FoldPlan, open: bool, folds: &Folds, cx: &App) -> AnyElement {
    use aui_protocol::DiffStat;
    let id = ElementId::from(SharedString::from(format!("{turn_id}:fold")));
    let diff = (plan.diff_added + plan.diff_removed > 0).then_some(DiffStat {
        added: plan.diff_added,
        removed: plan.diff_removed,
        files: 0,
    });
    let toggle = folds.toggle.clone();
    let key = fold_key(turn_id);
    let open_diff = folds.open_turn_diff.clone();
    let undo = folds.undo_turn.as_ref().filter(|(offered, _)| offered.contains(&crate::checkpoints::component(turn_id))).map(|(_, undo)| undo.clone());
    let fold = {
        let turn_id = turn_id.to_owned();
        turn_fold(id, plan.elapsed_ms, plan.reads, plan.edits, plan.commands)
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

/// docs/82 6.4: the quiet note under an undone turn ("Turn undone · 2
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

/// B12fix: the one-line text an Artifact tool folds to: `published
/// <title or url>` when the result names what it made, else the tool's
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

/// Previously stored child-loss rows used these generic item kinds. Both
/// representations keep the same collapsible preview and fold placement.
const STORED_CHILD_EXITS: [(&str, ProviderId); 2] = [
    ("codex-child-exited", ProviderId::Codex),
    ("claude-child-exited", ProviderId::ClaudeCode),
];

fn compact_exit(block: &Block) -> Option<(&str, &str)> {
    let Block::Error { title, detail, retryable: false } = block else { return None };
    let label = title.strip_suffix(" stopped unexpectedly")?;
    STORED_CHILD_EXITS.iter().any(|(_, provider)| provider.label() == label).then_some((title, detail))
}

fn generic_header<'a>(kind: &'a str, status: &'a str) -> (std::borrow::Cow<'a, str>, &'a str) {
    match STORED_CHILD_EXITS.iter().find(|(stored, _)| kind == *stored) {
        Some((_, provider)) => (format!("{} stopped unexpectedly", provider.label()).into(), ""),
        None => (kind.into(), status),
    }
}

/// Whether the agent said anything after the block at `index`. Once true it
/// stays true while the turn grows, so a failed card closes once: the turn's
/// answer comes and goes as words and calls alternate, and the cards flipped
/// with it (F-389).
fn words_follow(blocks: &[Block], index: usize) -> bool {
    blocks[index..].iter().skip(1).any(|block| matches!(block, Block::Text { text, .. } if !text.trim().is_empty()))
}

/// One block of an assistant turn.
///
/// `last` and `meta` exist for one reason: the per-turn token footer belongs
/// under the reply, and [`assistant_turn`] is the component that draws it, so
/// the turn's closing text block is the one that carries the meta. `meta` is
/// `None` on a silent turn, which gets Baaz's own footer row instead
/// (see [`silent_footer_row`]): the library must not draw its own underneath.
/// `answered` is a block with words of the agent's below it: a failure it
/// got past keeps its line and starts closed (docs/90 F-279).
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
            text_card(id, turn_id, text, *streaming, last, meta, timestamp, folds, marks)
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
            generic_card(key, id, &kind, status, text, folds)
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

/// docs/90 5.4 (rule 35, concept 5): a message the person did not write —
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
            baaz_core::origin::Origin::Lead { .. } => "Open your lead".to_owned(),
            _ => "Open the session that sent this".to_owned(),
        };
        aui::data::record_ax_label(&label);
        words = words.child(
            gpui_kit::base::Link::new(SharedString::from(format!("{id}:origin-sender")))
                .tab_stop(false)
                .flex_none()
                .underline()
                .cursor_pointer()
                .hover(|style| style.text_color(p.ink))
                .accessibility_label(label.clone())
                .on_activate(move |_, window, cx| open_sender(sender.clone(), window, cx))
                .child(label),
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
        .image_root((!folds.workspace_root.is_empty()).then(|| SharedString::from(folds.workspace_root.clone())));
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
    // The turn's own held span, if any (C8b). Sibling text blocks share
    // the turn id, so a span over one block's `p0` also tints the other's
    // — the library scopes keys to the markdown view, and a turn holds
    // several. The source that travels back with an event is still exactly
    // this block's text, so ⌘C copies what was dragged.
    // A sent quote's source flashes here once (docs/43 §0), fading.
    turn = match (folds.span_held.get(turn_id), folds.span_flash.as_ref().filter(|(t, _, _)| t == turn_id)) {
        (None, Some((_, span, strength))) => turn.span_selection(Some(span)).span_strength(*strength),
        (held, _) => turn.span_selection(held.map(|(_, held)| held)),
    };
    if let Some(on_event) = &folds.span_event {
        let on_event = on_event.clone();
        let (owner, source) = (turn_id.to_owned(), text.to_owned());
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
    group.into_any_element()
}

/// The pending approval's subtitle (docs/41 §2.6): what is wanted, where —
/// "The agent wants to run a shell command in acme-web". It names no
/// provider (docs/82 5.5, rule 14): the card is the same on every one.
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

/// Why a card asks, when Baaz knows: its own says it (F-210), and one a
/// provider put up for a push Baaz stopped carries Baaz's words among its own
/// (F-240). One the provider asks for itself says nothing of it, so the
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

/// What a card shows of a call to one of Baaz's own tools (F-375): while it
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
        .title(approval_title(*body_kind, tool))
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

/// A failed turn. The retry resends the failed turn's own input, so it is
/// only offered when the app still has that text: a button that would send an
/// empty prompt is worse than no button.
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

/// The turn a span owner belongs to: itself, or a tool output's turn.
pub fn output_owner_turn(owner: &str) -> &str {
    owner.split_once(OUTPUT_OWNER).map(|(turn, _)| turn).unwrap_or(owner)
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

/// A Baaz session or memory tool's answer as one quiet row (docs/85 12.3)
/// instead of a tool card: "Saved to project memory · <title>" opening the
/// note, "Removed from project memory · <title>", and one row per found
/// session whose Open shows a read-only copy in the right pane. Any other
/// call, a failed one, or an answer that does not parse stays a card.
fn memory_tool_row(id: &ElementId, call: &ToolCall, folds: &Folds) -> Option<AnyElement> {
    // docs/90 6.5 (F-075): a note Claude wrote or edited itself in the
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
                // docs/90 8.5 (F-074): Open selects the found session at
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
    let unfold = unfold_key(key);
    let shown_body = body.clone();
    let mut card = tool_card(id, verb, target, call.status, body)
        .duration_ms(call.duration_ms)
        .diff_stat(call.diff_stat)
        .open(folds.open(key, default_open(call) && !(answered && call_failed(call))))
        .unfolded(folds.open(&unfold, false));
    // A web result's title is the link (D4): it opens like a link in prose.
    // docs/90 7.9: a Browser card's kept screenshot hands its file's path,
    // which opens in the image view.
    if let Some(on_link) = folds.link.clone() {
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
/// It reads the question too (owner 2026-10-31: "show the question as well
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
        // The turn ended under it (F-146): nobody answered.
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
        // condition, said by Baaz in a row (rule 35).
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
/// deriving a folder name. `provider` is the session's own provider: the
/// subtitle names whoever the session runs on, never a hardcoded Muse.
pub fn empty_state(provider: crate::providers::ProviderId, display: &str, cx: &mut App) -> AnyElement {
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
        .child(div().mt(px(6.0)).ui(TextRole::Body, cx).text_color(p.fg_muted).child(provider.composer_placeholder()))
        .into_any_element()
}

#[cfg(feature = "probe")]
#[cfg(test)]
mod tests {
    use super::*;

    fn assistant(blocks: Vec<Block>, reasoning_tokens: u64) -> Turn {
        Turn::Assistant {
            id: "turn-1".to_owned(),
            blocks,
            meta: TurnMeta {
                model: "muse-spark-1.3-contributor".to_owned(),
                duration_ms: 17_339,
                tokens_in: 58_527,
                tokens_out: 625,
                reasoning_tokens,
                cost_usd: 0.0,
                ..TurnMeta::default()
            },
            timestamp: None,
        }
    }

    fn text_block() -> Block {
        Block::Text { text: "done".to_owned(), streaming: false }
    }

    fn thinking_block() -> Block {
        Block::Thinking {
            text: "hmm".to_owned(),
            elapsed_ms: 0,
            summary: None,
            state: ThinkingState::Done,
        }
    }

    /// A provider's own card for a push says it is a push (B-07).
    #[test]
    fn a_push_card_says_it_is_a_push_on_any_provider() {
        use provider::shell_guard::Push;
        let told = format!("Bash: {}", Push::Plain.reason());
        assert_eq!(super::why_it_asks("toolu_1", &told, "").as_deref(), Some(Push::Plain.reason()));
        assert_eq!(super::why_it_asks("toolu_1", Push::Force.reason(), "").as_deref(), Some(Push::Force.reason()));
        assert_eq!(super::why_it_asks("toolu_1", "the model says it is safe", "ls"), None);
        assert_eq!(super::why_it_asks("codex-1", "", "git commit -m x && git push").as_deref(), Some(Push::Plain.reason()));
        assert_eq!(super::why_it_asks("codex-1", "", "git push -f").as_deref(), Some("This replaces or deletes work on a remote."));
    }

    #[test]
    fn display_path_without_a_workspace_still_abbreviates_home() {
        // Review finding: an empty root made every path "inside".
        assert_eq!(display_path("/Users/ada/notes/a.md", "", "/Users/ada"), "~/notes/a.md");
        assert_eq!(display_path("/Users/ada/notes/a.md", "/", "/Users/ada"), "~/notes/a.md");
        assert_eq!(display_path("/etc/hosts", "", "/Users/ada"), "/etc/hosts");
    }

    /// One list row per block, plus the bubble: the virtual list's item
    /// count is the sum of these over the cached turns. Billed reasoning
    /// with no reasoning block adds no row of its own (owner 2026-10-14):
    /// the count rides the library's hover footer.
    #[test]
    fn rows_are_blocks_only() {
        let user = Turn::User { id: "u".to_owned(), text: "hi".to_owned(), attachments: vec![], mentions: vec![], timestamp: None };
        assert_eq!(turn_rows(&user), 1);
        assert_eq!(turn_rows(&assistant(vec![text_block(), text_block(), text_block()], 0)), 3);
        assert_eq!(turn_rows(&assistant(vec![text_block()], 419)), 1);
    }

    #[test]
    fn turn_ages_are_just_now_under_a_minute() {
        let now = 1_800_000_000_000;
        assert_eq!(relative_words(now, now), "just now");
        assert_eq!(relative_words(now - 59_000, now), "just now");
        // A stamp from the future reads as now, never negative.
        assert_eq!(relative_words(now + 60_000, now), "just now");
    }

    #[test]
    fn turn_ages_count_minutes_then_hours() {
        let now = 1_800_000_000_000;
        assert_eq!(relative_words(now - 60_000, now), "1 minute ago");
        assert_eq!(relative_words(now - 59 * 60_000, now), "59 minutes ago");
        assert_eq!(relative_words(now - 3_600_000, now), "1 hour ago");
        assert_eq!(relative_words(now - 23 * 3_600_000, now), "23 hours ago");
    }

    #[test]
    fn turn_ages_say_yesterday_for_the_second_day() {
        let now = 1_800_000_000_000;
        assert_eq!(relative_words(now - 86_400_000, now), "yesterday");
        assert_eq!(relative_words(now - 47 * 3_600_000, now), "yesterday");
    }

    #[test]
    fn turn_ages_fall_back_to_the_calendar_date() {
        use chrono::{Datelike, TimeZone};
        let now = chrono::Local::now().timestamp_millis().max(0) as u64;
        let sent = now - 5 * 86_400_000;
        let date = chrono::Local.timestamp_millis_opt(sent as i64).single().expect("representable");
        let expected = if date.year() == chrono::Local::now().year() {
            date.format("%b %-d").to_string()
        } else {
            date.format("%b %-d, %Y").to_string()
        };
        assert_eq!(relative_words(sent, now), expected);
    }

    #[test]
    fn an_untimed_turn_has_no_age_caption() {
        assert_eq!(turn_age(None, 1_800_000_000_000), None);
        assert_eq!(turn_age(Some(1_800_000_000_000), 1_800_000_000_000).as_deref(), Some("just now"));
    }

    /// Q2 (Q2b: renamed so the gate filter `transcript` matches the test
    /// name as well as its module): a Claude Code wire id never reaches
    /// the footer raw — the footer reads the humanised label, while other
    /// lanes' ids pass through untouched.
    #[test]
    fn transcript_footer_humanises_a_claude_code_wire_id() {
        assert_eq!(footer_model_label("claude-haiku-4-5-20251001"), "Haiku 4.5");
        assert_eq!(footer_model_label("claude-opus-5[1m]"), "Opus 5 · 1M");
        assert_eq!(
            footer_model_label("muse-spark-1.3-contributor"),
            "muse-spark-1.3-contributor"
        );
    }

    fn shell_call(verb: &str, target: &str) -> ToolCall {
        ToolCall {
            id: "call-1".to_owned(),
            kind: ToolKind::Shell,
            verb: verb.to_owned(),
            target: target.to_owned(),
            status: aui_protocol::ToolStatus::Success,
            duration_ms: None,
            body: ToolBody::Shell { output_lines: vec!["ok".to_owned()], exit_code: Some(0), live: false },
            diff_stat: None,
        }
    }

    /// X2: an all-addition diff with `lines` rows, shaped like the folds'
    /// Write cards (Codex `fileChange` adds, Claude Code Write content).
    fn write_call(lines: usize) -> ToolCall {
        let diff = Diff {
            path: "index.html".to_owned(),
            hunks: vec![Hunk {
                header: format!("@@ -0,0 +1,{lines} @@"),
                lines: (1..=lines)
                    .map(|n| DiffLine {
                        kind: DiffKind::Add,
                        old_no: None,
                        new_no: Some(n as u32),
                        text: format!("<p>line {n}</p>"),
                    })
                    .collect(),
            }],
            added: lines as u32,
            removed: 0,
        };
        ToolCall {
            id: "call-write".to_owned(),
            kind: ToolKind::Write,
            verb: "Wrote".to_owned(),
            target: "index.html".to_owned(),
            status: aui_protocol::ToolStatus::Success,
            duration_ms: None,
            body: ToolBody::Edit { diff },
            diff_stat: None,
        }
    }

    /// The diff out of a test edit card.
    fn edit_diff(call: &ToolCall) -> Diff {
        match &call.body {
            ToolBody::Edit { diff } => diff.clone(),
            _ => panic!("test helper builds an edit card"),
        }
    }

    /// X2: the owner's 233-line HTML write starts closed — the wall of
    /// numbered HTML that prompted this task.
    #[test]
    fn a_233_line_write_starts_closed() {
        assert!(!default_open(&write_call(233)));
    }

    /// X2: a 5-line edit keeps today's open default, and so does the
    /// boundary itself — only *more than* 12 changed lines folds.
    #[test]
    fn small_edits_start_open() {
        let mut edit = write_call(5);
        edit.kind = ToolKind::Edit;
        edit.verb = "Edited".to_owned();
        assert!(default_open(&edit));
        assert!(default_open(&write_call(12)));
        assert!(!default_open(&write_call(13)));
    }

    /// X2: context rows are not changes — a big context with a small edit
    /// still starts open.
    #[test]
    fn context_rows_do_not_fold_a_card() {
        let mut call = write_call(5);
        if let ToolBody::Edit { diff } = &mut call.body {
            for line in &mut diff.hunks[0].lines {
                line.kind = DiffKind::Context;
            }
        }
        assert!(default_open(&call));
    }

    /// X2: non-edit cards always keep the open default.
    #[test]
    fn shell_cards_start_open() {
        assert!(default_open(&shell_call("Ran", "npm test")));
    }

    /// 11.7 (F-058): an edit a sub-agent made is the session's, and the cache
    /// key moves when the sub-agent makes another.
    #[test]
    fn session_edits_descend_into_sub_agents() {
        let edit = |target: &str| Block::ToolCall {
            id: format!("e-{target}"),
            kind: ToolKind::Edit,
            verb: "Edited".to_owned(),
            target: target.to_owned(),
            status: aui_protocol::ToolStatus::Success,
            duration_ms: None,
            body: ToolBody::None,
            diff_stat: None,
        };
        let agent = |files: &[&str]| Block::ToolCall {
            id: "c-agent".to_owned(),
            kind: ToolKind::SubAgent,
            verb: "Ran agent".to_owned(),
            target: "a task".to_owned(),
            status: aui_protocol::ToolStatus::Running,
            duration_ms: None,
            body: ToolBody::SubAgent { turns: vec![assistant(files.iter().map(|f| edit(f)).collect(), 0)] },
            diff_stat: None,
        };
        let one = vec![assistant(vec![edit("a.rs"), agent(&["src/b.rs"]), edit("c.rs")], 0)];
        assert_eq!(session_edited_paths(&one), vec!["a.rs", "src/b.rs", "c.rs"]);
        let two = vec![assistant(vec![edit("a.rs"), agent(&["src/b.rs", "src/d.rs"]), edit("c.rs")], 0)];
        assert_ne!(edited_paths_cache_key(&one), edited_paths_cache_key(&two));
    }

    /// F-237: a turn of reads and edits names its files; a command, a patch
    /// of several files or an agent with no calls of its own may have touched
    /// any.
    #[test]
    fn a_turn_that_only_reads_and_edits_names_its_files() {
        let call = |kind: ToolKind, target: &str, files: u64, body: ToolBody| Block::ToolCall {
            id: target.to_owned(),
            kind,
            verb: String::new(),
            target: target.to_owned(),
            status: aui_protocol::ToolStatus::Success,
            duration_ms: None,
            body,
            diff_stat: Some(aui::protocol::DiffStat { added: 1, removed: 0, files }),
        };
        let edit = |target: &str, files| call(ToolKind::Edit, target, files, ToolBody::None);
        let named = |blocks: Vec<Block>| turn_calls(&[assistant(blocks, 0)]).into_values().next().expect("one turn");
        let read = call(ToolKind::Read, "b.rs", 0, ToolBody::None);
        assert_eq!(named(vec![read.clone(), edit("a.rs", 1)]), Some(vec!["a.rs".to_owned()]));
        assert_eq!(named(vec![read]), Some(Vec::new()));
        assert_eq!(named(vec![edit("a.rs", 2)]), None);
        assert_eq!(named(vec![edit("a.rs", 1), call(ToolKind::Shell, "make", 0, ToolBody::None)]), None);
        let agent = |turns| call(ToolKind::SubAgent, "look", 0, ToolBody::SubAgent { turns });
        assert_eq!(named(vec![agent(Vec::new())]), None);
        assert_eq!(named(vec![agent(vec![assistant(vec![edit("c.rs", 1)], 0)])]), Some(vec!["c.rs".to_owned()]));
        assert_eq!(named(vec![call(ToolKind::Mcp { server: "x".into(), tool: "y".into() }, "y", 0, ToolBody::None)]), None);
    }

    /// B8b: the session's edited files in edit order — two Edit blocks plus
    /// a grouped edit, with reads, shell calls and blanks filtered out and
    /// repeats keeping their first position.
    #[test]
    fn session_edits_list_edited_files_in_edit_order() {
        fn edit_call(target: &str) -> ToolCall {
            let mut call = write_call(3);
            call.kind = ToolKind::Edit;
            call.verb = "Edited".to_owned();
            call.target = target.to_owned();
            call
        }
        let mut read = write_call(3);
        read.kind = ToolKind::Read;
        read.target = "notes.md".to_owned();
        let mut blank = write_call(3);
        blank.kind = ToolKind::Edit;
        blank.target = "   ".to_owned();
        let repeat = edit_call("src/b.rs");
        let turns = vec![
            assistant(
                vec![
                    Block::ToolCall {
                        id: "c-read".to_owned(),
                        kind: read.kind.clone(),
                        verb: read.verb.clone(),
                        target: read.target.clone(),
                        status: aui_protocol::ToolStatus::Success,
                        duration_ms: None,
                        body: ToolBody::None,
                        diff_stat: None,
                    },
                    Block::ToolCall {
                        id: "c-1".to_owned(),
                        kind: ToolKind::Edit,
                        verb: "Edited".to_owned(),
                        target: "src/b.rs".to_owned(),
                        status: aui_protocol::ToolStatus::Success,
                        duration_ms: None,
                        body: ToolBody::None,
                        diff_stat: None,
                    },
                ],
                0,
            ),
            assistant(
                vec![
                    Block::ToolGroup {
                        calls: vec![edit_call("src/a.rs"), shell_call("Ran", "cargo test")],
                        summary: "edited".to_owned(),
                        state: ActivityState::Done,
                    },
                    Block::ToolCall {
                        id: "c-blank".to_owned(),
                        kind: ToolKind::Edit,
                        verb: "Edited".to_owned(),
                        target: "   ".to_owned(),
                        status: aui_protocol::ToolStatus::Success,
                        duration_ms: None,
                        body: ToolBody::None,
                        diff_stat: None,
                    },
                    Block::ToolCall {
                        id: "c-repeat".to_owned(),
                        kind: repeat.kind.clone(),
                        verb: repeat.verb.clone(),
                        target: repeat.target.clone(),
                        status: aui_protocol::ToolStatus::Success,
                        duration_ms: None,
                        body: ToolBody::None,
                        diff_stat: None,
                    },
                ],
                0,
            ),
        ];
        assert_eq!(session_edited_paths(&turns), vec!["src/b.rs".to_owned(), "src/a.rs".to_owned()]);
        assert!(session_edited_paths(&[]).is_empty());
    }

    #[test]
    fn the_edits_cache_key_is_turns_then_last_blocks() {
        // B8c: the Changes pane caches the edit list on (turn count, last
        // turn's block count) — O(1), no block scan.
        assert_eq!(edited_paths_cache_key(&[]), (0, 0));
        let one = vec![assistant(vec![text_block()], 0)];
        assert_eq!(edited_paths_cache_key(&one), (1, 1));
        let two = vec![assistant(vec![text_block()], 0), assistant(vec![text_block(), text_block()], 0)];
        assert_eq!(edited_paths_cache_key(&two), (2, 2));
        // A user turn last carries no blocks.
        let user = Turn::User {
            id: "u-1".to_owned(),
            text: "hi".to_owned(),
            attachments: Vec::new(),
            mentions: Vec::new(),
            timestamp: None,
        };
        let mixed = vec![assistant(vec![text_block(), text_block(), text_block()], 0), user];
        assert_eq!(edited_paths_cache_key(&mixed), (2, 0));
    }

    /// X2: an opened big diff draws the first 40 rows of the first hunk
    /// plus a final `… N more lines` row counting its dropped rows.
    #[test]
    fn opened_big_diffs_show_forty_rows_and_a_count() {
        let shown = display_diff(&edit_diff(&write_call(233)), DIFF_DISPLAY_CAP);
        assert_eq!(shown.hunks.len(), 1);
        assert_eq!(shown.hunks[0].lines.len(), DIFF_DISPLAY_CAP + 1);
        assert_eq!(shown.hunks[0].lines[DIFF_DISPLAY_CAP].text, "… 193 more lines");
        // The chip counts still describe the whole change.
        assert_eq!((shown.added, shown.removed), (233, 0));
    }

    /// X2 review: every hunk after the first survives — a small edit in
    /// two places keeps both, and a long first hunk is cut without taking
    /// the later ones with it.
    #[test]
    fn later_hunks_are_never_dropped() {
        let mut two = edit_diff(&write_call(3));
        let mut second = two.hunks[0].clone();
        second.header = "@@ -20,0 +20,3 @@".to_owned();
        two.hunks.push(second.clone());
        assert_eq!(display_diff(&two, DIFF_DISPLAY_CAP), two);

        let mut long = edit_diff(&write_call(100));
        long.hunks.push(second);
        let shown = display_diff(&long, DIFF_DISPLAY_CAP);
        assert_eq!(shown.hunks.len(), 2);
        assert_eq!(shown.hunks[0].lines[DIFF_DISPLAY_CAP].text, "… 60 more lines");
        assert_eq!(shown.hunks[1].lines.len(), 3);
    }

    /// X2: short diffs pass through untouched — no count row appended.
    #[test]
    fn short_diffs_pass_through_unchanged() {
        let diff = edit_diff(&write_call(5));
        assert_eq!(display_diff(&diff, DIFF_DISPLAY_CAP), diff);
    }

    /// X2: a heredoc command's header is its first line only — the whole
    /// script is no longer the card's title.
    #[test]
    fn a_heredoc_header_is_its_first_line_only() {
        let command = "cat > /tmp/x.html <<'EOF'\n<html>\n<body>\nEOF";
        assert_eq!(
            display_target(&shell_call("Ran", command), "/ws", "/home/u"),
            "cat > /tmp/x.html <<'EOF'"
        );
    }

    /// F-302: lines that are commands of their own are all named.
    #[test]
    fn a_header_names_every_command_of_several_lines() {
        let shown = |command: &str| display_target(&shell_call("Ran", command), "/ws", "/home/u");
        assert_eq!(shown("ls -la\nnpm run build\ncurl -sS http://localhost/"), "ls -la; npm run build; curl -sS http://localhost/");
        assert_eq!(shown("cd app\npython3 -c 'import os\nprint(1)'"), "cd app; python3 -c 'import os");
        assert_eq!(shown("npm test \\\n  --watch"), "npm test \\");
    }

    /// X2: a long first line caps at ~160 chars with `…`.
    #[test]
    fn long_commands_cap_with_an_ellipsis() {
        let command = "x".repeat(200);
        let shown = display_target(&shell_call("Ran", &command), "/ws", "/home/u");
        assert_eq!(shown.chars().count(), COMMAND_TARGET_CHARS + 1);
        assert!(shown.ends_with('…'));
    }

    /// X2: a short single-line command shows whole, and relative
    /// non-shell targets are never touched.
    #[test]
    fn short_commands_and_non_shell_targets_show_whole() {
        assert_eq!(display_target(&shell_call("Ran", "npm test"), "/ws", "/home/u"), "npm test");
        let write = write_call(5);
        assert_eq!(display_target(&write, "/ws", "/home/u"), "index.html");
    }

    /// Z6b: an absolute path inside the workspace reads relative to it.
    #[test]
    fn inside_the_workspace_reads_relative() {
        assert_eq!(
            display_path("/ws/crates/baaz/src/app.rs", "/ws", "/home/u"),
            "crates/baaz/src/app.rs"
        );
    }

    /// Z6b: an absolute path outside the workspace stays absolute, with
    /// `$HOME` abbreviated to `~`.
    #[test]
    fn outside_the_workspace_stays_absolute_with_home_abbreviated() {
        assert_eq!(display_path("/home/u/other/file.rs", "/ws", "/home/u"), "~/other/file.rs");
        assert_eq!(display_path("/etc/passwd", "/ws", "/home/u"), "/etc/passwd");
        assert_eq!(display_path("/home/u", "/ws", "/home/u"), "~");
    }

    /// Z6b: the workspace root itself has no relative remainder, and a
    /// sibling directory sharing a string prefix is outside.
    #[test]
    fn the_root_itself_and_a_shared_prefix_sibling_stay_absolute() {
        assert_eq!(display_path("/a/harness", "/a/harness", "/home/u"), "/a/harness");
        assert_eq!(
            display_path("/a/harness-int/x.rs", "/a/harness", "/home/u"),
            "/a/harness-int/x.rs"
        );
    }

    /// Z6b: file cards show the shortened path while the block keeps the
    /// full target for reveals.
    #[test]
    fn file_card_headers_shorten_but_keep_the_full_target() {
        let mut read = shell_call("Read", "/ws/src/main.rs");
        read.kind = ToolKind::Read;
        assert_eq!(display_target(&read, "/ws", "/home/u"), "src/main.rs");
        assert_eq!(read.target, "/ws/src/main.rs");
        let mut read = shell_call("Read", "/home/u/notes/todo.md");
        read.kind = ToolKind::Read;
        assert_eq!(display_target(&read, "/ws", "/home/u"), "~/notes/todo.md");
    }

    /// W7b, provider-free since docs/82 5.5: the pending question says
    /// what is asked and fits the tool, the same on every provider; a tool
    /// the table does not name asks by its body kind. Drop a verb arm and
    /// its line here names the fallback instead.
    #[test]
    fn approval_titles_say_what_is_asked_and_fit_the_tool() {
        use aui_protocol::ApprovalBodyKind as K;
        assert_eq!(approval_title(K::Command, "Bash"), "Run this command?");
        assert_eq!(approval_title(K::Command, "bash"), "Run this command?", "Muse's tool names ask the same");
        assert_eq!(approval_title(K::FileWrite, "Write"), "Write this file?");
        assert_eq!(approval_title(K::FileWrite, "write_file"), "Write this file?");
        assert_eq!(approval_title(K::FileWrite, "Edit"), "Edit this file?");
        assert_eq!(approval_title(K::FileWrite, "MultiEdit"), "Edit this file?");
        assert_eq!(approval_title(K::Other, "WebFetch"), "Fetch this URL?");
        assert_eq!(approval_title(K::Other, "WebSearch"), "Search the web?");
        assert_eq!(approval_title(K::Other, "Permissions"), "Change permissions?");
        assert_eq!(approval_title(K::Other, "mcp__docs__find_page"), "Use find page from docs?");
        assert_eq!(approval_title(K::Other, "baaz/browser_act"), "Click or type on a web page?");
        assert_eq!(approval_subtitle(K::Other, "mcp__baaz__task_land", "/ws/acme"), "The agent wants to bring in an agent's work in acme");
        assert_eq!(approval_title(K::Command, "mcp__baaz__terminal_run"), "Run this command in the terminal?");
        assert_eq!(approval_title(K::Command, "terminal_run"), "Run this command in the terminal?");
        assert_eq!(approval_title(K::Command, "baaz__terminal_run"), "Run this command?");
        assert_eq!(approval_title(K::Command, "mcp__other__terminal_run"), "Run this command?");
        assert_eq!(approval_title(K::Other, "session_send"), "Message another session?");
        let titles = HashMap::from([("s-2".to_owned(), "Tide times".to_owned())]);
        let shown = |tool: &str, command: &str, state: aui_protocol::ApprovalState| approval_shown(tool, command, &state, &titles);
        let send = "baaz \u{b7} session_send\nsession: s-2\ntext: hello";
        assert_eq!(shown("baaz/session_send", send, aui_protocol::ApprovalState::Pending), "session: Tide times\ntext: hello");
        assert_eq!(shown("baaz/session_send", send, aui_protocol::ApprovalState::Denied), "message another session \u{b7} Tide times");
        let watch = "baaz \u{b7} session_watch\nsessions: [\"s-2\",\"s-9\"]\nnotify: true";
        assert_eq!(shown("baaz/session_watch", watch, aui_protocol::ApprovalState::Pending), "sessions: Tide times, s-9\nnotify: true");
        assert_eq!(shown("Bash", "ls -l", aui_protocol::ApprovalState::Denied), "ls -l");
        assert_eq!(shown("mcp__docs__find", "docs \u{b7} find\nq: x", aui_protocol::ApprovalState::Pending), "docs \u{b7} find\nq: x");
        assert_eq!(approval_subtitle(K::Other, "session_send", "/ws/acme"), "The agent wants to message another session");
        for id in crate::providers::ProviderId::all() {
            assert!(!approval_title(K::Command, "Bash").contains(id.label()), "no provider asks by name");
            assert!(!approval_subtitle(K::Command, "Bash", "/ws/acme").contains(id.label()));
        }
        assert_eq!(approval_subtitle(K::Command, "Bash", "/ws/acme"), "The agent wants to run a shell command in acme");
        assert_eq!(approval_subtitle(K::Other, "mcp__baaz__tool_search", "/ws/acme"), "The agent wants to use one of Baaz's tools in acme");
    }

    /// D51: a terminal card is a shell card with the terminal verb — only
    /// it gets "Open terminal" and the mirror. Its tab parses off the
    /// target's strict `· t<digits>` suffix; anything else is no tab
    /// rather than a wrong one.
    #[test]
    fn terminal_cards_are_detected_and_their_tabs_parsed() {
        use aui_protocol::{ToolBody, ToolStatus};
        let shell = |verb: &str, target: &str| ToolCall {
            id: "i-1".into(),
            kind: ToolKind::Shell,
            verb: verb.into(),
            target: target.into(),
            status: ToolStatus::Success,
            duration_ms: None,
            body: ToolBody::Shell { output_lines: Vec::new(), exit_code: Some(0), live: false },
            diff_stat: None,
        };
        let ran = shell(TERMINAL_RAN_VERB, "echo hi · t1");
        assert!(is_terminal_card(&ran));
        assert_eq!(terminal_tab_id(&ran.target), Some("t1".to_owned()));
        assert_eq!(terminal_command(&ran.target), "echo hi");
        let running = shell(TERMINAL_RUNNING_VERB, "sleep 30");
        assert!(is_terminal_card(&running));
        assert_eq!(terminal_tab_id(&running.target), None, "no tab yet");
        assert_eq!(terminal_command(&running.target), "sleep 30");
        // A command that merely ends in something tab-like is not a tab:
        // the suffix must be exactly `· t<digits>`.
        let tricky = shell(TERMINAL_RAN_VERB, "echo · t1x");
        assert_eq!(terminal_tab_id(&tricky.target), None);
        assert_eq!(terminal_command(&tricky.target), "echo · t1x");
        let plain = shell("Ran", "echo hi · t1");
        assert!(!is_terminal_card(&plain), "an ordinary shell card is not a terminal card");
        let read = ToolCall { kind: ToolKind::Read, ..shell(TERMINAL_RAN_VERB, "x") };
        assert!(!is_terminal_card(&read), "the verb alone never marks the card");
    }

    fn quiet_folds() -> Folds {
        Folds {
            branchable: false,
            branches: Rc::new(HashMap::new()),
            branches_share_folder: false,
            toggled: Rc::new(HashSet::new()),
            toggle: Rc::new(|_: String, _: &mut Window, _: &mut App| {}),
            plan: None,
            cards: None,
            titles: Rc::new(HashMap::new()),
            full_output: Rc::new(HashMap::new()),
            show_full_output: None,
            open_output: None,
            at_rest: true,
            now_ms: 0,
            copied: Rc::new(HashSet::new()),
            link: None,
            assistant_action: None,
            user_action: None,
            span_held: Rc::new(HashMap::new()),
            span_event: None,
            tool_group: None,
            terminal_mirror: Rc::new(HashMap::new()),
            terminal_live: false,
            skill_scopes: Rc::new(HashMap::new()),
            open_skill: None,
            handoff: None,
            handoff_back: None,
            open_source: None,
            workspace_root: "/ws".to_owned(),
            fold_finished_turns: true,
            open_turn_diff: None,
            sent: Rc::new(HashMap::new()),
            open_attachment: None,
            scroll_to_turn: None,
            span_flash: None,
            tool_starts: Rc::new(HashMap::new()),
            undo_turn: None,
            undone: Rc::new(HashMap::new()),
            find_marks: Rc::new(HashMap::new()),
        }
    }

    /// docs/90 5.4 (rule 35): a message the person did not write draws as
    /// one row naming its sender — its first line, a link to the sending
    /// session once opened — with no Edit and no Branch; the person's own
    /// words keep their bubble and its actions.
    #[gpui::test]
    fn a_message_the_person_did_not_write_draws_as_one_row_without_edit_or_branch(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let folds = |open: Option<&str>| {
            let mut folds = quiet_folds();
            folds.branchable = true;
            folds.user_action = Some(Rc::new(|_: String, _: String, _: UserTurnAction, _: &mut Window, _: &mut App| {}));
            folds.handoff = Some(HandoffCards { open: Rc::new(|_: String, _: &mut Window, _: &mut App| {}), cancel: Rc::new(|_: String, _: &mut Window, _: &mut App| {}) });
            folds.toggled = Rc::new(open.map(|key| HashSet::from([key.to_owned()])).unwrap_or_default());
            folds
        };
        let user = |id: &str, text: String| Turn::User { id: id.into(), text, attachments: Vec::new(), mentions: Vec::new(), timestamp: None };
        struct RowProbe {
            turn: Turn,
            folds: Folds,
        }
        impl gpui::Render for RowProbe {
            fn render(&mut self, window: &mut Window, cx: &mut gpui::Context<Self>) -> impl IntoElement {
                v_flex().w(px(720.)).child(turn_row(&self.turn, 0, true, &self.folds, window, cx))
            }
        }
        let mut draw = |turn: Turn, open: Option<&'static str>| -> Vec<String> {
            aui::data::arm_ax_probe(true);
            let probe = RowProbe { turn, folds: folds(open) };
            vc.draw(gpui::point(px(0.), px(0.)), gpui::size(px(720.), px(400.)), move |_, cx| cx.new(|_| probe).into_any_element());
            vc.run_until_parked();
            let labels = aui::data::take_ax_labels();
            aui::data::arm_ax_probe(false);
            labels
        };
        let mine = |labels: &[String]| labels.iter().any(|l| l == "Edit message") && labels.iter().any(|l| l == "Branch from here");
        let person = draw(user("u-0", "Build habit packs".into()), None);
        assert!(mine(&person), "the person's bubble keeps Edit and Branch: {person:?}");
        for (text, who) in [
            (baaz_core::origin::from_lead("s-lead", "Also make sure packs import from a URL.\nKeep JSON."), "From your lead"),
            (baaz_core::origin::from_baaz("Baaz checked your work and it is not done yet"), "From Baaz"),
            (baaz_core::origin::from_session("Deploy", "s-deploy", "The go-ahead arrived."), "Message from Deploy"),
        ] {
            let labels = draw(user("u-1", text.clone()), None);
            assert!(!labels.iter().any(|l| l == "Edit message" || l == "Branch from here" || l == "Copy message"), "{who}: no bubble actions: {labels:?}");
            let first = baaz_core::origin::first_line(baaz_core::origin::words(&text)).to_owned();
            assert!(labels.contains(&format!("{who}: {first}. Show the whole message.")), "{who}: one row naming its sender: {labels:?}");
        }
        // Opened, the row links to the session that sent it.
        let opened = draw(user("u-1", baaz_core::origin::from_lead("s-lead", "Also URLs.")), Some("u-1:origin"));
        assert!(opened.iter().any(|l| l == "Open your lead"), "{opened:?}");
        let baaz = draw(user("u-1", baaz_core::origin::from_baaz("You have been quiet.")), Some("u-1:origin"));
        assert!(!baaz.iter().any(|l| l.starts_with("Open ")), "Baaz is no session to open: {baaz:?}");
    }

    /// docs/90 10.2 (F-049): a Page note sent with words typed in the
    /// composer draws both on its card — the batch, then the words; a batch
    /// sent alone draws no words row.
    #[gpui::test]
    fn a_pinned_note_sent_with_composer_text_shows_both_on_its_card(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let batch = crate::sent::SentAnnotations {
            screenshot: None,
            size: (800.0, 600.0),
            address: "localhost/index.html".into(),
            notes: vec![crate::sent::SentNote { index: 1, at: (10.0, 10.0), selector: "svg".into(), note: "wider".into() }],
        };
        let block = "Browser annotations — file:///tmp/index.html\n1. svg — wider";
        struct RowProbe {
            turn: Turn,
            folds: Folds,
        }
        impl gpui::Render for RowProbe {
            fn render(&mut self, window: &mut Window, cx: &mut gpui::Context<Self>) -> impl IntoElement {
                v_flex().w(px(720.)).child(turn_row(&self.turn, 0, true, &self.folds, window, cx))
            }
        }
        let mut draw = |text: String| -> (bool, bool) {
            let mut folds = quiet_folds();
            let item = crate::sent::SentItem { text: text.clone(), annotations: Some(batch.clone()), turn_id: "u-0".into(), ..Default::default() };
            folds.sent = Rc::new(HashMap::from([("u-0".to_owned(), item)]));
            let turn = Turn::User { id: "u-0".into(), text, attachments: Vec::new(), mentions: Vec::new(), timestamp: None };
            let probe = RowProbe { turn, folds };
            vc.draw(gpui::point(px(0.), px(0.)), gpui::size(px(720.), px(600.)), move |_, cx| cx.new(|_| probe).into_any_element());
            vc.run_until_parked();
            (vc.debug_bounds("user-annotation-batch").is_some(), vc.debug_bounds("user-annotation-words").is_some())
        };
        assert_eq!(draw(format!("{block}\n\nAlso raise the footer's contrast.")), (true, true), "the batch and the person's words");
        assert_eq!(draw(format!("{block} And the footer.")), (true, true), "words typed at the note's end (F-228)");
        assert_eq!(draw(block.to_owned()), (true, false), "a batch alone draws no words row");
    }

    fn thinking_id() -> ElementId {
        ElementId::from(SharedString::from("thought"))
    }

    #[test]
    fn skill_loads_are_named_but_other_reads_are_not() {
        use aui_protocol::{ToolBody, ToolStatus};
        let load = ToolCall {
            id: "i-1".into(),
            kind: ToolKind::Read,
            verb: "Loaded skill".into(),
            target: "bundled:plan".into(),
            status: ToolStatus::Success,
            duration_ms: None,
            body: ToolBody::None,
            diff_stat: None,
        };
        assert_eq!(skill_load_name(&load), Some("bundled:plan"));
        let read = ToolCall { verb: "Read".into(), target: "notes.md".into(), ..load.clone() };
        assert_eq!(skill_load_name(&read), None);
        let blank = ToolCall { target: "  ".into(), ..load.clone() };
        assert_eq!(skill_load_name(&blank), None);
    }

    /// W7b: a trace with no text earns no card — redacted (signature-only)
    /// thinking must never become an empty "Thought for 0.0 s" shell. A
    /// real trace still cards. Unwire the guard and the empty lines card.
    #[test]
    fn empty_thinking_earns_no_card() {
        let folds = quiet_folds();
        assert!(
            thinking_card(thinking_id(), "t:0", "", 0, None, ThinkingState::Done, &folds).is_none(),
            "empty text cards nothing"
        );
        assert!(
            thinking_card(thinking_id(), "t:0", "   \n  ", 0, None, ThinkingState::Done, &folds)
                .is_none(),
            "whitespace-only text cards nothing"
        );
        assert!(
            thinking_card(thinking_id(), "t:0", "hmm", 0, None, ThinkingState::Done, &folds).is_some(),
            "a real trace still cards"
        );
    }

    /// B12: a read call, a search call, a shell call and a write, shaped
    /// like the three lanes' folds mint them.
    fn read_call(target: &str) -> Block {
        Block::ToolCall {
            id: format!("read:{target}"),
            kind: ToolKind::Read,
            verb: "Read".to_owned(),
            target: target.to_owned(),
            status: aui_protocol::ToolStatus::Success,
            duration_ms: Some(120),
            body: ToolBody::Read { lines: 42, output_lines: Vec::new() },
            diff_stat: None,
        }
    }

    /// docs/90 6.8: the tool-start map is shared with each frame's `Folds`,
    /// so a refresh that finds no new or gone call must not write it (a
    /// write copies the whole map while a frame holds it — the per-frame
    /// copy that grew with the session). A new call is stamped once; a
    /// call that left the transcript is dropped by the full refresh.
    #[test]
    fn tool_starts_are_written_only_when_a_call_is_new_or_gone() {
        let turn = |calls: &[&str]| {
            Rc::new(Turn::Assistant {
                id: "turn-starts".to_owned(),
                blocks: calls.iter().map(|target| read_call(target)).collect(),
                meta: TurnMeta::default(),
                timestamp: None,
            })
        };
        let mut starts = Rc::new(HashMap::new());
        note_tool_starts(&[turn(&["a.rs"])], &mut starts, 10);
        assert_eq!(starts.get("read:a.rs"), Some(&10));
        let frame = Rc::clone(&starts);
        note_tool_starts(&[turn(&["a.rs"])], &mut starts, 20);
        refresh_tool_starts(&[turn(&["a.rs"])], &mut starts, 20);
        assert!(Rc::ptr_eq(&frame, &starts), "nothing new or gone: the frame's map is not copied");
        note_tool_starts(&[turn(&["a.rs", "b.rs"])], &mut starts, 30);
        assert!(!Rc::ptr_eq(&frame, &starts), "a new call is written");
        assert_eq!((starts.get("read:a.rs"), starts.get("read:b.rs")), (Some(&10), Some(&30)), "first seen, kept");
        assert_eq!(frame.len(), 1, "the frame's snapshot is untouched");
        refresh_tool_starts(&[turn(&["b.rs"])], &mut starts, 40);
        assert_eq!(starts.keys().collect::<Vec<_>>(), vec!["read:b.rs"], "a gone call is dropped");
    }

    fn search_call(target: &str) -> Block {
        Block::ToolCall {
            id: format!("search:{target}"),
            kind: ToolKind::Search,
            verb: "Searched".to_owned(),
            target: target.to_owned(),
            status: aui_protocol::ToolStatus::Success,
            duration_ms: Some(80),
            body: ToolBody::Search { hits: Vec::new() },
            diff_stat: None,
        }
    }

    fn failed_call() -> Block {
        let mut call = shell_call("Ran", "exit 1");
        call.status = aui_protocol::ToolStatus::Error;
        Block::tool_call(call)
    }

    /// F-389: a failure closes when the agent goes on in words, and a call
    /// after those words does not open it again.
    #[test]
    fn a_failed_card_closes_once() {
        let words = || Block::Text { text: "Trying the other way.".to_owned(), streaming: false };
        let blank = Block::Text { text: " ".to_owned(), streaming: true };
        assert!(!words_follow(&[words(), failed_call()], 1));
        assert!(!words_follow(&[failed_call(), failed_call(), blank], 0));
        assert!(words_follow(&[failed_call(), words()], 0));
        assert!(words_follow(&[failed_call(), words(), read_call("a.rs")], 0));
    }

    fn mixed_turn() -> Turn {
        Turn::Assistant {
            id: "turn-fold".to_owned(),
            blocks: vec![
                Block::Text { text: "Let me check the layout.".to_owned(), streaming: false },
                read_call("crates/baaz/src/app.rs"),
                search_call("fold_finished_turns"),
                Block::tool_call(shell_call("Ran", "cargo test")),
                Block::ToolCall {
                    id: "call-write".to_owned(),
                    kind: ToolKind::Write,
                    verb: "Wrote".to_owned(),
                    target: "index.html".to_owned(),
                    status: aui_protocol::ToolStatus::Success,
                    duration_ms: Some(40),
                    body: ToolBody::Edit { diff: edit_diff(&write_call(5)) },
                    diff_stat: Some(aui_protocol::DiffStat { added: 5, removed: 0, files: 1 }),
                },
                thinking_block(),
                Block::Text { text: "Done — folded rows are quiet.".to_owned(), streaming: false },
            ],
            meta: TurnMeta {
                model: "m".to_owned(),
                duration_ms: 134_000,
                tokens_in: 0,
                tokens_out: 0,
                reasoning_tokens: 0,
                cost_usd: 0.0,
                ..TurnMeta::default()
            },
            timestamp: None,
        }
    }

    fn empty_toggled() -> HashSet<String> {
        HashSet::new()
    }

    /// B12: a mixed turn folds to one header row plus the final answer:
    /// tool cards, thinking and interim prose hide; the summary counts
    /// the work and the chip carries the diff.
    #[test]
    fn fold_row_counts_and_summary_for_a_mixed_turn() {
        let turn = mixed_turn();
        let plan = fold_plan(&turn).expect("a turn with tool activity folds");
        assert_eq!((plan.reads, plan.edits, plan.commands), (1, 1, 1));
        assert_eq!(plan.elapsed_ms, 134_000);
        assert_eq!((plan.diff_added, plan.diff_removed), (5, 0));
        // Interim prose (0), four tool cards (1-4), thinking (5) fold;
        // the final answer (6) stays out.
        assert_eq!(plan.folded, vec![0, 1, 2, 3, 4, 5]);
        assert!(plan.visible.is_empty());
        assert_eq!(plan.answer, Some(6));
        // Closed: header + answer. Open: header + all seven blocks.
        assert_eq!(turn_mapped_rows(&turn, true, &empty_toggled(), true), 2);
        let mut open = HashSet::new();
        open.insert(fold_key("turn-fold"));
        assert_eq!(turn_mapped_rows(&turn, true, &open, true), 8);
        // Off: every block keeps its row.
        assert_eq!(turn_mapped_rows(&turn, true, &empty_toggled(), false), 7);
    }

    /// docs/90 F-259: the person's own `!` line shows what it printed, alone
    /// or beside the agent's work, and is not counted as the agent's.
    #[test]
    fn a_persons_shell_line_never_folds() {
        let line = || Block::ToolCall {
            id: "baaz-shell-1".to_owned(),
            kind: ToolKind::Shell,
            verb: "$".to_owned(),
            target: "ls".to_owned(),
            status: ToolStatus::Success,
            duration_ms: Some(8),
            body: ToolBody::Shell { output_lines: vec!["brief.md".into()], exit_code: Some(0), live: false },
            diff_stat: None,
        };
        let turn = |blocks| Turn::Assistant { id: "turn-line".to_owned(), blocks, meta: TurnMeta::default(), timestamp: None };
        assert!(fold_plan(&turn(vec![line()])).is_none(), "no fold row over the person's own line");
        let plan = fold_plan(&turn(vec![read_call("a.rs"), line()])).expect("the agent's read folds");
        assert_eq!((plan.folded, plan.visible, plan.commands), (vec![0], vec![1], 0));
    }

    /// B12: the final answer is outside the fold: the closed mapping
    /// addresses the header then the answer block, in that order.
    #[test]
    fn final_answer_stays_outside_the_fold() {
        let turn = mixed_turn();
        let toggled = empty_toggled();
        assert!(matches!(turn_slot_at(&turn, true, &toggled, true, 0), Some(TurnSlot::FoldHeader)));
        assert!(matches!(
            turn_slot_at(&turn, true, &toggled, true, 1),
            Some(TurnSlot::Block(6))
        ));
    }

    /// B12: kept-visible kinds stay out of the fold: a failed call, a
    /// denied approval, an answered question, a todo list and a marker.
    #[test]
    fn kept_visible_kinds_stay_visible() {
        assert!(!approval_folds(&ApprovalState::Denied));
        assert!(!approval_folds(&ApprovalState::Pending));
        assert!(approval_folds(&ApprovalState::AllowedOnce { exit_code: 0, duration_ms: 9 }));
        let turn = Turn::Assistant {
            id: "turn-kept".to_owned(),
            blocks: vec![
                read_call("a.rs"),
                failed_call(),
                Block::Question {
                    id: "q".to_owned(),
                    header: String::new(),
                    prompt: "Which?".to_owned(),
                    subtitle: String::new(),
                    options: Vec::new(),
                    multi: false,
                    allow_other: false,
                    answer: Some(Answer { selected: vec![], other: None }),
                    timeout_ms: None,
                },
                Block::Todo {
                    items: vec![aui_protocol::TodoItem {
                        label: "x".to_owned(),
                        state: aui_protocol::TodoState::Done,
                        elapsed_ms: None,
                    }],
                },
                Block::Marker { kind: MarkerKind::ContextCompacted, text: "compacted".to_owned() },
                Block::Text { text: "answer".to_owned(), streaming: false },
            ],
            meta: TurnMeta::default(),
            timestamp: None,
        };
        let plan = fold_plan(&turn).expect("tool activity folds");
        assert_eq!(plan.folded, vec![0]);
        assert_eq!(plan.visible, vec![1, 2, 3, 4]);
        assert_eq!(plan.answer, Some(5));
        assert_eq!(turn_mapped_rows(&turn, true, &empty_toggled(), true), 6);
    }

    /// docs/90 6.5 (F-075): Claude's own Write of a note in the project's
    /// shared memory folder is a memory outcome, kept out of the fold like
    /// memory_save's row; a Write anywhere else folds.
    #[test]
    fn a_native_memory_write_stays_out_of_the_fold() {
        let write = |target: &str| Block::ToolCall {
            id: format!("write:{target}"),
            kind: ToolKind::Write,
            verb: "Write".to_owned(),
            target: target.to_owned(),
            status: aui_protocol::ToolStatus::Success,
            duration_ms: Some(12),
            body: ToolBody::None,
            diff_stat: None,
        };
        let turn = Turn::Assistant {
            id: "turn-memory".to_owned(),
            blocks: vec![
                read_call("a.rs"),
                write("/Users/x/.claude/projects/-Users-x-notes/memory/writing-conventions.md"),
                write("/Users/x/notes/docs/writing-conventions.md"),
                write("/Users/x/.claude/projects/-Users-x-notes/memory/MEMORY.md"),
                Block::Text { text: "Saved.".to_owned(), streaming: false },
            ],
            meta: TurnMeta::default(),
            timestamp: None,
        };
        let plan = fold_plan(&turn).expect("tool activity folds");
        assert_eq!(plan.visible, vec![1], "the note write is the outcome");
        assert_eq!(plan.folded, vec![0, 2, 3], "the index and other files fold");
    }

    /// docs/90 F-356: a subagent that outlives its turn stays in view while
    /// it works, and folds away when it is done.
    #[test]
    fn a_subagent_at_work_stays_out_of_the_fold() {
        let agent = |status| Block::ToolCall {
            id: "agent".to_owned(),
            kind: ToolKind::SubAgent,
            verb: "Delegating".to_owned(),
            target: "Review src".to_owned(),
            status,
            duration_ms: None,
            body: ToolBody::SubAgent { turns: Vec::new() },
            diff_stat: None,
        };
        let turn = |status| assistant(vec![agent(status), Block::Text { text: "Three agents run.".to_owned(), streaming: false }], 0);
        let none = HashSet::new();
        let plan = |status| fold_plan_cached(&turn(status), true, &none).expect("folds");
        assert_eq!(plan(aui_protocol::ToolStatus::Running).visible, vec![0]);
        assert_eq!(plan(aui_protocol::ToolStatus::Success).folded, vec![0]);
    }

    /// docs/90 F-354: a worker's reported answer is read in its chat; one it
    /// also wrote out as its message folds with the work.
    #[test]
    fn a_workers_report_stands_as_its_words() {
        let report = |tool: &str, params: Vec<(String, String)>, status| Block::ToolCall {
            id: "report".to_owned(),
            kind: ToolKind::Mcp { server: "baaz".to_owned(), tool: tool.to_owned() },
            verb: "baaz".to_owned(),
            target: String::new(),
            status,
            duration_ms: None,
            body: ToolBody::Mcp { params, result_json: "{}".to_owned() },
            diff_stat: None,
        };
        let answer = "Start at $99 a month for five seats, then ask ten agencies what they would pay.";
        let direct = || vec![("result".to_owned(), answer.to_owned())];
        let by_name = vec![("call".to_owned(), "report".to_owned()), ("arguments".to_owned(), serde_json::json!({"result": answer}).to_string())];
        let words = |text: &str| Block::Text { text: text.to_owned(), streaming: false };
        let ok = aui_protocol::ToolStatus::Success;
        for call in [report("report", direct(), ok), report("tool_run", by_name, ok)] {
            let blocks = vec![read_call("a.rs"), call, words("Reported.")];
            assert_eq!(shown_report(&blocks, 1).as_deref(), Some(answer));
            let plan = fold_plan(&assistant(blocks, 0)).expect("tool activity folds");
            assert_eq!((plan.visible, plan.folded, plan.answer), (vec![1], vec![0], Some(2)));
        }
        let wrote_it = vec![read_call("a.rs"), report("report", direct(), ok), words(answer)];
        assert_eq!(fold_plan(&assistant(wrote_it, 0)).expect("folds").folded, vec![0, 1]);
        assert_eq!(shown_report(&[report("report", direct(), aui_protocol::ToolStatus::Running)], 0), None, "not while it is sent");
    }

    /// B12: a turn with no tool activity gets no fold row — a fold must
    /// hide something.
    #[test]
    fn a_turn_with_no_tool_activity_gets_no_fold() {
        let turn = assistant(vec![text_block(), thinking_block()], 0);
        assert!(fold_plan(&turn).is_none());
        let user = Turn::User {
            id: "u".to_owned(),
            text: "hi".to_owned(),
            attachments: vec![],
            mentions: vec![],
            timestamp: None,
        };
        assert!(fold_plan(&user).is_none());
    }

    /// B12: a live run of quiet calls collapses to one row naming the
    /// current call with "+N earlier"; an edit breaks the run. B12fix: a
    /// lone quiet call earns the live row too, and the elapsed shown is
    /// the run's own measured time.
    #[test]
    fn live_run_collapses_to_one_row_with_the_right_verb_target() {
        let turn = Turn::Assistant {
            id: "turn-live".to_owned(),
            blocks: vec![
                read_call("a.rs"),
                read_call("b.rs"),
                search_call("fold"),
                Block::Text { text: "Meanwhile…".to_owned(), streaming: false },
                read_call("c.rs"),
            ],
            meta: TurnMeta::default(),
            timestamp: None,
        };
        let runs = live_runs(&turn, 0, &HashMap::new());
        assert_eq!(runs.len(), 2);
        assert_eq!(runs[0].blocks, vec![0, 1, 2]);
        // Q1: every member finished, so the row reads past tense —
        // never a "Searching" spinner for settled work.
        assert_eq!(runs[0].verb, "Searched");
        assert!(!runs[0].running);
        assert_eq!(runs[0].target, "fold");
        assert_eq!(runs[0].earlier, 2);
        // The elapsed is the run's own measured time (120 + 120 + 80),
        // not the turn's age.
        assert_eq!(runs[0].elapsed_ms, 320);
        // The lone trailing read earns its own live row.
        assert_eq!(runs[1].blocks, vec![4]);
        assert_eq!(runs[1].earlier, 0);
        assert_eq!(runs[1].elapsed_ms, 120);
        // Five blocks collapse to run + prose + run: 3 rows.
        assert_eq!(turn_mapped_rows(&turn, false, &empty_toggled(), true), 3);
        assert!(matches!(
            turn_slot_at(&turn, false, &empty_toggled(), true, 0),
            Some(TurnSlot::LiveRun(_))
        ));
        assert!(matches!(
            turn_slot_at(&turn, false, &empty_toggled(), true, 2),
            Some(TurnSlot::LiveRun(_))
        ));
        // An edit keeps its own card and never joins a run.
        let mut edit = write_call(3);
        edit.kind = ToolKind::Edit;
        let turn = Turn::Assistant {
            id: "turn-live-edit".to_owned(),
            blocks: vec![read_call("a.rs"), read_call("b.rs"), Block::ToolCall {
                id: "e".to_owned(),
                kind: ToolKind::Edit,
                verb: "Edited".to_owned(),
                target: "a.rs".to_owned(),
                status: aui_protocol::ToolStatus::Success,
                duration_ms: None,
                body: ToolBody::Edit { diff: edit_diff(&edit) },
                diff_stat: None,
            }],
            meta: TurnMeta::default(),
            timestamp: None,
        };
        let runs = live_runs(&turn, 0, &HashMap::new());
        assert_eq!(runs.len(), 1);
        assert_eq!(turn_mapped_rows(&turn, false, &empty_toggled(), true), 2);
    }

    /// Stored and newly emitted child-loss cards share their preview and placement.
    #[test]
    fn a_dead_childs_card_reads_in_words_not_identifiers() {
        assert_eq!(
            generic_header("codex-child-exited", "error"),
            ("Codex stopped unexpectedly".into(), ""),
            "no codex-child-exited / error in the transcript"
        );
        assert_eq!(
            generic_header("claude-child-exited", "error"),
            ("Claude Code stopped unexpectedly".into(), "")
        );
        for (kind, provider) in STORED_CHILD_EXITS {
            let card = Block::Error { title: format!("{} stopped unexpectedly", provider.label()), detail: "fixture exit".into(), retryable: false };
            assert_eq!(compact_exit(&card), Some((generic_header(kind, "error").0.as_ref(), "fixture exit")));
            let turn = Turn::Assistant {
                id: "lost".into(), blocks: vec![read_call("log"), card], meta: TurnMeta::default(), timestamp: None,
            };
            let plan = fold_plan(&turn).expect("folded work");
            assert_eq!(plan.folded, vec![0, 1], "the child-loss preview stays with the work");
            assert!(plan.visible.is_empty());
        }
        assert_eq!(generic_header("webSearch", "completed"), ("webSearch".into(), "completed"), "other cards keep theirs");
    }

    #[test]
    fn generic_cards_start_collapsed_with_a_working_toggle() {
        let folds = quiet_folds();
        assert!(!folds.open("turn-1:9", false));
        let mut toggled = HashSet::new();
        toggled.insert("turn-1:9".to_owned());
        let folds = Folds { toggled: Rc::new(toggled), ..quiet_folds() };
        assert!(folds.open("turn-1:9", false));
    }

    /// B12: the fold carries the turn's real elapsed time, not a frozen
    /// zero — the header reads what the turn cost.
    #[test]
    fn thinking_and_fold_elapsed_are_real() {
        let turn = mixed_turn();
        let plan = fold_plan(&turn).expect("folds");
        assert_eq!(plan.elapsed_ms, 134_000);
        assert_eq!(aui::transcript::turn_fold_elapsed(134_000), "2m 14s");
    }

    /// B12fix: a turn ending on a tool has no separate answer — the last
    /// Text stays visible in its original position, before the ending
    /// failure, and the closed mapping keeps that order.
    #[test]
    fn no_answer_when_the_turn_ends_on_a_tool() {
        let turn = Turn::Assistant {
            id: "turn-tail-tool".to_owned(),
            blocks: vec![
                Block::Text { text: "Trying a build.".to_owned(), streaming: false },
                read_call("a.rs"),
                failed_call(),
            ],
            meta: TurnMeta::default(),
            timestamp: None,
        };
        let plan = fold_plan(&turn).expect("tool activity folds");
        assert_eq!(plan.answer, None);
        assert_eq!(plan.folded, vec![1]);
        assert_eq!(plan.visible, vec![0, 2]);
        // Header, then the prose where the turn put it, then the failure.
        assert_eq!(turn_mapped_rows(&turn, true, &empty_toggled(), true), 3);
        assert!(matches!(
            turn_slot_at(&turn, true, &empty_toggled(), true, 1),
            Some(TurnSlot::Block(0))
        ));
        assert!(matches!(
            turn_slot_at(&turn, true, &empty_toggled(), true, 2),
            Some(TurnSlot::Block(2))
        ));
    }

    /// B12fix: a recovered failure folds — the retry is the visible
    /// outcome — while an unrecovered one stays visible.
    #[test]
    fn recovered_failures_fold_while_unrecovered_stay() {
        let mut retry_failed = shell_call("Ran", "make");
        retry_failed.status = aui_protocol::ToolStatus::Error;
        let retry_ok = shell_call("Ran", "make");
        let mut other_failed = shell_call("Ran", "lint");
        other_failed.status = aui_protocol::ToolStatus::Error;
        let turn = Turn::Assistant {
            id: "turn-recovered".to_owned(),
            blocks: vec![
                Block::tool_call(retry_failed),
                Block::tool_call(retry_ok),
                Block::tool_call(other_failed),
                Block::Text { text: "Lint still red.".to_owned(), streaming: false },
            ],
            meta: TurnMeta::default(),
            timestamp: None,
        };
        let plan = fold_plan(&turn).expect("tool activity folds");
        assert_eq!(plan.folded, vec![0, 1]);
        assert_eq!(plan.visible, vec![2]);
        assert_eq!(plan.answer, Some(3));
    }

    /// docs/90 F-279: a fetch a site refused folds once the agent read
    /// another page; with nothing read after it, it stays.
    #[test]
    fn a_refused_fetch_folds_once_another_page_was_read() {
        let page = |tool: &str, target: &str, status: aui_protocol::ToolStatus| {
            let mut call = shell_call("Ran", target);
            call.kind = ToolKind::Mcp { server: "baaz".into(), tool: tool.into() };
            call.status = status;
            Block::tool_call(call)
        };
        let turn = |blocks: Vec<Block>| Turn::Assistant { id: "turn-fetch".to_owned(), blocks, meta: TurnMeta::default(), timestamp: None };
        let refused = || page("browser_fetch", "https://a.example", aui_protocol::ToolStatus::Error);
        let said = || Block::Text { text: "Done.".to_owned(), streaming: false };
        let plan = fold_plan(&turn(vec![refused(), page("browser_read", "https://b.example", aui_protocol::ToolStatus::Success), said()])).expect("folds");
        assert_eq!((plan.folded, plan.visible), (vec![0, 1], vec![]));
        let plan = fold_plan(&turn(vec![refused(), page("browser_click", "Next", aui_protocol::ToolStatus::Success), said()])).expect("folds");
        assert_eq!(plan.visible, vec![0]);
    }

    /// A turn that took twelve screenshots stood three screens of them above
    /// its answer: the last three stay out, the others fold.
    #[test]
    fn only_a_turns_last_screenshots_stay_out_of_its_fold() {
        let shot = |n: usize| {
            let mut call = shell_call("Took a screenshot", "");
            call.body = ToolBody::Browser { action: "Took a screenshot".into(), screenshot: Some(format!("/tmp/{n}.png")), caption: None };
            Block::tool_call(call)
        };
        let turn = |shots: usize| {
            let mut blocks: Vec<Block> = (0..shots).map(shot).collect();
            blocks.push(Block::Text { text: "Done.".to_owned(), streaming: false });
            Turn::Assistant { id: "turn-shots".to_owned(), blocks, meta: TurnMeta::default(), timestamp: None }
        };
        let plan = fold_plan(&turn(5)).expect("folds");
        assert_eq!((plan.folded, plan.visible), (vec![0, 1], vec![2, 3, 4]));
        assert_eq!(fold_plan(&turn(3)).expect("folds").visible, vec![0, 1, 2]);
    }

    /// docs/90 F-279: a look that found nothing folds once the agent went on;
    /// a command that does more, or cannot be read through, does not.
    #[test]
    fn a_look_that_found_nothing_folds_once_the_agent_went_on() {
        for command in ["cat brief.md; ls research; ls AGENTS.md ../AGENTS.md", "rg -n 'a|b > c' src | head -20", "cat x 2>/dev/null && git status --short", "sed -n 1,40p a.rs"] {
            assert!(looks_around(&shell_call("Ran", command)), "{command}");
        }
        for command in ["cat a > b", "ls; rm -rf x", "cargo test | tail", "git push", "sed -i s/a/b/ x", "echo $(rm x)", "ls \"$(rm x)\"", "cat 'open", ""] {
            assert!(!looks_around(&shell_call("Ran", command)), "{command}");
        }
        let mut missed = shell_call("Ran", "ls AGENTS.md");
        missed.status = aui_protocol::ToolStatus::Error;
        let turn = |blocks| Turn::Assistant { id: "turn-look".to_owned(), blocks, meta: TurnMeta::default(), timestamp: None };
        let went_on = fold_plan(&turn(vec![Block::tool_call(missed.clone()), Block::tool_call(shell_call("Ran", "make"))])).expect("folds");
        assert!(went_on.visible.is_empty(), "{:?}", went_on.visible);
        assert_eq!(fold_plan(&turn(vec![Block::tool_call(missed)])).expect("folds").visible, vec![0], "the last thing it did");
    }

    /// B12fix: a ToolGroup with one failure folds behind its header —
    /// keeping it out would show every successful call beside the one
    /// that failed.
    #[test]
    fn a_tool_group_with_an_unrecovered_failure_stays_visible() {
        let mut failed = shell_call("Ran", "make");
        failed.status = aui_protocol::ToolStatus::Error;
        let turn = Turn::Assistant {
            id: "turn-group-fail".to_owned(),
            blocks: vec![
                Block::ToolGroup {
                    calls: vec![shell_call("Ran", "setup"), failed, shell_call("Ran", "teardown")],
                    summary: "Ran 3 commands".into(),
                    state: aui_protocol::ActivityState::Failed,
                },
                Block::Text { text: "The middle step failed.".to_owned(), streaming: false },
            ],
            meta: TurnMeta::default(),
            timestamp: None,
        };
        let plan = fold_plan(&turn).expect("tool activity folds");
        assert!(plan.folded.is_empty(), "the failed group is not hidden in the fold");
        assert_eq!(plan.visible, vec![0]);
        assert_eq!(plan.answer, Some(1));
    }

    /// B12fix: an empty Thinking block takes no row — closed, open, live
    /// or settled.
    #[test]
    fn an_empty_thinking_block_takes_no_row() {
        let empty = Block::Thinking {
            text: "  ".to_owned(),
            elapsed_ms: 0,
            summary: None,
            state: ThinkingState::Done,
        };
        let turn = Turn::Assistant {
            id: "turn-empty-think".to_owned(),
            blocks: vec![
                read_call("a.rs"),
                empty,
                Block::Text { text: "Done.".to_owned(), streaming: false },
            ],
            meta: TurnMeta::default(),
            timestamp: None,
        };
        let plan = fold_plan(&turn).expect("tool activity folds");
        assert_eq!(plan.folded, vec![0]);
        assert!(plan.visible.is_empty());
        assert_eq!(plan.answer, Some(2));
        // Closed: header + answer. Open: header + read + answer — the
        // empty trace is addressed nowhere.
        assert_eq!(turn_mapped_rows(&turn, true, &empty_toggled(), true), 2);
        let mut open = HashSet::new();
        open.insert(fold_key("turn-empty-think"));
        assert_eq!(turn_mapped_rows(&turn, true, &open, true), 3);
        assert!(matches!(
            turn_slot_at(&turn, true, &open, true, 1),
            Some(TurnSlot::Block(0))
        ));
        assert!(matches!(
            turn_slot_at(&turn, true, &open, true, 2),
            Some(TurnSlot::Block(2))
        ));
        // Live: the empty trace breaks no run and takes no row.
        assert_eq!(turn_mapped_rows(&turn, false, &empty_toggled(), true), 2);
    }

    /// B12fix: finished fast commands join the live run; only a command
    /// still RUNNING past 2 s keeps its own card.
    #[test]
    fn finished_fast_commands_join_the_run() {
        let mut fast = shell_call("Ran", "make");
        fast.duration_ms = Some(900);
        let mut slow_running = shell_call("Run", "sleep 30");
        slow_running.status = aui_protocol::ToolStatus::Running;
        slow_running.duration_ms = Some(5_000);
        let turn = Turn::Assistant {
            id: "turn-shell-join".to_owned(),
            blocks: vec![read_call("a.rs"), Block::tool_call(fast), Block::tool_call(slow_running)],
            meta: TurnMeta::default(),
            timestamp: None,
        };
        let runs = live_runs(&turn, 0, &HashMap::new());
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].blocks, vec![0, 1]);
        // Q1: the finished members read past tense with their measured
        // total (120 + 900) — a finished shell never reads "Running".
        assert_eq!(runs[0].verb, "Ran");
        assert!(!runs[0].running);
        assert_eq!(runs[0].elapsed_ms, 1020);
        assert_eq!(turn_mapped_rows(&turn, false, &empty_toggled(), true), 2);
    }

    /// Q1: a finished shell call never produces a "Running" verb or a
    /// live (spinning) row: it reads past tense with its measured total.
    #[test]
    fn a_finished_shell_call_never_reads_running() {
        let mut done = shell_call("Ran", "cargo test");
        done.duration_ms = Some(7_000);
        let turn = Turn::Assistant {
            id: "turn-shell-done".to_owned(),
            blocks: vec![Block::tool_call(done)],
            meta: TurnMeta::default(),
            timestamp: None,
        };
        let runs = live_runs(&turn, 5_000, &HashMap::new());
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].verb, "Ran");
        assert_eq!(runs[0].target, "cargo test");
        assert!(!runs[0].running, "nothing in flight: no spinner, no tick");
        assert_eq!(runs[0].elapsed_ms, 7_000);
    }

    /// Q1b: a run with anything still in flight ticks from the run's
    /// FIRST member start — never measured durations plus the turn age
    /// (a 60 s-old turn with a finished 10 s read and a running grep
    /// read 70 s before this fix), and never more than the turn's age.
    #[test]
    fn a_live_run_ticks_from_its_first_member_start() {
        let mut read = read_call("a.rs");
        if let Block::ToolCall { id, duration_ms, .. } = &mut read {
            *id = "read-1".to_owned();
            *duration_ms = Some(10_000);
        } else {
            panic!("a read card");
        }
        let mut flying = search_call("pattern");
        if let Block::ToolCall { id, status, duration_ms, .. } = &mut flying {
            *id = "grep-1".to_owned();
            *status = aui_protocol::ToolStatus::Running;
            *duration_ms = None;
        } else {
            panic!("a search card");
        }
        let turn = Turn::Assistant {
            id: "turn-run-start".to_owned(),
            blocks: vec![read, flying],
            meta: TurnMeta::default(),
            timestamp: Some(1_000),
        };
        // The turn is 60 s old; the run's first member started at 2 s.
        let mut starts = HashMap::new();
        starts.insert("read-1".to_owned(), 2_000);
        let runs = live_runs(&turn, 61_000, &starts);
        assert_eq!(runs.len(), 1);
        assert!(runs[0].running, "in flight: the row spins and ticks");
        assert_eq!(runs[0].elapsed_ms, 59_000, "now minus the first member start");
        assert!(runs[0].elapsed_ms <= 60_000, "never more than the turn's age");
        // No start known: the turn timestamp is the fallback — the turn's
        // age, still never the measured total on top of it.
        let runs = live_runs(&turn, 61_000, &HashMap::new());
        assert_eq!(runs[0].elapsed_ms, 60_000);
    }

    /// docs/90 F-355: two calls that ran side by side took the time they
    /// took together, not the sum; the gap before a later one is not counted.
    #[test]
    fn a_finished_run_counts_calls_side_by_side_once() {
        let call = |name: &str, took: u64| {
            let mut read = read_call(name);
            if let Block::ToolCall { id, duration_ms, .. } = &mut read {
                (*id, *duration_ms) = (name.to_owned(), Some(took));
            }
            read
        };
        let turn = assistant(vec![call("a", 60_000), call("b", 50_000), call("c", 5_000)], 0);
        let starts = HashMap::from([("a".to_owned(), 1_000), ("b".to_owned(), 2_000), ("c".to_owned(), 90_000)]);
        assert_eq!(live_runs(&turn, 100_000, &starts)[0].elapsed_ms, 65_000);
        assert_eq!(live_runs(&turn, 100_000, &HashMap::new())[0].elapsed_ms, 115_000, "with no starts known");
    }

    /// Q1b: an approved command renders exactly one visible item — the
    /// approval card — in the live slots: no second run row and no
    /// separate tool card either way round the wire orders them. The
    /// terminal face's backticked shape covers the call all the same.
    #[test]
    fn an_approved_command_is_only_its_approval_card() {
        fn approval_card(id: &str, tool: &str, command: &str) -> Block {
            Block::approval(
                id,
                tool,
                command,
                "run the suite",
                "/tmp",
                Vec::new(),
                aui_protocol::ApprovalScope::ThisCommand,
                ApprovalState::Pending,
                None,
            )
        }
        fn flying(target: &str) -> Block {
            let mut call = shell_call("Run", target);
            call.id = format!("call:{target}");
            call.status = aui_protocol::ToolStatus::Running;
            call.duration_ms = None;
            Block::tool_call(call)
        }
        // Approval first, then the call it gates.
        let turn = Turn::Assistant {
            id: "turn-approved".to_owned(),
            blocks: vec![approval_card("req-1", "Bash", "cargo test"), flying("cargo test")],
            meta: TurnMeta::default(),
            timestamp: Some(1_000),
        };
        assert!(live_runs(&turn, 8_000, &HashMap::new()).is_empty(), "the card is the row");
        assert_eq!(turn_mapped_rows(&turn, false, &empty_toggled(), true), 1);
        assert!(matches!(
            turn_slot_at(&turn, false, &empty_toggled(), true, 0),
            Some(TurnSlot::Block(0))
        ));
        // Live wire order: the `tool_use` cards before its `can_use_tool`.
        let turn = Turn::Assistant {
            id: "turn-approved-live-order".to_owned(),
            blocks: vec![flying("cargo test"), approval_card("req-1", "Bash", "cargo test")],
            meta: TurnMeta::default(),
            timestamp: Some(1_000),
        };
        assert!(live_runs(&turn, 8_000, &HashMap::new()).is_empty(), "the card is the row");
        assert_eq!(turn_mapped_rows(&turn, false, &empty_toggled(), true), 1);
        assert!(matches!(
            turn_slot_at(&turn, false, &empty_toggled(), true, 0),
            Some(TurnSlot::Block(1))
        ));
        // The terminal face wraps the same command in backticks; it
        // covers the call all the same.
        let mut terminal = shell_call("Running in terminal", "echo hi");
        terminal.id = "call:echo hi".to_owned();
        terminal.status = aui_protocol::ToolStatus::Running;
        terminal.duration_ms = None;
        let turn = Turn::Assistant {
            id: "turn-approved-terminal".to_owned(),
            blocks: vec![
                approval_card("req-2", "mcp__baaz__terminal_run", "echo hi"),
                Block::tool_call(terminal),
            ],
            meta: TurnMeta::default(),
            timestamp: Some(1_000),
        };
        assert!(live_runs(&turn, 8_000, &HashMap::new()).is_empty(), "the terminal card is the row");
        assert_eq!(turn_mapped_rows(&turn, false, &empty_toggled(), true), 1);
    }

    /// docs/90 2.10 (F-094), from Claude's own control frames through the
    /// Claude fold: two Bash calls at once. Both parked → a card each, in
    /// arrival order, and no row besides (each card is its call's row).
    /// Only the first parked (the second queued behind the person's
    /// answer) → the first's card, and the second's row reads "Waiting to
    /// run", not spinning — never "Running … 19 s".
    #[test]
    fn every_call_waiting_on_the_person_reads_waiting_beside_its_card() {
        use provider_claude_code::{fold::ClaudeFold, frame::decode_line};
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
                "type": "control_request", "request_id": request,
                "request": {"subtype": "can_use_tool", "tool_name": "Bash",
                            "input": {"command": command, "description": command},
                            "permission_suggestions": [], "tool_use_id": id},
            })
            .to_string()
        };
        let turn_of = |lines: &[String]| {
            let mut fold = ClaudeFold::new();
            fold.set_live(true);
            let mut session = aui_protocol::Session::new("s", aui_protocol::Provider::Claude, "m", "/tmp");
            for line in lines {
                for delta in fold.apply(&decode_line(line).expect("decodes")) {
                    session.apply(delta);
                }
            }
            session.turns.last().cloned().expect("a turn")
        };
        let cards = |turn: &Turn| -> Vec<String> {
            turn.blocks()
                .iter()
                .filter_map(|block| match block {
                    Block::Approval { id, state: ApprovalState::Pending, .. } => Some(id.clone()),
                    _ => None,
                })
                .collect()
        };
        let calls = [("toolu_a", "cat plugins.json"), ("toolu_b", "git fetch")];
        let mut lines: Vec<String> = calls.iter().map(|(id, command)| tool_use(id, command)).collect();
        lines.push(ask("req_a", "toolu_a", "cat plugins.json"));
        // Only the first parked.
        let turn = turn_of(&lines);
        assert_eq!(cards(&turn), ["req_a"]);
        let runs = live_runs(&turn, 20_000, &HashMap::new());
        assert_eq!(runs.len(), 1, "the queued call's own row: {:?}", runs.iter().map(|r| &r.verb).collect::<Vec<_>>());
        assert_eq!((runs[0].verb.as_str(), runs[0].target.as_str()), ("Waiting to run", "git fetch"));
        assert!(!runs[0].running, "a waiting row does not spin or tick");
        assert!(runs[0].waiting, "nor does it wear the done check (F-108)");
        // Both parked: a card each, in arrival order, and no other row.
        lines.push(ask("req_b", "toolu_b", "git fetch"));
        let turn = turn_of(&lines);
        assert_eq!(cards(&turn), ["req_a", "req_b"]);
        assert!(live_runs(&turn, 20_000, &HashMap::new()).is_empty(), "each card is its call's row");
    }

    /// Q1b: approval coverage is 1:1 — one approval hides one call. A
    /// later re-run of the same command matches no unconsumed approval,
    /// so it keeps its own row, either way round the wire orders them.
    /// A hidden call splits no run: quiet calls around one read as one run.
    #[test]
    fn a_second_run_of_the_same_command_still_shows() {
        fn approval_card(id: &str, command: &str) -> Block {
            Block::approval(
                id,
                "Bash",
                command,
                "run the suite",
                "/tmp",
                Vec::new(),
                aui_protocol::ApprovalScope::ThisCommand,
                ApprovalState::Pending,
                None,
            )
        }
        fn flying(id: &str, target: &str) -> Block {
            let mut call = shell_call("Run", target);
            call.id = id.to_owned();
            call.status = aui_protocol::ToolStatus::Running;
            call.duration_ms = None;
            Block::tool_call(call)
        }
        // Live wire order: first run, its approval, then the re-run.
        let turn = Turn::Assistant {
            id: "turn-rerun".to_owned(),
            blocks: vec![flying("c-1", "cargo test"), approval_card("req-1", "cargo test"), flying("c-2", "cargo test")],
            meta: TurnMeta::default(),
            timestamp: Some(1_000),
        };
        if let Turn::Assistant { blocks, .. } = &turn {
            assert_eq!(covered_blocks(blocks), HashSet::from([0]));
        } else {
            panic!("an assistant turn");
        }
        // The approval card stands, the re-run reads as its own live row.
        assert_eq!(turn_mapped_rows(&turn, false, &empty_toggled(), true), 2);
        assert!(matches!(
            turn_slot_at(&turn, false, &empty_toggled(), true, 0),
            Some(TurnSlot::Block(1))
        ));
        assert!(matches!(
            turn_slot_at(&turn, false, &empty_toggled(), true, 1),
            Some(TurnSlot::LiveRun(_))
        ));
        // Approval first: it covers the first matching call after it —
        // the re-run still shows.
        let turn = Turn::Assistant {
            id: "turn-rerun-approval-first".to_owned(),
            blocks: vec![approval_card("req-1", "cargo test"), flying("c-1", "cargo test"), flying("c-2", "cargo test")],
            meta: TurnMeta::default(),
            timestamp: Some(1_000),
        };
        if let Turn::Assistant { blocks, .. } = &turn {
            assert_eq!(covered_blocks(blocks), HashSet::from([1]));
        } else {
            panic!("an assistant turn");
        }
        assert_eq!(turn_mapped_rows(&turn, false, &empty_toggled(), true), 2);
        // The hidden call splits no run: the quiet reads around one flow
        // as a single run past the trailing approval card.
        let turn = Turn::Assistant {
            id: "turn-hidden-no-split".to_owned(),
            blocks: vec![
                read_call("a.rs"),
                flying("c-1", "make"),
                search_call("fold"),
                approval_card("req-1", "make"),
            ],
            meta: TurnMeta::default(),
            timestamp: Some(1_000),
        };
        let runs = live_runs(&turn, 8_000, &HashMap::new());
        assert_eq!(runs.len(), 1, "one run flows around the hidden call");
        assert_eq!(runs[0].blocks, vec![0, 2]);
    }

    /// F-215: an edit and the card that asked for it are one row: the card
    /// while it stands, the changed lines once allowed, the refusal when
    /// denied. A read Codex asked about is joined by its item.
    #[test]
    fn an_edit_or_a_read_and_its_card_are_one_row() {
        let card = |id: &str, command: &str, kind, state| {
            let mut card = Block::approval(id, "Edit", command, "", "/w", Vec::new(), aui_protocol::ApprovalScope::ThisCommand, state, None);
            let Block::Approval { body_kind, .. } = &mut card else { unreachable!() };
            *body_kind = kind;
            card
        };
        let edit = |id: &str| {
            let mut call = shell_call("Edit", "calc.py");
            call.id = id.to_owned();
            call.kind = ToolKind::Edit;
            Block::tool_call(call)
        };
        let file = aui_protocol::ApprovalBodyKind::FileWrite;
        let allowed = ApprovalState::AllowedOnce { exit_code: 0, duration_ms: 1 };
        for (state, hidden) in [(ApprovalState::Pending, 0), (ApprovalState::Denied, 0), (allowed.clone(), 1)] {
            let blocks = [edit("c-1"), card("req-9", "/w/calc.py", file, state)];
            assert_eq!(covered_blocks(&blocks), HashSet::from([hidden]));
        }
        let other = [edit("c-1"), card("req-9", "/w/other_calc.py", file, allowed.clone())];
        assert!(covered_blocks(&other).is_empty(), "another file's card");
        let mut read = read_call("/w/calc.py").as_tool_call().expect("a call");
        read.id = "item-3".into();
        let blocks = [Block::tool_call(read), card("item-3", "nl -ba calc.py", aui_protocol::ApprovalBodyKind::Command, allowed)];
        assert_eq!(covered_blocks(&blocks), HashSet::from([0]));
        let mut run = shell_call("Use", "browser_run");
        run.kind = ToolKind::Mcp { server: "baaz".into(), tool: "browser_run".into() };
        for (named, hidden) in [("baaz/browser_run", Some(1)), ("mcp__baaz__browser_run", Some(1)), ("baaz/my_browser_run", None)] {
            let mut asked = card("req-4", "tab: 9", aui_protocol::ApprovalBodyKind::Other, ApprovalState::AllowedOnce { exit_code: 0, duration_ms: 1 });
            let Block::Approval { tool, .. } = &mut asked else { unreachable!() };
            *tool = named.into();
            assert_eq!(covered_blocks(&[Block::tool_call(run.clone()), asked]), hidden.into_iter().collect::<HashSet<_>>(), "{named}");
        }
    }

    /// Q1c: every row the count promises resolves, and no row past it
    /// does — in each settled state.
    fn assert_slots_match_count(turn: &Turn, settled: bool, toggled: &HashSet<String>, fold_enabled: bool) {
        let n = turn_mapped_rows(turn, settled, toggled, fold_enabled);
        for row in 0..n {
            assert!(
                turn_slot_at(turn, settled, toggled, fold_enabled, row).is_some(),
                "row {row} of {n} resolves"
            );
        }
        assert!(
            turn_slot_at(turn, settled, toggled, fold_enabled, n).is_none(),
            "no row past the count"
        );
    }

    /// Q1c: a denied command settles to exactly one visible item — the
    /// approval card — folded, expanded, and with folding off. The
    /// covered call takes no row or card anywhere, and the header does not
    /// count it: it never ran (live 2026-10-17, "ran 1 command" for a denial).
    #[test]
    fn a_denied_command_settles_to_only_its_approval_card() {
        let mut denied = shell_call("Denied", "echo hi");
        denied.status = aui_protocol::ToolStatus::Cancelled;
        let turn = Turn::Assistant {
            id: "turn-denied".to_owned(),
            blocks: vec![
                Block::tool_call(denied),
                Block::approval(
                    "req-1",
                    "Bash",
                    "echo hi",
                    "run the suite",
                    "/tmp",
                    Vec::new(),
                    aui_protocol::ApprovalScope::ThisCommand,
                    ApprovalState::Denied,
                    None,
                ),
            ],
            meta: TurnMeta::default(),
            timestamp: None,
        };
        let plan = fold_plan(&turn).expect("tool activity folds");
        assert_eq!(plan.commands, 0, "a denied command never ran, so it is not counted");
        assert!(plan.folded.is_empty(), "the covered call folds nowhere");
        assert_eq!(plan.visible, vec![1], "only the denial stays visible");
        // Folded: header + the approval card.
        let closed = empty_toggled();
        assert_eq!(turn_mapped_rows(&turn, true, &closed, true), 2);
        assert!(matches!(turn_slot_at(&turn, true, &closed, true, 0), Some(TurnSlot::FoldHeader)));
        assert!(matches!(turn_slot_at(&turn, true, &closed, true, 1), Some(TurnSlot::Block(1))));
        assert_slots_match_count(&turn, true, &closed, true);
        // Expanded: header + the approval card — no second card.
        let mut open = HashSet::new();
        open.insert(fold_key("turn-denied"));
        assert_eq!(turn_mapped_rows(&turn, true, &open, true), 2);
        assert!(matches!(turn_slot_at(&turn, true, &open, true, 1), Some(TurnSlot::Block(1))));
        assert_slots_match_count(&turn, true, &open, true);
        // Folding off: just the approval card.
        let off = empty_toggled();
        assert_eq!(turn_mapped_rows(&turn, true, &off, false), 1);
        assert!(matches!(turn_slot_at(&turn, true, &off, false, 0), Some(TurnSlot::Block(1))));
        assert_slots_match_count(&turn, true, &off, false);
    }

    /// Live 2026-10-17: the header counts only work that happened. A
    /// Write the Read-only mode refused and a command denied before it ran
    /// count nothing; a command that ran and exited non-zero still ran.
    #[test]
    fn the_fold_header_counts_only_work_that_ran() {
        let mut refused = write_call(2);
        refused.status = aui_protocol::ToolStatus::Error;
        let mut denied = shell_call("Denied", "echo hi");
        denied.status = aui_protocol::ToolStatus::Error;
        denied.body = ToolBody::Shell { output_lines: Vec::new(), exit_code: None, live: false };
        let mut failed = shell_call("Ran", "false");
        failed.status = aui_protocol::ToolStatus::Error;
        failed.body = ToolBody::Shell { output_lines: Vec::new(), exit_code: Some(1), live: false };
        let turn = Turn::Assistant {
            id: "turn-refused".to_owned(),
            blocks: vec![Block::tool_call(refused), Block::tool_call(denied), Block::tool_call(failed)],
            meta: TurnMeta::default(),
            timestamp: None,
        };
        let plan = fold_plan(&turn).expect("tool activity folds");
        assert_eq!(plan.edits, 0, "a refused Write edited nothing");
        assert_eq!(plan.commands, 1, "only the command that ran counts");
        let typed = Turn::Assistant {
            id: "turn-typed".to_owned(),
            blocks: vec![Block::tool_call(shell_call(TERMINAL_RAN_VERB, "npm init · t2")), Block::tool_call(shell_call("Typed in the terminal", "0.1.0")), Block::tool_call(shell_call("Read the terminal", ""))],
            meta: TurnMeta::default(),
            timestamp: None,
        };
        assert_eq!(fold_plan(&typed).expect("folds").commands, 1, "answering its prompts ran none");
    }

    /// Q1c: an approved command settles the same way — the approval card
    /// stands for the run everywhere, while the header still counts it.
    #[test]
    fn an_approved_command_settles_to_only_its_approval_card() {
        let turn = Turn::Assistant {
            id: "turn-allowed".to_owned(),
            blocks: vec![
                Block::tool_call(shell_call("Ran", "cargo test")),
                Block::approval(
                    "req-1",
                    "Bash",
                    "cargo test",
                    "run the suite",
                    "/tmp",
                    Vec::new(),
                    aui_protocol::ApprovalScope::ThisCommand,
                    ApprovalState::AllowedOnce { exit_code: 0, duration_ms: 9 },
                    None,
                ),
            ],
            meta: TurnMeta::default(),
            timestamp: None,
        };
        let plan = fold_plan(&turn).expect("tool activity folds");
        assert_eq!(plan.commands, 1, "the run command still counts");
        assert_eq!(plan.folded, vec![1], "the approval folds, the call takes no row");
        assert!(plan.visible.is_empty());
        // Folded: just the header.
        let closed = empty_toggled();
        assert_eq!(turn_mapped_rows(&turn, true, &closed, true), 1);
        assert_slots_match_count(&turn, true, &closed, true);
        // Expanded: header + the approval card — no "Ran" card beside it.
        let mut open = HashSet::new();
        open.insert(fold_key("turn-allowed"));
        assert_eq!(turn_mapped_rows(&turn, true, &open, true), 2);
        assert!(matches!(turn_slot_at(&turn, true, &open, true, 1), Some(TurnSlot::Block(1))));
        assert_slots_match_count(&turn, true, &open, true);
        // Folding off: just the approval card.
        let off = empty_toggled();
        assert_eq!(turn_mapped_rows(&turn, true, &off, false), 1);
        assert!(matches!(turn_slot_at(&turn, true, &off, false, 0), Some(TurnSlot::Block(1))));
        assert_slots_match_count(&turn, true, &off, false);
    }

    /// An approved command that then FAILED keeps its approval card out of
    /// the closed fold: the call itself is hidden (the card stands for it),
    /// so folding the card too would make the failure vanish.
    #[test]
    fn an_approved_command_that_failed_keeps_its_card_visible() {
        let mut call = shell_call("Ran", "cargo test");
        call.status = aui_protocol::ToolStatus::Error;
        let turn = Turn::Assistant {
            id: "turn-allowed-failed".to_owned(),
            blocks: vec![
                Block::tool_call(call),
                Block::approval(
                    "req-1",
                    "Bash",
                    "cargo test",
                    "run the suite",
                    "/tmp",
                    Vec::new(),
                    aui_protocol::ApprovalScope::ThisCommand,
                    ApprovalState::AllowedOnce { exit_code: 1, duration_ms: 9 },
                    None,
                ),
            ],
            meta: TurnMeta::default(),
            timestamp: None,
        };
        let plan = fold_plan(&turn).expect("tool activity folds");
        assert_eq!(plan.visible, vec![1], "the failed command's card stays on screen");
        assert!(plan.folded.is_empty());
        assert_slots_match_count(&turn, true, &empty_toggled(), true);
    }

    /// B12fix: Artifact tools read as a one-line summary, never the
    /// generic dump.
    #[test]
    fn artifact_tools_read_as_a_one_line_summary() {
        assert_eq!(artifact_summary_text("My Launch Post"), "Artifact · published My Launch Post");
        assert_eq!(
            artifact_summary_text("https://example.com/a\nsecond line"),
            "Artifact · published https://example.com/a"
        );
        assert_eq!(artifact_summary_text("   "), "Artifact · quickstart");
        assert_eq!(artifact_summary_text(""), "Artifact · quickstart");
    }

    /// B12fix: the cached plan agrees with a fresh walk and re-plans when
    /// a call settles in place (same block count, new failure).
    #[test]
    fn the_cached_fold_plan_agrees_and_notices_updates() {
        let turn = Turn::Assistant {
            id: "turn-cache-probe".to_owned(),
            blocks: vec![
                Block::tool_call(shell_call("Ran", "make")),
                Block::Text { text: "Green.".to_owned(), streaming: false },
            ],
            meta: TurnMeta::default(),
            timestamp: None,
        };
        let toggled = empty_toggled();
        let first = fold_plan_cached(&turn, true, &toggled).expect("folds");
        let fresh = fold_plan(&turn).expect("folds");
        assert_eq!(first.folded, fresh.folded);
        assert_eq!(first.visible, fresh.visible);
        assert_eq!(first.answer, fresh.answer);
        // The same call failing in place re-plans: it turns visible.
        let mut failed = shell_call("Ran", "make");
        failed.status = aui_protocol::ToolStatus::Error;
        let updated = Turn::Assistant {
            id: "turn-cache-probe".to_owned(),
            blocks: vec![
                Block::tool_call(failed),
                Block::Text { text: "Green.".to_owned(), streaming: false },
            ],
            meta: TurnMeta::default(),
            timestamp: None,
        };
        let second = fold_plan_cached(&updated, true, &toggled).expect("folds");
        assert_eq!(second.visible, vec![0]);
        assert!(second.folded.is_empty());
    }
}
