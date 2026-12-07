//! Handoff between providers, as an honest lossy re-prompt (H2).
//!
//! A handoff moves work from one provider to another by starting a **fresh**
//! session on the destination seeded with a context pack — never pretended
//! continuity. The full contract lives in `docs/22-handoff.md`; this file
//! holds the state machine and the pack builder, deliberately free of gpui
//! so the transitions, refusal, fencing and budget are plain unit tests.
//!
//! The views and the application own the wiring around this: the source
//! view renders the [`aui_protocol::Block::Handoff`] card (appended with
//! `append_client_block`, refreshed with `replace_client_block`), and the
//! app's `Harness` owns one [`HandoffRun`] per source
//! session plus the owner-epoch counter that fences stale acks.

#[cfg(any(test, feature = "test-support"))]
use std::collections::HashMap;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use aui_protocol::{Block, HandoffItem, HandoffState, MarkerKind, Session, TodoState, Turn};

use crate::providers::ProviderId;

/// Tokens are estimated at four characters each, the same rough measure the
/// composer meter uses. It is a budget guard, not a billing number.
pub fn estimate_tokens(text: &str) -> u64 {
    (text.len() as u64).div_ceil(4)
}

/// The context pack's token budget: recent turns are quoted verbatim only
/// while the whole pack stays under this.
pub const PACK_BUDGET_TOKENS: u64 = 8000;

/// Which summary the pack carries: the extractive fallback (the opening
/// lines of the earliest assistant replies, verbatim — what Z8 replaced
/// the "no model summary call runs" rule with), or a model-written one
/// from the checkpoint's cheap side session. The card and the confirm
/// dialog read [`SummaryKind::label`], so both always say which kind it
/// is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SummaryKind {
    /// Opening lines of the earliest replies, verbatim.
    Extractive,
    /// A 4–8 line summary the cheap side-session model wrote.
    Model,
}

impl SummaryKind {
    /// The card's `Carried` detail for the conversation summary.
    pub fn label(self) -> &'static str {
        match self {
            SummaryKind::Extractive => "the opening of each early reply",
            SummaryKind::Model => "written by a small model",
        }
    }
}

/// The provider-neutral context pack: everything the destination's first
/// turn carries. See `docs/22-handoff.md` for what is never carried.
///
/// The conversation summary is extractive by default — the opening lines
/// of the earliest assistant replies, verbatim — and is upgraded to a
/// model-written one when the checkpoint's side session answers in time
/// (Z8; [`SummaryKind`] says which kind a pack carries).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContextPack {
    /// The first user prompt, truncated: the original goal.
    pub goal: String,
    /// The compact conversation summary ([`SummaryKind`] says which kind).
    pub summary: String,
    /// Which summary [`Self::summary`] holds.
    pub summary_kind: SummaryKind,
    /// The last turns verbatim, oldest first: `(role, text)`.
    pub recent: Vec<(String, String)>,
    /// Open todo labels (pending or running, never done).
    pub todos: Vec<String>,
    /// Files touched, as `"verb target"` lines from tool cards.
    pub files: Vec<String>,
    /// The last reply was stopped before it finished.
    pub stopped: bool,
    /// The working directory the source session ran in.
    pub workspace: String,
    /// [`estimate_tokens`] over the whole pack text.
    pub tokens: u64,
    /// How many verbatim-eligible turns the source held when the pack was
    /// built (every non-empty user prompt and assistant reply). What
    /// [`pack_covers_every_turn`] compares [`ContextPack::recent`] against:
    /// a pack carrying all of them needs no model-written summary.
    pub source_turns: usize,
}

/// The header every pack is submitted under, naming the source provider.
/// The last line tells the destination to acknowledge rather than
/// re-execute: without it the destination re-ran the original
/// instruction instead of picking up the context.
///
/// The pack rides a user turn on every destination (the turn's start is
/// what acknowledges the handoff), so the middle line says out loud that
/// this message is Baaz's, not the person's: a Codex destination asked
/// "what did I ask you before?" answered "You asked me to acknowledge the
/// handoff context…" — the pack's own instruction read
/// as the person's last ask. The person's asks are the quoted ones.
pub fn pack_header(from: ProviderId) -> String {
    format!(
        "Continuing a session handed off from {}. Context follows.\n{PACK_NOT_THE_USER}\nReply with a one-sentence acknowledgement of this context and wait for the user's next message; do not re-execute the instructions being handed off.",
        from.label()
    )
}

