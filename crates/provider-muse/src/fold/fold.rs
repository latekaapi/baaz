//! `MuseFold` — MSP view events in, `aui_protocol::Delta`s out.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::Instant;

use transcript_core::builder::{approval_key, Stream};
use transcript_core::{approval, wall_ms_since, ToolEvent, TranscriptBuilder, Verbs};
use transcript_core::tool::{terminal_target, TerminalAnswer};

use aui_protocol::{
    ActivityState, ApprovalBadges, ApprovalBodyKind, ApprovalChoice, ApprovalScope, ApprovalStage,
    ApprovalState, Answer, Block, Delta, Diff, DiffStat, MarkerKind, PermissionMode, Provider,
    QuestionOption, QuestionPreview, ResolvedBy, SearchHit, Session, ThinkingState, ToolBody,
    ToolCall, ToolKind, ToolStatus, TodoItem, TodoState, Turn, TurnMeta,
};
use crate::client::schema::{self as msp, ApprovalMode};
use crate::client::MuseEvent;
use serde::Deserialize;
use serde_json::Value;

use crate::fold::side::{QueuedTurn, SideState};

/// The reason an approved card reads when its turn was stopped before the
/// gated work finished: "Not run — turn stopped" (never "Denied").
const TURN_STOPPED: &str = "Turn stopped";

/// The reason a card the server forgot reads (`approvalNotFound`).
const MUSE_WITHDREW: &str = "Muse withdrew it";

/// B12: first sighting of a reasoning item, for its thinking elapsed.
#[derive(Clone)]
struct ReasoningStart {
    /// The wire's `recordedAt` on first sighting, when it carried one.
    at_ms: Option<u64>,
    /// The arrival clock, for traces the wire never times.
    instant: Instant,
    /// The summary part last streamed (`summary.0`): the next one is a
    /// paragraph of its own.
    part: Option<String>,
}

/// One Muse session, folded.
#[derive(Clone)]
struct Folded {
    /// The session's transcript and header, and where every block sits:
    /// items (`item:<id>`, several on one group card), approvals
    /// (`approval:<id>`), questions (`question:<request>:<n>`), the todo
    /// card (`todo`) and the goal card (`goal`). It also knows the turns
    /// changed since the last [`MuseFold::take_dirty`] — what lets a
    /// renderer reuse its copy of every other turn (perf P1, docs/51 #6).
    builder: TranscriptBuilder,
    side: SideState,
    /// `itemId` → highest revision applied. The apply rule is **replace iff
    /// higher**; `item/delta` never bumps a revision.
    revisions: HashMap<String, u32>,
    /// Turn handle → (`itemId` → the stamp of that item's latest revision).
    /// Revisions arrive in increasing order per item on both paths (live and
    /// backfilled), so the last sighting is the durable stamp, never the
    /// ephemeral one — and the turn keeps the earliest across its items
    /// ("when the turn started"). Live and backfill therefore converge no
    /// matter what order items arrive in (finding F3).
    turn_stamps: HashMap<String, HashMap<String, u64>>,
    /// B12: `itemId` → first sighting of a reasoning item, for its
    /// thinking elapsed: the wire's `recordedAt` when it carried one,
    /// else the arrival clock — the same two clocks Claude/Codex resolve
    /// between, kept side by side so a half-known pair never mixes them.
    reasoning_first: HashMap<String, ReasoningStart>,
    /// The `itemId` of a `userMessage` → the presentation text its turn was
    /// rendered with, so a later revision that brings `displayText` can tell
    /// the correction apart from a no-op re-emission.
    user_text: HashMap<String, String>,
    /// The id of a `userMessage`'s `Turn::User` → the MSP turn it belongs to, so
    /// a retraction can take the right turn out.
    user_turns: HashMap<String, String>,
    /// Per-turn accumulated usage, summed over every `session/tokenUsage`.
    usage: HashMap<String, TurnUsage>,
    /// Server ids already seen, so a `…/request` and its `…/requested` twin
    /// fold once.
    seen_requests: HashMap<String, ()>,
    /// The approval each asked-about call waits on, by the call's item id.
    gated: HashMap<String, String>,
    /// Counter for naming a marker turn raised by an event with no cursor.
    marker_seq: u64,
    /// Whether an approval mode has been observed for this session yet.
    ///
    /// A session emits `session/approvalModeChanged` at start-up, so the first
    /// observation is not a change; drawing "Approval mode · Auto" above the
    /// first user message would be a marker for something nobody did.
    mode_seen: bool,
    /// Policy-resolved approvals still waiting to be told **why**, keyed by the
    /// `commandId` of the item they gated (finding F11).
    ///
    /// Live, the server resolves the approval before it completes the item, and
    /// the reason — "deny_unmatched: no policy rule allows this action" — only
    /// ever arrives on the item. So the card is drawn with the approval mode's
    /// name and corrected the moment the item lands.
    awaiting_reason: HashMap<String, AwaitingReason>,
    /// `itemId` → the stored-output reference of a tool or user-shell item
    /// whose visible output the server truncated (`truncated: true` with an
    /// `outputRef`). The transcript cannot hold it — `Block::ToolCall` is a
    /// library type — so it lives here, keyed by the block id the item renders
    /// as (a `ToolCall` block's id is its item's id). The app fetches the full
    /// bytes with `item/readOutput`.
    stored_outputs: HashMap<String, msp::OutputRef>,
    /// Bumped on every write to [`Folded::stored_outputs`], so a mirror can
    /// tell the map moved without comparing it.
    stored_gen: u64,
    /// The other order, which a backfill produces: the item's refusal reason,
    /// keyed by its `commandId`, waiting for the approval that gated it.
    ///
    /// Both halves exist because F3 is the standing rule — a session read a
    /// second time must say what it said the first time — and the two streams
    /// deliver these two facts in opposite orders.
    item_reasons: HashMap<String, String>,
    /// The `commandId`s in `side.command_text`, oldest first — the order
    /// [`COMMAND_TEXT_CAP`] evicts by. Not part of [`SideState`]: it is how
    /// the cap is enforced, not a fact about the session.
    command_order: Vec<String>,
    /// Generation counter for tool grouping: every decision-point event bumps
    /// it, so a run of consecutive tool calls only ever groups within one
    /// generation (presentation policy, `docs/01-transport.md`).
    group_gen: u64,
    /// Assistant turn id → the open end of its consecutive-tool-call run: a
    /// lone groupable `ToolCall` or a `ToolGroup`, by the key of a call on
    /// it. Valid only while its `gen` matches `group_gen` and it is still
    /// the turn's last block.
    open_groups: HashMap<String, OpenGroup>,
    /// Turns `turn/started` opened and no `turn/completed` has closed yet,
    /// oldest first: what a child that dies leaves running
    /// ([`MuseFold::running_turns`]).
    running: Vec<String>,
    /// Tool items whose call is over for the agent although the server still
    /// says `inProgress`, with how each ended: Muse keeps a finished `bash` as
    /// a live session (`background_running`) until some later command closes
    /// it (docs/90 11.4, F-015). A later revision that is still `inProgress`
    /// keeps the card settled; a terminal one speaks for itself.
    returned: HashMap<String, msp::ItemStatus>,
}

/// How many of a session's most recent submissions keep their composer text.
///
/// `command_text` answers one question — "what was this `commandId` sent
/// with?" — and only two events ask it, `turn/retracted` and `turn/unqueued`,
/// both of which can only name a submission that is still queued or running.
/// Keeping every command a long-lived session ever sent was therefore a map
/// that grew with the transcript and was read for none of it (finding
/// `client-adapter-6`). This many most-recent commands is far past anything a
/// queue holds and still bounded.
const COMMAND_TEXT_CAP: usize = 256;

/// The open end of one assistant turn's consecutive-tool-call run.
#[derive(Clone, Debug)]
struct OpenGroup {
    /// A key filed on the run's card.
    key: String,
    gen: u64,
}

/// One policy-resolved approval whose card is still naming the mode rather than
/// the reason.
///
/// It holds the **approval id**, not where the card was: a block moves when
/// an item that arrives out of order is inserted by its log sequence (finding
/// F3), which is exactly what a backfill does to the tool card that sits
/// above an approval. The card is found by its id when the reason lands.
#[derive(Clone, Debug)]
struct AwaitingReason {
    approval_id: String,
    request: msp::ApprovalRequestParams,
    by: Option<ResolvedBy>,
    allowed: bool,
}

#[derive(Clone, Copy, Debug, Default)]
struct TurnUsage {
    prompt: u64,
    output: u64,
    reasoning: u64,
    cache_read_tokens: Option<u64>,
    cache_write_tokens: Option<u64>,
    cached_tokens: u64,
}

/// Merge one observed `Option` counter into its accumulator: absent in every
/// event for a turn stays `None` ("the provider never told us"), present in
/// any event becomes `Some` of the sum of the events that carried it.
fn merge_optional_counter(into: &mut Option<u64>, observed: Option<u64>) {
    if let Some(value) = observed {
        *into = Some(into.unwrap_or(0) + value);
    }
}

/// Folds a Muse session's view events into the transcript model the library
/// renders.
///
/// One fold serves a whole `muse serve` connection: it keeps one
/// [`aui_protocol::Session`] and one [`SideState`] **per Muse session**, because
/// a single connection multiplexes them (a `session/fork` alone puts two on the
/// wire). [`MuseFold::apply`] returns the deltas for the session the event
/// belonged to; [`MuseFold::last_touched`] names it.
///
/// The fold is pure: no I/O, no clock, no randomness. Replaying a capture always
/// produces the same session, which is what the fixture tests assert.
#[derive(Clone, Default)]
pub struct MuseFold {
    sessions: BTreeMap<String, Folded>,
    last_touched: Option<String>,
    /// Session ids in touch order, most recent last — what
    /// [`SESSION_CACHE_LIMIT`] evicts by.
    recent: Vec<String>,
    /// Sessions that must never be evicted: a hub keeps one fold for a whole
    /// connection, and a session a view is following has to keep its
    /// transcript (and where every item sits in it) however many other
    /// sessions pass through.
    pinned: std::collections::HashSet<String>,
}

/// How many sessions one fold keeps folded at a time.
///
/// A fold serves a whole `muse serve` connection and used to keep every
/// session it had ever seen, so the process grew with each session opened
/// (finding `performance-16`). In Baaz a session view owns its fold
/// and closing the view drops it, so this bound only ever binds a fold that
/// really is multiplexing — a `session/fork`, or a capture that carries more
/// than one session. The active session is always among those kept, because
/// it is by definition the most recently touched.
pub const SESSION_CACHE_LIMIT: usize = 8;

impl MuseFold {
    /// An empty fold.
    pub fn new() -> Self {
        Self::default()
    }

    /// Fold one event and return the deltas it produced.
    ///
    /// Every delta returned has already been applied to the fold's own session,
    /// so the caller can either re-apply them to its own copy or read
    /// [`MuseFold::session`]. Events for a session this fold has never seen
    /// create it, because `view/page` backfill and a resume can both deliver
    /// items before any `session/started`.
    pub fn apply(&mut self, event: MuseEvent) -> Vec<Delta> {
        self.apply_message(&event)
    }

    pub(crate) fn apply_message(&mut self, event: &MuseEvent) -> Vec<Delta> {
        match event {
            MuseEvent::Notification { method, params, cursor, session_id } => {
                self.notification(method, params, cursor.clone(), session_id.clone())
            }
            MuseEvent::ServerRequest { method, params, .. } => {
                // A server request carries the same params as its sibling
                // `…/requested` notification and must fold exactly once.
                let session_id = params.get("sessionId").and_then(Value::as_str).map(str::to_owned);
                let requested = match method.as_str() {
                    "approval/request" => "approval/requested",
                    "userInput/request" => "userInput/requested",
                    other => other,
                };
                let cursor = params.get("viewCursor").and_then(Value::as_str).map(str::to_owned);
                self.notification(requested, params, cursor, session_id)
            }
            MuseEvent::Closed(_) => Vec::new(),
        }
    }

    /// The ids of `session_id`'s turns changed since the last call, and
    /// start counting afresh. `None` means "unknown — treat every turn as
    /// changed": the first call for a session, or one folded back after
    /// eviction. A turn not named was not written in between.
    pub fn take_dirty(&mut self, session_id: &str) -> Option<HashSet<String>> {
        self.sessions.get_mut(session_id)?.builder.take_dirty()
    }

    /// The folded session for a Muse session id.
    pub fn session(&self, session_id: &str) -> Option<&Session> {
        self.sessions.get(session_id).map(|s| s.builder.session())
    }

    /// The side state for a Muse session id.
    pub fn side(&self, session_id: &str) -> Option<&SideState> {
        self.sessions.get(session_id).map(|s| &s.side)
    }

    /// The approval mode `session_id` runs under, once the session has said
    /// (`session/started`, `session/approvalModeChanged`); `None` before —
    /// the side state's default is a placeholder, not a fact.
    pub fn known_mode(&self, session_id: &str) -> Option<PermissionMode> {
        let folded = self.sessions.get(session_id)?;
        folded.mode_seen.then(|| folded.side.chip_mode())
    }

    /// The stored-output reference of a truncated tool or user-shell item, by
    /// Muse session id and item id — the handle a "Show full output" action
    /// fetches with `item/readOutput`. `None` when the item never truncated,
    /// has no `outputRef`, or a newer revision cleared it.
    pub fn stored_output(
        &self,
        session_id: &str,
        item_id: &str,
    ) -> Option<&msp::OutputRef> {
        self.sessions.get(session_id)?.stored_outputs.get(item_id)
    }

    /// Every stored-output reference of a session, with a counter that moves
    /// whenever the set does: `(generation, item id → reference id)`.
    pub fn stored_outputs(&self, session_id: &str) -> Option<(u64, impl Iterator<Item = (&str, &str)>)> {
        let folded = self.sessions.get(session_id)?;
        Some((folded.stored_gen, folded.stored_outputs.iter().map(|(item, r)| (item.as_str(), r.id.as_str()))))
    }

    /// Every Muse session id this fold has seen, in id order.
    pub fn session_ids(&self) -> impl Iterator<Item = &str> {
        self.sessions.keys().map(String::as_str)
    }

    /// The session the last [`MuseFold::apply`] touched.
    pub fn last_touched(&self) -> Option<&str> {
        self.last_touched.as_deref()
    }

    /// Ensure a session entry exists for a provider-lane session, recording
    /// who drives it and where it runs. A no-op when the entry already
    /// exists: the lane that created it owns it, and a later caller never
    /// re-labels it.
    pub fn ensure_session(
        &mut self,
        session_id: &str,
        provider: Provider,
        model: impl Into<String>,
        cwd: impl Into<String>,
    ) {
        self.last_touched = Some(session_id.to_owned());
        self.touch(session_id);
        self.sessions
            .entry(session_id.to_owned())
            .or_insert_with(|| Folded::new_with_provider(session_id, provider, model.into(), cwd.into()));
    }

    /// The provider-lane entry point: fold render-ready
    /// [`aui_protocol::Delta`]s into the session, in order, and return the
    /// ones that landed. A delta naming a turn or block that is gone is
    /// ignored ([`Session::apply`] reports it unlanded), never an error.
    ///
    /// A session id this fold has never seen is refused with no deltas: the
    /// provider lane calls [`MuseFold::ensure_session`] first to record its
    /// provider, model and cwd, and folding for a stranger would silently
    /// mint a `Provider::Muse` session that no lane owns. `SideState` stays
    /// default for such sessions: nothing on the provider lane reports
    /// context usage, queue rows or cursors into it.
    ///
    /// One-writer rule: a session is folded either through [`MuseFold::apply`]
    /// (muse lane) or through here (provider lane), never both. The session
    /// view owns its lane at construction and refuses the other lane's
    /// events, so the two entry points can never both drive one session.
    pub fn apply_deltas(&mut self, session_id: &str, deltas: Vec<Delta>) -> Vec<Delta> {
        let Some(folded) = self.sessions.get_mut(session_id) else {
            eprintln!("muse-adapter: apply_deltas refused: unknown session {session_id}");
            return Vec::new();
        };
        for delta in deltas {
            if let Delta::TurnRemoved { turn_id } = &delta {
                folded.forget_turn(turn_id);
            }
            folded.builder.push(delta);
        }
        folded.builder.take()
    }

    /// Set a provider-lane session's approval mode: what its adapter
    /// reports (`ProviderEvent::ApprovalModeChanged`), the one writer of
    /// the chip on that lane. `false` for a session this fold never saw,
    /// or a mode it already holds.
    pub fn set_session_mode(&mut self, session_id: &str, mode: PermissionMode) -> bool {
        let Some(folded) = self.sessions.get_mut(session_id) else { return false };
        std::mem::replace(&mut folded.builder.header_mut().mode, mode) != mode
    }

    /// The turns `session_id` is running — started, not yet completed —
    /// oldest first. Empty for a session this fold never saw.
    pub fn running_turns(&self, session_id: &str) -> Vec<String> {
        self.sessions.get(session_id).map(|folded| folded.running.clone()).unwrap_or_default()
    }

    /// The child is gone: every approval card of `session_id` still
    /// `Pending` settles cancelled ("Not run — turn stopped": nobody will
    /// ever answer it, and nobody refused it). The deltas, already applied.
    pub fn cancel_pending_approvals(&mut self, session_id: &str) -> Vec<Delta> {
        self.last_touched = Some(session_id.to_owned());
        self.sessions.get_mut(session_id).map(Folded::cancel_pending_approvals).unwrap_or_default()
    }

    /// Record what a command was submitted with, so a later `turn/retracted` or
    /// `turn/unqueued` can hand the prompt back to the composer.
    ///
    /// The wire cannot supply this: both events name the submission only by its
    /// `commandId`, and the text never comes back. The app calls this the moment
    /// it sends a `turn/start` or `turn/steer`.
    pub fn record_command(&mut self, session_id: &str, command_id: &str, text: &str) {
        self.folded(session_id).remember_command(command_id, text);
    }

    /// Record that a `turn/start` was **queued** rather than started.
    ///
    /// This comes from the ack (`disposition: "queued"`), not from a view event,
    /// so it is the app's job to hand it over. Removal is never optimistic: the
    /// row leaves the strip only when `turn/started` or `turn/unqueued` says so.
    pub fn record_queued(
        &mut self,
        session_id: &str,
        turn_id: &str,
        command_id: &str,
        text: &str,
    ) {
        let folded = self.folded(session_id);
        folded.remember_command(command_id, text);
        if folded.side.queued_turn(turn_id).is_none() {
            folded.side.queued.push(QueuedTurn {
                turn_id: turn_id.to_owned(),
                command_id: command_id.to_owned(),
            });
        }
    }

    /// Take the prompt a retraction or an unqueue handed back, clearing it.
    pub fn take_restored_prompt(&mut self, session_id: &str) -> Option<String> {
        self.sessions.get_mut(session_id)?.side.restored_prompt.take()
    }

    /// Append a block the **client** authored, in a turn of its own.
    ///
    /// The one block Baaz writes itself is the plan card: MSP has no plan
    /// mode, so the proposal is derived from the reply's text (spec §3.1) and
    /// has to enter the transcript from this side. `id` is the turn's id, so a
    /// later [`MuseFold::replace_client_block`] can find it again.
    pub fn append_client_block(&mut self, session_id: &str, id: &str, block: Block) -> Vec<Delta> {
        let folded = self.folded(session_id);
        folded.break_groups();
        folded.builder.open_turn(id, None);
        folded.builder.add(id, None, block);
        folded.builder.take()
    }

    /// Replace the first block of a client-authored turn.
    pub fn replace_client_block(&mut self, session_id: &str, id: &str, block: Block) -> Vec<Delta> {
        let folded = self.folded(session_id);
        folded.break_groups();
        folded.update_at(id, 0, block);
        folded.builder.take()
    }

    /// Settle an approval card from a **losing** `approval/decide`.
    ///
    /// `approvalAlreadyResolved` carries the winning resolution in its error
    /// data, and `approvalNotFound` carries nothing at all. Both mean the card
    /// on screen is a lie, and neither will be followed by an
    /// `approval/resolved` the client has not already missed — so this is the
    /// one path where a resolution enters the fold from the command plane
    /// rather than from the view stream.
    pub fn resolve_approval(
        &mut self,
        session_id: &str,
        approval_id: &str,
        resolution: Option<msp::ApprovalResolutionSummary>,
    ) -> Vec<Delta> {
        let folded = self.folded(session_id);
        let request = folded.side.pending_approvals.remove(approval_id);
        if folded.builder.block(&approval_key(approval_id)).is_none() {
            return Vec::new();
        }
        let Some(request) = request else { return Vec::new() };
        let (state, by) = match &resolution {
            Some(resolution) => {
                let by = match resolution.resolved_by.as_str() {
                    "user" => Some(ResolvedBy::User),
                    "policy" => Some(ResolvedBy::Policy),
                    "llmJudge" => Some(ResolvedBy::LlmJudge),
                    _ => None,
                };
                let allowed = resolution.decision.starts_with("approved");
                let rule = request.subject.command.clone().unwrap_or_else(|| resolution.decision.clone());
                (approval_state(by, allowed, rule), by)
            }
            // `approvalNotFound`: the server has forgotten it and will never say
            // how it ended. "Denied" would be a guess that blames the person;
            // the honest card is the quiet cancelled one with nobody's name
            // on it.
            None => (ApprovalState::Cancelled { reason: Some(MUSE_WITHDREW.to_owned()) }, None),
        };
        folded.builder.approval_resolved_as(approval_id, approval_block(&request, state, by, None));
        folded.builder.take()
    }

    /// Keep `session_id` folded however many other sessions pass through,
    /// until [`MuseFold::unpin`].
    pub fn pin(&mut self, session_id: &str) {
        self.pinned.insert(session_id.to_owned());
    }

    /// Let `session_id` be evicted again, oldest first, like any other.
    pub fn unpin(&mut self, session_id: &str) {
        self.pinned.remove(session_id);
        if let Some(touched) = self.recent.last().cloned() {
            self.touch(&touched);
        }
    }

    /// Forget a session's folded state: its view is closed and nothing will
    /// ask for its transcript again (finding `performance-16`).
    ///
    /// Idempotent, and safe to call for a session this fold never saw.
    pub fn close_session(&mut self, session_id: &str) {
        self.sessions.remove(session_id);
        self.recent.retain(|id| id != session_id);
        if self.last_touched.as_deref() == Some(session_id) {
            self.last_touched = None;
        }
    }

    /// Note a session as the most recently touched and evict past
    /// [`SESSION_CACHE_LIMIT`].
    fn touch(&mut self, session_id: &str) {
        if self.recent.last().map(String::as_str) != Some(session_id) {
            self.recent.retain(|id| id != session_id);
            self.recent.push(session_id.to_owned());
        }
        while self.recent.len() > SESSION_CACHE_LIMIT + self.pinned.len() {
            let Some(at) = self.recent.iter().position(|id| !self.pinned.contains(id)) else { break };
            let oldest = self.recent.remove(at);
            self.sessions.remove(&oldest);
        }
    }

    fn folded(&mut self, session_id: &str) -> &mut Folded {
        self.last_touched = Some(session_id.to_owned());
        self.touch(session_id);
        self.sessions
            .entry(session_id.to_owned())
            .or_insert_with(|| Folded::new(session_id))
    }

    fn notification(
        &mut self,
        method: &str,
        params: &Value,
        cursor: Option<String>,
        session_id: Option<String>,
    ) -> Vec<Delta> {
        // `session/started` is the one notification whose session id lives
        // inside the `session` object rather than at the top level.
        let session_id = session_id.or_else(|| {
            params.get("session").and_then(|s| s.get("sessionId")).and_then(Value::as_str).map(str::to_owned)
        });
        let Some(session_id) = session_id else {
            return Vec::new();
        };
        self.last_touched = Some(session_id.clone());
        self.touch(&session_id);
        let folded = self.sessions.entry(session_id.clone()).or_insert_with(|| Folded::new(&session_id));
        if let Some(cursor) = cursor {
            folded.side.last_cursor = cursor;
        }
        folded.notification(method, params);
        folded.builder.take()
    }
}

impl Folded {
    fn new(session_id: &str) -> Self {
        Self::new_with_provider(session_id, Provider::Muse, String::new(), String::new())
    }

    fn new_with_provider(session_id: &str, provider: Provider, model: String, cwd: String) -> Self {
        let mut session = Session::new(session_id, provider, model, cwd);
        session.mode = PermissionMode::OnRequest;
        Self {
            builder: TranscriptBuilder::with_session(session).landed_only(),
            side: SideState::default(),
            revisions: HashMap::new(),
            turn_stamps: HashMap::new(),
            reasoning_first: HashMap::new(),
            user_text: HashMap::new(),
            command_order: Vec::new(),
            user_turns: HashMap::new(),
            usage: HashMap::new(),
            seen_requests: HashMap::new(),
            gated: HashMap::new(),
            awaiting_reason: HashMap::new(),
            stored_outputs: HashMap::new(),
            stored_gen: 0,
            item_reasons: HashMap::new(),
            group_gen: 0,
            open_groups: HashMap::new(),
            running: Vec::new(),
            returned: HashMap::new(),
            marker_seq: 0,
            mode_seen: false,
        }
    }

    /// The session header (id, model, cwd, mode, branch).
    fn header(&self) -> &Session {
        self.builder.session()
    }

    /// A turn left the transcript: forget what was kept about it.
    fn forget_turn(&mut self, turn_id: &str) {
        self.turn_stamps.remove(turn_id);
        self.open_groups.remove(turn_id);
    }

