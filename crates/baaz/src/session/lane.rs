//! The provider lane: the one subscription that feeds a session.
//!
//! Part of [`SessionRuntime`](super::SessionRuntime); see [`crate::session`]
//! for what the entity owns. Every session runtime is fed by exactly one
//! lane for its whole life, folding `ProviderEvent`s into its `Session`
//! model whether or not a view draws it. The lane is fixed at
//! construction — [`Lane`] has no setter — so no code path can attach a
//! second writer. The one transition is a new session opened on the click:
//! it starts [`Lane::Opening`] and takes its provider exactly once, when
//! the child's `OpenSession` answers
//! ([`SessionRuntime::attach_provider`](super::SessionRuntime::attach_provider)).
//! The runtime owns the `Provider` handle and the drain task; dropping the
//! runtime (never a view) hangs the child up.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
#[cfg(all(test, feature = "probe"))]
use std::sync::Mutex;

use futures::{FutureExt as _, StreamExt as _};
use futures::channel::mpsc::UnboundedReceiver;
use gpui::{Context, Window};

use super::{Banner, BannerAction, RuntimeEvent, SessionHost, SessionRuntime, SessionView};
use gpui::AppContext as _;
use crate::providers::{ExternalApproval, ProviderId};
use crate::wire::{ProviderCall as _, SharedProvider, WireCall as _};
use aui_protocol::{ApprovalState, Block, Delta, Turn};

/// A banner's words for a typed refusal: its title, then its reason.
pub(super) fn refusal_banner(refusal: &provider::Refusal) -> String {
    if refusal.title.is_empty() {
        refusal.reason.clone()
    } else {
        format!("{}. {}", refusal.title, refusal.reason)
    }
}

/// The quiet banner a lane wears when its child died (docs/71 §2): the
/// provider's label from the registry, and what happens next.
pub(crate) fn lost_banner(provider: ProviderId) -> String {
    format!(
        "{} stopped unexpectedly. It will pick up where it left off on your next message.",
        provider.label()
    )
}

/// The state of a session runtime’s provider event stream.
pub(super) enum Lane {
    /// A provider task draining `ProviderEvent`s into the session store.
    Provider(ProviderLane),
    /// A new provider session drawn on the click while its child is still
    /// answering `OpenSession`: a provider lane with no provider yet. It
    /// becomes [`Lane::Provider`] once, in [`SessionRuntime::attach_provider`],
    /// and never goes back — so there is still only ever one writer.
    Opening(OpeningLane),
}

impl Lane {
    /// A view's lane before it takes one: opening, in the default mode.
    pub(super) fn unattached() -> Self {
        Lane::Opening(OpeningLane { mode: aui_protocol::PermissionMode::default(), migrating: None })
    }
}

/// What an opening provider view knows before its child answers: the mode
/// the open asked for, which the chip reads until the child reports one.
pub(super) struct OpeningLane {
    pub(super) mode: aui_protocol::PermissionMode,
    /// The child is ready, but commands still wait for the disk rename.
    migrating: Option<SharedProvider>,
}

/// What a provider-lane view holds beyond the shared view state: the gated
/// provider, shared with background sends through its connection
/// without moving it out of the view.
pub(super) struct ProviderLane {
    provider: SharedProvider,
    /// The mode an opening view's open asked for, carried past the attach
    /// until the provider reports one (`ApprovalModeChanged`): the session
    /// runs in it meanwhile, so the chip keeps showing it rather than the
    /// fold's seeded default — which could read less access than the
    /// child has.
    unreported_mode: Option<aui_protocol::PermissionMode>,
}

/// A question the provider raised, waiting on the person. The full prompt
/// arrived as a delta; this is the tap on the shoulder, kept so the
/// question surface can answer it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ExternalQuestion {
    /// The provider-side question id.
    pub id: String,
    /// The owning session.
    pub session_id: String,
    /// One-line human summary of what is being asked.
    pub headline: String,
}

/// The pending provider questions of one session, keyed by provider-side id.
#[derive(Clone, Debug, Default)]
pub(super) struct ExternalQuestions {
    /// Each question with the order it arrived in.
    questions: HashMap<String, (u64, ExternalQuestion)>,
    /// The next arrival number.
    next: u64,
}

impl ExternalQuestions {
    /// Park a raised question, replacing any earlier tap under the same id
    /// (and taking its place as the newest).
    fn record(&mut self, question: ExternalQuestion) {
        self.next += 1;
        self.questions.insert(question.id.clone(), (self.next, question));
    }

    /// Forget every parked question: the child that asked is gone, or the
    /// turn that asked ended (docs/90 6.9). Whether there were any.
    pub(super) fn clear(&mut self) -> bool {
        let had = !self.questions.is_empty();
        self.questions.clear();
        had
    }

    /// docs/90 6.9: the question card `block_id` was answered in the fold,
    /// so its tap no longer waits on the person. A fold names a card by the
    /// tap's id itself (Claude Code) or `<tap id>:<question id>` (one card
    /// per question of a prompt). Whether a tap went.
    pub(super) fn answered(&mut self, block_id: &str) -> bool {
        let before = self.questions.len();
        self.questions.retain(|id, _| !(block_id == id || block_id.strip_prefix(id.as_str()).is_some_and(|rest| rest.starts_with(':'))));
        self.questions.len() != before
    }

    /// Whether any provider question is still waiting on the person.
    pub(super) fn is_empty(&self) -> bool {
        self.questions.is_empty()
    }

    /// The newest parked question's headline, by arrival — never by id
    /// string, which sorts `q-10` before `q-9` — what the
    /// sidebar row stands on while a provider lane waits on a person.
    pub(super) fn newest_headline(&self) -> Option<String> {
        self.questions.values().max_by_key(|(at, _)| *at).map(|(_, question)| question.headline.clone())
    }

    /// Look one up, for the question surface.
    #[cfg(feature = "probe")]
    #[cfg(test)]
    fn get(&self, id: &str) -> Option<&ExternalQuestion> {
        self.questions.get(id).map(|(_, question)| question)
    }
}

/// docs/90 6.11: what the project's shared memory folder looked
/// like when the last tool call began or ended. A tool call ending compares
/// the folder against it: whatever changed there — by a shell (`sed`,
/// `cat >`, `rm`), an Edit on a provider without Baaz's hook, anything —
/// is a memory event, logged and indexed as memory_save's would be, with
/// the transcript's memory row. Read once for the first call this runtime
/// sees (the baseline) and once per call that newly ends — a group re-sent
/// on every status change reads nothing for a call already seen ended —
/// and always on the background executor, one read at a time, in order.
#[derive(Default)]
pub(super) struct MemoryWatch {
    /// The folder, resolved once.
    dir: Option<std::path::PathBuf>,
    /// The notes as last seen.
    seen: Option<baaz_core::memory::Manifest>,
    /// How many rows it has added, for their ids.
    rows: usize,
    /// Commands that can start tools await this baseline before sending.
    baseline: Option<MemoryBaseline>,
    /// Submissions stay withdrawable until the baseline releases them.
    held_submits: Vec<HeldSubmit>,
    /// Goal commands must reach the provider in the order the person asked.
    goals: VecDeque<(provider::Command, ProviderCompletion)>,
    goal_in_flight: bool,
    /// The calls already seen ended.
    ended: HashSet<String>,
    /// A read runs on the background executor.
    reading: bool,
    /// Calls whose end asked for a read.
    queued: std::collections::VecDeque<Vec<aui_protocol::ToolCall>>,
}

type ProviderCompletion = Box<dyn FnOnce(&mut SessionRuntime, Result<provider::Ack, provider::ProviderError>, &mut Context<SessionRuntime>)>;

struct HeldSubmit {
    request_id: String,
    claimed: Arc<AtomicBool>,
    then: ProviderCompletion,
}

type MemoryBaseline = futures::future::Shared<gpui::Task<(std::path::PathBuf, baaz_core::memory::Manifest)>>;