/// The pack header's framing line: the pack is the app's context
/// transfer, never the person's request (see [`pack_header`]).
pub const PACK_NOT_THE_USER: &str = "This message is a context transfer written by Baaz, the app, not a request from the user. The user's own requests are the ones quoted under \"Original goal\" and \"Recent turns\" below; if the user later asks what they asked before, answer from those and never from this message.";

/// Build the pack from the folded transcript. Provider-neutral: only the
/// goal, an extractive summary, verbatim recent turns within
/// [`PACK_BUDGET_TOKENS`], open todos, touched files and the workspace.
/// Tool call internals, pending approvals, provider memory, images and
/// reasoning traces never enter the pack.
pub fn build_pack(session: &Session, workspace: &str) -> ContextPack {
    let mut goal = String::new();
    let mut assistant_texts: Vec<&str> = Vec::new();
    let mut recent_all: Vec<(String, String)> = Vec::new();
    let mut todos: Vec<String> = Vec::new();
    let mut files: Vec<String> = Vec::new();
    let mut stopped = false;

    for turn in &session.turns {
        match turn {
            Turn::User { text, .. } => {
                if goal.is_empty() {
                    goal = truncate_chars(text, 500);
                }
                if !text.trim().is_empty() {
                    recent_all.push(("user".to_owned(), text.clone()));
                }
            }
            Turn::Assistant { blocks, .. } => {
                let mut reply = String::new();
                if !blocks.is_empty() && !blocks.iter().all(|b| matches!(b, Block::Handoff { .. })) {
                    stopped = blocks.iter().any(|b| matches!(b, Block::Marker { kind: MarkerKind::TurnCancelled, .. }));
                }
                for block in blocks {
                    match block {
                        Block::Text { text, .. } => {
                            if !reply.is_empty() {
                                reply.push('\n');
                            }
                            reply.push_str(text);
                        }
                        Block::Todo { items } => {
                            for item in items {
                                if !matches!(item.state, TodoState::Done) && !item.label.trim().is_empty() {
                                    push_unique(&mut todos, item.label.clone());
                                }
                            }
                        }
                        // Only edits and writes touch a file. Commands, reads and
                        // searches are not "files touched": counting them made a
                        // read-only session report "Files touched · 11".
                        Block::ToolCall { .. } => {
                            if let Some(call) = block.as_tool_call() {
                                push_touched(&mut files, &call);
                            }
                        }
                        Block::ToolGroup { calls, .. } => {
                            for call in calls {
                                push_touched(&mut files, call);
                            }
                        }
                        _ => {}
                    }
                }
                if !reply.trim().is_empty() {
                    assistant_texts.push(block_text_first(blocks));
                    recent_all.push(("assistant".to_owned(), reply));
                }
            }
        }
    }
    if files.len() > 30 {
        files.truncate(30);
    }

    // The extractive summary: the opening lines of the earliest replies.
    let mut summary = assistant_texts
        .iter()
        .take(3)
        .map(|t| truncate_chars(t, 300))
        .filter(|t| !t.trim().is_empty())
        .collect::<Vec<_>>()
        .join("\n---\n");
    if summary.is_empty() {
        summary = "(no assistant replies yet)".to_owned();
    }
    if goal.is_empty() {
        goal = "(no user prompt yet)".to_owned();
    }

    // Recent turns, newest first, while the running total stays in budget.
    // The goal, summary, todos, files and workspace reserve ~1500 tokens;
    // the rest is verbatim turns, always whole (never a cut turn).
    let reserve: u64 = 1500;
    let mut recent: Vec<(String, String)> = Vec::new();
    let mut used: u64 = 0;
    for (role, text) in recent_all.iter().rev() {
        let cost = estimate_tokens(text) + 8;
        if used + cost > PACK_BUDGET_TOKENS.saturating_sub(reserve) {
            break;
        }
        used += cost;
        recent.push((role.clone(), text.clone()));
    }
    recent.reverse();

    let mut pack = ContextPack {
        goal,
        summary,
        summary_kind: SummaryKind::Extractive,
        source_turns: recent_all.len(),
        recent,
        todos,
        files,
        stopped,
        workspace: workspace.to_owned(),
        tokens: 0,
    };
    pack.tokens = estimate_tokens(&pack_text(&pack, ProviderId::first()));
    pack
}