    /// Remember what a command was sent with, evicting past
    /// [`COMMAND_TEXT_CAP`] so the map stays bounded.
    fn remember_command(&mut self, command_id: &str, text: &str) {
        if self.side.command_text.insert(command_id.to_owned(), text.to_owned()).is_none() {
            self.command_order.push(command_id.to_owned());
        }
        while self.command_order.len() > COMMAND_TEXT_CAP {
            // A submission still on the queue strip keeps its text whatever
            // the cap says: the strip renders it, and Edit hands it back.
            let Some(at) = self
                .command_order
                .iter()
                .position(|id| !self.side.queued.iter().any(|q| &q.command_id == id))
            else {
                break;
            };
            let oldest = self.command_order.remove(at);
            self.side.command_text.remove(&oldest);
        }
    }

    /// Forget a command's text: its submission is gone from the transcript
    /// and nothing can ask what it said any more.
    fn forget_command(&mut self, command_id: &str) {
        if self.side.command_text.remove(command_id).is_some() {
            self.command_order.retain(|held| held != command_id);
        }
    }

    fn notification(&mut self, method: &str, params: &Value) {
        // Where this event sits in the session's own log. It is what orders the
        // blocks the event adds, rather than the order the events arrived in
        // (finding F3): the builder inserts by it. An event with no sequence
        // (a synthesised marker, a `session/*` fact) belongs after everything
        // already filed.
        //
        // # Why blocks are not plainly appended
        //
        // The same turn arrives two ways. Live, an item announces itself with
        // `item/started` the moment it begins, so a shell tool call that then
        // raises an approval is already in the transcript when the approval
        // lands: tool card, then approval card. Backfilled, `view/page` serves
        // no `item/started` at all — the tool call only appears at its
        // `item/completed`, which the log records *after* the approval it was
        // waiting on. Appending in arrival order therefore reverses the two,
        // and a session read a second time no longer says what it said the
        // first time. Both events carry the item's own
        // `sourceRange.first.sequence`, so the log's order is knowable from
        // either path, and it is the order used.
        self.builder.set_order(
            params
                .get("sourceRange")
                .and_then(|range| range.get("first"))
                .and_then(|first| first.get("sequence"))
                .and_then(Value::as_u64),
        );
        match method {
            "session/started" => self.session_started(params),
            "session/branchChanged" => self.branch_changed(params),
            "session/approvalModeChanged" => self.approval_mode_changed(params),
            "session/permissionProfileChanged" => self.permission_profile_changed(params),
            "session/modelChanged" => self.model_changed(params),
            "session/modelRouteUnserved" => self.model_route_unserved(params),
            "session/contextUsage" => self.context_usage(params),
            "session/tokenUsage" => self.token_usage(params),
            "session/todoListChanged" => self.todo_changed(params),
            "session/goalChanged" => self.goal_changed(params),
            "turn/started" => self.turn_started(params),
            "turn/completed" => self.turn_completed(params),
            "turn/retracted" => self.turn_retracted(params),
            "turn/unqueued" => self.turn_unqueued(params),
            "turn/retryScheduled" => self.turn_retry_scheduled(params),
            "item/started" | "item/updated" | "item/completed" => {
                self.item(params, method == "item/completed")
            }
            "item/delta" => self.item_delta(params),
            "approval/requested" => self.approval_requested(params),
            "approval/updated" => self.approval_updated(params),
            "approval/resolved" => self.approval_resolved(params),
            "userInput/requested" => self.user_input_requested(params),
            "userInput/settled" => self.user_input_settled(params),
            "view/gap" => self.view_gap(params),
            crate::client::GAP_ABORTED => self.gap_aborted(params),
            crate::client::PROTOCOL_ERROR => self.protocol_error(params),
            _ => {
                // An unhandled method is the same kind of blind spot as a
                // decode failure: the fold produced nothing and nothing said
                // so (finding `client-adapter-3`).
                self.side.decode_failures += 1;
            }
        }
    }

    // ------------------------------------------------------------ session facts

    fn session_started(&mut self, params: &Value) {
        let Some(Ok(session)) = params.get("session").map(msp::Session::deserialize) else {
            self.side.decode_failures += 1;
            return;
        };
        let header = self.builder.header_mut();
        header.model = session.model_id.clone().unwrap_or_default();
        header.cwd = session.workspace_root.clone().unwrap_or_default();
        if let Some(profile) = session.permission_state.as_ref().and_then(|state| state.profile_id.clone()) {
            self.side.permission_profile = Some(profile);
        }
        if let Some(mode) = &session.approval_mode {
            self.side.approval_mode = mode.mode.clone();
            header.mode = self.side.chip_mode();
            self.mode_seen = true;
        }
        if let Some(fork) = &session.forked_from {
            self.marker_turn(MarkerKind::ForkedFrom, format!("Forked from {}", fork.session_id));
        }
    }

    fn branch_changed(&mut self, params: &Value) {
        // `branch: null` is a detached-HEAD observation — a fact, not "unchanged".
        let header = self.builder.header_mut();
        header.branch = params.get("branch").and_then(Value::as_str).map(str::to_owned);
        if let Some(root) = params.get("workspaceRoot").and_then(Value::as_str) {
            if header.cwd.is_empty() {
                header.cwd = root.to_owned();
            }
        }
    }

    fn approval_mode_changed(&mut self, params: &Value) {
        let Some(Ok(mode)) = params.get("mode").map(ApprovalMode::deserialize) else {
            self.side.decode_failures += 1;
            return;
        };
        self.side.approval_mode = mode;
        self.chip_mode_moved();
    }

    /// The sandbox profile moved: Read-only and Ask differ only by it.
    fn permission_profile_changed(&mut self, params: &Value) {
        let Some(profile) = params.get("profileId").and_then(Value::as_str) else {
            self.side.decode_failures += 1;
            return;
        };
        self.side.permission_profile = Some(profile.to_owned());
        if self.mode_seen {
            self.chip_mode_moved();
        }
    }

    /// The chip follows the approval mode and the profile together.
    fn chip_mode_moved(&mut self) {
        let mode = self.side.chip_mode();
        let first = !std::mem::replace(&mut self.mode_seen, true);
        let unchanged = std::mem::replace(&mut self.builder.header_mut().mode, mode) == mode;
        // A mode change that changed nothing is not a change; and the first
        // observation is the session announcing what it already is, which is
        // only worth a row when it is *not* the default — then it is a fact
        // about this session rather than about every session. A draft has no
        // row at all (docs/90 11.8, F-121): its chip says the mode, and a
        // transcript starts with the person's words.
        let draft = self.builder.session().turns.is_empty();
        if unchanged || draft || (first && mode == PermissionMode::default()) {
            return;
        }
        self.marker_turn(
            MarkerKind::PermissionModeChanged { mode },
            format!("Approval mode · {}", mode.label()),
        )
    }

    /// The model a turn ran on, for its ledger row (docs/90 9.5, F-041):
    /// the session's model, else the effective selection Muse last
    /// announced. Empty only when Muse named neither (its default, never
    /// stated): the usage page words that as the provider's default.
    fn ran_model(&self) -> String {
        let header = &self.header().model;
        if !header.is_empty() {
            return header.clone();
        }
        self.side.model.as_ref().map(|model| model.model_id.clone()).unwrap_or_default()
    }

    fn model_changed(&mut self, params: &Value) {
        if let Some(model_id) = params.get("modelId").and_then(Value::as_str) {
            self.builder.header_mut().model = model_id.to_owned();
        }
        self.side.model = msp::EffectiveModel::deserialize(params).ok();
    }

    /// Disclosure only (finding `client-adapter-12`): an accepted
    /// `login.credential_update` installed a provider that cannot serve the
    /// session's standing model route. No `Delta` exists for it — the
    /// standing selection does not change — so it is folded into side state
    /// as a marker instead of falling through the untyped-method catch-all.
    fn model_route_unserved(&mut self, params: &Value) {
        self.side.model_route_unserved =
            msp::SessionModelRouteUnservedParams::deserialize(params).ok();
    }

    fn context_usage(&mut self, params: &Value) {
        self.side.context = msp::ContextUsage::deserialize(params).ok();
    }

    fn token_usage(&mut self, params: &Value) {
        if let Some(cumulative) = params.get("cumulative") {
            if let Ok(cumulative) = msp::CumulativeTokenUsage::deserialize(cumulative) {
                self.side.cumulative = cumulative;
            }
        }
        self.side.calls_tools = params.get("finishReason").and_then(Value::as_str) == Some("tool_calls");
        let Some(turn_id) = params.get("turnId").and_then(Value::as_str) else { return };
        let entry = self.usage.entry(turn_id.to_owned()).or_default();
        entry.prompt += params.get("promptTokens").and_then(Value::as_u64).unwrap_or(0);
        let usage = params.get("usage");
        entry.output += usage
            .and_then(|u| u.get("outputTokens"))
            .and_then(Value::as_u64)
            .unwrap_or(0);
        entry.reasoning += usage
            .and_then(|u| u.get("reasoningTokens"))
            .and_then(Value::as_u64)
            .unwrap_or(0);
        merge_optional_counter(
            &mut entry.cache_read_tokens,
            usage.and_then(|u| u.get("cacheReadTokens")).and_then(Value::as_u64),
        );
        merge_optional_counter(
            &mut entry.cache_write_tokens,
            usage.and_then(|u| u.get("cacheWriteTokens")).and_then(Value::as_u64),
        );
        entry.cached_tokens +=
            usage.and_then(|u| u.get("cachedTokens")).and_then(Value::as_u64).unwrap_or(0);
        if let Some(model_id) = params.get("modelId").and_then(Value::as_str) {
            let header = self.builder.header_mut();
            if header.model.is_empty() {
                header.model = model_id.to_owned();
            }
        }
    }

    fn todo_changed(&mut self, params: &Value) {
        // Replace the whole list every event; an empty `items` is a cleared
        // list, not a no-op.
        self.break_groups();
        let items: Vec<msp::TodoItem> = params
            .get("items")
            .and_then(|v| Vec::<msp::TodoItem>::deserialize(v).ok())
            .unwrap_or_default();
        self.set_todo(
            items
                .iter()
                .map(|item| TodoItem {
                    label: item.text.clone(),
                    state: todo_state(&item.status),
                    elapsed_ms: None,
                })
                .collect(),
        )
    }

    fn goal_changed(&mut self, params: &Value) {
        self.break_groups();
        let goal: Option<msp::Goal> =
            params.get("goal").and_then(|v| msp::Goal::deserialize(v).ok());
        self.side.goal = goal.clone();
        let Some(goal) = goal else {
            // An explicit `null` clears the goal; `null` never means unchanged.
            self.builder.remove(GOAL_KEY);
            return;
        };
        let block = Block::Goal {
            objective: goal.objective.clone(),
            status: goal.status.clone(),
            percent_complete: Some(goal.percent_complete as f32),
            current_work: goal.current_work.clone(),
            next_work: goal.next_work.clone(),
        };
        if !self.update_key(GOAL_KEY, block.clone()) {
            let id = format!("goal:{}", self.header().id);
            self.builder.open_turn(&id, None);
            self.builder.add(&id, Some(GOAL_KEY), block);
        }
    }

    // -------------------------------------------------------------------- turns

    fn turn_started(&mut self, params: &Value) {
        // A queued turn leaves the strip at its launch boundary, and this is
        // that boundary. `turn/started` never fires for a steer.
        if let Some(turn_id) = params.get("turnId").and_then(Value::as_str) {
            self.side.queued.retain(|queued| queued.turn_id != turn_id);
            if !self.running.iter().any(|running| running == turn_id) {
                self.running.push(turn_id.to_owned());
            }
        }
        // The assistant turn itself is created lazily by its first block: the
        // `userMessage` item — which is its own turn in `aui_protocol` — arrives
        // *after* `turn/started`, and the transcript must read in that order.
    }

    fn turn_completed(&mut self, params: &Value) {
        let Some(turn_id) = params.get("turnId").and_then(Value::as_str).map(str::to_owned) else { return };
        self.running.retain(|running| *running != turn_id);
        let terminal = params.get("terminal").and_then(Value::as_str).unwrap_or("completed");

        if terminal == "failed" {
            let error = params.get("error");
            // The wire's `kind` is a log token and its `reason` is a code; both
            // go through one table (`failure.rs`) so the card reads as words.
            // The raw code is not printed; it stays on the wire record.
            let kind =
                error.and_then(|e| e.get("kind")).and_then(Value::as_str).unwrap_or("modelError");
            let message =
                error.and_then(|e| e.get("message")).and_then(Value::as_str).unwrap_or_default();
            let reason = params.get("reason").and_then(Value::as_str);
            let crate::fold::failure::Failure { title, detail } =
                crate::fold::failure::humanize(kind, message, reason);
            let retryable =
                error.and_then(|e| e.get("retryable")).and_then(Value::as_bool).unwrap_or(false);
            // The quit that orphaned this turn is already told, and this
            // failure says nothing more (below).
            let told = detail == crate::fold::failure::NO_DETAIL && self.builder.block(&orphan_key(&turn_id)).is_some();
            if !told {
                self.builder.open_turn(&turn_id, None);
                // The row a turn ends on goes last whatever the log says: a reply
                // that only ever streamed has no log order (docs/90 11.9, F-146).
                self.builder.set_order(None);
                self.builder.add(&turn_id, Some(&error_key(&turn_id)), Block::Error { title, detail, retryable });
            }
        } else if terminal == "cancelled" {
            let reason = params.get("reason").and_then(Value::as_str).unwrap_or("Turn cancelled");
            self.builder.open_turn(&turn_id, None);
            let marker = Block::Marker { kind: MarkerKind::TurnCancelled, text: cancellation_text(reason) };
            self.builder.set_order(None);
            let orphaned = reason.starts_with("resume_reconcile:orphaned");
            // docs/90 11.8 (F-121): the turn a quit cut off ends twice — the
            // model call that failed with nothing to say as Muse went down,
            // then the resume's word that the turn was orphaned. The quit is
            // the person's own act, so that second row alone says it.
            let empty_failure = matches!(self.builder.block(&error_key(&turn_id)), Some(Block::Error { detail, .. }) if detail == crate::fold::failure::NO_DETAIL);
            if orphaned && empty_failure {
                self.builder.update(&error_key(&turn_id), marker);
            } else if orphaned && self.builder.block(&orphan_key(&turn_id)).is_some() {
                // Told already: a reconnect to a Muse that went down says it
                // once live and once in the replay (F-367).
            } else {
                self.builder.add(&turn_id, orphaned.then(|| orphan_key(&turn_id)).as_deref(), marker);
            }
        }

        // The retry schedule, if any, is over once the turn reaches a terminal.
        self.side.retry = None;

        if !self.builder.has_turn(&turn_id) {
            return;
        }
        self.settle_open_blocks(&turn_id, terminal);
        let usage = self.usage.get(&turn_id).copied().unwrap_or_default();
        let meta = TurnMeta {
            model: self.ran_model(),
            duration_ms: params.get("durationMs").and_then(Value::as_u64).unwrap_or(0),
            tokens_in: usage.prompt,
            tokens_out: usage.output,
            reasoning_tokens: usage.reasoning,
            cache_read_tokens: usage.cache_read_tokens,
            cache_write_tokens: usage.cache_write_tokens,
            cached_tokens: usage.cached_tokens,
            // Every live catalog row reported `cost: null`, so cost stays
            // client-side view math and is 0.0 until a catalog supplies one.
            cost_usd: 0.0,
        };
        // The running total existed to be read here, once: nothing after a
        // turn's terminal asks what it cost (finding `client-adapter-6`).
        self.usage.remove(&turn_id);
        self.builder.finish_turn(&turn_id, meta);
    }

    /// A turn's terminal settles the cards it left open.
    ///
    /// The wire can end a turn with a tool call still `inProgress`: a shell
    /// Muse keeps as a live session is only closed by a later turn's
    /// `bash_input` (seen 30 minutes after the fact), and until then the
    /// card spun and its approval read "Running" under a finished reply
    ///. Nothing here is optimistic —
    /// the turn's terminal is the server's word that no more work runs in
    /// it — so a still-running call becomes done on a completed turn and
    /// cancelled on a cancelled or failed one, and an approval still
    /// "approving" settles allowed on a completed turn and failed-marked
    /// (nonzero exit) on any other terminal — never `Approving` forever
    /// when the turn fails or is cancelled. A question nobody answered
    /// settles as not answered (docs/90 11.9, F-146).
    fn settle_open_blocks(&mut self, turn_id: &str, terminal: &str) {
        self.settle_open_questions(Some(turn_id));
        let settled_status = if terminal == "completed" { ToolStatus::Success } else { ToolStatus::Cancelled };
        for (id, status) in self.builder.settle_turn_tools(
            turn_id, transcript_core::builder::OpenTools::PendingAndRunning, settled_status, |_, body| has_printed(body),
        ) {
            self.note_returned(&id, status);
        }
        let Some(turn) = self.header().turn(turn_id) else { return };
        let approvals: Vec<_> = turn.blocks().iter().enumerate()
            .filter(|(_, block)| matches!(block, Block::Approval { state: ApprovalState::Approving, .. }))
            .map(|(index, block)| (index, block.clone())).collect();
        for (index, mut block) in approvals {
            if let Block::Approval { state, .. } = &mut block {
                // When an approved call has no exit on the wire the turn's
                // terminal is its only outcome. A stop is never a denial.
                *state = if terminal == "cancelled" {
                    ApprovalState::Cancelled { reason: Some(TURN_STOPPED.to_owned()) }
                } else {
                    ApprovalState::AllowedOnce { exit_code: i32::from(terminal != "completed"), duration_ms: 0 }
                };
            }
            self.update_at(turn_id, index, block);
        }
    }

    fn note_returned(&mut self, item_id: &str, status: ToolStatus) {
        let status = match status {
            ToolStatus::Success => msp::ItemStatus::Completed,
            ToolStatus::Error => msp::ItemStatus::Failed,
            _ => msp::ItemStatus::Cancelled,
        };
        self.returned.insert(item_id.to_owned(), status);
    }

    /// docs/90 11.4 (F-015, F-108): the agent spoke again — a new thinking
    /// trace or message filed under `key` — so every command above it has
    /// given it its result: one the server still holds open is done, and an
    /// allowed card still "Allowed, running…" was allowed. Other calls keep their
    /// own word (a sub-agent really can work on beside its parent).
    fn settle_returned_calls(&mut self, turn_id: &str, key: &str) {
        let open = |call: &ToolCall| {
            call.kind == ToolKind::Shell && matches!(call.status, ToolStatus::Pending | ToolStatus::Running)
        };
        let Some(turn) = self.header().turn(turn_id) else { return };
        let at = match self.builder.block(key) {
            Some(spoken) => turn.blocks().iter().position(|block| std::ptr::eq(block, spoken)),
            None => None,
        };
        let Some(at) = at else { return };
        let settled: Vec<(usize, Block)> = turn.blocks()[..at]
            .iter()
            .enumerate()
            .filter(|(_, block)| match block {
                Block::ToolCall { .. } => block.as_tool_call().is_some_and(|call| open(&call)),
                Block::ToolGroup { calls, .. } => calls.iter().any(open),
                Block::Approval { state, .. } => *state == ApprovalState::Approving,
                _ => false,
            })
            .map(|(index, block)| (index, block.clone()))
            .collect();
        for (index, block) in settled {
            let settle = |this: &mut Self, call: &mut ToolCall| {
                call.status = ToolStatus::Success;
                call.verb = Verbs::retense(&call.kind, &call.verb, ToolStatus::Success);
                settle_body(&mut call.body);
                this.note_returned(&call.id, ToolStatus::Success);
            };
            let block = match block {
                Block::ToolGroup { mut calls, .. } => {
                    for call in calls.iter_mut().filter(|call| open(call)) {
                        settle(self, call);
                    }
                    group_block(calls)
                }
                mut card @ Block::Approval { .. } => {
                    if let Block::Approval { state, .. } = &mut card {
                        *state = ApprovalState::AllowedOnce { exit_code: 0, duration_ms: 0 };
                    }
                    card
                }
                other => match other.as_tool_call() {
                    Some(mut call) => {
                        settle(self, &mut call);
                        Block::tool_call(call)
                    }
                    None => other,
                },
            };
            self.update_at(turn_id, index, block);
        }
    }

    /// Every question still waiting — of `turn_id`, or of the whole session —
    /// settles as not answered: its turn is over.
    fn settle_open_questions(&mut self, turn_id: Option<&str>) {
        let waiting: Vec<String> = self
            .side
            .pending_inputs
            .iter()
            .filter(|(_, request)| turn_id.is_none_or(|turn| request.turn_id == turn))
            .map(|(id, _)| id.clone())
            .collect();
        for id in waiting {
            let Some(request) = self.side.pending_inputs.remove(&id) else { continue };
            for (index, question) in request.questions.iter().enumerate() {
                self.builder.question_answered(&input_id(&id, index), question_block(&request, question, Some(not_answered())));
            }
        }
    }

    /// See [`MuseFold::cancel_pending_approvals`].
    fn cancel_pending_approvals(&mut self) -> Vec<Delta> {
        self.settle_open_questions(None);
        self.builder.abandon_approvals(|_| ApprovalState::Cancelled { reason: Some(TURN_STOPPED.to_owned()) });
        self.builder.take()
    }

    fn turn_retracted(&mut self, params: &Value) {
        if let Some(turn_id) = params.get("turnId").and_then(Value::as_str) {
            let was_running = self.running.iter().any(|running| running == turn_id);
            self.running.retain(|running| running != turn_id);
            // docs/90 7.1 (F-014): Muse retracts the running turn while
            // nothing has *committed*, and a reply still streaming has not.
            // What already arrived is never thrown away: the turn keeps it
            // and ends on the one "Stopped" row, and the prompt stays sent.
            let spoke = matches!(self.header().turn(turn_id), Some(Turn::Assistant { blocks, .. }) if !blocks.is_empty());
            if was_running && spoke {
                let turn_id = turn_id.to_owned();
                if let Some(command_id) = params.get("commandId").and_then(Value::as_str) {
                    self.forget_command(command_id);
                }
                let marker = Block::Marker { kind: MarkerKind::TurnCancelled, text: provider::facts::STOPPED_TEXT.to_owned() };
                self.builder.set_order(None);
                self.builder.add(&turn_id, None, marker);
                self.settle_open_blocks(&turn_id, "cancelled");
                self.usage.remove(&turn_id);
                let meta = TurnMeta { model: self.header().model.clone(), ..TurnMeta::default() };
                self.builder.finish_turn(&turn_id, meta);
                return;
            }
        }
        self.restore_and_remove(params);
        self.marker_turn(MarkerKind::TurnRetracted, "Prompt retracted".to_owned());
    }

    fn turn_unqueued(&mut self, params: &Value) {
        if let Some(turn_id) = params.get("turnId").and_then(Value::as_str) {
            self.side.queued.retain(|q| q.turn_id != turn_id);
            self.running.retain(|running| running != turn_id);
        }
        self.restore_and_remove(params)
    }

    /// Both `turn/retracted` and `turn/unqueued` identify the submission by its
    /// `commandId`, hand the prompt back, and take the turn out of the
    /// transcript.
    fn restore_and_remove(&mut self, params: &Value) {
        if let Some(command_id) = params.get("commandId").and_then(Value::as_str).map(str::to_owned)
        {
            if let Some(text) = self.side.command_text.get(&command_id) {
                self.side.restored_prompt = Some(text.clone());
            }
            // The submission is leaving the transcript, and the prompt it
            // carried has just been handed back: nothing will ask for it
            // again (finding `client-adapter-6`).
            self.forget_command(&command_id);
        }
        let Some(turn_id) = params.get("turnId").and_then(Value::as_str).map(str::to_owned) else { return };
        // The user turn is keyed on the `userMessage` item id, so it is found
        // through the MSP turn it belongs to.
        let user_turns: Vec<String> = self
            .user_turns
            .iter()
            .filter(|(_, owner)| owner.as_str() == turn_id)
            .map(|(id, _)| id.clone())
            .collect();
        for id in user_turns {
            self.user_turns.remove(&id);
            self.remove_turn(&id);
        }
        self.remove_turn(&turn_id);
    }

    fn turn_retry_scheduled(&mut self, params: &Value) {
        let retry: Option<msp::TurnRetryScheduledParams> =
            msp::TurnRetryScheduledParams::deserialize(params).ok();
        self.side.retry = retry;
        // A scheduled retry is a **live** fact, not a transcript row: it is the
        // countdown above the composer, and the turn's own terminal replaces it.
        // Drawing a marker as well would leave a permanent "retrying in 4s" in
        // the history for something that finished a minute ago.
    }

    fn view_gap(&mut self, params: &Value) {
        let next = params.get("next").and_then(Value::as_str).unwrap_or_default();
        self.marker_turn(
            MarkerKind::ViewGap,
            format!("Some events were missed while disconnected; backfilling to {next}"),
        )
    }

    /// The backfill a `view/gap` promised gave up (finding `client-adapter-7`).
    ///
    /// The gap row above already said events were missed and named the cursor
    /// it was filling to; this is the row that withdraws the promise, so the
    /// reader is not left believing a hole was closed when it was not.
    fn gap_aborted(&mut self, params: &Value) {
        let reason = params.get("reason").and_then(Value::as_str).unwrap_or("the backfill stopped");
        self.marker_turn(MarkerKind::ViewGap, format!("{GAP_ABORT_PREFIX}{reason}"))
    }