/// What a memory folder read found: the folder now, and the changes it
/// recorded (`(file, action, title)`).
type MemoryRead = (baaz_core::memory::Manifest, Vec<(String, &'static str, String)>);

impl SessionRuntime {
    pub(super) fn start_memory_watch(&mut self, cx: &mut Context<Self>) {
        let workspace = std::path::PathBuf::from(&self.workspace);
        let baseline = cx.background_spawn(async move {
            let dir = baaz_core::memory::project_dir(&workspace);
            let manifest = baaz_core::memory::manifest(&dir);
            (dir, manifest)
        }).shared();
        self.memory_watch.baseline = Some(baseline.clone());
        self.memory_watch.reading = true;
        cx.spawn(async move |this, cx| {
            let (dir, manifest) = baseline.await;
            let _ = this.update(cx, |rt, cx| {
                rt.memory_watch.baseline = None;
                rt.memory_watch.dir = Some(dir);
                rt.memory_watch.seen = Some(manifest);
                rt.memory_watch.reading = false;
                rt.next_memory_read(cx);
            });
        }).detach();
    }

    /// docs/90 6.11: a tool call landed or changed (`block`): see
    /// what it did to the project's memory folder ([`MemoryWatch`]).
    pub(super) fn watch_memory(&mut self, block: &Block, cx: &mut Context<Self>) {
        use aui_protocol::ToolStatus;
        let calls: Vec<aui_protocol::ToolCall> = match block {
            Block::ToolCall { .. } => block.as_tool_call().into_iter().collect(),
            Block::ToolGroup { calls, .. } => calls.clone(),
            _ => return,
        };
        let watch = &mut self.memory_watch;
        let mut newly_ended = false;
        for call in &calls {
            if matches!(call.status, ToolStatus::Success | ToolStatus::Error | ToolStatus::Cancelled) {
                newly_ended |= watch.ended.insert(call.id.clone());
            }
        }
        if newly_ended {
            watch.queued.push_back(calls);
        }
        self.next_memory_read(cx);
    }

    /// Start the next queued memory read, unless one runs.
    fn next_memory_read(&mut self, cx: &mut Context<Self>) {
        use aui_protocol::ToolKind;
        if self.memory_watch.reading {
            return;
        }
        let Some(dir) = self.memory_watch.dir.clone() else { return };
        let Some(calls) = self.memory_watch.queued.pop_front() else { return };
        self.memory_watch.reading = true;
        let before = self.memory_watch.seen.clone();
        // Baaz's own memory tools log and draw themselves.
        let own_tool = calls.iter().any(|call| matches!(&call.kind, ToolKind::Mcp { tool, .. } if matches!(tool.rsplit("__").next().unwrap_or(tool), "memory_save" | "memory_edit")));
        // A Write or Edit of a note draws its own memory row (6.5), and on
        // Claude Code Baaz's hook already logged it.
        let written: Vec<String> = calls
            .iter()
            .filter(|call| matches!(call.kind, ToolKind::Write | ToolKind::Edit))
            .filter_map(|call| std::path::Path::new(&call.target).file_name().and_then(|f| f.to_str()).map(str::to_owned))
            .collect();
        let hooked = if self.provider_kind() == ProviderId::ClaudeCode { written.clone() } else { Vec::new() };
        let folder = dir.clone();
        let read = cx.background_spawn(async move {
            let after = baaz_core::memory::manifest(&folder);
            let Some(before) = before else { return (after, Vec::new()) };
            let changes = baaz_core::memory::changed_notes(&before, &after);
            let recorded = if changes.is_empty() || own_tool { Vec::new() } else { baaz_core::memory::record_changes(&folder, &changes, &hooked) };
            (after, recorded)
        });
        cx.spawn(async move |this, cx| {
            let landed: MemoryRead = read.await;
            let _ = this.update(cx, |rt, cx| rt.land_memory_read(landed, &dir, &written, cx));
        })
        .detach();
    }

    /// A memory read landed: the folder as it is now, a memory row for each
    /// change a tool made, then the next read.
    fn land_memory_read(&mut self, (after, recorded): MemoryRead, dir: &std::path::Path, written: &[String], cx: &mut Context<Self>) {
        use aui_protocol::{ToolKind, ToolStatus};
        self.memory_watch.seen = Some(after);
        self.memory_watch.reading = false;
        let mut appended = false;
        for (file, action, title) in recorded {
            crate::baaz_log!("memory: {file} {action} by a tool ({title})");
            if action == "removed" || written.contains(&file) {
                continue;
            }
            // The 6.5 memory row ("Remembered for every agent in this
            // project · <note>", opening it), as a row of Baaz's own.
            self.memory_watch.rows += 1;
            let id = format!("memory-{}-{}", self.memory_watch.rows, file.trim_end_matches(".md"));
            let row = aui_protocol::ToolCall {
                id: id.clone(),
                kind: ToolKind::Write,
                verb: "Write".to_owned(),
                target: dir.join(&file).to_string_lossy().into_owned(),
                status: ToolStatus::Success,
                duration_ms: None,
                body: aui_protocol::ToolBody::None,
                diff_stat: None,
            };
            self.append_client_block(&id, Block::tool_call(row));
            appended = true;
        }
        if appended {
            cx.emit(RuntimeEvent::EntriesAppended);
        }
        self.next_memory_read(cx);
    }

    /// The mode an opening provider view's open asked for, while no child
    /// has reported one (see [`OpeningLane`] and
    /// [`ProviderLane::unreported_mode`]).
    pub(super) fn opening_mode(&self) -> Option<aui_protocol::PermissionMode> {
        match &self.lane {
            Lane::Opening(opening) => Some(opening.mode),
            Lane::Provider(lane) => lane.unreported_mode,
        }
    }

    /// Stand the chip on `mode` until the provider reports one: a request
    /// the host just made (a resume's mode, the fallback out of Auto, or a pick superseding
    /// an earlier unreported request). Returns what stood before, which a
    /// refused request puts back with [`Self::restore_unreported_mode`].
    pub(crate) fn stand_on_mode(
        &mut self,
        mode: aui_protocol::PermissionMode,
    ) -> Option<aui_protocol::PermissionMode> {
        match &mut self.lane {
            Lane::Opening(opening) => Some(std::mem::replace(&mut opening.mode, mode)),
            Lane::Provider(lane) => lane.unreported_mode.replace(mode),
        }
    }

    /// Undo [`Self::stand_on_mode`] for a request the provider refused,
    /// unless the provider reported (or a later request stood) since.
    pub(super) fn restore_unreported_mode(
        &mut self,
        wanted: aui_protocol::PermissionMode,
        previous: Option<aui_protocol::PermissionMode>,
    ) {
        if let Lane::Provider(lane) = &mut self.lane {
            if lane.unreported_mode == Some(wanted) {
                lane.unreported_mode = previous;
            }
        }
    }

    /// Whether this view was drawn on the click and never got its child:
    /// still opening, or its open failed. Such a session stands on a
    /// provisional id nothing else outlives it with.
    pub(crate) fn is_opening_lane(&self) -> bool {
        matches!(self.lane, Lane::Opening(_))
    }

    /// Hang up the lane's provider child, if this runtime owns one.
    /// Idempotent: [`provider::Provider::shutdown`] is, and so is calling
    /// this twice. Closing, evicting or replacing a provider session calls
    /// this so no `claude` or `codex` child outlives its session; dropping
    /// the runtime does the same through [`Drop`]. Dropping a view never
    /// does.
    ///
    /// Reaping runs on a background worker and can overlap an in-flight command.
    pub(crate) fn shutdown_lane(&mut self) {
        self.lane_reaper.start(self.provider_to_reap());
    }
}

/// What joins a provider turn's id to the number of a later part a
/// mid-turn steer split off it (docs/90 1.4). Not a character any
/// provider's turn ids carry.
pub(crate) const STEER_PART_MARK: &str = baaz_core::transcripts::STEER_PART_MARK;

/// The order a replayed history takes with the answers Baaz kept that it
/// left out put back (see `restore_stopped_turns`): for each turn some of
/// whose kept answers are missing, its answers in the history go and all
/// its kept ones go in, each after the turn it followed. A turn whose
/// answers cannot all be placed (an anchor this history does not hold: a
/// branch cut before it) is left as the history has it. `None` when
/// nothing changes; else the order and the kept ids it used.
pub(crate) fn put_back_missing(turns: &[Turn], kept: &[baaz_core::transcripts::Kept]) -> Option<(Vec<Turn>, Vec<String>)> {
    let base_of = |id: &str| id.split_once(STEER_PART_MARK).map_or(id, |(base, _)| base).to_owned();
    let part_of = |id: &str| id.split_once(STEER_PART_MARK).and_then(|(_, n)| n.parse::<usize>().ok()).unwrap_or(0);
    let mut groups: Vec<(String, Vec<&baaz_core::transcripts::Kept>)> = Vec::new();
    for item in kept.iter().filter(|kept| matches!(kept.turn, Turn::Assistant { .. })) {
        let base = base_of(item.turn.id());
        match groups.iter_mut().find(|(id, _)| *id == base) {
            Some((_, parts)) => parts.push(item),
            None => groups.push((base, vec![item])),
        }
    }
    let mut order: Vec<Turn> = turns.to_vec();
    let mut used = Vec::new();
    for (base, mut parts) in groups {
        if parts.iter().all(|part| order.iter().any(|turn| turn.id() == part.turn.id())) {
            continue;
        }
        parts.sort_by_key(|part| part_of(part.turn.id()));
        let ours = |id: &str| id == base || id.strip_prefix(base.as_str()).is_some_and(|rest| rest.starts_with(STEER_PART_MARK));
        let mut next: Vec<Turn> = order.iter().filter(|turn| !(matches!(turn, Turn::Assistant { .. }) && ours(turn.id()))).cloned().collect();
        let mut placed = true;
        for part in &parts {
            let Some(at) = part.after.as_deref().and_then(|after| next.iter().position(|turn| turn.id() == after)) else {
                placed = false;
                break;
            };
            next.insert(at + 1, part.turn.clone());
        }
        if placed {
            used.extend(parts.iter().map(|part| part.turn.id().to_owned()));
            order = next;
        }
    }
    (!used.is_empty()).then_some((order, used))
}

impl SessionRuntime {
    /// A runtime over a provider session: the caller hands over an
    /// already-connected [`provider::Provider`] and its bridged event
    /// stream, and this spawns exactly one gpui task draining that stream
    /// for the runtime's whole life — whether or not a view draws it.
    ///
    /// W2's open path constructs the real adapters through this; tests
    /// drive it with a scripted provider.
    pub(crate) fn on_provider(
        session_id: String,
        provider: provider::Provider,
        events: UnboundedReceiver<provider::ProviderEvent>,
        provider_id: String,
        workspace: String,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self::new(session_id, provider_id, workspace, cx);
        this.install_lane(provider, events, cx);
        this
    }

    /// A new provider session drawn on the click, before its child answers
    /// `OpenSession`: the composer, the pickers and the empty state work at
    /// once, and what the person does meanwhile waits in the
    /// [`StartQueue`](super::StartQueue), replayed by `start_landed` once
    /// [`Self::attach_provider`] hands over the child. `session_id` is the
    /// open's request id — the session's own id for Claude Code
    /// (`--session-id`), a provisional one for Codex until its thread id
    /// lands.
    pub(crate) fn opening(
        session_id: String,
        mode: aui_protocol::PermissionMode,
        provider_id: String,
        workspace: String,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self::new(session_id, provider_id, workspace, cx);
        this.lane = Lane::Opening(OpeningLane { mode, migrating: None });
        this.begin_start();
        this
    }
}

impl SessionView {
    /// A view over a provider session, over a fresh runtime that owns the
    /// lane ([`SessionRuntime::on_provider`]).
    pub fn new_on_provider(
        session_id: String,
        provider: provider::Provider,
        events: UnboundedReceiver<provider::ProviderEvent>,
        host: SessionHost,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (provider_id, workspace) = (host.provider_id.clone(), host.workspace.clone());
        let runtime =
            cx.new(|cx| SessionRuntime::on_provider(session_id, provider, events, provider_id, workspace, cx));
        Self::over(runtime, host, window, cx)
    }

    /// A new provider session's view drawn on the click, over an opening
    /// runtime ([`SessionRuntime::opening`]).
    pub fn new_provider_opening(
        session_id: String,
        mode: aui_protocol::PermissionMode,
        host: SessionHost,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (provider_id, workspace) = (host.provider_id.clone(), host.workspace.clone());
        let runtime = cx.new(|cx| SessionRuntime::opening(session_id, mode, provider_id, workspace, cx));
        Self::over(runtime, host, window, cx)
    }
}

impl SessionRuntime {
    /// Own the opened child while the provisional id is migrating on disk.
    pub(crate) fn own_opening_provider(&mut self, provider: SharedProvider) {
        if let Lane::Opening(opening) = &mut self.lane {
            opening.migrating = Some(provider);
        }
    }

    pub(crate) fn provider_to_reap(&self) -> Option<SharedProvider> {
        match &self.lane {
            Lane::Opening(opening) => opening.migrating.clone(),
            Lane::Provider(lane) => Some(lane.provider.clone()),
        }
    }

    /// The opening view's child answered: take the real id if the view
    /// has yet to adopt it, remap the draft's pictures, and install the
    /// provider and event stream exactly once. A second attach —
    /// or one on a view that never opened this way — hangs the child up
    /// instead, so no view ever gains a second writer. The caller runs
    /// `start_landed` next, which replays the queue.
    pub(crate) fn attach_provider(
        &mut self,
        session_id: String,
        provider: SharedProvider,
        events: UnboundedReceiver<provider::ProviderEvent>,
        pictures: &[(std::path::PathBuf, std::path::PathBuf)],
        cx: &mut Context<Self>,
    ) {
        if !matches!(self.lane, Lane::Opening(_)) {
            crate::baaz_log!("provider attach refused: session {} already has its lane", self.session_id);
            self.lane_reaper.start([provider]);
            return;
        }
        self.rename_opening(&session_id, cx);
        for batch in &mut self.attachments.annotation_draft {
            if let Some(path) = &mut batch.screenshot {
                if let Some((_, to)) = pictures.iter().find(|(from, _)| from == std::path::Path::new(path)) {
                    *path = to.to_string_lossy().into_owned();
                }
            }
        }
        let requested = self.opening_mode();
        let agent = provider.lock().expect("opening provider").id();
        self.install_connection(agent, provider, events, cx);
        if let Lane::Provider(lane) = &mut self.lane {
            lane.unreported_mode = requested;
        }
        cx.emit(RuntimeEvent::Changed);
    }

    /// Once the on-disk move is queued, switch the opening view's key too.
    /// The snapshot queues behind the move and includes what was sent
    /// under the provisional key.
    pub(crate) fn rename_opening(&mut self, session_id: &str, cx: &mut Context<Self>) {
        if session_id != self.session_id {
            self.session_id = session_id.to_owned();
            self.store.rename(session_id);
            self.load_stored(cx);
        }
    }

    /// Record the session in the fold, take the provider as the lane, and
    /// spawn the one task draining its events — shared by both provider
    /// constructors.
    pub(super) fn install_lane(
        &mut self,
        provider: provider::Provider,
        events: UnboundedReceiver<provider::ProviderEvent>,
        cx: &mut Context<Self>,
    ) {
        let agent = provider.id();
        self.install_connection(agent, Arc::new(provider::ProviderConnection::new(provider)), events, cx);
    }

    fn install_connection(
        &mut self,
        agent: provider::ProviderId,
        provider: SharedProvider,
        mut events: UnboundedReceiver<provider::ProviderEvent>,
        cx: &mut Context<Self>,
    ) {
        let workspace = self.workspace.clone();
        self.store.ensure_live(agent, String::new(), workspace);
        self.lane = Lane::Provider(ProviderLane { provider, unreported_mode: None });
        // Fetch pending approvals and questions and the model catalog on
        // open, so requests and models already known to the child are shown.
        // A read-only lane has nothing to pull: the provider's offline
        // fallbacks stand in (see `lane_live`).
        if !self.read_only {
            self.request_provider_pending(cx);
            self.request_provider_models(cx);
            // Which finished turns Undo can offer.
            self.refresh_undoable(cx);
        }
        // Every lane outlives a lost child (docs/71 §2): Claude Code's
        // adapter resumes the session (`--resume`) and Codex's starts a
        // fresh app-server and `thread/resume`s it, on the next send or on
        // Retry now; Muse uses the shared child, which the hub
        // respawns and re-attaches. The revived child's events arrive on
        // this same stream, so the lane keeps draining past a loss.
        self.tasks.push(cx.spawn(async move |this, cx| {
            while let Some(event) = events.next().await {
                if this.update(cx, |view, cx| view.on_provider_event(event, cx)).is_err() {
                    return;
                }
            }
        }));
    }
}

impl SessionRuntime {
    /// Fold one provider event: deltas into the transcript, approval and
    /// question taps onto their surfaces, a lost connection onto the banner.
    /// Only the lane task calls this, so `apply_deltas` has exactly one
    /// writer.
    pub(super) fn on_provider_event(&mut self, event: provider::ProviderEvent, cx: &mut Context<Self>) {
        self.apply_provider_event(event, cx);
        // docs/90 7.3: a turn that just ended lets the next held message go.
        self.send_next_held(cx);
    }

    fn apply_provider_event(&mut self, event: provider::ProviderEvent, cx: &mut Context<Self>) {
        self.last_event_ms = baaz_core::clock::now_ms() as i64;
        match event {
            provider::ProviderEvent::Deltas { session_id, deltas } => {
                if session_id.as_deref() != Some(self.session_id.as_str()) {
                    return;
                }
                if deltas.is_empty() {
                    return;
                }
                // A replayed history echoes whole inputs the live adapter
                // already substituted: show the recorded bubble text (the
                // handoff summary, a plan-mode prompt) instead of the pack.
                let deltas: Vec<Delta> = deltas
                    .into_iter()
                    .map(|delta| match delta {
                        Delta::TurnStarted { turn: Turn::User { id, text, attachments, mentions, timestamp } } => {
                            let text = self.display_override_for(&id, &text).unwrap_or(text);
                            Delta::TurnStarted {
                                turn: Turn::User { id, text, attachments, mentions, timestamp },
                            }
                        }
                        other => other,
                    })
                    .collect();
                // A batch that lands while nothing is in flight — no turn
                // running, no send waiting on its echo — is history: a
                // reopen's replay (Claude Code and Codex replay a resumed
                // session's stored turns as one batch). Its finishes settle
                // once, together.
                let replaying = self.running.is_none() && !self.submitting && self.pending_optimistic.is_empty();
                self.note_steers_read(&deltas);
                let deltas = self.reconcile_optimistic(deltas);
                let deltas = self.split_steers(deltas, replaying);
                // A history landing under the words of an open: it is a
                // reopen, told when the model was picked.
                if replaying && !self.told_of_auto() && self.mode_notice() == Some(super::ModeNotice::LeftAuto) {
                    self.dismiss_mode_notice(cx);
                }
                let landed = self.store.apply_deltas(deltas);
                if !landed.is_empty() {
                    self.restore_stopped_turns(replaying, cx);
                    self.announce_landed(&landed, cx);
                    self.note_provider_deltas(&landed, replaying, cx);
                    // A block that opens after the reply (a tool call the
                    // model went on to compose) takes the tail back.
                    self.note_reply_progress(false, cx);
                }
            }
            provider::ProviderEvent::ApprovalRequested { session_id, approval_id, headline, options } => {
                if session_id != self.session_id {
                    return;
                }
                // The card itself arrived as a delta; this is the tap on the
                // shoulder, carrying only what a decision needs: the answers
                // it takes, typed in the one vocabulary.
                self.inject_external_approval(
                    ExternalApproval {
                        id: approval_id,
                        session_id,
                        provider: self.provider_kind(),
                        options,
                        headline: headline.clone(),
                        reason: headline,
                        stage_token: None,
                        decision_sent: None,
                    },
                    cx,
                );
            }
            provider::ProviderEvent::ApprovalOutlivesTurn { session_id, approval_id } => {
                if session_id == self.session_id {
                    self.external_approvals.note_outlives_turn(&approval_id);
                }
            }
            // The adapter's word on the approval mode — the mode it started
            // the child in, then whatever the child reports — is the one
            // writer of the chip on this lane, so it never shows the seam's
            // default for a session that runs in another mode.
            provider::ProviderEvent::ApprovalModeChanged { session_id, mode } => {
                if session_id != self.session_id {
                    return;
                }
                // The provider's word replaces the open's request.
                let was_unreported = match &mut self.lane {
                    Lane::Provider(lane) => lane.unreported_mode.take().is_some(),
                    _ => false,
                };
                if self.store.set_mode(mode) || was_unreported {
                    cx.emit(RuntimeEvent::MenusStale);
                }
                // Auto reported on a model that cannot run it (a launch on
                // the project's remembered model): ask for Ask, as a pick
                // onto that model would have.
                if mode == aui_protocol::PermissionMode::OnRequest {
                    self.leave_auto_if_unsupported(cx);
                }
            }
            provider::ProviderEvent::SessionModesChanged { session_id } => {
                if session_id == self.session_id {
                    cx.emit(RuntimeEvent::MenusStale);
                }
            }
            // The catalog the attach-time ask missed has landed (Claude
            // Code's `initialize` answer): fold it, so the effort menu
            // lists the model's levels instead of only Default.
            provider::ProviderEvent::ModelCatalogChanged { session_id } => {
                if session_id != self.session_id {
                    return;
                }
                self.request_provider_models(cx);
            }
            // docs/87 18.10: the agent's own word on the goal.
            provider::ProviderEvent::GoalStatus { session_id, status } => {
                if session_id != self.session_id {
                    return;
                }
                self.provider_goal_status(&status, cx);
            }
            // docs/90 3.6: the goal's tokens, live.
            provider::ProviderEvent::GoalProgress { session_id, tokens_used } => {
                if session_id != self.session_id {
                    return;
                }
                self.provider_goal_progress(tokens_used, cx);
            }
            // Reflect the provider's effective effort unless a local pick
            // is pending. The event leaves the project's default alone.
            provider::ProviderEvent::EffortInForce { session_id, effort } => {
                if session_id != self.session_id {
                    return;
                }
                let effort = effort.as_deref().and_then(crate::projects::parse_effort);
                self.set_initial_effort(self.picks.held_effort.unwrap_or(effort), cx);
            }
            // The provider's own skills: the `/` menu lists
            // these on this session, never another provider's.
            provider::ProviderEvent::SkillsListed { session_id, skills } => {
                if session_id != self.session_id {
                    return;
                }
                self.picks.provider_skills = skills
                    .into_iter()
                    .map(|skill| crate::skills::Skill {
                        id: skill.name.clone(),
                        name: skill.name,
                        description: skill.description,
                        ..Default::default()
                    })
                    .collect();
                cx.emit(RuntimeEvent::MenusStale);
            }
            // The provider's own plan mode moved: the toggle
            // follows it — entered by the toggle, or left by the agent once
            // its plan was approved.
            provider::ProviderEvent::PlanModeChanged { session_id, on } => {
                if session_id != self.session_id {
                    return;
                }
                if self.plan != on {
                    self.plan = on;
                    cx.emit(super::SessionEvent::StandingChanged);
                    cx.emit(RuntimeEvent::Changed);
                }
            }
            // The turn an ack named now has its streamed id (Claude Code
            // acks before the CLI names the turn): keep the alias, and
            // re-key the one thing recorded under the ack's id — the plan
            // turn — so its reply still becomes the plan card.
            provider::ProviderEvent::TurnIdentified { session_id, accepted, turn_id } => {
                if session_id != self.session_id {
                    return;
                }
                if self.plan_turns.remove(&accepted) {
                    self.plan_turns.insert(turn_id.clone());
                }
                // The words the ack's id was kept under follow the turn, so
                // its failure card can offer Retry.
                if let Some(text) = self.store.command_text(&accepted).map(str::to_owned) {
                    self.remember_command(&turn_id, &text);
                }
                self.turn_aliases.insert(accepted, turn_id);
            }
            provider::ProviderEvent::QuestionRaised { session_id, question_id, headline } => {
                if session_id != self.session_id {
                    return;
                }
                self.external_questions.record(ExternalQuestion {
                    id: question_id,
                    session_id,
                    headline,
                });
                cx.emit(RuntimeEvent::EntriesAppended);
                // docs/90 6.9: the row stands on the question from
                // the moment it is asked, not from the turn's end.
                cx.emit(super::SessionEvent::ProviderApprovalsChanged { session_id: self.session_id.clone() });
            }
            // The facts beside the transcript, whole: the meter, the queue,
            // the retry clock, what waits on the person, the cursor.
            provider::ProviderEvent::SessionFacts { session_id, side } => {
                if session_id != self.session_id {
                    return;
                }
                // A token reading that moved is a model call that ended:
                // over a whole reply, the reply was the call's last word.
                let usage_landed = self.store.side().totals != side.totals;
                // docs/90 3.6: a running goal's pill counts the running
                // turn's tokens from this total.
                let goal_moved = usage_landed && self.goal.as_ref().is_some_and(|g| g.state == baaz_core::goals::GoalState::Running);
                // A tail send's queue row is drawn as its bubble; once the
                // row leaves the queue the strip has nothing to hide.
                self.tail_queued.retain(|turn_id, _| side.queued.iter().any(|q| &q.turn_id == turn_id));
                self.store.set_side(side);
                if goal_moved {
                    self.save_goal(cx);
                    cx.emit(RuntimeEvent::Changed);
                }
                self.note_reply_progress(usage_landed, cx);
                cx.emit(RuntimeEvent::MenusStale);
                self.observe_clocks(cx);
            }
            provider::ProviderEvent::HeaderChanged { session_id, header } => {
                if session_id != self.session_id {
                    return;
                }
                if self.store.set_header(&header) {
                    cx.emit(RuntimeEvent::Changed);
                }
            }
            // A turn running before it says anything: the stop button and
            // the working row stand on it. A start for a turn this view saw
            // complete is a re-delivered start (a resume's replay), never
            // new work.
            provider::ProviderEvent::TurnRunning { session_id, turn_id } => {
                if session_id != self.session_id || self.completed_turns.contains(&turn_id) {
                    return;
                }
                self.say_turn_began(cx);
                self.checkpoint_turn_started(&turn_id, cx);
                self.running = Some(super::Running { turn_id, started: crate::clock::now_instant() });
                self.submitting = false;
                self.last_tick_secs = None;
                self.start_ticker(cx);
                cx.emit(RuntimeEvent::Changed);
            }
            // How a turn ended, beyond its footer: the plan card for a plan
            // turn, the created files for search, the sign-in hint for a
            // failure that means the credential is gone.
            provider::ProviderEvent::TurnSettled { session_id, turn_id, outcome } => {
                if session_id != self.session_id {
                    return;
                }
                // A finish may already have started the next held submission.
                if !self.completed_turns.contains(&turn_id) {
                    self.submitting = false;
                }
                self.completed_turns.insert(turn_id.clone(), ());
                if self.running.as_ref().is_some_and(|running| running.turn_id == turn_id) {
                    self.checkpoint_running_ended(cx);
                    self.clear_running();
                }
                self.plan_completed(&turn_id, cx);
                self.record_created_files(cx);
                if let provider::facts::TurnOutcome::Failed { signed_out: true, .. } = outcome {
                    cx.emit(super::SessionEvent::SignedOut);
                }
                // The row's "Failed" (or its standing down), for every
                // provider (docs/71 §6): Claude Code and Codex settle only
                // failures here, after the turn's own finish.
                let (failed, error) = match outcome {
                    provider::facts::TurnOutcome::Failed { message, .. } => (true, message),
                    _ => (false, None),
                };
                cx.emit(super::SessionEvent::ProviderTurnOutcome {
                    session_id: self.session_id.clone(),
                    failed,
                    error,
                });
                cx.emit(RuntimeEvent::Changed);
            }
            // A submission's words handed back: by the intent the row's
            // button recorded when it was a reclaimed queue row, else to the
            // composer.
            provider::ProviderEvent::PromptRestored { session_id, turn_id, text } => {
                if session_id != self.session_id {
                    return;
                }
                // Words that come back are not queued any more: a tail
                // send's bubble for them goes (the composer has them).
                if let Some(at) = self.pending_optimistic.iter().position(|pending| !text.is_empty() && pending.text == text) {
                    let id = self.pending_optimistic[at].id.clone();
                    self.tail_queued.retain(|_, bubble| *bubble != id);
                    self.remove_optimistic_turn(&id, cx);
                }
                match turn_id.and_then(|turn_id| self.unqueueing.remove(&turn_id)) {
                    // Routed by the intent captured when the row's button
                    // was clicked, with the text captured then — never by an
                    // echo that may be missing.
                    Some(pending) => match pending.kind {
                        super::Unqueue::Remove => {}
                        super::Unqueue::Edit => self.restore_prompt(pending.text, cx),
                        super::Unqueue::Steer => self.steer_text(pending.text, cx),
                        // A-051: reclaimed by a Stop: it waits for Send.
                        super::Unqueue::Hold => {
                            self.held.push(super::HeldSend {
                                id: format!("{}{}", super::HELD_ROW_PREFIX, provider::new_request_id()),
                                text: pending.text,
                                stopped: true,
                            });
                            cx.emit(super::SessionEvent::DraftChanged);
                        }
                    },
                    // Reclaimed by someone else, or retracted: the words go
                    // back in the composer rather than evaporating.
                    None if !text.is_empty() => self.restore_prompt(text, cx),
                    None => {}
                }
                cx.emit(RuntimeEvent::Changed);
            }
            // A row's status: the application's, for sessions no view
            // follows; a view has its own transcript to read.
            provider::ProviderEvent::StatusChanged { .. } => {}
            // The provider's own words for the banner.
            provider::ProviderEvent::Notice { session_id, text } => {
                if session_id == self.session_id {
                    self.set_banner(Some(Banner::plain(text)), cx);
                }
            }
            provider::ProviderEvent::ControlNotice { session_id, kind, text } => {
                if session_id != self.session_id {
                    return;
                }
                match kind {
                    provider::ControlNoticeKind::LeftAuto => {
                        if !self.told_of_auto() {
                            self.show_mode_notice(super::ModeNotice::LeftAuto, &text, cx);
                        }
                    }
                    provider::ControlNoticeKind::ModelRejected => {
                        self.set_banner(Some(Banner::plain(text)), cx);
                        self.resync_model_after_rejection(cx);
                    }
                    provider::ControlNoticeKind::ModeRejected | provider::ControlNoticeKind::EffortRejected => {
                        self.set_banner(Some(Banner::plain(text)), cx);
                    }
                }
            }
            // A backfill page is drawn: page on.
            provider::ProviderEvent::TranscriptPaged { session_id, next_cursor } => {
                if session_id == self.session_id {
                    self.lane_page_landed(next_cursor, cx);
                }
            }
            // Account and usage belong to the connection; the app reads
            // them from the hub's own stream, never from a session lane.
            provider::ProviderEvent::AccountChanged { .. }
            | provider::ProviderEvent::LoginCompleted { .. }
            | provider::ProviderEvent::UsageChanged { .. } => {}
            // The child is back (a revived one, or the shared child
            // re-attached): the lost banner stands down.
            provider::ProviderEvent::ConnectionRestored => {
                // Only the lost banner stands down: it is the one that
                // carries Retry now.
                if self.banner_action() == Some(&super::BannerAction::RetryNow) {
                    self.set_banner(None, cx);
                }
            }
            provider::ProviderEvent::ConnectionLost { reason } => self.lose_child(&reason, None, cx),
        }
    }

    /// The lane's child is gone (`ConnectionLost`, or the `child-lost`
    /// step with its sample stderr): settle what it left, then the banner.
    fn lose_child(&mut self, reason: &str, stderr: Option<Vec<String>>, cx: &mut Context<Self>) {
        // No finish will ever land, so settle the send state here:
        // drop every optimistic bubble, stop reading Working, and
        // drop every approval or question the dead child asked —
        // the adapter already settled them (docs/71 §2), and nothing
        // is left to answer them — or each sticks with no turn
        // behind it ("Finishing up…" forever, 2026-10-15).
        self.submitting = false;
        for optimistic in std::mem::take(&mut self.pending_optimistic) {
            self.remove_optimistic_turn(&optimistic.id, cx);
        }
        // The turn ran until the child went: what it left is checkpointed.
        self.checkpoint_running_ended(cx);
        self.clear_running();
        self.external_approvals.clear();
        self.external_questions.clear();
        // Every surface that read the waiting approval (the row,
        // the header, the badge) re-reads it now.
        cx.emit(super::SessionEvent::ProviderApprovalsChanged { session_id: self.session_id.clone() });
        // A Muse session wears the window's own reconnect banner
        // (its one child is the window's connection, and the hub
        // brings it back); every other lane speaks for itself.
        if self.provider_kind().has(provider::ProviderTrait::SharedChild) {
            cx.emit(RuntimeEvent::Changed);
        } else {
            self.note_child_lost(reason, stderr, cx);
        }
    }

    /// A lane's child died (its stream said so, or a revive failed): the
    /// quiet banner with Retry now — the session stays, and the next send
    /// revives it — unless it is the second death within
    /// [`super::LOST_TWICE_WINDOW`] with no turn finished between, which
    /// stops it coming back on its own: the banner grows in place into the
    /// typed failure (docs/71 §2–§3), the transcript and the composer
    /// still there.
    fn note_child_lost(&mut self, reason: &str, stderr: Option<Vec<String>>, cx: &mut Context<Self>) {
        // docs/90 5.10: a child that died because its folder is
        // gone did not crash: the missing-folder banner says so, and holds
        // sends, instead of "stopped unexpectedly … Retry now".
        if self.folder_newly_gone() || self.banner_action() == Some(&super::BannerAction::Locate) {
            self.note_folder_gone(cx);
            return;
        }
        let now = crate::clock::now_instant();
        let twice = self.lost_at.is_some_and(|at| now.saturating_duration_since(at) < super::LOST_TWICE_WINDOW);
        self.lost_at = Some(now);
        if twice {
            let stderr_excerpt = stderr.unwrap_or_else(|| {
                self.lane_provider()
                    .map(|provider| provider.stderr_excerpt())
                    .unwrap_or_default()
            });
            let failure = super::ChildFailure {
                kind: crate::provider_status::FailureKind::classify(self.provider_kind(), None),
                message: reason.to_owned(),
                stderr_excerpt: stderr_excerpt.clone(),
            };
            self.set_banner(Some(Banner::child_failure(lost_banner(self.provider_kind()), failure)), cx);
            cx.emit(super::SessionEvent::ChildFailed { message: reason.to_owned(), stderr_excerpt });
            // A handoff destination that never acknowledged its pack fails
            // its run here, as a closed one did before revival.
            cx.emit(super::SessionEvent::Closed);
            return;
        }
        self.set_banner(Some(Banner::new(lost_banner(self.provider_kind()), Some(super::BannerAction::RetryNow))), cx);
    }

    /// "Retry now" (the lost banner's, or the failure view's Retry): ask
    /// the adapter to revive its child without a turn
    /// (`FollowSession`). The restored connection takes the banner down; a
    /// revive that fails is the child dying again.
    pub(crate) fn retry_lost_child(&mut self, cx: &mut Context<Self>) {
        let session_id = self.session_id.clone();
        self.provider_send(
            provider::Command::FollowSession { session_id, after: None },
            cx,
            |this, result, cx| match result {
                Ok(_) => {
                    if this.banner_action() == Some(&super::BannerAction::RetryNow) {
                        this.set_banner(None, cx);
                    } else {
                        cx.emit(RuntimeEvent::Changed);
                    }
                }
                Err(error) => {
                    this.revive_failed(&error, cx);
                }
            },
        );
    }

    /// A send or a Retry now on a lost lane could not bring the child back:
    /// that is the child dying again. Returns whether the lane was lost
    /// (and so the failure is accounted for here).
    pub(super) fn revive_failed(&mut self, error: &provider::ProviderError, cx: &mut Context<Self>) -> bool {
        if self.lost_at.is_none() {
            return false;
        }
        if matches!(error, provider::ProviderError::Unavailable { .. }) {
            self.note_child_lost(&error.to_string(), None, cx);
        } else {
            self.report_provider_error(error, cx);
        }
        true
    }

    /// The lost lane's turn finished: it is healthy again, so a later
    /// death starts the count afresh.
    pub(super) fn note_turn_finished_live(&mut self, cx: &mut Context<Self>) {
        self.lost_at = None;
        if self.child_failure().is_some() {
            self.set_banner(Some(Banner::new(lost_banner(self.provider_kind()), Some(BannerAction::RetryNow))), cx);
        }
    }

    #[cfg(feature = "probe")]
    /// `child-lost` (captures, live checks): fold the loss the adapter
    /// would report, with no child behind it — and, since there is no
    /// child to have said anything, sample stderr lines for the failure's
    /// well, as `launch-failed:` shows (the scripted lane has none).
    /// Fails, changing nothing, on a provider whose one child is the
    /// window's connection (Muse): its loss wears the window's reconnect
    /// banner, which this step does not raise, so the session would show
    /// nothing.
    pub(crate) fn step_child_lost(&mut self, cx: &mut Context<Self>) -> crate::steps::StepResult {
        if self.provider_kind().has(provider::ProviderTrait::SharedChild) {
            return Err(format!(
                "{} shares the window's connection: a lost child shows no session banner",
                self.provider_kind().label()
            ));
        }
        let sample = vec![
            "Error: failed to load config: ~/.config/sample/config.toml".to_owned(),
            "  caused by: unknown field `sample_key` at line 3, column 1".to_owned(),
            "the sample process exited with status 1".to_owned(),
        ];
        self.lose_child("the agent process exited", Some(sample), cx);
        Ok(())
    }

    /// The lane's provider, for tests driving the gate directly.
    #[cfg(feature = "probe")]
    #[cfg(test)]
    fn test_provider(&self) -> SharedProvider {
        match &self.lane {
            Lane::Provider(lane) => lane.provider.clone(),
            Lane::Opening(_) => panic!("this view has no provider attached"),
        }
    }

    /// Fold every event the lane's provider holds, the way the lane task
    /// would: what an application-level test drives, where `gate_sync`
    /// forwarded only the events that existed at open.
    #[cfg(feature = "probe")]
    #[cfg(test)]
    pub(crate) fn test_drain_provider(&mut self, cx: &mut Context<Self>) {
        let events: Vec<_> = self.test_provider().lock().expect("lane provider").events().try_iter().collect();
        for event in events {
            self.on_provider_event(event, cx);
        }
    }
}

impl SessionRuntime {
    /// The one dispatch point for provider-lane sends: every user action on
    /// a provider lane (submit, steer, stop, reclaim, decide, answer,
    /// shell) travels as a [`provider::Command`] through here, and every
    /// muse-lane action keeps its `MuseClient` call at its own site — the
    /// lane decides, once, at each action's branch.
    ///
    /// [`Provider::send`](provider::Provider::send) blocks like every wire
    /// call, so the command runs on the background executor inside
    /// [`ProviderCall::provider_call`] and the ack comes back through
    /// `update`. The lane mutex is held only inside that background closure
    /// and released when `send` returns — never across an await on the UI
    /// thread.
    ///
    /// The lane keeps an independent path for Stop and hang-up.
    pub(crate) fn lane_provider(&self) -> Option<SharedProvider> {
        match &self.lane {
            Lane::Provider(lane) => Some(lane.provider.clone()),
            Lane::Opening(_) => None,
        }
    }

    /// Whether a provider is attached: a provider lane past its opening.
    pub(super) fn lane_attached(&self) -> bool {
        matches!(self.lane, Lane::Provider(_))
    }

    /// Whether a live provider is attached: an attached lane that is not the
    /// read-only one a replay or an offline row rides.
    pub(super) fn lane_live(&self) -> bool {
        self.lane_attached() && !self.read_only
    }

    /// The lane's latest usage reading, if any. A peek only — no wire
    /// call — and `None` while the lane is busy, so the account menu's
    /// refresh never blocks the UI thread on a streaming turn. A busy
    /// lane marks its reading pending (see
    /// [`crate::provider_status::mark_usage_pending`]): the reading stays
    /// in the lane's fold and the next TurnFinished or menu open persists
    /// it instead of dropping it silently. The caller pairs it with
    /// [`SessionRuntime::provider_kind`].
    pub(crate) fn lane_usage(&self) -> Option<provider::UsageReport> {
        let provider = self.lane_provider()?;
        let Ok(guard) = provider.try_lock() else {
            crate::provider_status::mark_usage_pending(self.provider_kind());
            return None;
        };
        guard.read_usage()
    }

    /// Send one neutral command on the provider lane and hand its ack to
    /// `then` on the UI thread.
    pub(super) fn provider_send(
        &mut self,
        command: provider::Command,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, Result<provider::Ack, provider::ProviderError>, &mut Context<Self>) + 'static,
    ) {
        let Some(provider) = self.lane_provider() else {
            // An opening view's picks and sends wait in the start queue
            // before they get here; anything else says why it went nowhere
            // rather than dropping silently.
            if matches!(self.lane, Lane::Opening(_)) {
                let reason = if self.is_starting() {
                    "The session is still starting — try again in a moment."
                } else {
                    "This session did not start — open a new one."
                };
                self.set_banner(Some(Banner::plain(reason)), cx);
            }
            return;
        };
        match &command {
            provider::Command::SubmitInput { request_id, .. } if self.memory_watch.baseline.is_some() => {
                let baseline = self.memory_watch.baseline.clone().expect("baseline is pending");
                let request_id = request_id.clone();
                let claimed = Arc::new(AtomicBool::new(false));
                self.memory_watch.held_submits.push(HeldSubmit {
                    request_id: request_id.clone(), claimed: claimed.clone(), then: Box::new(then),
                });
                self.wire_future(cx, async move {
                    baseline.await;
                    (!claimed.swap(true, Ordering::AcqRel)).then(|| provider.send(command))
                }, move |this, result, cx| {
                    let held = &mut this.memory_watch.held_submits;
                    if let Some(index) = held.iter().position(|submit| submit.request_id == request_id) {
                        (held.remove(index).then)(this, result.expect("the submit was claimed by the sender"), cx);
                    }
                });
            }
            provider::Command::SetGoal { .. } => {
                self.memory_watch.goals.push_back((command, Box::new(then)));
                self.send_next_goal(provider, cx);
            }
            _ => self.provider_call(cx, provider, command, then),
        }
    }

    /// Restore submissions still waiting for the opening memory snapshot.
    /// A queued completion checks ownership before dispatching the command.
    pub(super) fn stop_held_submits(&mut self, cx: &mut Context<Self>) -> bool {
        let held = std::mem::take(&mut self.memory_watch.held_submits);
        let (in_flight, stopped): (Vec<_>, Vec<_>) = held.into_iter().partition(|submit| {
            submit.claimed.swap(true, Ordering::AcqRel)
        });
        self.memory_watch.held_submits = in_flight;
        let handled = !stopped.is_empty() && self.memory_watch.held_submits.is_empty() && self.pending_optimistic.iter().all(|pending| {
            stopped.iter().any(|submit| pending.id.strip_prefix(crate::sent::OPTIMISTIC_PREFIX) == Some(submit.request_id.as_str()))
        });
        for submit in stopped {
            (submit.then)(self, Err(provider::ProviderError::Rejected {
                reason: "The prompt was stopped before it was sent.".into(),
            }), cx);
        }
        handled
    }

    fn send_next_goal(&mut self, provider: SharedProvider, cx: &mut Context<Self>) {
        if self.memory_watch.goal_in_flight {
            return;
        }
        let Some((command, then)) = self.memory_watch.goals.pop_front() else { return };
        let baseline = self.memory_watch.baseline.clone().filter(|_| {
            matches!(command, provider::Command::SetGoal { objective: Some(_), paused: false, .. })
        });
        self.memory_watch.goal_in_flight = true;
        let lane = provider.clone();
        self.wire_future(cx, async move {
            if let Some(baseline) = baseline {
                baseline.await;
            }
            lane.send(command)
        }, move |this, result, cx| {
            then(this, result, cx);
            this.memory_watch.goal_in_flight = false;
            this.send_next_goal(provider, cx);
        });
    }

    /// One place that surfaces a provider refusal: an `Unsupported` shows
    /// its reason in the session banner — never swallowed — and anything
    /// else banners its own text, the same surface muse errors use.
    pub(super) fn report_provider_error(
        &mut self,
        error: &provider::ProviderError,
        cx: &mut Context<Self>,
    ) {
        match error {
            // The seam refused before the adapter ran: the control should
            // not have been offered, so say only that it is not available.
            provider::ProviderError::Unsupported { reason, .. } => {
                crate::baaz_log!("{} does not offer that: {reason}", self.provider_kind().label());
                self.set_banner(Some(Banner::plain(crate::providers::not_available(self.provider_kind()))), cx);
            }
            // A typed refusal says how loudly: a dialog for what concerns
            // the connection, a banner titled by the provider otherwise.
            provider::ProviderError::Refused(refusal) => match refusal.severity {
                provider::Severity::Dialog => {
                    cx.emit(super::SessionEvent::Dialog { title: refusal.title.clone(), detail: refusal.reason.clone() });
                }
                provider::Severity::Banner => self.set_banner(Some(Banner::plain(refusal_banner(refusal))), cx),
            },
            // A command the provider turned down at run time. Its words are
            // the adapter's, written for logs: the banner names the provider
            // in plain words and the log keeps the rest (the
            // raw "provider refused the command" never reaches the window).
            provider::ProviderError::Rejected { reason } => {
                crate::baaz_log!("{} rejected a command: {reason}", self.provider_kind().label());
                let text = format!("{} couldn't do that.", self.provider_kind().label());
                self.set_banner(Some(Banner::plain(text)), cx);
            }
            other => {
                let text = other.to_string();
                self.set_banner(Some(Banner::plain(text)), cx);
            }
        }
    }

    /// A refusal the person can try again, with the button that would do
    /// it. "Not now" ([`provider::RefusalHint::RetryLater`]) also retries
    /// itself once after the backoff, before it deserves a person's
    /// attention.
    pub(super) fn report_provider_retryable(
        &mut self,
        error: &provider::ProviderError,
        action: super::BannerAction,
        cx: &mut Context<Self>,
    ) {
        if let provider::ProviderError::Refused(refusal) = error {
            if refusal.severity == provider::Severity::Banner || refusal.hint == provider::RefusalHint::RetryLater {
                let auto = refusal.hint == provider::RefusalHint::RetryLater;
                self.offer_retry(&refusal_banner(refusal), action, auto, cx);
                return;
            }
        }
        self.report_provider_error(error, cx);
    }

    /// Derive the running turn from the folded transcript for providers
    /// without separate turn lifecycle events. The stop
    /// button, the "working" indicator and
    /// [`SessionRuntime::reply_complete_for_running_turn`] all read
    /// `self.running`, so they follow this with no second source.
    ///
    /// `replaying`: the batch landed with nothing in flight — a reopen's
    /// replayed history — so its finishes settle together in one
    /// [`SessionEvent::HistoryReplayed`](super::SessionEvent::HistoryReplayed)
    /// after the batch, not one `ProviderTurnFinished` each.
    fn note_provider_deltas(&mut self, landed: &[Delta], replaying: bool, cx: &mut Context<Self>) {
        // X1b: the Codex reorder (`reconcile_optimistic` moving the empty
        // assistant turn after the echo) passes the running turn through
        // remove/start below, which would reset its start instant and make
        // the elapsed readout jump back to 0. A turn that is running before
        // and after this batch keeps its original instant and ticker.
        let running_before = self.running.as_ref().map(|running| (running.turn_id.clone(), running.started));
        // Removed turns re-started later in this same batch (the X1b shift
        // above) are the turn continuing, not ending: only removals with
        // no restart behind them refresh the row, after the batch below.
        let mut removed: Vec<String> = Vec::new();
        let mut started: Vec<String> = Vec::new();
        let mut replayed: Vec<(String, aui_protocol::TurnMeta)> = Vec::new();
        // A turn that starts and ends in one batch is history: the folder as
        // it is now is neither its before nor its after.
        let over: HashSet<&str> = landed
            .iter()
            .filter_map(|delta| match delta {
                Delta::TurnFinished { turn_id, .. } => Some(turn_id.as_str()),
                _ => None,
            })
            .collect();
        for delta in landed {
            match delta {
                Delta::TurnStarted { turn } => match turn {
                    Turn::Assistant { id, .. } => {
                        started.push(id.clone());
                        // A start for a turn this view already saw complete
                        // is a re-delivered start (a replayed batch, a
                        // re-attach), not new work: it folds like any
                        // repeat, but it never marks running — otherwise a
                        // start re-delivered after its turn finished leaves
                        // the stop button up on a settled turn (W8c).
                        // New work carries a new turn id.
                        // A steer's later part (docs/90 1.4) continues the
                        // running turn; the provider still finishes the turn
                        // itself, so the part never takes `running`.
                        if !self.completed_turns.contains(id) && !id.contains(STEER_PART_MARK) && !self.provider_kind().has(provider::ProviderTrait::TurnLifecycleEvents) {
                            if !over.contains(id.as_str()) {
                                self.say_turn_began(cx);
                                self.checkpoint_turn_started(id, cx);
                            }
                            self.running = Some(super::Running {
                                turn_id: id.clone(),
                                started: crate::clock::now_instant(),
                            });
                            self.submitting = false;
                            self.last_tick_secs = None;
                            self.start_ticker(cx);
                        }
                    }
                    Turn::User { id, .. } => {
                        started.push(id.clone());
                        // The echo replaces the optimistic bubble over in
                        // `reconcile_optimistic`, but the turn has not
                        // spoken yet: `submitting` stays true — the view
                        // keeps reading Working — until an assistant start,
                        // a block, a finish, or an error hands over.
                    }
                },
                Delta::TurnFinished { turn_id, meta, .. } => {
                    self.completed_turns.insert(turn_id.clone(), ());
                    // The chip's fallback: the last finished turn's model.
                    // Replayed history lands here first, so a reopened
                    // session names its model before any live turn runs —
                    // and a refused pick (see `pick_model`) never clears
                    // it, because that path touches `pending_model` only.
                    // The application also persists a Claude Code report
                    // as the next fresh session's display-only chip seed
                    // (see `ProviderTurnFinished`).
                    // A turn result never replaces the person's picked model
                    // with an internal sub-call's: a Haiku report while a
                    // non-Haiku pick stands is the sub-call's, so the pick
                    // stands and history keeps whatever it held. Any other
                    // report — another family, a fallback — updates history
                    // as before, and a placeholder (`<synthetic>`) never
                    // claims the turn at all.
                    let report = self.provider_kind().descriptor().model_menu.session_model_report;
                    let model = meta.model.trim();
                    if !model.is_empty() && !model.starts_with('<')
                        && report.is_none_or(|report| report(model, self.picks.pending_model.as_deref()))
                    {
                        self.picks.history_model = Some(meta.model.clone());
                    }
                    // Only the running turn's finish stands the lane down: a
                    // late finish for an earlier turn must not clear a turn
                    // still in flight. (The row that read Working forever
                    // was a parked view nobody listened to — B3b fixes that
                    // in the subscriptions, not here.)
                    let live = self.running.as_ref().is_some_and(|r| r.turn_id == *turn_id);
                    if live {
                        // docs/90 1.5: what the turn parked dies with it.
                        self.withdraw_turn_taps(cx);
                        self.checkpoint_running_ended(cx);
                        self.clear_running();
                        // A live turn finished: the lane is healthy, and a
                        // provider that settles only failures (Claude Code,
                        // Codex) stands the row's "Failed" down here — its
                        // failure, when it was one, follows this finish.
                        self.note_turn_finished_live(cx);
                        if !self.provider_kind().has(provider::ProviderTrait::TurnLifecycleEvents) {
                            cx.emit(super::SessionEvent::ProviderTurnOutcome {
                                session_id: self.session_id.clone(),
                                failed: false,
                                error: None,
                            });
                        }
                    }
                    self.submitting = false;
                    // The lane's terminal: the application records the
                    // byline, the ledger row and the record bump. A
                    // replayed batch's finishes wait for the batch's end,
                    // where they settle in one `HistoryReplayed`, not one settle each.
                    if !replaying {
                        // a new idle stretch, and its timer.
                        self.auto_compact_turn_ended(cx);
                        // a goal counts each finished turn
                        // once (by its id), live or settled late.
                        self.goal_turn_ended(turn_id, meta, cx);
                        cx.emit(super::SessionEvent::ProviderTurnFinished {
                            session_id: self.session_id.clone(),
                            turn_id: turn_id.clone(),
                            meta: meta.clone(),
                        });
                    } else {
                        replayed.push((turn_id.clone(), meta.clone()));
                    }
                    // The turn may have carried a fresh usage reading (a
                    // rate-limit frame, an account push): persist it now,
                    // so the menu shows it with its true age even if this
                    // view closes before the menu next opens. A peek only
                    // — no wire call — and skipped while the lane is busy.
                    if let Some(report) = self.lane_usage() {
                        crate::provider_status::record_observed_usage(self.provider_kind(), &report);
                    }
                }
                Delta::TurnRemoved { turn_id } => {
                    let restarted = landed.iter().any(|later| matches!(later, Delta::TurnStarted { turn } if turn.id() == turn_id));
                    if self.running.as_ref().is_some_and(|r| r.turn_id == *turn_id) && !restarted {
                        // docs/90 1.5: a running turn removed for good (not
                        // the X1b shift, which re-starts it below).
                        self.withdraw_turn_taps(cx);
                    }
                    if self.running.as_ref().is_some_and(|r| r.turn_id == *turn_id) {
                        self.clear_running();
                    }
                    self.submitting = false;
                    // The turn's cards leave with it: remembered below so
                    // the row re-reads once the batch lands. Re-started in
                    // this same batch (the X1b shift) is the turn
                    // continuing — no refresh for that.
                    removed.push(turn_id.clone());
                }
                // An approval block that leaves `Pending` is the server's
                // resolution: the only thing that ever settles the card
                // after the press, per the no-optimism rule. Either way —
                // a card landing or settling — the sidebar row re-reads
                // the pending words, so it stands on the needs-you state
                // while the approval waits instead of `Working`.
                Delta::BlockAdded { block, .. } | Delta::BlockUpdated { block, .. } => {
                    // Any block is the provider speaking: a turn whose
                    // first event is content hands over from `submitting`
                    // here, exactly like an assistant start does.
                    self.submitting = false;
                    if let Block::Approval { id, state, .. } = block {
                        if *state != ApprovalState::Pending {
                            self.resolve_external_approval(id, cx);
                        }
                        cx.emit(super::SessionEvent::ProviderApprovalsChanged {
                            session_id: self.session_id.clone(),
                        });
                    }
                    // docs/90 6.11: a tool call starting or ending
                    // is when the memory folder is compared.
                    if matches!(block, Block::ToolCall { .. } | Block::ToolGroup { .. }) && !replaying {
                        self.watch_memory(block, cx);
                    }
                    // docs/90 6.9: a question card landing or being
                    // answered moves the row too — it stands on the needs-you
                    // state while the card waits, and the answer stands it
                    // down (its tap goes with it).
                    if let Block::Question { id, answer, .. } = block {
                        if answer.is_some() {
                            self.external_questions.answered(id);
                        }
                        cx.emit(super::SessionEvent::ProviderApprovalsChanged {
                            session_id: self.session_id.clone(),
                        });
                    }
                }
                _ => {}
            }
        }
        // A removed turn that the batch leaves closed changes the row's
        // running or pending state. Notify once after folding the batch.
        if removed.iter().any(|turn_id| !started.contains(turn_id)) {
            cx.emit(super::SessionEvent::ProviderApprovalsChanged {
                session_id: self.session_id.clone(),
            });
        }
        // Every finished turn the batch replayed, settled once: a reopen of
        // N turns is one event, not N.
        if !replayed.is_empty() {
            cx.emit(super::SessionEvent::HistoryReplayed { session_id: self.session_id.clone(), turns: replayed });
        }
        if let (Some((turn_id, started)), Some(running)) = (running_before, self.running.as_mut()) {
            if running.turn_id == turn_id {
                running.started = started;
            }
        }
    }

    /// Drop one optimistic bubble: forget its pending id when it is still
    /// queued and fold its removal, so a refused submit or a dead lane
    /// leaves no stuck bubble behind. Removing a turn the fold never saw
    /// (or already dropped) lands nothing — never an error.
    pub(super) fn remove_optimistic_turn(&mut self, turn_id: &str, cx: &mut Context<Self>) {
        if let Some(at) = self.pending_optimistic.iter().position(|pending| pending.id == turn_id) {
            self.pending_optimistic.remove(at);
        }
        let removed = self.store.apply_deltas(
            vec![Delta::TurnRemoved { turn_id: turn_id.to_owned() }],
        );
        self.announce_landed(&removed, cx);
    }

    /// The id a mid-turn steer's later part of `turn_id` draws under.
    pub(crate) fn steer_part_id(turn_id: &str, n: usize) -> String {
        format!("{turn_id}{STEER_PART_MARK}{n}")
    }

    /// The turn drawing the running turn's newest work: its last steer part,
    /// or the turn itself. `None` while no turn runs.
    pub(crate) fn live_turn_id(&self) -> Option<String> {
        let running = self.running.as_ref()?;
        Some(
            self.steer_splits
                .get(&running.turn_id)
                .and_then(|parts| parts.last())
                .map_or_else(|| running.turn_id.clone(), |(_, id)| id.clone()),
        )
    }

    /// docs/90 a history that comes back without all a kept answer said
    /// gets the answer Baaz showed: a stopped reply's "Stopped" row takes
    /// its words back in place, and — on a replayed history only — answers
    /// the provider left out altogether (Codex returns an interrupted turn
    /// as the person's messages alone, and a steered turn as its last answer
    /// only) go back after the turn each followed, the whole steered turn
    /// at once so its parts keep their order.
    fn restore_stopped_turns(&mut self, replaying: bool, cx: &mut Context<Self>) {
        if self.stopped_turns.is_empty() {
            return;
        }
        let Some(session) = self.store.session() else { return };
        let stopped = |turn: &Turn| turn.blocks().iter().any(|block| matches!(block, Block::Marker { kind: aui_protocol::MarkerKind::TurnCancelled, .. }));
        let thinner: HashSet<String> = session
            .turns
            .iter()
            .filter(|turn| self.stopped_turns.iter().any(|kept| kept.turn.id() == turn.id() && stopped(turn) && kept.turn.blocks().len() > turn.blocks().len()))
            .map(|turn| turn.id().to_owned())
            .collect();
        let mut deltas = Vec::new();
        if !thinner.is_empty() {
            let (back, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut self.stopped_turns).into_iter().partition(|kept| thinner.contains(kept.turn.id()));
            self.stopped_turns = rest;
            // Kept as it stood when it stopped, its open card too.
            let mut back: Vec<Turn> = back.into_iter().map(|kept| kept.turn).collect();
            super::settle_history(&mut back);
            let landed = self.store.apply_deltas(back.into_iter().map(|turn| Delta::TurnReplaced { turn }).collect());
            self.announce_landed(&landed, cx);
        }
        if replaying {
            if let Some(turns) = self.store.session().map(|session| session.turns.clone()) {
                let mut kept = std::mem::take(&mut self.stopped_turns);
                if let Some((order, used)) = put_back_missing(&turns, &kept) {
                    kept.retain(|kept| !used.iter().any(|id| id == kept.turn.id()));
                    for id in &used {
                        self.completed_turns.insert(id.clone(), ());
                    }
                    let same = turns.iter().zip(&order).take_while(|(a, b)| a.id() == b.id()).count();
                    deltas.extend(turns[same..].iter().map(|turn| Delta::TurnRemoved { turn_id: turn.id().to_owned() }));
                    let mut moved: Vec<Turn> = order[same..].to_vec();
                    super::settle_history(&mut moved);
                    deltas.extend(moved.into_iter().map(|turn| Delta::TurnStarted { turn }));
                }
                // Each is used once; the rest wait for a later page.
                self.stopped_turns = kept;
            }
        }
        if deltas.is_empty() {
            return;
        }
        let landed = self.store.apply_deltas(deltas);
        self.announce_landed(&landed, cx);
    }

    /// docs/90 each echoed message takes its "sent" row away.
    fn note_steers_read(&mut self, deltas: &[Delta]) {
        for delta in deltas {
            let Delta::TurnStarted { turn: Turn::User { text, .. } } = delta else { continue };
            let text = text.trim();
            if let Some(at) = self.unread_steers.iter().position(|steer| steer.shown.trim() == text || steer.wire.trim() == text) {
                self.unread_steers.remove(at);
            }
        }
    }

    /// The messages steered into the turn that is running and not read yet.
    pub(super) fn unread_steers(&self) -> impl Iterator<Item = &str> {
        let running = self.running.as_ref().map(|running| running.turn_id.as_str());
        self.unread_steers.iter().filter(move |steer| running == Some(steer.turn_id.as_str())).map(|steer| steer.shown.as_str())
    }

    /// docs/90 1.4: a user turn the provider echoes while
    /// one of its assistant turns is still open and already holds work (a
    /// Codex steer echoed as a `userMessage` of the same turn; any provider
    /// that echoes a steer mid-turn) splits that turn where the steer came:
    /// the bubble lands after what the turn had drawn, and everything the
    /// turn does from then on — the answer to the steer, approval cards —
    /// lands in a new part after the bubble (`<turn><STEER_PART_MARK><n>`).
    /// Before, the later work joined the turn above the bubble, the turn
    /// no longer last read as settled and folded, and an approval card
    /// inside it was drawn where nobody looked.
    ///
    /// The provider keeps addressing its own turn with whole-turn block
    /// indexes: each indexed delta goes to the part holding that index,
    /// shifted to the part's own count. The turn's finish stays on the turn
    /// itself (its ledger row, byline and goal count are one per provider
    /// turn); a part still empty at the finish leaves. An empty open turn is
    /// `reconcile_optimistic`'s case and is left to it.
    ///
    /// Only the running turn splits, or one this batch opened — in a
    /// replayed history, one whose finish comes later in the same batch, so
    /// a reopened session keeps the order it had live. A provider
    /// whose finished turns carry no finish delta (Muse settles by lifecycle
    /// event) never does.
    fn split_steers(&mut self, deltas: Vec<Delta>, replaying: bool) -> Vec<Delta> {
        let has_work = deltas.iter().any(|delta| matches!(delta, Delta::TurnStarted { turn: Turn::User { .. } }))
            || !self.steer_splits.is_empty();
        if !has_work {
            return deltas;
        }
        // Blocks the turns that may split hold, whole-turn, as this batch
        // goes: only the running turn (read from the transcript's end, where
        // it and its parts sit) and turns this batch opens. Never a walk of
        // the whole transcript: this runs on every echo (perf budget
        // `turn.render_turn_at_3000_us`).
        let mut counts: HashMap<String, usize> = HashMap::new();
        let mut finished: HashSet<String> = HashSet::new();
        let mut started_here: HashSet<String> = HashSet::new();
        let running = self.running.as_ref().map(|running| running.turn_id.clone());
        let mut open: Option<String> = running.clone();
        if let (Some(id), Some(session)) = (&running, self.store.session()) {
            let mut held = 0;
            for turn in session.turns.iter().rev() {
                if turn.id() == id || turn.id().strip_prefix(id.as_str()).is_some_and(|rest| rest.starts_with(STEER_PART_MARK)) {
                    held += turn.blocks().len();
                }
                if turn.id() == id {
                    break;
                }
            }
            counts.insert(id.clone(), held);
        }
        // Assistant turns this batch (re)starts: an empty turn the batch
        // already moves below its echo (`reconcile_optimistic`'s shift) is
        // not moved a second time here.
        let restarts: HashSet<String> = deltas
            .iter()
            .filter_map(|delta| match delta {
                Delta::TurnStarted { turn: Turn::Assistant { id, .. } } => Some(id.clone()),
                _ => None,
            })
            .collect();
        // Where each turn finishes in this batch.
        let finishes: HashMap<String, usize> = deltas
            .iter()
            .enumerate()
            .filter_map(|(at, delta)| match delta {
                Delta::TurnFinished { turn_id, .. } => Some((turn_id.clone(), at)),
                _ => None,
            })
            .collect();
        let mut out = Vec::with_capacity(deltas.len() + 2);
        for (at, delta) in deltas.into_iter().enumerate() {
            match delta {
                Delta::TurnStarted { turn: Turn::Assistant { ref id, .. } } => {
                    // Started afresh (a replay): its parts are from before.
                    if running.as_deref() != Some(id.as_str()) {
                        self.steer_splits.remove(id);
                    }
                    counts.entry(id.clone()).or_default();
                    started_here.insert(id.clone());
                    open = Some(id.clone());
                    out.push(delta);
                }
                Delta::TurnStarted { turn: Turn::User { .. } } => {
                    let live_open = open.clone().filter(|id| {
                        let live = running.as_deref() == Some(id.as_str()) || (started_here.contains(id) && (!replaying || finishes.get(id).is_some_and(|finish| *finish > at)));
                        live && !finished.contains(id) && !self.completed_turns.contains(id)
                    });
                    // Still empty (Codex has said and done nothing
                    // yet): the turn itself moves below the echo — the
                    // same move `reconcile_optimistic` makes when it is the
                    // last turn, here when a sent bubble already sits below
                    // it ('s "steer drawn after the answer").
                    let lifecycle = self.provider_kind().has(provider::ProviderTrait::TurnLifecycleEvents);
                    let below_it = |id: &String| {
                        self.store.session().and_then(|session| session.turns.last().map(|turn| turn.id() != id.as_str())).unwrap_or(false)
                    };
                    let empty = live_open
                        .clone()
                        .filter(|id| !lifecycle && counts.get(id).copied().unwrap_or(0) == 0 && !restarts.contains(id) && below_it(id));
                    if let Some(id) = &empty {
                        let held = self.store.session().and_then(|session| session.turns.iter().rev().find(|turn| turn.id() == id).cloned());
                        out.push(Delta::TurnRemoved { turn_id: id.clone() });
                        out.push(delta);
                        out.push(Delta::TurnStarted {
                            turn: held.unwrap_or_else(|| Turn::Assistant {
                                id: id.clone(),
                                blocks: Vec::new(),
                                meta: aui_protocol::TurnMeta::default(),
                                timestamp: None,
                            }),
                        });
                        continue;
                    }
                    let split = live_open.filter(|id| counts.get(id).copied().unwrap_or(0) > 0);
                    out.push(delta);
                    if let Some(id) = split {
                        let parts = self.steer_splits.entry(id.clone()).or_default();
                        let part = Self::steer_part_id(&id, parts.len() + 1);
                        parts.push((counts.get(&id).copied().unwrap_or(0), part.clone()));
                        out.push(Delta::TurnStarted {
                            turn: Turn::Assistant { id: part, blocks: Vec::new(), meta: aui_protocol::TurnMeta::default(), timestamp: None },
                        });
                    }
                }
                Delta::BlockAdded { turn_id, block } => {
                    let at = counts.get(&turn_id).copied().unwrap_or(0);
                    if let Some(count) = counts.get_mut(&turn_id) {
                        *count += 1;
                    }
                    let (turn_id, _) = self.steer_part_for(&turn_id, at);
                    out.push(Delta::BlockAdded { turn_id, block });
                }
                Delta::TextDelta { turn_id, block_index, text } => {
                    let (turn_id, block_index) = self.steer_part_for(&turn_id, block_index);
                    out.push(Delta::TextDelta { turn_id, block_index, text });
                }
                Delta::ThinkingDelta { turn_id, block_index, text } => {
                    let (turn_id, block_index) = self.steer_part_for(&turn_id, block_index);
                    out.push(Delta::ThinkingDelta { turn_id, block_index, text });
                }
                Delta::ToolOutputDelta { turn_id, block_index, text } => {
                    let (turn_id, block_index) = self.steer_part_for(&turn_id, block_index);
                    out.push(Delta::ToolOutputDelta { turn_id, block_index, text });
                }
                Delta::BlockUpdated { turn_id, block_index, block } => {
                    let (turn_id, block_index) = self.steer_part_for(&turn_id, block_index);
                    out.push(Delta::BlockUpdated { turn_id, block_index, block });
                }
                Delta::BlockRemoved { turn_id, block_index } => {
                    if let Some(count) = counts.get_mut(&turn_id) {
                        *count = count.saturating_sub(1);
                    }
                    let (part, index) = self.steer_part_for(&turn_id, block_index);
                    // Later parts start one block earlier in the turn now.
                    if let Some(parts) = self.steer_splits.get_mut(&turn_id) {
                        for (offset, _) in parts.iter_mut().filter(|(offset, _)| *offset > block_index) {
                            *offset -= 1;
                        }
                    }
                    out.push(Delta::BlockRemoved { turn_id: part, block_index: index });
                }
                Delta::TurnFinished { turn_id, meta } => {
                    finished.insert(turn_id.clone());
                    // The parts stay known after the finish: a question a
                    // turn ended on settles when it is answered, after it
                    // (the answered card stood open).
                    if let Some(mut parts) = self.steer_splits.remove(&turn_id) {
                        parts.retain(|(_, part)| {
                            let part = part.clone();
                            let empty = self
                                .store
                                .session()
                                .and_then(|session| session.turns.iter().find(|turn| turn.id() == part).map(|turn| turn.blocks().is_empty()))
                                .unwrap_or(true)
                                && !out.iter().any(|delta| matches!(delta, Delta::BlockAdded { turn_id, .. } if *turn_id == part));
                            if empty {
                                out.push(Delta::TurnRemoved { turn_id: part });
                            }
                            !empty
                        });
                        if !parts.is_empty() {
                            self.steer_splits.insert(turn_id.clone(), parts);
                        }
                    }
                    out.push(Delta::TurnFinished { turn_id, meta });
                }
                Delta::TurnRemoved { turn_id } => {
                    // The turn's parts leave with it.
                    if let Some(parts) = self.steer_splits.remove(&turn_id) {
                        for (_, part) in parts {
                            out.push(Delta::TurnRemoved { turn_id: part });
                        }
                    }
                    out.push(Delta::TurnRemoved { turn_id });
                }
                other => out.push(other),
            }
        }
        out
    }

    /// Where whole-turn block `index` of `turn_id` lives: the steer part
    /// holding it and its index there, or the turn itself.
    fn steer_part_for(&self, turn_id: &str, index: usize) -> (String, usize) {
        self.steer_splits
            .get(turn_id)
            .and_then(|parts| parts.iter().rev().find(|(offset, _)| *offset <= index))
            .map_or_else(|| (turn_id.to_owned(), index), |(offset, part)| (part.clone(), index - offset))
    }

    /// Reconcile the provider's own user turns with the optimistic bubbles
    /// folded at send (X1). Each user `TurnStarted` in the batch consumes
    /// the earliest still-pending optimistic turn, in order: every removal
    /// is prepended so each echo lands in its optimistic turn's place —
    /// still exactly one user bubble per send, never an append and never a
    /// leftover duplicate (X1b).
    ///
    /// When the provider opened its assistant turn before echoing (Codex
    /// `turn/started`), that empty turn sits ahead of the bubble; it is
    /// moved after the echo so the transcript keeps user-before-assistant
    /// order. The move passes through remove/start in the fold, but the
    /// running turn keeps its original start instant (see
    /// `note_provider_deltas`). Anything else — replayed history, echoes
    /// with nothing pending — folds exactly as before.
    fn reconcile_optimistic(&mut self, deltas: Vec<Delta>) -> Vec<Delta> {
        let echoes = deltas
            .iter()
            .filter(|delta| matches!(delta, Delta::TurnStarted { turn: Turn::User { .. } }))
            .count();
        if echoes == 0 {
            return deltas;
        }
        // The reorder below runs for every echo, pending bubble or not: a
        // handoff pack has no optimistic turn, and Codex opens its reply on
        // `turn/started` before echoing the pack, so without it the pack's
        // acknowledgement would sit above the pack and escape being hidden.
        let take = echoes.min(self.pending_optimistic.len());
        let removed: Vec<String> =
            self.pending_optimistic.drain(..take).map(|pending| pending.id).collect();
        // Each echo replaces the oldest waiting bubble: what that send went
        // out with is kept under the provider's own user turn from now on
        // (D-3), not under the bubble's id or its text.
        let echoed = deltas.iter().filter_map(|delta| match delta {
            Delta::TurnStarted { turn: Turn::User { id, .. } } => Some(id.clone()),
            _ => None,
        });
        for (bubble, turn) in removed.iter().zip(echoed) {
            self.bind_sent_turn(bubble, &turn);
        }
        let shift = match self.store.session().and_then(|session| session.turns.last()) {
            Some(Turn::Assistant { blocks, .. }) if blocks.is_empty() => self
                .store
                .session()
                .and_then(|session| session.turns.last().cloned())
                .filter(|turn| !self.completed_turns.contains(turn.id())),
            _ => None,
        };
        let mut out = Vec::with_capacity(deltas.len() + removed.len() + 2);
        for turn_id in removed {
            out.push(Delta::TurnRemoved { turn_id });
        }
        if let Some(turn) = &shift {
            out.push(Delta::TurnRemoved { turn_id: turn.id().to_owned() });
        }
        out.extend(deltas);
        if let Some(turn) = shift {
            out.push(Delta::TurnStarted { turn });
        }
        out
    }

    /// The send shown as the optimistic bubble `bubble` is the provider's
    /// user turn `turn` now: its attachments follow the id, here and in the
    /// database.
    fn bind_sent_turn(&mut self, bubble: &str, turn: &str) {
        let mut bound = false;
        for item in self.attachments.sent_items.iter_mut().filter(|item| item.turn_id == bubble) {
            item.turn_id = turn.to_owned();
            bound = true;
        }
        if bound {
            if self.restore.goals.is_some() {
                self.restore.retired.insert(bubble.to_owned());
            }
            crate::sent::bind_turn(&self.provider_id, &self.session_id, bubble, turn);
        }
    }

    /// Tell the list when a turn begins over an idle session. A turn the
    /// person sent is already working by then; one the agent starts itself
    /// has no send to move its row.
    fn say_turn_began(&self, cx: &mut Context<Self>) {
        if !self.working() {
            cx.emit(super::SessionEvent::TurnBegan { session_id: self.session_id.clone() });
        }
    }

    /// Adopt the transcript's open assistant turn, if any: an ack can beat
    /// its deltas (admission, never outcome), so a `TurnAccepted` that
    /// finds no running turn syncs onto the turn the deltas already
    /// opened rather than leaving the stop button down.
    pub(super) fn adopt_open_provider_turn(&mut self, cx: &mut Context<Self>) {
        if self.running.is_some() {
            return;
        }
        let open = self.session().and_then(|session| match session.turns.last() {
            Some(Turn::Assistant { id, .. }) if !self.completed_turns.contains(id) => Some(id.clone()),
            _ => None,
        });
        if let Some(turn_id) = open {
            self.checkpoint_turn_started(&turn_id, cx);
            self.running = Some(super::Running { turn_id, started: crate::clock::now_instant() });
            self.last_tick_secs = None;
            self.start_ticker(cx);
            cx.emit(RuntimeEvent::Changed);
        }
    }

    /// Ask the lane's child for its model catalog after open, so the model
    /// menu lists what the child returns and the chip reads the effective
    /// model's human name. A refusal or an empty answer records the typed
    /// reason for the picker's stand-in row and stays quiet otherwise: a
    /// background fetch never banners. A Claude Code lane whose child has
    /// no catalog yet (no `initialize` answer landed) folds Baaz's supplied
    /// alias list instead — the offline fallback, never served as the
    /// child's own.
    pub(super) fn request_provider_models(&mut self, cx: &mut Context<Self>) {
        let command = provider::Command::ListModels { session: Some(self.session_id.clone()) };
        self.provider_send(command, cx, |this, result, cx| {
            let reason = match result {
                Ok(provider::Ack::ModelCatalog { models, provider }) if !models.is_empty() => {
                    this.apply_model_catalog(models, &provider, cx);
                    return;
                }
                Ok(provider::Ack::ModelCatalog { .. }) => "the model catalog answered with no usable model".to_owned(),
                Ok(_) => "the model catalog answered without a catalog".to_owned(),
                Err(error) => {
                    crate::baaz_log!("provider lane: ListModels refused: {error}");
                    error.to_string()
                }
            };
            if !this.use_offline_model_catalog(cx) {
                this.models_unavailable(Some(reason), true, cx);
            }
        });
    }

    /// Resync the chip after a refused model change: pull the
    /// catalog and take the adapter's active row as the pending pick, so
    /// the chip shows the model actually in effect. Only this refusal path
    /// syncs the pick from a refold — a normal refold must never clobber a
    /// fresh optimistic pick with a stale list. When the pull answers no
    /// catalog (the initialize answer never landed), the banner the refusal
    /// already set explains, so this stays quiet.
    fn resync_model_after_rejection(&mut self, cx: &mut Context<Self>) {
        let command = provider::Command::ListModels { session: Some(self.session_id.clone()) };
        self.provider_send(command, cx, |this, result, cx| {
            // A pull that answers no catalog (the initialize answer never
            // landed) stays quiet: the refusal's banner already explains.
            if let Ok(provider::Ack::ModelCatalog { models, provider }) = result {
                let active = models.iter().find(|row| row.active).map(|row| row.id.clone());
                this.apply_model_catalog(models, &provider, cx);
                if let Some(active) = active {
                    this.picks.pending_model = Some(active.clone());
                    for row in &mut this.picks.models {
                        row.is_active = row.model_id == active;
                    }
                }
                cx.emit(RuntimeEvent::MenusStale);
            }
        });
    }

    /// Fold the provider's offline catalog while the child cannot list
    /// its models. Returns whether the provider offers such a catalog.
    pub(super) fn use_offline_model_catalog(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(catalog) = self.provider_kind().descriptor().model_menu.offline_catalog else {
            return false;
        };
        let rows = catalog(Some(&self.model_id()));
        let provider = self.provider_id.clone();
        self.apply_model_catalog(rows, &provider, cx);
        true
    }

    /// Pull the lane's pending set on (re)open, so an approval or a
    /// question that arrived while the view was away still shows. Point in
    /// time — acting on it stays race-safe through the seam's stage and
    /// turn guards.
    pub(super) fn request_provider_pending(&mut self, cx: &mut Context<Self>) {
        let command = provider::Command::ListPending { session_id: self.session_id.clone() };
        self.provider_send(command, cx, |this, result, cx| match result {
            Ok(provider::Ack::PendingWork { approvals, questions }) => {
                this.apply_pending_work(approvals, questions, cx);
            }
            // A lane that cannot list (scripted providers answer
            // `Unsupported`) simply shows what the event stream brings:
            // the pull is a second chance, never a gate.
            Ok(_) => {}
            Err(error) => {
                crate::baaz_log!("provider lane: ListPending refused: {error}");
                let _ = cx;
                let _ = error;
            }
        });
    }

    /// Park a pulled pending set without duplicating live taps: anything
    /// the event stream already parked wins, and a pulled approval carries
    /// the stage token a later decision must echo.
    fn apply_pending_work(
        &mut self,
        approvals: Vec<provider::PendingApproval>,
        questions: Vec<provider::PendingQuestion>,
        cx: &mut Context<Self>,
    ) {
        for pending in approvals {
            if self.external_approvals.get(&pending.id).is_some() {
                continue;
            }
            // A pulled approval names no answers: its inline card carries
            // the choices, and the press reads them there.
            self.external_approvals.inject(ExternalApproval {
                id: pending.id,
                session_id: pending.session_id,
                provider: self.provider_kind(),
                options: Vec::new(),
                headline: pending.headline.clone(),
                reason: pending.headline,
                stage_token: pending.stage_token,
                decision_sent: None,
            });
        }
        for pending in questions {
            self.external_questions.record(ExternalQuestion {
                id: pending.id,
                session_id: pending.session_id,
                headline: pending.headline,
            });
        }
        cx.emit(RuntimeEvent::EntriesAppended);
    }
}

#[cfg(feature = "probe")]
#[cfg(test)]
mod tests;