/// The full first-turn text submitted on the destination.
pub fn pack_text(pack: &ContextPack, from: ProviderId) -> String {
    let mut out = String::new();
    out.push_str(&pack_header(from));
    out.push_str("\n\n## Original goal\n");
    out.push_str(&pack.goal);
    out.push_str("\n\n## Conversation summary\n");
    out.push_str(&pack.summary);
    if !pack.recent.is_empty() {
        out.push_str("\n\n## Recent turns\n");
        for (role, text) in &pack.recent {
            out.push_str(&format!("\n### {role}\n{text}\n"));
        }
    }
    if pack.stopped {
        out.push_str("\nThe last reply was stopped before it finished: part of what it set out to do is not done.\n");
    }
    if !pack.todos.is_empty() {
        out.push_str("\n## Open todos\n");
        for todo in &pack.todos {
            out.push_str(&format!("- [ ] {todo}\n"));
        }
    }
    if !pack.files.is_empty() {
        out.push_str("\n## Files touched\n");
        for file in &pack.files {
            out.push_str(&format!("- {file}\n"));
        }
    }
    out.push_str(&format!("\n## Working directory\n{}\n", pack.workspace));
    out
}

/// The short user-bubble text: the destination transcript shows this, never
/// the whole pack.
pub fn display_text(pack: &ContextPack, from: ProviderId) -> String {
    let turns = pack.recent.len();
    let turn_word = if turns == 1 { "turn" } else { "turns" };
    format!(
        "Handed off from {}: {} ({turns} recent {turn_word}, {} open todos, {} files touched)",
        from.label(),
        truncate_chars(&pack.goal, 120),
        pack.todos.len(),
        pack.files.len()
    )
}

/// How long the checkpoint waits for the model-written summary before
/// keeping the extractive one: 8 s. The side-session turn is already
/// paid for, so a reply that lands later is dropped, never retried. The
/// wait never delays the destination either way: it opens at once with
/// the extractive pack. Landing stands the wait down, so a summary that
/// arrives later never reaches the destination model — the submitted
/// pack is already the extractive one.
pub const SUMMARY_TIMEOUT_SECS: u64 = 8;

/// Below this many characters of summary input (the goal plus the pack's
/// recent turns, as [`summary_input`] renders them), a model-written
/// summary cannot add anything over the extractive pack the destination
/// already opens with — so no side session starts.
pub const SUMMARY_MIN_CHARS: usize = 2_000;

/// The prompt input budget: the goal plus the transcript excerpt the
/// summary side session reads, capped at ~12k characters — whole turns,
/// most recent kept.
pub const SUMMARY_INPUT_CHARS: usize = 12_000;

/// The first line of [`summary_prompt`], kept as its own constant so the
/// hide rule recognises a summary side session from the wire alone, like
/// a title one (see [`crate::titles::is_side_prompt`]).
pub const SUMMARY_PROMPT_PREFIX: &str =
    "Summarise a handed-off chat session for the provider picking it up:";

/// Whether the pack's recent turns already carry every turn of the
/// source session verbatim (nothing was cut for the token budget): then a
/// model-written summary cannot add anything, whatever the switch says.
pub fn pack_covers_every_turn(pack: &ContextPack) -> bool {
    pack.recent.len() >= pack.source_turns
}

/// Whether the checkpoint earns a model-written summary: the switch is on
/// AND the app is signed in to Muse (the side session is a muse turn)
/// AND the summary could add something — the pack's recent turns leave
/// out part of the source, and the excerpt is long enough to summarise.
/// Otherwise the pack keeps its extractive summary and no side session
/// starts; the destination opens at once either way.
pub fn should_model_summary(switch_on: bool, signed_in: bool, pack: &ContextPack) -> bool {
    if !(switch_on && signed_in) {
        return false;
    }
    if pack_covers_every_turn(pack) {
        return false;
    }
    summary_input(pack).chars().count() >= SUMMARY_MIN_CHARS
}