    /// A wire fault the transport could not attribute to a request
    /// (finding `client-adapter-4`).
    ///
    /// `read_loop` synthesises `client/protocolError` for an unframable line,
    /// an id-less error frame and a response with no waiter. All three used to
    /// fall into the untyped-method catch-all and vanish. They are errors
    /// about the connection rather than about a turn, so they land as an
    /// error card in a turn of their own rather than inside whatever reply
    /// happened to be last.
    fn protocol_error(&mut self, params: &Value) {
        let message = params
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("the server sent something this client could not read");
        self.marker_seq += 1;
        let id = format!("protocol-error:{}:{}", self.header().id, self.marker_seq);
        self.builder.open_turn(&id, None);
        let card = Block::Error { title: "Protocol error".to_owned(), detail: message.to_owned(), retryable: false };
        self.builder.add(&id, None, card);
    }

    // -------------------------------------------------------------------- items

    fn item(&mut self, params: &Value, terminal: bool) {
        let Some(Ok(item)) = params.get("item").map(msp::Item::deserialize) else {
            self.side.decode_failures += 1;
            return;
        };
        // Apply rule: replace iff the revision is higher.
        let previous = self.revisions.get(&item.item_id).copied();
        if previous.is_some_and(|previous| item.revision <= previous) {
            return;
        }
        self.revisions.insert(item.item_id.clone(), item.revision);

        // F11: record the refusal before the item is drawn, so an approval this
        // stream resolves *later* can read it, and correct the card afterwards
        // for the stream that resolved it earlier.
        self.note_denial_reason(&item);
        match item.kind {
            msp::ItemKind::UserMessage => self.user_message(&item, previous.is_some()),
            _ => self.assistant_item(&item, terminal),
        }
        self.fill_policy_reason(&item);
        self.settle_approved_item(&item, terminal);
    }

    /// Settle the approval that gated one item, per tool rather than per
    /// turn: an approved card leaves `Approving` when its own command
    /// starts (a non-terminal revision settles it allowed) and records
    /// the outcome when it finishes — a failed command settles allowed
    /// with a nonzero exit, a cancelled one settles cancelled ("Not run —
    /// turn stopped": the person approved it, nobody denied it), never stuck
    /// `Approving`. Only `Approving` cards move (plus
    /// refreshing an already-settled card when the terminal revision proves
    /// the run failed): denied, auto-resolved and pending cards are untouched.
    fn settle_approved_item(&mut self, item: &msp::Item, terminal: bool) {
        let Some(approval_id) = item.approval_id.as_deref() else { return };
        let key = approval_key(approval_id);
        let Some(Block::Approval { state, .. }) = self.builder.block(&key) else { return };
        let cancelled = terminal && item.status == msp::ItemStatus::Cancelled;
        let failed = terminal && !cancelled && item.status != msp::ItemStatus::Completed;
        let settled = match state {
            ApprovalState::Approving if cancelled => ApprovalState::Cancelled { reason: Some(TURN_STOPPED.to_owned()) },
            // B12: the gated item's own duration when the wire timed the
            // run, so the settled card reads real elapsed.
            ApprovalState::Approving => {
                ApprovalState::AllowedOnce { exit_code: i32::from(failed), duration_ms: item.duration_ms.unwrap_or(0) }
            }
            ApprovalState::AllowedOnce { exit_code: 0, .. } if failed => {
                ApprovalState::AllowedOnce { exit_code: 1, duration_ms: 0 }
            }
            _ => return,
        };
        self.builder.modify(&key, |card| {
            if let Block::Approval { state, .. } = card {
                *state = settled;
            }
        });
    }

    fn user_message(&mut self, item: &msp::Item, seen: bool) {
        // The presentation text: what the transcript must show.
        let presentation = item
            .display_text
            .clone()
            .or_else(|| item.text.clone())
            .unwrap_or_default();
        // `attachments` is metadata only - the base64 is never echoed back - so
        // the chip carries the media type and nothing else.
        let attachments = || {
            item.attachments
                .iter()
                .flatten()
                .map(|attachment| aui_protocol::Attachment {
                    name: attachment.media_type.clone(),
                    kind: aui_protocol::AttachmentKind::Image,
                    size_bytes: None,
                    meta: None,
                    state: aui_protocol::UploadState::Ready,
                    path: None,
                    quote_of: None,
                })
                .collect::<Vec<_>>()
        };
        if seen {
            // A later revision still re-stamps, so live and backfill agree on
            // the durable stamp - and a revision that brings `displayText`
            // corrects the rendered turn in place (muse sends the model input
            // first and the display text just after) and updates the text a
            // retraction would hand back.
            let changed =
                self.user_text.get(&item.item_id).is_some_and(|rendered| *rendered != presentation);
            if !changed {
                self.stamp_item(&item.item_id, item);
                return;
            }
            if let Some(command_id) = item.command_id.as_ref() {
                self.remember_command(command_id, &presentation);
            }
            if let Some(turn_id) = &item.turn_id {
                self.user_turns.insert(item.item_id.clone(), turn_id.clone());
            }
            let Some(timestamp) = self.header().turn(&item.item_id).map(Turn::timestamp) else { return };
            let turn = Turn::User {
                id: item.item_id.clone(),
                text: presentation.clone(),
                attachments: attachments(),
                mentions: Vec::new(),
                timestamp,
            };
            self.builder.push(Delta::TurnReplaced { turn });
            self.user_text.insert(item.item_id.clone(), presentation);
            self.stamp_item(&item.item_id, item);
            return;
        }
        if let Some(command_id) = item.command_id.as_ref() {
            self.remember_command(command_id, &presentation);
        }
        let turn = Turn::User {
            id: item.item_id.clone(),
            text: presentation.clone(),
            attachments: attachments(),
            mentions: Vec::new(),
            timestamp: None,
        };
        // A user message is a whole turn of its own, keyed on its item id.
        self.builder.push(Delta::TurnStarted { turn });
        self.user_text.insert(item.item_id.clone(), presentation);
        self.stamp_item(&item.item_id, item);
        if let Some(turn_id) = &item.turn_id {
            self.user_turns.insert(item.item_id.clone(), turn_id.clone());
        }
    }

    fn assistant_item(&mut self, item: &msp::Item, terminal: bool) {
        // A `request_user_input` tool call renders as its question card, not as
        // a tool card; the question arrives on `userInput/requested` under the
        // same id.
        if matches!(item.kind, msp::ItemKind::ToolCall)
            && item.tool.as_deref() == Some("request_user_input")
        {
            return;
        }
        // A truncated tool or user-shell output keeps its fetch handle here.
        // `item()` only reaches this far when the revision is newer, so a
        // later revision that drops the flag clears the entry too.
        if matches!(item.kind, msp::ItemKind::ToolCall | msp::ItemKind::UserShell) {
            match (&item.truncated, &item.output_ref) {
                (Some(true), Some(output_ref)) => {
                    self.stored_outputs.insert(item.item_id.clone(), output_ref.clone());
                    self.stored_gen += 1;
                }
                _ => {
                    if self.stored_outputs.remove(&item.item_id).is_some() {
                        self.stored_gen += 1;
                    }
                }
            }
        }
        // A todo tool call renders as the session's todo card, never as a
        // tool card; its `{"ok": …}` result is not shown.
        if matches!(item.kind, msp::ItemKind::ToolCall)
            && todo_entries(item.args.as_deref()).is_some()
        {
            self.break_groups();
            return self.tool_todo(item);
        }
        // B12: first sighting of a reasoning trace, for its thinking
        // elapsed — recorded before the fold so the block carries the
        // span from this revision on.
        if matches!(item.kind, msp::ItemKind::Reasoning) {
            self.note_reasoning_first(item);
        }
        // docs/90 11.4: Muse hands a command's result back with the process
        // still listed as running behind it; for the turn that call is over.
        if !terminal && left_running(item) {
            self.returned.entry(item.item_id.clone()).or_insert(msp::ItemStatus::Completed);
        }
        let held = (!terminal).then(|| self.returned.get(&item.item_id).cloned()).flatten();
        let block = match held {
            Some(status) => self.block_for(&msp::Item { status, ..item.clone() }, true),
            None => self.block_for(item, terminal),
        };
        let Some(block) = block else { return };
        // Decision points and failures end the open run: they never join a
        // group, and nothing after them joins the run from before (D10/D11).
        let groupable = is_groupable(&block) && item.approval_id.is_none();
        if !groupable {
            self.break_groups();
        }
        match self.builder.turn_of(&item_key(&item.item_id)).map(str::to_owned) {
            Some(turn) => {
                // A newer revision of a known item re-stamps its turn, like
                // a first sighting does — the durable stamp wins on both
                // paths.
                self.stamp_item(&turn, item);
                self.update_call(item, block, groupable);
            }
            None => {
                self.add_call(item, block, groupable);
                if matches!(item.kind, msp::ItemKind::AgentMessage | msp::ItemKind::Reasoning) {
                    self.settle_returned_calls(&host_turn_id(item), &item_key(&item.item_id));
                }
            }
        }
    }

    /// File a call the transcript does not show yet: joined to its turn's
    /// open run when it may, else a card of its own (opening a run when it
    /// is groupable).
    fn add_call(&mut self, item: &msp::Item, block: Block, groupable: bool) {
        let turn = self.item_host_turn(item);
        if groupable && self.try_join(&turn, item, &block) {
            return;
        }
        let key = item_key(&item.item_id);
        if self.builder.add(&turn, Some(&key), block) && groupable {
            self.open_groups.insert(turn, OpenGroup { key, gen: self.group_gen });
        }
    }

    /// Close every open tool run: the next groupable call starts a new run.
    ///
    /// Decision-point events call this even when they land in another turn,
    /// because a run must never span a decision (D10/D11 liveness).
    fn break_groups(&mut self) {
        self.group_gen += 1;
    }

    /// Fold a new groupable call into its turn's open run, if there is one.
    ///
    /// Returns `None` when the call stands alone: no open run, the run is no
    /// longer the turn's last block, or the call arrived out of log order
    /// (D6) and belongs where its sequence says rather than at the tail.
    fn try_join(&mut self, turn_id: &str, item: &msp::Item, block: &Block) -> bool {
        let Some(cursor) = self.open_groups.get(turn_id).filter(|cursor| cursor.gen == self.group_gen).cloned()
        else {
            return false;
        };
        if !self.builder.is_last(&cursor.key) {
            self.open_groups.remove(turn_id);
            return false;
        }
        if !self.seq_allows_join(turn_id) {
            return false;
        }
        let Some(call) = block.as_tool_call() else { return false };
        let calls = match self.builder.block(&cursor.key).cloned() {
            Some(Block::ToolGroup { mut calls, .. }) => {
                calls.push(call);
                calls
            }
            Some(previous) if is_groupable(&previous) => {
                let Some(previous) = previous.as_tool_call() else { return false };
                vec![previous, call]
            }
            _ => {
                self.open_groups.remove(turn_id);
                return false;
            }
        };
        self.update_key(&cursor.key, group_block(calls));
        self.builder.file_with(&item_key(&item.item_id), &cursor.key);
        true
    }

    /// Whether a call carried by the event being folded now may join its
    /// turn's open run: only in log order (D6), never ahead of what the log
    /// already filed there.
    fn seq_allows_join(&self, turn_id: &str) -> bool {
        let Some(seq) = self.builder.order() else { return true };
        self.builder.last_order(turn_id).is_none_or(|last| seq >= last)
    }

    /// Re-fold an item the fold has already drawn, usually at its terminal
    /// revision. A grouped member is re-folded inside its group; a member
    /// that stopped being groupable (it failed, or it is now known to await
    /// approval) leaves the group for a card of its own — errors and gated
    /// calls break the run, and a backfill, which only ever sees the terminal
    /// revision, must fold the same (F3).
    fn update_call(&mut self, item: &msp::Item, block: Block, groupable: bool) {
        let key = item_key(&item.item_id);
        match self.builder.block(&key).cloned() {
            Some(Block::ToolGroup { .. }) if !matches!(block, Block::ToolCall { .. }) => {
                self.update_key(&key, block);
            }
            Some(Block::ToolGroup { mut calls, .. }) => {
                let Some(index) = calls.iter().position(|call| call.id == item.item_id) else {
                    return self.relocate_call(item, block, groupable);
                };
                let Some(call) = block.as_tool_call() else {
                    self.update_key(&key, block);
                    return;
                };
                if groupable {
                    calls[index] = call;
                    self.update_key(&key, group_block(calls));
                    return;
                }
                // The card leaving the group is a fresh block, so
                // `update_key`'s retain never sees it: carry the chip the
                // group member drew when the revision omits it.
                let removed = calls.remove(index);
                let block = with_diff_stat(block, removed.diff_stat);
                let rest = if calls.len() == 1 {
                    Block::tool_call(calls.pop().expect("one call left"))
                } else {
                    group_block(calls)
                };
                self.update_key(&key, rest);
                let turn = self.item_host_turn(item);
                self.builder.add(&turn, Some(&key), block);
            }
            // Text, thinking and every other block — a lone card included —
            // re-folds in place; only a grouped call ever moves.
            Some(_) => {
                self.update_key(&key, block);
            }
            None if matches!(block, Block::ToolCall { .. }) => self.relocate_call(item, block, groupable),
            None => {}
        }
    }

    /// The item's key names no card any more: find the card again by id, or
    /// file the call as new. The builder keeps every key it files, so this
    /// path should stay cold.
    ///
    /// The item's own host turn is searched first and the whole transcript
    /// only if that misses (finding `client-adapter-8`). Block ids are unique
    /// across the session, so the narrow search finds the same card the wide
    /// one would; the wide pass remains for a card that somehow sits outside
    /// the turn the item names.
    fn relocate_call(&mut self, item: &msp::Item, block: Block, groupable: bool) {
        let host = host_turn_id(item);
        let turns = &self.header().turns;
        let hit = turns
            .iter()
            .filter(|turn| turn.id() == host)
            .chain(turns.iter().rev())
            .find_map(|turn| find_call(turn.blocks(), &item.item_id).map(|(index, site)| (turn.id().to_owned(), index, site)));
        let Some((turn, index, site)) = hit else { return self.add_call(item, block, groupable) };
        let key = item_key(&item.item_id);
        self.builder.file_at(&key, &turn, index);
        if matches!(site, Site::Grouped) && !groupable {
            self.break_groups();
        }
        match (self.builder.block(&key).cloned(), block.as_tool_call()) {
            (Some(Block::ToolGroup { mut calls, .. }), Some(call)) if matches!(site, Site::Grouped) => {
                if let Some(member) = calls.iter_mut().find(|member| member.id == item.item_id) {
                    *member = call;
                }
                self.update_key(&key, group_block(calls));
            }
            _ => {
                self.update_key(&key, block);
            }
        }
    }

    /// A todo tool call's list becomes the session's todo card (or clears it).
    fn tool_todo(&mut self, item: &msp::Item) {
        let entries = todo_entries(item.args.as_deref()).unwrap_or_default();
        self.set_todo(
            entries
                .into_iter()
                .map(|entry| TodoItem { label: entry.label, state: entry.state, elapsed_ms: None })
                .collect(),
        );
    }

    /// Replace the session's todo card, creating it the first time and
    /// removing it when the list empties: a todo card with nothing in it is
    /// not a todo card.
    fn set_todo(&mut self, items: Vec<TodoItem>) {
        if items.is_empty() {
            self.builder.remove(TODO_KEY);
            return;
        }
        let block = Block::Todo { items };
        if !self.update_key(TODO_KEY, block.clone()) {
            let id = format!("todo:{}", self.header().id);
            self.builder.open_turn(&id, None);
            self.builder.add(&id, Some(TODO_KEY), block);
        }
    }

    /// Append streamed output to a grouped call: the library's
    /// `ToolOutputDelta` only addresses a lone `ToolCall`, so a grouped call
    /// re-folds its whole group card. Returns the `BlockUpdated`, or nothing
    /// when the member has no shell body to append to.
    fn append_group_output(&mut self, item_id: &str, text: &str) {
        let key = item_key(item_id);
        let Some(Block::ToolGroup { mut calls, summary, state }) = self.builder.block(&key).cloned() else { return };
        let Some(call) = calls.iter_mut().find(|call| call.id == item_id) else { return };
        let ToolBody::Shell { output_lines, .. } = &mut call.body else { return };
        if append_output_lines(output_lines, text) {
            self.update_key(&key, Block::ToolGroup { calls, summary, state });
        }
    }

    fn block_for(&self, item: &msp::Item, terminal: bool) -> Option<Block> {
        let block = match item.kind {
            msp::ItemKind::AgentMessage => Block::Text {
                text: item.text.clone().unwrap_or_default(),
                streaming: !terminal,
            },
            msp::ItemKind::Reasoning => {
                // The provider only sometimes writes summaries; the raw text
                // is the fallback so exposed reasoning is never dropped. The
                // collapsed line stays the first summary part.
                let parts = item.summary.clone().unwrap_or_default();
                let text = if parts.is_empty() {
                    item.text.clone().unwrap_or_default()
                } else {
                    parts.join("\n\n")
                };
                Block::Thinking {
                    text,
                    // B12: the wire's own `duration_ms` when it timed the
                    // trace, else the `recordedAt` span from first sighting
                    // to this revision, else the arrival clock — real
                    // elapsed per lane, never a frozen zero.
                    elapsed_ms: item.duration_ms.unwrap_or_else(|| self.reasoning_elapsed(item)),
                    summary: item.summary.as_ref().and_then(|parts| parts.first().cloned()),
                    state: if terminal { ThinkingState::Done } else { ThinkingState::Thinking },
                }
            }
            msp::ItemKind::ToolCall => {
                let (kind, verbs, target) = tool_shape(item.tool.as_deref().unwrap_or_default(), item.args.as_deref());
                tool_presentation(kind, verbs, target, item, terminal)
                    .duration(item.duration_ms).diff_stat(diff_stat_for(item)).block()
            }
            msp::ItemKind::UserShell => Block::ToolCall {
                id: item.item_id.clone(),
                kind: ToolKind::Shell,
                verb: "$".to_owned(),
                target: item.command_text.clone().unwrap_or_default(),
                status: tool_status(&item.status),
                duration_ms: item.duration_ms,
                body: ToolBody::Shell {
                    output_lines: split_lines(item.visible_output.as_deref().unwrap_or("")),
                    exit_code: item.exit_code,
                    live: !terminal,
                },
                // No patch summary rides a shell item: nothing to chip.
                diff_stat: None,
            },
            msp::ItemKind::Subagent => Block::ToolCall {
                id: item.item_id.clone(),
                kind: ToolKind::SubAgent,
                verb: Verbs::of(&ToolKind::SubAgent).verb(tool_status(&item.status)).to_owned(),
                target: item
                    .objective
                    .clone()
                    .or_else(|| item.role.clone())
                    .unwrap_or_else(|| "subagent".to_owned()),
                status: tool_status(&item.status),
                duration_ms: item.duration_ms,
                body: ToolBody::SubAgent { turns: Vec::new() },
                // No patch summary rides a subagent item: nothing to chip.
                diff_stat: None,
            },
            msp::ItemKind::Compaction => Block::Marker {
                kind: MarkerKind::ContextCompacted,
                text: compaction_text(item),
            },
            // `reminderChild` renders as nothing at all: it is a
            // Muse-internal child-session record, dropped from the
            // transcript (presentation policy, `docs/01-transport.md`).
            msp::ItemKind::ReminderChild => return None,
            // `workflow` has no home in the library yet, so it takes the
            // mandated generic rendering: kind + status + `fallbackText`. So
            // does a kind this build has never heard of, under its own wire
            // name rather than the word "unknown" (MSP SS4.10).
            _ => Block::Generic {
                kind: match &item.kind {
                    msp::ItemKind::Unknown(raw) => raw.clone(),
                    known => known.as_wire().unwrap_or("unknown").to_owned(),
                },
                status: match &item.status {
                    msp::ItemStatus::Unknown(raw) => raw.clone(),
                    known => known.as_wire().unwrap_or("unknown").to_owned(),
                },
                text: item.fallback_text.clone().unwrap_or_default(),
            },
        };
        Some(block)
    }

    fn item_delta(&mut self, params: &Value) {
        let (Some(item_id), Some(text)) =
            (params.get("itemId").and_then(Value::as_str), params.get("delta").and_then(Value::as_str))
        else {
            return;
        };
        // F-205: an allowed command that prints is running, whatever the item
        // still says. Muse can hold a finished command's item for seconds;
        // stopped then, it read "Not run".
        if params.get("field").and_then(Value::as_str) == Some("output") {
            if let Some(approval_id) = self.gated.remove(item_id) {
                self.builder.modify(&approval_key(&approval_id), |card| {
                    if let Block::Approval { state: state @ ApprovalState::Approving, .. } = card {
                        *state = ApprovalState::AllowedOnce { exit_code: 0, duration_ms: 0 };
                    }
                });
            }
        }
        let key = item_key(item_id);
        let Some(target) = self.builder.block(&key) else { return };
        // `field` is a dotted path and **absent means `"text"`**.
        let field = params.get("field").and_then(Value::as_str).unwrap_or("text");
        let stream = match (field, target) {
            // A grouped call's output re-folds its group card: the library's
            // `ToolOutputDelta` only addresses a lone `ToolCall`.
            ("output", Block::ToolGroup { .. }) => return self.append_group_output(item_id, text),
            ("output", _) | (_, Block::ToolCall { .. }) => Stream::Output,
            (_, Block::Thinking { text: so_far, .. }) => {
                let begun = !so_far.is_empty();
                let part = self.reasoning_first.get_mut(item_id).and_then(|first| first.part.replace(field.to_owned()));
                if begun && part.is_some_and(|part| part != field) {
                    self.builder.append(&key, Stream::Thinking, "\n\n");
                }
                Stream::Thinking
            }
            _ => Stream::Text,
        };
        self.builder.append(&key, stream, text);
    }

    // ---------------------------------------------------------------- approvals

    fn approval_requested(&mut self, params: &Value) {
        let Ok(request) = msp::ApprovalRequestParams::deserialize(params) else {
            self.side.decode_failures += 1;
            return;
        };
        if self.seen_requests.insert(request.approval_id.clone(), ()).is_some() {
            return;
        }
        self.gated.insert(request.item_id.clone(), request.approval_id.clone());
        self.break_groups();
        self.side.pending_approvals.insert(request.approval_id.clone(), request.clone());
        // The approval's `turnId` is the gated command's turn — for a
        // `session/userShell` that is the shell item's `commandId`, which is
        // exactly the synthetic turn the shell item was filed under.
        self.builder.open_turn(&request.turn_id, None);
        self.builder.approval_raised(&request.turn_id, approval_block(&request, ApprovalState::Pending, None, None));
    }

    fn approval_updated(&mut self, params: &Value) {
        self.break_groups();
        let Some(approval_id) = params.get("approvalId").and_then(Value::as_str) else { return };
        let key = approval_key(approval_id);
        if self.builder.block(&key).is_none() {
            return;
        }
        // The choices change between stages — re-render from the update, never
        // from a cached copy.
        let Some(request) = self.side.pending_approvals.get_mut(approval_id) else { return };
        if let Some(subject) = params.get("subject") {
            if let Ok(subject) = msp::ApprovalSubject::deserialize(subject) {
                request.subject = subject;
            }
        }
        if let Some(choices) = params.get("availableChoices") {
            if let Ok(choices) = Vec::<msp::ApprovalChoice>::deserialize(choices) {
                request.available_choices = choices;
            }
        }
        if let Some(current) = params.get("currentRequirementId") {
            if let Ok(current) = msp::ApprovalRequirementRef::deserialize(current) {
                request.current_requirement_id = current;
            }
        }
        let block = approval_block(request, ApprovalState::Pending, None, None);
        self.builder.update(&key, block);
    }

    fn approval_resolved(&mut self, params: &Value) {
        let Ok(resolved) = msp::ApprovalResolvedParams::deserialize(params) else {
            self.side.decode_failures += 1;
            return;
        };
        self.break_groups();
        let request = self.side.pending_approvals.remove(&resolved.approval_id);
        if self.builder.block(&approval_key(&resolved.approval_id)).is_none() {
            return;
        }
        // The dedupe entry guarded the `approval/request` / `approval/requested`
        // twins, which are long past by the time one resolves.
        self.seen_requests.remove(&resolved.approval_id);
        let allowed = matches!(resolved.policy_result, msp::ApprovalPolicyResult::Allow);
        let by = resolved_by(&resolved.resolved_by);
        // F11. The subject's command is what was *asked about*, never the rule
        // that decided it: a card reading "Rule echo hi && ls" said the policy
        // contained a rule that it did not. What decided it is, best first:
        // the amendment this decision installed, then the reason the gated item
        // will carry, then the approval mode that was in force.
        let amendment = resolved.amendment.as_ref().map(|a| a.rule_preview.clone());
        // `toolCallId` is `<tool>_<commandId>`, which is the only join there is
        // between an approval and the item it gated.
        let command_id = request
            .as_ref()
            .and_then(|r| r.tool_call_id.rsplit_once('_').map(|(_, id)| id.to_owned()));
        // Taken, not read: the reason existed for exactly this moment, and
        // the card it corrects is drawn below (finding `client-adapter-6`).
        let known = command_id.as_ref().and_then(|id| self.item_reasons.remove(id));
        let rule = amendment
            .clone()
            .or_else(|| known.clone())
            .unwrap_or_else(|| approval_mode_name(&self.side.approval_mode).to_owned());
        // A policy or judge resolution can arrive with no user interaction at
        // all — the card opened and closed in the same breath and was never
        // actionable.
        let state = approval_state(by, allowed, rule);
        let Some(request) = request else { return };
        // Nothing better than the mode's name yet: the reason is still in
        // flight on the gated item, so remember where to put it. Only for a
        // resolution nobody was asked for — a person who pressed Allow decided
        // it themselves, and a failure the command hit afterwards is not the
        // reason their approval was granted.
        let unattended = !matches!(by, Some(ResolvedBy::User));
        if amendment.is_none() && known.is_none() && unattended {
            if let Some(command_id) = command_id {
                self.awaiting_reason.insert(
                    command_id,
                    AwaitingReason {
                        approval_id: resolved.approval_id.clone(),
                        request: request.clone(),
                        by,
                        allowed,
                    },
                );
            }
        }
        self.builder.approval_resolved_as(&resolved.approval_id, approval_block(&request, state, by, None));
    }

