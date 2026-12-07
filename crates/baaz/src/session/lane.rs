//! The provider lane: the one subscription that feeds a session.
//!
//! Part of [`SessionRuntime`](super::SessionRuntime); see [`crate::session`]
//! for what the entity owns. Every session runtime is fed by exactly one
//! lane for its whole life, folding `ProviderEvent`s into its `Session`
//! model whether or not a view draws it (docs/82 4.8). The lane is fixed at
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

/// Which event stream owns a session view. Set at construction, never
/// reassigned: there is no setter and no public field.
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

/// A question a new provider raised, waiting on the person. The full prompt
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
///
/// Only recorded in W1; W3 routes the answers.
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
    /// string, which sorts `q-10` before `q-9` (docs/81 A F25) — what the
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

/// docs/90 6.11 (F-142): what the project's shared memory folder looked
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

    /// docs/90 6.11 (F-142): a tool call landed or changed (`block`): see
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
pub(crate) const STEER_PART_MARK: &str = "~steer-";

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
        // A (re)opened lane may have missed an approval or a question while
        // it was away: pull the pending set, the way the muse lane's
        // `reconnected` re-reads `approval/listPending` before trusting the
        // next frame. And the model menu lists what the child returns, so
        // the catalog is asked for on the same open.
        // A read-only lane has nothing to pull: the provider's offline
        // fallbacks stand in (see `lane_live`).
        if !self.read_only {
            self.request_provider_pending(cx);
            self.request_provider_models(cx);
            // Which finished turns Undo can offer (docs/82 6.4).
            self.refresh_undoable(cx);
        }
        // Every lane outlives a lost child (docs/71 §2): Claude Code's
        // adapter resumes the session (`--resume`) and Codex's starts a
        // fresh app-server and `thread/resume`s it, on the next send or on
        // Retry now; a Muse lane rides the shared child, which the hub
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
                // once, together (docs/81 A F14).
                let replaying = self.running.is_none() && !self.submitting && self.pending_optimistic.is_empty();
                self.note_steers_read(&deltas);
                let deltas = self.reconcile_optimistic(deltas);
                let deltas = self.split_steers(deltas, replaying);
                // A history landing under the words of an open: it is a
                // reopen, told when the model was picked (F-330).
                if replaying && !self.told_of_auto() && self.mode_notice() == Some(super::ModeNotice::LeftAuto) {
                    self.dismiss_mode_notice(cx);
                }
                let landed = self.store.apply_deltas(deltas);
                if !landed.is_empty() {
                    self.restore_stopped_turns(cx);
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
                // it takes, typed in the one vocabulary (docs/82 5.5).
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
            // The level the session actually runs at (Codex: a resumed
            // thread's standing level, or a Default the backend could not
            // reset): the chip reads it, and nothing is recorded as a new
            // pick — no project default moves.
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
            provider::ProviderEvent::EffortInForce { session_id, effort } => {
                if session_id != self.session_id {
                    return;
                }
                let effort = effort.as_deref().and_then(crate::projects::parse_effort);
                self.set_initial_effort(self.picks.held_effort.unwrap_or(effort), cx);
            }
            // The provider's own skills (docs/82 5.5): the `/` menu lists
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
            // The provider's own plan mode moved (docs/82 5.5): the toggle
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
                // its failure card can offer Retry (docs/82 5.5).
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
                // docs/90 6.9 (F-140): the row stands on the question from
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
        // docs/90 5.10 (F-126): a child that died because its folder is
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
    /// `then` on the UI thread. A no-op on the muse lane: muse actions
    /// never reach here, they keep their `wire_call` sites.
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
            // in plain words and the log keeps the rest (docs/82 0.7 — the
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

    /// Derive the running turn from the folded transcript: the muse lane
    /// reads `turn/started`/`turn/completed`, and the provider lane has no
    /// such events — its turns open with `TurnStarted` and settle with
    /// `TurnFinished` (interrupted and failed turns finish too: Codex ends
    /// `interrupt.jsonl` at `turn/completed` with `status: "interrupted"`,
    /// Claude Code emits one `TurnFinished` per open turn). The stop
    /// button, the "working" indicator and
    /// [`SessionRuntime::reply_complete_for_running_turn`] all read
    /// `self.running`, so they follow this with no second source.
    ///
    /// `replaying`: the batch landed with nothing in flight — a reopen's
    /// replayed history — so its finishes settle together in one
    /// [`SessionEvent::HistoryReplayed`](super::SessionEvent::HistoryReplayed)
    /// after the batch, not one `ProviderTurnFinished` each (docs/81 A F14).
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
        // it is now is neither its before nor its after (F-247).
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
                        // Genuinely new work always carries a new turn id,
                        // exactly as on the muse lane.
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
                    // where they settle in one `HistoryReplayed` (docs/81 A
                    // F14), not one settle each.
                    if !replaying {
                        // docs/85 12.1: a new idle stretch, and its timer.
                        self.auto_compact_turn_ended(cx);
                        // docs/85 15.1: a goal counts each finished turn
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
                    // docs/90 6.11 (F-142): a tool call starting or ending
                    // is when the memory folder is compared.
                    if matches!(block, Block::ToolCall { .. } | Block::ToolGroup { .. }) && !replaying {
                        self.watch_memory(block, cx);
                    }
                    // docs/90 6.9 (F-140): a question card landing or being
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
        // A removal the batch never restarts ended its turn: the row
        // re-reads running and pending words on this, the way a finish or
        // a card does above — previously no event fired here and a parked
        // row froze (B3b). Once per batch, after the fold holds the
        // batch's world, so the row never reads a mid-batch transient.
        if removed.iter().any(|turn_id| !started.contains(turn_id)) {
            cx.emit(super::SessionEvent::ProviderApprovalsChanged {
                session_id: self.session_id.clone(),
            });
        }
        // Every finished turn the batch replayed, settled once: a reopen of
        // N turns is one event, not N (docs/81 A F14).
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

    /// docs/90 F-267: a history that comes back with a stopped reply's
    /// "Stopped" row but not all it had said gets the reply Baaz showed.
    fn restore_stopped_turns(&mut self, cx: &mut Context<Self>) {
        if self.stopped_turns.is_empty() {
            return;
        }
        let Some(session) = self.store.session() else { return };
        let stopped = |turn: &Turn| turn.blocks().iter().any(|block| matches!(block, Block::Marker { kind: aui_protocol::MarkerKind::TurnCancelled, .. }));
        let thinner: HashSet<String> = session
            .turns
            .iter()
            .filter(|turn| self.stopped_turns.iter().any(|kept| kept.id() == turn.id() && stopped(turn) && kept.blocks().len() > turn.blocks().len()))
            .map(|turn| turn.id().to_owned())
            .collect();
        if thinner.is_empty() {
            return;
        }
        let (mut back, rest): (Vec<Turn>, Vec<Turn>) = std::mem::take(&mut self.stopped_turns).into_iter().partition(|kept| thinner.contains(kept.id()));
        self.stopped_turns = rest;
        // Kept as it stood when it stopped, its open card too (F-366).
        super::settle_history(&mut back);
        let landed = self.store.apply_deltas(back.into_iter().map(|turn| Delta::TurnReplaced { turn }).collect());
        self.announce_landed(&landed, cx);
    }

    /// docs/90 F-266: each echoed message takes its "sent" row away.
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

    /// docs/90 1.4 (F-073, F-019): a user turn the provider echoes while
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
    /// a reopened session keeps the order it had live (F-209). A provider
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
                    // it (F-019's "steer drawn after the answer").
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
                    // (F-345: the answered card stood open).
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
    /// has no send to move its row (F-373).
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
mod tests {
    use crate::test_support::*;
    /// docs/81 A F25: the newest question is the last to arrive, not the
    /// largest id string ("q-9" > "q-10" as strings).
    #[test]
    fn the_newest_question_is_the_last_to_arrive() {
        let mut questions = ExternalQuestions::default();
        for (id, headline) in [("q-9", "older"), ("q-10", "newer")] {
            questions.record(ExternalQuestion { id: id.into(), session_id: "s".into(), headline: headline.into() });
        }
        assert_eq!(questions.newest_headline().as_deref(), Some("newer"));
    }

    use super::*;
    use crate::layout::LayoutGlobal as _;
    use gpui::Entity;

    /// Submit through the gate and forward what the scripted provider emits
    /// onto the lane channel, the way the connection bridge does.
    fn submit_and_deliver(
        view: &Entity<SessionView>,
        tx: &futures::channel::mpsc::UnboundedSender<provider::ProviderEvent>,
        vc: &mut gpui::VisualTestContext,
        text: &str,
    ) {
        vc.update(|_, cx| {
            let lane = view.read(cx).rt(cx).test_provider();
            let guard = lane.lock().expect("lane provider");
            guard
                .send(provider::Command::SubmitInput {
                    request_id: "r-1".into(),
                    session_id: "s-1".into(),
                    parts: vec![provider::SubmissionPart::Text(text.to_owned())],
                    display_text: None,
                    effort: None,
                })
                .expect("scripted providers take input");
            for event in guard.events().try_iter() {
                tx.unbounded_send(event).expect("the lane channel is open");
            }
        });
        vc.run_until_parked();
    }

    fn assistant_texts(view: &Entity<SessionView>, vc: &mut gpui::VisualTestContext) -> Vec<String> {
        vc.update(|_, cx| {
            view.read(cx)
                .rt(cx).session()
                .map(|session| {
                    session
                        .turns
                        .iter()
                        .flat_map(|turn| turn.blocks())
                        .filter_map(|block| match block {
                            aui_protocol::Block::Text { text, .. } => Some(text.clone()),
                            _ => None,
                        })
                        .collect()
                })
                .unwrap_or_default()
        })
    }

    #[gpui::test]
    fn provider_lane_folds_scripted_deltas(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (view, tx) = open_lane_view(vc, "s-1");
        vc.update(|_, cx| {
            // Four runtime tasks: the lane's one drain loop, plus the one-shot
            // `ListPending` the open pulls so a missed approval still
            // shows, plus the one-shot `ListModels` the open pulls so the
            // menu lists what the child returns, plus the stored-session
            // read the open queues behind the database writer.
            assert_eq!(view.read(cx).rt(cx).tasks.len(), 4, "the drain loop, the open's two pulls and its stored read");
            assert!(view.read(cx).rt(cx).provider_kind() != crate::providers::ProviderId::Muse);
        });
        submit_and_deliver(&view, &tx, vc, "hello");
        let texts = assistant_texts(&view, vc);
        assert!(
            texts.iter().any(|text| text.contains("echo: hello")),
            "the folded session has the scripted turn text, drew {texts:?}"
        );
    }

    /// Claude Code acks a submit before the CLI names the turn: the ack's
    /// id is the adapter's handle, the turn streams under its first API
    /// message id. `TurnIdentified` maps one onto the other, so everything
    /// keyed by the ack — the plan turn, the late-ack staleness check, an
    /// ack that lands after its alias — reads the streamed turn.
    #[gpui::test]
    fn turn_identified_maps_the_ack_id_onto_the_streamed_turn(cx: &mut gpui::TestAppContext) {
        use aui_protocol::{Delta, Turn, TurnMeta};
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (view, tx) = open_lane_view_as(vc, "s-1", "claude-code");
        vc.update(|_, cx| view.update(cx, |view, cx| view.runtime().as_mut(cx).plan_turns.insert("r-1".to_owned())));
        vc.update(|_, _| {
            tx.unbounded_send(provider::ProviderEvent::TurnIdentified {
                session_id: "s-1".to_owned(),
                accepted: "r-1".to_owned(),
                turn_id: "msg-1".to_owned(),
            })
            .expect("the lane channel is open");
        });
        vc.run_until_parked();
        vc.update(|_, cx| {
            let view = view.read(cx);
            assert!(view.rt(cx).plan_turns.contains("msg-1"), "the plan turn re-keys");
            assert_eq!(view.rt(cx).streamed_turn_id("r-1"), "msg-1");
            assert_eq!(view.rt(cx).streamed_turn_id("r-other"), "r-other", "an unaliased ack is its own id");
            assert!(!view.rt(cx).provider_turn_finished("r-1"), "not finished yet");
        });
        vc.update(|_, _| {
            tx.unbounded_send(provider::ProviderEvent::Deltas {
                session_id: Some("s-1".to_owned()),
                deltas: vec![
                    Delta::TurnStarted {
                        turn: Turn::Assistant {
                            id: "msg-1".to_owned(),
                            blocks: Vec::new(),
                            meta: TurnMeta::default(),
                            timestamp: None,
                        },
                    },
                    Delta::TurnFinished { turn_id: "msg-1".to_owned(), meta: TurnMeta::default() },
                ],
            })
            .expect("the lane channel is open");
        });
        vc.run_until_parked();
        vc.update(|_, cx| {
            assert!(
                view.read(cx).rt(cx).provider_turn_finished("r-1"),
                "a late ack for a finished turn reads stale through its alias"
            );
        });
    }

    #[gpui::test]
    fn approval_requested_lands_in_external_approvals(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (view, tx) = open_lane_view(vc, "s-1");
        vc.update(|_, _| {
            tx.unbounded_send(provider::ProviderEvent::ApprovalRequested {
                session_id: "s-1".to_owned(),
                approval_id: "ap-1".to_owned(),
                headline: "rm -rf /tmp/probe".to_owned(),
                options: provider::ApprovalOption::of_choices(&provider_codex::fold::codex_choices(true)),
            })
            .expect("the lane channel is open");
        });
        vc.run_until_parked();
        vc.update(|_, cx| {
            let approval = view
                .read(cx)
                .rt(cx).external_approvals
                .get("ap-1")
                .expect("the tap parks on the approvals surface");
            assert_eq!(approval.headline, "rm -rf /tmp/probe");
        });
    }

    /// T3b, typed since docs/82 5.5: an MCP tool-call elicitation tap
    /// parks with the answers it takes, in the one vocabulary, and the
    /// card's first digit travels as one `DecideApproval` carrying the
    /// option's own choice id (`accept`) — read off the seam's typed
    /// options, never off the approval id's prefix.
    #[gpui::test]
    fn elicitation_tap_parks_answerable_and_allows(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (adapter, handle) = RecordingProvider::new();
        let (view, tx) = open_recording_view(vc, "s-1", "codex", adapter);
        vc.update(|_, _| {
            tx.unbounded_send(provider::ProviderEvent::ApprovalRequested {
                session_id: "s-1".to_owned(),
                approval_id: "mcp-elicitation-0".to_owned(),
                headline: "Allow the baaz MCP server to run tool \"terminal_run\"?".to_owned(),
                options: provider::ApprovalOption::of_choices(&provider_codex::fold::codex_choices(false)),
            })
            .expect("the lane channel is open");
        });
        vc.run_until_parked();
        vc.update(|window, cx| {
            let approval = view
                .read(cx)
                .rt(cx).external_approvals
                .get("mcp-elicitation-0")
                .cloned()
                .expect("the tap parks on the approvals surface");
            let answers: Vec<_> = approval.options.iter().map(|option| option.answer).collect();
            assert_eq!(answers, [provider::ApprovalAnswer::Once, provider::ApprovalAnswer::Deny], "no session scope on an elicitation");
            view.update(cx, |view, cx| view.choose(1, window, cx)).expect("the first answer is Once");
        });
        vc.run_until_parked();
        let decides: Vec<_> = handle
            .commands_of("decide-approval")
            .into_iter()
            .filter(|c| matches!(c, provider::Command::DecideApproval { .. }))
            .collect();
        assert_eq!(decides.len(), 1, "one DecideApproval leaves the lane, drew {decides:?}");
        match &decides[0] {
            provider::Command::DecideApproval { approval, choice, .. } => {
                assert_eq!(approval, "mcp-elicitation-0");
                assert_eq!(choice, "accept", "Once travels as the wire's accept");
            }
            other => panic!("a press must travel as DecideApproval, travelled as {other:?}"),
        }
    }

    #[gpui::test]
    fn a_lane_approval_tap_drives_the_needs_you_row(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (view, tx) = open_lane_view(vc, "s-1");
        vc.update(|_, _| {
            tx.unbounded_send(provider::ProviderEvent::ApprovalRequested {
                session_id: "s-1".to_owned(),
                approval_id: "ap-1".to_owned(),
                headline: "rm -rf /tmp/probe".to_owned(),
                options: provider::ApprovalOption::of_choices(&provider_codex::fold::codex_choices(true)),
            })
            .expect("the lane channel is open");
        });
        vc.run_until_parked();
        vc.update(|_, cx| {
            // The tap lives beside the fold, so the row reads it from
            // there: without the `row_pending` fallback the row said
            // `Working` while the approval waited.
            let (approval, _) = view.read(cx).rt(cx).row_pending();
            assert_eq!(approval.as_deref(), Some("rm -rf /tmp/probe"));
            assert_eq!(
                view.read(cx).rt(cx).waiting_on_you(),
                Some((1, 0)),
                "the needs-you banner lights for a lane approval too"
            );
        });
    }

    #[gpui::test]
    fn a_late_stop_settlement_releases_only_one_held_prompt(cx: &mut gpui::TestAppContext) {
        let state = hermetic_state("late-stop-held");
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (adapter, handle) = RecordingProvider::new();
        let (view, tx) = open_recording_view(vc, "s-1", "claude-code", adapter);
        let runtime = vc.update(|_, cx| view.read(cx).runtime().clone());
        vc.update(|_, cx| runtime.update(cx, |rt, cx| rt.send_text("A".into(), cx)));
        vc.run_until_parked();
        drain_recording(&view, &tx, vc);
        vc.update(|_, cx| runtime.update(cx, |rt, cx| {
            let a = rt.running.as_ref().expect("A started").turn_id.clone();
            rt.send_text("B".into(), cx);
            rt.send_text("C".into(), cx);
            assert_eq!(rt.held.len(), 2);
            rt.interrupt(cx);
            rt.on_provider_event(finished_turn(&a), cx);
            rt.on_provider_event(provider::ProviderEvent::TurnSettled {
                session_id: "s-1".into(), turn_id: a, outcome: provider::facts::TurnOutcome::Interrupted,
            }, cx);
            assert!(rt.submitting);
            assert_eq!(rt.held.iter().map(|held| held.text.as_str()).collect::<Vec<_>>(), ["C"]);
        }));
        vc.run_until_parked();
        let sends = handle.commands_of("submit-input");
        assert_eq!(sends.len(), 2);
        assert!(matches!(&sends[1], provider::Command::SubmitInput { display_text, .. } if display_text.as_deref() == Some("B")));
        restore_state(state);
    }

    #[gpui::test]
    fn recent_finished_turns_stay_settled_across_the_cap(cx: &mut gpui::TestAppContext) {
        use provider::ProviderEvent::{TurnIdentified, TurnRunning, TurnSettled};
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (view, _tx) = open_lane_view_as(vc, "s-1", "meta");
        vc.update(|_, cx| view.read(cx).runtime().clone().update(cx, |rt, cx| {
            let cap = super::super::MAX_COMPLETED_TURNS;
            for n in 0..=cap {
                let turn_id = format!("t-{n}");
                rt.on_provider_event(TurnIdentified {
                    session_id: "s-1".into(), accepted: format!("ack-{n}"), turn_id: turn_id.clone(),
                }, cx);
                rt.on_provider_event(TurnSettled {
                    session_id: "s-1".into(), turn_id, outcome: provider::facts::TurnOutcome::Completed,
                }, cx);
            }
            let recent = format!("t-{}", cap - 1);
            rt.on_provider_event(TurnRunning { session_id: "s-1".into(), turn_id: recent.clone() }, cx);
            assert!(!rt.busy(), "a replayed start for a recent finish raised Stop");
            assert!(rt.provider_turn_finished(&recent));
            assert!(rt.provider_turn_finished(&format!("ack-{}", cap - 1)));
            assert!(!rt.provider_turn_finished("t-0"), "the oldest finish was evicted");
            assert_eq!(rt.streamed_turn_id("ack-0"), "ack-0", "the oldest alias was evicted");
        }));
    }

    /// The facts a provider reports beside its transcript drive the same
    /// surfaces Muse's fold used to: the running turn and its settle, the
    /// queue strip, a prompt handed back, a failure that means signed out.
    #[gpui::test]
    fn facts_running_settled_and_restored_prompts_reach_the_view(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (view, tx) = open_lane_view_as(vc, "s-1", "meta");
        let send = |event: provider::ProviderEvent| tx.unbounded_send(event).expect("the lane channel is open");
        send(provider::ProviderEvent::TurnRunning { session_id: "s-1".into(), turn_id: "t-1".into() });
        let mut side = provider::facts::SessionSide::default();
        side.queued.push(provider::facts::QueuedTurn { turn_id: "t-q".into(), request_id: "r-q".into() });
        side.cursor = "c-9".into();
        send(provider::ProviderEvent::SessionFacts { session_id: "s-1".into(), side });
        vc.run_until_parked();
        vc.update(|_, cx| {
            let view = view.read(cx);
            assert_eq!(view.rt(cx).running.as_ref().map(|r| r.turn_id.as_str()), Some("t-1"), "running before any delta");
            assert_eq!(view.rt(cx).store.side().queued.len(), 1, "the queue strip has its row");
            assert_eq!(view.rt(cx).last_cursor().as_deref(), Some("c-9"), "a reconnect resumes after the cursor");
        });
        // A reclaimed row whose button asked for Edit: its words go back to
        // the composer by that intent.
        vc.update(|_, cx| {
            view.update(cx, |view, cx| {
                view.runtime().as_mut(cx).unqueueing.insert(
                    "t-q".into(),
                    super::super::PendingUnqueue { kind: super::super::Unqueue::Edit, text: "later".into() },
                );
            })
        });
        send(provider::ProviderEvent::PromptRestored {
            session_id: "s-1".into(),
            turn_id: Some("t-q".into()),
            text: "later".into(),
        });
        send(provider::ProviderEvent::TurnSettled {
            session_id: "s-1".into(),
            turn_id: "t-1".into(),
            outcome: provider::facts::TurnOutcome::Completed,
        });
        vc.run_until_parked();
        vc.update(|_, cx| {
            let view = view.read(cx);
            assert!(view.rt(cx).running.is_none(), "the settle stands the turn down");
            assert!(view.rt(cx).completed_turns.contains("t-1"));
            assert_eq!(view.rt(cx).pending_prompt.as_deref(), Some("later"), "the words are back in the composer");
            assert!(view.rt(cx).unqueueing.is_empty(), "the intent was used once");
        });
        // A re-delivered start for the settled turn marks nothing running.
        send(provider::ProviderEvent::TurnRunning { session_id: "s-1".into(), turn_id: "t-1".into() });
        // Another session's facts are not this view's.
        send(provider::ProviderEvent::SessionFacts {
            session_id: "other".into(),
            side: provider::facts::SessionSide::default(),
        });
        vc.run_until_parked();
        vc.update(|_, cx| {
            let view = view.read(cx);
            assert!(view.rt(cx).running.is_none());
            assert_eq!(view.rt(cx).store.side().queued.len(), 1);
        });
    }

    #[gpui::test]
    fn question_raised_is_recorded_and_connection_loss_banners(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (view, tx) = open_lane_view(vc, "s-1");
        vc.update(|_, _| {
            tx.unbounded_send(provider::ProviderEvent::QuestionRaised {
                session_id: "s-1".to_owned(),
                question_id: "q-1".to_owned(),
                headline: "Which region?".to_owned(),
            })
            .expect("the lane channel is open");
        });
        vc.run_until_parked();
        vc.update(|_, cx| {
            let question = view
                .read(cx)
                .rt(cx).external_questions
                .get("q-1")
                .expect("the tap is recorded for the question surface");
            assert_eq!(question.headline, "Which region?");
        });
        vc.update(|_, _| {
            tx.unbounded_send(provider::ProviderEvent::ConnectionLost { reason: "child exited".into() })
                .expect("the lane channel is open");
        });
        vc.run_until_parked();
        vc.update(|_, cx| {
            let view = view.read(cx);
            assert_eq!(
                view.rt(cx).banner_text(),
                Some(lost_banner(ProviderId::Codex).as_str()),
                "the lost connection shows the quiet lost banner"
            );
            assert_eq!(view.rt(cx).banner_action(), Some(&super::super::BannerAction::RetryNow));
            assert!(view.rt(cx).external_questions.is_empty(), "the dead child's question is gone");
        });
    }

    #[gpui::test]
    fn attachment_limit_replaces_the_previous_banner_action(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (view, _tx) = open_lane_view(vc, "s-1");
        let runtime = vc.update(|_, cx| view.read(cx).runtime().clone());
        vc.update(|_, cx| runtime.update(cx, |rt, cx| {
            for _ in 0..super::super::attachments::MAX_FILES {
                assert!(rt.attach_pasted_text("sample pasted text", cx));
            }
            rt.note_child_lost("child exited", Some(Vec::new()), cx);
            rt.note_child_lost("child exited again", Some(Vec::new()), cx);
            assert!(rt.child_failure().is_some());

            assert!(rt.attach_pasted_text("one file too many", cx));
            assert!(rt.banner_text().unwrap().contains("the paste was not attached"));
            let paste_action = rt.banner_action().cloned();
            let paste_failure = rt.child_failure().is_some();

            rt.note_folder_gone(cx);
            assert_eq!(rt.banner_action(), Some(&super::super::BannerAction::Locate));
            rt.attach_paths(vec![std::path::PathBuf::from("extra.txt")], cx);
            assert!(rt.banner_text().unwrap().contains("the rest were not attached"));
            assert_eq!(
                (paste_action, paste_failure, rt.banner_action().cloned()),
                (None, false, None),
                "the paste and drop limits must have no stale banner controls"
            );
        }));
    }

    #[gpui::test]
    fn agents_md_banner_reports_a_failed_append(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let workspace = std::env::temp_dir().join(format!("baaz-agents-md-blocked-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&workspace).unwrap();
        let note = workspace.join("note.md");
        std::fs::write(&note, "Remember the build steps.").unwrap();
        std::fs::create_dir(workspace.join("AGENTS.md")).unwrap();
        let vc = cx.add_empty_window();
        let (view, _tx) = open_lane_view(vc, "s-1");
        let runtime = vc.update(|_, cx| view.read(cx).runtime().clone());
        vc.update(|_, cx| runtime.update(cx, |rt, cx| {
            rt.suggest_agents_md("Build steps", note, workspace.clone(), cx);
            rt.run_banner_action(cx);
            std::fs::remove_dir_all(&workspace).unwrap();
            assert!(
                rt.banner_text().is_some_and(|message| message.starts_with("Could not add the note to AGENTS.md")),
                "a failed append must be visible after the button is pressed"
            );
            assert_eq!(rt.banner_action(), None);
        }));
    }

    #[gpui::test]
    fn a_second_child_loss_does_not_wait_for_a_busy_lane(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (view, _tx) = open_lane_view(vc, "s-1");
        let runtime = vc.update(|_, cx| view.read(cx).runtime().clone());
        let lane = vc.update(|_, cx| runtime.read(cx).test_provider());
        let (ready, held) = crossbeam_channel::bounded(1);
        let (release, released) = crossbeam_channel::bounded(1);
        let worker = std::thread::spawn(move || {
            let _guard = lane.lock().unwrap();
            ready.send(()).unwrap();
            let _ = released.recv_timeout(std::time::Duration::from_secs(2));
        });
        held.recv().unwrap();
        let start = std::time::Instant::now();
        vc.update(|_, cx| runtime.update(cx, |rt, cx| {
            rt.lost_at = Some(crate::clock::now_instant());
            rt.note_child_lost("child exited", None, cx);
            assert!(rt.child_failure().unwrap().stderr_excerpt.is_empty());
        }));
        let took = start.elapsed();
        let _ = release.send(());
        worker.join().unwrap();
        assert!(took < std::time::Duration::from_secs(1), "stderr peek waited {took:?}");
    }

    // `reconnected`'s guard test lives beside the view in `session.rs`:
    // driving it needs a real child handle, and this file must stay out of
    // the seam ratchet's coupling list.

    #[gpui::test]
    fn dropping_the_view_shuts_its_child_down(cx: &mut gpui::TestAppContext) {
        // The view here is its runtime's last holder, so dropping it drops
        // the runtime, whose `Drop` hangs up. A view dropped while the
        // registry still holds the runtime hangs nothing up (see
        // `a_session_runs_to_completion_with_no_view`).
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (view, tx) = open_lane_view(vc, "s-1");
        // The lane's provider, held past the view so the shutdown below is
        // observable: scripted providers share state across handles, and a
        // shut one refuses every later command as shut down.
        let lane = vc.update(|_, cx| view.read(cx).rt(cx).test_provider());
        drop(view);
        drop(tx);
        vc.run_until_parked();
        // Dropped entities are reclaimed at the end of the effect cycle, so
        // the view's `Drop` — which hangs up the child — runs on the next
        // update, not on the `drop` above.
        vc.update(|_, _| {});
        vc.run_until_parked();
        let guard = lane.lock().expect("lane provider");
        match guard.send(provider::Command::SubmitInput {
            request_id: "r-late".into(),
            session_id: "s-1".into(),
            parts: vec![provider::SubmissionPart::Text("too late".into())],
            display_text: None,
            effort: None,
        }) {
            Err(provider::ProviderError::Unavailable { reason }) => {
                assert!(reason.contains("shut down"), "the child hung up, not something else: {reason}");
            }
            other => panic!("a dropped view's child must refuse, answered {other:?}"),
        }
    }

    #[gpui::test]
    fn closing_a_lane_reaps_on_the_background_executor(cx: &mut gpui::TestAppContext) {
        reap_on_background(cx, ShutdownPath::Close);
    }

    #[gpui::test]
    fn quit_reaps_on_existing_workers(cx: &mut gpui::TestAppContext) {
        reap_on_background(cx, ShutdownPath::Quit);
    }

    #[gpui::test]
    fn quit_reaps_on_existing_workers_after_a_lane_leaves_the_registry(cx: &mut gpui::TestAppContext) {
        reap_on_background(cx, ShutdownPath::CloseThenQuit);
    }

    enum ShutdownPath { Close, Quit, CloseThenQuit }

    fn reap_on_background(cx: &mut gpui::TestAppContext, path: ShutdownPath) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (adapter, handle) = RecordingProvider::new();
        let (view, _tx) = open_recording_view(vc, "s-1", "codex", adapter);
        let (done, observed) = crossbeam_channel::bounded(1);
        vc.update(|_, cx| {
            let executor = cx.background_executor().clone();
            let scheduler_thread = std::thread::current().id();
            handle.inner.state.lock().unwrap().on_shutdown = Some(Box::new(move || {
                // GPUI's test scheduler runs foreground and background work on
                // one OS thread and marks which executor it is polling.
                done.send((std::thread::current().id() == scheduler_thread, executor.is_main_thread())).unwrap();
            }));
            if !matches!(path, ShutdownPath::Quit) {
                view.read(cx).runtime().clone().update(cx, |rt, _| rt.shutdown_lane());
            }
            if !matches!(path, ShutdownPath::Close) {
                let active = matches!(path, ShutdownPath::Quit).then_some(&view);
                crate::app::SessionRegistry::default().shutdown_all(active, cx);
                assert!(!observed.is_empty(), "quit returned before the child was reaped");
            }
        });
        vc.run_until_parked();
        assert_eq!(observed.try_recv().unwrap(), (true, false), "hang-up must use an existing background worker");
    }

    /// docs/81 A F12: hanging a lane up never waits on the UI thread for a
    /// command in flight. The lane's mutex is held (a revive on a hung
    /// child, say); the hang-up reaches the child while its command lock is held.
    #[gpui::test]
    fn a_hang_up_never_waits_on_a_command_in_flight(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (view, _tx) = open_lane_view(vc, "s-1");
        // Finish the open's catalog and pending-request reads before
        // holding the command lock on the deterministic scheduler.
        vc.run_until_parked();
        let lane = vc.update(|_, cx| view.read(cx).rt(cx).test_provider());
        let in_flight = lane.lock().expect("lane provider");
        // Held on this very thread: a hang-up that waited would never return.
        vc.update(|_, cx| view.read(cx).runtime().clone().update(cx, |rt, _| rt.shutdown_lane()));
        vc.run_until_parked();
        drop(in_flight);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            let refused = lane.lock().expect("lane provider").send(provider::Command::SubmitInput {
                request_id: "r-late".into(),
                session_id: "s-1".into(),
                parts: vec![provider::SubmissionPart::Text("after the hang-up".into())],
                display_text: None,
                effort: None,
            });
            if matches!(&refused, Err(provider::ProviderError::Unavailable { reason }) if reason.contains("shut down")) {
                break;
            }
            assert!(std::time::Instant::now() < deadline, "the hang-up landed once the command let go, answered {refused:?}");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    /// Every lane survives a lost child (docs/71 §2): a Codex lane keeps
    /// its provider (no hang-up — its adapter revives on the next send),
    /// keeps draining, and wears the quiet banner with Retry now. A second
    /// loss inside the window with no turn finished stops it coming back
    /// on its own: the view hands the window the failure view
    /// (`ChildFailed`) and fails a waiting handoff (`Closed`).
    #[gpui::test]
    fn a_lost_lane_stays_open_and_a_second_loss_hands_over_the_failure(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (view, tx) = open_lane_view(vc, "s-1");
        let seen = std::rc::Rc::new(std::cell::RefCell::new(Vec::<&'static str>::new()));
        vc.update(|_, cx| {
            let seen = seen.clone();
            let sub = cx.subscribe(&view.read(cx).runtime().clone(), move |_, event: &super::super::SessionEvent, _| match event {
                super::super::SessionEvent::ChildFailed { message, .. } => {
                    assert_eq!(message, "child exited again");
                    seen.borrow_mut().push("failed");
                }
                super::super::SessionEvent::Closed => seen.borrow_mut().push("closed"),
                super::super::SessionEvent::ProviderApprovalsChanged { .. } => seen.borrow_mut().push("rows"),
                _ => {}
            });
            std::mem::forget(sub);
        });
        tx.unbounded_send(provider::ProviderEvent::ConnectionLost { reason: "child exited".into() })
            .expect("the lane channel is open");
        vc.run_until_parked();
        assert_eq!(*seen.borrow(), ["rows"], "one loss: the rows re-read, nothing closes");
        let lane = vc.update(|_, cx| view.read(cx).rt(cx).test_provider());
        let still_open = lane.lock().expect("lane provider").send(provider::Command::FollowSession {
            session_id: "s-1".into(),
            after: None,
        });
        assert!(still_open.is_ok(), "the provider was not hung up: {still_open:?}");
        // The lane still drains: a revived child's tap reaches the surface.
        tx.unbounded_send(provider::ProviderEvent::ApprovalRequested {
            session_id: "s-1".to_owned(),
            approval_id: "ap-revived".to_owned(),
            headline: "from the revived child".to_owned(),
            options: provider::ApprovalOption::of_choices(&provider_codex::fold::codex_choices(true)),
        })
        .expect("the lane still drains after the loss");
        vc.run_until_parked();
        vc.update(|_, cx| {
            assert!(view.read(cx).rt(cx).external_approvals.get("ap-revived").is_some(), "the revived ask surfaces");
            assert_eq!(view.read(cx).rt(cx).banner_action(), Some(&super::super::BannerAction::RetryNow));
        });
        // The revive restored the connection: the lost banner stands down.
        tx.unbounded_send(provider::ProviderEvent::ConnectionRestored).expect("the lane channel is open");
        vc.run_until_parked();
        vc.update(|_, cx| assert!(view.read(cx).rt(cx).banner_text().is_none(), "restored takes the banner down"));
        tx.unbounded_send(provider::ProviderEvent::ConnectionLost { reason: "child exited again".into() })
            .expect("the lane channel is open");
        vc.run_until_parked();
        // The middle "rows" is the revived child's tap (docs/90 1.6: a tap
        // re-reads the row and its lead, card or not).
        assert_eq!(*seen.borrow(), ["rows", "rows", "rows", "failed", "closed"], "the second loss hands over");
    }

    /// A finished turn between two losses means the lane was healthy: the
    /// second loss is a first one again, never the failure view.
    #[gpui::test]
    fn a_finished_turn_between_losses_restarts_the_count(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (view, tx) = open_lane_view(vc, "s-1");
        let failed = std::rc::Rc::new(std::cell::Cell::new(false));
        vc.update(|_, cx| {
            let failed = failed.clone();
            let sub = cx.subscribe(&view.read(cx).runtime().clone(), move |_, event: &super::super::SessionEvent, _| {
                if matches!(event, super::super::SessionEvent::ChildFailed { .. }) {
                    failed.set(true);
                }
            });
            std::mem::forget(sub);
        });
        tx.unbounded_send(provider::ProviderEvent::ConnectionLost { reason: "first".into() }).expect("open");
        vc.run_until_parked();
        submit_and_deliver(&view, &tx, vc, "after the revive");
        tx.unbounded_send(provider::ProviderEvent::ConnectionLost { reason: "second".into() }).expect("open");
        vc.run_until_parked();
        assert!(!failed.get(), "a finished turn in between restarts the count");
        vc.update(|_, cx| {
            assert_eq!(view.read(cx).rt(cx).banner_action(), Some(&super::super::BannerAction::RetryNow), "the quiet banner again");
        });
    }

    /// A lost connection mid-turn settles everything the dead child left
    /// waiting (2026-10-15: "Finishing up… memory reminders" forever): the
    /// running turn, its approval, its question. A Claude Code lane keeps
    /// draining, because its adapter resumes the session on the next send
    /// and the resumed child speaks on the same stream.
    #[gpui::test]
    fn a_lost_connection_settles_the_turn_and_a_claude_lane_keeps_listening(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (view, tx) = open_lane_view_as(vc, "s-1", "claude-code");
        vc.update(|_, cx| {
            view.update(cx, |view, cx| {
                assert_eq!(view.rt(cx).provider_kind(), ProviderId::ClaudeCode);
                view.runtime().as_mut(cx).running = Some(super::super::Running {
                    turn_id: "t-1".to_owned(),
                    started: crate::clock::now_instant(),
                });
                view.runtime().clone().update(cx, |rt, cx| rt.inject_external_approval(
                    ExternalApproval {
                        id: "ap-1".to_owned(),
                        session_id: "s-1".to_owned(),
                        provider: ProviderId::ClaudeCode,
                        options: provider::ApprovalOption::of_choices(&provider_claude_code::fold::approval_choices()),
                        headline: "Bash".to_owned(),
                        reason: "Bash".to_owned(),
                        stage_token: None,
                        decision_sent: None,
                    },
                    cx,
                ));
            });
        });
        let lost = provider::ProviderEvent::ConnectionLost { reason: "exited mid-turn".into() };
        tx.unbounded_send(lost).expect("the lane channel is open");
        vc.run_until_parked();
        vc.update(|_, cx| {
            let view = view.read(cx);
            assert!(!view.rt(cx).busy(), "no turn reads as running after the loss");
            assert!(view.rt(cx).external_approvals.get("ap-1").is_none(), "the dead child's ask is gone");
            assert_eq!(view.rt(cx).banner_text(), Some(lost_banner(ProviderId::ClaudeCode).as_str()));
        });
        tx.unbounded_send(provider::ProviderEvent::ApprovalRequested {
            session_id: "s-1".to_owned(),
            approval_id: "ap-2".to_owned(),
            headline: "from the resumed child".to_owned(),
            options: provider::ApprovalOption::of_choices(&provider_claude_code::fold::approval_choices()),
        })
        .expect("a Claude Code lane still drains after the loss");
        vc.run_until_parked();
        vc.update(|_, cx| {
            assert!(
                view.read(cx).rt(cx).external_approvals.get("ap-2").is_some(),
                "the resumed child's ask reaches the surface"
            );
        });
    }

    /// docs/90 11.8 (F-125), 12.1 (A-01): in Auto a command through Baaz's
    /// terminal tools puts a card up on every provider — Once, This session,
    /// Deny — that answers the held call; Once frees nothing else; This
    /// session covers the next command, not a push, which has its own; a
    /// worker's goes through on its lead's answer; in every other mode the
    /// call is let through (the provider asks or not); an ask whose turn
    /// ends is refused, not left hanging.
    #[gpui::test]
    fn a_terminal_command_asks_in_auto_on_every_provider(cx: &mut gpui::TestAppContext) {
        use crate::terminal::service::AskKind;
        use aui_protocol::{ApprovalState, Block, PermissionMode};
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        for (provider, kind, line) in ["muse", "codex", "claude-code"]
            .into_iter()
            .flat_map(|provider| [(provider, AskKind::Command, "npm test"), (provider, AskKind::Push(provider::shell_guard::Push::Plain), "git push origin main")])
        {
            let (view, _tx) = open_lane_view_as(vc, "s-1", provider);
            let runtime = vc.update(|_, cx| view.read(cx).runtime().clone());
            type Answer = Result<(), String>;
            let ask_of = |vc: &mut gpui::VisualTestContext, mode: PermissionMode, kind: AskKind, line: &str, lead_allows: bool| {
                let (tx, rx) = std::sync::mpsc::channel::<Answer>();
                vc.update(|_, cx| {
                    runtime.update(cx, |rt, cx| {
                        rt.store.set_mode(mode);
                        rt.ask_terminal(kind, line, crate::terminal::service::Runs::Terminal, lead_allows, Box::new(move |answer| drop(tx.send(answer))), cx);
                    })
                });
                rx
            };
            let ask = |vc: &mut gpui::VisualTestContext, mode: PermissionMode| ask_of(vc, mode, kind, line, false);
            let card = |vc: &mut gpui::VisualTestContext| {
                vc.update(|_, cx| {
                    let rt = runtime.read(cx);
                    let block = rt.session().and_then(|s| s.turns.iter().rev().find_map(|t| t.blocks().first().cloned()));
                    let Some(Block::Approval { id, state, choices, command, .. }) = block else { panic!("no card: {block:?}") };
                    (id, state, choices, command)
                })
            };
            let cards = |vc: &mut gpui::VisualTestContext| {
                vc.update(|_, cx| {
                    let rt = runtime.read(cx);
                    rt.session().map_or(0, |s| s.turns.iter().filter(|t| matches!(t.blocks(), [Block::Approval { .. }])).count())
                })
            };
            for mode in [PermissionMode::AllowAll, PermissionMode::PromptUnmatched, PermissionMode::DenyUnmatched] {
                let asked = ask(vc, mode);
                let holds = mode == PermissionMode::PromptUnmatched && kind != AskKind::Command;
                assert_eq!(asked.try_recv().is_err(), holds, "{provider} {mode:?} {kind:?}: only a push no card of the provider's was answered for");
                if holds {
                    let id = card(vc).0;
                    vc.update(|_, cx| runtime.update(cx, |rt, cx| rt.decide(id, "deny".into(), None, cx)));
                }
            }
            let denied = ask(vc, PermissionMode::OnRequest);
            assert!(denied.try_recv().is_err(), "{provider}: waits for the person");
            let (id, state, choices, command) = card(vc);
            assert!(matches!(state, ApprovalState::Pending), "{state:?}");
            assert_eq!(choices.iter().map(|c| c.label.as_str()).collect::<Vec<_>>(), ["Once", "This session", "Deny"]);
            assert!(command.contains(line), "{command}");
            assert_eq!(vc.update(|_, cx| runtime.read(cx).pending_external_approvals().len()), 1, "the row needs you");
            vc.update(|_, cx| runtime.update(cx, |rt, cx| rt.decide(id, "deny".into(), None, cx)));
            assert!(matches!(denied.try_recv(), Ok(Err(why)) if why.contains("said no")));
            assert_eq!(cards(vc), 0, "{provider}: an answered card leaves (F-168)");
            // Its turn ends first: the agent hears so.
            let dropped = ask(vc, PermissionMode::OnRequest);
            vc.update(|_, cx| runtime.update(cx, |rt, cx| rt.withdraw_turn_taps(cx)));
            assert!(matches!(dropped.try_recv(), Ok(Err(_))));
            assert!(matches!(card(vc).1, ApprovalState::Cancelled { .. }));
            // A worker's command goes through on its lead's answer; a push
            // never does.
            let led = ask_of(vc, PermissionMode::OnRequest, kind, line, true);
            assert_eq!(matches!(led.try_recv(), Ok(Ok(()))), kind == AskKind::Command, "{provider}");
            // Once: this one only.
            if kind == AskKind::Command {
                let once = ask(vc, PermissionMode::OnRequest);
                let id = card(vc).0;
                vc.update(|_, cx| runtime.update(cx, |rt, cx| rt.decide(id, "once".into(), None, cx)));
                assert!(matches!(once.try_recv(), Ok(Ok(()))));
            } else {
                vc.update(|_, cx| runtime.update(cx, |rt, cx| rt.withdraw_turn_taps(cx)));
            }
            // This session: allowed, and
            // the next one — one waiting beside it too — is not asked about.
            let beside = ask(vc, PermissionMode::OnRequest);
            assert!(beside.try_recv().is_err(), "{provider}: Once does not free the next");
            let allowed = ask(vc, PermissionMode::OnRequest);
            let id = card(vc).0;
            vc.update(|_, cx| runtime.update(cx, |rt, cx| rt.decide(id, "session".into(), None, cx)));
            assert!(matches!(allowed.try_recv(), Ok(Ok(()))));
            assert!(matches!(beside.try_recv(), Ok(Ok(()))), "{provider}: the same question is answered with it");
            assert!(matches!(ask(vc, PermissionMode::OnRequest).try_recv(), Ok(Ok(()))), "{provider}: allowed for the session");
            assert!(vc.update(|_, cx| runtime.read(cx).pending_external_approvals().is_empty()));
            // One kind's answer never covers the other.
            let (other, line) = if kind == AskKind::Command { (AskKind::Push(provider::shell_guard::Push::Plain), "git push") } else { (AskKind::Command, "npm test") };
            let still = ask_of(vc, PermissionMode::OnRequest, other, line, false);
            assert!(still.try_recv().is_err(), "{provider}: {other:?} still asks after {kind:?} was allowed");
            // docs/90 12.2: a force push asks every time, with no This session.
            let force = AskKind::Push(provider::shell_guard::Push::Force);
            let first = ask_of(vc, PermissionMode::OnRequest, force, "git push --force", true);
            let (id, _, choices, _) = card(vc);
            assert_eq!(choices.iter().map(|c| c.label.as_str()).collect::<Vec<_>>(), ["Once", "Deny"]);
            vc.update(|_, cx| runtime.update(cx, |rt, cx| rt.decide(id, "session".into(), None, cx)));
            assert!(matches!(first.try_recv(), Ok(Ok(()))));
            assert!(ask_of(vc, PermissionMode::OnRequest, force, "git push --force", true).try_recv().is_err(), "{provider}: asked again");
        }
    }

    /// F-177: Muse asked about a command on its own card, and Baaz asked
    /// again for the same one. A yes there answers Baaz's question for that
    /// command, once; "This session" there is "This session" here, and a
    /// push still has its own; nothing outlives the turn.
    #[gpui::test]
    fn a_yes_on_the_providers_own_terminal_card_is_not_asked_again(cx: &mut gpui::TestAppContext) {
        use crate::terminal::service::{AskKind, Runs};
        use provider::ApprovalAnswer::{Deny, Once, ThisSession};
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (view, _tx) = open_lane_view_as(vc, "s-1", "muse");
        let runtime = vc.update(|_, cx| view.read(cx).runtime().clone());
        let push = AskKind::Push(provider::shell_guard::Push::Plain);
        let say = |vc: &mut gpui::VisualTestContext, tool: &str, command: &str, choice: &str| {
            let choices = vec![Once.choice("once"), ThisSession.choice("session"), Deny.choice("deny")];
            let card = transcript_core::approval::card(command, tool, command, "", "", Default::default(), choices);
            vc.update(|_, cx| runtime.update(cx, |rt, _| {
                rt.append_client_block(command, card);
                rt.note_terminal_answer(command, choice);
            }));
        };
        let runs = |vc: &mut gpui::VisualTestContext, kind: AskKind, line: &str| {
            let (tx, rx) = std::sync::mpsc::channel::<Result<(), String>>();
            vc.update(|_, cx| runtime.update(cx, |rt, cx| {
                rt.store.set_mode(aui_protocol::PermissionMode::OnRequest);
                rt.ask_terminal(kind, line, Runs::Terminal, false, Box::new(move |answer| drop(tx.send(answer))), cx);
            }));
            matches!(rx.try_recv(), Ok(Ok(())))
        };
        say(vc, "mcp__baaz__terminal_run", "git push origin HEAD", "once");
        assert!(!runs(vc, push, "git push origin main"), "another command is another question");
        assert!(runs(vc, push, "git push origin HEAD"));
        assert!(!runs(vc, push, "git push origin HEAD"), "once");
        say(vc, "mcp__baaz__terminal_run", "ls a", "deny");
        assert!(!runs(vc, AskKind::Command, "ls a"), "a no is no yes");
        say(vc, "mcp__other__terminal_run", "ls b", "once");
        assert!(!runs(vc, AskKind::Command, "ls b"), "another server's tool");
        say(vc, "mcp__baaz__terminal_run", "ls c", "once");
        vc.update(|_, cx| runtime.update(cx, |rt, _| rt.clear_running()));
        assert!(!runs(vc, AskKind::Command, "ls c"), "its turn is over");
        say(vc, "mcp__baaz__terminal_run", "ls d", "session");
        assert!(runs(vc, AskKind::Command, "ls d") && runs(vc, AskKind::Command, "ls e"), "this session");
        assert!(!runs(vc, push, "git push"), "never a push");
        // F-235: the same in Ask, where the provider's "This session" frees
        // its whole tool: commands run on it, a push has Baaz's card.
        let in_ask = |vc: &mut gpui::VisualTestContext, kind: AskKind, line: &str| {
            let (tx, rx) = std::sync::mpsc::channel::<Result<(), String>>();
            vc.update(|_, cx| runtime.update(cx, |rt, cx| {
                rt.store.set_mode(aui_protocol::PermissionMode::PromptUnmatched);
                rt.ask_terminal(kind, line, Runs::Terminal, false, Box::new(move |answer| drop(tx.send(answer))), cx);
            }));
            matches!(rx.try_recv(), Ok(Ok(())))
        };
        assert!(in_ask(vc, AskKind::Command, "ls f"));
        assert!(!in_ask(vc, push, "git push origin main") && !in_ask(vc, AskKind::Push(provider::shell_guard::Push::Force), "git push --force"));
        say(vc, "mcp__baaz__terminal_run", "git push origin topic", "once");
        assert!(in_ask(vc, push, "git push origin topic"), "asked once, not twice");
    }

    // ------------------------------------------------- W3: actions on the lane

    /// W3's recording double: `Native` on every W3 capability (submit,
    /// steer, turn control, approvals, questions, shell, lifecycle,
    /// catalog, transcript) and refusing the rest — so each test below
    /// fails when its routing arm is removed, because the arm's command
    /// never lands in `received`. W4 adds fork, compact and session
    /// config as `Native` for the same reason, and serves a configurable
    /// model catalog on `ListModels` (empty by default, which folds to
    /// the typed-reason row).
    ///
    /// Lives in baaz test code only: the provider crate's own
    /// [`provider::scripted::ScriptedProvider`] answers sessions, input and
    /// their settings and nothing else, and the crate itself is untouched.
    struct RecordingProvider {
        inner: std::sync::Arc<RecordingInner>,
    }

    struct RecordingInner {
        state: Mutex<RecordingState>,
        tx: crossbeam_channel::Sender<provider::ProviderEvent>,
        rx: crossbeam_channel::Receiver<provider::ProviderEvent>,
    }

    struct RecordingState {
        on_shutdown: Option<Box<dyn FnOnce() + Send>>,
        connected: bool,
        next_turn: u64,
        received: Vec<provider::Command>,
        pending_approvals: Vec<provider::PendingApproval>,
        pending_questions: Vec<provider::PendingQuestion>,
        catalog: Vec<provider::ModelSummary>,
        catalog_provider: String,
        submit_error: Option<provider::ProviderError>,
        decision_error: Option<provider::ProviderError>,
        fail_interrupt: bool,
        usage: Option<provider::UsageReport>,
        /// Approvals already answered: a second decision for one of these
        /// is refused as unknown, the way a live adapter refuses it once
        /// its pending request is gone.
        decided: std::collections::HashSet<String>,
        /// Queue a submit behind an open turn, as Muse does, instead of
        /// starting it at once.
        queue_while_open: bool,
        /// A mode pick governs from the next turn, as Codex's does.
        modes_wait: bool,
        /// The turn the double last started and has not finished.
        open_turn: Option<String>,
        /// Submits queued behind it: (queued turn id, request id, text).
        queued: Vec<(String, String, String)>,
    }

    /// Shared handle to what the double saw, held past the view.
    #[derive(Clone)]
    struct RecordingHandle {
        inner: std::sync::Arc<RecordingInner>,
    }

    impl RecordingHandle {
        /// Serve `models` from `ListModels` from now on, the way Claude
        /// Code's fold does once the child's `initialize` answer lands.
        fn set_catalog(&self, models: Vec<provider::ModelSummary>) {
            let mut state = self.inner.state.lock().expect("recording mutex");
            state.catalog = models;
            state.catalog_provider = "anthropic".to_owned();
        }

        /// Serve a usage reading from `read_usage`, the way a live fold
        /// does after the wire speaks.
        fn set_usage(&self, report: provider::UsageReport) {
            self.inner.state.lock().expect("recording mutex").usage = Some(report);
        }

        fn received(&self) -> Vec<provider::Command> {
            self.inner.state.lock().expect("recording mutex").received.clone()
        }

        /// Answer mode picks as governing from the next turn, as Codex does.
        fn modes_wait(&self) {
            self.inner.state.lock().expect("recording mutex").modes_wait = true;
        }

        /// Queue submits behind an open turn from now on, the way Muse
        /// acks `queued: true` while a turn runs.
        fn queue_while_open(&self) {
            self.inner.state.lock().expect("recording mutex").queue_while_open = true;
        }

        /// The open turn's `turn/completed`: its finish and settle, then
        /// the first queued submit starts (its queue row leaves, its user
        /// echo and reply turn land) — what Muse does at the end of a
        /// reminder tail.
        fn complete_open_turn(&self) {
            let (finished, next) = {
                let mut state = self.inner.state.lock().expect("recording mutex");
                let finished = state.open_turn.take();
                let next = (!state.queued.is_empty()).then(|| state.queued.remove(0));
                if let Some((turn_id, _, _)) = &next {
                    state.open_turn = Some(turn_id.clone());
                }
                (finished, next)
            };
            let emit = |event| {
                let _ = self.inner.tx.send(event);
            };
            if let Some(turn_id) = finished {
                emit(provider::ProviderEvent::Deltas {
                    session_id: Some("s-1".into()),
                    deltas: vec![aui_protocol::Delta::TurnFinished { turn_id: turn_id.clone(), meta: aui_protocol::TurnMeta::default() }],
                });
                emit(provider::ProviderEvent::TurnSettled {
                    session_id: "s-1".into(),
                    turn_id,
                    outcome: provider::facts::TurnOutcome::Completed,
                });
            }
            if let Some((turn_id, _, text)) = next {
                emit(provider::ProviderEvent::SessionFacts { session_id: "s-1".into(), side: Default::default() });
                emit(provider::ProviderEvent::Deltas {
                    session_id: Some("s-1".into()),
                    deltas: vec![
                        aui_protocol::Delta::TurnStarted {
                            turn: aui_protocol::Turn::User {
                                id: format!("u-{turn_id}"),
                                text,
                                attachments: Vec::new(),
                                mentions: Vec::new(),
                                timestamp: None,
                            },
                        },
                        aui_protocol::Delta::TurnStarted {
                            turn: aui_protocol::Turn::Assistant {
                                id: turn_id.clone(),
                                blocks: Vec::new(),
                                meta: aui_protocol::TurnMeta::default(),
                                timestamp: None,
                            },
                        },
                    ],
                });
                emit(provider::ProviderEvent::TurnRunning { session_id: "s-1".into(), turn_id });
            }
        }

        fn commands_of(&self, capability: &str) -> Vec<provider::Command> {
            self.received().into_iter().filter(|c| c.capability() == capability).collect()
        }

        fn question_commands(&self) -> Vec<provider::Command> {
            self.received()
                .into_iter()
                .filter(|c| {
                    matches!(
                        c,
                        provider::Command::AnswerQuestion { .. }
                            | provider::Command::DismissQuestion { .. }
                            | provider::Command::ClarifyQuestion { .. }
                    )
                })
                .collect()
        }
    }

    impl RecordingProvider {
        fn new() -> (Self, RecordingHandle) {
            Self::with_pending(Vec::new(), Vec::new())
        }

        /// A double whose `SubmitInput` is refused: the submit never
        /// leaves, so the view must drop its optimistic turn and idle.
        fn failing_submit() -> (Self, RecordingHandle) {
            let (adapter, handle) = Self::with_pending(Vec::new(), Vec::new());
            adapter.inner.state.lock().expect("recording mutex").submit_error = Some(provider::ProviderError::Unavailable {
                reason: "the child is down".into(),
            });
            (adapter, handle)
        }

        /// A double whose `InterruptTurn` is refused: the stop never
        /// lands, so an early stop must still settle the view itself.
        fn failing_interrupt() -> (Self, RecordingHandle) {
            let (adapter, handle) = Self::with_pending(Vec::new(), Vec::new());
            adapter.inner.state.lock().expect("recording mutex").fail_interrupt = true;
            (adapter, handle)
        }

        /// A double serving a model catalog: `ListModels` answers `models`
        /// with `active` flagging the effective model, the way a live child
        /// does. Fork, compact and session config answer `Native` here so
        /// each W4 routing arm has something to land in `received`.
        fn with_catalog(models: Vec<provider::ModelSummary>) -> (Self, RecordingHandle) {
            let (adapter, handle) = Self::with_pending(Vec::new(), Vec::new());
            {
                let mut state = adapter.inner.state.lock().expect("recording mutex");
                state.catalog = models;
                state.catalog_provider = "recording".to_owned();
            }
            (adapter, handle)
        }

        fn with_pending(
            approvals: Vec<provider::PendingApproval>,
            questions: Vec<provider::PendingQuestion>,
        ) -> (Self, RecordingHandle) {
            let (tx, rx) = crossbeam_channel::unbounded();
            let inner = std::sync::Arc::new(RecordingInner {
                state: Mutex::new(RecordingState {
                    on_shutdown: None,
                    connected: false,
                    next_turn: 0,
                    received: Vec::new(),
                    pending_approvals: approvals,
                    pending_questions: questions,
                    catalog: Vec::new(),
                    catalog_provider: "recording".to_owned(),
                    submit_error: None,
                    decision_error: None,
                    fail_interrupt: false,
                    usage: None,
                    decided: std::collections::HashSet::new(),
                    queue_while_open: false,
                    modes_wait: false,
                    open_turn: None,
                    queued: Vec::new(),
                }),
                tx,
                rx,
            });
            (Self { inner: inner.clone() }, RecordingHandle { inner })
        }

        fn emit(&self, event: provider::ProviderEvent) {
            let _ = self.inner.tx.send(event);
        }
    }

    impl provider::ProviderAdapter for RecordingProvider {
        fn id(&self) -> provider::ProviderId {
            aui_protocol::Provider::Codex
        }

        fn connect(&mut self, _client: &provider::ConnectInfo) -> Result<provider::Handshake, provider::ProviderError> {
            let mut state = self.inner.state.lock().expect("recording mutex");
            if state.connected {
                return Err(provider::ProviderError::Rejected { reason: "already connected".into() });
            }
            state.connected = true;
            Ok(provider::Handshake {
                provider: aui_protocol::Provider::Codex,
                agent_name: "recording".into(),
                agent_version: "0.0.0".into(),
            })
        }

        fn capabilities(&self) -> provider::CapabilitySet {
            use provider::{Capability, CapabilityState};
            let native = CapabilityState::Native;
            let off = || CapabilityState::Unavailable {
                reason: "the recording double answers nothing here".into(),
            };
            provider::CapabilitySet::new([
                (Capability::SessionLifecycle, native.clone()),
                (Capability::ForkSession, native.clone()),
                (Capability::CompactSession, native.clone()),
                (Capability::SessionConfig, native.clone()),
                (Capability::SessionShell, native.clone()),
                (Capability::SubmitTurn, native.clone()),
                (Capability::SteerTurn, native.clone()),
                (Capability::TurnControl, native.clone()),
                (Capability::ModelCatalog, native.clone()),
                (Capability::Approvals, native.clone()),
                (Capability::Questions, native.clone()),
                (Capability::Transcript, native.clone()),
                (Capability::Account, off()),
                (Capability::ClientTools, off()),
                (Capability::ReasoningTraces, off()),
                (Capability::SubagentTurns, off()),
                (Capability::ImageInput, native.clone()),
            ])
        }

        fn dispatch(&self, command: provider::Command) -> Result<provider::Ack, provider::ProviderError> {
            let turn_id = {
                let mut state = self.inner.state.lock().expect("recording mutex");
                if !state.connected {
                    return Err(provider::ProviderError::Unavailable { reason: "not connected".into() });
                }
                state.received.push(command.clone());
                state.next_turn += 1;
                format!("a-{}", state.next_turn)
            };
            match command {
                provider::Command::OpenSession { .. } => {
                    Ok(provider::Ack::Session { session_id: "s-1".into(), title: None })
                }
                provider::Command::SubmitInput { session_id, parts, request_id, .. } => {
                    // An open turn, deliberately never finished here: the
                    // test finishes it when it wants the stop button down.
                    if let Some(error) = self.inner.state.lock().expect("recording mutex").submit_error.clone() {
                        return Err(error);
                    }
                    let text = parts
                        .iter()
                        .filter_map(|part| match part {
                            provider::SubmissionPart::Text(text) => Some(text.clone()),
                            provider::SubmissionPart::Image { .. } => None,
                        })
                        .collect::<Vec<_>>()
                        .join("");
                    // Behind an open turn, Muse-style: queued, a queue row
                    // in the facts, nothing in the transcript yet.
                    let queued_side = {
                        let mut state = self.inner.state.lock().expect("recording mutex");
                        if state.queue_while_open && state.open_turn.is_some() {
                            state.queued.push((turn_id.clone(), request_id.clone(), text.clone()));
                            let queued = state
                                .queued
                                .iter()
                                .map(|(turn_id, request_id, _)| provider::facts::QueuedTurn { turn_id: turn_id.clone(), request_id: request_id.clone() })
                                .collect();
                            Some(provider::facts::SessionSide { queued, ..Default::default() })
                        } else {
                            state.open_turn = Some(turn_id.clone());
                            None
                        }
                    };
                    if let Some(side) = queued_side {
                        self.emit(provider::ProviderEvent::SessionFacts { session_id, side });
                        return Ok(provider::Ack::TurnAccepted { turn_id, queued: true });
                    }
                    let n = turn_id.clone();
                    self.emit(provider::ProviderEvent::Deltas {
                        session_id: Some(session_id),
                        deltas: vec![
                            aui_protocol::Delta::TurnStarted {
                                turn: aui_protocol::Turn::User {
                                    id: format!("u-{n}"),
                                    text,
                                    attachments: Vec::new(),
                                    mentions: Vec::new(),
                                    timestamp: None,
                                },
                            },
                            aui_protocol::Delta::TurnStarted {
                                turn: aui_protocol::Turn::Assistant {
                                    id: turn_id.clone(),
                                    blocks: Vec::new(),
                                    meta: aui_protocol::TurnMeta::default(),
                                    timestamp: None,
                                },
                            },
                        ],
                    });
                    Ok(provider::Ack::TurnAccepted { turn_id, queued: false })
                }
                provider::Command::SteerInput { .. } => Ok(provider::Ack::Accepted),
                provider::Command::InterruptTurn { session_id, turn, .. } => {
                    // The interrupted turn still finishes — Codex ends
                    // `interrupt.jsonl` at `turn/completed` with
                    // `status: "interrupted"` — so the stop button drops.
                    if self.inner.state.lock().expect("recording mutex").fail_interrupt {
                        return Err(provider::ProviderError::Unavailable {
                            reason: "the child is down".into(),
                        });
                    }
                    if let Some(finished) = turn {
                        self.emit(provider::ProviderEvent::Deltas {
                            session_id: Some(session_id),
                            deltas: vec![aui_protocol::Delta::TurnFinished {
                                turn_id: finished,
                                meta: aui_protocol::TurnMeta::default(),
                            }],
                        });
                    }
                    Ok(provider::Ack::Accepted)
                }
                provider::Command::ReclaimQueued { .. } => {
                    Ok(provider::Ack::Accepted)
                }
                // No auto-resolve, ever: the card waits for the test's
                // explicit resolution, per the no-optimism rule. An id
                // already answered is unknown here, as it is to a live
                // adapter whose pending request is gone.
                provider::Command::DecideApproval { approval, .. } => {
                    let mut state = self.inner.state.lock().expect("recording mutex");
                    if let Some(error) = state.decision_error.take() {
                        return Err(error);
                    }
                    if !state.decided.insert(approval.clone()) {
                        return Err(provider::ProviderError::unknown_approval(&approval, "no pending request carries that id"));
                    }
                    Ok(provider::Ack::Accepted)
                }
                provider::Command::ListPending { .. } => {
                    let state = self.inner.state.lock().expect("recording mutex");
                    Ok(provider::Ack::PendingWork {
                        approvals: state.pending_approvals.clone(),
                        questions: state.pending_questions.clone(),
                    })
                }
                provider::Command::AnswerQuestion { .. }
                | provider::Command::DismissQuestion { .. }
                | provider::Command::ClarifyQuestion { .. } => Ok(provider::Ack::Accepted),
                provider::Command::RunShell { .. } => Ok(provider::Ack::Accepted),
                provider::Command::ListModels { .. } => {
                    let state = self.inner.state.lock().expect("recording mutex");
                    Ok(provider::Ack::ModelCatalog {
                        models: state.catalog.clone(),
                        provider: state.catalog_provider.clone(),
                    })
                }
                provider::Command::SelectApprovalMode { .. }
                    if self.inner.state.lock().expect("recording mutex").modes_wait =>
                {
                    Ok(provider::Ack::FromNextTurn)
                }
                provider::Command::SelectModel { .. }
                | provider::Command::SelectApprovalMode { .. }
                | provider::Command::SetPlanMode { .. }
                | provider::Command::CompactSession { .. } => Ok(provider::Ack::Accepted),
                provider::Command::ForkSession { .. } => {
                    Ok(provider::Ack::Session { session_id: "s-fork".into(), title: None })
                }
                other => Err(provider::ProviderError::unsupported(
                    other.capability(),
                    "the recording double answers nothing here",
                )),
            }
        }

        fn events(&self) -> crossbeam_channel::Receiver<provider::ProviderEvent> {
            self.inner.rx.clone()
        }

        fn read_usage(&self) -> Option<provider::UsageReport> {
            self.inner.state.lock().expect("recording mutex").usage.clone()
        }

        fn shutdown(&self) {
            let callback = self.inner.state.lock().unwrap().on_shutdown.take();
            if let Some(callback) = callback { callback(); }
        }
    }

    /// Forward what the recording double emitted onto the lane channel, the
    /// way the connection bridge does.
    fn drain_recording(
        view: &Entity<SessionView>,
        tx: &futures::channel::mpsc::UnboundedSender<provider::ProviderEvent>,
        vc: &mut gpui::VisualTestContext,
    ) {
        vc.update(|_, cx| {
            let lane = view.read(cx).rt(cx).test_provider();
            let guard = lane.lock().expect("lane provider");
            for event in guard.events().try_iter() {
                tx.unbounded_send(event).expect("the lane channel is open");
            }
        });
        vc.run_until_parked();
    }

    fn test_image() -> crate::images::Image {
        crate::images::Image {
            id: "img-1".to_owned(),
            name: "shot.png".to_owned(),
            media_type: "image/png".to_owned(),
            base64_data: "aGVsbG8=".to_owned(),
            width: 1,
            height: 1,
            thumb: None,
            pending: false,
        }
    }

    fn question_deltas() -> Vec<aui_protocol::Delta> {
        use aui_protocol::{Block, Delta, QuestionOption, Turn, TurnMeta};
        vec![
            Delta::TurnStarted {
                turn: Turn::Assistant {
                    id: "a-q".to_owned(),
                    blocks: Vec::new(),
                    meta: TurnMeta::default(),
                    timestamp: None,
                },
            },
            Delta::BlockAdded {
                turn_id: "a-q".to_owned(),
                block: Block::Question {
                    id: "q-1".to_owned(),
                    header: "Region".to_owned(),
                    prompt: "Which region?".to_owned(),
                    subtitle: String::new(),
                    options: vec![
                        QuestionOption {
                            label: "fast".to_owned(),
                            description: String::new(),
                            key: "1".to_owned(),
                            preview: None,
                        },
                        QuestionOption {
                            label: "safe".to_owned(),
                            description: String::new(),
                            key: "2".to_owned(),
                            preview: None,
                        },
                    ],
                    multi: false,
                    allow_other: false,
                    answer: None,
                    timeout_ms: None,
                },
            },
        ]
    }

    #[gpui::test]
    fn submit_reaches_the_provider_with_text_image_and_display_text(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (adapter, handle) = RecordingProvider::new();
        let (view, tx) = open_recording_view(vc, "s-1", "claude-code", adapter);
        vc.update(|_, cx| {
            view.update(cx, |view, cx| {
                view.runtime().as_mut(cx).attachments.images.push(test_image());
                view.runtime().clone().update(cx, |rt, cx| rt.send_text("hello there".to_owned(), cx));
            });
        });
        vc.run_until_parked();
        let submits = handle.commands_of("submit-input");
        assert_eq!(submits.len(), 1, "one SubmitInput leaves the lane, drew {submits:?}");
        match &submits[0] {
            provider::Command::SubmitInput { parts, display_text, .. } => {
                assert_eq!(display_text.as_deref(), Some("hello there"));
                assert_eq!(
                    *parts,
                    vec![
                        provider::SubmissionPart::Text("hello there".to_owned()),
                        provider::SubmissionPart::Image {
                            base64_data: "aGVsbG8=".to_owned(),
                            media_type: "image/png".to_owned(),
                            size: Some((1, 1)),
                        },
                    ],
                    "text plus the composer's image, in order"
                );
            }
            other => panic!("submit must travel as SubmitInput, travelled as {other:?}"),
        }
        // The turn streams back through the lane: the stop button's world
        // is the transcript now.
        drain_recording(&view, &tx, vc);
        vc.update(|_, cx| {
            assert!(view.read(cx).rt(cx).busy(), "the open turn marks the view busy");
        });
    }

    /// docs/90 4.11 (F-122): a skill picked from the `/` menu — by Enter or
    /// by a click — and a typed `/name` reach each provider as the mention
    /// it runs: `$name` on Codex (seen live: `/name` never reached the
    /// skill), `/name` on Claude Code and Muse. The bubble keeps what the
    /// person typed; a `/word` naming no skill goes as typed.
    #[gpui::test]
    fn a_skill_from_the_slash_menu_goes_out_as_the_providers_own_mention(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let skill = || crate::skills::Skill { id: "walkthrough".into(), name: "walkthrough".into(), description: Some("Walk through an app".into()), ..Default::default() };
        for (provider_id, mention) in [("codex", "$"), ("claude-code", "/"), ("muse", "/")] {
            let vc = cx.add_empty_window();
            let (adapter, handle) = RecordingProvider::new();
            let (view, _tx) = open_recording_view(vc, "s-1", provider_id, adapter);
            vc.update(|window, cx| {
                view.update(cx, |view, cx| {
                    // Muse's `/` menu reads the managed catalog; the others
                    // what the provider itself listed.
                    let workspace = view.rt(cx).workspace.clone();
                    view.overlays.update(cx, |overlays, cx| overlays.set_skills(workspace, vec![skill()], cx));
                    view.runtime().as_mut(cx).picks.provider_skills = vec![skill()];
                    // Enter on the row.
                    view.set_draft("/walkth".to_owned(), window, cx);
                    view.on_draft_changed(cx);
                    view.confirm_menu(window, cx);
                    assert_eq!(view.draft_text(cx), format!("{mention}walkthrough "), "{provider_id}: Enter on the skill row");
                    // A click on the same row.
                    view.set_draft("/walkth".to_owned(), window, cx);
                    view.on_draft_changed(cx);
                    view.select_command(&"walkthrough".into(), window, cx);
                    assert_eq!(view.draft_text(cx), format!("{mention}walkthrough "), "{provider_id}: a click on the skill row");
                    view.runtime().clone().update(cx, |rt, cx| rt.send_text("/walkthrough the app".to_owned(), cx));
                });
            });
            vc.run_until_parked();
            let submits = handle.commands_of("submit-input");
            let Some(provider::Command::SubmitInput { parts, display_text, .. }) = submits.first() else {
                panic!("{provider_id}: the typed skill travels as SubmitInput, drew {submits:?}");
            };
            assert_eq!(*parts, vec![provider::SubmissionPart::Text(format!("{mention}walkthrough the app"))], "{provider_id}: a typed /name");
            assert_eq!(display_text.as_deref(), Some("/walkthrough the app"), "{provider_id}: the bubble keeps what was typed");
        }
        // A `/word` that names no skill on Codex goes as typed.
        let vc = cx.add_empty_window();
        let (adapter, handle) = RecordingProvider::new();
        let (view, _tx) = open_recording_view(vc, "s-1", "codex", adapter);
        vc.update(|_, cx| {
            view.update(cx, |view, cx| {
                view.runtime().as_mut(cx).picks.provider_skills = vec![skill()];
                view.runtime().clone().update(cx, |rt, cx| rt.send_text("/usr/bin is where it lives".to_owned(), cx));
            });
        });
        vc.run_until_parked();
        let submits = handle.commands_of("submit-input");
        let Some(provider::Command::SubmitInput { parts, .. }) = submits.first() else { panic!("one submit") };
        assert_eq!(*parts, vec![provider::SubmissionPart::Text("/usr/bin is where it lives".to_owned())]);
    }

    /// docs/90 7.3 (F-021, F-022): Enter while a turn runs does one thing
    /// per capability. Codex and Muse (steering Native) add it to the running
    /// turn; Claude Code (Emulated) holds it in the queued strip, labelled
    /// and removable, and sends it as its own turn when the running one
    /// ends. The empty composer says which.
    #[gpui::test]
    fn a_message_during_a_turn_steers_where_native_and_queues_where_emulated(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        // Muse's Native steer takes the same branch; its lane is not this
        // recording double's, so Codex stands for both here.
        {
            let provider_id = "codex";
            let vc = cx.add_empty_window();
            let (adapter, handle) = RecordingProvider::new();
            let (view, tx) = open_recording_view(vc, "s-1", provider_id, adapter);
            vc.update(|_, cx| assert_eq!(view.read(cx).rt(cx).enter_hint(), None, "nothing runs: the usual placeholder"));
            vc.update(|_, cx| view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.send_text("work".to_owned(), cx))));
            vc.run_until_parked();
            drain_recording(&view, &tx, vc);
            vc.update(|_, cx| assert_eq!(view.read(cx).rt(cx).enter_hint(), Some("\u{23ce} adds to this turn"), "{provider_id}"));
            vc.update(|_, cx| view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.send_text("also the tests".to_owned(), cx))));
            vc.run_until_parked();
            assert_eq!(handle.commands_of("steer-input").len(), 1, "{provider_id}: Enter steers");
            // docs/90 11.8 (F-122): a typed `/name` steered into the turn is
            // the mention Codex runs, as a sent one is (4.11).
            vc.update(|_, cx| view.update(cx, |view, cx| {
                view.runtime().as_mut(cx).picks.provider_skills = vec![crate::skills::Skill { id: "walkthrough".into(), name: "walkthrough".into(), description: Some("Walk through an app".into()), ..Default::default() }];
                view.runtime().clone().update(cx, |rt, cx| rt.send_text("/walkthrough the app".to_owned(), cx));
            }));
            vc.run_until_parked();
            let steers = handle.commands_of("steer-input");
            let Some(provider::Command::SteerInput { parts, .. }) = steers.last() else { panic!("{steers:?}") };
            assert_eq!(*parts, vec![provider::SubmissionPart::Text("$walkthrough the app".to_owned())], "{provider_id}: steered as its mention");
            assert_eq!(handle.commands_of("submit-input").len(), 1, "{provider_id}: no second turn");
        }
        let vc = cx.add_empty_window();
        let (adapter, handle) = RecordingProvider::new();
        let (view, tx) = open_recording_view(vc, "s-1", "claude-code", adapter);
        vc.update(|_, cx| view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.send_text("work".to_owned(), cx))));
        vc.run_until_parked();
        drain_recording(&view, &tx, vc);
        let running = vc.update(|_, cx| view.read(cx).rt(cx).running.as_ref().map(|r| r.turn_id.clone())).expect("a running turn");
        vc.update(|_, cx| assert_eq!(view.read(cx).rt(cx).enter_hint(), Some("\u{23ce} queues for the next turn")));
        let send = |vc: &mut gpui::VisualTestContext, text: &str| {
            let text = text.to_owned();
            vc.update(|_, cx| view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.send_text(text, cx))));
            vc.run_until_parked();
        };
        send(vc, "then the docs");
        send(vc, "and the changelog");
        send(vc, "never mind this one");
        assert_eq!(handle.commands_of("submit-input").len(), 1, "nothing reaches the CLI mid-turn");
        assert_eq!(handle.commands_of("steer-input").len(), 0);
        let held = vc.update(|_, cx| view.read(cx).rt(cx).held.clone());
        assert_eq!(held.iter().map(|held| held.text.as_str()).collect::<Vec<_>>(), ["then the docs", "and the changelog", "never mind this one"]);
        vc.update(|_, cx| assert!(view.update(cx, |view, cx| view.render_queue(cx).is_some()), "the strip shows the held rows"));
        // Remove and Edit act on the held rows.
        vc.update(|_, cx| view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| {
            assert!(rt.act_on_held(&held[2].id, false, false, cx));
            assert!(rt.act_on_held(&held[1].id, true, false, cx));
        })));
        vc.update(|_, cx| {
            assert_eq!(view.read(cx).rt(cx).held.len(), 1);
            assert_eq!(view.read(cx).rt(cx).pending_prompt.as_deref(), Some("and the changelog"), "Edit hands the words back");
        });
        // The running turn ends: the held message goes as its own turn, once.
        tx.unbounded_send(finished_turn(&running)).expect("open");
        vc.run_until_parked();
        let submits = handle.commands_of("submit-input");
        assert_eq!(submits.len(), 2, "the held message went: {submits:?}");
        match &submits[1] {
            provider::Command::SubmitInput { display_text, .. } => assert_eq!(display_text.as_deref(), Some("then the docs")),
            other => panic!("{other:?}"),
        }
        vc.update(|_, cx| assert!(view.read(cx).rt(cx).held.is_empty()));
        // A hand-off takes nothing held with it.
        send(vc, "queued?");
        vc.update(|_, cx| view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, _| rt.drop_held())));
        vc.update(|_, cx| assert!(view.read(cx).rt(cx).held.is_empty()));
    }

    /// docs/90 7.8 (F-009): a message sent while the session is still
    /// starting shows at once — its bubble, with "Starting…" under it — and
    /// goes when the start lands (the send folds its own bubble then). A
    /// failed start or Stop takes the bubble down and hands the words back.
    #[gpui::test]
    fn the_first_message_shows_at_enter_while_the_session_starts(cx: &mut gpui::TestAppContext) {
        let user_texts = |rt: &SessionRuntime| -> Vec<String> {
            rt.session()
                .map(|session| {
                    session.turns.iter().filter_map(|turn| match turn {
                        aui_protocol::Turn::User { text, .. } => Some(text.clone()),
                        _ => None,
                    })
                    .collect()
                })
                .unwrap_or_default()
        };
        let opening = |cx: &mut gpui::TestAppContext| {
            cx.new(|cx| SessionRuntime::opening("s-start".into(), aui_protocol::PermissionMode::PromptUnmatched, "muse".into(), "/tmp/w-start".into(), cx))
        };
        // Lands: the bubble shows at Enter; the start takes it down and
        // hands the send on.
        let rt = opening(cx);
        rt.update(cx, |rt, cx| rt.send_or_queue("hello there".into(), cx));
        rt.read_with(cx, |rt, _| {
            assert_eq!(user_texts(rt), vec!["hello there".to_owned()], "shown at Enter");
            assert!(rt.start_pending() && rt.busy(), "Starting… under it");
        });
        let sends = rt.update(cx, |rt, cx| rt.take_start(cx)).expect("a start was pending");
        assert_eq!(sends, vec!["hello there".to_owned()]);
        rt.read_with(cx, |rt, _| {
            assert!(user_texts(rt).is_empty(), "the send folds its own bubble from here");
            assert!(!rt.start_pending());
        });
        // Fails: the bubble goes and the words come back.
        let rt = opening(cx);
        rt.update(cx, |rt, cx| rt.send_or_queue("hello again".into(), cx));
        rt.update(cx, |rt, cx| rt.start_failed("no muse".into(), cx));
        rt.read_with(cx, |rt, _| {
            assert!(user_texts(rt).is_empty());
            assert_eq!(rt.pending_prompt.as_deref(), Some("hello again"));
            assert!(!rt.busy());
        });
        // Stopped while starting: the same.
        let rt = opening(cx);
        rt.update(cx, |rt, cx| rt.send_or_queue("third".into(), cx));
        rt.update(cx, |rt, cx| rt.interrupt(cx));
        rt.read_with(cx, |rt, _| {
            assert!(user_texts(rt).is_empty());
            assert_eq!(rt.pending_prompt.as_deref(), Some("third"));
            assert!(!rt.busy());
        });
    }

    #[gpui::test]
    fn steer_interject_reaches_the_provider_with_the_running_turn(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (adapter, handle) = RecordingProvider::new();
        let (view, tx) = open_recording_view(vc, "s-1", "codex", adapter);
        vc.update(|_, cx| view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.send_text("work".to_owned(), cx))));
        vc.run_until_parked();
        drain_recording(&view, &tx, vc);
        let running = vc.update(|_, cx| {
            assert!(view.read(cx).rt(cx).busy(), "the turn runs before the steer");
            view.read(cx).rt(cx).running.as_ref().map(|r| r.turn_id.clone()).expect("a running turn id")
        });
        vc.update(|_, cx| view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.steer_text("follow up".to_owned(), cx))));
        vc.run_until_parked();
        let steers = handle.commands_of("steer-input");
        assert_eq!(steers.len(), 1, "one SteerInput leaves the lane, drew {steers:?}");
        match &steers[0] {
            provider::Command::SteerInput { expected_turn, parts, .. } => {
                assert_eq!(expected_turn, &running, "the steer names the running turn");
                assert_eq!(*parts, vec![provider::SubmissionPart::Text("follow up".to_owned())]);
            }
            other => panic!("a steer must travel as SteerInput, travelled as {other:?}"),
        }
        // F-193: a comment on lines goes with a steer too, and needs no words.
        vc.update(|_, cx| view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| {
            let location = crate::session::QuoteLocation { path: "calc.py".into(), first: 2, last: 2, side: crate::session::QuoteSide::File };
            rt.attachments.quotes = vec![crate::session::QuoteDraft { id: "q".into(), text: "return b / a".into(), source: None, code: Some(("python".into(), 1)), span: None, location: Some(location), note: Some("Swap them.".into()) }];
            assert!(rt.carries_a_message());
            rt.steer_text(String::new(), cx);
            assert!(rt.attachments.quotes.is_empty(), "the quote left with it");
        })));
        vc.run_until_parked();
        match handle.commands_of("steer-input").last() {
            Some(provider::Command::SteerInput { parts, .. }) => match parts.as_slice() {
                [provider::SubmissionPart::Text(text)] => assert!(text.contains("calc.py") && text.contains("return b / a") && text.ends_with("Comment: Swap them."), "{text}"),
                other => panic!("one text part, drew {other:?}"),
            },
            other => panic!("a steer, drew {other:?}"),
        }
    }

    #[gpui::test]
    fn stop_sends_interrupt_and_the_finish_settles_the_view(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (adapter, handle) = RecordingProvider::new();
        let (view, tx) = open_recording_view(vc, "s-1", "codex", adapter);
        vc.update(|_, cx| view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.send_text("work".to_owned(), cx))));
        vc.run_until_parked();
        drain_recording(&view, &tx, vc);
        vc.update(|_, cx| {
            assert!(view.read(cx).rt(cx).busy(), "the stop button's world: the provider works");
            view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.interrupt(cx)));
        });
        vc.run_until_parked();
        let stops = handle.commands_of("interrupt-turn");
        assert_eq!(stops.len(), 1, "one turn-control command leaves the lane, drew {stops:?}");
        match &stops[0] {
            provider::Command::InterruptTurn { turn, retract, .. } => {
                assert!(retract, "stop retracts a turn nothing has come back on yet (docs/90 7.1)");
                assert!(turn.is_some(), "stop names the running turn");
            }
            other => panic!("stop must travel as InterruptTurn, travelled as {other:?}"),
        }
        drain_recording(&view, &tx, vc);
        vc.update(|_, cx| {
            assert!(!view.read(cx).rt(cx).busy(), "the finished turn drops the stop button");
        });
    }

    /// docs/90 7.1 (F-014, F-116): once anything from the agent has
    /// arrived, Stop keeps it — the lane is asked to stop without a
    /// retract. And a framed message (Baaz's wake, a lead's brief) handed
    /// back by a retract never lands in the composer; the person's own
    /// words do.
    #[gpui::test]
    fn stop_after_the_reply_began_does_not_retract_and_a_framed_prompt_is_not_restored(cx: &mut gpui::TestAppContext) {
        use aui_protocol::{Block, Delta, Turn, TurnMeta};
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (adapter, handle) = RecordingProvider::new();
        let (view, tx) = open_recording_view(vc, "s-1", "codex", adapter);
        vc.update(|_, cx| view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.send_text("work".to_owned(), cx))));
        vc.run_until_parked();
        drain_recording(&view, &tx, vc);
        let running = vc.update(|_, cx| view.read(cx).rt(cx).running.as_ref().map(|r| r.turn_id.clone())).expect("a running turn");
        tx.unbounded_send(provider::ProviderEvent::Deltas {
            session_id: Some("s-1".into()),
            deltas: vec![
                Delta::TurnStarted { turn: Turn::Assistant { id: running.clone(), blocks: Vec::new(), meta: TurnMeta::default(), timestamp: None } },
                Delta::BlockAdded { turn_id: running.clone(), block: Block::Text { text: "Six hundred words".into(), streaming: true } },
            ],
        })
        .expect("the lane channel is open");
        vc.run_until_parked();
        vc.update(|_, cx| {
            assert!(view.read(cx).rt(cx).agent_spoke_since_ask(), "the reply began");
            view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.interrupt(cx)));
        });
        vc.run_until_parked();
        match handle.commands_of("interrupt-turn").as_slice() {
            [provider::Command::InterruptTurn { retract, .. }] => assert!(!retract, "what streamed is kept"),
            other => panic!("one stop, drew {other:?}"),
        }
        let restore = |text: &str| provider::ProviderEvent::PromptRestored { session_id: "s-1".into(), turn_id: None, text: text.into() };
        tx.unbounded_send(restore(&baaz_core::origin::from_baaz("your delegated tasks settled"))).expect("open");
        vc.run_until_parked();
        vc.update(|_, cx| assert_eq!(view.read(cx).rt(cx).pending_prompt, None, "Baaz's words are not the person's"));
        tx.unbounded_send(restore("my own words")).expect("open");
        vc.run_until_parked();
        vc.update(|_, cx| assert_eq!(view.read(cx).rt(cx).pending_prompt.as_deref(), Some("my own words")));
    }

    /// docs/82 0.8: Stop on a Claude Code lane travels as InterruptTurn
    /// (the adapter's interrupt-or-end, tested in its own crate), the turn
    /// settles, and the composer takes the next message.
    #[gpui::test]
    fn stop_on_claude_code_ends_the_turn_and_the_composer_is_usable(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (adapter, handle) = RecordingProvider::new();
        let (view, tx) = open_recording_view(vc, "s-1", "claude-code", adapter);
        vc.update(|_, cx| view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.send_text("work".to_owned(), cx))));
        vc.run_until_parked();
        drain_recording(&view, &tx, vc);
        vc.update(|_, cx| {
            assert!(view.read(cx).rt(cx).busy(), "setup: the turn runs");
            view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.interrupt(cx)));
        });
        vc.run_until_parked();
        assert_eq!(handle.commands_of("interrupt-turn").len(), 1, "Stop leaves the lane as InterruptTurn");
        drain_recording(&view, &tx, vc);
        vc.update(|_, cx| {
            let view = view.read(cx);
            assert!(!view.rt(cx).busy(), "the turn ended");
            assert!(view.rt(cx).banner_text().is_none(), "no refusal banner: {:?}", view.rt(cx).banner_text());
        });
        vc.update(|_, cx| view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.send_text("next".to_owned(), cx))));
        vc.run_until_parked();
        assert_eq!(handle.commands_of("submit-input").len(), 2, "the composer sends the next message");
    }

    /// One settled turn ends on the lane channel: the start the bridge
    /// forwarded when the turn opened, then its finish. The start matters:
    /// a finish for a turn the fold never saw folds to nothing, so the
    /// hook under test never runs.
    fn finished_turn(turn_id: &str) -> provider::ProviderEvent {
        provider::ProviderEvent::Deltas {
            session_id: Some("s-1".to_owned()),
            deltas: vec![
                aui_protocol::Delta::TurnStarted {
                    turn: aui_protocol::Turn::Assistant {
                        id: turn_id.to_owned(),
                        blocks: Vec::new(),
                        meta: aui_protocol::TurnMeta::default(),
                        timestamp: None,
                    },
                },
                aui_protocol::Delta::TurnFinished {
                    turn_id: turn_id.to_owned(),
                    meta: aui_protocol::TurnMeta::default(),
                },
            ],
        }
    }

    #[gpui::test]
    fn a_busy_lanes_reading_waits_for_the_next_finished_turn(cx: &mut gpui::TestAppContext) {
        // The `try_lock` peek fails while the lane is busy: the reading
        // is marked pending instead of dropped, and the next TurnFinished
        // persists it — with its wire-arrival age, never the turn's time.
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let sandbox = crate::provider_status::TestSandbox::hold();
        let vc = cx.add_empty_window();
        let (adapter, handle) = RecordingProvider::new();
        handle.set_usage(provider::UsageReport { unofficial: false,
            plan: Some("prolite".into()),
            windows: vec![provider::UsageWindow {
                label: "Weekly".into(),
                used_fraction: 0.19,
                resets_at: Some(1790588038),
                window_minutes: Some(10080),
            }],
            observed_at: Some(1_700_000_000),
        });
        let (view, tx) = open_recording_view(vc, "s-1", "codex", adapter);
        let lane = vc.update(|_, cx| view.read(cx).rt(cx).test_provider());
        {
            let _held = lane.lock().expect("lane provider");
            tx.unbounded_send(finished_turn("a-1")).expect("the lane channel is open");
            vc.run_until_parked();
            assert!(
                crate::provider_status::usage_pending()
                    .contains(&crate::providers::ProviderId::Codex),
                "a failed peek marks the lane pending instead of dropping the reading"
            );
        }
        tx.unbounded_send(finished_turn("a-2")).expect("the lane channel is open");
        vc.run_until_parked();
        assert!(
            !crate::provider_status::usage_pending()
                .contains(&crate::providers::ProviderId::Codex),
            "the next finished turn clears the pending mark"
        );
        let stored = crate::provider_status::live_statuses()
            .into_iter()
            .find(|status| status.provider == crate::providers::ProviderId::Codex)
            .and_then(|status| status.usage)
            .expect("the next finished turn persisted the reading");
        assert_eq!(stored.as_of, 1_700_000_000, "the reading keeps its wire-arrival age");
        assert!((stored.windows[0].used_fraction - 0.19).abs() < 1e-9);
        // The same reading finishing again neither re-stamps nor rewrites.
        tx.unbounded_send(finished_turn("a-3")).expect("the lane channel is open");
        vc.run_until_parked();
        let restated = crate::provider_status::live_statuses()
            .into_iter()
            .find(|status| status.provider == crate::providers::ProviderId::Codex)
            .and_then(|status| status.usage)
            .expect("the reading still stands");
        assert_eq!(restated.as_of, 1_700_000_000, "an unchanged reading never re-stamps the age");
        // Let the background cache write land inside the sandbox, so no
        // late write outlives the temp dir.
        let cache = sandbox.state_dir().join("provider-status.json");
        let mut waited = 0;
        while !cache.is_file() && waited < 100 {
            std::thread::sleep(std::time::Duration::from_millis(50));
            waited += 1;
        }
        assert!(cache.is_file(), "the turn reading reached the cache file");
    }

    #[gpui::test]
    fn approval_press_sends_decide_and_waits_for_the_resolution(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (adapter, handle) = RecordingProvider::new();
        let (view, _tx) = open_recording_view(vc, "s-1", "codex", adapter);
        vc.update(|_, cx| {
            view.update(cx, |view, cx| {
                view.runtime().clone().update(cx, |rt, cx| rt.inject_external_approval(crate::providers::ExternalApproval {
                    id: "ap-1".to_owned(),
                    session_id: "s-1".to_owned(),
                    provider: crate::providers::ProviderId::Codex,
                    options: provider::ApprovalOption::of_choices(&provider_codex::fold::codex_choices(true)),
                    headline: "rm -rf /tmp/probe".to_owned(),
                    reason: "the model wants a clean slate".to_owned(),
                    stage_token: Some("st-1".to_owned()),
                    decision_sent: None,
                }, cx));
            });
            view.update(cx, |view, cx| {
                view.runtime().clone().update(cx, |rt, cx| rt.decide(
                    "ap-1".to_owned(),
                    "accept".into(),
                    Some("looks fine".to_owned()),
                    cx,
                ));
            });
        });
        vc.run_until_parked();
        let decides = handle.commands_of("decide-approval");
        // `ListPending` on open shares the approvals capability: only the
        // decision carries a choice.
        let decides: Vec<_> = decides
            .into_iter()
            .filter(|c| matches!(c, provider::Command::DecideApproval { .. }))
            .collect();
        assert_eq!(decides.len(), 1, "one DecideApproval leaves the lane, drew {decides:?}");
        match &decides[0] {
            provider::Command::DecideApproval { approval, choice, stage_token, feedback, .. } => {
                assert_eq!(approval, "ap-1");
                assert_eq!(choice, "accept");
                assert_eq!(stage_token.as_deref(), Some("st-1"), "the stage token echoes verbatim");
                assert_eq!(feedback.as_deref(), Some("looks fine"));
            }
            other => panic!("a press must travel as DecideApproval, travelled as {other:?}"),
        }
        vc.update(|_, cx| {
            let card = view.read(cx).rt(cx).external_approvals.get("ap-1").expect("the card waits");
            assert_eq!(card.decision_sent.as_deref(), Some("accept"), "sent, waiting — never settled on the press");
            assert!(
                view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.resolve_external_approval("ap-1", cx))),
                "the resolution settles what the press never may"
            );
            assert!(view.read(cx).rt(cx).external_approvals.get("ap-1").is_none());
        });
    }

    #[gpui::test]
    fn approval_card_and_tap_share_one_in_flight_press(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (adapter, handle) = RecordingProvider::new();
        let (view, tx) = open_recording_view(vc, "s-1", "codex", adapter);
        deliver_deny_with_reason_card(&tx, vc);
        let runtime = vc.update(|_, cx| view.read(cx).runtime().clone());
        vc.update(|window, cx| {
            let card = view.update(cx, |view, cx| view.card_intents(window, cx).choose);
            runtime.update(cx, |rt, cx| rt.answer_external("ap-1", true, cx));
            card("ap-1".into(), "decline".into(), Some("from the card".into()), window, cx);
        });
        vc.run_until_parked();
        assert_eq!(decisions(&handle), [("accept".into(), None)]);
        assert_eq!(inline_approvals(&view, vc), [aui_protocol::ApprovalState::Pending]);
    }

    #[gpui::test]
    fn approval_card_and_tap_share_one_in_flight_press_per_stage(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (adapter, handle) = RecordingProvider::new();
        let (view, tx) = open_recording_view(vc, "s-1", "codex", adapter);
        deliver_deny_with_reason_card(&tx, vc);
        handle.inner.state.lock().unwrap().decided.insert("ap-1".into());
        let runtime = vc.update(|_, cx| view.read(cx).runtime().clone());
        vc.update(|window, cx| {
            let card = view.update(cx, |view, cx| view.card_intents(window, cx).choose);
            card("ap-1".into(), "accept".into(), None, window, cx);
            runtime.update(cx, |rt, cx| {
                rt.answer_external("ap-1", false, cx);
                // The next stage arrives before the previous stage's refusal.
                let mut next = rt.external_approvals.get("ap-1").unwrap().clone();
                next.stage_token = Some("stage-two".into());
                next.decision_sent = None;
                rt.inject_external_approval(next, cx);
            });
        });
        vc.run_until_parked();
        assert_eq!(decisions(&handle), [("accept".into(), None)]);
        vc.update(|_, cx| {
            let pending = runtime.read(cx).external_approvals.pending();
            assert_eq!(pending.last().and_then(|a| a.stage_token.as_deref()), Some("stage-two"));
        });
    }

    #[gpui::test]
    fn approval_tap_refusal_explains_the_choice_and_allows_retry(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (adapter, handle) = RecordingProvider::new();
        let (view, tx) = open_recording_view(vc, "s-1", "codex", adapter);
        handle.inner.state.lock().unwrap().decision_error = Some(provider::ProviderError::Refused(provider::Refusal {
            title: "Rejected".into(),
            reason: "Invalid answer".into(),
            hint: provider::RefusalHint::InvalidChoice,
            severity: provider::Severity::Banner,
            session_scoped: true,
        }));
        tx.unbounded_send(provider::ProviderEvent::ApprovalRequested {
            session_id: "s-1".into(),
            approval_id: "ap-1".into(),
            headline: "Run command?".into(),
            options: provider::ApprovalOption::of_choices(&provider_codex::fold::codex_choices(false)),
        }).unwrap();
        vc.run_until_parked();
        vc.update(|window, cx| view.update(cx, |v, cx| v.choose(1, window, cx))).unwrap();
        vc.run_until_parked();
        vc.update(|_, cx| {
            assert_eq!(view.read(cx).rt(cx).banner_text(), Some("That choice is no longer offered for this command."));
        });
        vc.update(|window, cx| view.update(cx, |v, cx| v.choose(2, window, cx))).unwrap();
        vc.run_until_parked();
        assert_eq!(decisions(&handle), [("accept".into(), None), ("decline".into(), None)]);
    }

    #[gpui::test]
    fn approval_press_only_sends_the_decision_after_a_read_only_model_pick(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (adapter, handle) = RecordingProvider::new();
        let (view, tx) = open_recording_view(vc, "s-1", "codex", adapter);
        deliver_deny_with_reason_card(&tx, vc);
        let runtime = vc.update(|_, cx| view.read(cx).runtime().clone());
        vc.update(|_, cx| runtime.update(cx, |rt, cx| {
            rt.read_only = true;
            rt.set_model("test-model", cx);
            assert_eq!(rt.picks.pending_model.as_deref(), Some("test-model"));
            // Keep the recording adapter attached to detect any queued send.
            rt.answer_external("ap-1", true, cx);
        }));
        vc.run_until_parked();
        assert_eq!(decisions(&handle), [("accept".into(), None)]);
        assert!(!handle.received().iter().any(|c| matches!(c, provider::Command::SelectModel { .. })));
    }

    /// W8c: an approval turn settles however its decision ack interleaves —
    /// and stays settled when a start is re-delivered after the finish.
    ///
    /// Replays the recorded `codex/approval.jsonl` exchange (one ask, the
    /// command allowed and run to completion) through a recording lane: the
    /// press travels as one `DecideApproval`, the card waits for the
    /// resolution, and after the `TurnFinished` the view is idle with no
    /// pending words — whether the decide ack lands before the finish or
    /// after it. A `TurnStarted` for the finished turn re-delivered
    /// afterwards (a re-attach replaying the start) must not re-arm the
    /// stop button: without the completed-turn guard the final assertion
    /// fails.
    #[gpui::test]
    fn approval_turn_settles_in_every_ack_order(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        for ack_first in [true, false] {
            let vc = cx.add_empty_window();
            let (adapter, handle) = RecordingProvider::new();
            let (view, tx) = open_recording_view(vc, "s-1", "codex", adapter);
            // The recorded exchange, folded the way the live pump folds it.
            let path =
                format!("{}/../../fixtures/codex/approval.jsonl", env!("CARGO_MANIFEST_DIR"));
            let text = std::fs::read_to_string(&path).expect("the approval fixture reads");
            let mut fold = provider_codex::fold::CodexFold::new();
            let mut deltas = Vec::new();
            for line in text.lines() {
                let (_, frame) =
                    provider_codex::frame::decode_envelope(line).expect("the fixture decodes");
                deltas.extend(fold.apply(&frame));
            }
            // The turn the exchange opens and finishes, and the card it
            // asks on: whatever ids the fixture carries.
            let turn_id = deltas
                .iter()
                .find_map(|delta| match delta {
                    aui_protocol::Delta::TurnStarted {
                        turn: aui_protocol::Turn::Assistant { id, .. },
                    } => Some(id.clone()),
                    _ => None,
                })
                .expect("the exchange opens an assistant turn");
            let finish = deltas
                .iter()
                .position(|delta| {
                    matches!(delta, aui_protocol::Delta::TurnFinished { turn_id: done, .. } if done == &turn_id)
                })
                .expect("the exchange finishes the turn it opened");
            let approval_id = deltas
                .iter()
                .find_map(|delta| match delta {
                    aui_protocol::Delta::BlockAdded {
                        block: aui_protocol::Block::Approval { id, .. },
                        ..
                    } => Some(id.clone()),
                    _ => None,
                })
                .expect("the exchange asks one approval");
            let settle = deltas
                .iter()
                .find_map(|delta| match delta {
                    aui_protocol::Delta::BlockUpdated {
                        block: card @ aui_protocol::Block::Approval { id, .. },
                        ..
                    } if id == &approval_id => Some(delta.clone()),
                    _ => None,
                })
                .expect("the exchange settles the card it asked");
            // Everything before the finish opens the turn and parks the
            // ask; the tap arrives the way the live bridge taps it.
            vc.update(|_, _| {
                tx.unbounded_send(provider::ProviderEvent::Deltas {
                    session_id: Some("s-1".to_owned()),
                    deltas: deltas[..finish].to_vec(),
                })
                .expect("the lane channel is open");
                tx.unbounded_send(provider::ProviderEvent::ApprovalRequested {
                    session_id: "s-1".to_owned(),
                    approval_id: approval_id.clone(),
                    headline: "run the approved command".to_owned(),
                    options: provider::ApprovalOption::of_choices(&provider_codex::fold::codex_choices(true)),
                })
                .expect("the lane channel is open");
            });
            vc.run_until_parked();
            vc.update(|_, cx| {
                assert!(
                    view.read(cx).rt(cx).busy(),
                    "ack-first={ack_first}: the approval turn runs while it waits"
                );
                view.update(cx, |view, cx| {
                    view.runtime().clone().update(cx, |rt, cx| rt.decide(
                        approval_id.clone(),
                        "accept".into(),
                        None,
                        cx,
                    ));
                });
            });
            if ack_first {
                // The decision ack lands before the finish — the order
                // that settles live.
                vc.run_until_parked();
            }
            // The rest of the exchange: the card settles, the turn finishes.
            vc.update(|_, _| {
                tx.unbounded_send(provider::ProviderEvent::Deltas {
                    session_id: Some("s-1".to_owned()),
                    deltas: deltas[finish..].to_vec(),
                })
                .expect("the lane channel is open");
            });
            vc.run_until_parked();
            // A late settle and a re-delivered start for the finished turn:
            // the approval block settling after the finish, and a re-attach
            // replaying the start. Neither re-arms the view.
            vc.update(|_, _| {
                tx.unbounded_send(provider::ProviderEvent::Deltas {
                    session_id: Some("s-1".to_owned()),
                    deltas: vec![
                        settle.clone(),
                        aui_protocol::Delta::TurnStarted {
                            turn: aui_protocol::Turn::Assistant {
                                id: turn_id.clone(),
                                blocks: Vec::new(),
                                meta: aui_protocol::TurnMeta::default(),
                                timestamp: None,
                            },
                        },
                    ],
                })
                .expect("the lane channel is open");
            });
            vc.run_until_parked();
            vc.update(|_, cx| {
                let settled = view.read(cx).rt(cx).provider_turn_finished(&turn_id);
                assert!(settled, "ack-first={ack_first}: the finished turn counts as finished");
                assert!(
                    !view.read(cx).rt(cx).busy(),
                    "ack-first={ack_first}: the finished approval turn drops the stop button"
                );
                assert_eq!(
                    view.read(cx).rt(cx).row_pending(),
                    (None, None),
                    "ack-first={ack_first}: no pending words left for the row to stand on"
                );
            });
            let decides: Vec<_> = handle
                .commands_of("decide-approval")
                .into_iter()
                .filter(|c| matches!(c, provider::Command::DecideApproval { .. }))
                .collect();
            assert_eq!(
                decides.len(),
                1,
                "ack-first={ack_first}: one DecideApproval leaves the lane, drew {decides:?}"
            );
        }
    }

    #[gpui::test]
    fn opening_the_lane_pulls_pending_approvals(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (adapter, handle) = RecordingProvider::with_pending(
            vec![provider::PendingApproval {
                id: "ap-9".to_owned(),
                session_id: "s-1".to_owned(),
                headline: "sudo make me a sandwich".to_owned(),
                stage_token: Some("st-9".to_owned()),
            }],
            Vec::new(),
        );
        let (view, _tx) = open_recording_view(vc, "s-1", "codex", adapter);
        assert!(
            handle.received().iter().any(|c| matches!(c, provider::Command::ListPending { .. })),
            "open pulls ListPending so a missed approval still shows"
        );
        vc.update(|_, cx| {
            let card =
                view.read(cx).rt(cx).external_approvals.get("ap-9").expect("the pulled approval parks");
            assert_eq!(card.stage_token.as_deref(), Some("st-9"));
            assert!(card.decision_sent.is_none());
        });
    }

    /// docs/90 7.6 (F-081): "pick all that apply" on a Claude question card
    /// (no Muse prompt behind it) keeps every pick: two clicks, then
    /// Continue, send both labels; a third click on a picked box unticks it.
    #[gpui::test]
    fn a_pick_all_card_keeps_every_pick(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (adapter, handle) = RecordingProvider::new();
        let (view, tx) = open_recording_view(vc, "s-1", "claude-code", adapter);
        let mut deltas = question_deltas();
        if let aui_protocol::Delta::BlockAdded { block: aui_protocol::Block::Question { id, multi, options, .. }, .. } = &mut deltas[1] {
            *id = "ask-req-0".to_owned();
            *multi = true;
            options.push(aui_protocol::QuestionOption { label: "cheap".to_owned(), description: String::new(), key: "3".to_owned(), preview: None });
        }
        vc.update(|_, _| {
            tx.unbounded_send(provider::ProviderEvent::Deltas { session_id: Some("s-1".to_owned()), deltas }).expect("the lane channel is open");
        });
        vc.run_until_parked();
        vc.update(|_, cx| {
            view.update(cx, |view, cx| {
                view.select_option("ask-req-0".to_owned(), 0, cx);
                view.select_option("ask-req-0".to_owned(), 2, cx);
                view.select_option("ask-req-0".to_owned(), 1, cx);
                view.select_option("ask-req-0".to_owned(), 1, cx);
                view.answer_question("ask-req-0".to_owned(), cx);
            });
        });
        vc.run_until_parked();
        let answers = handle.question_commands();
        assert_eq!(answers.len(), 1, "one AnswerQuestion, drew {answers:?}");
        match &answers[0] {
            provider::Command::AnswerQuestion { answers, .. } => {
                assert_eq!(answers.len(), 1);
                assert_eq!(answers[0].selected_labels.as_deref(), Some(&["fast".to_owned(), "cheap".to_owned()][..]), "both picks go");
            }
            other => panic!("an answer must travel as AnswerQuestion, travelled as {other:?}"),
        }
    }

    /// docs/90 F-274: a question with nothing to pick shows its text field
    /// from the start, takes no keys from the composer, and its button sends
    /// the words.
    #[gpui::test]
    fn a_question_with_no_options_is_a_field_to_type_in(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (adapter, handle) = RecordingProvider::new();
        let (view, tx) = open_recording_view(vc, "s-1", "claude-code", adapter);
        let mut deltas = question_deltas();
        if let Some(aui_protocol::Delta::BlockAdded { block: aui_protocol::Block::Question { id, options, multi, .. }, .. }) = deltas.get_mut(1) {
            *id = "ask-1".to_owned();
            options.clear();
            *multi = false;
        }
        vc.update(|_, _| tx.unbounded_send(provider::ProviderEvent::Deltas { session_id: Some("s-1".to_owned()), deltas }).expect("open"));
        vc.run_until_parked();
        vc.update(|window, cx| {
            view.update(cx, |view, cx| {
                assert_eq!(view.open_clarify(cx).as_deref(), Some("ask-1"));
                assert!(!view.card_field_open(), "nobody opened it: the composer and Escape work as ever");
                view.clarify_question("ask-1".to_owned(), window, cx);
            });
        });
        vc.run_until_parked();
        assert!(handle.question_commands().is_empty(), "nothing typed, nothing sent");
        vc.update(|window, cx| {
            view.update(cx, |view, cx| {
                view.clarify.update(cx, |state, cx| state.set_value("Kite", window, cx));
                view.clarify_question("ask-1".to_owned(), window, cx);
            });
        });
        vc.run_until_parked();
        assert!(matches!(&handle.question_commands()[..], [provider::Command::ClarifyQuestion { text, .. }] if text == "Kite"));
    }

    /// docs/90 F-264: a provider that asks several questions in cards alone
    /// (Claude Code) gets the one-at-a-time card and the needs-you banner a
    /// reported prompt gets: a pick goes on, Back comes back, typed words
    /// answer too, and the answers leave together, each naming its card.
    #[gpui::test]
    fn several_question_cards_are_one_card_a_step_at_a_time(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (adapter, handle) = RecordingProvider::new();
        let (view, tx) = open_recording_view(vc, "s-1", "claude-code", adapter);
        let mut deltas = question_deltas();
        let card = deltas.remove(1);
        for at in 0..3 {
            let mut card = card.clone();
            if let aui_protocol::Delta::BlockAdded { block: aui_protocol::Block::Question { id, .. }, .. } = &mut card {
                *id = format!("ask-req-{at}");
            }
            deltas.push(card);
        }
        vc.update(|_, _| tx.unbounded_send(provider::ProviderEvent::Deltas { session_id: Some("s-1".to_owned()), deltas }).expect("open"));
        vc.run_until_parked();
        let showing = |vc: &mut gpui::VisualTestContext| {
            vc.update(|_, cx| {
                let wizards = view.read(cx).rt(cx).wizards();
                assert!(wizards.len() == 3 && wizards.values().all(|(wizard, _)| wizard.total == 3), "three steps of one card");
                wizards.into_iter().find(|(_, (_, current))| *current).map(|(id, _)| id)
            })
        };
        assert_eq!(vc.update(|_, cx| view.read(cx).rt(cx).waiting_on_you()), Some((0, 1)), "one prompt waits");
        assert_eq!(showing(vc).as_deref(), Some("ask-req-0"));
        vc.update(|_, cx| view.update(cx, |view, cx| view.select_option("ask-req-0".to_owned(), 1, cx)));
        assert_eq!(showing(vc).as_deref(), Some("ask-req-1"), "a pick goes on to the next");
        vc.update(|_, cx| view.update(cx, |view, cx| view.wizard_back("ask-req-1".to_owned(), cx)));
        assert_eq!(showing(vc).as_deref(), Some("ask-req-0"), "Back shows the one before");
        vc.update(|_, cx| view.update(cx, |view, cx| view.select_option("ask-req-0".to_owned(), 0, cx)));
        vc.update(|_, cx| view.update(cx, |view, cx| view.select_option("ask-req-1".to_owned(), 1, cx)));
        assert!(handle.question_commands().is_empty(), "nothing leaves before the last answer");
        vc.update(|window, cx| {
            view.update(cx, |view, cx| {
                view.clarify_question("ask-req-2".to_owned(), window, cx);
                view.clarify.update(cx, |state, cx| state.set_value("somewhere warm", window, cx));
                view.clarify_question("ask-req-2".to_owned(), window, cx);
            });
        });
        vc.run_until_parked();
        let sent = handle.question_commands();
        let [provider::Command::AnswerQuestion { answers, .. }] = &sent[..] else { panic!("one command, drew {sent:?}") };
        let said: Vec<_> = answers.iter().map(|a| (a.question_id.as_str(), a.selected_label.as_deref().or(a.free_text.as_deref()))).collect();
        assert_eq!(said, [("ask-req-0", Some("fast")), ("ask-req-1", Some("safe")), ("ask-req-2", Some("somewhere warm"))]);
        assert_eq!(showing(vc), None, "answered: no step shows while the cards settle");
    }

    #[gpui::test]
    fn questions_answer_dismiss_and_clarify_through_the_lane(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (adapter, handle) = RecordingProvider::new();
        let (view, tx) = open_recording_view(vc, "s-1", "claude-code", adapter);
        vc.update(|_, _| {
            tx.unbounded_send(provider::ProviderEvent::Deltas {
                session_id: Some("s-1".to_owned()),
                deltas: question_deltas(),
            })
            .expect("the lane channel is open");
        });
        vc.run_until_parked();
        vc.update(|_, cx| {
            view.update(cx, |view, cx| view.select_option("q-1".to_owned(), 1, cx));
            view.update(cx, |view, cx| view.answer_question("q-1".to_owned(), cx));
        });
        vc.run_until_parked();
        let answers = handle.question_commands();
        assert_eq!(answers.len(), 1, "one AnswerQuestion leaves the lane, drew {answers:?}");
        match &answers[0] {
            provider::Command::AnswerQuestion { question, answers, .. } => {
                assert_eq!(question, "q-1");
                assert_eq!(answers.len(), 1);
                assert_eq!(answers[0].selected_label.as_deref(), Some("safe"));
            }
            other => panic!("an answer must travel as AnswerQuestion, travelled as {other:?}"),
        }
        vc.update(|_, cx| view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.skip_question("q-1".to_owned(), cx))));
        vc.run_until_parked();
        assert!(
            handle
                .question_commands()
                .iter()
                .any(|c| matches!(c, provider::Command::DismissQuestion { .. })),
            "dismiss travels as DismissQuestion"
        );
        vc.update(|window, cx| {
            view.update(cx, |view, cx| view.clarify_question("q-1".to_owned(), &mut *window, cx));
            view.update(cx, |view, cx| {
                view.clarify.update(cx, |state, cx| state.set_value("use the safe one".to_owned(), window, cx));
            });
            view.update(cx, |view, cx| view.send_clarification("q-1", window, cx));
        });
        vc.run_until_parked();
        assert!(
            handle.question_commands().iter().any(
                |c| matches!(c, provider::Command::ClarifyQuestion { text, .. } if text == "use the safe one")
            ),
            "clarification travels as ClarifyQuestion with its text"
        );
    }

    #[gpui::test]
    fn claude_code_question_cards_answer_on_the_lane(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        // Claude Code's AskUserQuestion folds to a card (Questions is
        // `Native`): a press leaves the lane as one
        // AnswerQuestion carrying the picked label, and no banner.
        let (adapter, handle) = RecordingProvider::new();
        let (view, tx) = open_recording_view(vc, "s-1", "claude-code", adapter);
        vc.update(|_, _| {
            tx.unbounded_send(provider::ProviderEvent::Deltas {
                session_id: Some("s-1".to_owned()),
                deltas: question_deltas(),
            })
            .expect("the lane channel is open");
        });
        vc.run_until_parked();
        vc.update(|_, cx| {
            view.update(cx, |view, cx| view.select_option("q-1".to_owned(), 0, cx));
            view.update(cx, |view, cx| view.answer_question("q-1".to_owned(), cx));
        });
        vc.run_until_parked();
        vc.update(|_, cx| {
            let view = view.read(cx);
            let sent = handle.question_commands();
            assert_eq!(sent.len(), 1, "one answer leaves the lane, drew {sent:?}");
            assert!(matches!(sent[0], provider::Command::AnswerQuestion { .. }), "drew {sent:?}");
            assert!(view.rt(cx).banner_text().is_none(), "an attempted lane does not banner, drew {:?}", view.rt(cx).banner_text());
        });
    }

    #[gpui::test]
    fn shell_escape_is_not_offered_where_no_clean_run_is_on_record(cx: &mut gpui::TestAppContext) {
        // docs/82 0.7: no provider's table offers the out-of-turn shell
        // (Claude Code and Codex refuse it; Muse never ran one cleanly), so
        // `!` sends nothing and says so in plain words.
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        for (provider, label) in [("codex", "Codex"), ("claude-code", "Claude Code")] {
            let vc = cx.add_empty_window();
            let (adapter, handle) = RecordingProvider::new();
            let (view, _tx) = open_recording_view(vc, "s-1", provider, adapter);
            vc.update(|_, cx| view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.run_user_shell("echo hi".to_owned(), cx))));
            vc.run_until_parked();
            assert!(handle.commands_of("run-shell").is_empty(), "{provider}: nothing leaves the lane");
            let banner = vc.update(|_, cx| view.read(cx).rt(cx).banner_text().map(str::to_owned));
            assert_eq!(banner, Some(format!("Not available in {label}.")), "{provider}");
        }
    }

    /// docs/82 0.7: the raw "provider refused the command" never reaches
    /// the window — a run-time refusal names the provider in plain words.
    #[gpui::test]
    fn a_rejected_command_never_shows_the_raw_refusal(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (view, _tx) = open_lane_view(vc, "s-1");
        vc.update(|_, cx| {
            view.update(cx, |view, cx| {
                let error = provider::ProviderError::Rejected { reason: "thread/x was never captured".into() };
                view.runtime().clone().update(cx, |rt, cx| rt.report_provider_error(&error, cx));
            })
        });
        let banner = vc.update(|_, cx| view.read(cx).rt(cx).banner_text().map(str::to_owned)).unwrap_or_default();
        assert_eq!(banner, "Codex couldn't do that.");
        assert!(!banner.contains("provider refused the command"));
    }

    #[gpui::test]
    fn retry_resubmits_the_remembered_text_on_the_lane(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (adapter, handle) = RecordingProvider::new();
        let (view, tx) = open_recording_view(vc, "s-1", "codex", adapter);
        vc.update(|_, cx| view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.send_text("try me".to_owned(), cx))));
        vc.run_until_parked();
        drain_recording(&view, &tx, vc);
        let request_id = match handle.commands_of("submit-input").as_slice() {
            [provider::Command::SubmitInput { request_id, .. }] => request_id.clone(),
            other => panic!("one submit first, drew {other:?}"),
        };
        vc.update(|_, cx| view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.retry_turn(request_id, cx))));
        vc.run_until_parked();
        let resubmits = handle.commands_of("submit-input");
        assert_eq!(resubmits.len(), 2, "retry resubmits, drew {resubmits:?}");
        match &resubmits[1] {
            provider::Command::SubmitInput { display_text, .. } => {
                assert_eq!(display_text.as_deref(), Some("try me"));
            }
            other => panic!("a retry must travel as SubmitInput, travelled as {other:?}"),
        }
    }

    /// W4c: the composer's effort chip rides the next turn as a neutral
    /// `SubmitInput` effort — the level the adapters map onto their own
    /// channel — and Default omits it. A lane that dropped the field would
    /// send every turn at the provider default whatever the chip says.
    #[gpui::test]
    fn the_chips_effort_rides_submit_input(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (adapter, handle) = RecordingProvider::new();
        let (view, _tx) = open_recording_view(vc, "s-1", "claude-code", adapter);
        vc.update(|_, cx| {
            view.update(cx, |view, cx| {
                view.pick_effort(Some(aui_protocol::ReasoningEffort::High), cx)
            });
        });
        vc.update(|_, cx| view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.send_text("push hard".to_owned(), cx))));
        vc.run_until_parked();
        let submits = handle.commands_of("submit-input");
        assert_eq!(submits.len(), 1, "one SubmitInput leaves the lane, drew {submits:?}");
        match &submits[0] {
            provider::Command::SubmitInput { effort, display_text, .. } => {
                assert_eq!(effort.as_deref(), Some("high"), "the chip's level rides the turn");
                assert_eq!(display_text.as_deref(), Some("push hard"));
            }
            other => panic!("a send must travel as SubmitInput, travelled as {other:?}"),
        }
    }

    #[gpui::test]
    fn reclaiming_a_queued_row_travels_as_reclaim_queued(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (adapter, handle) = RecordingProvider::new();
        let (view, _tx) = open_recording_view(vc, "s-1", "codex", adapter);
        vc.update(|_, cx| {
            view.update(cx, |view, cx| {
                view.runtime().clone().update(cx, |rt, cx| rt.unqueue("t-9", super::super::Unqueue::Remove, "queued words".to_owned(), cx))
            });
        });
        vc.run_until_parked();
        let received = handle.received();
        assert!(
            received.iter().any(|c| matches!(c, provider::Command::ReclaimQueued { turn, .. } if turn == "t-9")),
            "reclaim travels as ReclaimQueued, drew {received:?}"
        );
    }

    #[gpui::test]
    fn an_unsupported_refusal_shows_its_reason(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        // The scripted provider answers `SessionShell` as `Unavailable`,
        // so the seam refuses before any adapter code runs.
        let (view, _tx) = open_lane_view(vc, "s-1");
        vc.run_until_parked();
        vc.update(|_, cx| assert!(view.read(cx).rt(cx).banner_text().is_none(), "the ListPending pull stays quiet"));
        vc.update(|_, cx| view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.run_user_shell("echo hi".to_owned(), cx))));
        vc.run_until_parked();
        vc.update(|_, cx| {
            assert!(
                view.read(cx).rt(cx).banner_text().is_some_and(|banner| banner == "Not available in Codex."),
                "the refusal names the provider in plain words, drew {:?}",
                view.read(cx).rt(cx).banner_text()
            );
        });
    }

    // ------------------------------------------------- W4: model, effort,
    // mode, meter, compact, fork

    /// W4: opening the lane lists the child catalog — the menu carries the
    /// child's rows, the chip reads the effective model's human name, and
    /// a pick sends `SelectModel` and moves the chip. The wire id never
    /// renders anywhere.
    #[gpui::test]
    fn lane_open_lists_models_and_the_pick_travels_as_select_model(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (adapter, handle) = RecordingProvider::with_catalog(vec![
            provider::ModelSummary {
                id: "gx-1".into(),
                label: "GX One".into(),
                active: true,
                ..Default::default()
            },
            provider::ModelSummary {
                id: "gx-2".into(),
                label: "GX Two".into(),
                active: false,
                ..Default::default()
            },
        ]);
        let (view, _tx) = open_recording_view(vc, "s-1", "codex", adapter);
        vc.update(|_, cx| {
            let view = view.read(cx);
            let ids: Vec<&str> = view.rt(cx).picks.models.iter().map(|m| m.model_id.as_str()).collect();
            assert_eq!(ids, ["gx-1", "gx-2"], "the menu lists what the child returned");
            assert_eq!(view.rt(cx).model().as_ref(), "GX One", "the chip reads the active row's human name");
            assert!(!view.rt(cx).model().as_ref().contains("codex"), "never the provider id");
        });
        vc.update(|_, cx| view.update(cx, |view, cx| view.pick_model("gx-2", cx)));
        vc.run_until_parked();
        let selects: Vec<_> = handle
            .received()
            .into_iter()
            .filter(|c| matches!(c, provider::Command::SelectModel { .. }))
            .collect();
        assert_eq!(selects.len(), 1, "one SelectModel leaves the lane, drew {selects:?}");
        match &selects[0] {
            provider::Command::SelectModel { session_id, model, .. } => {
                assert_eq!(session_id, "s-1");
                assert_eq!(model, "gx-2");
            }
            other => panic!("a pick must travel as SelectModel, travelled as {other:?}"),
        }
        vc.update(|_, cx| {
            assert_eq!(view.read(cx).rt(cx).model().as_ref(), "GX Two", "the chip follows the pick");
            assert!(
                view.read(cx).rt(cx).picks.pending_model.as_deref() == Some("gx-2"),
                "recorded in pending_model until confirmed"
            );
        });
    }

    /// The model menu checks the row the chip names even when the child's
    /// catalog folds while the menu stands open: the picker asks for the
    /// catalog on every open, and the first ask (before the child's
    /// `initialize` answered) folded Baaz's three-alias list, which has no
    /// row for the CLI's `default` — so the check sat at index 3, which the
    /// five-row catalog names Sonnet, under a chip reading Default.
    #[gpui::test]
    fn the_model_check_follows_the_chip_across_a_refold(cx: &mut gpui::TestAppContext) {
        use crate::overlays::MenuKind;
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let row = |id: &str, label: &str, is_default: bool| provider::ModelSummary {
            id: id.into(),
            label: label.into(),
            is_default,
            ..Default::default()
        };
        let (adapter, _handle) = RecordingProvider::with_catalog(vec![
            row("default", "Default (recommended)", true),
            row("opus[1m]", "Opus (1M context)", false),
            row("claude-fable-5-1[1m]", "Fable", false),
            row("sonnet", "Sonnet", false),
            row("haiku", "Haiku", false),
        ]);
        let (view, _tx) = open_recording_view(vc, "s-1", "claude-code", adapter);
        // The open's own ask came back before the child's catalog existed.
        vc.update(|_, cx| {
            view.update(cx, |view, cx| {
                let provider = view.rt(cx).provider_id.clone();
                view.runtime().clone().update(cx, |rt, cx| rt.apply_model_catalog(crate::providers::claude_code_catalog(Some("")), &provider, cx));
            })
        });
        vc.update(|_, cx| view.update(cx, |view, cx| view.toggle_picker(MenuKind::Model, cx)));
        vc.run_until_parked();
        vc.update(|_, cx| {
            let view = view.read(cx);
            assert_eq!(view.rt(cx).model().as_ref(), "Default (recommended)");
            let selected = view.menu_selected(cx).expect("open");
            assert_eq!(view.rt(cx).picks.models.get(selected).map(|m| m.model_id.as_str()), Some("default"));
        });
    }

    /// Arrow to `row` in the open picker and press Enter, the way the
    /// composer's keys drive it.
    fn choose_row(vc: &mut gpui::VisualTestContext, view: &Entity<SessionView>, kind: crate::overlays::MenuKind, row: usize) {
        vc.update(|window, cx| {
            view.update(cx, |view, cx| {
                view.toggle_picker(kind, cx);
                let from = view.menu_selected(cx).unwrap_or(0);
                view.move_menu(row as isize - from as isize, cx);
                view.confirm_menu(window, cx);
            })
        });
    }

    /// Picking a model without Auto while the chip reads Auto moves the
    /// chip, the mode picker's check and the banner to Ask on the pick —
    /// not seconds later on the child's confirmation — and asks the
    /// provider for Ask. A later mode pick takes the banner down and the
    /// chip reads that pick, never the superseded Ask.
    #[gpui::test]
    fn a_model_without_auto_falls_back_to_ask_on_the_pick(cx: &mut gpui::TestAppContext) {
        use aui_protocol::PermissionMode;
        use crate::overlays::MenuKind;
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (adapter, handle) = RecordingProvider::with_catalog(vec![
            provider::ModelSummary { id: "sonnet".into(), label: "Sonnet".into(), active: true, ..Default::default() },
            provider::ModelSummary {
                id: "haiku".into(),
                label: "Haiku".into(),
                unavailable_modes: vec![PermissionMode::OnRequest],
                ..Default::default()
            },
        ]);
        let (view, tx) = open_recording_view(vc, "s-1", "claude-code", adapter);
        tx.unbounded_send(provider::ProviderEvent::ApprovalModeChanged {
            session_id: "s-1".into(),
            mode: PermissionMode::OnRequest,
        })
        .expect("lane open");
        vc.run_until_parked();
        vc.update(|_, cx| assert_eq!(view.read(cx).rt(cx).mode_label(), "Auto"));
        choose_row(vc, &view, MenuKind::Model, 1);
        // On the pick, before anything answers.
        vc.update(|_, cx| {
            let view = view.read(cx);
            assert_eq!(view.rt(cx).model().as_ref(), "Haiku");
            assert_eq!(view.rt(cx).mode_label(), "Ask", "the chip leaves Auto on the pick");
            assert_eq!(
                view.rt(cx).banner_text(),
                Some("Auto is not available for Haiku; Claude Code will ask before acting.")
            );
        });
        vc.update(|_, cx| view.update(cx, |view, cx| view.toggle_picker(MenuKind::Mode, cx)));
        vc.update(|_, cx| {
            let checked = view.read(cx).overlays.read(cx).menu().map(|menu| menu.selected);
            assert_eq!(checked, view.read(cx).rt(cx).modes().iter().position(|mode| *mode == PermissionMode::PromptUnmatched));
        });
        vc.update(|_, cx| view.update(cx, |view, cx| view.close_menu(cx)));
        vc.run_until_parked();
        let asked: Vec<PermissionMode> = handle
            .received()
            .into_iter()
            .filter_map(|c| match c {
                provider::Command::SelectApprovalMode { mode, .. } => Some(mode),
                _ => None,
            })
            .collect();
        assert_eq!(asked, [PermissionMode::PromptUnmatched], "the requested mode becomes Ask");
        // The person picks Read-only: the banner comes down at once.
        let read_only = provider_claude_code::registry::DESCRIPTOR.modes.iter().position(|mode| mode.id == PermissionMode::DenyUnmatched).expect("listed");
        choose_row(vc, &view, MenuKind::Mode, read_only);
        vc.update(|_, cx| {
            let view = view.read(cx);
            assert_eq!(view.rt(cx).banner_text(), None, "a mode pick supersedes the fallback banner");
            assert_eq!(view.rt(cx).mode_label(), "Read-only", "the newest request, not the superseded Ask");
        });
        // The CLI's report has the last word when it comes.
        tx.unbounded_send(provider::ProviderEvent::ApprovalModeChanged {
            session_id: "s-1".into(),
            mode: PermissionMode::DenyUnmatched,
        })
        .expect("lane open");
        vc.run_until_parked();
        vc.update(|_, cx| assert_eq!(view.read(cx).rt(cx).mode_label(), "Read-only"));
    }

    /// docs/90 11.5 (F-026): the line saying why the mode left Auto outlasts
    /// the next message — it went with it, seconds after the pick — and goes
    /// when a model that can run Auto is picked. The mode stays put then.
    #[gpui::test]
    fn why_the_mode_left_auto_outlasts_the_next_send(cx: &mut gpui::TestAppContext) {
        use aui_protocol::PermissionMode;
        const WHY: &str = "Auto is not available for Haiku; Claude Code will ask before acting.";
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (adapter, _handle) = RecordingProvider::with_catalog(vec![
            provider::ModelSummary { id: "sonnet".into(), label: "Sonnet".into(), active: true, ..Default::default() },
            provider::ModelSummary {
                id: "haiku".into(),
                label: "Haiku".into(),
                unavailable_modes: vec![PermissionMode::OnRequest],
                ..Default::default()
            },
        ]);
        let (view, tx) = open_recording_view(vc, "s-1", "claude-code", adapter);
        tx.unbounded_send(provider::ProviderEvent::ApprovalModeChanged { session_id: "s-1".into(), mode: PermissionMode::OnRequest })
            .expect("lane open");
        vc.run_until_parked();
        let on = |vc: &mut gpui::VisualTestContext, act: &dyn Fn(&mut SessionRuntime, &mut Context<SessionRuntime>)| {
            vc.update(|_, cx| view.read(cx).runtime().clone().update(cx, |rt, cx| act(rt, cx)));
            vc.run_until_parked();
        };
        on(vc, &|rt, cx| rt.set_model("haiku", cx));
        on(vc, &|rt, cx| rt.submit_on_provider("hello".to_owned(), cx));
        vc.update(|_, cx| {
            let rt = view.read(cx).rt(cx);
            assert_eq!(rt.mode_label(), "Ask");
            assert_eq!(rt.banner_text(), Some(WHY), "still says why after the message went");
        });
        on(vc, &|rt, cx| rt.set_model("sonnet", cx));
        vc.update(|_, cx| {
            let rt = view.read(cx).rt(cx);
            assert_eq!((rt.mode_label(), rt.banner_text()), ("Ask", None), "the words are no longer true; the mode stays");
        });
        // An error is still answered by the next send.
        on(vc, &|rt, cx| rt.set_banner(Some(Banner::plain("boom")), cx));
        on(vc, &|rt, cx| rt.submit_on_provider("again".to_owned(), cx));
        vc.update(|_, cx| assert_eq!(view.read(cx).rt(cx).banner_text(), None));
    }

    /// docs/90 F-330: a session reopened on a model without Auto stands in
    /// Ask and says nothing again: the words hid what the reopen had to say.
    #[gpui::test]
    fn a_reopen_does_not_say_again_why_the_mode_left_auto(cx: &mut gpui::TestAppContext) {
        use aui_protocol::PermissionMode;
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (adapter, _handle) = RecordingProvider::with_catalog(vec![provider::ModelSummary {
            id: "haiku".into(),
            label: "Haiku".into(),
            active: true,
            unavailable_modes: vec![PermissionMode::OnRequest],
            ..Default::default()
        }]);
        let (view, tx) = open_recording_view(vc, "s-1", "claude-code", adapter);
        let said = Turn::User { id: "u-1".into(), text: "before".into(), attachments: Vec::new(), mentions: Vec::new(), timestamp: None };
        tx.unbounded_send(provider::ProviderEvent::Deltas { session_id: Some("s-1".into()), deltas: vec![Delta::TurnStarted { turn: said }] }).expect("lane open");
        tx.unbounded_send(provider::ProviderEvent::ApprovalModeChanged { session_id: "s-1".into(), mode: PermissionMode::OnRequest }).expect("lane open");
        vc.run_until_parked();
        vc.update(|_, cx| {
            let rt = view.read(cx).rt(cx);
            assert_eq!((rt.mode_label(), rt.banner_text()), ("Ask", None));
        });
    }

    /// docs/90 11.5 (F-114): a mode picked while a turn runs says it counts
    /// from the next turn, where the provider holds the running one to its
    /// mode, and says nothing with no turn running or where it applies live.
    #[gpui::test]
    fn a_mode_picked_mid_turn_says_when_it_applies(cx: &mut gpui::TestAppContext) {
        use aui_protocol::PermissionMode;
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        for (waits, running, want) in [
            (true, true, Some("Auto applies from the next turn.")),
            (true, false, None),
            (false, true, None),
        ] {
            let (adapter, handle) = RecordingProvider::new();
            if waits {
                handle.modes_wait();
            }
            let (view, _tx) = open_recording_view(vc, "s-1", "codex", adapter);
            if running {
                vc.update(|_, cx| {
                    let runtime = view.read(cx).runtime().clone();
                    runtime.as_mut(cx).running =
                        Some(super::super::Running { turn_id: "a-1".to_owned(), started: crate::clock::now_instant() })
                });
            }
            vc.update(|_, cx| view.update(cx, |view, cx| view.pick_mode(PermissionMode::OnRequest, cx)));
            vc.run_until_parked();
            vc.update(|_, cx| {
                let rt = view.read(cx).rt(cx);
                assert_eq!(rt.turn_running(), running);
                assert_eq!(rt.banner_text(), want, "waits {waits}, running {running}");
            });
            // The turn ends and the next one starts in the new mode.
            vc.update(|_, cx| {
                view.read(cx).runtime().clone().update(cx, |rt, cx| {
                    rt.clear_running();
                    rt.submit_on_provider("next".to_owned(), cx);
                })
            });
            vc.run_until_parked();
            vc.update(|_, cx| assert_eq!(view.read(cx).rt(cx).banner_text(), None, "it applies now"));
        }
    }

    /// W4: a refused pick un-records itself and banners the reason — the
    /// chip never claims a model the child never took. The stand-in here
    /// answers `SessionConfig` as `Unavailable`, so the seam refuses before
    /// any adapter code runs.
    #[gpui::test]
    fn a_refused_model_pick_unrecords_and_banners(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let refusing = provider::scripted::ScriptedProvider::new().refusing(provider::Capability::SessionConfig);
        let (view, _tx) = open_lane_view_on(vc, "s-1", "codex", refusing);
        vc.run_until_parked();
        // The background `ListModels` pull stays quiet: the reason row
        // explains the catalog, never a banner.
        vc.update(|_, cx| assert!(view.read(cx).rt(cx).banner_text().is_none(), "the catalog pull stays quiet"));
        vc.update(|_, cx| view.update(cx, |view, cx| view.pick_model("gx-9", cx)));
        vc.run_until_parked();
        vc.update(|_, cx| {
            let view = view.read(cx);
            assert!(view.rt(cx).picks.pending_model.is_none(), "the unlanded pick is dropped");
            assert!(
                view.rt(cx).banner_text().is_some_and(|banner| banner == "Not available in Codex."),
                "the refusal names the provider in plain words, drew {:?}",
                view.rt(cx).banner_text()
            );
        });
    }

    #[gpui::test]
    fn read_only_session_keeps_its_provider(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            let rt = cx.new(|cx| SessionRuntime::read_only(
                "read-only-provider".into(), "codex".into(), "/tmp/read-only-provider".into(), cx,
            ));
            let session = rt.read(cx).session().expect("offline session");
            assert_eq!(session.agent, aui_protocol::Provider::Codex);
        });
    }

    fn assert_recorded_refusal_row(
        cx: &mut gpui::TestAppContext,
        source: &str,
        session_id: &str,
        events: impl IntoIterator<Item = provider::ProviderEvent>,
        refused: impl Fn(&Block) -> bool,
    ) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (adapter, _) = RecordingProvider::new();
        let (view, tx) = open_recording_view(vc, session_id, source, adapter);
        for event in events {
            tx.unbounded_send(event).expect("lane open");
        }
        vc.run_until_parked();
        vc.update(|_, cx| {
            let session = view.read(cx).rt(cx).session().expect("recorded session");
            assert!(
                session.turns.iter().flat_map(Turn::blocks).any(refused),
                "{source} retains a refusal row in the transcript",
            );
        });
    }

    #[gpui::test]
    fn claude_recorded_refusal_reaches_the_lane(cx: &mut gpui::TestAppContext) {
        let capture = include_str!("../../../../fixtures/claude-code/permission-deny.jsonl");
        let result = capture.lines()
            .find(|line| {
                serde_json::from_str::<serde_json::Value>(line)
                    .is_ok_and(|frame| frame["type"] == "result")
            })
            .expect("Claude recording has a result");
        let frame = provider_claude_code::frame::decode_line(result).expect("Claude result");
        let deltas = provider_claude_code::fold::ClaudeFold::new().apply(&frame);
        let session_id = "claude-refused-tool";
        assert_recorded_refusal_row(cx, "claude-code", session_id, [
            provider::ProviderEvent::Deltas { session_id: Some(session_id.into()), deltas },
        ], |block| {
            matches!(block, Block::Generic { kind, status, .. } if kind == "permission-denial" && status == "denied")
        });
    }

    #[gpui::test]
    fn codex_recorded_refusal_reaches_the_lane(cx: &mut gpui::TestAppContext) {
        let capture = include_str!("../../../../fixtures/codex/mcp-terminal.jsonl");
        let mut fold = provider_codex::fold::CodexFold::new();
        let deltas = capture.lines().flat_map(|line| {
            let (_, frame) = provider_codex::frame::decode_envelope(line).expect("Codex frame");
            fold.apply(&frame)
        }).collect();
        let session_id = "codex-refused-terminal";
        assert_recorded_refusal_row(cx, "codex", session_id, [
            provider::ProviderEvent::Deltas { session_id: Some(session_id.into()), deltas },
        ], |block| {
            block.as_tool_call().is_some_and(|call| call.status == aui_protocol::ToolStatus::Cancelled)
        });
    }

    #[gpui::test]
    fn muse_recorded_refusal_reaches_the_lane(cx: &mut gpui::TestAppContext) {
        let capture = include_str!("../../../../fixtures/msp/synthetic-refused-terminal.jsonl");
        let (source, replay) = crate::providers::replay(capture).expect("Muse recording");
        let session_id = replay.session_id.expect("recording has a session");
        assert_recorded_refusal_row(cx, source.as_str(), &session_id, replay.events, |block| {
            block.as_tool_call().is_some_and(|call| {
                call.status == aui_protocol::ToolStatus::Cancelled && call.verb == "Denied"
            })
        });
    }

    #[gpui::test]
    fn acp_recorded_refusal_reaches_the_lane(cx: &mut gpui::TestAppContext) {
        let capture = include_str!("../../../../fixtures/acp/permission-deny.jsonl");
        let replay = provider_acp::replay::fold_recording(capture).expect("ACP fixture");
        let session_id = replay.session_id.expect("fixture has a session");
        assert_recorded_refusal_row(cx, "acp", &session_id, replay.events, |block| {
            matches!(block, Block::Approval { state: ApprovalState::Denied, .. })
        });
    }

    /// The control notice banners the CLI's reason and resyncs the chip
    /// to the adapter's active row. It stays out of the transcript.
    #[gpui::test]
    fn a_refused_control_model_resyncs_the_chip_and_banners(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (adapter, _handle) = RecordingProvider::with_catalog(vec![
            provider::ModelSummary { default_effort: None, effort_notes: Vec::new(),
                unavailable_modes: Vec::new(),
                id: "sonnet".into(),
                label: "Sonnet".into(),
                active: true,
                efforts: vec!["high".into()],
                hidden: false,
                is_default: false,
                description: None,
            },
            provider::ModelSummary { default_effort: None, effort_notes: Vec::new(),
                unavailable_modes: Vec::new(),
                id: "haiku".into(),
                label: "Haiku".into(),
                active: false,
                efforts: Vec::new(),
                hidden: false,
                is_default: false,
                description: None,
            },
        ]);
        let (view, tx) = open_recording_view(vc, "s-1", "claude-code", adapter);
        // The pick lands: the chip claims it at once, optimistically.
        vc.update(|_, cx| view.update(cx, |view, cx| view.pick_model("opus-x", cx)));
        vc.run_until_parked();
        vc.update(|_, cx| {
            assert_eq!(
                view.read(cx).rt(cx).picks.pending_model.as_deref(),
                Some("opus-x"),
                "the optimistic pick records"
            );
        });
        // The child's refusal arrives on the event stream exactly as the
        // adapter emits it: on the owning session's control stream.
        vc.update(|_, _| {
            tx.unbounded_send(provider::ProviderEvent::ControlNotice {
                session_id: "s-1".to_owned(),
                kind: provider::ControlNoticeKind::ModelRejected,
                text: "Claude Code rejected the model change to \"opus-x\" (Model 'opus-x' not found); still on \"sonnet\".".into(),
            })
            .expect("the lane channel is open");
        });
        vc.run_until_parked();
        vc.update(|_, cx| {
            let view = view.read(cx);
            assert!(view.rt(cx).session().expect("session").turns.is_empty());
            assert!(
                view.rt(cx).banner_text().is_some_and(|banner| banner.contains("Model 'opus-x' not found")),
                "the CLI reason reaches the banner, drew {:?}",
                view.rt(cx).banner_text()
            );
            assert_eq!(
                view.rt(cx).picks.pending_model.as_deref(),
                Some("sonnet"),
                "the chip resyncs to the model in effect, drew {:?}",
                view.rt(cx).picks.pending_model
            );
            assert!(
                view.rt(cx).picks.models.iter().filter(|row| row.is_active).all(|row| row.model_id == "sonnet"),
                "one checked row, the effective model: {:?}",
                view.rt(cx).picks.models.iter().map(|row| (&row.model_id, row.is_active)).collect::<Vec<_>>()
            );
        });
    }

    /// Y1b: an effort refusal banners the CLI's reason and files nothing
    /// as transcript — the chip keeps the picked level, which the adapter
    /// re-sends on the next submit.
    #[gpui::test]
    fn a_refused_control_effort_banners_and_files_nothing(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (adapter, _handle) = RecordingProvider::new();
        let (view, tx) = open_recording_view(vc, "s-1", "claude-code", adapter);
        vc.update(|_, cx| {
            view.update(cx, |view, cx| view.pick_effort(Some(aui_protocol::ReasoningEffort::High), cx));
        });
        vc.run_until_parked();
        vc.update(|_, _| {
            tx.unbounded_send(provider::ProviderEvent::ControlNotice {
                session_id: "s-1".to_owned(),
                kind: provider::ControlNoticeKind::EffortRejected,
                text: "Claude Code rejected the effort change to \"high\" (unsupported effort: high); falling back to a resume relaunch.".into(),
            })
            .expect("the lane channel is open");
        });
        vc.run_until_parked();
        vc.update(|_, cx| {
            let view = view.read(cx);
            assert!(view.rt(cx).session().expect("session").turns.is_empty());
            assert!(
                view.rt(cx).banner_text().is_some_and(|banner| banner.contains("unsupported effort: high")),
                "the CLI reason reaches the banner, drew {:?}",
                view.rt(cx).banner_text()
            );
            assert_eq!(
                view.rt(cx).picks.effort,
                Some(aui_protocol::ReasoningEffort::High),
                "the chip keeps the pick for the next submit to retry"
            );
        });
    }

    /// docs/82 5.5: the meter shows real context use where the CLI reports
    /// it and is absent otherwise. A Claude Code or Codex lane has no meter
    /// until its first reading (a finished turn's tokens alone never draw
    /// one — the old summed "N tokens" is gone); the reading draws a
    /// percentage of the model's window, with the session's own totals in
    /// the breakdown.
    #[gpui::test]
    fn the_lane_meter_is_absent_until_the_provider_reports_context(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        for provider_id in ["claude-code", "codex"] {
            let vc = cx.add_empty_window();
            let (adapter, _handle) = RecordingProvider::new();
            let (view, tx) = open_recording_view(vc, "s-1", provider_id, adapter);
            vc.update(|_, cx| assert!(view.read(cx).rt(cx).context().is_none(), "{provider_id}: no reading, no meter"));
            tx.unbounded_send(provider::ProviderEvent::Deltas {
                session_id: Some("s-1".to_owned()),
                deltas: vec![
                    aui_protocol::Delta::TurnStarted {
                        turn: aui_protocol::Turn::Assistant {
                            id: "a-1".to_owned(),
                            blocks: Vec::new(),
                            meta: aui_protocol::TurnMeta::default(),
                            timestamp: None,
                        },
                    },
                    aui_protocol::Delta::TurnFinished {
                        turn_id: "a-1".to_owned(),
                        meta: aui_protocol::TurnMeta { tokens_in: 1200, tokens_out: 300, cost_usd: 0.25, cache_read_tokens: Some(300), ..Default::default() },
                    },
                ],
            })
            .expect("the lane channel is open");
            vc.run_until_parked();
            vc.update(|_, cx| assert!(view.read(cx).rt(cx).context().is_none(), "{provider_id}: tokens alone draw no meter"));
            tx.unbounded_send(provider::ProviderEvent::SessionFacts {
                session_id: "s-1".into(),
                side: provider::facts::SessionSide {
                    context: Some(provider::facts::ContextReading::measured(50_000, Some(200_000))),
                    ..Default::default()
                },
            })
            .expect("the lane channel is open");
            vc.run_until_parked();
            vc.update(|_, cx| {
                let meter = view.read(cx).rt(cx).context().expect("the reading draws the meter");
                assert_eq!((meter.used_tokens, meter.window_tokens), (50_000, Some(200_000)));
                assert_eq!(meter.label(), "25%", "real context use, as a share of the window");
                assert_eq!((meter.prompt_tokens, meter.output_tokens, meter.total_tokens), (1200, 300, 1500));
                // Cost is shown where the provider reports one.
                let status = view.read(cx).rt(cx).status_text(cx);
                assert!(status.contains("Cost: $0.2500"), "{status}");
                // docs/85 16.1: the session's cache share, from its turns.
                assert!(status.contains("Cache: 25% of input read from cache"), "{status}");
            });
        }
    }

    /// W5b: a reopened view shows replayed history, appends the next
    /// turn after it, and names the history's model on the chip. History
    /// arrives as one `Deltas` event — what a real `ResumeSession`
    /// replays before any live delta — and the next turn as another; the
    /// transcript keeps arrival order, and the chip reads the last
    /// finished turn's model until a pick or a live catalog row wins.
    #[gpui::test]
    fn a_reopened_view_shows_history_then_appends_and_names_its_model(
        cx: &mut gpui::TestAppContext,
    ) {
        use aui_protocol::{Block, Delta, Turn, TurnMeta};

        // The sandbox seeds nothing, so the pre-history chip reads the
        // CLI default rather than whatever this machine runs.
        let _sandbox = crate::providers::TestEnvSandbox::enter("lane-reopen");
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (adapter, _handle) = RecordingProvider::new();
        let (view, tx) = open_recording_view(vc, "s-1", "claude-code", adapter);
        vc.update(|_, cx| {
            assert_eq!(
                view.read(cx).rt(cx).model().as_ref(),
                "Default (recommended)",
                "V1: no model known yet, so the chip names the CLI default, never the provider"
            );
        });
        // History lands the way a real resume replays it: one event with
        // the prior turns, closed, carrying the session's model.
        vc.update(|_, _| {
            tx.unbounded_send(provider::ProviderEvent::Deltas {
                session_id: Some("s-1".to_owned()),
                deltas: vec![
                    Delta::TurnStarted {
                        turn: Turn::User {
                            id: "u-old".to_owned(),
                            text: "Restore the header".to_owned(),
                            attachments: Vec::new(),
                            mentions: Vec::new(),
                            timestamp: None,
                        },
                    },
                    Delta::TurnStarted {
                        turn: Turn::Assistant {
                            id: "a-old".to_owned(),
                            blocks: Vec::new(),
                            meta: TurnMeta::default(),
                            timestamp: None,
                        },
                    },
                    Delta::BlockAdded {
                        turn_id: "a-old".to_owned(),
                        block: Block::Text {
                            text: "The header is restored".to_owned(),
                            streaming: false,
                        },
                    },
                    Delta::TurnFinished {
                        turn_id: "a-old".to_owned(),
                        meta: TurnMeta {
                            model: "hist-model".to_owned(),
                            ..Default::default()
                        },
                    },
                ],
            })
            .expect("the lane channel is open");
        });
        vc.run_until_parked();
        vc.update(|_, cx| {
            let view = view.read(cx);
            assert_eq!(
                view.rt(cx).model().as_ref(),
                "hist-model",
                "the chip names the history's model, never the provider"
            );
            assert!(!view.rt(cx).busy(), "the replayed finish settles the view");
        });
        // The next turn arrives after history and appends after it.
        vc.update(|_, _| {
            tx.unbounded_send(provider::ProviderEvent::Deltas {
                session_id: Some("s-1".to_owned()),
                deltas: vec![
                    Delta::TurnStarted {
                        turn: Turn::User {
                            id: "u-new".to_owned(),
                            text: "Now the footer".to_owned(),
                            attachments: Vec::new(),
                            mentions: Vec::new(),
                            timestamp: None,
                        },
                    },
                    Delta::TurnStarted {
                        turn: Turn::Assistant {
                            id: "a-new".to_owned(),
                            blocks: Vec::new(),
                            meta: TurnMeta::default(),
                            timestamp: None,
                        },
                    },
                    Delta::BlockAdded {
                        turn_id: "a-new".to_owned(),
                        block: Block::Text {
                            text: "The footer is done".to_owned(),
                            streaming: false,
                        },
                    },
                    Delta::TurnFinished {
                        turn_id: "a-new".to_owned(),
                        meta: TurnMeta {
                            model: "new-model".to_owned(),
                            ..Default::default()
                        },
                    },
                ],
            })
            .expect("the lane channel is open");
        });
        vc.run_until_parked();
        vc.update(|_, cx| {
            let view = view.read(cx);
            let texts: Vec<String> = view
                .rt(cx).session()
                .map(|session| {
                    session
                        .turns
                        .iter()
                        .flat_map(|turn| turn.blocks())
                        .filter_map(|block| match block {
                            Block::Text { text, .. } => Some(text.clone()),
                            _ => None,
                        })
                        .collect()
                })
                .unwrap_or_default();
            assert_eq!(
                texts,
                ["The header is restored", "The footer is done"],
                "history first, the new turn appended after it: {texts:?}"
            );
            assert_eq!(
                view.rt(cx).model().as_ref(),
                "new-model",
                "the chip follows the latest finished turn"
            );
        });
    }

    /// Q2: a turn report naming an internal Haiku sub-call never claims
    /// the chip. The person picked Opus; the finished turn's
    /// meta carries the sub-call's raw Haiku id (what `modelUsage` used
    /// to decode to) — the chip still reads the pick, and history keeps
    /// nothing of Haiku.
    #[gpui::test]
    fn a_haiku_subcall_report_never_claims_the_chip(cx: &mut gpui::TestAppContext) {
        use aui_protocol::{Delta, Turn, TurnMeta};

        let _sandbox = crate::providers::TestEnvSandbox::enter("lane-subcall-chip");
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (adapter, _handle) = RecordingProvider::new();
        let (view, tx) = open_recording_view(vc, "s-1", "claude-code", adapter);
        vc.update(|_, cx| {
            view.update(cx, |view, cx| {
                view.runtime().as_mut(cx).picks.pending_model = Some("opus".to_owned());
            });
        });
        vc.update(|_, _| {
            tx.unbounded_send(provider::ProviderEvent::Deltas {
                session_id: Some("s-1".to_owned()),
                deltas: vec![
                    Delta::TurnStarted {
                        turn: Turn::Assistant {
                            id: "a-1".to_owned(),
                            blocks: Vec::new(),
                            meta: TurnMeta::default(),
                            timestamp: None,
                        },
                    },
                    Delta::TurnFinished {
                        turn_id: "a-1".to_owned(),
                        meta: TurnMeta {
                            model: "claude-haiku-4-5-20251001".to_owned(),
                            ..Default::default()
                        },
                    },
                ],
            })
            .expect("the lane channel is open");
        });
        vc.run_until_parked();
        vc.update(|_, cx| {
            let view = view.read(cx);
            assert_eq!(view.rt(cx).model().as_ref(), "Opus", "the chip still reads the pick");
            assert!(
                view.rt(cx).picks.history_model.is_none(),
                "history keeps nothing of the sub-call, drew {:?}",
                view.rt(cx).picks.history_model
            );
        });
    }

    /// Q2b: a Sonnet fallback under a picked Opus updates history as
    /// before Q2 — only a Haiku report is ever dropped. The chip still
    /// reads the live pick while it stands; history carries the model
    /// that answered.
    #[gpui::test]
    fn lane_sonnet_fallback_report_updates_history(cx: &mut gpui::TestAppContext) {
        use aui_protocol::{Delta, Turn, TurnMeta};

        let _sandbox = crate::providers::TestEnvSandbox::enter("lane-fallback-history");
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (adapter, _handle) = RecordingProvider::new();
        let (view, tx) = open_recording_view(vc, "s-1", "claude-code", adapter);
        vc.update(|_, cx| {
            view.update(cx, |view, cx| {
                view.runtime().as_mut(cx).picks.pending_model = Some("opus".to_owned());
            });
        });
        vc.update(|_, _| {
            tx.unbounded_send(provider::ProviderEvent::Deltas {
                session_id: Some("s-1".to_owned()),
                deltas: vec![
                    Delta::TurnStarted {
                        turn: Turn::Assistant {
                            id: "a-1".to_owned(),
                            blocks: Vec::new(),
                            meta: TurnMeta::default(),
                            timestamp: None,
                        },
                    },
                    Delta::TurnFinished {
                        turn_id: "a-1".to_owned(),
                        meta: TurnMeta {
                            model: "claude-sonnet-4-5-20250822".to_owned(),
                            ..Default::default()
                        },
                    },
                ],
            })
            .expect("the lane channel is open");
        });
        vc.run_until_parked();
        vc.update(|_, cx| {
            let view = view.read(cx);
            assert_eq!(
                view.rt(cx).picks.history_model.as_deref(),
                Some("claude-sonnet-4-5-20250822"),
                "a fallback report updates history, drew {:?}",
                view.rt(cx).picks.history_model
            );
            assert_eq!(
                view.rt(cx).model().as_ref(),
                "Opus",
                "the chip still reads the live pick while it stands"
            );
        });
    }

    /// Q2b: a Haiku pick's own Haiku report is the session's own — the
    /// guard drops a Haiku report only when the pick is not Haiku.
    #[gpui::test]
    fn lane_haiku_pick_accepts_its_haiku_report(cx: &mut gpui::TestAppContext) {
        use aui_protocol::{Delta, Turn, TurnMeta};

        let _sandbox = crate::providers::TestEnvSandbox::enter("lane-haiku-pick");
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (adapter, _handle) = RecordingProvider::new();
        let (view, tx) = open_recording_view(vc, "s-1", "claude-code", adapter);
        vc.update(|_, cx| {
            view.update(cx, |view, cx| {
                view.runtime().as_mut(cx).picks.pending_model = Some("haiku".to_owned());
            });
        });
        vc.update(|_, _| {
            tx.unbounded_send(provider::ProviderEvent::Deltas {
                session_id: Some("s-1".to_owned()),
                deltas: vec![
                    Delta::TurnStarted {
                        turn: Turn::Assistant {
                            id: "a-1".to_owned(),
                            blocks: Vec::new(),
                            meta: TurnMeta::default(),
                            timestamp: None,
                        },
                    },
                    Delta::TurnFinished {
                        turn_id: "a-1".to_owned(),
                        meta: TurnMeta {
                            model: "claude-haiku-4-5-20251001".to_owned(),
                            ..Default::default()
                        },
                    },
                ],
            })
            .expect("the lane channel is open");
        });
        vc.run_until_parked();
        vc.update(|_, cx| {
            let view = view.read(cx);
            assert_eq!(
                view.rt(cx).picks.history_model.as_deref(),
                Some("claude-haiku-4-5-20251001"),
                "a Haiku pick's Haiku report is its own, drew {:?}",
                view.rt(cx).picks.history_model
            );
            assert_eq!(view.rt(cx).model().as_ref(), "Haiku", "the chip reads the Haiku pick");
        });
    }

    /// W4: compact and fork travel as their commands — compact with no cut,
    /// fork through the newest completed turn — and the fork's ack raises
    /// the event that opens the new lane view.
    #[gpui::test]
    fn compact_and_fork_travel_as_their_commands(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (adapter, handle) = RecordingProvider::new();
        let (view, tx) = open_recording_view(vc, "s-1", "muse", adapter);
        // One finished turn for the fork to name.
        vc.update(|_, _| {
            tx.unbounded_send(provider::ProviderEvent::Deltas {
                session_id: Some("s-1".to_owned()),
                deltas: vec![
                    aui_protocol::Delta::TurnStarted {
                        turn: aui_protocol::Turn::Assistant {
                            id: "a-7".to_owned(),
                            blocks: Vec::new(),
                            meta: aui_protocol::TurnMeta::default(),
                            timestamp: None,
                        },
                    },
                    aui_protocol::Delta::TurnFinished {
                        turn_id: "a-7".to_owned(),
                        meta: aui_protocol::TurnMeta::default(),
                    },
                ],
            })
            .expect("the lane channel is open");
        });
        vc.run_until_parked();
        vc.update(|_, cx| view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.compact(cx))));
        vc.run_until_parked();
        let compacts = handle.commands_of("compact-session");
        assert_eq!(compacts.len(), 1, "one CompactSession leaves the lane, drew {compacts:?}");
        // The fork's ack opens the new view: watch for its event.
        let seen = std::rc::Rc::new(std::cell::RefCell::new(Vec::<String>::new()));
        vc.update(|_, cx| {
            let seen = seen.clone();
            let sub = cx.subscribe(&view.read(cx).runtime().clone(), move |_, event: &super::super::SessionEvent, _| {
                if let super::super::SessionEvent::ForkedOnProvider { session_id, provider, .. } = event {
                    assert_eq!(*provider, crate::providers::ProviderId::Muse, "the fork stays on its lane");
                    seen.borrow_mut().push(session_id.clone());
                }
            });
            std::mem::forget(sub);
        });
        vc.update(|_, cx| view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.fork(None, cx))));
        vc.run_until_parked();
        let forks = handle.commands_of("fork-session");
        assert_eq!(forks.len(), 1, "one ForkSession leaves the lane, drew {forks:?}");
        match &forks[0] {
            provider::Command::ForkSession { through_turn, .. } => {
                assert_eq!(through_turn.as_deref(), Some("a-7"), "through the newest completed turn");
            }
            other => panic!("a fork must travel as ForkSession, travelled as {other:?}"),
        }
        assert_eq!(
            seen.borrow().as_slice(),
            ["s-fork"],
            "the fork's ack raises the open-the-lane event"
        );
    }

    /// W4: a refused compact banners its reason. The scripted provider
    /// answers `CompactSession` as `Unavailable`, so the seam refuses
    /// before any adapter code runs — surfaced, never swallowed. (On
    /// Claude Code the same banner carries the no-compact-now reason.)
    #[gpui::test]
    fn a_refused_compact_banners_its_reason(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (view, _tx) = open_lane_view(vc, "s-1");
        vc.run_until_parked();
        vc.update(|_, cx| view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.compact(cx))));
        vc.run_until_parked();
        vc.update(|_, cx| {
            assert!(
                view.read(cx).rt(cx).banner_text().is_some_and(|banner| !banner.is_empty()),
                "the refusal's reason reaches the banner, drew {:?}",
                view.read(cx).rt(cx).banner_text()
            );
        });
    }

    /// W4: the approval-mode pick travels as `SelectApprovalMode` with the
    /// provider's own closed mode set.
    #[gpui::test]
    fn an_approval_mode_pick_travels_as_select_approval_mode(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (adapter, handle) = RecordingProvider::new();
        let (view, _tx) = open_recording_view(vc, "s-1", "codex", adapter);
        vc.update(|_, cx| {
            view.update(cx, |view, cx| view.pick_mode(aui_protocol::PermissionMode::AllowAll, cx))
        });
        vc.run_until_parked();
        let modes: Vec<_> = handle
            .received()
            .into_iter()
            .filter(|c| matches!(c, provider::Command::SelectApprovalMode { .. }))
            .collect();
        assert_eq!(modes.len(), 1, "one SelectApprovalMode leaves the lane, drew {modes:?}");
        match &modes[0] {
            provider::Command::SelectApprovalMode { mode, .. } => {
                assert_eq!(*mode, aui_protocol::PermissionMode::AllowAll, "the provider's own mode, mapped one-to-one");
            }
            other => panic!("a mode pick must travel as SelectApprovalMode, travelled as {other:?}"),
        }
    }

    /// docs/82 5.5: a Claude Code or Codex turn that fails leaves its
    /// error card — the fold's `Block::Error` — and the card offers Retry:
    /// the sent words are kept under the provider's own turn id, so Retry
    /// resends them as a new turn.
    #[gpui::test]
    fn a_failed_provider_turn_offers_retry_on_its_card(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        for provider_id in ["claude-code", "codex"] {
            let vc = cx.add_empty_window();
            let (adapter, handle) = RecordingProvider::new();
            let (view, tx) = open_recording_view(vc, "s-1", provider_id, adapter);
            vc.run_until_parked();
            vc.update(|_, cx| view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.send_text("hello".to_owned(), cx))));
            vc.run_until_parked();
            drain_recording(&view, &tx, vc);
            let turn_id = vc.update(|_, cx| {
                view.read(cx).rt(cx).running.as_ref().map(|running| running.turn_id.clone()).expect("the turn runs")
            });
            tx.unbounded_send(provider::ProviderEvent::Deltas {
                session_id: Some("s-1".into()),
                deltas: vec![
                    aui_protocol::Delta::BlockAdded {
                        turn_id: turn_id.clone(),
                        block: aui_protocol::Block::Error {
                            title: "Rate limit reached".into(),
                            detail: "429".into(),
                            retryable: true,
                        },
                    },
                    aui_protocol::Delta::TurnFinished { turn_id: turn_id.clone(), meta: aui_protocol::TurnMeta::default() },
                ],
            })
            .expect("lane open");
            tx.unbounded_send(provider::ProviderEvent::TurnSettled {
                session_id: "s-1".into(),
                turn_id: turn_id.clone(),
                outcome: provider::facts::TurnOutcome::Failed { message: Some("429".into()), signed_out: false },
            })
            .expect("lane open");
            vc.run_until_parked();
            vc.update(|_, cx| {
                assert!(view.read(cx).rt(cx).retryable_turns().contains(&turn_id), "{provider_id}: the card offers Retry");
            });
            vc.update(|_, cx| view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.retry_turn(turn_id.clone(), cx))));
            vc.run_until_parked();
            let sent: Vec<String> = handle
                .received()
                .into_iter()
                .filter_map(|command| match command {
                    provider::Command::SubmitInput { display_text, .. } => display_text,
                    _ => None,
                })
                .collect();
            assert_eq!(sent, ["hello", "hello"], "{provider_id}: Retry resends the failed turn's words");
        }
    }

    /// docs/82 5.5, rule 13 ratchet: for every registered provider, every
    /// control the composer and the session header offer is one its own
    /// declaration supports — capabilities `Native`/`Emulated`, its plan
    /// mode, its traits, its modes. A control that would be refused is
    /// absent, never shown-then-refused. The oracle reads the registry
    /// directly, apart from the predicates the UI uses, so a gate the UI
    /// drops (or a provider whose table changes) fails here.
    #[gpui::test]
    fn every_offered_composer_control_is_supported_by_its_provider(cx: &mut gpui::TestAppContext) {
        use crate::overlays::Command;
        use provider::{Capability as C, PlanMode, ProviderTrait as T};
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let supported = |id: ProviderId, capability: C| crate::providers::capability_state(id, capability).allows_attempt();
        for id in ProviderId::all() {
            let descriptor = id.descriptor();
            // The `/` menu: each offered command is one the provider runs.
            for command in Command::ALL {
                if !command.offered_on(id) {
                    continue;
                }
                let backed = match command {
                    Command::Compact => supported(id, C::CompactSession),
                    Command::Fork => supported(id, C::ForkSession),
                    Command::Plan => descriptor.plan != PlanMode::None,
                    // The Skills page is the window's, not the session's: the
                    // menus gate it on a provider being set up
                    // (`skills_page::skills_offered`).
                    Command::Skills => true,
                    Command::Logout => descriptor.has(T::AccountOnConnection),
                    Command::Mode => supported(id, C::SessionConfig) && !descriptor.modes.is_empty(),
                    Command::Model | Command::Effort => supported(id, C::ModelCatalog),
                    _ => true,
                };
                assert!(backed, "{}: `{}` is offered but not supported", id.as_str(), command.slash());
            }
            // The composer's always-shown controls: send, Stop and the mode
            // picker stand on every provider, so every provider runs them.
            for capability in [C::SubmitTurn, C::TurnControl, C::SessionConfig] {
                assert!(supported(id, capability), "{}: {capability:?} backs an always-shown control", id.as_str());
            }
            // The view's own gates, on a live lane of this provider.
            let vc = cx.add_empty_window();
            let (adapter, _handle) = RecordingProvider::new();
            let (view, _tx) = open_recording_view(vc, "s-1", id.as_str(), adapter);
            vc.update(|_, cx| {
                let rt = view.read(cx).rt(cx);
                assert_eq!(rt.modes().len(), descriptor.modes.len(), "{}: the picker lists exactly its modes", id.as_str());
                assert_eq!(rt.plan_support(), descriptor.plan, "{}: the Plan toggle is its own plan mode", id.as_str());
                assert_eq!(
                    rt.offers(C::ImageInput),
                    supported(id, C::ImageInput),
                    "{}: photos are offered exactly where images are taken",
                    id.as_str()
                );
                assert_eq!(rt.offers(C::ForkSession), supported(id, C::ForkSession), "{}: header Fork", id.as_str());
                assert_eq!(rt.steer_gate().is_none(), supported(id, C::SteerTurn), "{}: steer", id.as_str());
                assert_eq!(rt.turn_gate().is_none(), supported(id, C::TurnControl), "{}: Stop", id.as_str());
                let (commands, _) = view.read(cx).command_rows("", cx);
                assert!(commands.iter().all(|command| command.offered_on(id)), "{}: the menu lists only offered commands", id.as_str());
            });
        }
    }

    /// docs/85 12.5: the suggestion's yes appends the note, under its
    /// title, to the repo's AGENTS.md — a plain edit, nothing committed;
    /// "Not now" writes nothing.
    #[gpui::test]
    fn the_agents_md_suggestion_appends_the_note_on_yes_only(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let repo = std::env::temp_dir().join(format!("baaz-agents-md-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&repo);
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        let dir = baaz_core::memory::project_dir(&repo);
        let note = baaz_core::memory::Note { title: "GB postcode rule".into(), description: "d".into(), kind: "project".into(), body: "Never strip spaces.".into() };
        let path = baaz_core::memory::save(&dir, &note).unwrap();
        let vc = cx.add_empty_window();
        let (adapter, _handle) = RecordingProvider::new();
        let (view, _tx) = open_recording_view(vc, "s-1", "codex", adapter);
        let rt = vc.update(|_, cx| view.read(cx).runtime().clone());
        vc.update(|_, cx| rt.update(cx, |rt, cx| {
            rt.suggest_agents_md("GB postcode rule", path.clone(), repo.clone(), cx);
            rt.dismiss_banner(cx);
        }));
        assert!(!repo.join("AGENTS.md").exists(), "Not now writes nothing");
        vc.update(|_, cx| rt.update(cx, |rt, cx| {
            rt.suggest_agents_md("GB postcode rule", path.clone(), repo.clone(), cx);
            assert!(rt.banner_text().is_some_and(|text| text.contains("Add it to AGENTS.md?")));
            rt.run_banner_action(cx);
        }));
        assert_eq!(std::fs::read_to_string(repo.join("AGENTS.md")).unwrap(), "\n## GB postcode rule\n\nNever strip spaces.\n");
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&repo);
    }

    /// docs/85 12.3: the project's memory index rides the first message
    /// of a Codex session as a Baaz notice, once; Claude Code loads
    /// MEMORY.md itself and never gets it from Baaz.
    #[gpui::test]
    fn the_memory_index_rides_the_first_message_once_where_the_provider_needs_it(cx: &mut gpui::TestAppContext) {
        // The session's mark lives under the state dir, which other tests
        // repoint while they run: without the lock the second message read
        // a fresh dir with no mark and the index rode again.
        let state = hermetic_state("memory-index-once");
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        // Its own folder: a note saved under `/tmp/w3-lane` would ride the
        // first message of every concurrent lane test on a provider that
        // needs the index (the Muse tail test read it).
        let workspace = "/tmp/w3-lane-memory-index";
        let dir = baaz_core::memory::project_dir(std::path::Path::new(workspace));
        let note = baaz_core::memory::Note { title: "Release day".into(), description: "When releases go out".into(), kind: "project".into(), body: "Thursdays.".into() };
        baaz_core::memory::save(&dir, &note).expect("saved in the test's redirected folder");
        let words = |handle: &RecordingHandle| -> Vec<String> {
            handle.received().into_iter().filter_map(|command| match command {
                provider::Command::SubmitInput { parts, .. } => Some(parts.iter().filter_map(|part| match part {
                    provider::SubmissionPart::Text(text) => Some(text.clone()),
                    _ => None,
                }).collect::<String>()),
                _ => None,
            }).collect()
        };
        for (provider, gets_it) in [("codex", true), ("claude-code", false)] {
            // docs/90 6.5: the memory mark is per session id, and `s-1` is
            // every lane test's (in this same folder): an id of its own.
            let id = format!("s-memory-index-{provider}");
            baaz_core::memory::forget_marks(&crate::store::support_dir(), std::slice::from_ref(&id));
            let vc = cx.add_empty_window();
            let (adapter, handle) = RecordingProvider::new();
            let (view, tx) = open_recording_view_in(vc, &id, provider, adapter, workspace);
            for text in ["first", "second"] {
                vc.update(|_, cx| view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.send_text(text.to_owned(), cx))));
                vc.run_until_parked();
                drain_recording(&view, &tx, vc);
                // docs/90 7.3: a message while a turn runs steers or waits;
                // the second message here is the next turn's, so the first
                // ends before it.
                if let Some(turn_id) = vc.update(|_, cx| view.read(cx).rt(cx).running.as_ref().map(|r| r.turn_id.clone())) {
                    tx.unbounded_send(provider::ProviderEvent::TurnSettled {
                        session_id: id.clone(),
                        turn_id,
                        outcome: provider::facts::TurnOutcome::Completed,
                    })
                    .expect("open");
                    vc.run_until_parked();
                }
            }
            let sent = words(&handle);
            assert_eq!(sent.len(), 2, "{provider}: {sent:?}");
            assert_eq!(sent[0].contains("[Release day](release-day.md)"), gets_it, "{provider} first: {}", sent[0]);
            assert!(!sent[1].contains("Release day"), "{provider}: once, never again");
        }
        let _ = std::fs::remove_dir_all(&dir);
        restore_state(state);
    }

    /// docs/85 12.1: automatic compaction on a long, idle Claude Code
    /// session on a subscription — once, at the decision's moment, with a
    /// focus line; never after a key in the composer; and a topic switch
    /// above the threshold compacts before the message goes.
    #[gpui::test]
    fn automatic_compaction_runs_once_at_its_moment_and_never_while_typing(cx: &mut gpui::TestAppContext) {
        use baaz_core::billing::{self, BillingMode};
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (adapter, handle) = RecordingProvider::new();
        let (view, _tx) = open_recording_view(vc, "s-1", "claude-code", adapter);
        let id = vc.update(|_, cx| view.read(cx).rt(cx).provider_kind());
        billing::reset();
        billing::report(id, Some(BillingMode::Subscription));
        let long = provider::facts::ContextReading::measured(412_000, Some(1_000_000));
        let rt = vc.update(|_, cx| view.read(cx).runtime().clone());
        vc.update(|_, cx| rt.update(cx, |rt, _| rt.probe.fake_context = Some(long.clone())));
        let compacts = || handle.received().into_iter().filter_map(|command| match command {
            provider::Command::CompactSession { focus, .. } => Some(focus),
            _ => None,
        }).collect::<Vec<_>>();

        // 30 minutes idle: not yet. 58 minutes: now, once.
        vc.update(|_, cx| rt.update(cx, |rt, cx| rt.step_auto_compact("1800", cx).unwrap()));
        vc.run_until_parked();
        assert!(compacts().is_empty(), "not before the cache's last two minutes");
        vc.update(|_, cx| rt.update(cx, |rt, cx| rt.step_auto_compact("3480", cx).unwrap()));
        vc.run_until_parked();
        let sent = compacts();
        assert_eq!(sent.len(), 1, "one compaction");
        assert!(sent[0].as_deref().is_some_and(|focus| focus.starts_with("Keep every instruction the user gave, word for word.")), "{sent:?}");
        vc.update(|_, cx| rt.update(cx, |rt, cx| rt.step_auto_compact("3500", cx).unwrap()));
        vc.run_until_parked();
        assert_eq!(compacts().len(), 1, "once per idle stretch");

        // A new stretch where the person typed: never.
        vc.update(|_, cx| rt.update(cx, |rt, cx| {
            rt.auto_compact = Default::default();
            rt.auto_compact_typed();
            rt.step_auto_compact("3480", cx).unwrap();
        }));
        vc.run_until_parked();
        assert_eq!(compacts().len(), 1, "a key in the composer cancels it");

        // Per-token billing (a 5-minute cache): left to the vendor.
        vc.update(|_, cx| rt.update(cx, |rt, cx| {
            rt.auto_compact = Default::default();
            billing::report(id, Some(BillingMode::PerToken));
            rt.step_auto_compact("3480", cx).unwrap();
        }));
        vc.run_until_parked();
        assert_eq!(compacts().len(), 1, "no timer on a 5-minute cache");

        // The topic switch: NEW compacts first, then the message goes.
        billing::report(id, Some(BillingMode::Subscription));
        billing::note_sent(id);
        baaz_core::utility::set_test_completer(|_, _| Ok("NEW".to_owned()));
        vc.update(|_, cx| rt.update(cx, |rt, cx| rt.send_text("Now write the release notes".to_owned(), cx)));
        vc.run_until_parked();
        assert_eq!(compacts().len(), 2, "a new topic above the threshold compacts first");
        assert_eq!(handle.commands_of("submit-input").len(), 1, "and the message still goes");
        // SAME: the message goes as it is.
        baaz_core::utility::set_test_completer(|_, _| Ok("SAME".to_owned()));
        vc.update(|_, cx| rt.update(cx, |rt, cx| { rt.running = None; rt.submitting = false; rt.send_text("And the changelog".to_owned(), cx) }));
        vc.run_until_parked();
        assert_eq!(compacts().len(), 2, "the same topic sends as it is");
        assert_eq!(handle.commands_of("submit-input").len(), 2);
        billing::reset();
    }

    /// docs/82 5.5: a typed escape the provider cannot run is not
    /// intercepted and refused — `/name` where the provider has no such
    /// command goes to the agent as the person's words, never a "Not
    /// available" banner. (`!` is a shell line on every provider since
    /// docs/90 10.4: `tests::shell_line`.) docs/85 10.4: `/compact` typed in
    /// the composer compacts on Claude Code and Codex — one
    /// `CompactSession`, no words sent.
    #[gpui::test]
    fn typed_escapes_a_provider_cannot_run_go_to_the_agent_as_words(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        for provider in ["claude-code", "codex"] {
            let vc = cx.add_empty_window();
            let (adapter, handle) = RecordingProvider::new();
            let (view, tx) = open_recording_view(vc, "s-1", provider, adapter);
            for typed in ["/frobnicate now", "/compact"] {
                vc.update(|window, cx| view.update(cx, |view, cx| view.dispatch_text(typed.to_owned(), window, cx)));
                vc.run_until_parked();
                drain_recording(&view, &tx, vc);
            }
            let sent: Vec<String> = handle
                .received()
                .into_iter()
                .filter_map(|command| match command {
                    provider::Command::SubmitInput { display_text, .. } => display_text,
                    _ => None,
                })
                .collect();
            assert_eq!(sent, ["/frobnicate now"], "{provider}");
            assert!(handle.commands_of("run-shell").is_empty(), "{provider}");
            assert_eq!(handle.commands_of("compact-session").len(), 1, "{provider}: /compact compacts");
            vc.update(|_, cx| assert_eq!(view.read(cx).rt(cx).banner_text(), None, "{provider}: nothing refused"));
        }
    }

    /// docs/82 5.5 (docs/81 F H): the `/` menu's skills come from the
    /// session's own provider — the managed catalog on Muse, what Claude
    /// Code's `init` listed on Claude Code, none on Codex — never Muse's
    /// list on another provider; `/skills` (the managed page) is offered
    /// on every provider while the provider that manages skills is set up,
    /// and on none while it is not (docs/82 8.9, rule 13).
    #[gpui::test]
    fn the_slash_menu_lists_the_session_providers_own_skills(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let muse_skill = crate::skills::Skill { id: "user:muse-only".into(), name: "muse-only".into(), ..Default::default() };
        for (provider_id, listed, expect) in [
            ("meta", Vec::new(), vec!["muse-only"]),
            ("claude-code", vec!["code-review", "simplify"], vec!["code-review", "simplify"]),
            ("codex", Vec::new(), Vec::new()),
        ] {
            let vc = cx.add_empty_window();
            let (adapter, _handle) = RecordingProvider::new();
            let (view, tx) = open_recording_view(vc, "s-1", provider_id, adapter);
            // Muse's catalog is cached for this folder on every lane.
            vc.update(|_, cx| {
                let overlays = view.read(cx).overlays.clone();
                let skills = vec![muse_skill.clone()];
                overlays.update(cx, |overlays, cx| overlays.set_skills("/tmp/w3-lane".into(), skills, cx));
            });
            if !listed.is_empty() {
                tx.unbounded_send(provider::ProviderEvent::SkillsListed {
                    session_id: "s-1".into(),
                    skills: listed
                        .iter()
                        .map(|name| provider::facts::ProviderSkill { name: (*name).to_owned(), description: None })
                        .collect(),
                })
                .expect("lane open");
            }
            vc.run_until_parked();
            vc.update(|_, cx| {
                let (commands, skills) = view.read(cx).command_rows("", cx);
                let names: Vec<&str> = skills.iter().map(|skill| skill.name.as_str()).collect();
                assert_eq!(names, expect, "{provider_id}: the session provider's own skills");
                assert!(
                    !commands.contains(&crate::overlays::Command::Skills),
                    "{provider_id}: no /skills while the Skills page is not set up"
                );
            });
            vc.update(|_, cx| {
                let mut set_up = crate::provider_status::ProviderStatus::checking(ProviderId::Muse);
                set_up.installed = crate::provider_status::Installed::Yes { version: "1.4.13".into(), path: "/x/muse".into() };
                crate::skills_page::note_statuses(&[set_up], cx);
                let (commands, _) = view.read(cx).command_rows("", cx);
                assert!(commands.contains(&crate::overlays::Command::Skills), "{provider_id}: /skills once it is set up");
                crate::skills_page::note_statuses(&[], cx);
            });
        }
    }

    /// docs/82 5.5: one Plan toggle turns on each provider's own plan mode.
    /// Muse's is a skill (the Read-only switch, the `/plan ` prefix on the
    /// send); Claude Code's is native (`SetPlanMode`, no mode switch, the
    /// words go as typed); Codex has none, so the toggle is absent: `/plan`
    /// is not offered and a toggle press sends nothing.
    #[gpui::test]
    fn the_plan_toggle_turns_on_each_providers_own_plan_mode(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        for (provider_id, expect) in [("meta", provider::PlanMode::Skill), ("claude-code", provider::PlanMode::Native), ("codex", provider::PlanMode::None)] {
            let vc = cx.add_empty_window();
            let (adapter, handle) = RecordingProvider::new();
            let (view, _tx) = open_recording_view(vc, "s-1", provider_id, adapter);
            vc.run_until_parked();
            vc.update(|_, cx| {
                assert_eq!(view.read(cx).rt(cx).plan_support(), expect, "{provider_id}");
                let kind = view.read(cx).rt(cx).provider_kind();
                assert_eq!(
                    crate::overlays::Command::Plan.offered_on(kind),
                    expect != provider::PlanMode::None,
                    "{provider_id}: `/plan` is offered only where a plan mode exists"
                );
            });
            vc.update(|_, cx| view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.set_plan(true, cx))));
            vc.run_until_parked();
            let sent = handle.received();
            let modes: Vec<_> = sent.iter().filter_map(|c| match c {
                provider::Command::SelectApprovalMode { mode, .. } => Some(*mode),
                _ => None,
            }).collect();
            let plans: Vec<_> = sent.iter().filter_map(|c| match c {
                provider::Command::SetPlanMode { on, .. } => Some(*on),
                _ => None,
            }).collect();
            match expect {
                provider::PlanMode::Skill => {
                    assert_eq!(modes, [aui_protocol::PermissionMode::DenyUnmatched], "the skill holds Read-only");
                    assert!(plans.is_empty());
                }
                provider::PlanMode::Native => {
                    assert_eq!(plans, [true], "the provider's own plan mode");
                    assert!(modes.is_empty(), "no Read-only stand-in");
                }
                provider::PlanMode::None => {
                    assert!(modes.is_empty() && plans.is_empty(), "the absent toggle sends nothing: {sent:?}");
                }
            }
            vc.update(|_, cx| {
                assert_eq!(view.read(cx).rt(cx).plan_mode(), expect != provider::PlanMode::None, "{provider_id}: the pill");
            });
            if expect == provider::PlanMode::Native {
                // The provider reports leaving its plan mode (its plan was
                // approved): the pill follows.
                _tx.unbounded_send(provider::ProviderEvent::PlanModeChanged { session_id: "s-1".into(), on: false })
                    .expect("lane open");
                vc.run_until_parked();
                vc.update(|_, cx| assert!(!view.read(cx).rt(cx).plan_mode(), "the pill follows the provider"));
            }
        }
    }

    /// The chip shows the mode the adapter reports, not the seam's
    /// default: a Claude child the CLI runs in `default` reads as Ask,
    /// and another session's report changes nothing here.
    #[gpui::test]
    fn the_chip_follows_the_adapters_mode_report(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (view, tx) = open_lane_view(vc, "s-1");
        vc.run_until_parked();
        tx.unbounded_send(provider::ProviderEvent::ApprovalModeChanged {
            session_id: "s-1".into(),
            mode: aui_protocol::PermissionMode::PromptUnmatched,
        })
        .expect("lane open");
        tx.unbounded_send(provider::ProviderEvent::ApprovalModeChanged {
            session_id: "s-other".into(),
            mode: aui_protocol::PermissionMode::AllowAll,
        })
        .expect("lane open");
        vc.run_until_parked();
        vc.update(|_, cx| {
            assert_eq!(view.read(cx).rt(cx).mode_label(), aui_protocol::PermissionMode::PromptUnmatched.label());
        });
    }

    /// Auto reported on Haiku before any catalog has answered (a launch on
    /// the project's remembered model): the lane asks for Ask at once and
    /// the chip reads it, and Auto cannot be picked back on Haiku.
    #[gpui::test]
    fn auto_reported_on_haiku_falls_back_to_ask_without_a_catalog(cx: &mut gpui::TestAppContext) {
        use aui_protocol::PermissionMode;
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (adapter, handle) = RecordingProvider::with_catalog(Vec::new());
        let (view, tx) = open_recording_view(vc, "s-1", "claude-code", adapter);
        let asked = |handle: &RecordingHandle| -> Vec<PermissionMode> {
            handle
                .received()
                .into_iter()
                .filter_map(|c| match c {
                    provider::Command::SelectApprovalMode { mode, .. } => Some(mode),
                    _ => None,
                })
                .collect()
        };
        vc.update(|_, cx| view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.set_model("haiku", cx))));
        vc.run_until_parked();
        let before = asked(&handle).len();
        tx.unbounded_send(provider::ProviderEvent::ApprovalModeChanged {
            session_id: "s-1".into(),
            mode: PermissionMode::OnRequest,
        })
        .expect("lane open");
        vc.run_until_parked();
        vc.update(|_, cx| {
            let view = view.read(cx);
            assert_eq!(view.rt(cx).mode_label(), "Ask");
            assert_eq!(
                view.rt(cx).banner_text(),
                Some("Auto is not available for Haiku; Claude Code will ask before acting.")
            );
            assert_eq!(
                view.rt(cx).mode_unavailable(PermissionMode::OnRequest).as_deref(),
                Some("Not available for Haiku")
            );
        });
        let asked = asked(&handle);
        assert_eq!(asked.len(), before + 1, "the report itself asks for Ask: {asked:?}");
        assert!(asked.iter().all(|mode| *mode == PermissionMode::PromptUnmatched), "{asked:?}");
    }

    /// A mode report landing while the mode menu stands open moves its
    /// check with the chip: the check never stays on a mode the chip no
    /// longer names.
    #[gpui::test]
    fn an_open_mode_menu_checks_the_reported_mode(cx: &mut gpui::TestAppContext) {
        use crate::overlays::MenuKind;
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (view, tx) = open_lane_view(vc, "s-1");
        vc.run_until_parked();
        vc.update(|_, cx| view.update(cx, |view, cx| view.toggle_picker(MenuKind::Mode, cx)));
        tx.unbounded_send(provider::ProviderEvent::ApprovalModeChanged {
            session_id: "s-1".into(),
            mode: aui_protocol::PermissionMode::AllowAll,
        })
        .expect("lane open");
        vc.run_until_parked();
        vc.update(|_, cx| {
            let view = view.read(cx);
            assert_eq!(view.rt(cx).mode_label(), "Full access");
            let selected = view.overlays.read(cx).menu().map(|menu| menu.selected);
            assert_eq!(selected, view.rt(cx).modes().iter().position(|mode| *mode == aui_protocol::PermissionMode::AllowAll));
        });
    }

    /// The effort chip reads the level the adapter says is in force (a
    /// resumed Codex thread's standing level) — and another session's
    /// report changes nothing here.
    #[gpui::test]
    fn the_effort_chip_follows_the_level_in_force(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (view, tx) = open_lane_view(vc, "s-1");
        vc.run_until_parked();
        tx.unbounded_send(provider::ProviderEvent::EffortInForce { session_id: "s-1".into(), effort: Some("high".into()) })
            .expect("lane open");
        tx.unbounded_send(provider::ProviderEvent::EffortInForce { session_id: "s-other".into(), effort: Some("low".into()) })
            .expect("lane open");
        vc.run_until_parked();
        vc.update(|_, cx| {
            assert_eq!(crate::overlays::effort_label(view.read(cx).rt(cx).picks.effort), "High");
        });
    }

    /// Owner 2026-10-21: a new Claude Code session's effort menu offered
    /// only Default. The attach-time `ListModels` beat the child's
    /// `initialize` answer, folded the effort-less fallback, and nothing
    /// asked again. The adapter now says when the catalog lands; the lane
    /// asks again and the menu lists the model's levels.
    #[gpui::test]
    fn a_late_claude_catalog_brings_the_effort_levels(cx: &mut gpui::TestAppContext) {
        use crate::overlays::EffortOptions;
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (adapter, handle) = RecordingProvider::new();
        let (view, tx) = open_recording_view(vc, "s-1", "claude-code", adapter);
        let levels = |vc: &mut gpui::VisualTestContext| {
            vc.update(|_, cx| match view.read(cx).rt(cx).effort_options() {
                EffortOptions::Available(options) | EffortOptions::AvailableWithNote { options, .. } => options.len(),
                EffortOptions::Unavailable(_) => 0,
            })
        };
        assert_eq!(levels(vc), 1, "before the catalog: Default only");
        let level = |e: &str| e.to_owned();
        handle.set_catalog(vec![provider::ModelSummary { default_effort: None, effort_notes: Vec::new(),
            unavailable_modes: Vec::new(),
            id: "opus".into(),
            label: "Opus".into(),
            active: true,
            efforts: vec![level("low"), level("medium"), level("high")],
            hidden: false,
            is_default: true,
            description: None,
        }]);
        tx.unbounded_send(provider::ProviderEvent::ModelCatalogChanged { session_id: "s-other".into() }).expect("lane open");
        vc.run_until_parked();
        assert_eq!(levels(vc), 1, "another session's catalog changes nothing here");
        tx.unbounded_send(provider::ProviderEvent::ModelCatalogChanged { session_id: "s-1".into() }).expect("lane open");
        vc.run_until_parked();
        assert_eq!(levels(vc), 4, "Default + low, medium, high once the catalog lands");
    }

    /// W4: plan mode stands back down when the child refuses the switch —
    /// the pill never claims enforcement the child never took.
    #[gpui::test]
    fn plan_mode_stands_down_on_refusal(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        // A plan skill's lane (Codex has no plan mode since docs/82 5.5),
        // over a stand-in that refuses the session's settings.
        let refusing = provider::scripted::ScriptedProvider::new().refusing(provider::Capability::SessionConfig);
        let (view, _tx) = open_lane_view_on(vc, "s-1", "meta", refusing);
        vc.run_until_parked();
        vc.update(|_, cx| view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.set_plan(true, cx))));
        vc.run_until_parked();
        vc.update(|_, cx| {
            let view = view.read(cx);
            assert!(!view.rt(cx).plan_mode(), "the refused switch stands the pill back down");
            assert!(
                view.rt(cx).banner_text().is_some_and(|banner| banner == "Not available in Muse."),
                "the refusal names the provider in plain words, drew {:?}",
                view.rt(cx).banner_text()
            );
        });
    }

    /// docs/85 11.6: the one hold is not one provider's. A Codex login that
    /// went from its ChatGPT plan to an API key holds the send with the
    /// same question; "Send anyway" sends it, and the next send is not
    /// held. (The billing tier's own walk is `send_anyway_sends_the_held_back_message`.)
    #[gpui::test]
    fn the_one_hold_holds_a_codex_send_too(cx: &mut gpui::TestAppContext) {
        use baaz_core::billing::{self, BillingMode};
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (adapter, handle) = RecordingProvider::new();
        let (view, _tx) = open_recording_view(vc, "s-1", "codex", adapter);
        let id = vc.update(|_, cx| view.read(cx).rt(cx).provider_kind());
        billing::reset();
        billing::report(id, Some(BillingMode::Subscription));
        billing::note_sent(id);
        billing::report(id, Some(BillingMode::PerToken));
        vc.update(|_, cx| view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.send_text("held".to_owned(), cx))));
        vc.run_until_parked();
        assert_eq!(handle.commands_of("submit-input").len(), 0, "the changed mode holds the send");
        let question = vc.update(|_, cx| view.read(cx).rt(cx).billing_hold.clone()).expect("the hold's question");
        assert_eq!(
            question.text,
            billing::Hold::Changed { from: BillingMode::Subscription, to: BillingMode::PerToken }.question(id.label()),
            "the same question every provider asks"
        );
        vc.update(|window, cx| view.update(cx, |view, cx| {
            assert!(view.render_billing_hold(cx).is_some(), "drawn over the composer");
            view.send_anyway(window, cx);
        }));
        vc.run_until_parked();
        assert_eq!(handle.commands_of("submit-input").len(), 1, "Send anyway sends it");
        vc.update(|_, cx| view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.send_text("again".to_owned(), cx))));
        vc.run_until_parked();
        assert_eq!(handle.commands_of("submit-input").len(), 2, "per-token is expected now");
        billing::reset();
    }

    // ------------------------------------------------- W7b: one approval card

    /// One Write approval card in `state`, the way an adapter folds its
    /// ask: the path face with allow/deny choices.
    fn write_card(state: aui_protocol::ApprovalState) -> aui_protocol::Block {
        use aui_protocol::{
            ApprovalBadges, ApprovalChoice, ApprovalDecision, ApprovalScope, Block,
        };
        Block::Approval {
            id: "ap-1".to_owned(),
            tool: "Write".to_owned(),
            command: "/tmp/probe/note.txt".to_owned(),
            reason: "/tmp/probe/note.txt\nhello".to_owned(),
            cwd: "/tmp/probe".to_owned(),
            capabilities: Vec::new(),
            scope: ApprovalScope::ThisCommand,
            body_kind: aui_protocol::ApprovalBodyKind::FileWrite,
            state,
            rule: None,
            choices: vec![
                ApprovalChoice {
                    id: "accept".into(),
                    label: "Allow once".into(),
                    decision: ApprovalDecision::Once,
                    scope: ApprovalScope::ThisCommand,
                    rule_preview: None,
                    accepts_feedback: false,
                },
                ApprovalChoice {
                    id: "decline".into(),
                    label: "Deny".into(),
                    decision: ApprovalDecision::Deny,
                    scope: ApprovalScope::ThisCommand,
                    rule_preview: None,
                    accepts_feedback: false,
                },
            ],
            stages: Vec::new(),
            current_stage: None,
            badges: ApprovalBadges::default(),
            feedback: None,
            resolved_by: None,
            changes: Vec::new(),
        }
    }

    /// One pending Write approval as deltas, the way an adapter folds its
    /// ask: an open assistant turn plus the pending card.
    fn pending_write_deltas() -> Vec<aui_protocol::Delta> {
        use aui_protocol::{ApprovalState, Delta, Turn, TurnMeta};
        vec![
            Delta::TurnStarted {
                turn: Turn::Assistant {
                    id: "a-1".to_owned(),
                    blocks: Vec::new(),
                    meta: TurnMeta::default(),
                    timestamp: None,
                },
            },
            Delta::BlockAdded {
                turn_id: "a-1".to_owned(),
                block: write_card(ApprovalState::Pending),
            },
        ]
    }

    fn inline_approvals(view: &Entity<SessionView>, vc: &mut gpui::VisualTestContext) -> Vec<ApprovalState> {
        vc.update(|_, cx| {
            view.read(cx)
                .rt(cx).session()
                .map(|session| {
                    session
                        .turns
                        .iter()
                        .flat_map(|turn| turn.blocks())
                        .filter_map(|block| match block {
                            Block::Approval { state, .. } => Some(state.clone()),
                            _ => None,
                        })
                        .collect()
                })
                .unwrap_or_default()
        })
    }

    /// W7b: one ask is one surface on a provider lane. The tap parks (it
    /// routes the decision) and the fold holds the inline card — but the
    /// strip above the composer stays empty, so the ask never draws twice.
    /// Drop the lane gate and the strip fills.
    #[gpui::test]
    fn provider_lane_shows_one_approval_surface(cx: &mut gpui::TestAppContext) {
        use aui_protocol::ApprovalState;
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (adapter, _handle) = RecordingProvider::new();
        let (view, tx) = open_recording_view(vc, "s-1", "codex", adapter);
        vc.update(|_, _| {
            tx.unbounded_send(provider::ProviderEvent::Deltas {
                session_id: Some("s-1".to_owned()),
                deltas: pending_write_deltas(),
            })
            .expect("the lane channel is open");
            tx.unbounded_send(provider::ProviderEvent::ApprovalRequested {
                session_id: "s-1".to_owned(),
                approval_id: "ap-1".to_owned(),
                headline: "/tmp/probe/note.txt".to_owned(),
                options: provider::ApprovalOption::of_choices(&provider_codex::fold::codex_choices(true)),
            })
            .expect("the lane channel is open");
        });
        vc.run_until_parked();
        assert_eq!(
            inline_approvals(&view, vc),
            [ApprovalState::Pending],
            "the fold holds the one inline card"
        );
        vc.update(|_, cx| {
            // The row still stands on the waiting ask, as muse rows do.
            assert_eq!(
                view.read(cx).rt(cx).row_pending(),
                (Some("/tmp/probe/note.txt".to_owned()), None),
                "the fold's pending card feeds the needs-you row"
            );
            assert_eq!(view.read(cx).rt(cx).waiting_on_you(), Some((1, 0)));
        });
    }

    /// W7b: the inline card decides through the lane with the card's own
    /// choice id, and the press settles nothing — only the server's
    /// resolution moves the card, per the no-optimism rule.
    #[gpui::test]
    fn inline_card_decide_settles_only_on_resolution(cx: &mut gpui::TestAppContext) {
        use aui_protocol::{ApprovalState, Delta};
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (adapter, handle) = RecordingProvider::new();
        let (view, tx) = open_recording_view(vc, "s-1", "claude-code", adapter);
        vc.update(|_, _| {
            tx.unbounded_send(provider::ProviderEvent::Deltas {
                session_id: Some("s-1".to_owned()),
                deltas: pending_write_deltas(),
            })
            .expect("the lane channel is open");
        });
        vc.run_until_parked();
        vc.update(|_, cx| {
            view.update(cx, |view, cx| {
                view.runtime().clone().update(cx, |rt, cx| rt.decide("ap-1".to_owned(), "accept".to_owned(), None, cx))
            });
        });
        vc.run_until_parked();
        let decides: Vec<_> = handle
            .commands_of("decide-approval")
            .into_iter()
            .filter(|c| matches!(c, provider::Command::DecideApproval { .. }))
            .collect();
        assert_eq!(decides.len(), 1, "one DecideApproval leaves the lane, drew {decides:?}");
        match &decides[0] {
            provider::Command::DecideApproval { approval, choice, .. } => {
                assert_eq!(approval, "ap-1");
                assert_eq!(choice, "accept", "the card's own choice id travels verbatim");
            }
            other => panic!("a press must travel as DecideApproval, travelled as {other:?}"),
        }
        assert_eq!(
            inline_approvals(&view, vc),
            [ApprovalState::Pending],
            "the press settles nothing: the card waits for the server"
        );
        // The server's resolution settles the card the press never may.
        vc.update(|_, _| {
            tx.unbounded_send(provider::ProviderEvent::Deltas {
                session_id: Some("s-1".to_owned()),
                deltas: vec![Delta::BlockUpdated {
                    turn_id: "a-1".to_owned(),
                    block_index: 0,
                    block: write_card(ApprovalState::AllowedOnce { exit_code: 0, duration_ms: 0 }),
                }],
            })
            .expect("the lane channel is open");
        });
        vc.run_until_parked();
        assert!(
            inline_approvals(&view, vc)
                .iter()
                .any(|state| matches!(state, ApprovalState::AllowedOnce { .. })),
            "the resolution settles the card to allowed"
        );
    }

    /// V1: the digits decide a parked provider tap the way they decide a
    /// muse card — whenever a card is pending and the draft is empty.
    /// `card_has_keys` and `choose` only saw fold cards, so `1` on a
    /// tap-only approval did nothing. Drop either arm and the tap keeps
    /// its digits (the first assert) or swallows the press (the second).
    #[gpui::test]
    fn digits_decide_a_parked_provider_tap(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (adapter, _handle) = RecordingProvider::new();
        let (view, _tx) = open_recording_view(vc, "s-1", "codex", adapter);
        vc.update(|_, cx| {
            view.update(cx, |view, cx| {
                view.runtime().clone().update(cx, |rt, cx| rt.inject_external_approval(
                    ExternalApproval {
                        id: "ap-1".to_owned(),
                        session_id: "s-1".to_owned(),
                        provider: ProviderId::Codex,
                        options: provider::ApprovalOption::of_choices(&provider_codex::fold::codex_choices(false)),
                        headline: "echo hi-from-codex".to_owned(),
                        reason: "the model asked".to_owned(),
                        stage_token: None,
                        decision_sent: None,
                    },
                    cx,
                ));
            });
        });
        vc.update(|_, cx| {
            assert!(
                view.read(cx).card_has_keys(cx),
                "a pending tap owns the digits with an empty draft"
            );
        });
        vc.update(|window, cx| {
            view.update(cx, |view, cx| view.choose_nth(0, window, cx));
        });
        vc.update(|_, cx| {
            assert_eq!(
                view.read(cx)
                    .rt(cx).external_approvals
                    .get("ap-1")
                    .and_then(|approval| approval.decision_sent.clone()),
                Some("accept".to_owned()),
                "pressing 1 decides the tap's first choice"
            );
        });
        // A second press decides nothing twice: the decided tap is no
        // longer undecided, so the digit finds nothing and the wire sees
        // exactly one decision.
        vc.update(|window, cx| {
            view.update(cx, |view, cx| view.choose_nth(1, window, cx));
        });
        vc.update(|_, cx| {
            assert_eq!(
                view.read(cx)
                    .rt(cx).external_approvals
                    .get("ap-1")
                    .and_then(|approval| approval.decision_sent.clone()),
                Some("accept".to_owned()),
                "a second digit press sends nothing twice"
            );
        });
    }

    /// docs/90 11.2 (F-006): a fresh Claude Code start reads the same model
    /// every time — before its child's catalog lands and after it, whatever
    /// another session last ran on — and a model the person's `claude`
    /// settings name is the one it reads, both times, checked in the menu.
    #[gpui::test]
    fn every_fresh_claude_start_chips_the_same_default(cx: &mut gpui::TestAppContext) {
        let sandbox = crate::providers::TestEnvSandbox::enter("lane-default");
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let row = |id: &str, label: &str| provider::ModelSummary {
            id: id.into(),
            label: label.into(),
            is_default: id == "default",
            ..Default::default()
        };
        let rows = vec![row("default", "Default (recommended)"), row("sonnet", "Sonnet"), row("haiku", "Haiku")];
        let start = |session: &str, vc: &mut gpui::VisualTestContext| {
            let (adapter, _handle) = RecordingProvider::new();
            let (view, _tx) = open_recording_view(vc, session, "claude-code", adapter);
            vc.update(|_, cx| {
                let before = view.read(cx).rt(cx).model().to_string();
                let provider = view.read(cx).rt(cx).provider_id.clone();
                view.read(cx).runtime().clone().update(cx, |rt, cx| rt.apply_model_catalog(rows.clone(), &provider, cx));
                let rt = view.read(cx).rt(cx);
                let checked = rt.model_menu_checked().map(|row| rt.picks.models[row].model_id.clone());
                (before, rt.model().to_string(), checked, rt.model_id())
            })
        };
        let default = || "Default (recommended)".to_owned();
        for session in ["s-1", "s-2"] {
            assert_eq!(start(session, vc), (default(), default(), Some("default".to_owned()), "default".to_owned()));
            // What an earlier build kept of the last session's model.
            std::fs::write(sandbox.state_dir().join("claude-code-last-model.json"), r#"{"model":"claude-opus-5"}"#).expect("write");
        }
        sandbox.write_home_settings("haiku");
        assert_eq!(
            start("s-3", vc),
            ("Haiku".to_owned(), "Haiku".to_owned(), Some("haiku".to_owned()), "default".to_owned()),
            "the settings' model, and still nothing to send"
        );
    }

    /// V1: a session with a catalog default but no active row and no
    /// history chips the default — and its own history still wins over
    /// the default when it has one.
    #[gpui::test]
    fn a_catalog_default_chips_under_history(cx: &mut gpui::TestAppContext) {
        use crate::session::ModelCatalogEntry;
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (adapter, _handle) = RecordingProvider::new();
        let (view, _tx) = open_recording_view(vc, "s-1", "codex", adapter);
        let row = |id: &str, default: bool| ModelCatalogEntry {
            context_limit: None,
            description: None,
            display_label: format!("Codex {id}"),
            is_active: false,
            is_default: default,
            model_id: id.to_owned(),
            provider_id: "codex".to_owned(),
            ..Default::default()
        };
        vc.update(|_, cx| {
            view.update(cx, |view, cx| {
                view.runtime().as_mut(cx).picks.models = vec![row("gx-1", false), row("gx-2", true)];
            });
        });
        vc.update(|_, cx| {
            assert_eq!(
                view.read(cx).rt(cx).model_id(),
                "gx-2",
                "the catalog default chips when nothing else is known"
            );
        });
        vc.update(|_, cx| {
            view.update(cx, |view, cx| {
                view.runtime().as_mut(cx).picks.history_model = Some("gx-1".to_owned());
            });
        });
        vc.update(|_, cx| {
            assert_eq!(
                view.read(cx).rt(cx).model_id(),
                "gx-1",
                "the session's own history wins over the catalog default"
            );
        });
    }

    /// W8: a folded multi-message Claude Code turn settles the view once.
    /// The whole `edit.jsonl` fold (Write, Edit, DONE — one user bubble,
    /// one assistant turn, one finish) arrives as lane events: the
    /// transcript holds exactly one assistant turn, the view is not busy
    /// (the stop button drops, no `Working` left behind), and the meter
    /// counts the turn's totals once. Folding one turn per message held
    /// three assistant turns here and tripled the meter.
    #[gpui::test]
    fn a_folded_claude_turn_settles_the_view_with_single_totals(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (adapter, _handle) = RecordingProvider::new();
        let (view, tx) = open_recording_view(vc, "s-1", "claude-code", adapter);
        let text = std::fs::read_to_string(format!(
            "{}/../../fixtures/claude-code/edit.jsonl",
            env!("CARGO_MANIFEST_DIR")
        ))
        .expect("fixture reads");
        let mut fold = provider_claude_code::fold::ClaudeFold::new();
        let mut deltas = Vec::new();
        for line in text.lines() {
            let frame = provider_claude_code::frame::decode_line(line).expect("decodes");
            deltas.extend(fold.apply(&frame));
        }
        // The result frame's own totals, read off the raw JSON.
        let (want_in, want_out) = text
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .find(|value| {
                value.get("type").and_then(serde_json::Value::as_str) == Some("result")
            })
            .map(|value| {
                let usage = value.get("usage").cloned().unwrap_or(serde_json::Value::Null);
                let uint =
                    |key: &str| usage.get(key).and_then(serde_json::Value::as_u64).unwrap_or(0);
                (
                    uint("input_tokens")
                        + uint("cache_read_input_tokens")
                        + uint("cache_creation_input_tokens"),
                    uint("output_tokens"),
                )
            })
            .expect("the fixture carries a result frame");
        vc.update(|_, _| {
            tx.unbounded_send(provider::ProviderEvent::Deltas {
                session_id: Some("s-1".to_owned()),
                deltas,
            })
            .expect("the lane channel is open");
        });
        vc.run_until_parked();
        vc.update(|_, cx| {
            let view = view.read(cx);
            let assistants = view
                .rt(cx).session()
                .map(|session| {
                    session
                        .turns
                        .iter()
                        .filter(|turn| {
                            matches!(turn, aui_protocol::Turn::Assistant { .. })
                        })
                        .count()
                })
                .unwrap_or(0);
            assert_eq!(assistants, 1, "one user turn is one assistant turn");
            assert!(!view.rt(cx).busy(), "the result settles the running state");
            let (prompt_tokens, output_tokens, _) = view.rt(cx).turn_totals();
            assert_eq!(prompt_tokens, want_in, "prompt tokens counted once");
            assert_eq!(output_tokens, want_out, "output tokens counted once");
        });
    }

    /// The folded user turns of a lane view, as `(id, text)` pairs.
    fn user_turns(view: &Entity<SessionView>, vc: &mut gpui::VisualTestContext) -> Vec<(String, String)> {
        vc.update(|_, cx| {
            view.read(cx)
                .rt(cx).session()
                .map(|session| {
                    session
                        .turns
                        .iter()
                        .filter_map(|turn| match turn {
                            aui_protocol::Turn::User { id, text, .. } => Some((id.clone(), text.clone())),
                            _ => None,
                        })
                        .collect()
                })
                .unwrap_or_default()
        })
    }

    /// X1: the first frame after send already shows the turn. After
    /// `submit_on_provider` and the `TurnAccepted` ack — with no provider
    /// event delivered yet — the view holds exactly one user turn with
    /// the submitted text and stays busy, so the hero is gone and the
    /// status row reads Working from the moment of send.
    #[gpui::test]
    fn submit_folds_the_user_bubble_and_stays_busy_before_first_event(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (adapter, _handle) = RecordingProvider::new();
        let (view, _tx) = open_recording_view(vc, "s-1", "codex", adapter);
        vc.update(|_, cx| view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.send_text("hello there".to_owned(), cx))));
        vc.run_until_parked();
        // Deliberately no `drain_recording`: the ack is in, no provider
        // event has reached the lane yet.
        let users = user_turns(&view, vc);
        assert_eq!(users.len(), 1, "the optimistic bubble folds on send, drew {users:?}");
        assert_eq!(users[0].1, "hello there", "the bubble shows what was typed");
        vc.update(|_, cx| {
            assert!(view.read(cx).rt(cx).busy(), "the view works until the provider speaks");
        });
    }

    /// X1: the provider's own user turn replaces the optimistic bubble in
    /// place — never a duplicate — and the finished turn idles the view.
    #[gpui::test]
    fn echoed_user_turn_replaces_the_optimistic_bubble_and_finish_idles(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (adapter, _handle) = RecordingProvider::new();
        let (view, tx) = open_recording_view(vc, "s-1", "codex", adapter);
        vc.update(|_, cx| view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.send_text("hello there".to_owned(), cx))));
        vc.run_until_parked();
        assert_eq!(user_turns(&view, vc).len(), 1, "the optimistic bubble folds on send");
        // The double's echo (user turn plus the open assistant turn).
        drain_recording(&view, &tx, vc);
        let users = user_turns(&view, vc);
        assert_eq!(users.len(), 1, "the echo replaces the optimistic bubble, drew {users:?}");
        assert_eq!(users[0].1, "hello there", "the surviving bubble shows what was typed");
        let running = vc.update(|_, cx| {
            assert!(view.read(cx).rt(cx).busy(), "the open turn works");
            view.read(cx).rt(cx).running.as_ref().map(|r| r.turn_id.clone()).expect("a running turn id")
        });
        vc.update(|_, _| {
            tx.unbounded_send(provider::ProviderEvent::Deltas {
                session_id: Some("s-1".to_owned()),
                deltas: vec![aui_protocol::Delta::TurnFinished {
                    turn_id: running,
                    meta: aui_protocol::TurnMeta::default(),
                }],
            })
            .expect("the lane channel is open");
        });
        vc.run_until_parked();
        vc.update(|_, cx| {
            assert!(!view.read(cx).rt(cx).busy(), "the finished turn drops the stop button");
        });
        assert_eq!(user_turns(&view, vc).len(), 1, "the finish keeps the one bubble");
    }

    fn replay_user(id: &str, text: &str) -> Delta {
        Delta::TurnStarted { turn: Turn::User {
            id: id.into(), text: text.into(), attachments: Vec::new(), mentions: Vec::new(), timestamp: None,
        } }
    }

    #[gpui::test]
    fn an_idle_replayed_turn_draws_its_restored_attachments(cx: &mut gpui::TestAppContext) {
        let state = hermetic_state("idle-attachment");
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let item = crate::sent::SentItem { turn_id: "user".into(), text: "see this".into(), annotations: Some(Default::default()), ..Default::default() };
        crate::sent::append("codex", "reopen", item.clone());
        let (view, _tx) = open_lane_view_as(vc, "reopen", "codex");
        let waits = vc.update(|_, cx| view.update(cx, |view, cx| {
            let start = baaz_core::db::waits_here();
            view.runtime().update(cx, |rt, cx| rt.test_provider_event(provider::ProviderEvent::Deltas {
                session_id: Some("reopen".into()), deltas: vec![replay_user("user", "see this")],
            }, cx));
            baaz_core::db::waits_here() - start
        }));
        vc.update(|_, cx| view.update(cx, |view, cx| {
            view.sync_render_cache(cx);
            view.list.follow = false;
            assert!(view.list.sent_pairs.is_empty(), "the initial frame preceded the restore");
        }));
        vc.run_until_parked();
        vc.update(|_, cx| view.update(cx, |view, cx| {
            view.sync_render_cache(cx);
            assert_eq!(view.list.sent_pairs.get("user"), Some(&item), "the idle bubble's saved annotation is drawn");
        }));
        assert_eq!(waits, 0, "first replay never waits for the database");
        restore_state(state);
    }

    #[gpui::test]
    fn a_restore_snapshot_precedes_sends_and_their_bound_ids(cx: &mut gpui::TestAppContext) {
        let state = hermetic_state("restore-bind");
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (view, _tx) = open_lane_view_as(vc, "binding", "codex");
        let rt = vc.update(|_, cx| view.read(cx).runtime().clone());
        vc.update(|_, cx| rt.update(cx, |rt, cx| {
            rt.set_annotation_draft(Default::default(), cx);
            rt.record_sent("again", "optimistic-1", cx);
        }));
        // Complete the database read, holding its foreground reply. The echo
        // now binds the optimistic id in the model and in the database.
        let executor = vc.update(|_, cx| cx.background_executor().clone());
        while executor.dispatcher().as_test().unwrap().tick(true) {}
        vc.update(|_, cx| rt.update(cx, |rt, _| rt.bind_sent_turn("optimistic-1", "user-1")));
        vc.run_until_parked();
        vc.update(|_, cx| assert_eq!(rt.read(cx).sent_items().iter().map(|item| item.turn_id.as_str()).collect::<Vec<_>>(), ["user-1"]));
        let stored = crate::sent::load("codex", "binding");
        assert_eq!(stored.iter().map(|item| item.turn_id.as_str()).collect::<Vec<_>>(), ["user-1"]);
        restore_state(state);
    }

    #[gpui::test]
    fn copied_branch_displays_correct_an_already_replayed_input(cx: &mut gpui::TestAppContext) {
        let state = hermetic_state("branch-display-order");
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        crate::db::call(crate::db::path(), |db| crate::db::turns::note_display(&db.conn, "codex", "source", "original", "expanded", "shown").unwrap());
        let (view, _tx) = open_lane_view_as(vc, "branch", "codex");
        vc.update(|_, cx| view.read(cx).runtime().clone().update(cx, |rt, cx| {
            rt.test_provider_event(provider::ProviderEvent::Deltas {
                session_id: Some("branch".into()), deltas: vec![replay_user("new-id", "expanded")],
            }, cx);
            rt.show_branch_origin(&crate::session::ForkOrigin { source: "source".into(), ..Default::default() }, cx);
        }));
        vc.run_until_parked();
        assert_eq!(user_turns(&view, vc), [("new-id".into(), "shown".into())]);
        restore_state(state);
    }

    /// A send's pictures and folded pastes are copied into the session's
    /// sent folder off the UI thread: the bubble's chips name their paths at
    /// once, and the bytes land there a moment later.
    #[gpui::test]
    fn a_send_writes_its_pictures_off_the_ui_thread(cx: &mut gpui::TestAppContext) {
        let state = hermetic_state("sent-pictures-off-ui");
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (adapter, _handle) = RecordingProvider::new();
        let (view, _tx) = open_recording_view(vc, "s-pictures", "codex", adapter);
        let paste = "a pasted line\n".repeat(32);
        // Hold the persistence queue until the send returns. This also makes
        // the immediate absence check independent of the writer's speed.
        let (release, held) = std::sync::mpsc::channel::<()>();
        crate::db::run_ordered(move || { let _ = held.recv(); });
        let sent = vc.update(|window, cx| view.update(cx, |view, cx| {
            view.runtime().update(cx, |rt, _| {
                rt.attachments.images.push(test_image());
                rt.attachments.files = vec![crate::attachments::pasted_text("file-1", &paste)];
            });
            view.set_draft("look at this".into(), window, cx);
            view.send(window, cx);
            let item = view.rt(cx).sent_items().last().cloned().expect("the send was recorded");
            let paths: Vec<std::path::PathBuf> = item.attachments.iter().map(|a| std::path::PathBuf::from(a.path.clone().expect("a chip names its file"))).collect();
            for path in &paths {
                assert!(!path.exists(), "{} was not written on the UI thread", path.display());
            }
            assert_eq!(item.attachments[0].size_bytes, Some(5), "the picture's size is known before its write");
            paths
        }));
        drop(release);
        // Quit drains the database without pumping either GPUI executor.
        crate::db::flush();
        assert!(sent.iter().all(|path| path.is_file()), "quit persisted the row before its files");
        vc.run_until_parked();
        assert_eq!(std::fs::read(&sent[0]).expect("the picture landed"), b"hello");
        assert_eq!(std::fs::read_to_string(&sent[1]).expect("the paste landed"), paste);
        baaz_core::db::flush();
        restore_state(state);
    }

    #[gpui::test]
    fn a_failed_picture_write_keeps_no_unopenable_path(cx: &mut gpui::TestAppContext) {
        let state = hermetic_state("failed-picture-write");
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (adapter, _handle) = RecordingProvider::new();
        let (view, _tx) = open_recording_view(vc, "failed-photo", "codex", adapter);
        let folder = crate::sent::folder("failed-photo");
        std::fs::create_dir_all(folder.parent().unwrap()).unwrap();
        std::fs::write(folder, "the folder cannot be created").unwrap();
        vc.update(|window, cx| view.update(cx, |view, cx| {
            view.runtime().update(cx, |rt, _| rt.attachments.images.push(test_image()));
            view.set_draft("photo".into(), window, cx);
            view.send(window, cx);
        }));
        vc.run_until_parked();
        let saved = crate::sent::load("codex", "failed-photo");
        assert_eq!(saved.len(), 1, "keep the record of the send");
        assert!(saved[0].attachments[0].path.is_none(), "the row points to a file that could not be written");
        restore_state(state);
    }

    #[gpui::test]
    fn forgetting_a_send_before_ui_tasks_run_keeps_its_folder_gone(cx: &mut gpui::TestAppContext) {
        let state = hermetic_state("forget-pending-picture");
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (adapter, _handle) = RecordingProvider::new();
        let (view, _tx) = open_recording_view(vc, "forget-photo", "codex", adapter);
        vc.update(|window, cx| view.update(cx, |view, cx| {
            view.runtime().update(cx, |rt, _| rt.attachments.images.push(test_image()));
            view.set_draft("photo".into(), window, cx);
            view.send(window, cx);
        }));
        baaz_core::sessions::forget_sessions(&[baaz_core::sessions::Leaving {
            id: "forget-photo".into(), provider: "codex".into(), folder: None, imported: false,
        }]);
        vc.run_until_parked();
        assert!(!crate::sent::folder("forget-photo").exists(), "a late write recreated the forgotten session");
        restore_state(state);
    }

    #[gpui::test]
    fn retracting_a_queue_entry_preserves_a_pending_refused_prompt(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (view, _tx) = open_lane_view_as(vc, "s-1", "meta");
        vc.update(|_, cx| view.read(cx).runtime().clone().update(cx, |rt, cx| {
            rt.restore_refused_draft(super::super::Draft { text: "refused".into(), ..Default::default() }, Vec::new(), cx);
            rt.restore_prompt("retracted".into(), cx);
            assert_eq!(rt.pending_prompt.as_deref(), Some("refused\n\nretracted"));
        }));
    }

    #[gpui::test]
    fn explicit_retry_dispatches_an_edited_composer_command(cx: &mut gpui::TestAppContext) {
        let state = hermetic_state("retry-command");
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (adapter, handle) = RecordingProvider::new();
        let (view, _tx) = open_recording_view(vc, "s-1", "codex", adapter);
        vc.update(|window, cx| view.update(cx, |v, cx| {
            v.set_draft("/name Review".into(), window, cx);
            v.runtime().update(cx, |rt, cx| {
                rt.offer_retry("Refused", super::super::BannerAction::RetryTurn { text: "old".into(), chips: vec![] }, false, cx);
                rt.run_banner_action(cx);
            });
        }));
        vc.run_until_parked();
        assert!(handle.commands_of("submit-input").is_empty(), "a local composer command never reaches the provider as a prompt");
        assert!(vc.update(|_, cx| view.read(cx).draft_text(cx).is_empty()));
        restore_state(state);
    }

    #[gpui::test]
    fn pending_annotation_screenshot_follows_the_landed_session(cx: &mut gpui::TestAppContext) {
        let state = hermetic_state("pending-annotation-rename");
        let (old, new) = ("opening-thread", "landed-thread");
        let shot = crate::sent::save_picture(old, "png", b"screenshot").unwrap();
        let rt = cx.new(|cx| super::SessionRuntime::opening(old.into(), aui_protocol::PermissionMode::OnRequest, "codex".into(), "/tmp".into(), cx));
        rt.update(cx, |rt, cx| rt.set_annotation_draft(crate::sent::SentAnnotations { screenshot: Some(shot), ..Default::default() }, cx));
        let pictures = baaz_core::sessions::rekey_session("codex", old, new);
        let (adapter, _) = RecordingProvider::new();
        let (_tx, rx) = futures::channel::mpsc::unbounded();
        rt.update(cx, |rt, cx| {
            let provider = Arc::new(provider::ProviderConnection::new(provider::Provider::new(adapter)));
            rt.attach_provider(new.into(), provider, rx, &pictures, cx);
            let path = rt.attachments.annotation_draft.first().unwrap().screenshot.as_ref().unwrap();
            assert_eq!(std::fs::read(path).ok().as_deref(), Some(b"screenshot".as_slice()));
        });
        restore_state(state);
    }

    #[gpui::test]
    fn automatic_retry_survives_the_loss_of_its_view(cx: &mut gpui::TestAppContext) {
        let state = hermetic_state("retry-without-view");
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (adapter, handle) = RecordingProvider::new();
        handle.inner.state.lock().unwrap().submit_error = Some(provider::ProviderError::Refused(provider::Refusal {
            title: "Busy".into(), reason: "Please try again.".into(), hint: provider::RefusalHint::RetryLater,
            severity: provider::Severity::Banner, session_scoped: true,
        }));
        let (view, _tx) = open_recording_view(vc, "viewless", "codex", adapter);
        let runtime = vc.update(|_, cx| view.read(cx).runtime().clone());
        vc.update(|_, cx| {
            runtime.update(cx, |rt, cx| rt.send_text("please review".into(), cx));
            drop(view);
        });
        vc.run_until_parked();
        assert_eq!(handle.commands_of("submit-input").len(), 1);
        vc.update(|_, cx| assert_eq!(runtime.read(cx).pending_prompt.as_deref(), Some("please review")));
        handle.inner.state.lock().unwrap().submit_error = None;
        vc.executor().advance_clock(super::super::RETRY_BACKOFF);
        vc.run_until_parked();
        assert_eq!(handle.commands_of("submit-input").len(), 2, "the runtime retried without a listener");
        vc.update(|_, cx| assert!(runtime.read(cx).pending_prompt.is_none(), "the sent draft was consumed"));
        restore_state(state);
    }

    #[gpui::test]
    fn refused_submit_returns_the_complete_draft_for_resend(cx: &mut gpui::TestAppContext) {
        let state = hermetic_state("refused-draft");
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (adapter, handle) = RecordingProvider::new();
        handle.inner.state.lock().unwrap().submit_error = Some(provider::ProviderError::Refused(provider::Refusal {
            title: "Send refused".into(), reason: "Please try again.".into(), hint: provider::RefusalHint::None,
            severity: provider::Severity::Banner, session_scoped: true,
        }));
        let (view, _tx) = open_recording_view(vc, "s-refused", "codex", adapter);
        let files = vec![
            crate::attachments::AttachedFile {
                id: "file-1".into(), name: "note.txt".into(), size_bytes: 4,
                text: "note".into(), truncated: false, path: Some("note.txt".into()),
            },
            crate::attachments::pasted_text("file-2", &"a pasted line\n".repeat(32)),
        ];
        let quote = crate::session::QuoteDraft {
            id: "quote-1".into(), text: "the selected lines".into(), source: Some("source-turn".into()),
            code: None, span: None, location: None, note: Some("check these".into()),
        };
        let annotations = crate::sent::SentAnnotations { address: "example.test/article".into(), ..Default::default() };
        vc.update(|window, cx| view.update(cx, |view, cx| {
            view.runtime().update(cx, |rt, cx| {
                rt.attachments.images.push(test_image());
                rt.attachments.files = files.clone();
                rt.attachments.quotes.push(quote.clone());
                rt.set_annotation_draft(annotations.clone(), cx);
            });
            view.set_draft("please review".into(), window, cx);
            view.send(window, cx);
        }));
        vc.run_until_parked();
        assert_eq!(handle.commands_of("submit-input").len(), 1);
        vc.update(|window, cx| view.update(cx, |view, cx| {
            let _ = view.render_composer_band(window, cx);
            assert_eq!(view.draft_text(cx), "please review");
            let rt = view.rt(cx);
            assert!(rt.attachments.sent_items.is_empty(), "a refused send has no sent attachment record");
            assert!(crate::sent::load("codex", "s-refused").is_empty(), "the refused send is absent after a reload");
            assert_eq!(std::fs::read_dir(crate::sent::folder("s-refused")).unwrap().count(), 0, "refused pictures and pastes were released");
            assert_eq!(rt.attachments.images.len(), 1, "the refused picture is back in the composer");
            assert_eq!(rt.attachments.images[0].base64_data, test_image().base64_data);
            assert_eq!(rt.attachments.files, files);
            assert_eq!(rt.attachments.quotes, [quote]);
            assert_eq!(rt.attachments.annotation_draft.as_slice(), &[annotations]);
            handle.inner.state.lock().unwrap().submit_error = None;
            view.runtime().update(cx, |rt, cx| rt.run_banner_action(cx));
        }));
        vc.run_until_parked();
        assert!(vc.update(|_, cx| view.read(cx).draft_text(cx).is_empty()), "Retry consumed the restored draft");
        let sends = handle.commands_of("submit-input");
        assert_eq!(sends.len(), 2);
        let parts = |command: &provider::Command| match command {
            provider::Command::SubmitInput { parts, .. } => parts.clone(),
            _ => unreachable!(),
        };
        assert_eq!(parts(&sends[0]), parts(&sends[1]));
        baaz_core::db::flush();
        restore_state(state);
    }

    #[gpui::test]
    fn refused_submit_preserves_the_next_edit_and_the_original_quote_comment(cx: &mut gpui::TestAppContext) {
        let state = hermetic_state("refused-comment");
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (adapter, handle) = RecordingProvider::failing_submit();
        let (view, _tx) = open_recording_view(vc, "s-comment", "codex", adapter);
        vc.update(|window, cx| view.update(cx, |v, cx| {
            v.runtime().as_mut(cx).attachments.quotes.push(crate::session::QuoteDraft {
                id: "quote-1".into(), text: "a line".into(), source: None, code: None, span: None,
                location: None, note: Some("  keep this comment  ".into()),
            });
            v.send(window, cx);
            v.set_draft("another thought".into(), window, cx);
            v.runtime().as_mut(cx).attachments.files.push(crate::attachments::pasted_text("file-1", "another attachment"));
        }));
        vc.run_until_parked();
        assert_eq!(handle.commands_of("submit-input").len(), 1);
        vc.update(|window, cx| view.update(cx, |v, cx| {
            let _ = v.render_composer_band(window, cx);
            assert_eq!(v.draft_text(cx), "another thought");
            assert_eq!(v.rt(cx).attachments.files[0].text, "another attachment");
            assert_eq!(v.rt(cx).attachments.quotes.first().and_then(|q| q.note.as_deref()), Some("  keep this comment  "));
        }));
        baaz_core::db::flush();
        restore_state(state);
    }

    #[gpui::test]
    fn retry_keeps_both_annotation_pages_when_a_batch_arrived_during_send(cx: &mut gpui::TestAppContext) {
        let state = hermetic_state("refused-two-annotation-pages");
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (adapter, handle) = RecordingProvider::failing_submit();
        let (view, _tx) = open_recording_view(vc, "annotated", "codex", adapter);
        let batch = |address: &str| crate::sent::SentAnnotations { address: address.into(), ..Default::default() };
        vc.update(|window, cx| view.update(cx, |view, cx| {
            view.runtime().update(cx, |rt, cx| rt.set_annotation_draft(batch("first.test"), cx));
            view.set_draft("Review both pages".into(), window, cx);
            view.send(window, cx);
            view.runtime().update(cx, |rt, cx| rt.set_annotation_draft(batch("second.test"), cx));
        }));
        vc.run_until_parked();
        handle.inner.state.lock().unwrap().submit_error = None;
        vc.update(|window, cx| view.update(cx, |view, cx| {
            let _ = view.render_composer_band(window, cx);
            view.send(window, cx);
        }));
        vc.run_until_parked();
        assert_eq!(handle.commands_of("submit-input").len(), 2);
        let pages = crate::db::read(crate::db::path(), |db| {
            let mut stmt = db.conn.prepare("SELECT json_extract(body, '$.address') FROM attachment
                WHERE kind = 'annotations' AND ordinal = (SELECT MAX(ordinal) FROM attachment)
                ORDER BY position").unwrap();
            stmt.query_map([], |r| r.get::<_, String>(0)).unwrap().collect::<Result<Vec<_>, _>>().unwrap()
        }).unwrap();
        assert_eq!(pages, ["first.test", "second.test"]);
        restore_state(state);
    }

    /// X1: a refused submit leaves no optimistic bubble behind and idles:
    /// the turn never left, so the prompt is restored as today.
    #[gpui::test]
    fn refused_submit_drops_the_optimistic_bubble_and_idles(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (adapter, _handle) = RecordingProvider::failing_submit();
        let (view, _tx) = open_recording_view(vc, "s-1", "codex", adapter);
        vc.update(|_, cx| view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.send_text("hello there".to_owned(), cx))));
        vc.run_until_parked();
        assert!(user_turns(&view, vc).is_empty(), "the refused submit folds no bubble");
        vc.update(|_, cx| {
            assert!(!view.read(cx).rt(cx).busy(), "the refused submit idles the view");
            assert!(view.read(cx).rt(cx).banner_text().is_some(), "the refusal banners its reason");
        });
    }

    #[gpui::test]
    fn a_sent_paste_can_open_when_the_database_cannot(cx: &mut gpui::TestAppContext) {
        check_sent_paste_when_persistence_fails(cx, false);
    }

    #[gpui::test]
    fn a_sent_paste_can_open_when_the_database_cannot_insert_its_row(cx: &mut gpui::TestAppContext) {
        check_sent_paste_when_persistence_fails(cx, true);
    }

    fn check_sent_paste_when_persistence_fails(cx: &mut gpui::TestAppContext, reject_row: bool) {
        let state = hermetic_state(if reject_row { "send-paste-rejected-row" } else { "send-paste-unavailable-db" });
        if reject_row {
            crate::db::call(crate::db::path(), |db| {
                db.conn.execute_batch(
                    "CREATE TRIGGER reject_attachment BEFORE INSERT ON attachment
                     BEGIN SELECT RAISE(ABORT, 'test rejects this row'); END;",
                ).unwrap();
            }).expect("the main database opens");
        } else {
            std::fs::create_dir(crate::db::path()).unwrap();
        }
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (adapter, handle) = RecordingProvider::new();
        let (view, _tx) = open_recording_view(vc, "s-paste-no-db", "codex", adapter);
        vc.update(|_, cx| view.read(cx).runtime().clone().update(cx, |rt, cx| {
            rt.attachments.files.push(crate::attachments::pasted_text("paste", "a folded paste"));
            rt.send_text("see below".into(), cx);
        }));
        vc.run_until_parked();
        assert_eq!(submitted_texts(&handle).len(), 1);
        vc.update(|_, cx| {
            let item = &view.read(cx).rt(cx).attachments.sent_items[0];
            let path = item.attachments[0].path.as_ref().expect("the sent paste keeps its path");
            assert_eq!(std::fs::read_to_string(path).unwrap(), "a folded paste");
        });
        crate::db::flush();
        restore_state(state);
    }

    fn hold_memory_baseline(
        rt: &mut SessionRuntime, cx: &mut Context<SessionRuntime>,
    ) -> futures::channel::oneshot::Sender<()> {
        let (release, held) = futures::channel::oneshot::channel();
        rt.memory_watch.baseline = Some(cx.background_spawn(async move {
            held.await.expect("release the test baseline");
            (std::path::PathBuf::new(), Default::default())
        }).shared());
        release
    }

    #[gpui::test]
    fn submit_waits_for_the_memory_baseline(cx: &mut gpui::TestAppContext) {
        let state = hermetic_state("submit-memory-baseline");
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (adapter, handle) = RecordingProvider::new();
        let (view, _tx) = open_recording_view(vc, "s-baseline", "codex", adapter);
        let runtime = vc.update(|_, cx| view.read(cx).runtime().clone());
        let release = vc.update(|_, cx| runtime.update(cx, |rt, cx| {
            let release = hold_memory_baseline(rt, cx);
            rt.send_text("edit a memory note".into(), cx);
            release
        }));
        vc.run_until_parked();
        let sent_early = !submitted_texts(&handle).is_empty();
        release.send(()).unwrap();
        vc.run_until_parked();
        assert!(!sent_early, "Submit reached the provider before it could snapshot memory");
        assert_eq!(submitted_texts(&handle).len(), 1);
        restore_state(state);
    }

    #[gpui::test]
    fn stop_withdraws_a_submit_held_by_the_memory_baseline(cx: &mut gpui::TestAppContext) {
        let state = hermetic_state("stop-memory-baseline");
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (adapter, handle) = RecordingProvider::new();
        let (view, _tx) = open_recording_view(vc, "s-baseline-stop", "codex", adapter);
        let runtime = vc.update(|_, cx| view.read(cx).runtime().clone());
        let release = vc.update(|_, cx| runtime.update(cx, |rt, cx| {
            let release = hold_memory_baseline(rt, cx);
            rt.attachments.files.push(crate::attachments::pasted_text("paste", "a folded paste"));
            rt.send_text("held prompt".into(), cx);
            rt.interrupt(cx);
            release
        }));
        vc.run_until_parked();
        release.send(()).unwrap();
        vc.run_until_parked();
        assert!(submitted_texts(&handle).is_empty(), "the stopped prompt reached the provider");
        vc.update(|_, cx| {
            let rt = runtime.read(cx);
            assert_eq!(rt.pending_prompt.as_deref(), Some("held prompt"));
            assert_eq!(rt.attachments.files[0].text, "a folded paste");
            assert!(rt.attachments.sent_items.is_empty());
        });
        crate::db::flush();
        restore_state(state);
    }

    #[gpui::test]
    fn goal_pause_follows_resume_held_by_the_memory_baseline(cx: &mut gpui::TestAppContext) {
        let state = hermetic_state("goal-memory-baseline");
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (adapter, handle) = RecordingProvider::new();
        let (view, _tx) = open_recording_view(vc, "s-baseline-goal", "codex", adapter);
        let runtime = vc.update(|_, cx| view.read(cx).runtime().clone());
        let release = vc.update(|_, cx| runtime.update(cx, |rt, cx| {
            let release = hold_memory_baseline(rt, cx);
            for paused in [false, true] {
                rt.provider_send(provider::Command::SetGoal {
                    request_id: provider::new_request_id(), session_id: "s-baseline-goal".into(),
                    objective: Some("Review the notes".into()), paused,
                }, cx, |_, _, _| {});
            }
            release
        }));
        vc.run_until_parked();
        release.send(()).unwrap();
        vc.run_until_parked();
        let paused: Vec<_> = handle.commands_of("set-goal").into_iter().filter_map(|command| {
            if let provider::Command::SetGoal { paused, .. } = command { Some(paused) } else { None }
        }).collect();
        assert_eq!(paused, [false, true]);
        restore_state(state);
    }

    /// X1b.1: stop pressed after send but before any provider event ends
    /// settled — no phantom bubble, no stuck Working — with the prompt
    /// handed back to the composer (retract semantics). The double acks
    /// the stop with no turn named, so no delta will ever settle this:
    /// the ack itself must.
    #[gpui::test]
    fn early_stop_before_first_event_settles_and_restores_prompt(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (adapter, _handle) = RecordingProvider::new();
        let (view, _tx) = open_recording_view(vc, "s-1", "codex", adapter);
        vc.update(|_, cx| view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.send_text("hello there".to_owned(), cx))));
        vc.run_until_parked();
        // Deliberately no `drain_recording`: the ack is in, no provider
        // event has reached the lane yet — the window Stop is reachable in.
        vc.update(|_, cx| {
            assert!(view.read(cx).rt(cx).busy(), "the view works until the provider speaks");
            view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.interrupt(cx)));
        });
        vc.run_until_parked();
        assert!(
            user_turns(&view, vc).is_empty(),
            "the early stop removes the optimistic bubble, drew {:?}",
            user_turns(&view, vc)
        );
        vc.update(|_, cx| {
            assert!(!view.read(cx).rt(cx).busy(), "the early stop idles the view");
            assert_eq!(
                view.read(cx).rt(cx).pending_prompt.as_deref(),
                Some("hello there"),
                "the retracted prompt comes back to the composer"
            );
        });
    }

    /// X1b.1: the same early stop, but the interrupt command itself
    /// errors (the child is down). The view must settle exactly the same
    /// way — the error banners, never sticks.
    #[gpui::test]
    fn early_stop_settles_when_the_interrupt_errors(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (adapter, _handle) = RecordingProvider::failing_interrupt();
        let (view, _tx) = open_recording_view(vc, "s-1", "codex", adapter);
        vc.update(|_, cx| view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.send_text("hello there".to_owned(), cx))));
        vc.run_until_parked();
        vc.update(|_, cx| {
            assert!(view.read(cx).rt(cx).busy(), "the view works until the provider speaks");
            view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.interrupt(cx)));
        });
        vc.run_until_parked();
        assert!(
            user_turns(&view, vc).is_empty(),
            "the failed stop still removes the optimistic bubble, drew {:?}",
            user_turns(&view, vc)
        );
        vc.update(|_, cx| {
            assert!(!view.read(cx).rt(cx).busy(), "the failed stop still idles the view");
            assert_eq!(
                view.read(cx).rt(cx).pending_prompt.as_deref(),
                Some("hello there"),
                "the retracted prompt comes back even when the stop errors"
            );
        });
    }

    /// X1b.2: Codex opens the assistant turn (`turn/started`) before its
    /// `userMessage` echo. The reorder must not reset the Working timer:
    /// the running turn keeps its original start instant across the echo.
    #[gpui::test]
    fn codex_reorder_keeps_the_running_start_instant(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (adapter, _handle) = RecordingProvider::new();
        let (view, tx) = open_recording_view(vc, "s-1", "codex", adapter);
        vc.update(|_, cx| view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.send_text("hello there".to_owned(), cx))));
        vc.run_until_parked();
        // The assistant turn opens first, still empty — the view runs on it.
        vc.update(|_, _| {
            tx.unbounded_send(provider::ProviderEvent::Deltas {
                session_id: Some("s-1".to_owned()),
                deltas: vec![aui_protocol::Delta::TurnStarted {
                    turn: aui_protocol::Turn::Assistant {
                        id: "a-1".to_owned(),
                        blocks: Vec::new(),
                        meta: aui_protocol::TurnMeta::default(),
                        timestamp: None,
                    },
                }],
            })
            .expect("the lane channel is open");
        });
        vc.run_until_parked();
        let started_before = vc.update(|_, cx| {
            view.read(cx).rt(cx).running.as_ref().map(|r| r.started).expect("the open turn runs")
        });
        // Separate the two instants past any clock granularity, so a reset
        // cannot hide inside one tick.
        std::thread::sleep(std::time::Duration::from_millis(5));
        // Then the user echo lands behind it — the reorder's trigger.
        vc.update(|_, _| {
            tx.unbounded_send(provider::ProviderEvent::Deltas {
                session_id: Some("s-1".to_owned()),
                deltas: vec![aui_protocol::Delta::TurnStarted {
                    turn: aui_protocol::Turn::User {
                        id: "u-1".to_owned(),
                        text: "hello there".to_owned(),
                        attachments: Vec::new(),
                        mentions: Vec::new(),
                        timestamp: None,
                    },
                }],
            })
            .expect("the lane channel is open");
        });
        vc.run_until_parked();
        let users = user_turns(&view, vc);
        assert_eq!(users.len(), 1, "the echo replaces the bubble, drew {users:?}");
        vc.update(|_, cx| {
            let started_after =
                view.read(cx).rt(cx).running.as_ref().map(|r| r.started).expect("the turn still runs");
            assert_eq!(
                started_after, started_before,
                "the reorder keeps the original start instant"
            );
        });
    }

    /// docs/90 5.14 (F-131): Claude's own sub-agents, through the real
    /// Claude fold into a Claude lane. While the three sub-agents run the
    /// session stays running (Stop, the Working line) and the person's
    /// message is the only bubble; the parent's `result` stands it down.
    #[gpui::test]
    fn claude_subagents_keep_the_turn_running_and_draw_no_bubble(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (adapter, _handle) = RecordingProvider::new();
        let (view, tx) = open_recording_view(vc, "s-1", "claude-code", adapter);
        let prompt = "run 3 subagents in parallel to review these three folders (src, tests, scripts), use a cheap model for it, then combine what they found";
        vc.update(|_, cx| view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.send_text(prompt.to_owned(), cx))));
        vc.run_until_parked();
        let path = format!("{}/../../fixtures/claude-code/synthetic-subagents.jsonl", env!("CARGO_MANIFEST_DIR"));
        let lines: Vec<String> = std::fs::read_to_string(path).expect("fixture reads").lines().map(str::to_owned).collect();
        let result_at = lines.iter().position(|line| line.contains(r#""type":"result""#)).expect("a result line");
        let mut fold = provider_claude_code::fold::ClaudeFold::new();
        fold.set_live(true);
        let mut deliver = |lines: &[String], vc: &mut gpui::VisualTestContext| {
            let mut deltas = Vec::new();
            for line in lines {
                provider_claude_code::fold::step_line(&mut fold, line, &mut |event| {
                    if let provider::ProviderEvent::Deltas { deltas: more, .. } = event {
                        deltas.extend(more);
                    }
                });
            }
            tx.unbounded_send(provider::ProviderEvent::Deltas { session_id: Some("s-1".to_owned()), deltas })
                .expect("the lane channel is open");
            vc.run_until_parked();
        };
        deliver(&lines[..result_at], vc);
        let users = user_turns(&view, vc);
        assert_eq!(users.len(), 1, "only the person's message is a bubble, drew {users:?}");
        assert_eq!(users[0].1, prompt);
        vc.update(|_, cx| assert!(view.read(cx).rt(cx).running.is_some(), "the session reads working while its sub-agents run"));
        deliver(&lines[result_at..], vc);
        vc.update(|_, cx| assert!(view.read(cx).rt(cx).running.is_none(), "the parent's result stands the turn down"));
    }

    /// A user echo with no optimistic bubble pending (a handoff pack) still
    /// lands above the empty assistant turn Codex opened first, so the
    /// pack's acknowledgement follows the pack and can be hidden with it.
    #[gpui::test]
    fn an_echo_with_nothing_pending_still_lands_above_the_open_reply(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (adapter, _handle) = RecordingProvider::new();
        let (view, tx) = open_recording_view(vc, "s-1", "codex", adapter);
        let send = |delta: aui_protocol::Delta| {
            tx.unbounded_send(provider::ProviderEvent::Deltas {
                session_id: Some("s-1".to_owned()),
                deltas: vec![delta],
            })
            .expect("the lane channel is open");
        };
        send(aui_protocol::Delta::TurnStarted {
            turn: aui_protocol::Turn::Assistant {
                id: "a-1".to_owned(),
                blocks: Vec::new(),
                meta: aui_protocol::TurnMeta::default(),
                timestamp: None,
            },
        });
        vc.run_until_parked();
        send(aui_protocol::Delta::TurnStarted {
            turn: aui_protocol::Turn::User {
                id: "u-1".to_owned(),
                text: "Continuing a session handed off from Claude Code.".to_owned(),
                attachments: Vec::new(),
                mentions: Vec::new(),
                timestamp: None,
            },
        });
        vc.run_until_parked();
        vc.update(|_, cx| {
            let order: Vec<String> = view
                .read(cx)
                .rt(cx).session()
                .map(|s| s.turns.iter().map(|t| t.id().to_owned()).collect())
                .unwrap_or_default();
            assert_eq!(order, vec!["u-1".to_owned(), "a-1".to_owned()], "user before its reply");
        });
    }

    /// X1b.3: one batch carrying two user echoes (queued sends, catch-up)
    /// reconciles both pending optimistic turns — exactly two user turns,
    /// no leftovers, an empty pending queue.
    /// D-3: what a send went out with is kept under the provider's own
    /// user turn once its echo lands, here and in `baaz.db`: two sends with
    /// the same words keep their own attachments.
    #[gpui::test]
    fn sends_with_the_same_words_keep_their_own_attachments_by_turn(cx: &mut gpui::TestAppContext) {
        // Its own state dir, the env lock held: the sends and the read-back
        // must name one database while other tests repoint the store.
        let _guard = crate::store::test_env_lock();
        let old = std::env::var_os("BAAZ_STATE_DIR");
        let dir = std::env::temp_dir().join(format!("baaz-same-words-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("state dir");
        std::env::set_var("BAAZ_STATE_DIR", &dir);
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (adapter, _handle) = RecordingProvider::new();
        let session = "s-same-words";
        let (view, tx) = open_recording_view(vc, session, "codex", adapter);
        for name in ["one.txt", "two.txt"] {
            vc.update(|_, cx| {
                view.update(cx, |view, cx| {
                    view.runtime().clone().update(cx, |rt, cx| {
                        rt.attachments.files.push(crate::attachments::AttachedFile {
                            id: name.to_owned(),
                            name: name.to_owned(),
                            size_bytes: 1,
                            text: "x".to_owned(),
                            truncated: false,
                            path: None,
                        });
                        rt.send_text("same".to_owned(), cx)
                    })
                })
            });
            vc.run_until_parked();
        }
        let echo = |id: &str| aui_protocol::Delta::TurnStarted {
            turn: aui_protocol::Turn::User {
                id: id.to_owned(),
                text: "same".to_owned(),
                attachments: Vec::new(),
                mentions: Vec::new(),
                timestamp: None,
            },
        };
        vc.update(|_, _| {
            tx.unbounded_send(provider::ProviderEvent::Deltas {
                session_id: Some(session.to_owned()),
                deltas: vec![echo("u-1"), echo("u-2")],
            })
            .expect("the lane channel is open");
        });
        vc.run_until_parked();
        let keyed = |items: &[crate::sent::SentItem]| -> Vec<(String, String)> {
            items.iter().map(|item| (item.turn_id.clone(), item.attachments[0].name.clone())).collect()
        };
        let want = vec![("u-1".to_owned(), "one.txt".to_owned()), ("u-2".to_owned(), "two.txt".to_owned())];
        vc.update(|_, cx| assert_eq!(keyed(&view.read(cx).rt(cx).attachments.sent_items), want, "in memory"));
        crate::db::flush();
        assert_eq!(keyed(&crate::sent::load("codex", session)), want, "and in baaz.db");
        let turns: Vec<std::rc::Rc<aui_protocol::Turn>> = vc.update(|_, cx| {
            view.read(cx).rt(cx).session().map(|s| s.turns.iter().cloned().map(std::rc::Rc::new).collect()).unwrap_or_default()
        });
        let paired = crate::sent::pair(&turns, &crate::sent::load("codex", session));
        assert_eq!(paired["u-1"].attachments[0].name, "one.txt");
        assert_eq!(paired["u-2"].attachments[0].name, "two.txt");
        crate::db::close(crate::db::path_in(&dir));
        match old {
            Some(value) => std::env::set_var("BAAZ_STATE_DIR", value),
            None => std::env::remove_var("BAAZ_STATE_DIR"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// docs/90 1.4 (F-073, F-019): the recorded failing worker
    /// (`rollout-2026-11-30T11-00-51-01a22aef…`, J4): Codex turn
    /// `01a22aef-3f1d-…` ran tools, the lead's `task_send` was echoed as a
    /// `userMessage` of the same turn at 05:44:36, the turn went on (an
    /// answer, a command) and at 05:44:51 called `session_search`, whose
    /// approval card was never seen. The card must land after the steer
    /// bubble, in the live part of the turn, and the part before the steer
    /// keeps its own blocks (a late update to one of them stays there).
    #[gpui::test]
    fn a_steer_mid_turn_draws_the_rest_of_the_turn_below_it(cx: &mut gpui::TestAppContext) {
        use aui_protocol::{Block, Delta, Turn, TurnMeta};
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (adapter, _handle) = RecordingProvider::new();
        let (view, tx) = open_recording_view(vc, "s-1", "codex", adapter);
        let send = |deltas: Vec<Delta>| {
            tx.unbounded_send(provider::ProviderEvent::Deltas { session_id: Some("s-1".to_owned()), deltas }).expect("lane open");
        };
        let turn = "01a22aef-3f1d-72f0-abfa-1f7f951114d8";
        let text = |words: &str| Block::Text { text: words.to_owned(), streaming: false };
        send(vec![Delta::TurnStarted { turn: Turn::Assistant { id: turn.into(), blocks: Vec::new(), meta: TurnMeta::default(), timestamp: None } }]);
        vc.run_until_parked();
        send(vec![
            Delta::BlockAdded { turn_id: turn.into(), block: text("I'll read the approved plan in full, then run the existing tests.") },
            Delta::BlockAdded { turn_id: turn.into(), block: text("All 37 existing tests pass after the normaliser extraction.") },
            Delta::BlockAdded { turn_id: turn.into(), block: text("The pack validator now uses the shared normaliser.") },
        ]);
        vc.run_until_parked();
        send(vec![Delta::TurnStarted {
            turn: Turn::User {
                id: "01a22afb-d324-7900-969c-0da94d0c8b20".into(),
                text: "From session \"Designing Shareable Habit Packs\" (an agent, not the user): Scope addition".into(),
                attachments: Vec::new(),
                mentions: Vec::new(),
                timestamp: None,
            },
        }]);
        vc.run_until_parked();
        send(vec![
            Delta::BlockAdded { turn_id: turn.into(), block: text("I'll read the revised plan in full and check the link requirements.") },
            // A late rewrite of a block from before the steer (whole-turn index 1).
            Delta::BlockUpdated { turn_id: turn.into(), block_index: 1, block: text("All 37 existing tests pass (rechecked).") },
            Delta::BlockAdded {
                turn_id: turn.into(),
                block: Block::Approval {
                    id: "elicit-session-search".to_owned(),
                    tool: "baaz/session_search".to_owned(),
                    command: "session_search".to_owned(),
                    reason: String::new(),
                    cwd: String::new(),
                    capabilities: Vec::new(),
                    scope: aui_protocol::ApprovalScope::ThisCommand,
                    body_kind: aui_protocol::ApprovalBodyKind::Command,
                    state: aui_protocol::ApprovalState::Pending,
                    rule: None,
                    choices: Vec::new(),
                    stages: Vec::new(),
                    current_stage: None,
                    badges: aui_protocol::ApprovalBadges::default(),
                    feedback: None,
                    resolved_by: None,
                    changes: Vec::new(),
                },
            },
        ]);
        vc.run_until_parked();
        let part = SessionRuntime::steer_part_id(turn, 1);
        vc.update(|_, cx| {
            let rt = view.read(cx).rt(cx);
            let session = rt.session().expect("a session");
            let order: Vec<&str> = session.turns.iter().map(|t| t.id()).collect();
            assert_eq!(order, vec![turn, "01a22afb-d324-7900-969c-0da94d0c8b20", part.as_str()], "steer, then the rest of the turn");
            let blocks = |id: &str| session.turns.iter().find(|t| t.id() == id).expect("turn").blocks().to_vec();
            assert_eq!(blocks(turn).len(), 3, "what came before the steer stays above it");
            assert!(matches!(&blocks(turn)[1], Block::Text { text, .. } if text.contains("rechecked")), "a late update lands on its own block");
            let after = blocks(&part);
            assert_eq!(after.len(), 2);
            assert!(matches!(after[1], Block::Approval { state: aui_protocol::ApprovalState::Pending, .. }), "the card is below the steer: {after:?}");
            assert_eq!(rt.live_turn_id().as_deref(), Some(part.as_str()), "the live part is the one drawn unsettled");
        });
        send(vec![Delta::TurnFinished { turn_id: turn.into(), meta: TurnMeta::default() }]);
        vc.run_until_parked();
        vc.update(|_, cx| {
            let rt = view.read(cx).rt(cx);
            assert!(rt.running.is_none(), "the provider's finish stands the turn down");
            assert_eq!(rt.session().expect("session").turns.len(), 3, "the part with work stays");
        });
        // F-345: a card below the steer settles after the finish (a question
        // the turn ended on, answered), by its whole-turn index.
        send(vec![Delta::BlockUpdated { turn_id: turn.into(), block_index: 4, block: text("answered") }]);
        vc.run_until_parked();
        vc.update(|_, cx| {
            let rt = view.read(cx).rt(cx);
            let part = rt.session().expect("session").turns.iter().find(|t| t.id() == part).expect("the part");
            assert!(matches!(&part.blocks()[1], Block::Text { text, .. } if text == "answered"), "it lands on its own card");
        });
    }

    /// docs/90 F-267 (Phase 6, B3 live on Muse): a stopped reply keeps its
    /// words through a reopen whose history has only its "Stopped" row.
    #[gpui::test]
    fn a_reopened_stopped_reply_gets_its_words_back(cx: &mut gpui::TestAppContext) {
        use aui_protocol::{Block, Delta, MarkerKind, Turn, TurnMeta};
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (adapter, _handle) = RecordingProvider::new();
        let (view, tx) = open_recording_view(vc, "s-1", "codex", adapter);
        let marker = || Block::Marker { kind: MarkerKind::TurnCancelled, text: "Stopped".into() };
        let reply = |id: &str, blocks: Vec<Block>| Turn::Assistant { id: id.into(), blocks, meta: TurnMeta::default(), timestamp: None };
        // F-366: kept as it stood, with a card nobody had answered.
        let card = |state| Block::approval("ask-1", "Bash", "cat ink.txt", "", "/tmp", Vec::new(), aui_protocol::ApprovalScope::ThisSession, state, None);
        let kept = reply("a-1", vec![Block::text("Ink was first"), card(aui_protocol::ApprovalState::Pending), marker()]);
        vc.update(|_, cx| view.update(cx, |view, cx| view.runtime.update(cx, |rt, _| rt.stopped_turns = vec![kept.clone()])));
        let history = vec![
            Delta::TurnStarted { turn: reply("a-1", vec![marker()]) },
            Delta::TurnStarted { turn: reply("a-2", vec![Block::text("Done")]) },
        ];
        tx.unbounded_send(provider::ProviderEvent::Deltas { session_id: Some("s-1".to_owned()), deltas: history }).expect("lane open");
        vc.run_until_parked();
        vc.update(|_, cx| {
            let rt = view.read(cx).rt(cx);
            let over = aui_protocol::ApprovalState::Cancelled { reason: Some("Baaz quit".into()) };
            let back = reply("a-1", vec![Block::text("Ink was first"), card(over), marker()]);
            assert_eq!(rt.session().expect("session").turns, vec![back, reply("a-2", vec![Block::text("Done")])]);
            assert!(rt.stopped_turns.is_empty(), "used once");
        });
    }

    /// docs/90 F-266 (Phase 6, B4 live on Muse): a message sent into a running
    /// turn shows above the composer until the provider echoes it, and only
    /// while that turn runs.
    #[gpui::test]
    fn a_steered_message_shows_until_the_provider_reads_it(cx: &mut gpui::TestAppContext) {
        use aui_protocol::{Delta, Turn, TurnMeta};
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (adapter, _handle) = RecordingProvider::new();
        let (view, tx) = open_recording_view(vc, "s-1", "codex", adapter);
        let send = |deltas: Vec<Delta>| {
            tx.unbounded_send(provider::ProviderEvent::Deltas { session_id: Some("s-1".to_owned()), deltas }).expect("lane open");
        };
        send(vec![Delta::TurnStarted { turn: Turn::Assistant { id: "t-1".into(), blocks: Vec::new(), meta: TurnMeta::default(), timestamp: None } }]);
        vc.run_until_parked();
        let steer = |vc: &mut gpui::VisualTestContext, words: &str| {
            vc.update(|_, cx| view.update(cx, |view, cx| view.runtime.update(cx, |rt, cx| rt.steer_text(words.to_owned(), cx))));
            vc.run_until_parked();
        };
        let waiting = |vc: &mut gpui::VisualTestContext| vc.update(|_, cx| view.read(cx).rt(cx).unread_steers().map(str::to_owned).collect::<Vec<_>>());
        steer(vc, "use British spelling");
        steer(vc, "and keep it short");
        assert_eq!(waiting(vc), ["use British spelling", "and keep it short"]);
        vc.update(|_, cx| assert!(view.update(cx, |view, cx| view.render_queue(cx).is_some()), "the strip shows them"));
        send(vec![Delta::TurnStarted {
            turn: Turn::User { id: "u-1".into(), text: "use British spelling".into(), attachments: Vec::new(), mentions: Vec::new(), timestamp: None },
        }]);
        vc.run_until_parked();
        assert_eq!(waiting(vc), ["and keep it short"], "the read one is its bubble now");
        send(vec![Delta::TurnFinished { turn_id: "t-1".into(), meta: TurnMeta::default() }]);
        vc.run_until_parked();
        assert!(waiting(vc).is_empty(), "nothing waits on a turn that ended");
    }

    /// docs/90 F-256 (Phase 6, B2 live): scrolling up while a reply streams
    /// keeps the place read — the next chunk used to snap the transcript back
    /// to its end — on a reply longer than the list measures at once and with
    /// a row added under the reader. Scrolling back to the end follows again.
    #[gpui::test]
    fn a_reader_who_scrolls_up_stays_there_while_the_reply_streams(cx: &mut gpui::TestAppContext) {
        use aui_protocol::{Block, Delta, Turn, TurnMeta};
        use gpui::{ParentElement as _, Styled as _};
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (adapter, _handle) = RecordingProvider::new();
        let (view, tx) = open_recording_view(vc, "s-1", "codex", adapter);
        let draw = |vc: &mut gpui::VisualTestContext| {
            vc.run_until_parked();
            for _ in 0..3 {
                let shown = view.clone();
                vc.draw(gpui::point(gpui::px(0.), gpui::px(0.)), gpui::size(gpui::px(900.), gpui::px(700.)), move |_, _| gpui::div().size_full().child(shown));
                vc.run_until_parked();
            }
        };
        let send = |deltas: Vec<Delta>| {
            tx.unbounded_send(provider::ProviderEvent::Deltas { session_id: Some("s-1".to_owned()), deltas }).expect("lane open");
        };
        let assistant = |id: &str| Delta::TurnStarted { turn: Turn::Assistant { id: id.into(), blocks: Vec::new(), meta: TurnMeta::default(), timestamp: None } };
        let para = "A press is a frame, a bed and a screw, and the rest is patience. ".repeat(8) + "\n\n";
        let text = |words: String, streaming: bool| Block::Text { text: words, streaming };
        send(vec![assistant("t-1")]);
        for _ in 0..12 {
            send(vec![Delta::BlockAdded { turn_id: "t-1".into(), block: text(para.repeat(4), false) }]);
            draw(vc);
        }
        send(vec![Delta::BlockAdded { turn_id: "t-1".into(), block: text(para.repeat(6), true) }]);
        draw(vc);
        let top = |vc: &mut gpui::VisualTestContext| vc.update(|_, cx| view.read(cx).list.list_state.logical_scroll_top());
        let at_end = |vc: &mut gpui::VisualTestContext| vc.update(|_, cx| view.read(cx).at_transcript_end());
        let pill = |vc: &mut gpui::VisualTestContext| vc.update(|_, cx| view.update(cx, |view, cx| view.render_jump_pill(cx).is_some()));
        assert!(at_end(vc), "a running reply is read at its end");
        assert!(!pill(vc), "nothing to jump to from the end");
        let wheel = |vc: &mut gpui::VisualTestContext, dy: f32| {
            vc.update(|_, cx| view.update(cx, |view, _| view.push_wheel(gpui::px(dy))));
        };
        wheel(vc, 400.0);
        draw(vc);
        let read_at = top(vc);
        assert!(!at_end(vc), "the reader went up");
        // The gesture lapses; the reply goes on, in its block and in new ones.
        std::thread::sleep(std::time::Duration::from_millis(200));
        for _ in 0..4 {
            send(vec![Delta::TextDelta { turn_id: "t-1".into(), block_index: 12, text: para.clone() }]);
            draw(vc);
            assert_eq!(top(vc), read_at, "a chunk never moves the reader");
            assert!(pill(vc), "and the way back is offered while the reply grows (docs/90 F-258)");
        }
        send(vec![Delta::BlockAdded { turn_id: "t-1".into(), block: text(para.repeat(3), true) }]);
        draw(vc);
        assert_eq!(top(vc), read_at, "a new row under the reader never moves them");
        assert!(!at_end(vc));
        // Back down to the end: the reply is followed again.
        wheel(vc, -40_000.0);
        draw(vc);
        assert!(at_end(vc), "back at the end");
        std::thread::sleep(std::time::Duration::from_millis(200));
        send(vec![Delta::TextDelta { turn_id: "t-1".into(), block_index: 13, text: para.repeat(3) }]);
        draw(vc);
        assert!(at_end(vc), "and followed from there");
        // Sending from further up shows the person their own message (F-263).
        wheel(vc, 900.0);
        draw(vc);
        assert!(!at_end(vc));
        std::thread::sleep(std::time::Duration::from_millis(200));
        vc.update(|window, cx| view.update(cx, |view, cx| view.dispatch_text("and in one line?".to_owned(), window, cx)));
        draw(vc);
        assert!(at_end(vc), "a send goes to the end");
    }

    /// docs/90 F-320: a running turn is followed when the row at its end
    /// grows in a layout no change of the transcript asked for (an approval
    /// card that drew taller); a fold the person opens there is not.
    #[gpui::test]
    fn growth_at_the_end_of_a_running_turn_is_followed(cx: &mut gpui::TestAppContext) {
        use aui_protocol::{Block, Delta, Turn, TurnMeta};
        use gpui::{ParentElement as _, Styled as _};
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (adapter, _handle) = RecordingProvider::new();
        let (view, tx) = open_recording_view(vc, "s-1", "codex", adapter);
        let draw = |vc: &mut gpui::VisualTestContext| {
            vc.run_until_parked();
            for _ in 0..3 {
                let shown = view.clone();
                vc.draw(gpui::point(gpui::px(0.), gpui::px(0.)), gpui::size(gpui::px(900.), gpui::px(700.)), move |_, _| gpui::div().size_full().child(shown));
                vc.run_until_parked();
            }
        };
        let para = "A press is a frame, a bed and a screw, and the rest is patience. ".repeat(8) + "\n\n";
        let deltas = vec![
            Delta::TurnStarted { turn: Turn::Assistant { id: "t-1".into(), blocks: Vec::new(), meta: TurnMeta::default(), timestamp: None } },
            Delta::BlockAdded { turn_id: "t-1".into(), block: Block::Text { text: para.repeat(12), streaming: true } },
        ];
        tx.unbounded_send(provider::ProviderEvent::Deltas { session_id: Some("s-1".to_owned()), deltas }).expect("lane open");
        draw(vc);
        let at_end = |vc: &mut gpui::VisualTestContext| vc.update(|_, cx| view.read(cx).at_transcript_end());
        assert!(at_end(vc));
        // The list left short of its end by a layout, with no gesture.
        let short = |vc: &mut gpui::VisualTestContext| {
            vc.update(|_, cx| {
                view.update(cx, |view, cx| {
                    view.list.follow = false;
                    view.list.at_end_before = true;
                    view.list.list_state.scroll_by(gpui::px(-200.));
                    view.note_end_after_layout(cx);
                })
            });
        };
        short(vc);
        draw(vc);
        assert!(at_end(vc), "the turn is followed");
        vc.update(|_, cx| view.update(cx, |view, _| view.hold_the_end()));
        short(vc);
        assert!(!vc.update(|_, cx| view.read(cx).list.follow), "the person's own change is not");
    }

    /// docs/90 F-262: a search lands on its match, not on the top of the
    /// long answer the match is in. The answer is above the viewport, so it
    /// has no height until the first scroll has drawn it.
    #[gpui::test]
    fn a_search_lands_on_its_match_deep_in_a_long_answer(cx: &mut gpui::TestAppContext) {
        use aui_protocol::{Block, Delta, Turn, TurnMeta};
        use gpui::{ParentElement as _, Styled as _};
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (adapter, _handle) = RecordingProvider::new();
        let (view, tx) = open_recording_view(vc, "s-1", "codex", adapter);
        let draw = |vc: &mut gpui::VisualTestContext| {
            vc.run_until_parked();
            for _ in 0..5 {
                let shown = view.clone();
                vc.update(|window, cx| view.update(cx, |view, cx| drop(view.render_find_bar(window, cx))));
                vc.draw(gpui::point(gpui::px(0.), gpui::px(0.)), gpui::size(gpui::px(900.), gpui::px(700.)), move |_, _| gpui::div().size_full().child(shown));
                vc.run_until_parked();
            }
        };
        let para = "A press is a frame, a bed and a screw, and the rest is patience. ".repeat(8) + "\n\n";
        let answer = |id: &str, text: String| {
            vec![
                Delta::TurnStarted { turn: Turn::Assistant { id: id.into(), blocks: Vec::new(), meta: TurnMeta::default(), timestamp: None } },
                Delta::BlockAdded { turn_id: id.into(), block: Block::Text { text, streaming: false } },
                Delta::TurnFinished { turn_id: id.into(), meta: TurnMeta::default() },
            ]
        };
        let long = format!("{}The needle is here.\n\n{}", para.repeat(20), para.repeat(10));
        let deltas = [answer("t-1", long), answer("t-2", para.repeat(20)), answer("t-3", para.repeat(20))].concat();
        tx.unbounded_send(provider::ProviderEvent::Deltas { session_id: Some("s-1".to_owned()), deltas }).expect("lane open");
        draw(vc);
        vc.update(|window, cx| view.update(cx, |view, cx| view.seed_find("needle", window, cx)));
        draw(vc);
        vc.update(|_, cx| {
            let view = view.read(cx);
            let row = view.list.rows.iter().position(|r| *r == (0, 0)).expect("the answer's row");
            let drawn = view.list.list_state.bounds_for_item(row).expect("the answer is on screen");
            // The match is two thirds of the way down the answer.
            let at = drawn.top() + drawn.size.height * 0.67;
            let seen = view.list.list_state.viewport_bounds();
            assert!(at > seen.top() && at < seen.bottom(), "the match is on screen: {at:?} in {seen:?}");
        });
    }

    /// docs/90 5.5 (F-084): the person's Stop on a running turn tells the
    /// window it was theirs (a worker's task stops with it); Stop with no
    /// turn running, and Baaz's own interrupt, say nothing.
    #[gpui::test]
    fn the_persons_stop_is_heard_and_baazs_own_interrupt_is_not(cx: &mut gpui::TestAppContext) {
        use aui_protocol::{Delta, Turn, TurnMeta};
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (adapter, _handle) = RecordingProvider::new();
        let (view, tx) = open_recording_view(vc, "s-1", "codex", adapter);
        let runtime = vc.update(|_, cx| view.read(cx).runtime().clone());
        let heard = std::rc::Rc::new(std::cell::RefCell::new(Vec::<String>::new()));
        let sink = heard.clone();
        let _subscription = vc.update(|_, cx| {
            cx.subscribe(&runtime, move |_, event: &crate::session::SessionEvent, _| {
                if let crate::session::SessionEvent::PersonStopped { session_id } = event {
                    sink.borrow_mut().push(session_id.clone());
                }
            })
        });
        let run = |id: &str| {
            tx.unbounded_send(provider::ProviderEvent::Deltas { session_id: Some("s-1".to_owned()), deltas: vec![Delta::TurnStarted { turn: Turn::Assistant { id: id.into(), blocks: Vec::new(), meta: TurnMeta::default(), timestamp: None } }] }).expect("lane open");
        };
        vc.update(|_, cx| runtime.update(cx, |rt, cx| rt.person_interrupt(cx)));
        vc.run_until_parked();
        assert!(heard.borrow().is_empty(), "nothing ran: no stop to hear");
        run("t-1");
        vc.run_until_parked();
        vc.update(|_, cx| runtime.update(cx, |rt, cx| rt.interrupt(cx)));
        vc.run_until_parked();
        assert!(heard.borrow().is_empty(), "Baaz's own interrupt is not the person's");
        run("t-2");
        vc.run_until_parked();
        assert!(vc.update(|_, cx| runtime.read(cx).busy()), "a turn runs");
        vc.update(|_, cx| runtime.update(cx, |rt, cx| rt.person_interrupt(cx)));
        vc.run_until_parked();
        assert_eq!(*heard.borrow(), vec!["s-1".to_owned()]);
    }

    /// docs/90 5.4 (rule 35): a message Baaz delivers (a lead's steer, a
    /// fix message) is sent framed; the optimistic row and the provider's
    /// echo of it are one turn — never a second bubble — on Codex and on
    /// Claude Code, and that one turn reads as its sender's.
    #[gpui::test]
    fn a_delivered_message_and_its_echo_are_one_origin_row(cx: &mut gpui::TestAppContext) {
        use aui_protocol::{Delta, Turn};
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        for provider in ["codex", "claude-code"] {
            let vc = cx.add_empty_window();
            let (adapter, _handle) = RecordingProvider::new();
            let (view, tx) = open_recording_view(vc, "s-1", provider, adapter);
            let framed = baaz_core::origin::from_lead("s-lead", "Also import packs from a URL.");
            vc.update(|_, cx| view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.send_or_queue(framed.clone(), cx))));
            vc.run_until_parked();
            tx.unbounded_send(provider::ProviderEvent::Deltas {
                session_id: Some("s-1".to_owned()),
                deltas: vec![Delta::TurnStarted { turn: Turn::User { id: "u-echo".into(), text: framed.clone(), attachments: Vec::new(), mentions: Vec::new(), timestamp: None } }],
            })
            .expect("lane open");
            vc.run_until_parked();
            vc.update(|_, cx| {
                let rt = view.read(cx).rt(cx);
                let users: Vec<&Turn> = rt.session().expect("a session").turns.iter().filter(|t| matches!(t, Turn::User { .. })).collect();
                assert_eq!(users.len(), 1, "{provider}: the echo replaced the sent row, never a second: {users:?}");
                assert_eq!(users[0].id(), "u-echo", "{provider}");
                let Turn::User { text, .. } = users[0] else { unreachable!() };
                assert!(matches!(baaz_core::origin::parse(text), Some((baaz_core::origin::Origin::Lead { .. }, _))), "{provider}: drawn as the lead's");
            });
        }
    }

    /// docs/90 1.4, F-019 (live, Gate 1): Codex may think a while
    /// before its first words or work, so when the person steers, the running
    /// turn is still empty and their sent bubble already sits below it. The
    /// steer's echo moves the empty turn below the steer, and the answer
    /// Codex then finishes lands after the steer — not above it.
    #[gpui::test]
    fn an_empty_running_turn_moves_below_a_steer_sent_into_it(cx: &mut gpui::TestAppContext) {
        use aui_protocol::{Block, Delta, Turn, TurnMeta};
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (adapter, _handle) = RecordingProvider::new();
        let (view, tx) = open_recording_view(vc, "s-1", "codex", adapter);
        let send = |deltas: Vec<Delta>| {
            tx.unbounded_send(provider::ProviderEvent::Deltas { session_id: Some("s-1".to_owned()), deltas }).expect("lane open");
        };
        let user = |id: &str, text: &str| Delta::TurnStarted { turn: Turn::User { id: id.into(), text: text.into(), attachments: Vec::new(), mentions: Vec::new(), timestamp: None } };
        send(vec![Delta::TurnStarted { turn: Turn::Assistant { id: "t-1".into(), blocks: Vec::new(), meta: TurnMeta::default(), timestamp: None } }]);
        vc.run_until_parked();
        send(vec![user("u-0", "write an essay")]);
        vc.run_until_parked();
        // The person steers: Baaz draws the sent bubble at once, below the
        // still-empty running turn.
        vc.update(|_, cx| view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.send_text("make it bullet points only".to_owned(), cx))));
        vc.run_until_parked();
        send(vec![user("u-1", "make it bullet points only")]);
        vc.run_until_parked();
        send(vec![
            Delta::BlockAdded { turn_id: "t-1".into(), block: Block::Text { text: "- bullets".into(), streaming: false } },
            Delta::TurnFinished { turn_id: "t-1".into(), meta: TurnMeta::default() },
        ]);
        vc.run_until_parked();
        vc.update(|_, cx| {
            let order: Vec<String> = view.read(cx).rt(cx).session().expect("session").turns.iter().map(|t| t.id().to_owned()).collect();
            assert_eq!(order, vec!["u-0", "u-1", "t-1"], "the answer follows the steer");
            assert!(view.read(cx).rt(cx).running.is_none());
        });
    }

    /// docs/90 1.4: no split where nothing is running — a new message after
    /// a finished turn, a Muse turn settled with no finish delta — and an
    /// empty part leaves at the turn's finish. A steer inside a replayed turn
    /// splits it as it did live (F-209).
    #[gpui::test]
    fn only_the_running_turn_splits_on_an_echo(cx: &mut gpui::TestAppContext) {
        use aui_protocol::{Block, Delta, Turn, TurnMeta};
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (adapter, _handle) = RecordingProvider::new();
        let (view, tx) = open_recording_view(vc, "s-1", "codex", adapter);
        let send = |deltas: Vec<Delta>| {
            tx.unbounded_send(provider::ProviderEvent::Deltas { session_id: Some("s-1".to_owned()), deltas }).expect("lane open");
        };
        let assistant = |id: &str| Delta::TurnStarted { turn: Turn::Assistant { id: id.into(), blocks: Vec::new(), meta: TurnMeta::default(), timestamp: None } };
        let user = |id: &str| Delta::TurnStarted { turn: Turn::User { id: id.into(), text: "next".into(), attachments: Vec::new(), mentions: Vec::new(), timestamp: None } };
        let text = |turn: &str| Delta::BlockAdded { turn_id: turn.into(), block: Block::Text { text: "done".into(), streaming: false } };
        // A replayed history in one batch: the steer splits its turn.
        send(vec![assistant("h-1"), text("h-1"), user("hu-1"), text("h-1"), Delta::TurnFinished { turn_id: "h-1".into(), meta: TurnMeta::default() }]);
        vc.run_until_parked();
        // A finished live turn, then the next message: no split either.
        send(vec![assistant("a-1")]);
        vc.run_until_parked();
        send(vec![text("a-1"), Delta::TurnFinished { turn_id: "a-1".into(), meta: TurnMeta::default() }]);
        vc.run_until_parked();
        send(vec![user("u-2")]);
        vc.run_until_parked();
        // A running turn whose echo is followed by a new turn of its own
        // (no work after the steer in this turn): the empty part leaves.
        send(vec![assistant("a-3")]);
        vc.run_until_parked();
        send(vec![text("a-3")]);
        vc.run_until_parked();
        send(vec![user("u-3")]);
        vc.run_until_parked();
        send(vec![Delta::TurnFinished { turn_id: "a-3".into(), meta: TurnMeta::default() }]);
        vc.run_until_parked();
        vc.update(|_, cx| {
            let order: Vec<String> = view.read(cx).rt(cx).session().expect("session").turns.iter().map(|t| t.id().to_owned()).collect();
            assert_eq!(order, vec!["h-1", "hu-1", "h-1~steer-1", "a-1", "u-2", "a-3", "u-3"], "only the replayed steer has a part: {order:?}");
        });
    }

    /// docs/90 1.5 (F-073b): a tap parked during a turn that then finishes
    /// without its card settling — a gate Codex dropped, an interrupt —
    /// leaves with the turn: the session no longer waits on the person, the
    /// next plain wait reads Working, and a card still pending says it was
    /// withdrawn.
    #[gpui::test]
    fn a_finished_turn_takes_its_unanswered_taps_with_it(cx: &mut gpui::TestAppContext) {
        use aui_protocol::{Delta, Turn, TurnMeta};
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (adapter, _handle) = RecordingProvider::new();
        let (view, tx) = open_recording_view(vc, "s-1", "codex", adapter);
        let deltas = |deltas: Vec<Delta>| provider::ProviderEvent::Deltas { session_id: Some("s-1".to_owned()), deltas };
        tx.unbounded_send(deltas(vec![Delta::TurnStarted { turn: Turn::Assistant { id: "t-1".into(), blocks: Vec::new(), meta: TurnMeta::default(), timestamp: None } }])).expect("open");
        vc.run_until_parked();
        for id in ["tap-carded", "tap-bare"] {
            tx.unbounded_send(provider::ProviderEvent::ApprovalRequested {
                session_id: "s-1".to_owned(),
                approval_id: id.to_owned(),
                headline: "Use baaz/session_search?".to_owned(),
                options: provider::ApprovalOption::of_choices(&provider_codex::fold::codex_choices(true)),
            })
            .expect("open");
        }
        tx.unbounded_send(deltas(vec![Delta::BlockAdded {
            turn_id: "t-1".into(),
            block: aui_protocol::Block::Approval {
                id: "tap-carded".to_owned(),
                tool: "baaz/session_search".to_owned(),
                command: "session_search".to_owned(),
                reason: String::new(),
                cwd: String::new(),
                capabilities: Vec::new(),
                scope: aui_protocol::ApprovalScope::ThisCommand,
                body_kind: aui_protocol::ApprovalBodyKind::Command,
                state: aui_protocol::ApprovalState::Pending,
                rule: None,
                choices: Vec::new(),
                stages: Vec::new(),
                current_stage: None,
                badges: aui_protocol::ApprovalBadges::default(),
                feedback: None,
                resolved_by: None,
                changes: Vec::new(),
            },
        }]))
        .expect("open");
        vc.run_until_parked();
        vc.update(|_, cx| assert_eq!(view.read(cx).rt(cx).waiting_on_you(), Some((2, 0)), "both wait while the turn runs"));
        tx.unbounded_send(deltas(vec![Delta::TurnFinished { turn_id: "t-1".into(), meta: TurnMeta::default() }])).expect("open");
        vc.run_until_parked();
        vc.update(|_, cx| {
            let rt = view.read(cx).rt(cx);
            assert_eq!(rt.waiting_on_you(), None, "nothing waits on the person once the turn ended");
            assert!(rt.external_approvals.ids().is_empty(), "every tap left");
            let card = rt.session().expect("session").turns[0].blocks()[0].clone();
            assert!(matches!(card, aui_protocol::Block::Approval { state: aui_protocol::ApprovalState::Cancelled { .. }, .. }), "the pending card says withdrawn: {card:?}");
        });
    }

    #[gpui::test]
    fn one_batch_with_two_echoes_reconciles_both_pending(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (adapter, _handle) = RecordingProvider::new();
        let (view, tx) = open_recording_view(vc, "s-1", "codex", adapter);
        vc.update(|_, cx| view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.send_text("first".to_owned(), cx))));
        vc.run_until_parked();
        vc.update(|_, cx| view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.send_text("second".to_owned(), cx))));
        vc.run_until_parked();
        assert_eq!(user_turns(&view, vc).len(), 2, "two sends fold two bubbles");
        vc.update(|_, _| {
            tx.unbounded_send(provider::ProviderEvent::Deltas {
                session_id: Some("s-1".to_owned()),
                deltas: vec![
                    aui_protocol::Delta::TurnStarted {
                        turn: aui_protocol::Turn::User {
                            id: "u-1".to_owned(),
                            text: "first".to_owned(),
                            attachments: Vec::new(),
                            mentions: Vec::new(),
                            timestamp: None,
                        },
                    },
                    aui_protocol::Delta::TurnStarted {
                        turn: aui_protocol::Turn::User {
                            id: "u-2".to_owned(),
                            text: "second".to_owned(),
                            attachments: Vec::new(),
                            mentions: Vec::new(),
                            timestamp: None,
                        },
                    },
                ],
            })
            .expect("the lane channel is open");
        });
        vc.run_until_parked();
        let users = user_turns(&view, vc);
        assert_eq!(users.len(), 2, "both echoes replace, never append, drew {users:?}");
        vc.update(|_, cx| {
            assert!(
                view.read(cx).rt(cx).pending_optimistic.is_empty(),
                "no pending optimistic turn is left behind"
            );
        });
    }

    /// X1b.4: a handoff pack submit stays busy until the provider's first
    /// event and folds no duplicate user turn — the echo lands the one
    /// bubble (the short summary), the finish idles the view.
    #[gpui::test]
    fn pack_submit_busy_until_first_event_without_duplicate(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (adapter, _handle) = RecordingProvider::new();
        let (view, tx) = open_recording_view(vc, "s-1", "codex", adapter);
        vc.update(|_, cx| {
            view.update(cx, |view, cx| {
                view.runtime().clone().update(cx, |rt, cx| rt.submit_pack("PACK-BODY".to_owned(), "pack summary".to_owned(), cx))
            })
        });
        vc.run_until_parked();
        // Deliberately no `drain_recording`: the ack is in, no provider
        // event has reached the lane yet.
        vc.update(|_, cx| {
            assert!(view.read(cx).rt(cx).busy(), "the pack works until the provider speaks");
        });
        assert!(user_turns(&view, vc).is_empty(), "the pack folds no bubble of its own");
        drain_recording(&view, &tx, vc);
        let users = user_turns(&view, vc);
        assert_eq!(users.len(), 1, "the echo lands the one bubble, drew {users:?}");
        assert_eq!(users[0].1, "pack summary", "the bubble shows the short summary");
        vc.update(|_, cx| {
            assert!(view.read(cx).rt(cx).busy(), "the open turn works");
        });
        let running = vc.update(|_, cx| {
            view.read(cx).rt(cx).running.as_ref().map(|r| r.turn_id.clone()).expect("a running turn id")
        });
        vc.update(|_, _| {
            tx.unbounded_send(provider::ProviderEvent::Deltas {
                session_id: Some("s-1".to_owned()),
                deltas: vec![aui_protocol::Delta::TurnFinished {
                    turn_id: running,
                    meta: aui_protocol::TurnMeta::default(),
                }],
            })
            .expect("the lane channel is open");
        });
        vc.run_until_parked();
        vc.update(|_, cx| {
            assert!(!view.read(cx).rt(cx).busy(), "the finished pack turn drops the stop button");
        });
        assert_eq!(user_turns(&view, vc).len(), 1, "the finish keeps the one bubble");
    }

    // ------------------------------------- live 2026-10-17: a settled field

    /// A window whose root is the real application, with the bound keymap,
    /// showing a provider lane over the recording double — so keys travel
    /// the real dispatch path: the composer holder's key context, the
    /// `SendTurn` / `ConfirmField` bindings and their handlers.
    fn keyed_lane<'a>(
        cx: &'a mut gpui::TestAppContext,
        sandbox: &crate::providers::TestEnvSandbox,
        provider_id: &str,
    ) -> (
        &'a mut gpui::VisualTestContext,
        Entity<SessionView>,
        futures::channel::mpsc::UnboundedSender<provider::ProviderEvent>,
        RecordingHandle,
    ) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        cx.update(crate::app::bind_keys);
        let args = crate::Args::test(sandbox.state_dir());
        let (baaz, vc) = cx.add_window_view(|window, cx| {
            crate::app::Harness::new(args, crate::runtime::CaptureToken::default(), window, cx)
        });
        vc.run_until_parked();
        let (adapter, handle) = RecordingProvider::new();
        let (view, tx) = open_recording_view(vc, "s-1", provider_id, adapter);
        vc.update(|window, cx| baaz.update(cx, |harness, cx| {
            // Past the login screen to the shell, which draws the centre.
            harness.args.login = crate::LoginSample::SignedIn;
            harness.apply_login_sample(window, cx);
            harness.active = Some(view.clone());
            cx.notify();
        }));
        vc.update(|window, cx| view.update(cx, |view, cx| view.focus_composer(window, cx)));
        vc.run_until_parked();
        (vc, view, tx, handle)
    }

    /// The pending card of the live repro: a command whose Deny opens the
    /// "Why not?" field, plus the tap the provider parks beside it.
    fn deliver_deny_with_reason_card(
        tx: &futures::channel::mpsc::UnboundedSender<provider::ProviderEvent>,
        vc: &mut gpui::VisualTestContext,
    ) {
        use aui_protocol::Delta;
        let mut deltas = pending_write_deltas();
        if let Some(Delta::BlockAdded { block: Block::Approval { choices, .. }, .. }) = deltas.get_mut(1) {
            choices[1].accepts_feedback = true;
        }
        tx.unbounded_send(provider::ProviderEvent::Deltas { session_id: Some("s-1".to_owned()), deltas })
            .expect("the lane channel is open");
        tx.unbounded_send(provider::ProviderEvent::ApprovalRequested {
            session_id: "s-1".to_owned(),
            approval_id: "ap-1".to_owned(),
            headline: "/tmp/probe/note.txt".to_owned(),
            options: provider::ApprovalOption::of_choices(&provider_codex::fold::codex_choices(true)),
        })
        .expect("the lane channel is open");
        vc.run_until_parked();
    }

    #[gpui::test]
    fn evicted_view_reopens_with_card_text_and_ticked_answers(cx: &mut gpui::TestAppContext) {
        let state = hermetic_state("evicted-card");
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let harness = boot_harness(vc, &state.2);
        let (adapter, _handle) = RecordingProvider::new();
        let (view, tx) = open_recording_view(vc, "s-1", "codex", adapter);
        deliver_deny_with_reason_card(&tx, vc);
        let mut deltas = question_deltas();
        if let Delta::BlockAdded { block: Block::Question { multi, .. }, .. } = &mut deltas[1] {
            *multi = true;
        }
        tx.unbounded_send(provider::ProviderEvent::Deltas { session_id: Some("s-1".into()), deltas }).unwrap();
        vc.run_until_parked();
        let weak = view.downgrade();
        vc.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.refresh_render_cache(cx);
                v.select_option("q-1".into(), 0, cx);
                v.select_option("q-1".into(), 1, cx);
                v.clarify_question("q-1".into(), window, cx);
                v.step_feedback("Either region works.", window, cx).unwrap();
                v.toggle_feedback("ap-1".into(), Some("decline".into()), window, cx);
                v.step_feedback("Keep the existing file.", window, cx).unwrap();
            });
            harness.update(cx, |h, cx| {
                h.registry.park("s-1".into(), view, cx);
                let drafts = h.registry.parked_with_words(cx);
                assert!(h.registry.evict_idle(&drafts, 0, cx).is_empty());
                assert!(h.registry.parked("s-1").is_none(), "the cap evicted the view");
            });
        });
        vc.run_until_parked();
        assert!(weak.upgrade().is_none());
        vc.update(|window, cx| harness.update(cx, |h, cx| {
            let (runtime, parked) = h.registry.take("s-1").expect("the waiting session survived");
            assert!(parked.is_none());
            let host = SessionHost {
                provider_id: "codex".into(), workspace: runtime.read(cx).workspace.clone(),
                overlays: h.overlays.clone(), capture: Default::default(), terminal_host: None,
            };
            let reopened = cx.new(|cx| SessionView::over(runtime, host, window, cx));
            reopened.update(cx, |v, cx| {
                v.refresh_render_cache(cx);
                let cards = v.card_intents(window, cx);
                assert_eq!(cards.feedback_text, "Keep the existing file.");
                assert_eq!(cards.feedback_open, Some(("ap-1".into(), "decline".into())));
                assert_eq!(cards.clarify_open.as_deref(), Some("q-1"));
                assert_eq!(v.clarify.read(cx).value().to_string(), "Either region works.");
                assert_eq!(cards.selections.get("q-1"), Some(&vec![0, 1]));
            });
        }));
        restore_state(state);
    }

    /// The provider settles the denial and finishes the turn, as Claude
    /// Code does after a deny: the card leaves `Pending`, the turn ends.
    fn settle_denied(
        tx: &futures::channel::mpsc::UnboundedSender<provider::ProviderEvent>,
        vc: &mut gpui::VisualTestContext,
    ) {
        use aui_protocol::{ApprovalState, Delta};
        let mut card = write_card(ApprovalState::Denied);
        if let Block::Approval { choices, .. } = &mut card {
            choices[1].accepts_feedback = true;
        }
        tx.unbounded_send(provider::ProviderEvent::Deltas {
            session_id: Some("s-1".to_owned()),
            deltas: vec![
                Delta::BlockUpdated { turn_id: "a-1".to_owned(), block_index: 0, block: card },
                Delta::TurnFinished { turn_id: "a-1".to_owned(), meta: aui_protocol::TurnMeta::default() },
            ],
        })
        .expect("the lane channel is open");
        vc.run_until_parked();
    }

    fn submitted_texts(handle: &RecordingHandle) -> Vec<String> {
        handle
            .commands_of("submit-input")
            .into_iter()
            .filter_map(|command| match command {
                provider::Command::SubmitInput { parts, .. } => Some(
                    parts
                        .iter()
                        .filter_map(|part| match part {
                            provider::SubmissionPart::Text(text) => Some(text.clone()),
                            provider::SubmissionPart::Image { .. } => None,
                        })
                        .collect::<String>(),
                ),
                _ => None,
            })
            .collect()
    }

    fn decisions(handle: &RecordingHandle) -> Vec<(String, Option<String>)> {
        handle
            .received()
            .into_iter()
            .filter_map(|command| match command {
                provider::Command::DecideApproval { choice, feedback, .. } => Some((choice, feedback)),
                _ => None,
            })
            .collect()
    }

    /// Live 2026-10-17 (Claude Code, Ask): Deny opened "Why not?", ⏎ in
    /// the empty field sent the denial — and the field stayed armed, so
    /// every later ⏎ in the composer re-sent that settled decision
    /// ("unknown approval …") instead of the typed message. With real
    /// keys through the application's keymap: the field's ⏎ decides once
    /// and closes the field, and the next message ⏎ sends. Codex rides
    /// the same provider-lane path, so it runs the same script.
    #[gpui::test]
    fn claude_deny_with_reason_by_enter_then_the_next_enter_sends(cx: &mut gpui::TestAppContext) {
        deny_with_reason_by_enter_then_the_next_enter_sends(cx, "claude-code");
    }

    /// [`claude_deny_with_reason_by_enter_then_the_next_enter_sends`] on
    /// the Codex lane, which shares the inline-card decision path.
    #[gpui::test]
    fn codex_deny_with_reason_by_enter_then_the_next_enter_sends(cx: &mut gpui::TestAppContext) {
        deny_with_reason_by_enter_then_the_next_enter_sends(cx, "codex");
    }

    fn deny_with_reason_by_enter_then_the_next_enter_sends(cx: &mut gpui::TestAppContext, provider_id: &str) {
        {
            let sandbox = crate::providers::TestEnvSandbox::enter(&format!("deny-reason-{provider_id}"));
            let (vc, view, tx, handle) = keyed_lane(cx, &sandbox, provider_id);
            deliver_deny_with_reason_card(&tx, vc);
            // Deny: the card's first press opens the field and focuses it.
            vc.update(|window, cx| {
                view.update(cx, |view, cx| view.toggle_feedback("ap-1".to_owned(), Some("decline".to_owned()), window, cx));
            });
            vc.run_until_parked();
            assert!(vc.update(|_, cx| view.read(cx).card_field_open()), "{provider_id}: Deny opens the reason field");
            vc.simulate_keystrokes("enter");
            vc.run_until_parked();
            assert_eq!(decisions(&handle), [("decline".to_owned(), None)], "{provider_id}: ⏎ in the empty field denies once");
            vc.update(|window, cx| {
                let view = view.read(cx);
                assert!(!view.card_field_open(), "{provider_id}: the decision closes the field");
                assert!(view.composer_focused(window, cx), "{provider_id}: the keyboard is back in the composer");
            });
            settle_denied(&tx, vc);
            // The live repro's next step: a new message, ⏎.
            vc.simulate_input("next message");
            vc.simulate_keystrokes("enter");
            vc.run_until_parked();
            assert_eq!(submitted_texts(&handle), ["next message"], "{provider_id}: ⏎ in the composer sends the message");
            assert_eq!(decisions(&handle).len(), 1, "{provider_id}: the settled approval is never decided again");
            vc.update(|_, cx| {
                let view = view.read(cx);
                assert_eq!(view.draft_text(cx), "", "{provider_id}: the sent words leave the composer");
                assert!(view.rt(cx).banner_text().is_none(), "{provider_id}: no refusal banner, drew {:?}", view.rt(cx).banner_text());
                assert!(!view.card_has_keys(cx), "{provider_id}: a settled card holds no keys");
            });
            drop(sandbox);
        }
    }

    /// The floating stack (status, banners) rides the composer band's
    /// measured height even when the column was built before the band was
    /// measured — a window whose frame source was stopped (display asleep)
    /// draws its first column at inset 0 and measures the band inside that
    /// same draw. That in-draw notify used to be dropped, so every later
    /// draw reused the cached column and the lost banner sat behind the
    /// composer (`child-lost-banner`, 2026-11-16).
    #[gpui::test]
    fn the_stack_clears_the_band_measured_inside_a_draw(cx: &mut gpui::TestAppContext) {
        let sandbox = crate::providers::TestEnvSandbox::enter("stack-clears-band");
        let (vc, view, _tx, _handle) = keyed_lane(cx, &sandbox, "codex");
        vc.update(|_, cx| view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.step_child_lost(cx)))).expect("the child loss lands");
        // The column rebuilt with no band measured yet, then the frames a
        // capture draws by hand with nothing else waking the window.
        vc.update(|_, cx| {
            view.update(cx, |view, cx| {
                view.list.bottom_inset = 0.0;
                cx.notify();
            })
        });
        for _ in 0..3 {
            vc.update(|window, cx| window.draw(cx).clear(cx));
            vc.run_until_parked();
        }
        let inset = vc.update(|_, cx| view.read(cx).list.bottom_inset);
        assert!(inset > 0.0, "the band measured itself");
        let stack = vc.debug_bounds("session-stack").expect("the stack draws");
        let window_h = vc.update(|window, _| f32::from(window.viewport_size().height));
        let stack_bottom = f32::from(stack.bottom());
        assert!(
            (stack_bottom - (window_h - inset)).abs() < 1.0,
            "the stack ends on the band ({stack_bottom} vs {} = {window_h} - {inset})",
            window_h - inset
        );
    }

    /// ⏎ in the composer with words in it always sends, even while a card
    /// field stands open (the reader clicked back into the composer), and
    /// a field whose card settled without the press closing it (a
    /// resolution from elsewhere) is dropped rather than left armed.
    #[gpui::test]
    fn enter_in_the_composer_sends_with_a_card_field_open(cx: &mut gpui::TestAppContext) {
        let sandbox = crate::providers::TestEnvSandbox::enter("composer-wins-enter");
        let (vc, view, tx, handle) = keyed_lane(cx, &sandbox, "claude-code");
        deliver_deny_with_reason_card(&tx, vc);
        vc.update(|window, cx| {
            view.update(cx, |view, cx| view.toggle_feedback("ap-1".to_owned(), Some("decline".to_owned()), window, cx));
        });
        vc.run_until_parked();
        vc.update(|window, cx| view.update(cx, |view, cx| view.focus_composer(window, cx)));
        vc.simulate_input("words first");
        vc.simulate_keystrokes("enter");
        vc.run_until_parked();
        // docs/90 7.3: the card's turn is running and Claude Code's steering
        // is Emulated, so the composer's ⏎ queues the words for the next
        // turn (held, not written to the CLI) — still the composer's, never
        // the card's.
        let held = |vc: &mut gpui::VisualTestContext| -> Vec<String> {
            vc.update(|_, cx| view.read(cx).rt(cx).held.iter().map(|held| held.text.clone()).collect())
        };
        assert_eq!(held(vc), ["words first"], "⏎ in the composer takes the words, field open or not");
        assert!(decisions(&handle).is_empty(), "the composer's ⏎ never answers the card");
        // The card settles from elsewhere: its field cannot outlive it.
        settle_denied(&tx, vc);
        assert!(!vc.update(|_, cx| view.read(cx).card_field_open()), "a settled card's field is dropped");
        vc.simulate_input("and again");
        vc.simulate_keystrokes("enter");
        vc.run_until_parked();
        // The settled card ended its turn: the held words went as the next
        // turn, and the new ones follow them.
        assert!(held(vc).is_empty());
        assert_eq!(submitted_texts(&handle), ["words first", "and again"]);
        assert!(decisions(&handle).is_empty());
    }

    /// A provider that answers a decision with "unknown approval" holds no
    /// pending request under that id, so nothing will ever settle it: the
    /// card drops locally (settled, no tap, no keys, no banner) instead of
    /// staying armed for the next ⏎.
    #[gpui::test]
    fn an_unknown_approval_answer_drops_the_card(cx: &mut gpui::TestAppContext) {
        use aui_protocol::ApprovalState;
        let sandbox = crate::providers::TestEnvSandbox::enter("unknown-approval-drop");
        let (vc, view, tx, handle) = keyed_lane(cx, &sandbox, "claude-code");
        deliver_deny_with_reason_card(&tx, vc);
        // The provider already forgot it (answered elsewhere, child gone).
        handle.inner.state.lock().expect("recording mutex").decided.insert("ap-1".to_owned());
        assert!(vc.update(|_, cx| view.read(cx).card_has_keys(cx)), "the pending card holds ⏎ on an empty composer");
        vc.update(|window, cx| view.update(cx, |view, cx| view.focus_composer(window, cx)));
        vc.simulate_keystrokes("enter");
        vc.run_until_parked();
        assert_eq!(decisions(&handle), [("accept".to_owned(), None)], "⏎ on the empty composer answers the card");
        assert_eq!(
            inline_approvals(&view, vc),
            [ApprovalState::Cancelled { reason: Some("Claude Code withdrew it".to_owned()) }],
            "the unknown card settles locally as not run, never as the person's denial"
        );
        vc.update(|_, cx| {
            let view = view.read(cx);
            assert!(view.rt(cx).external_approvals.get("ap-1").is_none(), "the parked tap is gone");
            assert!(!view.card_has_keys(cx), "the dropped card holds no keys");
            assert!(view.rt(cx).banner_text().is_none(), "no refusal banner, drew {:?}", view.rt(cx).banner_text());
        });
        vc.simulate_input("after");
        vc.simulate_keystrokes("enter");
        vc.run_until_parked();
        // docs/90 7.3: the turn still runs on Claude Code (steering
        // Emulated): the words wait for the next turn instead of answering
        // anything.
        assert_eq!(vc.update(|_, cx| view.read(cx).rt(cx).held.iter().map(|held| held.text.clone()).collect::<Vec<_>>()), ["after"]);
        assert_eq!(decisions(&handle).len(), 1, "nothing re-decides the dropped card");
    }

    #[gpui::test]
    fn a_codex_turn_past_its_reply_never_reads_as_memory_reminders(cx: &mut gpui::TestAppContext) {
        // "Finishing up… memory reminders" is Muse's `reminderChild` tail;
        // a Codex turn open past a whole reply never reported one.
        use aui_protocol::{Block, Delta};
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (adapter, _handle) = RecordingProvider::new();
        let (view, tx) = open_recording_view(vc, "s-1", "codex", adapter);
        vc.update(|_, cx| view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.send_text("work".to_owned(), cx))));
        vc.run_until_parked();
        drain_recording(&view, &tx, vc);
        let turn_id = vc.update(|_, cx| view.read(cx).rt(cx).running.as_ref().expect("a running turn").turn_id.clone());
        vc.update(|_, _| {
            tx.unbounded_send(provider::ProviderEvent::Deltas {
                session_id: Some("s-1".to_owned()),
                deltas: vec![Delta::BlockAdded {
                    turn_id,
                    block: Block::Text { text: "done".to_owned(), streaming: false },
                }],
            })
            .expect("the lane channel is open");
        });
        vc.run_until_parked();
        vc.update(|_, cx| view.update(cx, |view, cx| view.refresh_render_cache(cx)));
        vc.update(|_, cx| {
            let view = view.read(cx);
            assert!(view.rt(cx).busy(), "the turn is still open");
            assert!(view.rt(cx).reply_complete_for_running_turn(), "the reply arrived whole");
            assert!(!view.rt(cx).on_reminder_tail(), "only Muse reports a reminder tail");
        });
        // Even after a token reading lands, a Codex turn open past its reply
        // keeps reading as working: the stop button stays, the row too.
        vc.update(|_, _| {
            tx.unbounded_send(provider::ProviderEvent::SessionFacts { session_id: "s-1".into(), side: usage_side(40) })
                .expect("the lane channel is open");
        });
        vc.run_until_parked();
        vc.update(|_, cx| {
            let view = view.read(cx);
            assert!(!view.rt(cx).saving_memories(), "no tail on Codex");
            assert!(view.rt(cx).working(), "Codex still reads working");
        });
    }

    /// Facts carrying a token reading of `total` tokens: a model call ended.
    fn usage_side(total: u64) -> provider::facts::SessionSide {
        provider::facts::SessionSide {
            totals: provider::facts::TokenTotals { prompt_tokens: total / 2, output_tokens: total / 2, total_tokens: total },
            ..Default::default()
        }
    }

    /// A Muse lane with one turn open and its reply whole: `work` sent,
    /// a finished text block on its reply turn. Returns the turn id.
    fn muse_reply_whole(
        vc: &mut gpui::VisualTestContext,
        view: &Entity<SessionView>,
        tx: &futures::channel::mpsc::UnboundedSender<provider::ProviderEvent>,
    ) -> String {
        use aui_protocol::{Block, Delta};
        vc.update(|_, cx| view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.send_text("work".to_owned(), cx))));
        vc.run_until_parked();
        drain_recording(view, tx, vc);
        // Muse reports its turns' lifecycle: `turn/started` arms the row.
        let opened = vc.update(|_, cx| {
            view.read(cx).rt(cx).store.session().and_then(|s| s.turns.last().map(|t| t.id().to_owned())).expect("the reply turn")
        });
        tx.unbounded_send(provider::ProviderEvent::TurnRunning { session_id: "s-1".into(), turn_id: opened })
            .expect("the lane channel is open");
        vc.run_until_parked();
        let turn_id = vc.update(|_, cx| view.read(cx).rt(cx).running.as_ref().expect("a running turn").turn_id.clone());
        vc.update(|_, _| {
            tx.unbounded_send(provider::ProviderEvent::Deltas {
                session_id: Some("s-1".to_owned()),
                deltas: vec![Delta::BlockAdded {
                    turn_id: turn_id.clone(),
                    block: Block::Text { text: "done".to_owned(), streaming: false },
                }],
            })
            .expect("the lane channel is open");
        });
        vc.run_until_parked();
        turn_id
    }

    /// docs/90 12.4 (A-04): what the message carries beside the typed words
    /// (a folded paste, a file, a quote) never sets or offers a goal.
    #[gpui::test]
    fn an_attached_paste_or_quote_sets_no_goal(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (adapter, handle) = RecordingProvider::new();
        let (view, _tx) = open_recording_view(vc, "s-paste-goal", "claude-code", adapter);
        let goal_words = "Keep going until the queue is empty.";
        vc.update(|_, cx| {
            view.read(cx).runtime().clone().update(cx, |rt, cx| {
                rt.attachments.files = vec![baaz_core::attachments::pasted_text("p-1", goal_words)];
                rt.attachments.quotes = vec![crate::session::QuoteDraft { id: "q".into(), text: goal_words.into(), source: None, code: None, span: None, location: None, note: None }];
                rt.send_text("What does this say?".to_owned(), cx);
            })
        });
        vc.run_until_parked();
        let sent = handle
            .received()
            .into_iter()
            .find_map(|command| match command {
                provider::Command::SubmitInput { parts, .. } => Some(format!("{parts:?}")),
                _ => None,
            })
            .expect("the message left");
        assert_eq!(sent.matches(goal_words).count(), 2, "both went with the message: {sent}");
        vc.update(|_, cx| {
            let rt = view.read(cx).rt(cx);
            assert!(rt.goal.is_none() && rt.goal_offer.is_none(), "{:?} {:?}", rt.goal, rt.goal_offer);
        });
    }

    /// docs/90 11.9 (F-148): a message that is only a long paste says the
    /// pasted words everywhere a person reads it — the bubble, what the
    /// provider is told to show, the title — while the model still gets the
    /// line that frames the file.
    #[gpui::test]
    fn a_pasted_brief_is_named_and_drawn_by_its_own_words(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (adapter, handle) = RecordingProvider::new();
        let (view, _tx) = open_recording_view(vc, "s-paste", "claude-code", adapter);
        let brief = "Build habit packs for Tally\nEach pack is a list of habits";
        vc.update(|_, cx| {
            view.read(cx).runtime().clone().update(cx, |rt, cx| {
                rt.attachments.files = vec![baaz_core::attachments::pasted_text("p-1", brief)];
                rt.send_text(String::new(), cx);
            })
        });
        vc.run_until_parked();
        let (parts, display) = handle
            .received()
            .into_iter()
            .find_map(|command| match command {
                provider::Command::SubmitInput { parts, display_text, .. } => Some((parts, display_text)),
                _ => None,
            })
            .expect("the message left");
        assert_eq!(display.as_deref(), Some(brief));
        assert!(matches!(&parts[0], provider::SubmissionPart::Text(text) if text.starts_with("--- file: Pasted text ---\nBuild habit packs")), "{parts:?}");
        assert!(!parts.iter().skip(1).any(|part| matches!(part, provider::SubmissionPart::Text(text) if text.contains("habit packs"))), "the words go once: {parts:?}");
        let (bubble, title) = vc.update(|_, cx| {
            let rt = view.read(cx).rt(cx);
            let bubble = rt.store.session().and_then(|session| session.turns.iter().find_map(|turn| match turn {
                aui_protocol::Turn::User { text, .. } => Some(text.clone()),
                _ => None,
            }));
            (bubble, rt.first_user_title())
        });
        assert_eq!(bubble.as_deref(), Some(brief));
        assert_eq!(title.as_deref(), Some("Build habit packs for Tally"));
    }

    /// docs/90 11.9 (F-147): two silent minutes over a provider's own open
    /// call read "Waiting on <provider>" with Stop; a fresh event, a call
    /// Baaz itself answers, or a question to the person does not.
    #[gpui::test]
    fn a_silent_open_call_says_what_it_waits_on_and_offers_stop(cx: &mut gpui::TestAppContext) {
        use aui_protocol::{Block, Delta, ToolBody, ToolKind, ToolStatus};
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (adapter, handle) = RecordingProvider::new();
        let (view, tx) = open_recording_view(vc, "s-1", "muse", adapter);
        let turn_id = muse_reply_whole(vc, &view, &tx);
        let call = |kind: ToolKind| Block::ToolCall {
            id: "c-1".to_owned(),
            kind,
            verb: "Running".to_owned(),
            target: "find ~ -maxdepth 4".to_owned(),
            status: ToolStatus::Running,
            duration_ms: None,
            body: ToolBody::Shell { output_lines: Vec::new(), exit_code: None, live: true },
            diff_stat: None,
        };
        let deltas = |delta: Delta| provider::ProviderEvent::Deltas { session_id: Some("s-1".to_owned()), deltas: vec![delta] };
        tx.unbounded_send(deltas(Delta::BlockAdded { turn_id: turn_id.clone(), block: call(ToolKind::Shell) })).expect("open");
        vc.run_until_parked();
        let row = |vc: &mut gpui::VisualTestContext, silent_ms: i64| {
            vc.update(|_, cx| {
                view.update(cx, |view, cx| {
                    view.runtime().clone().update(cx, |rt, _| rt.last_event_ms = baaz_core::clock::now_ms() as i64 - silent_ms);
                    view.refresh_render_cache(cx);
                    view.inline_progress(cx)
                })
            })
        };
        assert!(row(vc, 60_000).is_none(), "the call's own row says it runs");
        let waiting = row(vc, 121_000).expect("two silent minutes");
        assert_eq!(waiting.phase, "Waiting on Muse");
        let stop = waiting.stop.expect("with Stop");
        vc.update(|_, cx| stop(cx));
        vc.run_until_parked();
        assert!(
            handle.received().iter().any(|command| matches!(command, provider::Command::InterruptTurn { .. })),
            "Stop stops the turn"
        );
        let again = turn_id.clone();
        // A call Baaz answers (its tools) is not the provider's silence.
        let index = vc.update(|_, cx| view.read(cx).rt(cx).store.session().and_then(|s| s.turn(&turn_id)).map(|t| t.blocks().len() - 1)).expect("the call");
        let mcp = call(ToolKind::Mcp { server: "baaz".into(), tool: "task_wait".into() });
        tx.unbounded_send(deltas(Delta::BlockUpdated { turn_id: again.clone(), block_index: index, block: mcp })).expect("open");
        vc.run_until_parked();
        assert!(row(vc, 121_000).is_none_or(|row| row.stop.is_none()));
        // With nothing running, the provider owes the next words (F-374).
        let done = match call(ToolKind::Shell) {
            Block::ToolCall { id, kind, verb, target, body, .. } => Block::ToolCall { id, kind, verb, target, status: ToolStatus::Success, duration_ms: Some(1), body, diff_stat: None },
            other => other,
        };
        tx.unbounded_send(deltas(Delta::BlockUpdated { turn_id: again, block_index: index, block: done })).expect("open");
        vc.run_until_parked();
        assert_eq!(row(vc, 121_000).expect("a stalled service").phase, "Waiting on Muse");
    }

    /// Owner 2026-10-30: a Muse reply that is whole reads as a finished
    /// turn while Muse saves memories before `turn/completed` — no working
    /// row, a sendable composer, a quiet note — and the row re-reads.
    /// A whole reply alone is not enough: until a token reading says the
    /// model call ended, the model may still be composing a tool call.
    #[gpui::test]
    fn a_muse_reply_done_reads_finished_while_the_turn_stays_open(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (adapter, _handle) = RecordingProvider::new();
        let (view, tx) = open_recording_view(vc, "s-1", "muse", adapter);
        let seen = std::rc::Rc::new(std::cell::Cell::new(0usize));
        let seen_in = seen.clone();
        let _sub = vc.update(|_, cx| {
            cx.subscribe(&view.read(cx).runtime().clone(), move |_, event: &super::super::SessionEvent, _| {
                if matches!(event, super::super::SessionEvent::ReplyComplete { .. }) {
                    seen_in.set(seen_in.get() + 1);
                }
            })
        });
        muse_reply_whole(vc, &view, &tx);
        vc.update(|_, cx| {
            let view = view.read(cx);
            assert!(!view.rt(cx).saving_memories(), "no token reading yet: the call may still be composing a tool call");
            assert!(view.rt(cx).working());
        });
        // F-176: the call ended asking for a tool Muse is still reviewing.
        vc.update(|_, _| {
            let side = provider::facts::SessionSide { calls_tools: true, ..usage_side(20) };
            tx.unbounded_send(provider::ProviderEvent::SessionFacts { session_id: "s-1".into(), side }).expect("the lane channel is open");
        });
        vc.run_until_parked();
        vc.update(|_, cx| assert!(view.read(cx).rt(cx).working(), "the turn goes on"));
        vc.update(|_, _| {
            tx.unbounded_send(provider::ProviderEvent::SessionFacts { session_id: "s-1".into(), side: usage_side(40) })
                .expect("the lane channel is open");
        });
        vc.run_until_parked();
        vc.update(|_, cx| view.update(cx, |view, cx| view.refresh_render_cache(cx)));
        vc.update(|_, cx| {
            let view = view.read(cx);
            assert!(view.rt(cx).busy(), "the turn itself is still open");
            assert!(view.rt(cx).saving_memories(), "Muse is saving memories");
            assert!(!view.rt(cx).working(), "the reply reads as a finished turn: send, not stop");
            assert!(view.inline_progress(cx).is_none(), "no working row in the transcript");
            assert!(view.render_status(cx).is_some(), "the quiet note stands by the composer");
        });
        assert_eq!(seen.get(), 1, "the row is told once, on the edge");
    }

    /// A send during the tail is queued by Muse, reads as the person's
    /// bubble at once (no queue-strip row), and starts when Muse completes
    /// the turn — submitted exactly once, one bubble.
    #[gpui::test]
    fn a_send_during_the_muse_tail_queues_and_goes_out_on_settle_once(cx: &mut gpui::TestAppContext) {
        use aui_protocol::Turn;
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (adapter, handle) = RecordingProvider::new();
        handle.queue_while_open();
        let (view, tx) = open_recording_view(vc, "s-1", "muse", adapter);
        let first = muse_reply_whole(vc, &view, &tx);
        vc.update(|_, _| {
            tx.unbounded_send(provider::ProviderEvent::SessionFacts { session_id: "s-1".into(), side: usage_side(40) })
                .expect("the lane channel is open");
        });
        vc.run_until_parked();
        assert!(vc.update(|_, cx| view.read(cx).rt(cx).saving_memories()));
        vc.update(|_, cx| view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.send_text("next".to_owned(), cx))));
        vc.run_until_parked();
        drain_recording(&view, &tx, vc);
        let user_bubbles = |vc: &mut gpui::VisualTestContext| {
            vc.update(|_, cx| {
                view.read(cx)
                    .rt(cx).store
                    .session()
                    .map(|s| s.turns.iter().filter(|t| matches!(t, Turn::User { text, .. } if text == "next")).count())
                    .unwrap_or(0)
            })
        };
        assert_eq!(submitted_texts(&handle), ["work", "next"]);
        assert_eq!(user_bubbles(vc), 1, "the queued words read as the person's bubble at once");
        assert!(
            vc.update(|_, cx| view.update(cx, |view, cx| view.render_queue(cx).is_none())),
            "no queue-strip row: the bubble stands for it"
        );
        vc.update(|_, cx| {
            let view = view.read(cx);
            assert_eq!(view.rt(cx).store.side().queued.len(), 1, "Muse holds it in its queue");
            assert!(!view.rt(cx).working(), "still the finished turn, still sendable");
            assert_eq!(view.rt(cx).running.as_ref().map(|r| r.turn_id.clone()), Some(first.clone()));
        });
        // Muse completes the turn: the queued submit starts.
        handle.complete_open_turn();
        drain_recording(&view, &tx, vc);
        vc.update(|_, cx| view.update(cx, |view, cx| view.refresh_render_cache(cx)));
        assert_eq!(submitted_texts(&handle), ["work", "next"], "submitted exactly once");
        assert_eq!(user_bubbles(vc), 1, "the echo replaced the bubble in place");
        vc.update(|_, cx| {
            let view = view.read(cx);
            let running = view.rt(cx).running.as_ref().map(|r| r.turn_id.clone());
            assert!(running.is_some() && running != Some(first.clone()), "the queued turn runs now");
            assert!(view.rt(cx).working(), "and reads as working");
            assert!(!view.rt(cx).saving_memories());
            assert!(view.rt(cx).pending_optimistic.is_empty(), "no bubble left waiting");
        });
    }

    /// docs/90 F-268 (Phase 6, B8 live on Muse): a plan asked for while
    /// another turn runs waits for a turn of its own, and one queued behind
    /// the tail is still a plan: both end on the plan card.
    #[gpui::test]
    fn a_plan_asked_for_before_the_last_turn_ended_is_still_a_plan(cx: &mut gpui::TestAppContext) {
        // Its own state: the shown words are kept by session and turn id.
        let _sandbox = crate::providers::TestEnvSandbox::enter("plan-before-turn-end");
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let (adapter, handle) = RecordingProvider::new();
        handle.queue_while_open();
        let (view, tx) = open_recording_view(vc, "s-1", "muse", adapter);
        let ask = |vc: &mut gpui::VisualTestContext, words: &str| {
            vc.update(|_, cx| view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.submit_or_steer(words.to_owned(), cx))));
            vc.run_until_parked();
            drain_recording(&view, &tx, vc);
        };
        muse_reply_whole(vc, &view, &tx);
        vc.update(|_, cx| view.update(cx, |view, cx| view.runtime().as_mut(cx).plan = true));
        assert_eq!(vc.update(|_, cx| view.read(cx).rt(cx).enter_hint()), Some("\u{23ce} queues for the next turn"));
        ask(vc, "plan one");
        assert!(handle.commands_of("steer-input").is_empty(), "a plan is not added to the running turn");
        assert_eq!(vc.update(|_, cx| view.read(cx).rt(cx).held.len()), 1, "it waits in the strip");
        handle.complete_open_turn();
        drain_recording(&view, &tx, vc);
        assert_eq!(submitted_texts(&handle).len(), 2, "and goes out as its own turn");
        drain_recording(&view, &tx, vc);
        vc.update(|_, cx| assert_eq!(view.read(cx).rt(cx).plan_turns.len(), 1, "a plan turn"));
        // The reply is whole and Muse saves memories: a second one queues.
        vc.update(|_, cx| view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.submit_on_provider("plan two".to_owned(), cx))));
        vc.run_until_parked();
        drain_recording(&view, &tx, vc);
        vc.update(|_, cx| assert_eq!(view.read(cx).rt(cx).plan_turns.len(), 2, "both are plans"));
    }

    // ------------------------------------- task 4.1: the layout global

    /// Counts `entity`'s notifies from now on (keep the subscription alive).
    fn count_notifies<T: 'static>(
        vc: &mut gpui::VisualTestContext,
        entity: &Entity<T>,
    ) -> (std::rc::Rc<std::cell::Cell<u32>>, gpui::Subscription) {
        let count = std::rc::Rc::new(std::cell::Cell::new(0u32));
        let watch = vc.update(|_, cx| {
            let count = count.clone();
            cx.observe(entity, move |_, _| count.set(count.get() + 1))
        });
        (count, watch)
    }

    /// Task 4.1's "done when": a setting change re-renders its readers with
    /// no manual notify. "Fold finished turns" flipped through the one write
    /// path (`flip_setting` → `Layout::update`, which notifies nothing
    /// itself) refolds the shown view, which re-renders — its virtual list
    /// re-syncs to the new rows, and only render does that — and a parked
    /// view, whose rows are refolded though it never draws. "Show a summary
    /// line" re-renders the cached sidebar pane the same way (the pane
    /// observes the layout global), without touching
    /// the transcripts. Both choices land in `layout.json`.
    #[gpui::test]
    fn a_setting_flip_reaches_every_reader_through_the_layout_global(cx: &mut gpui::TestAppContext) {
        let sandbox = crate::providers::TestEnvSandbox::enter("layout-global-readers");
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let args = crate::Args::test(sandbox.state_dir());
        let (baaz, vc) = cx.add_window_view(|window, cx| {
            crate::app::Harness::new(args, crate::runtime::CaptureToken::default(), window, cx)
        });
        vc.run_until_parked();
        let replay = |vc: &mut gpui::VisualTestContext| {
            let (_folder, events) = super::super::events::bench_support::capture_events("synthetic-full.jsonl");
            vc.update(|window, cx| {
                let host = crate::session::SessionHost {
                    provider_id: "meta".to_owned(),
                    workspace: "/tmp/layout-global-readers".to_owned(),
                    overlays: cx.new(|_| crate::overlays::Overlays::default()),
                    capture: crate::runtime::CaptureToken::default(),
                    terminal_host: None,
                };
                let view = cx.new(|cx| SessionView::new("synthetic-full".to_owned(), host, window, cx));
                view.update(cx, |view, cx| {
                    view.runtime().clone().update(cx, |rt, cx| rt.fold_provider_events(events, cx));
                    view.refresh_render_cache(cx);
                });
                view
            })
        };
        let shown = replay(vc);
        let parked = replay(vc);
        vc.update(|window, cx| {
            baaz.update(cx, |harness, cx| {
                harness.args.login = crate::LoginSample::SignedIn;
                harness.apply_login_sample(window, cx);
                harness.active = Some(shown.clone());
                cx.notify();
            })
        });
        vc.run_until_parked();
        let rows = |vc: &mut gpui::VisualTestContext, view: &Entity<SessionView>| {
            vc.update(|_, cx| {
                let view = view.read(cx);
                (view.list.rows.len(), view.list.list_len, view.list.suffix_inputs.map(|(_, fold)| fold))
            })
        };
        let (folded, drawn, fold) = rows(vc, &shown);
        assert_eq!(fold, Some(true), "the rows start folded (the default)");
        assert_eq!(drawn, folded, "the shown view drew its rows");
        assert_eq!(rows(vc, &parked), (folded, 0, Some(true)), "the parked view holds the same rows, never drawn");

        let (shown_notified, _shown_watch) = count_notifies(vc, &shown);
        let (parked_notified, _parked_watch) = count_notifies(vc, &parked);
        vc.update(|_, cx| baaz.update(cx, |harness, cx| harness.flip_setting("fold_finished_turns", false, cx)));
        vc.run_until_parked();
        let (unfolded, drawn, fold) = rows(vc, &shown);
        assert!(unfolded > folded, "the shown view unfolds its settled turns: {folded} -> {unfolded} rows");
        assert_eq!(fold, Some(false));
        assert_eq!(drawn, unfolded, "the shown view re-rendered: its list synced to the unfolded rows");
        assert!(shown_notified.get() > 0, "the shown view was told");
        assert_eq!(rows(vc, &parked), (unfolded, 0, Some(false)), "the parked view refolded without drawing");
        assert!(parked_notified.get() > 0, "the parked view was told");
        assert!(!crate::layout::read().fold_finished_turns, "the switch is written to layout.json");

        let pane = vc.update(|_, cx| baaz.read(cx).sidebar_pane.clone());
        let (pane_notified, _pane_watch) = count_notifies(vc, &pane);
        let parked_before = parked_notified.get();
        vc.update(|_, cx| baaz.update(cx, |harness, cx| harness.flip_setting("summary_line", true, cx)));
        vc.run_until_parked();
        assert!(pane_notified.get() > 0, "the summary line re-arms the cached sidebar pane");
        assert_eq!(parked_notified.get(), parked_before, "a sidebar switch leaves the transcripts alone");
        assert!(vc.update(|_, cx| crate::layout::Layout::get(cx).summary_line));
        assert!(crate::layout::read().summary_line, "the summary line is written to layout.json");
        drop(sandbox);
    }

    /// docs/90 8.8, F-025 (rule 13): the drop overlay's subtitle says what
    /// the session's provider takes: every one of them takes images.
    #[gpui::test]
    fn the_drop_overlay_says_what_the_provider_takes(cx: &mut gpui::TestAppContext) {
        let sandbox = crate::providers::TestEnvSandbox::enter("drop-subtitle");
        let (vc, view, _tx, _handle) = keyed_lane(cx, &sandbox, "codex");
        let codex = vc.update(|_, cx| view.read(cx).drop_overlay_subtitle(cx));
        assert!(codex.contains("screenshots"), "Codex takes images (F-200): {codex}");
        drop(sandbox);
        let sandbox = crate::providers::TestEnvSandbox::enter("drop-subtitle-cc");
        let (vc, view, _tx, _handle) = keyed_lane(cx, &sandbox, "claude-code");
        let claude = vc.update(|_, cx| view.read(cx).drop_overlay_subtitle(cx));
        assert!(claude.contains("screenshots"), "Claude Code takes images: {claude}");
        drop(sandbox);
    }

    /// docs/90 8.8, F-025 / F-029: while a file drag is over the column the
    /// empty-state hero stands down (the overlay does not dim the sheet, so
    /// their text collided) and comes back when the drag ends; a flag left
    /// standing with no drag in progress — a drag that ended during a
    /// pending session switch never reached `end_drag_over` — comes down on
    /// the next frame.
    #[gpui::test]
    fn the_hero_stands_down_under_a_drag_and_a_stale_flag_clears(cx: &mut gpui::TestAppContext) {
        use gpui::{ExternalPaths, FileDropEvent, PlatformInput};
        let sandbox = crate::providers::TestEnvSandbox::enter("drop-hero");
        let (vc, view, _tx, _handle) = keyed_lane(cx, &sandbox, "codex");
        let draw = |vc: &mut gpui::VisualTestContext| {
            vc.update(|window, cx| window.draw(cx).clear(cx));
            vc.run_until_parked();
        };
        let dispatch = |vc: &mut gpui::VisualTestContext, event: FileDropEvent| {
            vc.update(|window, cx| {
                window.dispatch_event(PlatformInput::FileDrop(event), cx);
            });
            vc.run_until_parked();
        };
        draw(vc);
        let hero = vc.debug_bounds("session-hero").expect("an empty session shows its hero");
        let at = hero.center();
        dispatch(vc, FileDropEvent::Entered { position: at, paths: ExternalPaths(vec![sandbox.state_dir().join("a.txt")].into()) });
        dispatch(vc, FileDropEvent::Pending { position: at });
        draw(vc);
        assert!(vc.update(|_, cx| view.read(cx).dragging), "the drag raised the overlay");
        assert!(vc.debug_bounds("session-hero").is_none(), "the hero stands down while the overlay stands");
        dispatch(vc, FileDropEvent::Exited);
        draw(vc);
        assert!(!vc.update(|_, cx| view.read(cx).dragging));
        assert!(vc.debug_bounds("session-hero").is_some(), "the hero is back when the drag ends");
        // A flag the root never cleared (the switch was pending), no drag.
        vc.update(|_, cx| view.update(cx, |view, cx| view.set_dragging(true, cx)));
        draw(vc);
        draw(vc);
        assert!(!vc.update(|_, cx| view.read(cx).dragging), "a flag with no drag in progress comes down");
        assert!(vc.debug_bounds("session-hero").is_some());
        drop(sandbox);
    }
}