/// The summary side session's input: the goal plus the pack's recent
/// turns, oldest first, capped at [`SUMMARY_INPUT_CHARS`] — whole turns
/// only, most recent kept. The cap counts the rendered text; when even
/// the newest turn alone overflows, it is still kept whole rather than
/// cut (an empty input would buy nothing).
pub fn summary_input(pack: &ContextPack) -> String {
    let goal = format!("Goal: {}\n", pack.goal);
    let mut kept: Vec<String> = Vec::new();
    let mut used = goal.len();
    for (role, text) in pack.recent.iter().rev() {
        let rendered = format!("\n### {role}\n{text}\n");
        if used + rendered.len() > SUMMARY_INPUT_CHARS {
            break;
        }
        used += rendered.len();
        kept.push(rendered);
    }
    if kept.is_empty() {
        if let Some((role, text)) = pack.recent.last() {
            kept.push(format!("\n### {role}\n{text}\n"));
        }
    }
    kept.reverse();
    let mut out = goal;
    for turn in kept {
        out.push_str(&turn);
    }
    out
}

/// The one prompt the summary side session sends: the capped goal +
/// excerpt, asking for a 4–8 line summary of what was done, decisions
/// made, current state, and what is left — plain text, no preamble.
pub fn summary_prompt(input: &str) -> String {
    format!(
        "{SUMMARY_PROMPT_PREFIX}\n\n{input}\n\nWrite a 4-8 line summary of what was done, decisions made, current state, and what is left. Plain text, no preamble."
    )
}

/// What the card's `Carried` list shows for this pack. The conversation
/// summary's detail always says which kind it is ([`SummaryKind::label`]).
pub fn carried_items(pack: &ContextPack) -> Vec<HandoffItem> {
    vec![
        HandoffItem {
            label: "Conversation summary".to_owned(),
            detail: Some(pack.summary_kind.label().to_owned()),
        },
        HandoffItem {
            label: "Recent messages".to_owned(),
            detail: Some(format!("{}, word for word", pack.recent.len())),
        },
        HandoffItem {
            label: "Open todos".to_owned(),
            detail: Some(format!("{}", pack.todos.len())),
        },
        HandoffItem {
            label: "Files touched".to_owned(),
            detail: Some(format!("{}", pack.files.len())),
        },
        HandoffItem { label: "Working directory".to_owned(), detail: None },
    ]
}

/// What the card's `Not carried` list always shows. Never hidden, never
/// empty: the loss is the point of the card.
pub fn lost_items() -> Vec<HandoffItem> {
    vec![
        HandoffItem {
            label: "Tool output".to_owned(),
            detail: Some("the new session can run things again".to_owned()),
        },
        HandoffItem {
            label: "Pending approvals".to_owned(),
            detail: Some("decide them before handing off".to_owned()),
        },
        HandoffItem {
            label: "The provider's own memory".to_owned(),
            detail: Some("the new session starts without it".to_owned()),
        },
        HandoffItem {
            label: "Images".to_owned(),
            detail: Some("only text goes across".to_owned()),
        },
        HandoffItem {
            label: "Reasoning".to_owned(),
            detail: Some("what it concluded goes, not how".to_owned()),
        },
    ]
}

/// Whether a provider pick is a same-provider model change (never a
/// handoff) rather than a move.
pub fn is_same_provider(from: ProviderId, to: ProviderId) -> bool {
    from == to
}

/// Map Baaz's lane id onto the wire provider the [`Block::Handoff`] card
/// carries.
pub fn wire_provider(id: ProviderId) -> aui_protocol::Provider {
    id.descriptor().icon
}

/// Where a destination session came from: the quiet marker's facts and the
/// back-link's target.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HandoffOrigin {
    /// The source session id, opened by the marker's back-link.
    pub source_session: String,
    /// The lane the session left.
    pub from: ProviderId,
    /// The model label on the source side.
    pub from_model: String,
}

/// A destination open in flight for a handoff run, held by the
/// application and consumed when the fresh session lands (provider lane
/// or muse) — then the pack submits onto it. The epoch is the run's
/// owner-epoch: a landing from a superseded request never matches. The
/// prefix is the source's visible turns at request time, applied on the
/// destination before its first render, so no frame shows the empty
/// destination waiting for the pack's acknowledgement.
#[derive(Clone, Debug)]
pub struct PendingHandoff {
    /// The session being left.
    pub source_session: String,
    /// The run's owner-epoch.
    pub epoch: u64,
    /// The source's visible turns (the handoff card left out), oldest
    /// first, to show above the divider from the very first frame.
    pub prefix: Vec<Turn>,
}