    /// F11. Remember why a gated item was refused, for an approval that has not
    /// been resolved yet in this stream.
    fn note_denial_reason(&mut self, item: &msp::Item) {
        let Some(reason) = refusal(item) else { return };
        let Some(command_id) = item.command_id.clone() else { return };
        self.item_reasons.insert(command_id, reason);
    }

    /// F11. A gated item finally said why it was refused: correct the card that
    /// is still naming the approval mode.
    fn fill_policy_reason(&mut self, item: &msp::Item) {
        let Some(command_id) = item.command_id.as_deref() else { return };
        let Some(reason) = refusal(item) else { return };
        let Some(waiting) = self.awaiting_reason.remove(command_id) else { return };
        let state = if waiting.allowed {
            ApprovalState::AutoAllowed { rule: reason }
        } else {
            ApprovalState::AutoDenied { rule: reason }
        };
        let block = approval_block(&waiting.request, state, waiting.by, None);
        self.builder.update(&approval_key(&waiting.approval_id), block);
    }

    // --------------------------------------------------------------- user input

    fn user_input_requested(&mut self, params: &Value) {
        let Ok(request) = msp::UserInputRequestParams::deserialize(params) else {
            self.side.decode_failures += 1;
            return;
        };
        if self.seen_requests.insert(request.user_input_id.clone(), ()).is_some() {
            return;
        }
        self.break_groups();
        self.side.pending_inputs.insert(request.user_input_id.clone(), request.clone());
        self.builder.open_turn(&request.turn_id, None);
        // One MSP request may carry N questions; each becomes its own card and
        // they are answered together.
        for (index, question) in request.questions.iter().enumerate() {
            let id = input_id(&request.user_input_id, index);
            self.builder.question_raised(&request.turn_id, &id, question_block(&request, question, None));
        }
    }

    fn user_input_settled(&mut self, params: &Value) {
        let Ok(settled) = msp::UserInputSettledParams::deserialize(params) else {
            self.side.decode_failures += 1;
            return;
        };
        self.break_groups();
        self.seen_requests.remove(&settled.user_input_id);
        let Some(request) = self.side.pending_inputs.remove(&settled.user_input_id) else { return };
        for (index, question) in request.questions.iter().enumerate() {
            let block = question_block(&request, question, Some(answer_for(question, &settled)));
            self.builder.question_answered(&input_id(&settled.user_input_id, index), block);
        }
    }

    // ------------------------------------------------------------------ plumbing

    /// Where an item's block goes, opened if it is not there yet, and the
    /// item's clock stamped on it.
    ///
    /// A `userShell` item is the one kind outside a turn (`turnId: null`); it is
    /// filed under its own `commandId`, which is also what the approval it
    /// raises reports as its `turnId`.
    fn item_host_turn(&mut self, item: &msp::Item) -> String {
        let turn_id = host_turn_id(item);
        self.builder.open_turn(&turn_id, None);
        self.stamp_item(&turn_id, item);
        turn_id
    }

    /// B12: remember a reasoning trace's first sighting, for its thinking
    /// elapsed. First wins — revisions arrive in increasing order, so the
    /// entry is the trace's start on both paths, live and backfilled.
    fn note_reasoning_first(&mut self, item: &msp::Item) {
        self.reasoning_first.entry(item.item_id.clone()).or_insert_with(|| ReasoningStart {
            at_ms: recorded_at_ms(item),
            instant: Instant::now(),
            part: None,
        });
    }

    /// B12: a reasoning trace's thinking elapsed: the `recordedAt` span
    /// from first sighting to this revision, or the arrival clock when
    /// the wire carried no clock at all. B12fix: a half-known pair (one
    /// end timed, the other not) falls back to the wall clock rather
    /// than a frozen zero — mixed clocks never meet, so the arrival
    /// clock is the only honest span left.
    fn reasoning_elapsed(&self, item: &msp::Item) -> u64 {
        let Some(first) = self.reasoning_first.get(&item.item_id) else { return 0 };
        match (first.at_ms, recorded_at_ms(item)) {
            (Some(start), Some(end)) => end.saturating_sub(start),
            _ => wall_ms_since(first.instant),
        }
    }

    /// Record an item's wire clock (`recorded_at`, RFC3339) on its turn. The
    /// latest revision of each item wins — revisions arrive in increasing
    /// order per item on both paths, so the last sighting is the durable
    /// stamp, never the ephemeral one — and the turn keeps the earliest
    /// across its items ("when the turn started"). A turn the app built by
    /// hand (a marker, a todo card) has no items and keeps `None`.
    fn stamp_item(&mut self, turn_id: &str, item: &msp::Item) {
        let Some(ms) = recorded_at_ms(item).filter(|_| self.builder.has_turn(turn_id)) else { return };
        let stamps = self.turn_stamps.entry(turn_id.to_owned()).or_default();
        stamps.insert(item.item_id.clone(), ms);
        if let Some(earliest) = stamps.values().copied().min() {
            self.builder.set_timestamp(turn_id, earliest);
        }
    }

    /// A marker row, in a turn of its own, keyed on the cursor of the event
    /// that caused it — cursors are unique per event, so no two markers
    /// collide.
    ///
    /// A [`Block::Marker`], a [`Block::Todo`] and a [`Block::Goal`] are
    /// blocks, not turns, so a fact that belongs to the session rather than
    /// to a reply still needs a host turn. Giving each one its own turn
    /// keeps the transcript in wire order: a marker lands where it happened
    /// instead of being appended to whatever reply happened to be last,
    /// which for a reply that already finished would put it after that
    /// turn's footer.
    fn marker_turn(&mut self, kind: MarkerKind, text: String) {
        self.marker_seq += 1;
        let id = if self.side.last_cursor.is_empty() {
            format!("marker:{}:{}", self.header().id, self.marker_seq)
        } else {
            format!("marker:{}", self.side.last_cursor)
        };
        self.builder.open_turn(&id, None);
        self.builder.add(&id, None, Block::Marker { kind, text });
    }

    /// Replace the block filed under `key`. A revision that omits the
    /// patch summary carries no news, not a zero: the chip an earlier
    /// revision drew stays until a revision that carries a summary
    /// replaces it.
    fn update_key(&mut self, key: &str, block: Block) -> bool {
        let block = match self.builder.block(key) {
            Some(current) => retain_diff_stat(block, current),
            None => block,
        };
        self.builder.update(key, block)
    }

    /// [`Folded::update_key`] for block `index` of `turn_id`, found by
    /// reading the transcript.
    fn update_at(&mut self, turn_id: &str, index: usize, block: Block) {
        let block = match self.header().turn(turn_id).and_then(|turn| turn.blocks().get(index)) {
            Some(current) => retain_diff_stat(block, current),
            None => block,
        };
        self.builder.update_at(turn_id, index, block);
    }

    /// Take a turn out of the transcript, with everything kept about it: a
    /// turn id reused after a retraction starts clean.
    fn remove_turn(&mut self, turn_id: &str) {
        if self.builder.remove_turn(turn_id) {
            self.forget_turn(turn_id);
        }
    }
}

/// The answer a question settles with when its turn ended under it.
fn not_answered() -> Answer {
    Answer { selected: Vec::new(), other: Some(provider::facts::QUESTION_STOPPED_TEXT.to_owned()) }
}

/// Whether a command's card holds output: it ran, so stopping it never makes
/// it "Denied" (F-208).
fn has_printed(body: &ToolBody) -> bool {
    matches!(body, ToolBody::Shell { output_lines, .. } if !output_lines.is_empty())
}

/// A settled call's body takes no more output.
fn settle_body(body: &mut ToolBody) {
    if let ToolBody::Shell { live, .. } = body {
        *live = false;
    }
}

/// Whether a tool item has handed its result to the agent with the process
/// left running in the background (`execution_state: "background_running"`).
fn left_running(item: &msp::Item) -> bool {
    matches!(item.kind, msp::ItemKind::ToolCall)
        && item
            .visible_output
            .as_deref()
            .filter(|visible| visible.contains("background_running"))
            .and_then(shell_envelope)
            .is_some_and(|envelope| envelope.execution_state.as_deref() == Some("background_running"))
}

/// The key an item's block is filed under (several on one group card).
fn item_key(item_id: &str) -> String {
    format!("item:{item_id}")
}

/// The key the session's todo card is filed under.
const TODO_KEY: &str = "todo";

/// The key the session's goal card is filed under.
const GOAL_KEY: &str = "goal";

/// The id one question of a `userInput/requested` is filed under.
fn input_id(user_input_id: &str, index: usize) -> String {
    format!("{user_input_id}:{index}")
}

/// A run of consecutive calls as one group card.
fn group_block(calls: Vec<ToolCall>) -> Block {
    Block::ToolGroup { summary: group_summary(&calls), state: group_state(&calls), calls }
}

/// What a `ViewGap` marker's text starts with when the row is the **abort**
/// rather than the promise (finding `client-adapter-7`).
///
/// Both rows are `MarkerKind::ViewGap` — the library has one marker for "the
/// transcript has a hole in it" and that is what both of these are — so the
/// text carries which one it is, the way a `ForkedFrom` marker's text carries
/// the session it came from. What follows the prefix is the reason.
pub const GAP_ABORT_PREFIX: &str = provider::facts::BACKFILL_ABORTED_PREFIX;

/// Where a tool call's card was found by [`Folded::relocate_call`].
enum Site {
    /// A `Block::ToolCall` of its own.
    Lone,
    /// A member of a `Block::ToolGroup`.
    Grouped,
}

/// The turn an item's blocks belong to.
///
/// A `userShell` item is the one kind outside a turn (`turnId: null`); it is
/// filed under its own `commandId`, which is also what the approval it raises
/// reports as its `turnId`.
fn host_turn_id(item: &msp::Item) -> String {
    item.turn_id
        .clone()
        .or_else(|| item.command_id.clone())
        .unwrap_or_else(|| item.item_id.clone())
}

/// Unix milliseconds from an item's `recorded_at` (RFC3339), if present and
/// parseable. `None` on ephemeral-opened items until their first durable
/// re-emission, and on anything unparseable — both read as "no time", never
/// as the epoch.
fn recorded_at_ms(item: &msp::Item) -> Option<u64> {
    let at = item.recorded_at.as_deref()?;
    chrono::DateTime::parse_from_rfc3339(at)
        .ok()
        .and_then(|t| u64::try_from(t.timestamp_millis()).ok())
}

/// The last block of `blocks` that renders `item_id`'s tool call, and how.
fn find_call(blocks: &[Block], item_id: &str) -> Option<(usize, Site)> {
    blocks.iter().enumerate().rev().find_map(|(index, block)| match block {
        Block::ToolCall { id, .. } if id == item_id => Some((index, Site::Lone)),
        Block::ToolGroup { calls, .. } if calls.iter().any(|call| call.id == item_id) => {
            Some((index, Site::Grouped))
        }
        _ => None,
    })
}

/// A cancellation marker's text has no separate detail line the way a
/// failure card does, so the raw reason is kept verbatim only up to this
/// cap; past it the marker would stop reading as one honest line (finding
/// `client-adapter-18`).
const CANCEL_REASON_CAP: usize = 200;

/// A `turn/completed { terminal: "cancelled" }` reason, humanized like a
/// failure's through `failure::reason_sentence` when the code is one this
/// build recognizes; an unrecognized log token (`failure::looks_like_code`) is
/// left off like a failure card's, and free text is truncated rather than
/// shown unbounded.
fn cancellation_text(reason: &str) -> String {
    // docs/90 7.1: the person's own Stop reads the same on every provider.
    // Live, Muse words it by where the turn was: "cancelled during model
    // step" (seen 2 Dec, 1.4.x session log; F-146).
    // "cancelled after tool result reconciliation" is one that waited on a card
    // (Gate 12, F-179).
    if matches!(reason, "interrupt:user" | "cancel:user") || reason.starts_with("cancelled during ") || reason.starts_with("cancelled after ") {
        return provider::facts::STOPPED_TEXT.to_owned();
    }
    if let Some(sentence) = crate::fold::failure::reason_sentence(reason) {
        return sentence.to_owned();
    }
    if crate::fold::failure::looks_like_code(reason) {
        return "Turn cancelled".to_owned();
    }
    if reason.chars().count() > CANCEL_REASON_CAP {
        let truncated: String = reason.chars().take(CANCEL_REASON_CAP).collect();
        format!("{truncated}…")
    } else {
        reason.to_owned()
    }
}

/// The render model's mode for an MSP approval mode: the same four, one to
/// one.
pub fn permission_mode(mode: &ApprovalMode) -> PermissionMode {
    match mode {
        ApprovalMode::AllowAll => PermissionMode::AllowAll,
        ApprovalMode::PromptUnmatched => PermissionMode::PromptUnmatched,
        ApprovalMode::OnRequest => PermissionMode::OnRequest,
        ApprovalMode::DenyUnmatched => PermissionMode::DenyUnmatched,
    }
}

/// The chip mode of an approval mode under a sandbox profile: Ask's approval
/// mode under `:read-only` is Read-only (docs/90 F-305,
/// [`crate::modes::wire_mode`]).
pub fn chip_mode(mode: &ApprovalMode, profile: Option<&str>) -> PermissionMode {
    match permission_mode(mode) {
        PermissionMode::PromptUnmatched if profile == Some(permission_profile(PermissionMode::DenyUnmatched)) => PermissionMode::DenyUnmatched,
        mode => mode,
    }
}

/// The muse built-in permission profile a chip mode runs under (muse
/// 1.4.9 `permissionProfile`, selected on `session/start` and re-selected
/// on a loaded session by `session/resume`).
///
/// The approval mode alone does not carry the posture. A session left on
/// the host default (`:auto-review`) keeps the OS sandbox — Full access
/// could not write outside the workspace — and lets the LLM judge settle
/// Prompt-bound calls, so Ask never reached the person (both seen live
/// 2026-10-16, `provider-muse/tests/live_modes.rs`). Profile and approval
/// mode are orthogonal on the wire, so every mode selects both.
pub fn permission_profile(mode: PermissionMode) -> &'static str {
    match mode {
        PermissionMode::AllowAll => ":unrestricted",
        PermissionMode::OnRequest => ":auto-review",
        PermissionMode::PromptUnmatched => ":ask-me",
        PermissionMode::DenyUnmatched => ":read-only",
    }
}

/// Where a failed turn's error card is filed.
fn error_key(turn_id: &str) -> String {
    format!("turn-error:{turn_id}")
}

/// Where the row of a turn its process's end cut off is filed.
fn orphan_key(turn_id: &str) -> String {
    format!("turn-orphaned:{turn_id}")
}

/// The approval mode in words, for a policy resolution with nothing better to
/// name (finding F11).
fn approval_mode_name(mode: &ApprovalMode) -> &'static str {
    match mode {
        ApprovalMode::AllowAll => "the allow-all approval mode",
        ApprovalMode::PromptUnmatched => "the prompt-unmatched approval mode",
        ApprovalMode::OnRequest => "the on-request approval mode",
        ApprovalMode::DenyUnmatched => "the deny-unmatched approval mode",
    }
}

/// The sentence inside an item's refusal, or `None` for an item that was not
/// refused.
fn refusal(item: &msp::Item) -> Option<String> {
    if !matches!(item.status, msp::ItemStatus::Rejected | msp::ItemStatus::Failed) {
        return None;
    }
    item.failure_reason
        .as_deref()
        .or(item.visible_output.as_deref())
        .and_then(denial_reason)
}

/// The sentence inside a refusal.
///
/// `"tool denied: deny_unmatched: no policy rule allows this action"` is three
/// things wearing one coat: the tool's own preamble, the policy's code, and the
/// sentence a person can read. Only the last belongs on a card; the code is a
/// grep key, and the preamble says nothing the card's title does not.
fn denial_reason(text: &str) -> Option<String> {
    let mut rest = text.lines().next()?.trim();
    for prefix in ["tool denied:", "tool failed:", "denied:", "error:"] {
        if let Some(stripped) = rest.strip_prefix(prefix) {
            rest = stripped.trim();
        }
    }
    // `<code>: <sentence>` — a code carries no spaces.
    if let Some((code, sentence)) = rest.split_once(": ") {
        if !code.is_empty() && !code.contains(' ') {
            rest = sentence.trim();
        }
    }
    (!rest.is_empty()).then(|| rest.to_owned())
}

/// What an MCP tool's server said, out of the report Muse wraps it in (seen
/// live, 1.4.25): "tool failed: baaz: MCP `tools/call` failed with code
/// -32603: tool failed: " and then the server's words. Codex's fold has its
/// own wrapping to take off.
fn mcp_said(text: &str) -> &str {
    let Some((head, said)) = text.split_once("MCP `tools/call` failed with code ") else { return text };
    if !head.starts_with("tool failed:") || head.contains('\n') {
        return text;
    }
    let said = said.split_once(": ").filter(|(code, _)| code.parse::<i64>().is_ok()).map_or(said, |(_, said)| said);
    said.strip_prefix("tool failed: ").unwrap_or(said).trim()
}

/// `session/todoListChanged`'s status, a closed MSP enum. See
/// [`todo_entry_state`] for the free-string sibling a `todo` *tool call*'s
/// `args` carries, and why the two are not unified (finding
/// `client-adapter-9`).
fn todo_state(status: &msp::TodoStatus) -> TodoState {
    match status {
        msp::TodoStatus::Pending => TodoState::Pending,
        msp::TodoStatus::InProgress => TodoState::Running,
        msp::TodoStatus::Completed => TodoState::Done,
        // A cancelled todo has no mark of its own; it reads as finished.
        _ => TodoState::Done,
    }
}

/// The header chip for an edit-family `toolCall`: the line counts the server
/// already sent beside `patchRef`, mapped verbatim. `None` — no summary on
/// the wire — draws no chip, never a zeroed one.
fn diff_stat_for(item: &msp::Item) -> Option<DiffStat> {
    item.patch_summary.as_ref().map(|summary| DiffStat {
        added: summary.added,
        removed: summary.removed,
        files: summary.files,
    })
}

/// Fill an incoming `None` chip on a lone card from a known one. Used where
/// the card is pushed as a fresh block rather than updated in place, so
/// [`retain_diff_stat`] never sees it.
fn with_diff_stat(block: Block, kept: Option<DiffStat>) -> Block {
    match (block, kept) {
        (
            Block::ToolCall { id, kind, verb, target, status, duration_ms, body, diff_stat: None },
            Some(kept),
        ) => Block::ToolCall {
            id,
            kind,
            verb,
            target,
            status,
            duration_ms,
            body,
            diff_stat: Some(kept),
        },
        (block, _) => block,
    }
}

/// Keep a drawn diff chip across a revision that omits the patch summary.
///
/// The summary may arrive on a later revision than the item's first sighting
/// (`item/completed` after a summary-less `item/started`), and a later
/// revision may omit it again. Absence on an update is "no news", not "now
/// zero": an incoming `None` keeps the current card's chip, while a revision
/// that carries a summary always replaces. Only same-id cards merge, so a
/// chip never wanders onto another call's card.
fn retain_diff_stat(block: Block, current: &Block) -> Block {
    match (block, current) {
        (
            Block::ToolCall { id, kind, verb, target, status, duration_ms, body, diff_stat: None },
            Block::ToolCall { id: current_id, diff_stat: Some(kept), .. },
        ) if id == *current_id => Block::ToolCall {
            id,
            kind,
            verb,
            target,
            status,
            duration_ms,
            body,
            diff_stat: Some(*kept),
        },
        (Block::ToolGroup { calls, summary, state }, Block::ToolGroup { calls: current_calls, .. }) => {
            let calls = calls
                .into_iter()
                .map(|mut call| {
                    if call.diff_stat.is_none() {
                        call.diff_stat =
                            current_calls.iter().find(|member| member.id == call.id).and_then(|member| member.diff_stat);
                    }
                    call
                })
                .collect();
            Block::ToolGroup { calls, summary, state }
        }
        (block, _) => block,
    }
}

fn tool_status(status: &msp::ItemStatus) -> ToolStatus {
    match status {
        msp::ItemStatus::InProgress => ToolStatus::Running,
        msp::ItemStatus::Completed => ToolStatus::Success,
        msp::ItemStatus::Cancelled => ToolStatus::Cancelled,
        // `failed`, `rejected`, `timedOut` and anything this build has never
        // heard of are all "it did not work".
        _ => ToolStatus::Error,
    }
}

/// The one `(by, allowed) -> ApprovalState` mapping (finding
/// `client-adapter-9`): a user's own decision is `Approving`/`Denied`, and
/// anything auto-resolved (policy, an LLM judge, or a resolution nobody
/// attended) carries the rule that decided it. Both `resolve_approval` (a
/// losing `approval/decide`) and `Folded::approval_resolved` (the live
/// `approval/resolved` notification) resolve through this, so a policy fix
/// cannot diverge between the two paths the way it used to.
fn approval_state(by: Option<ResolvedBy>, allowed: bool, rule: String) -> ApprovalState {
    match (by, allowed) {
        (Some(ResolvedBy::User), true) => ApprovalState::Approving,
        (Some(ResolvedBy::User), false) => ApprovalState::Denied,
        (_, true) => ApprovalState::AutoAllowed { rule },
        (_, false) => ApprovalState::AutoDenied { rule },
    }
}

fn resolved_by(by: &msp::ApprovalResolvedBy) -> Option<ResolvedBy> {
    match by {
        msp::ApprovalResolvedBy::User => Some(ResolvedBy::User),
        msp::ApprovalResolvedBy::Policy => Some(ResolvedBy::Policy),
        msp::ApprovalResolvedBy::LlmJudge => Some(ResolvedBy::LlmJudge),
        _ => None,
    }
}

/// Whether a freshly folded block may join (or open) a consecutive-call
/// run: only a tool card that finished clean — or is still running — groups.
/// Errors break the run, so a failed call never joins one.
fn is_groupable(block: &Block) -> bool {
    matches!(block, Block::ToolCall { status, .. } if *status != ToolStatus::Error)
}

/// The collapsed header for a run of consecutive calls: what ran, when the
/// run is all one tool, or just how many when it mixes tools.
fn group_summary(calls: &[ToolCall]) -> String {
    let count = calls.len();
    if calls.iter().all(|call| call.kind == ToolKind::Shell) {
        if count == 1 {
            "Ran 1 command".to_owned()
        } else {
            format!("Ran {count} commands")
        }
    } else if calls.iter().all(|call| call.kind == ToolKind::Read) {
        if count == 1 {
            "Read 1 file".to_owned()
        } else {
            format!("Read {count} files")
        }
    } else if count == 1 {
        "1 tool call".to_owned()
    } else {
        format!("{count} tool calls")
    }
}

/// A run is failed when any member failed, working while any member still is,
/// done otherwise.
fn group_state(calls: &[ToolCall]) -> ActivityState {
    if calls.iter().any(|call| call.status == ToolStatus::Error) {
        ActivityState::Failed
    } else if calls
        .iter()
        .any(|call| matches!(call.status, ToolStatus::Running | ToolStatus::Pending))
    {
        ActivityState::Working
    } else {
        ActivityState::Done
    }
}

/// Append a chunk of terminal output to `output_lines`, keeping partial lines
/// whole: the first segment continues the last line, the rest start new ones.
/// Mirrors the library's own `ToolOutputDelta` application, which cannot
/// address a call inside a group.
fn append_output_lines(output_lines: &mut Vec<String>, text: &str) -> bool {
    if text.is_empty() {
        return false;
    }
    let mut parts = text.split('\n');
    let first = parts.next().unwrap_or_default();
    if !first.is_empty() {
        match output_lines.last_mut() {
            Some(last) => last.push_str(first),
            None => output_lines.push(first.to_string()),
        }
    }
    for part in parts {
        output_lines.push(part.to_string());
    }
    true
}

/// One todo row out of a todo tool call's `args`.
struct TodoEntry {
    label: String,
    state: TodoState,
}