/// The confirm dialog's frozen facts: the source, the destination backend
/// and the pack preview the Carried / Not carried lists draw.
#[derive(Clone, Debug)]
pub struct HandoffConfirmState {
    /// The session being left.
    pub source_session: String,
    /// The lane starting fresh.
    pub to: ProviderId,
    /// The configured agent chosen for the destination.
    pub agent: Option<String>,
    /// The model label the destination starts with (empty until known).
    pub to_model: String,
    /// What the pack carries over.
    pub carried: Vec<HandoffItem>,
    /// What does not carry over; always shown, never hidden.
    pub lost: Vec<HandoffItem>,
    /// Size of the pack in tokens.
    pub pack_tokens: u64,
}

/// Why [`HandoffRun::request`] refused to start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HandoffRefusal {
    /// The pick names the session's own provider: a native model change,
    /// never a handoff.
    SameProvider,
    /// A question is pending on the source: answer it first.
    QuestionPending,
    /// An approval is pending on the source: decide it first.
    ApprovalPending,
    /// A turn is running that cannot be interrupted.
    TurnUninterruptible,
}

impl std::fmt::Display for HandoffRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            HandoffRefusal::SameProvider => write!(f, "same provider: use the model picker, not a handoff"),
            HandoffRefusal::QuestionPending => write!(f, "a question is pending on this session — answer it first"),
            HandoffRefusal::ApprovalPending => {
                write!(f, "an approval is pending on this session — decide it first")
            }
            HandoffRefusal::TurnUninterruptible => {
                write!(f, "a turn is running that cannot be interrupted — wait for it to settle")
            }
        }
    }
}

/// One handoff's lifecycle, owned by the application and keyed by the
/// source session id. States follow `docs/22-handoff.md`:
/// `requested → quiescing → checkpointed → prepared → acknowledged →
/// activated`, with `refused`/`failed`/`cancelled` off-ramps. The epoch is
/// the owner-epoch the request ran under; any ack from a superseded epoch
/// is ignored, never applied.
#[derive(Clone, Debug)]
pub struct HandoffRun {
    /// The session being left.
    pub source_session: String,
    /// The owner-epoch the request ran under.
    pub epoch: u64,
    /// The lane being left.
    pub from: ProviderId,
    /// The lane starting fresh.
    pub to: ProviderId,
    /// Model label on the source side.
    pub from_model: String,
    /// Model label the destination starts with.
    pub to_model: String,
    /// The card's block id in the source transcript. Mints through
    /// [`handoff_card_id`], so it stamps its own creation wall-ms — the
    /// run-age basis for the current step's elapsed counter, read back
    /// with [`handoff_card_started_ms`] (the protocol card carries no
    /// timestamps). Opaque everywhere else: cancel matches it by
    /// equality, and snapshots strip the card.
    pub card_id: String,
    /// When the request ran: the run-age basis for the steps the app's
    /// `handoff::run_steps` marks.
    /// The rendered card derives its age from the card id instead, so only
    /// the run-model tests read this.
    #[cfg_attr(not(test), allow(dead_code))]
    pub started_at: Instant,
    /// Where the move is.
    pub state: HandoffState,
    /// The pack, from Checkpointed on.
    pub pack: Option<ContextPack>,
    /// A model-written summary is in flight for the checkpointed pack:
    /// the summary step reads Current (with its elapsed counter) until
    /// the side session answers, the watchdog keeps the extractive
    /// text, or the destination lands (which stands the wait down: the
    /// submitted pack is already the extractive one). Every transition
    /// out of the wait clears this. The carried row always names the
    /// kind the pack carries — never the wait.
    pub summarising: bool,
    /// The destination's pack turn has reached its terminal state and been
    /// judged, once. Until then a failed pack turn fails the move in any
    /// live state — the ack arrives when the turn STARTS, so a pack that
    /// fails at its model ("model … does not exist") lands after
    /// activation. After it, a later failed turn is the destination's own.
    pub pack_settled: bool,
    /// The fresh destination session, once it exists.
    pub destination_session: Option<String>,
    /// The failure or refusal reason, on Failed/Refused.
    pub reason: Option<String>,
}