/// The rows of a todo tool call's `args` (`{"todos": […]}`), or `None` when
/// the args are not a todo list at all — the call then folds as a normal
/// tool card.
fn todo_entries(args: Option<&str>) -> Option<Vec<TodoEntry>> {
    let value: Value = serde_json::from_str(args?).ok()?;
    let todos = value.get("todos")?.as_array()?;
    todos
        .iter()
        .map(|entry| {
            let label = entry
                .get("content")
                .or_else(|| entry.get("title"))
                .or_else(|| entry.get("text"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let state = entry
                .get("status")
                .or_else(|| entry.get("state"))
                .and_then(Value::as_str)
                .map(todo_entry_state)
                .unwrap_or(TodoState::Pending);
            Some(TodoEntry { label, state })
        })
        .collect()
}

/// A todo tool's status words, which are looser than MSP's own enum
/// ([`todo_state`]'s domain): a `todo` tool call's `args` is model-authored
/// JSON with a bare string field, not the closed `TodoStatus` a
/// `session/todoListChanged` notification carries, so the model is free to
/// spell "active" or "canceled" or anything else a real transcript has not
/// said yet — this table normalizes by case and separator instead of
/// matching a fixed set, and defaults unrecognized words to `Pending` rather
/// than guessing "done". Kept separate from `todo_state` on purpose: folding
/// the two into one function would either force the closed enum to grow
/// synonyms it does not own, or make the notification path tolerate strings
/// the wire never sends.
fn todo_entry_state(status: &str) -> TodoState {
    match status.to_lowercase().replace(['_', '-'], "").as_str() {
        "inprogress" | "running" | "active" | "started" => TodoState::Running,
        "completed" | "complete" | "done" => TodoState::Done,
        "cancelled" | "canceled" => TodoState::Done,
        _ => TodoState::Pending,
    }
}

/// The baaz terminal tools (`docs/14-terminal.md` §4) are served on the
/// muse lane as session-MCP tools under their bare names. The lane carries
/// no server field on the item, and the session's only MCP server is baaz's
/// own bridge — so a bare `terminal_*` name is baaz's tool, never a guess
/// about someone else's. The list and the verbs are the one shared set.
use transcript_core::is_terminal_tool;

/// `args` is model-authored JSON **as a verbatim string**, so it is parsed
/// per-tool and falls back to raw display when it is not valid JSON.
///
/// There is no tool *kind* taxonomy on the wire — `Item.tool` is a bare name —
/// so the mapping is by name and by which `rawArgs` field is present. The
/// families are the ones Muse actually ships (`read_file`, `read_skill`,
/// `bash`, the write/edit family, the search family and the web family); a name
/// this table has never seen is still presented honestly as a Muse-provided
/// tool rather than guessed at. The verbs are a pair from the one shared
/// table (docs/81 B F-2): present while the call runs, past once it
/// finished, "Denied" when it never ran — the same words every provider's
/// cards read.
fn tool_shape(tool: &str, args: Option<&str>) -> (ToolKind, Verbs, String) {
    let parsed: Option<Value> = args.and_then(|args| serde_json::from_str(args).ok());
    let field = |name: &str| {
        parsed.as_ref().and_then(|v| v.get(name)).and_then(Value::as_str).map(str::to_owned)
    };
    let raw = || args.unwrap_or_default().to_owned();
    let path = || field("path").or_else(|| field("file_path")).or_else(|| field("filename"));
    // A terminal tool call names its command in the header and folds to a
    // shell card (D51): the existing tool-card rendering carries the
    // command, the exit pill, the duration and the output — a generic MCP
    // card would paint the raw request/response JSON instead.
    let (server, bare) = approval::mcp_name(tool);
    if is_terminal_tool(bare) && matches!(server, "" | "baaz") {
        let (verbs, target) = transcript_core::tool::terminal_call(bare, parsed.as_ref().unwrap_or(&Value::Null));
        return (ToolKind::Shell, verbs, target);
    }
    // Another server's tool, or one of Baaz's: the card every provider draws.
    if !server.is_empty() {
        let kind = ToolKind::Mcp { server: server.to_owned(), tool: bare.to_owned() };
        return (kind, Verbs::of(&ToolKind::Mcp { server: String::new(), tool: String::new() }), format!("{server} \u{b7} {bare}"));
    }
    match tool {
        "bash" | "shell" => (ToolKind::Shell, Verbs::of(&ToolKind::Shell), field("command").unwrap_or_else(raw)),
        "read" | "read_file" | "view" | "cat" => (ToolKind::Read, Verbs::of(&ToolKind::Read), path().unwrap_or_else(raw)),
        // A skill load folds to the transcript's quiet row: "Loaded skill
        // `name`", with the scope joined at render time (D63). The verb is
        // what marks the card for that row — see `skill_load_name` on the
        // Baaz side — so it reads loaded, never reading.
        "read_skill" => (
            ToolKind::Read,
            Verbs::fixed("Loaded skill"),
            field("name").or_else(path).unwrap_or_else(raw),
        ),
        "write" | "write_file" | "create" | "create_file" => {
            (ToolKind::Write, Verbs::of(&ToolKind::Write), path().unwrap_or_else(raw))
        }
        "edit" | "edit_file" | "str_replace" | "apply_patch" => {
            (ToolKind::Edit, Verbs::of(&ToolKind::Edit), path().unwrap_or_else(raw))
        }
        "grep" | "glob" | "search" | "search_files" | "ripgrep" => (
            ToolKind::Search,
            Verbs::of(&ToolKind::Search),
            field("pattern").or_else(|| field("query")).or_else(path).unwrap_or_else(raw),
        ),
        "fetch" | "web_fetch" | "web_search" | "web_read" => (
            ToolKind::Web,
            if tool == "web_search" { Verbs::WEB_SEARCH } else { Verbs::of(&ToolKind::Web) },
            field("url").or_else(|| field("query")).unwrap_or_else(raw),
        ),
        // Interactive-exec tools poll a live process instead of running one
        // shot: their names are model vocabulary (`bash_input` reads as
        // nothing to a person), so they fold as shell cards with a human verb
        // and the command — or the first 80 chars of the input — as the
        // target, never the raw tool name alone.
        "bash_input" | "exec_command" => (
            ToolKind::Shell,
            Verbs::of(&ToolKind::Shell),
            field("command").or_else(|| input_snippet(&parsed)).unwrap_or_else(|| "shell".to_owned()),
        ),
        "write_stdin" => (
            ToolKind::Shell,
            Verbs::SEND_INPUT,
            field("command").or_else(|| input_snippet(&parsed)).unwrap_or_else(|| "shell".to_owned()),
        ),
        tool if tool.ends_with("_input") => (
            ToolKind::Shell,
            Verbs::SEND_INPUT,
            field("command").or_else(|| input_snippet(&parsed)).unwrap_or_else(|| "shell".to_owned()),
        ),
        _ => (
            // There is no tool *kind* taxonomy on the wire, so anything the app
            // does not recognise is presented as a Muse-provided tool.
            //
            // The last resort is the tool's own name, not `raw()`. An
            // unrecognised tool has no field this table knows to read, so
            // `raw()` put the whole argument object in the card's title —
            // `Ran {"task": "tidy", "depth": 2}` — while the one thing that
            // names what happened, `estimate`, was dropped. The arguments are
            // already in the card's body as parameter pairs, so the title is
            // free to say which tool ran (audit 2026-09-13, P1).
            ToolKind::Mcp { server: "muse".to_owned(), tool: tool.to_owned() },
            Verbs::of(&ToolKind::Shell),
            field("command").or_else(path).unwrap_or_else(|| tool.to_owned()),
        ),
    }
}

/// The bridge's terminal result and the wire's outcome describe different
/// failures: a request can fail before there is a process exit code.
fn terminal_presentation(verbs: Verbs, target: String, item: &msp::Item, terminal: bool) -> ToolEvent {
    let visible = mcp_said(item.visible_output.as_deref().unwrap_or(""));
    let failure = mcp_said(item.failure_reason.as_deref().unwrap_or(""));
    let answer = TerminalAnswer::parse(visible);
    // A structured reply can carry an empty output or only a tab. Plain
    // visible output also counts, while failureReason describes the error.
    let printed = answer.as_ref().map_or_else(
        || !visible.trim().is_empty(),
        |answer| answer.output_lines.as_ref().is_some_and(|lines| !lines.is_empty()),
    );
    let answer = answer.unwrap_or_default();
    let target = if verbs == Verbs::TERMINAL { terminal_target(target, answer.tab.as_deref()) } else { target };
    let wire_status = tool_status(&item.status);
    let failed = matches!(wire_status, ToolStatus::Error | ToolStatus::Cancelled);
    let display = if terminal && failed && visible.trim().is_empty() { failure } else { visible };
    let output_lines = answer.output_lines.unwrap_or_else(|| {
        pretty_json_object(display).map_or_else(|| split_lines(display), |pretty| split_lines(&pretty))
    });
    let exit_code = answer.exit_code.or(item.exit_code);
    let denied = [visible, failure].iter().any(|text| text.trim_start().starts_with("tool denied:"));
    let status = match (terminal, wire_status) {
        (false, _) => ToolStatus::Running,
        (true, ToolStatus::Error | ToolStatus::Cancelled) if exit_code.is_none() && denied => ToolStatus::Cancelled,
        (true, ToolStatus::Cancelled) if exit_code.is_some() || printed => ToolStatus::Error,
        (true, ToolStatus::Success) if exit_code.is_some_and(|code| code != 0) => ToolStatus::Error,
        (true, status) => status,
    };
    ToolEvent::new(&item.item_id, ToolKind::Shell, target, status).verbs(verbs)
        .body(ToolBody::Shell { output_lines, exit_code, live: !terminal })
}

/// What a tool call's card shows: the structured shapes a raw
/// `visibleOutput` can carry, folded into the existing bodies.
///
/// The rule is still "never draw a body the wire did not send". MSP's
/// `visibleOutput` is a plain string. Terminal failures can also carry a
/// `failureReason`. There are no structured hits or result lists, so:
///
/// * a shell result serialised as a JSON envelope (`command`, `description`,
///   `exit_code`/`terminal_status`, an output field) becomes the shell body:
///   the command is the title (one line, elided), the output text is the
///   body, the status comes from the exit code;
/// * any other JSON object/array result becomes a generic body with the args
///   as parameter pairs and the result pretty-printed — still a folded code
///   body, never a raw one-liner;
/// * a **read** renders as its header plus the line count, which is the
///   library's own rendering for a read;
/// * a **search** promotes `path:line:text` output to real hits when every
///   line parses, and otherwise keeps the raw output;
/// * everything else keeps the raw output, because a card with no body would
///   hide what the tool actually said.
fn tool_presentation(
    kind: ToolKind,
    verbs: Verbs,
    target: String,
    item: &msp::Item,
    terminal: bool,
) -> ToolEvent {
    if verbs == Verbs::TERMINAL || Verbs::is_terminal_other(verbs.past) {
        return terminal_presentation(verbs, target, item, terminal);
    }
    let visible = mcp_said(item.visible_output.as_deref().unwrap_or(""));
    if matches!(kind, ToolKind::Shell) {
        if let Some(envelope) = shell_envelope(visible) {
            let target = elide_command(&envelope.command)
                .filter(|command| !command.is_empty())
                .or_else(|| elide_command(&envelope.description))
                .unwrap_or(target);
            let exit_code = envelope.exit_code.or(item.exit_code);
            let status = envelope_status(
                terminal,
                exit_code,
                envelope.terminal_status.as_deref(),
                envelope.execution_state.as_deref(),
            );
            let body = ToolBody::Shell {
                output_lines: split_lines(&envelope.output),
                exit_code,
                live: !terminal || is_running_state(envelope.execution_state.as_deref()),
            };
            return ToolEvent::new(&item.item_id, kind, target, status).verbs(verbs).body(body);
        }
    }
    let status = if visible.starts_with("tool denied:") { ToolStatus::Cancelled } else { tool_status(&item.status) };
    let lines = split_lines(visible);
    let body = match &kind {
        ToolKind::Mcp { server, .. } if server != "muse" => ToolBody::Mcp {
            params: mcp_params(&kind, item.args.as_deref()),
            result_json: pretty_json_object(visible).unwrap_or_else(|| visible.to_owned()),
        },
        ToolKind::Read => ToolBody::Read { lines: lines.len(), output_lines: lines },
        ToolKind::Search => match search_hits(&lines) {
            Some(hits) => ToolBody::Search { hits },
            None => ToolBody::Shell { output_lines: lines, exit_code: item.exit_code, live: !terminal },
        },
        _ => match pretty_json_object(visible) {
            Some(result_json) => {
                ToolBody::Mcp { params: mcp_params(&kind, item.args.as_deref()), result_json }
            }
            None => ToolBody::Shell {
                output_lines: lines,
                exit_code: item.exit_code,
                live: !terminal,
            },
        },
    };
    ToolEvent::new(&item.item_id, kind, target, status).verbs(verbs).body(body)
}

/// A shell result carried as one JSON object rather than as plain text: the
/// classic shape painted raw in the transcript (`command`, `description`,
/// `exit_code`, `terminal_status`, an output field), or an interactive-exec
/// result (`bash_input` polls and kin) carrying visible text with no
/// `command`, plus optional `exit_code`/`execution_state`/`status`.
struct ShellEnvelope {
    command: String,
    description: String,
    output: String,
    exit_code: Option<i32>,
    terminal_status: Option<String>,
    execution_state: Option<String>,
}

/// Parse a shell JSON envelope, or `None` for anything else — in particular
/// for plain-text output and for JSON without an output field, which take the
/// generic pretty-printed path instead.
///
/// Only Shell-kind tools reach this, so a `text`/`result` key on any other
/// tool still takes the generic path.
fn shell_envelope(visible: &str) -> Option<ShellEnvelope> {
    let object = serde_json::from_str::<Value>(visible.trim()).ok()?;
    let object = object.as_object()?;
    let output = shell_output_text(object)?;
    Some(ShellEnvelope {
        command: object.get("command").and_then(Value::as_str).unwrap_or_default().to_owned(),
        description: object
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        output,
        exit_code: object
            .get("exit_code")
            .and_then(Value::as_i64)
            .and_then(|code| i32::try_from(code).ok()),
        terminal_status: object.get("terminal_status").and_then(Value::as_str).map(str::to_owned),
        execution_state: object
            .get("execution_state")
            .or_else(|| object.get("status"))
            .and_then(Value::as_str)
            .map(str::to_owned),
    })
}

/// The visible text of a shell JSON object: the first string-valued output
/// field. `stdout` and `stderr` combine; `result`/`chunk`/`text` are the
/// interactive-exec carriers. A non-string payload (a nested result object)
/// is not visible text — it takes the generic pretty-printed path.
fn shell_output_text(object: &serde_json::Map<String, Value>) -> Option<String> {
    if let Some(output) = object.get("output").and_then(Value::as_str) {
        return Some(output.to_owned());
    }
    match (
        object.get("stdout").and_then(Value::as_str),
        object.get("stderr").and_then(Value::as_str),
    ) {
        (Some(stdout), Some(stderr)) if !stderr.is_empty() => {
            return Some(format!("{stdout}\n{stderr}"));
        }
        (Some(stdout), _) => return Some(stdout.to_owned()),
        (None, Some(stderr)) => return Some(stderr.to_owned()),
        (None, None) => {}
    }
    for key in ["result", "chunk", "text"] {
        if let Some(text) = object.get(key).and_then(Value::as_str) {
            return Some(text.to_owned());
        }
    }
    None
}

/// An interactive-exec `execution_state`/`status` meaning output may still
/// arrive: the card stays live.
fn is_running_state(state: Option<&str>) -> bool {
    let Some(state) = state else { return false };
    matches!(
        state.to_ascii_lowercase().as_str(),
        "running" | "active" | "inprogress" | "in_progress" | "started"
    )
}

/// A shell card's status from the envelope's own liveness and exit code,
/// falling back to the execution and terminal states. `running` stays live
/// even on a terminal poll; a finished call with no code said nothing went
/// wrong.
fn envelope_status(
    terminal: bool,
    exit_code: Option<i32>,
    terminal_status: Option<&str>,
    exec_state: Option<&str>,
) -> ToolStatus {
    if is_running_state(exec_state) {
        return ToolStatus::Running;
    }
    if !terminal {
        return ToolStatus::Running;
    }
    if let Some(code) = exit_code {
        return if code == 0 { ToolStatus::Success } else { ToolStatus::Error };
    }
    for state in [exec_state, terminal_status].into_iter().flatten() {
        match state.to_ascii_lowercase().as_str() {
            // The envelope is a run's own report, so what it calls cancelled
            // was stopped while it ran: "Ran", never "Denied" (F-208).
            "cancelled" | "canceled" => return ToolStatus::Error,
            "failed" | "failure" | "error" | "timedout" => return ToolStatus::Error,
            "completed" | "complete" | "done" | "exited" => return ToolStatus::Success,
            _ => {}
        }
    }
    ToolStatus::Success
}

/// A command as a one-line card title: first line, overlong commands cut with
/// an ellipsis. `None` when there is no command at all.
fn elide_command(command: &str) -> Option<String> {
    let first = command.lines().next()?.trim();
    if first.is_empty() {
        return None;
    }
    const MAX: usize = 120;
    if first.chars().count() <= MAX {
        return Some(first.to_owned());
    }
    let cut: String = first.chars().take(MAX - 1).collect();
    Some(format!("{cut}…"))
}

/// Model-routing metadata that must never reach a user-visible card body,
/// stripped recursively before any JSON result is pretty-printed. One list:
/// extend here, not at the call sites.
const MODEL_ONLY_KEYS: [&str; 7] = [
    "model_guidance",
    "chunk_id",
    "work_id",
    "original_output_tokens",
    "yield_time_ms",
    "session_id",
    "execution_state",
];

/// Drop every [`MODEL_ONLY_KEYS`] entry from `value`, descending into nested
/// objects and arrays.
fn strip_model_only_keys(value: &mut Value) {
    match value {
        Value::Object(map) => {
            for key in MODEL_ONLY_KEYS {
                map.remove(key);
            }
            for value in map.values_mut() {
                strip_model_only_keys(value);
            }
        }
        Value::Array(items) => {
            for value in items {
                strip_model_only_keys(value);
            }
        }
        _ => {}
    }
}

/// Pretty-print a JSON object/array result, or `None` when the text is not
/// one. Bare strings and numbers are not results worth a code body.
/// Model-only keys are stripped first; an object left empty by that reads as
/// "(no output)", never `{}`.
fn pretty_json_object(visible: &str) -> Option<String> {
    let mut value: Value = serde_json::from_str(visible.trim()).ok()?;
    if !matches!(value, Value::Object(_) | Value::Array(_)) {
        return None;
    }
    strip_model_only_keys(&mut value);
    if matches!(&value, Value::Object(map) if map.is_empty()) {
        return Some("(no output)".to_owned());
    }
    serde_json::to_string_pretty(&value).ok()
}

/// First 80 chars of an interactive-exec tool's input text, for the card
/// title. The tool name itself never names what happened, so this is the
/// target when there is no `command`.
fn input_snippet(parsed: &Option<Value>) -> Option<String> {
    let text = parsed
        .as_ref()?
        .get("input")
        .or_else(|| parsed.as_ref()?.get("text"))
        .or_else(|| parsed.as_ref()?.get("chunk"))
        .and_then(Value::as_str)?;
    Some(text.chars().take(80).collect())
}

/// A tool's verbatim args as name/value pairs for a generic body. Values are
/// shortened to one line: the body shows the shape of the call, the result
/// carries the detail.
fn mcp_params(kind: &ToolKind, args: Option<&str>) -> Vec<(String, String)> {
    let Some(args) = args else { return Vec::new() };
    let Ok(Value::Object(map)) = serde_json::from_str(args) else { return Vec::new() };
    map.into_iter()
        .map(|(key, value)| {
            let text = match &value {
                Value::String(text) => text.clone(),
                _ => value.to_string(),
            };
            // docs/90 F-354: a worker's answer is read in its chat, so it
            // stays whole; so do the arguments of a tool run by name, which
            // say what that tool was called with.
            let whole = matches!((kind, key.as_str()), (ToolKind::Mcp { tool, .. }, "result") if tool.ends_with("report"))
                || matches!((kind, key.as_str()), (ToolKind::Mcp { tool, .. }, "arguments") if tool.ends_with("tool_run") || tool.ends_with("tool_search"));
            let shown = if whole { text } else { elide_command(&text).unwrap_or_default() };
            (key, shown)
        })
        .collect()
}

/// `path:line:text` on every non-empty line, or nothing.
fn search_hits(lines: &[String]) -> Option<Vec<SearchHit>> {
    let mut hits = Vec::new();
    for line in lines {
        if line.trim().is_empty() {
            continue;
        }
        let (path, rest) = line.split_once(':')?;
        let (number, snippet) = rest.split_once(':')?;
        let line_no: u32 = number.trim().parse().ok()?;
        hits.push(SearchHit { path: path.to_owned(), line: line_no, snippet: snippet.trim().to_owned() });
    }
    (!hits.is_empty()).then_some(hits)
}

fn compaction_text(item: &msp::Item) -> String {
    let before = item.tokens_before.unwrap_or(0);
    let after = item.tokens_after.unwrap_or(0);
    let trigger = item
        .trigger
        .as_ref()
        .and_then(|t| t.as_wire())
        .unwrap_or("auto");
    format!("Context compacted · {before} → {after} tokens · {trigger}")
}

fn split_lines(text: &str) -> Vec<String> {
    if text.is_empty() {
        return Vec::new();
    }
    text.trim_end_matches('\n').split('\n').map(str::to_owned).collect()
}

fn approval_scope(scope: &msp::ApprovalChoiceScope) -> ApprovalScope {
    match scope {
        msp::ApprovalChoiceScope::Once => ApprovalScope::ThisCommand,
        msp::ApprovalChoiceScope::Session => ApprovalScope::ThisSession,
        msp::ApprovalChoiceScope::LocalPersistent => ApprovalScope::ThisWorktree,
        _ => ApprovalScope::ThisCommand,
    }
}

fn approval_decision(decision: &msp::ApprovalDecision) -> aui_protocol::ApprovalDecision {
    use aui_protocol::ApprovalDecision as Ui;
    match decision {
        msp::ApprovalDecision::Approved => Ui::Once,
        msp::ApprovalDecision::ApprovedForSession => Ui::ApprovedForSession,
        msp::ApprovalDecision::ApprovedPolicyAmendment => Ui::PolicyAmendment,
        msp::ApprovalDecision::Denied => Ui::Deny,
        msp::ApprovalDecision::DeniedPolicyAmendment => Ui::DeniedPolicyAmendment,
        msp::ApprovalDecision::TimedOut => Ui::TimedOut,
        _ => Ui::Abort,
    }
}

/// The card's body kind, from the approval's kind/tool on the wire: a shell
/// subject (or a terminal executor) reads as a command, file access as a
/// file write, and everything else — network, processes, tools, MCP — as
/// other.
fn approval_body_kind(request: &msp::ApprovalRequestParams) -> ApprovalBodyKind {
    if is_terminal_tool(approval::mcp_name(&request.tool_name).1) {
        return ApprovalBodyKind::Command;
    }
    match request.subject.kind.as_str() {
        "shell" => ApprovalBodyKind::Command,
        "fileAccess" => ApprovalBodyKind::FileWrite,
        _ => match request.tool_name.as_str() {
            "bash" | "shell" => ApprovalBodyKind::Command,
            "write" | "write_file" | "create" | "create_file" | "edit" | "edit_file"
            | "str_replace" | "apply_patch" => ApprovalBodyKind::FileWrite,
            _ => ApprovalBodyKind::Other,
        },
    }
}

/// The server's choices for this stage, restated in the one approval
/// vocabulary (docs/82 5.5): Once, This session, Always here, Deny — the
/// first native choice of each kept with its own id, rule preview and
/// feedback field, every other one (a refusal written into a rule, a
/// second "always" variant) not offered. The title says what is asked;
/// the buttons never carry the server's own words.
pub fn approval_choices(request: &msp::ApprovalRequestParams) -> Vec<ApprovalChoice> {
    let native: Vec<ApprovalChoice> = request
        .available_choices
        .iter()
        .map(|choice| ApprovalChoice {
            id: choice.choice_id.clone(),
            label: choice.label.clone(),
            decision: approval_decision(&choice.decision),
            scope: approval_scope(&choice.scope),
            rule_preview: choice.rule_preview.clone(),
            accepts_feedback: choice.accepts_feedback.unwrap_or(false),
        })
        .collect();
    // Muse's standing answers cover a tool whatever it is called with. One of
    // Baaz's that acts (a terminal command, a commit) is asked about each
    // time: a yes to `ls` is none to what runs next (F-235).
    let args = serde_json::from_str(&request.raw_args).unwrap_or(Value::Null);
    let acts = mcp_bridge::classes::baaz_tool_named(&request.tool_name)
        .and_then(|tool| mcp_bridge::classes::entry_for_call(tool, &args))
        .is_some_and(|entry| entry.class != mcp_bridge::classes::ToolClass::Read);
    let offered = native.into_iter().filter(|choice| !acts || choice.scope == ApprovalScope::ThisCommand).collect::<Vec<_>>();
    provider::ApprovalAnswer::restate(&offered)
}

/// What a tool call with no command, path or target of its own would do:
/// a terminal run's command, else the tool and its arguments.
fn tool_subject(request: &msp::ApprovalRequestParams) -> String {
    let Ok(args) = serde_json::from_str::<Value>(&request.raw_args) else { return request.raw_args.clone() };
    let (server, tool) = approval::mcp_name(&request.tool_name);
    match args.get("command").and_then(Value::as_str) {
        Some(command) if is_terminal_tool(tool) => command.trim().to_owned(),
        _ => approval::call_subject(server, tool, &args),
    }
}

fn approval_block(
    request: &msp::ApprovalRequestParams,
    state: ApprovalState,
    resolved_by: Option<ResolvedBy>,
    feedback: Option<String>,
) -> Block {
    let subject_stages = request.subject.stages.clone().unwrap_or_default();
    let stages: Vec<ApprovalStage> = subject_stages
        .iter()
        .map(|stage| ApprovalStage {
            position: stage.position,
            total: stage.total_stages,
            argv: stage.argv.clone(),
            argv_complete: stage.argv_complete,
            resolved: stage.resolution.kind != "unresolved",
            suggested_rule: stage.suggested_prefix.as_ref().map(|p| p.label.clone()),
        })
        .collect();
    let current_stage = Some(request.current_requirement_id.source_index as usize)
        .filter(|index| *index < stages.len());
    let choices = approval_choices(request);
    let scope = choices
        .iter()
        .find(|choice| choice.scope != ApprovalScope::ThisCommand)
        .map(|choice| choice.scope)
        .unwrap_or(ApprovalScope::ThisCommand);
    let rule = choices.iter().find_map(|choice| choice.rule_preview.clone());
    // The subject of an MCP tool's request names nothing it would do; its
    // arguments do (F-174).
    let command = request
        .subject
        .command
        .clone()
        .or_else(|| request.subject.path.clone())
        .or_else(|| request.subject.target.clone())
        .filter(|subject| !subject.trim().is_empty())
        .unwrap_or_else(|| tool_subject(request));
    Block::Approval {
        id: request.approval_id.clone(),
        tool: request.tool_name.clone(),
        command,
        reason: String::new(),
        cwd: request.subject.workspace_root.clone().unwrap_or_default(),
        capabilities: Vec::new(),
        scope,
        body_kind: approval_body_kind(request),
        state,
        rule,
        choices,
        stages,
        current_stage,
        badges: ApprovalBadges {
            protected_write: request.protected_write,
            judge_escalated: request.judge_escalated,
        },
        feedback,
        resolved_by,
        changes: pending_changes(request),
    }
}

/// What a `write_file` or `edit_file` ask would do to its file, from the
/// call's own arguments; nothing for any other tool.
fn pending_changes(request: &msp::ApprovalRequestParams) -> Vec<Diff> {
    let args: Value = serde_json::from_str(&request.raw_args).unwrap_or(Value::Null);
    let text = |key: &str| args.get(key).and_then(Value::as_str);
    let path = text("path").or(request.subject.path.as_deref()).unwrap_or_default();
    match (request.tool_name.as_str(), text("content"), text("find"), text("replace")) {
        ("write_file", Some(content), ..) => vec![transcript_core::diff::pending(path, &[(None, content)])],
        ("edit_file", _, Some(find), replace) => vec![transcript_core::diff::pending(path, &[(Some(find), replace.unwrap_or_default())])],
        _ => Vec::new(),
    }
}

fn question_block(
    request: &msp::UserInputRequestParams,
    question: &msp::UserInputQuestion,
    answer: Option<Answer>,
) -> Block {
    Block::Question {
        // One request may carry several questions, so the block id names both.
        id: format!("{}:{}", request.user_input_id, question.id),
        prompt: question.question.clone(),
        subtitle: String::new(),
        header: question.header.clone(),
        options: question
            .options
            .iter()
            .enumerate()
            .map(|(index, option)| QuestionOption {
                label: option.label.clone(),
                description: option.description.clone().unwrap_or_default(),
                key: (index + 1).to_string(),
                preview: option.preview.as_ref().map(|preview| QuestionPreview {
                    content: preview.content.clone(),
                    format: preview.format.clone(),
                }),
            })
            .collect(),
        multi: matches!(question.selection.mode, msp::UserInputSelectionMode::Multiple),
        // MSP has no "Other" row: free text is `freeText` on an answer, and the
        // "let me explain instead" path is `userInput/clarify`.
        allow_other: false,
        answer,
        timeout_ms: request.auto_resolution_ms,
    }
}

/// Turn a settlement into the answer the card renders. Answers key on the option
/// **label**, not an index, so the labels are resolved back to indices here.
fn answer_for(question: &msp::UserInputQuestion, settled: &msp::UserInputSettledParams) -> Answer {
    if matches!(settled.outcome, msp::UserInputOutcome::Interrupted | msp::UserInputOutcome::Aborted) {
        return not_answered();
    }
    let index_of = |label: &str| question.options.iter().position(|o| o.label == label);
    let mut answer = Answer::default();
    for given in &settled.answers {
        if given.question_id != question.id {
            continue;
        }
        if let Some(label) = &given.selected_label {
            answer.selected.extend(index_of(label));
        }
        for label in given.selected_labels.iter().flatten() {
            answer.selected.extend(index_of(label));
        }
        if let Some(text) = &given.free_text {
            answer.other = Some(text.clone());
        }
    }
    if let Some(clarification) = &settled.clarification {
        answer.other = Some(clarification.content.clone());
    }
    answer
}

#[cfg(test)]
mod tests {
    /// Each chip mode selects its own built-in profile: Full access the
    /// unsandboxed one, Ask the human reviewer, never the judge's default.
    #[test]
    fn each_mode_selects_its_own_permission_profile() {
        use aui_protocol::PermissionMode as M;
        assert_eq!(super::permission_profile(M::AllowAll), ":unrestricted");
        assert_eq!(super::permission_profile(M::OnRequest), ":auto-review");
        assert_eq!(super::permission_profile(M::PromptUnmatched), ":ask-me");
        assert_eq!(super::permission_profile(M::DenyUnmatched), ":read-only");
    }

    use super::*;
    use transcript_core::{TERMINAL_RAN_VERB, TERMINAL_RUNNING_VERB};

    fn started(fold: &mut MuseFold, session_id: &str) {
        fold.apply(MuseEvent::Notification {
            method: "session/started".to_owned(),
            params: serde_json::json!({ "session": { "sessionId": session_id } }),
            cursor: None,
            session_id: Some(session_id.to_owned()),
        });
    }

    #[test]
    fn a_pinned_session_outlives_any_number_of_others() {
        let mut fold = MuseFold::new();
        started(&mut fold, "followed");
        fold.pin("followed");
        for index in 0..SESSION_CACHE_LIMIT * 3 {
            started(&mut fold, &format!("s-{index}"));
        }
        assert!(fold.session("followed").is_some(), "the pinned session is kept");
        assert_eq!(fold.session_ids().count(), SESSION_CACHE_LIMIT + 1, "the others still bound");
        fold.unpin("followed");
        started(&mut fold, "next");
        assert!(fold.session("followed").is_none(), "unpinned, it is the oldest again");
    }

    #[test]
    fn a_fold_keeps_only_its_most_recent_sessions() {
        let mut fold = MuseFold::new();
        for index in 0..SESSION_CACHE_LIMIT + 3 {
            started(&mut fold, &format!("s-{index}"));
        }
        let kept: Vec<&str> = fold.session_ids().collect();
        assert_eq!(kept.len(), SESSION_CACHE_LIMIT, "the bound holds");
        assert!(!kept.contains(&"s-0"), "the oldest session was evicted");
        assert!(
            kept.contains(&format!("s-{}", SESSION_CACHE_LIMIT + 2).as_str()),
            "the session just touched is kept"
        );
    }

    #[test]
    fn a_re_touched_session_survives_the_bound() {
        let mut fold = MuseFold::new();
        started(&mut fold, "keep");
        for index in 0..SESSION_CACHE_LIMIT {
            started(&mut fold, &format!("s-{index}"));
            started(&mut fold, "keep");
        }
        assert!(fold.session("keep").is_some(), "the active session is never the eviction");
    }

    #[test]
    fn closing_a_session_drops_its_fold() {
        let mut fold = MuseFold::new();
        started(&mut fold, "a");
        started(&mut fold, "b");
        fold.close_session("a");
        assert!(fold.session("a").is_none());
        assert!(fold.session("b").is_some());
        fold.close_session("a");
    }

    #[test]
    fn a_removed_turn_takes_its_cached_slots_with_it() {
        let mut fold = MuseFold::new();
        let session = "s";
        started(&mut fold, session);
        let item = serde_json::json!({
            "item": {
                "itemId": "i-1",
                "turnId": "t-1",
                "kind": "toolCall",
                "status": "completed",
                "revision": 1,
                "tool": "shell",
                "commandText": "ls",
            }
        });
        fold.apply(MuseEvent::Notification {
            method: "item/completed".to_owned(),
            params: item,
            cursor: None,
            session_id: Some(session.to_owned()),
        });
        assert!(fold.sessions["s"].builder.turn_of(&item_key("i-1")).is_some(), "the tool card is filed");
        fold.apply(MuseEvent::Notification {
            method: "turn/retracted".to_owned(),
            params: serde_json::json!({ "turnId": "t-1", "commandId": "c-1" }),
            cursor: None,
            session_id: Some(session.to_owned()),
        });
        assert!(fold.sessions["s"].builder.turn_of(&item_key("i-1")).is_none(), "and goes with the turn");
    }

    fn complete_item(item_id: &str, turn_id: &str, kind: &str, status: &str, revision: u32, recorded_at: Option<&str>) -> Value {
        let mut item = serde_json::json!({
            "itemId": item_id,
            "turnId": turn_id,
            "kind": kind,
            "status": status,
            "revision": revision,
        });
        if let Some(at) = recorded_at {
            item["recordedAt"] = Value::String(at.to_owned());
        }
        serde_json::json!({ "item": item })
    }

    #[test]
    fn a_user_turn_carries_the_wire_clock() {
        let mut fold = MuseFold::new();
        started(&mut fold, "s");
        fold.apply(MuseEvent::Notification {
            method: "item/completed".to_owned(),
            params: complete_item("m-1", "t-1", "userMessage", "completed", 1, Some("2026-09-09T07:23:19.200000Z")),
            cursor: None,
            session_id: Some("s".to_owned()),
        });
        let session = fold.sessions["s"].builder.session();
        let turn = session.turns.iter().find(|turn| turn.id() == "m-1").expect("user turn");
        assert_eq!(turn.timestamp(), Some(1_788_938_599_200));
    }

    #[test]
    fn a_turn_without_a_wire_clock_stays_untimed() {
        let mut fold = MuseFold::new();
        started(&mut fold, "s");
        fold.apply(MuseEvent::Notification {
            method: "item/completed".to_owned(),
            params: complete_item("m-1", "t-1", "userMessage", "completed", 1, None),
            cursor: None,
            session_id: Some("s".to_owned()),
        });
        let session = fold.sessions["s"].builder.session();
        let turn = session.turns.iter().find(|turn| turn.id() == "m-1").expect("user turn");
        assert_eq!(turn.timestamp(), None);
    }

    #[test]
    fn a_turn_keeps_the_durable_stamp_not_the_ephemeral_one() {
        let mut fold = MuseFold::new();
        started(&mut fold, "s");
        for (method, status, revision, at) in [
            ("item/started", "inProgress", 1, "2026-09-09T07:23:19.000000Z"),
            ("item/completed", "completed", 2, "2026-09-09T07:23:19.200000Z"),
        ] {
            let params = serde_json::json!({
                "item": {
                    "itemId": "i-1",
                    "turnId": "t-1",
                    "kind": "agentMessage",
                    "status": status,
                    "revision": revision,
                    "text": "done",
                    "recordedAt": at,
                }
            });
            fold.apply(MuseEvent::Notification {
                method: method.to_owned(),
                params,
                cursor: None,
                session_id: Some("s".to_owned()),
            });
        }
        let session = fold.sessions["s"].builder.session();
        let turn = session.turns.iter().find(|turn| turn.id() == "t-1").expect("assistant turn");
        assert_eq!(turn.timestamp(), Some(1_788_938_599_200));
    }

    /// B12: a reasoning trace reads real elapsed — the `recordedAt` span
    /// from first sighting to the terminal revision — not a frozen zero.
    #[test]
    fn reasoning_elapsed_comes_from_item_timings() {
        let mut fold = MuseFold::new();
        started(&mut fold, "s");
        for (method, revision, at) in [
            ("item/started", 1, "2026-09-09T07:23:19.000000Z"),
            ("item/completed", 2, "2026-09-09T07:23:24.000000Z"),
        ] {
            let params = serde_json::json!({
                "item": {
                    "itemId": "r-1",
                    "turnId": "t-1",
                    "kind": "reasoning",
                    "status": "completed",
                    "revision": revision,
                    "text": "thinking it over",
                    "recordedAt": at,
                }
            });
            fold.apply(MuseEvent::Notification {
                method: method.to_owned(),
                params,
                cursor: None,
                session_id: Some("s".to_owned()),
            });
        }
        let session = fold.sessions["s"].builder.session();
        let mut elapsed = Vec::new();
        for turn in &session.turns {
            if let Turn::Assistant { blocks, .. } = turn {
                for block in blocks {
                    if let Block::Thinking { elapsed_ms, .. } = block {
                        elapsed.push(*elapsed_ms);
                    }
                }
            }
        }
        assert_eq!(elapsed, [5_000], "the 5 s span between the revisions: {elapsed:?}");
    }

    /// Live 2026-12-03: two summary parts streamed as one run-on sentence
    /// ("decoding logic.Extending validation"); each is a paragraph, as the
    /// settled item reads.
    #[test]
    fn a_new_summary_part_streams_as_its_own_paragraph() {
        let mut fold = MuseFold::new();
        started(&mut fold, "s");
        let send = |fold: &mut MuseFold, method: &str, params: serde_json::Value| {
            fold.apply(MuseEvent::Notification { method: method.to_owned(), params, cursor: None, session_id: Some("s".to_owned()) });
        };
        let item = serde_json::json!({ "itemId": "r-1", "turnId": "t-1", "kind": "reasoning", "status": "inProgress", "revision": 1 });
        send(&mut fold, "item/started", serde_json::json!({ "item": item }));
        for (field, delta) in [("summary.0", "Reading "), ("summary.0", "main."), ("summary.1", "Checking "), ("summary.1", "names.")] {
            send(&mut fold, "item/delta", serde_json::json!({ "itemId": "r-1", "field": field, "delta": delta, "sessionId": "s" }));
        }
        let traces: Vec<String> = fold.sessions["s"].builder.session().turns.iter().filter_map(|turn| match turn {
            Turn::Assistant { blocks, .. } => Some(blocks),
            _ => None,
        }).flatten().filter_map(|block| match block {
            Block::Thinking { text, .. } => Some(text.clone()),
            _ => None,
        }).collect();
        assert_eq!(traces, ["Reading main.\n\nChecking names."]);
    }

    #[test]
    fn command_text_stops_at_its_cap() {
        let mut fold = MuseFold::new();
        for index in 0..COMMAND_TEXT_CAP + 10 {
            fold.record_command("s", &format!("c-{index}"), "hello");
        }
        let side = fold.side("s").expect("session exists");
        assert_eq!(side.command_text.len(), COMMAND_TEXT_CAP);
        assert!(!side.command_text.contains_key("c-0"), "the oldest went first");
        assert!(side.command_text.contains_key(&format!("c-{}", COMMAND_TEXT_CAP + 9)));
    }

    #[test]
    fn a_queued_submission_keeps_its_text_past_the_cap() {
        let mut fold = MuseFold::new();
        fold.record_queued("s", "t-q", "c-q", "the queued prompt");
        for index in 0..COMMAND_TEXT_CAP + 10 {
            fold.record_command("s", &format!("c-{index}"), "hello");
        }
        let side = fold.side("s").expect("session exists");
        let queued = side.queued_turn("t-q").expect("still queued");
        assert_eq!(side.queued_text(queued), "the queued prompt");
    }

    #[test]
    fn a_known_cancel_reason_becomes_its_sentence() {
        assert_eq!(cancellation_text("cancel:superseded"), "A newer message replaced this reply.");
        // docs/90 7.1: the person's own Stop is the one row every provider draws.
        assert_eq!(cancellation_text("cancel:user"), provider::facts::STOPPED_TEXT);
        assert_eq!(cancellation_text("interrupt:user"), provider::facts::STOPPED_TEXT);
        assert_eq!(cancellation_text("cancelled during model step"), provider::facts::STOPPED_TEXT);
    }

    #[test]
    fn an_unknown_log_token_is_not_printed_on_the_marker() {
        assert_eq!(cancellation_text("cancel:something_new"), "Turn cancelled");
    }

    #[test]
    fn an_unknown_short_reason_is_kept_verbatim() {
        assert_eq!(cancellation_text("the host is going down"), "the host is going down");
    }

    #[test]
    fn an_unknown_long_reason_is_truncated() {
        let reason = "x".repeat(CANCEL_REASON_CAP + 50);
        let text = cancellation_text(&reason);
        assert_eq!(text.chars().count(), CANCEL_REASON_CAP + 1, "cap plus the ellipsis mark");
        assert!(text.ends_with('…'));
    }

    #[test]
    fn a_repeated_backfill_item_folds_to_nothing() {
        // A top-up page overlaps the live suffix it was paged past, so the
        // same `item/completed` can arrive twice. The revision rule makes the
        // second fold a no-op rather than a duplicate card.
        let mut fold = MuseFold::new();
        let session = "s";
        started(&mut fold, session);
        let event = || MuseEvent::Notification {
            method: "item/completed".to_owned(),
            params: serde_json::json!({
                "item": {
                    "itemId": "i-1",
                    "turnId": "t-1",
                    "kind": "toolCall",
                    "status": "completed",
                    "revision": 1,
                    "tool": "shell",
                    "commandText": "ls",
                }
            }),
            cursor: Some("v:s:1".to_owned()),
            session_id: Some(session.to_owned()),
        };
        assert!(!fold.apply(event()).is_empty(), "the first fold draws the card");
        let turns = fold.session(session).map(|s| s.turns.len()).unwrap_or(0);
        assert!(fold.apply(event()).is_empty(), "the repeat folds to nothing");
        assert_eq!(
            fold.session(session).map(|s| s.turns.len()).unwrap_or(0),
            turns,
            "and adds no second turn"
        );
    }

    fn token_usage_event(turn_id: &str, usage: Value) -> MuseEvent {
        MuseEvent::Notification {
            method: "session/tokenUsage".to_owned(),
            params: serde_json::json!({ "turnId": turn_id, "promptTokens": 10, "usage": usage }),
            cursor: None,
            session_id: Some("s".to_owned()),
        }
    }

    fn open_assistant_turn(fold: &mut MuseFold, item_id: &str, turn_id: &str) {
        fold.apply(MuseEvent::Notification {
            method: "item/completed".to_owned(),
            params: serde_json::json!({
                "item": {
                    "itemId": item_id,
                    "turnId": turn_id,
                    "kind": "agentMessage",
                    "status": "completed",
                    "revision": 1,
                    "text": "working",
                }
            }),
            cursor: None,
            session_id: Some("s".to_owned()),
        });
    }

    fn finish_turn(fold: &mut MuseFold, turn_id: &str) {
        fold.apply(MuseEvent::Notification {
            method: "turn/completed".to_owned(),
            params: serde_json::json!({ "turnId": turn_id, "terminal": "completed", "durationMs": 5 }),
            cursor: None,
            session_id: Some("s".to_owned()),
        });
    }

    fn finished_meta(fold: &MuseFold, turn_id: &str) -> TurnMeta {
        let session = fold.sessions["s"].builder.session();
        let turn = session.turns.iter().find(|turn| turn.id() == turn_id).expect("assistant turn");
        match turn {
            Turn::Assistant { meta, .. } => meta.clone(),
            Turn::User { .. } => panic!("expected an assistant turn"),
        }
    }

    #[test]
    fn cache_counters_fill_from_an_event_carrying_them() {
        let mut fold = MuseFold::new();
        started(&mut fold, "s");
        open_assistant_turn(&mut fold, "m-1", "t-1");
        fold.apply(token_usage_event(
            "t-1",
            serde_json::json!({
                "outputTokens": 7,
                "reasoningTokens": 3,
                "cacheReadTokens": 11,
                "cacheWriteTokens": 13,
                "cachedTokens": 17,
            }),
        ));
        finish_turn(&mut fold, "t-1");
        let meta = finished_meta(&fold, "t-1");
        assert_eq!(meta.cache_read_tokens, Some(11));
        assert_eq!(meta.cache_write_tokens, Some(13));
        assert_eq!(meta.cached_tokens, 17);
    }

    #[test]
    fn missing_cache_keys_stay_unknown_not_zero() {
        let mut fold = MuseFold::new();
        started(&mut fold, "s");
        open_assistant_turn(&mut fold, "m-1", "t-1");
        fold.apply(token_usage_event("t-1", serde_json::json!({ "outputTokens": 7 })));
        finish_turn(&mut fold, "t-1");
        let meta = finished_meta(&fold, "t-1");
        assert_eq!(meta.cache_read_tokens, None, "unknown is not zero");
        assert_eq!(meta.cache_write_tokens, None, "unknown is not zero");
        assert_ne!(meta.cache_read_tokens, Some(0));
        assert_ne!(meta.cache_write_tokens, Some(0));
        assert_eq!(meta.cached_tokens, 0);
    }

    #[test]
    fn absent_then_present_merges_to_some() {
        // The easy mistake is overwriting: the second event's `Some(5)`
        // must survive the first event's absence, not be cleared by it —
        // and absence first must not pin the accumulator to `None`.
        let mut fold = MuseFold::new();
        started(&mut fold, "s");
        open_assistant_turn(&mut fold, "m-1", "t-1");
        fold.apply(token_usage_event("t-1", serde_json::json!({ "outputTokens": 1 })));
        fold.apply(token_usage_event(
            "t-1",
            serde_json::json!({ "outputTokens": 2, "cacheReadTokens": 5 }),
        ));
        finish_turn(&mut fold, "t-1");
        let meta = finished_meta(&fold, "t-1");
        assert_eq!(meta.cache_read_tokens, Some(5));
        assert_eq!(meta.cache_write_tokens, None, "never carried, still unknown");
    }

    #[test]
    fn present_cache_values_sum_across_events() {
        let mut fold = MuseFold::new();
        started(&mut fold, "s");
        open_assistant_turn(&mut fold, "m-1", "t-1");
        fold.apply(token_usage_event(
            "t-1",
            serde_json::json!({
                "outputTokens": 1,
                "cacheReadTokens": 4,
                "cacheWriteTokens": 1,
                "cachedTokens": 10,
            }),
        ));
        fold.apply(token_usage_event(
            "t-1",
            serde_json::json!({
                "outputTokens": 2,
                "cacheReadTokens": 6,
                "cacheWriteTokens": 2,
                "cachedTokens": 20,
            }),
        ));
        finish_turn(&mut fold, "t-1");
        let meta = finished_meta(&fold, "t-1");
        assert_eq!(meta.cache_read_tokens, Some(10));
        assert_eq!(meta.cache_write_tokens, Some(3));
        assert_eq!(meta.cached_tokens, 30);
    }

    fn tool_call_item(item_id: &str, revision: u32, status: &str, summary: Option<Value>) -> Value {
        let mut item = serde_json::json!({
            "itemId": item_id,
            "turnId": "t-1",
            "kind": "toolCall",
            "status": status,
            "revision": revision,
            "tool": "edit",
        });
        if let Some(summary) = summary {
            item["patchSummary"] = summary;
        }
        serde_json::json!({ "item": item })
    }

    fn apply_item(fold: &mut MuseFold, method: &str, params: Value) {
        fold.apply(MuseEvent::Notification {
            method: method.to_owned(),
            params,
            cursor: None,
            session_id: Some("s".to_owned()),
        });
    }

    fn tool_call_block(fold: &MuseFold, item_id: &str) -> Block {
        let session = fold.sessions["s"].builder.session();
        session
            .turns
            .iter()
            .flat_map(|turn| turn.blocks())
            .find(|block| matches!(block, Block::ToolCall { id, .. } if id == item_id))
            .cloned()
            .expect("tool card")
    }

    #[test]
    fn a_patch_summary_maps_to_diff_stat() {
        let mut fold = MuseFold::new();
        started(&mut fold, "s");
        apply_item(
            &mut fold,
            "item/completed",
            tool_call_item(
                "i-edit-1",
                1,
                "completed",
                Some(serde_json::json!({ "added": 10, "files": 2, "removed": 3 })),
            ),
        );
        match tool_call_block(&fold, "i-edit-1") {
            Block::ToolCall { diff_stat, .. } => assert_eq!(
                diff_stat,
                Some(DiffStat { added: 10, removed: 3, files: 2 }),
                "wire counts map verbatim"
            ),
            block => panic!("expected a tool card, drew {block:?}"),
        }
    }

    #[test]
    fn a_missing_patch_summary_draws_no_chip() {
        let mut fold = MuseFold::new();
        started(&mut fold, "s");
        apply_item(&mut fold, "item/completed", tool_call_item("i-edit-1", 1, "completed", None));
        match tool_call_block(&fold, "i-edit-1") {
            Block::ToolCall { diff_stat, .. } => {
                assert_eq!(diff_stat, None, "no summary on the wire draws no chip");
            }
            block => panic!("expected a tool card, drew {block:?}"),
        }
    }

    #[test]
    fn a_summary_arriving_late_lands_and_sticks() {
        // The summary may first appear on `item/completed` after a
        // summary-less `item/started`, and a later revision that omits it is
        // "no news", not "now zero" — the chip must land, then stay.
        let mut fold = MuseFold::new();
        started(&mut fold, "s");
        apply_item(&mut fold, "item/started", tool_call_item("i-edit-1", 1, "inProgress", None));
        match tool_call_block(&fold, "i-edit-1") {
            Block::ToolCall { diff_stat, .. } => assert_eq!(diff_stat, None),
            block => panic!("expected a tool card, drew {block:?}"),
        }
        apply_item(
            &mut fold,
            "item/completed",
            tool_call_item(
                "i-edit-1",
                2,
                "completed",
                Some(serde_json::json!({ "added": 4, "files": 1, "removed": 2 })),
            ),
        );
        match tool_call_block(&fold, "i-edit-1") {
            Block::ToolCall { diff_stat, .. } => assert_eq!(
                diff_stat,
                Some(DiffStat { added: 4, removed: 2, files: 1 }),
                "the late summary lands"
            ),
            block => panic!("expected a tool card, drew {block:?}"),
        }
        apply_item(&mut fold, "item/updated", tool_call_item("i-edit-1", 3, "completed", None));
        match tool_call_block(&fold, "i-edit-1") {
            Block::ToolCall { diff_stat, .. } => assert_eq!(
                diff_stat,
                Some(DiffStat { added: 4, removed: 2, files: 1 }),
                "absence on an update is no news, not now zero"
            ),
            block => panic!("expected a tool card, drew {block:?}"),
        }
    }

    /// The canned provider turn: the person's turn, one assistant turn with
    /// one text block, and its footer — the same shape
    /// `provider::scripted::ScriptedProvider` emits.
    fn scripted_deltas(text: &str) -> Vec<Delta> {
        let turn_id = "a-1".to_owned();
        vec![
            Delta::TurnStarted {
                turn: Turn::User {
                    id: "u-1".to_owned(),
                    text: text.to_owned(),
                    attachments: Vec::new(),
                    mentions: Vec::new(),
                    timestamp: None,
                },
            },
            Delta::TurnStarted {
                turn: Turn::Assistant {
                    id: turn_id.clone(),
                    blocks: Vec::new(),
                    meta: TurnMeta::default(),
                    timestamp: None,
                },
            },
            Delta::BlockAdded {
                turn_id: turn_id.clone(),
                block: Block::Text { text: format!("echo: {text}"), streaming: false },
            },
            Delta::TurnFinished { turn_id, meta: TurnMeta::default() },
        ]
    }

    #[test]
    fn apply_deltas_creates_the_session_with_the_caller_provider() {
        let mut fold = MuseFold::new();
        assert!(fold.session("s-9").is_none());
        fold.ensure_session("s-9", Provider::Codex, "scripted", "/tmp");
        let session = fold.session("s-9").expect("ensure creates the entry");
        assert_eq!(session.agent, Provider::Codex, "the lane's provider is recorded");
        assert_eq!(session.model, "scripted");
        assert_eq!(session.cwd, "/tmp");
        assert!(session.turns.is_empty());
        assert_eq!(
            fold.side("s-9"),
            Some(&SideState::default()),
            "the provider lane reports nothing into side state"
        );
        // A second caller never re-labels another lane's session.
        fold.ensure_session("s-9", Provider::Muse, "other", "/elsewhere");
        assert_eq!(
            fold.session("s-9").expect("still there").agent,
            Provider::Codex,
            "the first lane keeps the session"
        );
    }

    #[test]
    fn apply_deltas_folds_a_turn_in_order() {
        let mut fold = MuseFold::new();
        fold.ensure_session("s-1", Provider::Codex, String::new(), String::new());
        let landed = fold.apply_deltas("s-1", scripted_deltas("hello"));
        assert_eq!(landed.len(), 4, "every canned delta lands");
        let session = fold.session("s-1").expect("the lane folded a session");
        assert_eq!(session.turns.len(), 2, "the user turn and the assistant turn");
        let texts: Vec<&str> = session
            .turns
            .iter()
            .flat_map(|turn| turn.blocks())
            .filter_map(|block| match block {
                Block::Text { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert!(texts.iter().any(|text| text.contains("echo: hello")), "the scripted reply text folded");
        assert_eq!(
            fold.side("s-1"),
            Some(&SideState::default()),
            "folding deltas leaves side state alone"
        );
    }

    #[test]
    fn apply_deltas_ignores_a_delta_for_an_unknown_turn() {
        let mut fold = MuseFold::new();
        fold.ensure_session("s-1", Provider::Codex, String::new(), String::new());
        fold.apply_deltas("s-1", scripted_deltas("hello"));
        let turns_before = fold.session("s-1").expect("folded").turns.len();
        let landed = fold.apply_deltas(
            "s-1",
            vec![
                Delta::BlockAdded {
                    turn_id: "ghost".to_owned(),
                    block: Block::Text { text: "late".to_owned(), streaming: false },
                },
                Delta::TurnFinished { turn_id: "ghost".to_owned(), meta: TurnMeta::default() },
            ],
        );
        assert!(landed.is_empty(), "a late delta for a gone turn lands nowhere");
        assert_eq!(
            fold.session("s-1").expect("folded").turns.len(),
            turns_before,
            "the transcript is unchanged"
        );
    }

    #[test]
    fn provider_lane_turns_then_a_client_block_lands_in_its_own_turn() {
        // H2b: the provider lane folds its turns through `apply_deltas`, which
        // never minted turn handles — so the next client-authored block (the
        // handoff card, the destination's origin marker) read the provider's
        // user turn at the newborn key's index, `BlockAdded` was refused, and
        // the old `push_block` underflowed `len() - 1` and panicked.
        let mut fold = MuseFold::new();
        fold.ensure_session("s-1", Provider::Codex, String::new(), String::new());
        fold.apply_deltas("s-1", scripted_deltas("hello"));
        let deltas = fold.append_client_block(
            "s-1",
            "card-1",
            Block::Text { text: "handed off".to_owned(), streaming: false },
        );
        assert!(!deltas.is_empty(), "the client block lands");
        let session = fold.session("s-1").expect("folded");
        assert_eq!(session.turns.len(), 3, "provider turns plus the card's own turn");
        assert!(
            matches!(session.turns[0], Turn::User { .. }),
            "the provider's user turn is untouched"
        );
        let card_turn = session.turns.last().expect("a card turn");
        assert_eq!(card_turn.blocks().len(), 1, "the card sits in its own turn");
        assert!(
            card_turn.blocks().iter().any(|block| matches!(
                block,
                Block::Text { text, .. } if text == "handed off"
            )),
            "and it is the block that was sent"
        );
    }

    #[test]
    fn a_terminal_run_folds_to_a_shell_card_not_raw_json() {
        // D51: the card names the command and the tab, carries the exit
        // and the duration, and bodies the run's output — never the raw
        // request/response JSON the generic MCP card would paint.
        let mut fold = MuseFold::new();
        started(&mut fold, "s");
        let result = serde_json::json!({
            "tab": "t1", "block": "t1:0", "status": "exited",
            "exit_code": 0, "duration_ms": 42,
            "output": "hi\n", "truncated_bytes": 0, "cursor": "c:9",
        })
        .to_string();
        fold.apply(MuseEvent::Notification {
            method: "item/completed".to_owned(),
            params: serde_json::json!({ "item": {
                "itemId": "i-term-1", "turnId": "t-1", "kind": "toolCall",
                "status": "completed", "revision": 1, "tool": "terminal_run",
                "callId": "call_i-term-1",
                "args": "{\"command\": \"echo hi\", \"tab\": \"auto\"}",
                "visibleOutput": result, "exitCode": 0, "durationMs": 42,
            }}),
            cursor: None,
            session_id: Some("s".to_owned()),
        });
        let session = fold.sessions["s"].builder.session();
        let card = session.turns.iter().flat_map(|turn| turn.blocks()).find_map(|block| match block {
            Block::ToolCall { id, kind, verb, target, status, duration_ms, body, .. } if id == "i-term-1" => {
                Some((kind.clone(), verb.clone(), target.clone(), *status, *duration_ms, body.clone()))
            }
            _ => None,
        }).expect("terminal tool card");
        assert_eq!(card.0, ToolKind::Shell, "a shell card, not a generic MCP card");
        assert_eq!(card.1, TERMINAL_RAN_VERB);
        assert_eq!(card.2, "echo hi · t1", "the command plus the tab label");
        assert_eq!(card.3, ToolStatus::Success);
        assert_eq!(card.4, Some(42));
        match card.5 {
            ToolBody::Shell { output_lines, exit_code, live } => {
                assert_eq!(output_lines, vec!["hi".to_owned()]);
                assert_eq!(exit_code, Some(0));
                assert!(!live);
            }
            body => panic!("a shell body, not {body:?}"),
        }
    }

    fn tool_item(tool: &str, args: Option<Value>, visible: &str, status: &str) -> msp::Item {
        serde_json::from_value(serde_json::json!({
            "itemId": "i-1",
            "turnId": "t-1",
            "kind": "toolCall",
            "status": status,
            "revision": 1,
            "tool": tool,
            "args": args.map(|args| args.to_string()),
            "visibleOutput": visible,
        }))
        .expect("a test tool item deserialises")
    }

    fn presented(
        tool: &str,
        args: Option<Value>,
        visible: &str,
        terminal: bool,
    ) -> (String, String, ToolStatus, ToolBody) {
        let item = tool_item(tool, args, visible, if terminal { "completed" } else { "inProgress" });
        let (kind, verb, target) =
            tool_shape(&item.tool.clone().unwrap_or_default(), item.args.as_deref());
        let call = tool_presentation(kind, verb, target, &item, terminal).block().as_tool_call().unwrap();
        (call.verb, call.target, call.status, call.body)
    }

    #[test]
    fn a_bash_input_card_shows_only_the_output_lines() {
        let visible = serde_json::json!({
            "session_id": "sess-1",
            "yield_time_ms": 5000,
            "chunk_id": "chunk-9",
            "work_id": "work-3",
            "execution_state": "completed",
            "original_output_tokens": 512,
            "exit_code": 0,
            "output": "line one\nline two",
            "model_guidance": "Poll again with bash_input until done. Never show this to the user.",
        })
        .to_string();
        let args = Some(serde_json::json!({"session_id": "sess-1", "yield_time_ms": 5000}));
        let (verb, target, status, body) = presented("bash_input", args, &visible, true);
        assert_eq!(verb, "Ran", "a human verb, not the tool name");
        assert_ne!(target, "bash_input", "the tool name never leaks into the title");
        assert_eq!(status, ToolStatus::Success);
        let ToolBody::Shell { output_lines, exit_code, live } = body else {
            panic!("an interactive-exec result folds as a shell body");
        };
        assert_eq!(output_lines, vec!["line one".to_owned(), "line two".to_owned()]);
        assert_eq!(exit_code, Some(0));
        assert!(!live);
        let joined = output_lines.join("\n");
        for leaked in [
            "model_guidance",
            "chunk_id",
            "work_id",
            "session_id",
            "yield_time_ms",
            "original_output_tokens",
            "execution_state",
        ] {
            assert!(!joined.contains(leaked), "no model-only key reaches the body: {leaked}");
        }
    }

    #[test]
    fn a_terminal_run_still_open_reads_running() {
        let mut fold = MuseFold::new();
        started(&mut fold, "s");
        fold.apply(MuseEvent::Notification {
            method: "item/started".to_owned(),
            params: serde_json::json!({ "item": {
                "itemId": "i-term-2", "turnId": "t-1", "kind": "toolCall",
                "status": "inProgress", "revision": 1, "tool": "terminal_run",
                "callId": "call_i-term-2",
                "args": "{\"command\": \"sleep 30\", \"wait\": \"none\"}",
            }}),
            cursor: None,
            session_id: Some("s".to_owned()),
        });
        let session = fold.sessions["s"].builder.session();
        let verb = session.turns.iter().flat_map(|turn| turn.blocks()).find_map(|block| match block {
            Block::ToolCall { id, verb, .. } if id == "i-term-2" => Some(verb.clone()),
            _ => None,
        }).expect("open terminal card");
        assert_eq!(verb, TERMINAL_RUNNING_VERB);
    }

    #[test]
    fn apply_deltas_refuses_a_session_it_never_saw() {
        let mut fold = MuseFold::new();
        fold.ensure_session("s-1", Provider::Codex, String::new(), String::new());
        let landed = fold.apply_deltas("stranger", scripted_deltas("hello"));
        assert!(landed.is_empty(), "nothing lands for an unknown session id");
        assert!(
            fold.session("stranger").is_none(),
            "refusing must not mint a session no lane owns"
        );
        assert_eq!(
            fold.session("s-1").expect("folded").turns.len(),
            0,
            "the known session is untouched too"
        );
    }

    #[test]
    fn interactive_exec_carriers_without_a_command_still_fold_as_shell() {
        for (key, text) in [
            ("result", "forty-two"),
            ("chunk", "a chunk of output"),
            ("text", "plain text output"),
            ("stdout", "standard out"),
            ("stderr", "standard error"),
        ] {
            let visible = serde_json::json!({ key: text, "execution_state": "completed" }).to_string();
            let (_, _, status, body) = presented("bash_input", None, &visible, true);
            assert_eq!(status, ToolStatus::Success, "carrier {key}");
            let ToolBody::Shell { output_lines, live, .. } = body else {
                panic!("carrier {key} folds as a shell body");
            };
            assert_eq!(output_lines, vec![text.to_owned()], "carrier {key}");
            assert!(!live, "carrier {key}");
        }
    }

    #[test]
    fn a_nested_model_only_key_is_stripped_from_a_generic_body() {
        let visible = serde_json::json!({
            "estimate_minutes": 12,
            "session_id": "sess-1",
            "detail": {"model_guidance": "secret plan", "steps": ["sweep"]},
        })
        .to_string();
        let (_, _, _, body) = presented("estimate", None, &visible, true);
        let ToolBody::Mcp { result_json, .. } = body else {
            panic!("an unknown tool folds as a generic body");
        };
        assert!(result_json.contains("estimate_minutes"), "user content stays");
        assert!(result_json.contains("sweep"), "nested user content stays");
        assert!(!result_json.contains("model_guidance"), "nested model guidance goes");
        assert!(!result_json.contains("secret plan"), "its value goes too");
        assert!(!result_json.contains("session_id"), "top-level routing keys go");
    }

    #[test]
    fn an_object_emptied_by_stripping_reads_as_no_output() {
        let visible = serde_json::json!({
            "model_guidance": "keep polling",
            "session_id": "sess-1",
            "chunk_id": "c-1",
        })
        .to_string();
        let (_, _, _, body) = presented("estimate", None, &visible, true);
        let ToolBody::Mcp { result_json, .. } = body else {
            panic!("an unknown tool folds as a generic body");
        };
        assert_eq!(result_json, "(no output)", "never a bare object braces pair");
    }

    #[test]
    fn the_classic_command_output_envelope_is_unchanged() {
        let visible = serde_json::json!({
            "command": "ls -la",
            "description": "List workspace files",
            "exit_code": 0,
            "terminal_status": "completed",
            "output": "README.md\nnotes.txt\n",
        })
        .to_string();
        let args = Some(serde_json::json!({"command": "ls -la"}));
        let (verb, target, status, body) = presented("bash", args, &visible, true);
        assert_eq!(verb, "Ran");
        assert_eq!(target, "ls -la");
        assert_eq!(status, ToolStatus::Success);
        let ToolBody::Shell { output_lines, exit_code, live } = body else {
            panic!("the classic envelope stays a shell body");
        };
        assert_eq!(output_lines, vec!["README.md".to_owned(), "notes.txt".to_owned()]);
        assert_eq!(exit_code, Some(0));
        assert!(!live);
    }

    #[test]
    fn interactive_exec_status_follows_liveness_then_exit_code() {
        let running = serde_json::json!({"output": "partial", "execution_state": "running"}).to_string();
        let (_, _, status, body) = presented("bash_input", None, &running, true);
        assert_eq!(status, ToolStatus::Running, "running stays live on a terminal poll");
        let ToolBody::Shell { live, .. } = body else {
            panic!("a running poll folds as a shell body");
        };
        assert!(live, "the live pill stays on while running");

        let done = serde_json::json!({"output": "done", "execution_state": "completed", "exit_code": 0})
            .to_string();
        let (_, _, status, _) = presented("bash_input", None, &done, true);
        assert_eq!(status, ToolStatus::Success);

        let exited = serde_json::json!({"output": "done", "status": "exited"}).to_string();
        let (_, _, status, _) = presented("bash_input", None, &exited, true);
        assert_eq!(status, ToolStatus::Success);

        let failed = serde_json::json!({"output": "boom", "execution_state": "failed", "exit_code": 1})
            .to_string();
        let (_, _, status, body) = presented("bash_input", None, &failed, true);
        assert_eq!(status, ToolStatus::Error);
        let ToolBody::Shell { live, .. } = body else {
            panic!("a failed poll folds as a shell body");
        };
        assert!(!live);

        let open = serde_json::json!({"output": "partial"}).to_string();
        let (_, _, status, _) = presented("bash_input", None, &open, false);
        assert_eq!(status, ToolStatus::Running, "a non-terminal item is live");
    }

    #[test]
    fn input_tools_name_a_human_verb_and_the_input() {
        let (verb, target, _, _) = presented(
            "write_stdin",
            Some(serde_json::json!({"input": "hello into stdin"})),
            "hello into stdin",
            true,
        );
        assert_eq!(verb, "Sent input");
        assert_eq!(target, "hello into stdin");

        let (verb, target, _, _) = presented(
            "exec_command",
            Some(serde_json::json!({"command": "make test"})),
            "ok",
            true,
        );
        assert_eq!(verb, "Ran");
        assert_eq!(target, "make test");

        let long = "x".repeat(200);
        let (verb, target, _, _) = presented(
            "tail_input",
            Some(serde_json::json!({"input": long})),
            "ok",
            true,
        );
        assert_eq!(verb, "Sent input");
        assert_eq!(target, "x".repeat(80), "the title keeps the first 80 chars");
    }

    fn user_item_event(
        fold: &mut MuseFold,
        method: &str,
        item_id: &str,
        revision: u32,
        command_id: &str,
        text: Option<&str>,
        display_text: Option<&str>,
    ) -> Vec<Delta> {
        let mut item = serde_json::json!({
            "itemId": item_id,
            "turnId": "t-1",
            "kind": "userMessage",
            "status": "completed",
            "revision": revision,
            "commandId": command_id,
        });
        if let Some(text) = text {
            item["text"] = Value::String(text.to_owned());
        }
        if let Some(display) = display_text {
            item["displayText"] = Value::String(display.to_owned());
        }
        fold.apply(MuseEvent::Notification {
            method: method.to_owned(),
            params: serde_json::json!({ "item": item }),
            cursor: None,
            session_id: Some("s".to_owned()),
        })
    }

    fn user_turn_text(fold: &MuseFold, item_id: &str) -> String {
        let session = fold.session("s").expect("session exists");
        let mut found = None;
        for turn in &session.turns {
            if let Turn::User { id, text, .. } = turn {
                if id == item_id {
                    assert!(found.is_none(), "exactly one user turn for {item_id}");
                    found = Some(text.clone());
                }
            }
        }
        found.expect("the user turn exists")
    }

    #[test]
    fn a_late_display_text_replaces_the_user_turn_in_place() {
        let mut fold = MuseFold::new();
        started(&mut fold, "s");
        user_item_event(&mut fold, "item/completed", "m-1", 1, "c-1", Some("EVIDENCE"), None);
        assert_eq!(user_turn_text(&fold, "m-1"), "EVIDENCE");
        user_item_event(&mut fold, "item/completed", "m-2", 1, "c-2", Some("second"), None);
        let deltas =
            user_item_event(&mut fold, "item/updated", "m-1", 2, "c-1", Some("EVIDENCE"), Some("VISIBLE"));
        assert!(
            deltas.iter().any(|delta| matches!(delta, Delta::TurnReplaced { .. })),
            "the correction is a TurnReplaced"
        );
        assert_eq!(user_turn_text(&fold, "m-1"), "VISIBLE");
        let ids: Vec<String> =
            fold.session("s").expect("session").turns.iter().map(|turn| turn.id().to_owned()).collect();
        assert_eq!(ids, vec!["m-1".to_owned(), "m-2".to_owned()], "the turn stays where it was");
        fold.apply(MuseEvent::Notification {
            method: "turn/retracted".to_owned(),
            params: serde_json::json!({ "turnId": "t-1", "commandId": "c-1" }),
            cursor: None,
            session_id: Some("s".to_owned()),
        });
        assert_eq!(fold.take_restored_prompt("s").as_deref(), Some("VISIBLE"));
    }

    #[test]
    fn a_backfilled_user_message_renders_its_display_text() {
        let mut fold = MuseFold::new();
        started(&mut fold, "s");
        let deltas =
            user_item_event(&mut fold, "item/completed", "m-9", 1, "c-9", Some("EVIDENCE"), Some("VISIBLE"));
        assert_eq!(user_turn_text(&fold, "m-9"), "VISIBLE");
        assert!(
            deltas.iter().all(|delta| !matches!(delta, Delta::TurnReplaced { .. })),
            "a first sighting starts the turn"
        );
    }

    #[test]
    fn a_user_revision_without_new_text_emits_no_replacement() {
        let mut fold = MuseFold::new();
        started(&mut fold, "s");
        user_item_event(&mut fold, "item/completed", "m-1", 1, "c-1", Some("EVIDENCE"), None);
        let deltas = user_item_event(&mut fold, "item/updated", "m-1", 2, "c-1", Some("EVIDENCE"), None);
        assert!(deltas.is_empty(), "a same-text revision only re-stamps");
        let deltas =
            user_item_event(&mut fold, "item/updated", "m-1", 3, "c-1", Some("EVIDENCE"), Some("EVIDENCE"));
        assert!(deltas.is_empty(), "an identical display text is also a no-op");
        assert_eq!(user_turn_text(&fold, "m-1"), "EVIDENCE");
    }

    fn approval_cursor() -> Value {
        serde_json::json!({
            "first": {"id": "e1", "sequence": 1},
            "last": {"id": "e1", "sequence": 1},
            "stream": {"id": "run", "kind": "run"},
        })
    }

    fn notify(fold: &mut MuseFold, method: &str, params: Value) -> Vec<Delta> {
        fold.apply(MuseEvent::Notification {
            method: method.to_owned(),
            params,
            cursor: None,
            session_id: Some("s".to_owned()),
        })
    }

    /// One user-approved shell approval, resolved by the person: the card
    /// reads `Approving` afterwards.
    fn approve_shell(fold: &mut MuseFold) -> Vec<Delta> {
        let mut deltas = notify(
            fold,
            "approval/requested",
            serde_json::json!({
                "approvalId": "ap-1",
                "availableChoices": [],
                "currentRequirementId": {"approvalId": "ap-1", "sourceIndex": 0},
                "itemId": "i-gated",
                "judgeEscalated": false,
                "protectedWrite": false,
                "rawArgs": "{}",
                "sessionId": "s",
                "sourceRange": approval_cursor(),
                "subject": {"kind": "shell", "command": "ls /tmp"},
                "taskId": "task-1",
                "toolCallId": "shell_c-1",
                "toolName": "shell",
                "turnId": "t-1",
                "viewCursor": "c1",
            }),
        );
        deltas.extend(notify(
            fold,
            "approval/resolved",
            serde_json::json!({
                "approvalId": "ap-1",
                "decision": "approved",
                "itemId": "i-gated",
                "policyResult": "allow",
                "resolvedBy": "user",
                "sessionId": "s",
                "sourceRange": approval_cursor(),
                "stageEvidence": [],
                "turnId": "t-1",
                "viewCursor": "c2",
            }),
        ));
        deltas
    }

    /// F-179: an MCP call is the card every provider draws, a terminal run a
    /// terminal row, and a refusal no failure.
    #[test]
    fn an_mcp_call_is_drawn_by_its_tool_and_arguments() {
        let drawn = |tool: &str, args: Value, status: &str, visible: &str| {
            let deltas = notify(
                &mut MuseFold::new(),
                "item/completed",
                serde_json::json!({"item": {"itemId": "i-1", "turnId": "t-1", "kind": "toolCall", "status": status, "revision": 1,
                    "tool": tool, "args": args.to_string(), "visibleOutput": visible}}),
            );
            deltas.into_iter().find_map(|delta| match delta {
                Delta::BlockAdded { block: Block::ToolCall { kind, verb, target, status, body, .. }, .. } => Some((kind, verb, target, status, body)),
                _ => None,
            }).expect("a card")
        };
        let (kind, _, target, status, body) = drawn("mcp__baaz__tool_search", serde_json::json!({"query": "notes"}), "failed", "tool denied: approval aborted");
        assert_eq!(kind, ToolKind::Mcp { server: "baaz".into(), tool: "tool_search".into() });
        assert_eq!((target.as_str(), status), ("baaz \u{b7} tool_search", ToolStatus::Cancelled));
        assert!(matches!(body, ToolBody::Mcp { params, .. } if params == [("query".to_owned(), "notes".to_owned())]));
        // F-354: what a worker reports, and what a tool run by name was given, stay whole.
        let (.., body) = drawn("mcp__baaz__report", serde_json::json!({"result": "Start at $99.\n\nThen ask ten agencies."}), "completed", "{}");
        assert!(matches!(body, ToolBody::Mcp { params, .. } if params == [("result".to_owned(), "Start at $99.\n\nThen ask ten agencies.".to_owned())]));
        let (kind, verb, target, ..) = drawn("mcp__baaz__terminal_run", serde_json::json!({"command": "ls"}), "completed", "{\"output\":\"a\",\"exit_code\":0}");
        assert_eq!((kind, verb.as_str(), target.as_str()), (ToolKind::Shell, TERMINAL_RAN_VERB, "ls"));
        let refused = "tool failed: baaz: MCP `tools/call` failed with code -32603: tool failed: could not open http://localhost:1/: refused";
        assert_eq!(mcp_said(refused), "could not open http://localhost:1/: refused");
        assert_eq!(mcp_said("plain words"), "plain words");
        assert_eq!(cancellation_text("cancelled after tool result reconciliation"), provider::facts::STOPPED_TEXT);
    }

    fn result_card(fold: &mut MuseFold, method: &str, fields: Value) -> aui_protocol::ToolCall {
        let mut item = serde_json::json!({
            "itemId": "i-1", "turnId": "t-1", "kind": "toolCall", "revision": 1,
        });
        item.as_object_mut().unwrap().extend(fields.as_object().unwrap().clone());
        notify(fold, method, serde_json::json!({"item": item}))
            .into_iter()
            .find_map(|delta| match delta {
                Delta::BlockAdded { block, .. } | Delta::BlockUpdated { block, .. } => block.as_tool_call(),
                _ => None,
            })
            .expect("a tool card")
    }

    #[test]
    fn tool_result_keeps_network_failure_when_input_mentions_denial() {
        let call = result_card(&mut MuseFold::new(), "item/completed", serde_json::json!({
            "tool": "mcp__example__search", "status": "failed",
            "args": r#"{"query":"the person said no to this: notes"}"#,
            "visibleOutput": "network unavailable",
        }));
        assert_eq!(call.status, ToolStatus::Error);
        assert!(matches!(call.body, ToolBody::Mcp { result_json, .. } if result_json == "network unavailable"));
    }

    #[test]
    fn tool_result_keeps_an_interrupted_terminal_run() {
        let mut fold = MuseFold::new();
        let completed = result_card(&mut fold, "item/completed", serde_json::json!({
            "tool": "mcp__baaz__terminal_run", "status": "cancelled",
            "visibleOutput": r#"{"output":"started","exit_code":130}"#,
        }));
        assert_eq!((completed.status, completed.verb.as_str()), (ToolStatus::Error, TERMINAL_RAN_VERB));
        assert_eq!(completed.body, ToolBody::Shell { output_lines: vec!["started".into()], exit_code: Some(130), live: false });

    }

    #[test]
    fn tool_result_keeps_a_late_update_to_an_interrupted_terminal_run() {
        let mut fold = MuseFold::new();
        notify(&mut fold, "turn/started", serde_json::json!({"sessionId": "s", "turnId": "t-1"}));
        result_card(&mut fold, "item/started", serde_json::json!({
            "tool": "mcp__baaz__terminal_run", "status": "inProgress", "visibleOutput": "started",
        }));
        notify(&mut fold, "turn/completed", serde_json::json!({"sessionId": "s", "turnId": "t-1", "terminal": "interrupted"}));
        assert_eq!(shell_face(&fold).0, ToolStatus::Error);
        let late = result_card(&mut fold, "item/updated", serde_json::json!({
            "tool": "mcp__baaz__terminal_run", "status": "inProgress", "revision": 2,
            "visibleOutput": "started before interruption",
        }));
        assert_eq!((late.status, late.verb.as_str()), (ToolStatus::Error, TERMINAL_RAN_VERB));
        assert_eq!(late.body, ToolBody::Shell { output_lines: vec!["started before interruption".into()], exit_code: None, live: false });
    }

    #[test]
    fn tool_result_uses_terminal_failure_reason() {
        let refused = result_card(&mut MuseFold::new(), "item/completed", serde_json::json!({
            "tool": "mcp__baaz__terminal_run", "status": "failed",
            "failureReason": "the person said no to this: command refused",
        }));
        assert_eq!((refused.status, refused.verb.as_str(), refused.body), (ToolStatus::Cancelled, "Denied", ToolBody::None));
        let failed = result_card(&mut MuseFold::new(), "item/completed", serde_json::json!({
            "tool": "mcp__baaz__terminal_run", "status": "failed",
            "failureReason": "tab closed",
        }));
        assert_eq!(failed.status, ToolStatus::Error);
        assert_eq!(failed.body, ToolBody::Shell { output_lines: vec!["tab closed".into()], exit_code: None, live: false });
    }

    #[test]
    fn tool_result_recognizes_muse_terminal_policy_denials() {
        let call = result_card(&mut MuseFold::new(), "item/completed", serde_json::json!({
            "tool": "mcp__baaz__terminal_run", "status": "rejected",
            "visibleOutput": "tool denied: approval aborted",
        }));
        assert_eq!((call.status, call.verb.as_str()), (ToolStatus::Cancelled, "Denied"));
    }

    /// F-174: an MCP tool's request names nothing in its subject; the card
    /// showed an empty box.
    #[test]
    fn an_mcp_tools_card_shows_what_it_would_do() {
        let shown = |tool: &str, args: Value| {
            let mut fold = MuseFold::new();
            let deltas = notify(
                &mut fold,
                "approval/requested",
                serde_json::json!({
                    "approvalId": "ap-1", "availableChoices": [], "currentRequirementId": {"approvalId": "ap-1", "sourceIndex": 0},
                    "itemId": "i-1", "judgeEscalated": true, "protectedWrite": false, "rawArgs": args.to_string(), "sessionId": "s",
                    "sourceRange": approval_cursor(), "subject": {"kind": "toolAction"}, "taskId": "task-1", "toolCallId": "c-1",
                    "toolName": tool, "turnId": "t-1", "viewCursor": "c1",
                }),
            );
            deltas.into_iter().find_map(|delta| match delta {
                Delta::BlockAdded { block: Block::Approval { command, body_kind, .. }, .. } => Some((command, body_kind)),
                _ => None,
            })
        };
        assert_eq!(
            shown("mcp__baaz__terminal_run", serde_json::json!({"command": "git push origin HEAD", "wait": "exit"})),
            Some(("git push origin HEAD".into(), ApprovalBodyKind::Command))
        );
        assert_eq!(
            shown("mcp__baaz__tool_search", serde_json::json!({"query": "notes"})),
            Some(("baaz \u{b7} tool_search\nquery: notes".into(), ApprovalBodyKind::Other))
        );
    }

    /// F-187: a file ask says what it would change, not only where.
    #[test]
    fn a_file_ask_carries_its_change() {
        let changes = |tool: &str, args: Value| {
            let request = msp::ApprovalRequestParams::deserialize(serde_json::json!({
                "approvalId": "ap-1", "availableChoices": [], "currentRequirementId": {"approvalId": "ap-1", "sourceIndex": 0},
                "itemId": "i-1", "judgeEscalated": false, "protectedWrite": false, "rawArgs": args.to_string(), "sessionId": "s",
                "sourceRange": approval_cursor(), "subject": {"kind": "fileAccess", "path": "a.py"}, "taskId": "task-1", "toolCallId": "c-1",
                "toolName": tool, "turnId": "t-1", "viewCursor": "c1",
            }))
            .expect("a request");
            pending_changes(&request).iter().map(|diff| (diff.path.clone(), diff.added, diff.removed)).collect::<Vec<_>>()
        };
        assert_eq!(changes("edit_file", serde_json::json!({"path": "a.py", "find": "x\ny", "replace": "x\nz\nw"})), [("a.py".to_owned(), 2, 1)]);
        assert_eq!(changes("write_file", serde_json::json!({"content": "one\ntwo"})), [("a.py".to_owned(), 2, 0)]);
        assert!(changes("bash", serde_json::json!({"command": "ls"})).is_empty());
    }

    /// docs/90 11.8 (F-121): a turn a quit cut off says so once, whichever of
    /// its two ends arrives first; a failure with words keeps its card; and
    /// a draft's mode draws no row before the first message.
    #[test]
    fn a_quit_is_one_row_and_a_draft_draws_no_mode_row() {
        let failed = |message: &str| serde_json::json!({"sessionId": "s", "turnId": "t-1", "terminal": "failed", "error": {"kind": "modelError", "message": message}});
        let orphaned = serde_json::json!({"sessionId": "s", "turnId": "t-1", "terminal": "cancelled", "reason": "resume_reconcile:orphaned_by_process_loss"});
        let blocks = |ends: &[Value]| {
            let mut fold = MuseFold::new();
            notify(&mut fold, "session/approvalModeChanged", serde_json::json!({"sessionId": "s", "mode": "promptUnmatched"}));
            assert!(fold.session("s").is_none_or(|session| session.turns.is_empty()), "no mode row in a draft");
            notify(&mut fold, "turn/started", serde_json::json!({"sessionId": "s", "turnId": "t-1"}));
            for end in ends {
                notify(&mut fold, "turn/completed", end.clone());
            }
            notify(&mut fold, "session/approvalModeChanged", serde_json::json!({"sessionId": "s", "mode": "allowAll"}));
            let session = fold.session("s").expect("a session");
            assert!(session.turns.iter().any(|turn| matches!(turn.blocks().first(), Some(Block::Marker { text, .. }) if text.starts_with("Approval mode"))), "a change after it does");
            session.turn("t-1").expect("the turn").blocks().iter().map(|block| match block {
                Block::Error { .. } => "error",
                Block::Marker { .. } => "row",
                _ => "other",
            }).collect::<Vec<_>>()
        };
        assert_eq!(blocks(&[failed(""), orphaned.clone()]), ["row"]);
        assert_eq!(blocks(&[orphaned.clone(), failed("")]), ["row"]);
        assert_eq!(blocks(&[orphaned.clone(), orphaned.clone()]), ["row"], "said once (F-367)");
        assert_eq!(blocks(&[failed("overloaded"), orphaned]), ["error", "row"]);
        assert_eq!(blocks(&[failed("")]), ["error"]);
    }

    /// A child that dies mid-turn (the seam's `ConnectionLost` contract,
    /// docs/82 5.2): the fold names the turns still running, and an approval
    /// still waiting settles cancelled once — never left `Pending` for a
    /// decision nobody can take.
    #[test]
    fn a_lost_child_leaves_its_running_turns_named_and_its_approvals_cancelled() {
        let mut fold = MuseFold::new();
        notify(&mut fold, "turn/started", serde_json::json!({ "sessionId": "s", "turnId": "t-1" }));
        assert_eq!(fold.running_turns("s"), vec!["t-1".to_owned()]);
        notify(
            &mut fold,
            "approval/requested",
            serde_json::json!({
                "approvalId": "ap-1",
                "availableChoices": [],
                "currentRequirementId": {"approvalId": "ap-1", "sourceIndex": 0},
                "itemId": "i-gated",
                "judgeEscalated": false,
                "protectedWrite": false,
                "rawArgs": "{}",
                "sessionId": "s",
                "sourceRange": approval_cursor(),
                "subject": {"kind": "shell", "command": "ls /tmp"},
                "taskId": "task-1",
                "toolCallId": "shell_c-1",
                "toolName": "shell",
                "turnId": "t-1",
                "viewCursor": "c1",
            }),
        );
        let cancelled = fold.cancel_pending_approvals("s");
        assert!(
            cancelled.iter().any(|delta| matches!(
                delta,
                Delta::BlockUpdated { block: Block::Approval { state: ApprovalState::Cancelled { .. }, .. }, .. }
            )),
            "the waiting card settles cancelled: {cancelled:#?}"
        );
        assert!(fold.cancel_pending_approvals("s").is_empty(), "and only once");
        notify(
            &mut fold,
            "turn/completed",
            serde_json::json!({ "sessionId": "s", "turnId": "t-1", "terminal": "interrupted" }),
        );
        assert!(fold.running_turns("s").is_empty(), "a completed turn no longer runs");
        assert!(fold.running_turns("never-seen").is_empty());
    }

    fn item_event(kind: &str, id: &str, extra: Value, sequence: u64) -> Value {
        let mut item = serde_json::json!({ "itemId": id, "turnId": "t-1", "kind": kind, "status": "inProgress", "revision": 1 });
        for (key, value) in extra.as_object().expect("an object") {
            item[key] = value.clone();
        }
        let at = serde_json::json!({ "id": format!("rec-{sequence}"), "sequence": sequence });
        serde_json::json!({
            "sessionId": "s", "item": item,
            "sourceRange": { "stream": { "kind": "session", "id": "s" }, "first": at, "last": at },
        })
    }

    fn turn_blocks(fold: &MuseFold) -> Vec<Block> {
        fold.session("s").and_then(|session| session.turn("t-1")).map(|turn| turn.blocks().to_vec()).unwrap_or_default()
    }

    /// The `(status, verb, live)` of the one shell call in the turn.
    fn shell_face(fold: &MuseFold) -> (ToolStatus, String, bool) {
        turn_blocks(fold)
            .iter()
            .find_map(|block| match block {
                Block::ToolCall { status, verb, body: ToolBody::Shell { live, .. }, .. } => Some((*status, verb.clone(), *live)),
                _ => None,
            })
            .expect("a shell card")
    }

    /// docs/90 11.4 (F-015): Muse keeps a finished command's process listed
    /// as running. Its card is done the moment the result says so, or once
    /// the agent speaks again — and no later `inProgress` revision brings
    /// the spinner back.
    #[test]
    fn a_command_whose_result_came_back_reads_finished() {
        let ran = (ToolStatus::Success, "Ran".to_owned(), false);
        let args = r#"{"command":"ls -la"}"#;
        // The result says the process was left running.
        let left = serde_json::json!({ "command": "ls -la", "execution_state": "background_running", "session_id": 1, "output": "brief.md\n" }).to_string();
        let mut fold = MuseFold::new();
        notify(&mut fold, "turn/started", serde_json::json!({ "sessionId": "s", "turnId": "t-1" }));
        notify(&mut fold, "item/started", item_event("toolCall", "i-1", serde_json::json!({ "tool": "bash", "args": args }), 3));
        assert_eq!(shell_face(&fold).0, ToolStatus::Running, "still running before its result");
        notify(&mut fold, "item/updated", item_event("toolCall", "i-1", serde_json::json!({ "tool": "bash", "args": args, "revision": 2, "visibleOutput": left }), 3));
        assert_eq!(shell_face(&fold), ran);
        // A plain output says nothing about it: the agent's next words do.
        let mut fold = MuseFold::new();
        notify(&mut fold, "turn/started", serde_json::json!({ "sessionId": "s", "turnId": "t-1" }));
        let output = |revision: u32| serde_json::json!({ "tool": "bash", "args": args, "revision": revision, "visibleOutput": "brief.md\n", "durationMs": 18_100 });
        notify(&mut fold, "item/started", item_event("toolCall", "i-1", output(1), 3));
        assert_eq!(shell_face(&fold).0, ToolStatus::Running);
        notify(&mut fold, "item/started", item_event("reasoning", "i-2", serde_json::json!({ "text": "Next step" }), 5));
        assert_eq!(shell_face(&fold), ran);
        notify(&mut fold, "item/updated", item_event("toolCall", "i-1", output(2), 3));
        assert_eq!(shell_face(&fold), ran, "a later open revision brings nothing back");
        // A thinking trace older than the call says nothing about it.
        let mut fold = MuseFold::new();
        notify(&mut fold, "turn/started", serde_json::json!({ "sessionId": "s", "turnId": "t-1" }));
        notify(&mut fold, "item/started", item_event("toolCall", "i-1", output(1), 3));
        notify(&mut fold, "item/completed", item_event("reasoning", "i-0", serde_json::json!({ "text": "Before", "status": "completed" }), 2));
        assert_eq!(shell_face(&fold).0, ToolStatus::Running, "the call below an earlier trace still runs");
        notify(&mut fold, "turn/completed", serde_json::json!({ "sessionId": "s", "turnId": "t-1", "terminal": "completed" }));
        assert_eq!(shell_face(&fold), ran, "the turn's end settles the body too");
    }

    /// docs/90 11.9 (F-108 addendum): an allowed card whose command's answer
    /// the agent is already talking about never keeps "Allowed, running…".
    #[test]
    fn an_approving_card_settles_when_the_agent_speaks_again() {
        let mut fold = MuseFold::new();
        notify(&mut fold, "turn/started", serde_json::json!({ "sessionId": "s", "turnId": "t-1" }));
        approve_shell(&mut fold);
        let state = |fold: &MuseFold| {
            turn_blocks(fold).into_iter().find_map(|block| match block {
                Block::Approval { state, .. } => Some(state),
                _ => None,
            })
        };
        assert_eq!(state(&fold), Some(ApprovalState::Approving));
        notify(&mut fold, "item/started", serde_json::json!({ "sessionId": "s", "item": { "itemId": "i-9", "turnId": "t-1", "kind": "agentMessage", "status": "inProgress", "revision": 1, "text": "Node 22" } }));
        assert!(matches!(state(&fold), Some(ApprovalState::AllowedOnce { .. })), "{:?}", state(&fold));
    }

    /// docs/90 11.9 (F-146): a reply stopped while it only ever streamed has
    /// no log order; the row the turn ends on still goes under it, and reads
    /// "Stopped" in Muse's live wording too. Its open question settles.
    #[test]
    fn a_stopped_streaming_reply_ends_on_the_stopped_row_and_settles_its_question() {
        let mut fold = MuseFold::new();
        notify(&mut fold, "turn/started", serde_json::json!({ "sessionId": "s", "turnId": "t-1" }));
        notify(&mut fold, "item/started", serde_json::json!({ "sessionId": "s", "item": { "itemId": "i-1", "turnId": "t-1", "kind": "agentMessage", "status": "inProgress", "revision": 1, "text": "The press" } }));
        notify(
            &mut fold,
            "userInput/requested",
            serde_json::json!({
                "sessionId": "s", "turnId": "t-1", "itemId": "i-2", "userInputId": "q-1", "toolCallId": "c-1", "toolName": "request_user_input", "viewCursor": "c1",
                "questions": [{ "id": "a", "header": "File", "question": "Keep it?", "selection": { "mode": "single" }, "options": [{ "label": "Keep", "description": "" }] }],
                "sourceRange": approval_cursor(),
            }),
        );
        let ended = serde_json::json!({ "id": "rec-471", "sequence": 471 });
        notify(
            &mut fold,
            "turn/completed",
            serde_json::json!({
                "sessionId": "s", "turnId": "t-1", "terminal": "cancelled", "reason": "cancelled during model step", "durationMs": 34116,
                "sourceRange": { "stream": { "kind": "session", "id": "s" }, "first": ended, "last": ended },
            }),
        );
        let blocks = turn_blocks(&fold);
        assert!(blocks.iter().any(|block| matches!(block, Block::Text { .. })), "what streamed stays: {blocks:#?}");
        assert!(
            matches!(blocks.last(), Some(Block::Marker { kind: MarkerKind::TurnCancelled, text }) if text == provider::facts::STOPPED_TEXT),
            "{blocks:#?}"
        );
        let answer = blocks.iter().find_map(|block| match block {
            Block::Question { answer, .. } => Some(answer.clone()),
            _ => None,
        });
        assert_eq!(answer.expect("its question card").and_then(|answer| answer.other).as_deref(), Some(provider::facts::QUESTION_STOPPED_TEXT));
    }

    fn gated_tool_item(status: &str, revision: u32) -> Value {
        serde_json::json!({
            "item": {
                "itemId": "i-1",
                "turnId": "t-1",
                "kind": "toolCall",
                "status": status,
                "revision": revision,
                "tool": "shell",
                "approvalId": "ap-1",
            }
        })
    }

    fn approval_states(deltas: &[Delta]) -> Vec<ApprovalState> {
        deltas
            .iter()
            .filter_map(|delta| match delta {
                Delta::BlockUpdated { block: Block::Approval { state, .. }, .. } => {
                    Some(state.clone())
                }
                _ => None,
            })
            .collect()
    }

    /// B5: an approved card settles when its own tool completes, mid-turn
    /// — not at `turn/completed`. The completion carries the gated tool's
    /// `approvalId`, which joins it straight to its card.
    #[test]
    fn an_approved_card_settles_on_its_tool_completion_mid_turn() {
        let mut fold = MuseFold::new();
        started(&mut fold, "s");
        let deltas = approve_shell(&mut fold);
        assert!(
            approval_states(&deltas).contains(&ApprovalState::Approving),
            "the person's allow reads Approving"
        );
        // The tool starts, then completes, all before the turn ends.
        let running = notify(&mut fold, "item/started", gated_tool_item("inProgress", 1));
        assert!(
            approval_states(&running).iter().any(|state| matches!(
                state,
                ApprovalState::AllowedOnce { exit_code: 0, .. }
            )),
            "the start already leaves Approving: {running:?}"
        );
        let done = notify(&mut fold, "item/completed", gated_tool_item("completed", 2));
        // Settled at the start already; the completion re-emits only on a
        // change (a failure), so the latest card state across both reads
        // allowed, mid-turn.
        let latest = approval_states(&running).into_iter().chain(approval_states(&done)).last();
        assert!(
            matches!(latest, Some(ApprovalState::AllowedOnce { exit_code: 0, .. })),
            "the card reads allowed mid-turn: {latest:?}"
        );
        assert!(
            !approval_states(&done).contains(&ApprovalState::Approving),
            "nothing still Approving after the tool finished"
        );
    }

    /// B5: an approved command that fails shows failed — the terminal
    /// revision records a nonzero exit on the card, and a failed turn end
    /// never leaves it `Approving` either.
    #[test]
    fn an_approved_then_failed_command_ends_failed() {
        let mut fold = MuseFold::new();
        started(&mut fold, "s");
        approve_shell(&mut fold);
        let done = notify(&mut fold, "item/completed", gated_tool_item("failed", 1));
        assert!(
            approval_states(&done).iter().any(|state| matches!(
                state,
                ApprovalState::AllowedOnce { exit_code: 1, .. }
            )),
            "the failed completion marks the card failed: {done:?}"
        );
        // The turn then fails too: the card stays failed, never Approving.
        let finished = notify(
            &mut fold,
            "turn/completed",
            serde_json::json!({"turnId": "t-1", "terminal": "failed"}),
        );
        let states = approval_states(&finished);
        assert!(
            !states.contains(&ApprovalState::Approving),
            "a failed turn end settles nothing back to Approving: {states:?}"
        );
        let session = fold.session("s").expect("session");
        let failed = session.turns.iter().flat_map(|turn| turn.blocks()).any(|block| {
            matches!(
                block,
                Block::Approval { state: ApprovalState::AllowedOnce { exit_code: 1, .. }, .. }
            )
        });
        assert!(failed, "the card ends failed-marked");
    }

    /// B5fix2 + S4: a cancelled tool settles its approval cancelled ("Not
    /// run — turn stopped") — stopped, never failed, and never "Denied":
    /// the person approved it — and a cancelled turn end does the same for
    /// a card still approving.
    #[test]
    fn a_cancelled_tool_settles_its_approval_cancelled_not_failed_or_denied() {
        let stopped = ApprovalState::Cancelled { reason: Some(TURN_STOPPED.to_owned()) };
        let mut fold = MuseFold::new();
        started(&mut fold, "s");
        approve_shell(&mut fold);
        let done = notify(&mut fold, "item/completed", gated_tool_item("cancelled", 1));
        assert!(
            approval_states(&done).contains(&stopped),
            "the cancelled completion settles the card not-run, never fails or denies it: {done:?}"
        );
        assert!(
            !approval_states(&done).iter().any(|state| matches!(
                state,
                ApprovalState::AllowedOnce { exit_code: 1, .. }
            )),
            "no failed mark on a cancelled tool: {done:?}"
        );
        // A cancelled turn end settles a still-approving card the same way.
        let mut fold = MuseFold::new();
        started(&mut fold, "s");
        approve_shell(&mut fold);
        let finished = notify(
            &mut fold,
            "turn/completed",
            serde_json::json!({"turnId": "t-1", "terminal": "cancelled"}),
        );
        assert!(
            approval_states(&finished).contains(&stopped),
            "the cancelled turn end settles the card not-run: {finished:?}"
        );
    }

    /// F-205: output proves an allowed command ran; stopping the turn
    /// after it never reads "Not run".
    #[test]
    fn an_allowed_command_that_printed_is_never_not_run() {
        let mut fold = MuseFold::new();
        started(&mut fold, "s");
        approve_shell(&mut fold);
        let printed = notify(&mut fold, "item/delta", serde_json::json!({"itemId": "i-gated", "field": "output", "delta": "Thu Dec 3\n"}));
        assert!(matches!(approval_states(&printed).last(), Some(ApprovalState::AllowedOnce { exit_code: 0, .. })), "{printed:?}");
        let stopped = notify(&mut fold, "turn/completed", serde_json::json!({"turnId": "t-1", "terminal": "cancelled"}));
        assert!(!approval_states(&stopped).iter().any(|state| matches!(state, ApprovalState::Cancelled { .. })), "{stopped:?}");
    }

    /// B5: the turn-end fallback covers an approval whose tool never
    /// reported: a failed turn marks it failed, a completed turn allows it.
    #[test]
    fn a_failed_turn_end_marks_a_still_approving_card_failed() {
        let mut fold = MuseFold::new();
        started(&mut fold, "s");
        approve_shell(&mut fold);
        let finished = notify(
            &mut fold,
            "turn/completed",
            serde_json::json!({"turnId": "t-1", "terminal": "failed"}),
        );
        assert!(
            approval_states(&finished).iter().any(|state| matches!(
                state,
                ApprovalState::AllowedOnce { exit_code: 1, .. }
            )),
            "the failed turn end marks the card failed: {finished:?}"
        );
    }
}