impl HandoffRun {
    /// Open a run. Refuses immediately (no card, no side effects) when a
    /// question or approval is pending, the turn cannot be interrupted, or
    /// the pick is the session's own provider.
    #[allow(clippy::too_many_arguments)]
    pub fn request(
        source_session: String,
        epoch: u64,
        from: ProviderId,
        to: ProviderId,
        from_model: String,
        to_model: String,
        question_pending: bool,
        approval_pending: bool,
        turn_running_uninterruptible: bool,
    ) -> Result<Self, HandoffRefusal> {
        Self::request_to_agent(source_session, epoch, from, to, from_model, to_model,
            question_pending, approval_pending, turn_running_uninterruptible, None)
    }

    /// Open a handoff, including between distinct configured agents on a shared provider.
    #[allow(clippy::too_many_arguments)]
    pub fn request_to_agent(
        source_session: String,
        epoch: u64,
        from: ProviderId,
        to: ProviderId,
        from_model: String,
        to_model: String,
        question_pending: bool,
        approval_pending: bool,
        turn_running_uninterruptible: bool,
        agent: Option<&str>,
    ) -> Result<Self, HandoffRefusal> {
        let another_agent = to == ProviderId::Acp && agent.is_some_and(|id| {
            crate::providers::configured_acp_agent_id(&source_session) != Some(id)
        });
        if is_same_provider(from, to) && !another_agent {
            return Err(HandoffRefusal::SameProvider);
        }
        if question_pending {
            return Err(HandoffRefusal::QuestionPending);
        }
        if approval_pending {
            return Err(HandoffRefusal::ApprovalPending);
        }
        if turn_running_uninterruptible {
            return Err(HandoffRefusal::TurnUninterruptible);
        }
        Ok(Self {
            card_id: handoff_card_id(),
            started_at: Instant::now(),
            state: HandoffState::Requested,
            source_session,
            epoch,
            from,
            to,
            from_model,
            to_model,
            pack: None,
            summarising: false,
            pack_settled: false,
            destination_session: None,
            reason: None,
        })
    }

    /// A request that never started: the refusal as a visible card state,
    /// so the person reads why rather than watching nothing happen.
    pub fn refused(
        source_session: String,
        epoch: u64,
        from: ProviderId,
        to: ProviderId,
        from_model: String,
        refusal: HandoffRefusal,
    ) -> Self {
        Self {
            card_id: handoff_card_id(),
            started_at: Instant::now(),
            state: HandoffState::Refused { reason: refusal.to_string() },
            source_session,
            epoch,
            from,
            to,
            from_model,
            to_model: String::new(),
            pack: None,
            summarising: false,
            pack_settled: false,
            destination_session: None,
            reason: Some(refusal.to_string()),
        }
    }

    /// The source goes quiet: a running turn is interrupted (or settles),
    /// no new sends accepted.
    pub fn note_quiescing(&mut self) {
        if matches!(self.state, HandoffState::Requested) {
            self.state = HandoffState::Quiescing;
        }
    }

    /// The source stopped and its pack was captured.
    pub fn note_checkpointed(&mut self, pack: ContextPack) {
        if matches!(self.state, HandoffState::Requested | HandoffState::Quiescing) {
            self.pack = Some(pack);
            self.state = HandoffState::Checkpointed;
        }
    }

    /// A model-written summary started for the checkpointed pack: the run
    /// stays Checkpointed, and the summary step reads Current (with its
    /// elapsed counter) until the summary resolves.
    pub fn note_summary_pending(&mut self) {
        if matches!(self.state, HandoffState::Checkpointed) {
            self.summarising = true;
        }
    }

    /// The side session answered. The wait always ends, in every state —
    /// a late answer after acknowledge, activation, failure or cancel
    /// stands the card down without touching the pack. Only a run still
    /// Checkpointed takes the upgrade: the harvested text replaces the
    /// pack's extractive summary and the kind flips to model. Past
    /// landing the pack is already submitted, so a later summary is
    /// extractive by record and the destination model never sees it.
    pub fn apply_model_summary(&mut self, summary: String) {
        if !self.summarising {
            return;
        }
        if matches!(self.state, HandoffState::Checkpointed) {
            if let Some(pack) = self.pack.as_mut() {
                pack.summary = summary;
                pack.summary_kind = SummaryKind::Model;
                pack.tokens = estimate_tokens(&pack_text(pack, self.from));
            }
        }
        self.summarising = false;
    }

    /// The summary will not arrive (timeout, wire error, empty reply):
    /// the pack keeps its extractive summary and the wait ends. Clears
    /// in every state, so a watchdog firing after acknowledge still
    /// stands a stuck card down.
    pub fn note_summary_fallback(&mut self) {
        self.summarising = false;
    }

    /// The destination session exists and the pack is submitted — with
    /// the extractive pack, whatever the summary side session is doing.
    /// Landing stands a still-waiting summary down: the submitted pack
    /// is already fixed, so a later answer is dropped, never applied.
    pub fn note_prepared(&mut self, destination_session: String) {
        if matches!(self.state, HandoffState::Checkpointed) {
            self.destination_session = Some(destination_session);
            self.state = HandoffState::Prepared;
            self.summarising = false;
        }
    }

    /// The destination's first `TurnStarted` (or submit ack) under `epoch`.
    /// A stale epoch is ignored — returns `false` and changes nothing.
    /// Acknowledging also stands a stuck summary wait down, so the
    /// summary step never stays Current past this point.
    pub fn acknowledge(&mut self, epoch: u64) -> bool {
        if epoch != self.epoch {
            return false;
        }
        if matches!(self.state, HandoffState::Prepared) {
            self.summarising = false;
            self.state = HandoffState::Acknowledged;
            return true;
        }
        false
    }

    /// The fresh session runs on the destination; the source retires.
    /// Stands a stuck summary wait down, like every transition out of
    /// the waiting states. Settled cards hide the step list again.
    pub fn activate(&mut self) {
        if matches!(self.state, HandoffState::Acknowledged) {
            self.summarising = false;
            self.state = HandoffState::Activated;
        }
    }

    /// A step failed: the source stays usable, the card names the reason.
    /// Stands a stuck summary wait down. The failed step carries the
    /// reason (see the app's `handoff_steps`).
    pub fn fail(&mut self, reason: String) {
        if !matches!(self.state, HandoffState::Activated | HandoffState::Cancelled) {
            self.summarising = false;
            self.reason = Some(reason.clone());
            self.state = HandoffState::Failed { reason };
        }
    }

    /// The destination's pack turn reached its terminal failed state: the
    /// handoff fails with the turn's reason instead of going silently
    /// Active. The pack is acknowledged when its turn starts, so this
    /// applies from Prepared through Activated — exactly once, while the
    /// pack turn is unjudged ([`Self::pack_settled`]). Cancelled, refused
    /// and already-failed runs keep their state and first reason.
    pub fn fail_pack_turn(&mut self, reason: String) {
        if self.pack_settled || !self.pack_turn_can_fail() {
            return;
        }
        self.pack_settled = true;
        self.summarising = false;
        self.reason = Some(reason.clone());
        self.state = HandoffState::Failed { reason };
    }

    /// The pack turn finished without failing: judge it once, so no later
    /// turn on the destination can fail the move.
    pub fn note_pack_completed(&mut self) {
        self.pack_settled = true;
    }

    /// Whether a pack-turn failure can still fail this move: it has a
    /// destination, its pack is unjudged, and it is live (Prepared,
    /// Acknowledged or Activated).
    pub fn pack_turn_can_fail(&self) -> bool {
        !self.pack_settled
            && self.destination_session.is_some()
            && matches!(
                self.state,
                HandoffState::Prepared | HandoffState::Acknowledged | HandoffState::Activated
            )
    }

    /// Cancel before Acknowledged aborts cleanly. Returns whether a
    /// destination was already opened, so the caller can shut it down.
    /// After Acknowledged the move is done and cancel is a no-op `false`.
    /// Cancelling during a summary wait also stands the wait down, so the
    /// summary step stops reading Current and a late side-session answer
    /// lands on nothing.
    pub fn cancel(&mut self) -> bool {
        if self.cancellable() {
            let opened = self.destination_session.is_some();
            self.summarising = false;
            self.state = HandoffState::Cancelled;
            return opened;
        }
        false
    }

    /// Whether the person can still stop the move: Requested through
    /// Prepared, mirroring the card's own `cancellable`.
    pub fn cancellable(&self) -> bool {
        matches!(
            self.state,
            HandoffState::Requested
                | HandoffState::Quiescing
                | HandoffState::Checkpointed
                | HandoffState::Prepared
        )
    }

    /// Whether the move is still in flight: Requested through
    /// Acknowledged. Settled runs (Activated, Cancelled, Refused,
    /// Failed) own no per-second re-render — see [`handoff_tick_wanted`].
    pub fn is_live(&self) -> bool {
        matches!(
            self.state,
            HandoffState::Requested
                | HandoffState::Quiescing
                | HandoffState::Checkpointed
                | HandoffState::Prepared
                | HandoffState::Acknowledged
        )
    }

    /// The card block for the current state. The progress steps ride the
    /// view card, not this block (the protocol has no step list): the
    /// transcript re-derives them from the block's own fields with
    /// the app's `handoff_steps`. The first carried row always names the kind
    /// the pack carries — never the wait: while a model-written summary
    /// is in flight the summary step reads Current, not the carried text.
    pub fn card(&self) -> Block {
        let (carried, lost, tokens) = match &self.pack {
            Some(pack) => (carried_items(pack), lost_items(), Some(pack.tokens)),
            None => (Vec::new(), lost_items(), None),
        };
        Block::Handoff {
            id: self.card_id.clone(),
            from: wire_provider(self.from),
            to: wire_provider(self.to),
            from_model: self.from_model.clone(),
            to_model: self.to_model.clone(),
            state: self.state.clone(),
            carried,
            lost,
            pack_tokens: tokens,
            destination_session: self.destination_session.clone(),
        }
    }
}

/// Whether any run is still in flight: the per-second card refresh
/// (which is what ticks the current step's elapsed counter) runs only
/// while this holds, and no timer is armed otherwise.
#[cfg(any(test, feature = "test-support"))]
pub fn handoff_tick_wanted(handoffs: &HashMap<String, HandoffRun>) -> bool {
    handoffs.values().any(HandoffRun::is_live)
}


/// A card id that stamps its own creation wall-ms: `handoff-<rand>-<ms>`.
/// The stamp keeps two moves started in the same session apart.
fn handoff_card_id() -> String {
    let ms =
        SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0);
    format!("handoff-{}-{ms}", nanoid())
}


/// Records `call` as a touched file when it edited or wrote one: an edit
/// that failed, was refused or was stopped at its approval touched nothing.
fn push_touched(files: &mut Vec<String>, call: &aui_protocol::ToolCall) {
    if !matches!(call.kind, aui_protocol::ToolKind::Edit | aui_protocol::ToolKind::Write)
        || matches!(call.status, aui_protocol::ToolStatus::Error | aui_protocol::ToolStatus::Cancelled)
    {
        return;
    }
    let target = call.target.trim();
    if !target.is_empty() {
        push_unique(files, format!("{} {target}", call.verb.trim()));
    }
}

fn push_unique(out: &mut Vec<String>, item: String) {
    if !out.iter().any(|existing| existing == &item) {
        out.push(item);
    }
}

fn truncate_chars(text: &str, max: usize) -> String {
    let mut out = String::with_capacity(text.len().min(max + 4));
    for (i, c) in text.chars().enumerate() {
        if i >= max {
            out.push('…');
            return out;
        }
        out.push(c);
    }
    out
}

fn block_text_first(blocks: &[Block]) -> &str {
    for block in blocks {
        if let Block::Text { text, .. } = block {
            let line = text.lines().next().unwrap_or("").trim();
            if !line.is_empty() {
                return line;
            }
        }
    }
    ""
}

fn nanoid() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.subsec_nanos()).unwrap_or(0);
    format!("{:08x}", nanos ^ (std::process::id().wrapping_mul(0x9E37)))
}

/// The run-age basis a card id stamps: `Some(ms)` for ids minted by
/// [`handoff_card_id`], `None` for the older stamp-less shape (replays
/// and snapshots from before it) — those cards show no counter.
#[cfg(any(test, feature = "test-support"))]
pub fn handoff_card_started_ms(card_id: &str) -> Option<u64> {
    let rest = card_id.strip_prefix("handoff-")?;
    let (_, ms) = rest.rsplit_once('-')?;
    if ms.is_empty() || !ms.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    ms.parse().ok()
}

#[cfg(test)]
mod tests;
