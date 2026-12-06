//! The session apart from its view (docs/82 4.8, audit B S-9, D Q5 #2).
//!
//! A [`SessionRuntime`] is one session's model: the provider lane (the
//! `Provider` handle and the task draining its events), the
//! [`SessionStore`](session_store::SessionStore) the transcript folds into,
//! the turn state (sending, running, the queue, the optimistic bubbles), the
//! approvals and questions waiting on the person, the model / effort / mode
//! picks, plan mode, the outgoing attachments, the banners and the clocks.
//! It draws nothing — there is no `Render` here — and it lives in the
//! [`SessionRegistry`](crate::app) whether or not a [`SessionView`] shows it,
//! so a turn runs to its end, settles its row and lands its ledger row with
//! no view at all, and a view can be dropped (evicted) and built again over
//! the same runtime.
//!
//! It speaks twice:
//! - [`SessionEvent`]: what the application must decide (rows, records,
//!   titles, handoffs, dialogs). The root subscribes to every runtime.
//! - [`RuntimeEvent`]: what the view must redraw, named: the transcript's
//!   list operations (Zed's `AcpThreadEvent` shape) and the facets beside
//!   it (the turn, the banner, the composer, the menus, the clocks). The
//!   view redraws on every one; the runtime's own methods do not `notify`
//!   (docs/82 4.9c), so a watcher of its state subscribes as well as
//!   observes (an `Entity::as_mut` write from outside still notifies).
//!
//! Dropping the runtime hangs up its provider child ([`Drop`]); dropping a
//! view does not.

use super::*;

/// One message steered into a turn, not read by the provider yet.
pub(super) struct UnreadSteer {
    /// The command it went out on.
    pub(super) command_id: String,
    /// The turn it went to.
    pub(super) turn_id: String,
    /// The words as the person sees them.
    pub(super) shown: String,
    /// The words as they were sent, which a provider may echo instead.
    pub(super) wire: String,
}

/// Commands and provider reports that need the restored goal, in arrival order.
pub(super) enum GoalInput {
    Command(String),
    Status(String),
    Progress(u64),
}

#[derive(Default)]
pub(super) struct Restore {
    generation: u64,
    pub(super) goals: Option<Vec<GoalInput>>,
    /// Ids that were rebound or refused after the database snapshot.
    pub(super) retired: HashSet<String>,
}

/// One session's model and its provider lane. See the module doc.
pub struct SessionRuntime {
    /// The session id this runtime follows.
    pub(crate) session_id: String,
    /// What the view renders, for every lane: the transcript, the facts
    /// beside it, the changed turns and the prompts this view sent.
    pub(super) store: session_store::SessionStore,
    /// The lane is the read-only one ([`SessionView::new`]): nothing live is
    /// behind this view, so a provider's offline fallbacks (Claude Code's
    /// supplied catalog) stand in for asking.
    pub(super) read_only: bool,
    /// Tests: the wire translation [`Self::apply`] folds raw events through.
    #[cfg(feature = "probe")]
    #[cfg(test)]
    pub(super) test_wire: provider_muse::replay::Folder,
    /// A `--replay` session: the transcript is a file, and every command is
    /// refused rather than quietly dropped.
    pub(super) replay: bool,
    /// `meta`, or `echo` under `BAAZ_PROVIDER=echo`.
    pub(super) provider_id: String,
    /// Which lane owns this view for its whole life: the muse pump or a
    /// provider task. Set at construction and never reassigned — there is no
    /// setter, so no code path can attach a second writer.
    pub(super) lane: lane::Lane,
    pub(super) shutdown_executor: gpui::BackgroundExecutor,
    /// Approvals from a new provider (Claude Code / Codex) waiting on the
    /// person. The legacy lane has no room for them, so they live here and
    /// render on the same approvals surface.
    pub(super) external_approvals: ExternalApprovalStore,
    /// Decisions the press sent that the server has not answered yet: the
    /// `DecideApproval` commands the provider lane drains, oldest first.
    /// The card waits on them; it never settles on the press.
    pub(super) external_outbox: Vec<ProviderCommand>,
    /// Questions a new provider raised, waiting on the person. The full
    /// prompt arrived as a delta; this is the tap on the shoulder, kept so
    /// the question surface can answer it.
    pub(super) external_questions: lane::ExternalQuestions,
    /// docs/90 6.11 (F-142): the project's memory folder as the last tool
    /// call left it, so a change there by any tool is a memory event.
    pub(super) memory_watch: lane::MemoryWatch,
    /// The workspace the session runs in, for the header and the empty
    /// state, and the key its prompt history is written under. Never
    /// reassigned.
    pub(super) workspace: String,
    /// The spans sent quotes were taken from, by (source turn, words): what
    /// a click on the sent quote flashes. This session's quotes only — a
    /// reopened session scrolls back without the flash.
    pub(super) sent_quote_spans: HashMap<(String, String), (String, aui::transcript::MessageSelection)>,
    /// Last elapsed second the turn ticker painted, so the 1 Hz clock
    /// notifies only when the displayed number changes (P2).
    pub(super) last_tick_secs: Option<u64>,
    pub(super) running: Option<Running>,
    /// Turn ids this view already saw complete. A `turn/started` for one of
    /// them is the re-attach replay, not new work, and never marks running.
    pub(super) completed_turns: RecentTurns<()>,
    /// docs/90 1.4 (F-073, F-019): a provider turn a mid-turn steer split,
    /// by the provider's turn id: each later part's block offset in that
    /// turn and the id it draws under. See `lane::split_steers`.
    pub(super) steer_splits: HashMap<String, Vec<(usize, String)>>,
    /// Provider lane: submit-ack turn id → the id that turn streams under,
    /// from the adapter's `TurnIdentified` (Claude Code acks before the
    /// CLI names the turn). Everything keyed by an ack's id resolves
    /// through [`SessionRuntime::streamed_turn_id`]. Bounded like
    /// `completed_turns`.
    pub(super) turn_aliases: RecentTurns<String>,
    /// A `turn/start` is in flight and no `turn/started` has arrived yet.
    pub(super) submitting: bool,
    /// Optimistic user turns folded at send, oldest first, waiting on the
    /// provider's own user turn to replace them (X1). A refused submit or
    /// a dead connection removes them; each echo consumes the earliest
    /// still pending (X1b). An early stop drains them and hands the newest
    /// text back to the composer.
    pub(super) pending_optimistic: Vec<PendingOptimistic>,
    /// docs/90 7.3: what the person sent while a turn ran where steering is
    /// Emulated, oldest first: drawn in the queued strip (Edit, Remove),
    /// sent one turn at a time as each turn ends. Rule 10: per session,
    /// held by this runtime only — dropped with it (delete, archive), never
    /// copied to a fork, emptied when the session is handed off.
    pub(super) held: Vec<super::HeldSend>,
    /// docs/90 F-266: messages steered into the running turn the provider has
    /// not read yet. It echoes one only when it next pauses, so until then the
    /// strip above the composer is the only sign of it. Rule 10: per session,
    /// held by this runtime only; a turn that ends takes its own with it.
    pub(super) unread_steers: Vec<UnreadSteer>,
    /// docs/90 F-267: the stopped replies Baaz kept, for a reopened history
    /// that comes back without their words
    /// ([`SessionRuntime::restore_stopped_turns`]). Emptied as they are used.
    pub(crate) stopped_turns: Vec<aui_protocol::Turn>,
    /// docs/90 10.4: what each `!` line Baaz ran since the last message
    /// printed, for the next message to carry
    /// ([`Self::take_shell_notes`]). Rule 10: per session, held by this
    /// runtime only — dropped with it (delete, archive), never copied to a
    /// fork or a hand-off.
    pub(super) shell_notes: Vec<String>,
    /// docs/90 11.8, 12.1: Baaz's own cards (a terminal command, a push)
    /// and what the person allowed for the session ([`super::own_ask`]).
    pub(super) own_asks: super::own_ask::OwnAsks,
    /// The running turn whose last model call ended on a whole reply: a
    /// token-usage reading landed while its reply stood complete. What
    /// [`Self::on_reminder_tail`] stands on, so a reply that completes
    /// while the model is still composing its next tool call never reads
    /// as finished. Cleared when the turn moves on or ends.
    pub(super) reply_done: Option<String>,
    /// `fixture-models` filled the model menu: no catalog request may
    /// replace it (captures only).
    pub(super) models_fixture: bool,
    /// Sends made during the reminder tail that the provider queued, by
    /// request id → their optimistic bubble: the bubble stands for the
    /// queued words (no queue-strip row) until the turn starts and its
    /// echo replaces it.
    pub(super) tail_queued: HashMap<String, String>,
    /// The skills the session's own provider offers as `/name`
    /// ([`provider::ProviderEvent::SkillsListed`]): the `/` menu's Skills
    /// section on a provider whose skills the app does not manage (docs/82
    /// 5.5).
    pub(super) provider_skills: Vec<crate::skills::Skill>,
    /// History is still being paged in behind the live stream.
    pub(super) loading_history: bool,
    /// A `view/page` chain is in flight. Separate from `loading_history`,
    /// which the open path raises before the resume ack so the first frame
    /// shows the loading row: guarding the chain on the display flag made
    /// `backfill` skip every cache-miss open.
    pub(super) backfill_running: bool,
    /// A stale-sidecar page failure was already retried once in this backfill
    /// chain: the second failure reports instead.
    pub(super) backfill_stale_retried: bool,
    /// The lane backfill's page in flight is its first: the tail-pin cue
    /// follows it.
    pub(super) backfill_first: bool,
    /// The lease is gone — the session is open in another window (or the
    /// child that held it exited) — so nothing is sent until a later resume
    /// succeeds. `Some` is the banner text, re-shown on
    /// every refused send so a dismissal cannot strand a silent refusal.
    pub(super) lease_notice: Option<String>,
    /// The inline banner over the composer: one recoverable command error.
    pub(super) banner: Option<String>,
    /// The banner's action, when the error is one the person can do something
    /// about: the label and what pressing it does.
    pub(super) banner_action: Option<BannerAction>,
    /// docs/90 5.10 (F-126): what this session saw of its folder, for the
    /// look before each send ([`Self::folder_newly_gone`]): whether it was
    /// ever there (a folder never seen is not "gone"), and whether Baaz
    /// re-homed the session after its worktree landed ([`Self::show_landed`]),
    /// so its own folder being gone is known and holds nothing.
    pub(super) folder_seen: FolderSeen,
    /// The mode notice the banner shows and its words, while one does
    /// ([`Self::mode_notice`]): a later mode pick takes it down.
    pub(super) mode_notice: Option<(ModeNotice, String)>,
    /// The turn checkpoints of this session's folder (docs/82 6.3): which
    /// turns started and ended, the last snapshot, one job at a time.
    pub(super) checkpoints: crate::checkpoints::Recorder,
    /// Undo's state for this session (docs/82 6.4): what can be undone,
    /// the confirm waiting, what was done, the notes, the provider's preface.
    pub(super) undo: super::undo::UndoBook,
    /// The shared-folder warning (docs/82 6.2) was shown on this session:
    /// it shows once, never again however often the session lands.
    pub(super) shared_folder_warned: bool,
    /// When the lane's child last died with no turn finished since: a
    /// second death inside [`LOST_TWICE_WINDOW`] turns the banner into the
    /// failure view. A finished turn clears it.
    pub(super) lost_at: Option<std::time::Instant>,
    /// The lane's child died twice within [`LOST_TWICE_WINDOW`] (docs/71
    /// §2): the lost banner grows in place into the typed failure — the
    /// kind's sentence, the child's last stderr lines, Retry and the kind's
    /// action — under the transcript, which stays (owner 2026-10-30: the
    /// old full-centre view hid the conversation and the composer). A
    /// restored connection or a finished turn takes it down.
    pub(super) child_failure: Option<ChildFailure>,
    /// The billing hold over the composer: a send the rule kept back.
    pub(super) billing_hold: Option<BillingHold>,
    /// A live draft on a shared-child provider (`ProviderTrait::SharedChild`,
    /// today Muse) opened while that child is still starting (it starts on
    /// demand, docs/50 P1): the chip and the model menu say so instead of
    /// reading the provider's name over an empty menu. Set by the
    /// application, which owns the connection.
    pub(super) shared_child_starting: bool,
    /// Answers gathered so far for a multi-question request, keyed by
    /// `userInputId` then `questionId`. MSP settles the whole prompt at once, so
    /// the app holds the earlier answers until the last question is answered.
    pub(super) answers: HashMap<String, HashMap<String, provider::QuestionAnswer>>,
    /// Unfinished card answers while the session has no view under the cap.
    pub(super) parked_card_drafts: Option<Box<ParkedCardDrafts>>,
    /// docs/85 14.2: escalation cards Baaz put up (card id → task id and
    /// the offered options): answered here, never sent to the provider.
    pub(super) escalations: HashMap<String, (String, Vec<String>)>,
    /// docs/85 14.7: when the provider last said anything (ms, Baaz's
    /// clock): what the stall rules measure quiet from.
    pub(crate) last_event_ms: i64,
    /// docs/85 14.9: this session's delegated tasks as its Workers block
    /// shows them, and (once they settle) their per-criterion summary.
    /// Pushed by orchestration; empty for a session that delegated nothing.
    pub(crate) workers: Vec<aui::transcript::WorkerRow>,
    pub(crate) delegated: Vec<aui::transcript::CriteriaTask>,
    /// The person folded or unfolded the block (`None`: it folds itself
    /// once every worker has settled).
    pub(crate) workers_open: Option<bool>,
    /// docs/85 15.1: the session's goal, when it has one (the pill), and a
    /// possible one offered as a chip under the composer.
    pub(crate) goal: Option<baaz_core::goals::Goal>,
    pub(crate) goal_offer: Option<String>,
    /// docs/85 16.3: how many branches start at each of this session's
    /// messages, by the user turn's id (loaded with the session, counted
    /// up as branches land).
    pub(crate) branch_counts: HashMap<String, u32>,
    /// docs/87 18.9: this session's folder is not in a git repository, so
    /// its branches run in the same folder (no worktree to cut); the count
    /// under a message says so. Read once from the folder at construction
    /// (no `.git` at or above it); a capture says git unless a fixture verb
    /// sets it.
    pub(super) branches_share_folder: bool,
    /// When each pending question's auto-resolution clock started, keyed by
    /// `userInputId`. MSP sends a duration, never a deadline.
    pub(super) question_started: HashMap<String, Instant>,
    /// When the live `turn/retryScheduled` was observed, for the same reason.
    pub(super) retry_started: Option<(String, Instant)>,
    /// A 1 s clock, held only while a countdown is on screen.
    pub(super) countdown: Option<Task<()>>,
    /// A prompt handed back by a refusal or retraction, waiting for a
    /// `Window` in it to reach the composer.
    pub(super) pending_prompt: Option<RestoredPrompt>,
    /// The composer currently listening for retries. An evicted view leaves the draft here.
    pub(super) retry_view: Option<gpui::WeakEntity<SessionView>>,
    /// The model catalog, fetched when the picker opens. A snapshot: MSP has no
    /// catalog subscription.
    pub(super) models: Vec<ModelCatalogEntry>,
    /// Why the catalog is missing, when it is: the typed reason the picker
    /// shows instead of a silently empty menu. `None` means the last fetch
    /// succeeded (or none ran yet).
    pub(super) models_error: Option<String>,
    /// The model the person picked on the provider lane (Claude Code /
    /// Codex): what the chip reads until the server echoes. The muse lane
    /// never sets this — its chip moves only on `session/modelChanged` —
    /// and no lane ever changes provider, which has no setter by design.
    pub(super) pending_model: Option<String>,
    /// A muse mode pick's two wire steps (approval mode and permission
    /// profile) are on the wire. Picks never interleave: one runs at a
    /// time, and the latest pick made meanwhile waits in
    /// [`SessionRuntime::mode_pick_queued`].
    pub(super) mode_pick_in_flight: bool,
    /// The newest muse mode pick made while another was on the wire —
    /// latest wins, an earlier waiting pick is dropped.
    pub(super) mode_pick_queued: Option<PermissionMode>,
    /// The model the person's own setup names for a Claude Code session with
    /// no pick, resolved once: it reads up to three files, and the composer
    /// asks for it on every frame ([`Self::chip_model_id`]).
    pub(super) claude_named_model: std::cell::OnceCell<Option<String>>,
    /// The last model a finished turn reported on the provider lane, in
    /// arrival order: replayed history's footers land here first, so a
    /// reopened session's chip names the session's model instead of the
    /// provider. A later pick (see [`SessionRuntime::pending_model`]) or a
    /// live catalog row still wins; the muse lane never sets this.
    pub(super) history_model: Option<String>,
    /// The Codex catalog's per-model reasoning levels, folded from the
    /// neutral catalog: model id → its `supportedReasoningEfforts`, in
    /// provider order. A snapshot like [`SessionRuntime::models`], keyed because
    /// the effort menu follows the *selected* model, not the provider.
    pub(super) codex_efforts: HashMap<String, Vec<provider_codex::child::SupportedEffort>>,
    /// The Claude Code catalog's per-model effort levels, folded from the
    /// `initialize` answer's `models[]`: catalog `value` → its
    /// `supportedEffortLevels`. A snapshot like [`SessionRuntime::codex_efforts`];
    /// a row that names no levels (Haiku) maps to an empty list, which the
    /// effort menu explains instead of listing the launch flag's levels.
    pub(super) claude_efforts: HashMap<String, Vec<String>>,
    /// The approval modes each catalog model cannot run in, folded from
    /// the neutral catalog's `unavailable_modes` (Claude Code: Auto on a
    /// row without `supportsAutoMode`). Model id → its limits; a model
    /// with none has no entry. The mode picker reads it for the chip's
    /// model, so a refused switch is explained before it is tried.
    pub(super) mode_limits: HashMap<String, Vec<PermissionMode>>,
    /// The session's reasoning effort. `None` is "Default", which omits the
    /// field; client-side, because nothing on the wire reflects it back.
    pub(super) effort: Option<ReasoningEffort>,
    /// Plan mode, a client-side overlay (spec §3.1).
    pub(super) plan: bool,
    /// The approval mode plan mode displaced, restored on Accept or Reject.
    pub(super) plan_previous_mode: Option<PermissionMode>,
    /// The turns sent in plan mode, whose replies become a `Block::Plan`
    /// each: one may wait behind another's tail.
    pub(super) plan_turns: HashSet<String>,
    /// Monotonic id source for the client-authored plan turns.
    pub(super) plan_seq: u64,
    /// Images waiting to go out with the next turn.
    pub(super) images: Vec<images::Image>,
    /// Monotonic id source for image chips.
    pub(super) image_seq: u64,
    /// Files waiting to go out with the next turn, as extracted text.
    pub(super) files: Vec<attachments::AttachedFile>,
    /// Monotonic id source for file chips.
    pub(super) file_seq: u64,
    /// Attachments that could not be read (D4): a failed chip each, the
    /// reason as its meta, until ✕ removes it. `(chip id, name, reason)`.
    pub(super) failed_chips: Vec<(String, String, String)>,
    /// Quotations waiting to go out with the next turn (D4): the words and
    /// the turn they were quoted from.
    pub(super) quotes: Vec<QuoteDraft>,
    /// The next quote block's number (ids stay unique per view).
    pub(super) quote_seq: u64,
    /// A Browse annotation batch waiting to go out with the next turn.
    pub(super) annotation_draft: Vec<crate::sent::SentAnnotations>,
    /// What each sent turn carried (D4, `crate::sent`), in send order.
    pub(super) sent_items: Vec<crate::sent::SentItem>,
    /// The turn count when created files were last recorded: the next
    /// settle scans from there (`None`: never, so it sweeps everything).
    pub(super) created_files_through: Option<usize>,
    /// Where the composer is in this workspace's prompt history.
    pub(super) history: history::Cursor,
    /// Queued turns whose unqueue is in flight, with the intent and the text
    /// captured when the row's button was clicked.
    pub(super) unqueueing: HashMap<String, PendingUnqueue>,
    /// "Show full output" fetches by tool block id: what the server's stored
    /// bytes came back as. The fold keeps the fetch handle (`outputRef`); this
    /// keeps the result, so the card renders fetched lines without the fold
    /// ever changing.
    pub(super) full_outputs: HashMap<String, full_output::Fetch>,
    /// A synthetic `session/contextUsage`, for a scripted capture of a pressure
    /// state the echo provider cannot reach.
    pub(super) fake_context: Option<provider::facts::ContextReading>,
    /// Automatic compaction's state and its one timer (docs/85 12.1).
    pub(super) auto_compact: super::auto_compact::AutoCompact,
    /// Held only while a turn runs, so the elapsed time advances.
    pub(super) ticker: Option<Task<()>>,
    /// `BAAZ_TRACE` send trace: the turn count when the traced send left, so
    /// `first-reply-painted` waits for its user turn and a reply after it.
    pub(super) send_trace_turns: Option<usize>,
    /// The handoff card's render state on this (source) session: the run's
    /// card, refreshed on every transition. `None` when no handoff ever
    /// started here (see [`crate::handoff`]).
    pub(super) handoff_card: Option<Block>,
    /// This session was retired by a handoff: the destination provider and
    /// session id. The composer refuses sends and names the new session.
    pub(super) handed_off_to: Option<(ProviderId, String)>,
    /// A provider switch is replacing this view (Y2b): sends are refused
    /// while the replacement opens, keeping the old view drawable.
    pub(super) input_locked: bool,
    /// Where this view's own `session/start` stands. A new muse session
    /// opens its view on the click, before the server answers, so sends
    /// made meanwhile wait for the start instead of reaching a session the
    /// server does not know yet.
    pub(super) start: StartState,
    /// The switch's pick, for the composer chip while this view is still
    /// drawn: the lane itself never changes, only the displayed mark.
    pub(super) switching_to: Option<ProviderId>,
    /// The model this session's thread was started on, when this process
    /// started it fresh on a provider whose thread takes its model at its
    /// start ([`provider::ProviderTrait::ModelAtThreadStart`]): the outer
    /// `None` for every other session (reopened, forked, other providers),
    /// the inner `None` when the open named no model and the CLI chose.
    /// A pick of another model before the first turn restarts the session
    /// on it ([`SessionRuntime::set_model`]).
    pub(super) fresh_thread_model: Option<Option<String>>,
    /// What this session read at its start ([`baaz_core::providers::launch_mark`]),
    /// when this process started it fresh.
    pub(super) launch_mark: Option<u64>,
    /// The new-session row's facts (docs/82 6.6): set by the window when
    /// this session activates as an unsent draft, `None` otherwise. The
    /// row hides on its own once a turn starts.
    pub(super) new_row: Option<crate::session::pickers::NewRow>,
    /// This session started as a handoff's destination: where it came from.
    /// Drawn as the quiet marker at the top of the transcript.
    pub(super) handoff_origin: Option<crate::handoff::HandoffOrigin>,
    /// The handoff prefix: the source transcript's turns at activation,
    /// view-side so provider deltas never touch them. Read-only history the
    /// destination renders above its own turns (`docs/22-handoff.md` §8).
    pub(super) handoff_prefix: Rc<Vec<Rc<Turn>>>,
    /// The effort a branch took from its source, or a reopened session kept,
    /// until its first turn goes ([`Self::hold_effort`]): the level the CLI
    /// reports for the thread before that is nobody's pick.
    pub(super) held_effort: Option<Option<aui_protocol::ReasoningEffort>>,
    /// The one divider between the prefix and this session's own turns.
    /// View-side like the prefix: it replaces the old fold-written origin
    /// marker, so exactly one divider stands per handoff, never two.
    pub(super) handoff_divider: Option<Rc<Turn>>,
    /// The pack's full model-visible text and its short summary bubble text:
    /// what identifies the destination's first user turn so the view can
    /// hide it (the divider stands for it). The pack stays in the provider
    /// history untouched.
    pub(super) handoff_pack_full: Option<String>,
    pub(super) handoff_pack_display: Option<String>,
    /// The bubble texts submits that carried `display_text` showed, by the
    /// user turn and by the echoed text, read from the session's turns in
    /// `baaz.db` on first use. `None` until a provider submit records one
    /// or a replayed delta needs a lookup: the lazy load keeps sessions
    /// that never submit with a display text off the database entirely.
    pub(super) display_overrides: crate::db::turns::Displays,
    pub(super) restore: Restore,
    /// Submits whose bubble text waits for the provider's echo to name the
    /// user turn it is kept under: (model-visible text, bubble text).
    pub(super) pending_displays: Vec<(String, String)>,
    /// Foreground tasks that die with the runtime: the lane's event loop,
    /// command acks, the clocks.
    pub(super) tasks: Vec<Task<()>>,
}

/// What a session saw of its folder (docs/90 5.10).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct FolderSeen {
    /// The folder was there at a look.
    pub(crate) present: bool,
    /// Its worktree landed and the session was re-homed.
    pub(crate) landed: bool,
}

/// What a [`SessionRuntime`] tells the view drawing it. The view redraws
/// on every one; all but [`RuntimeEvent::Changed`] also ask it for one
/// thing more: keep the transcript's tail, close a feedback field, rebuild
/// its card cache, re-read a menu's check, show a toast. Nothing here
/// reaches the root.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RuntimeEvent {
    /// The restored composer should retry its send.
    RetryDraft { automatic: bool },
    /// Turns arrived at the end of the transcript (a send's bubble, a
    /// provider turn's start): the view refreshes from the first new row
    /// and keeps the tail if the reader was there.
    EntriesAppended,
    /// A turn changed in place (a streamed block, a card that settled): the
    /// view keeps the tail; its render cache finds what changed itself.
    EntryUpdated,
    /// Persisted attachments changed independently of the folded turns.
    SentItemsChanged,
    /// Turns left the transcript (a retracted bubble, a dropped card).
    EntriesRemoved,
    /// An approval was parked on the session's surface.
    ApprovalRequested,
    /// A decision on this approval left: a feedback field open on it closes.
    ApprovalDecided(String),
    /// Card state the view caches moved without the transcript moving (a
    /// full output fetched, a handoff pack noted): rebuild the cache.
    CardsChanged,
    /// The model catalog, the picked model or the approval mode moved: an
    /// open composer menu re-reads its check.
    MenusStale,
    /// Something the view draws moved and there is nothing more to do than
    /// redraw: the turn's state, a clock, the banner, what goes out with
    /// the next turn, a question's answers, history paging, the header,
    /// what Undo offers.
    Changed,
    /// A short notice for the window's toast stack.
    Toast {
        /// The toast's heading.
        title: String,
        /// Its body.
        body: String,
    },
}

#[cfg(all(test, feature = "probe"))]
impl SessionRuntime {
    /// The quotes waiting in the composer (window tests).
    pub(crate) fn waiting_quotes(&self) -> &[QuoteDraft] {
        &self.quotes
    }
}

impl EventEmitter<SessionEvent> for SessionRuntime {}
impl EventEmitter<RuntimeEvent> for SessionRuntime {}

impl WireCall for SessionRuntime {
    fn wire_tasks(&mut self) -> &mut Vec<Task<()>> {
        &mut self.tasks
    }
}

impl Drop for SessionRuntime {
    /// A dropped runtime owns no child anymore: hang up the lane's provider
    /// so no `claude` or `codex` process outlives the session that spawned
    /// it. Idempotent — [`SessionRuntime::shutdown_lane`] is — so an
    /// explicit shutdown beforehand changes nothing. Dropping a *view*
    /// never reaches here while the registry holds the runtime.
    fn drop(&mut self) {
        self.shutdown_lane();
    }
}

/// Whether `workspace` sits in a git repository: a `.git` (a folder, or a
/// worktree's file) in it or a folder above it. Filesystem only, no git.
/// The session's stored goal, when it should come back ([`baaz_core::db::goals::restorable`]).
/// A fresh session id reads no row.
#[cfg(feature = "probe")]
pub(crate) fn restored_goal(session_id: &str) -> Option<baaz_core::goals::Goal> {
    let session_id = session_id.to_owned();
    baaz_core::db::read(baaz_core::db::path(), move |db| baaz_core::db::goals::restorable(&db.conn, &session_id))
        .and_then(|loaded| loaded.map_err(|error| crate::baaz_log!("db: the session's goal does not read ({error})")).ok())
        .flatten()
}

fn in_git_folder(workspace: &str) -> bool {
    !workspace.is_empty() && std::path::Path::new(workspace).ancestors().any(|dir| dir.join(".git").exists())
}

impl SessionRuntime {
    /// What the session sent with its turns, as this runtime holds it.
    #[cfg(test)]
    pub(crate) fn sent_items(&self) -> &[crate::sent::SentItem] {
        &self.sent_items
    }

    /// The provider key its sends and attachments are recorded under.
    pub(crate) fn provider_key(&self) -> &str {
        &self.provider_id
    }

    /// A runtime over `session_id` with no lane yet: every field but the
    /// lane, which [`Self::install_lane`] or an opening lane sets. What the
    /// session keeps in `baaz.db` (what it sent, its goal, its bubble
    /// texts) loads in the background and lands a moment later
    /// ([`Self::load_stored`]): the open never waits on the writer.
    pub(crate) fn new(session_id: String, provider_id: String, workspace: String, cx: &mut Context<Self>) -> Self {
        let branches_share_folder = !crate::runtime::captures() && !in_git_folder(&workspace);
        let checkpoints = crate::checkpoints::Recorder::new(super::checkpoints::checkpoint_folder(&workspace));
        let mut this = Self {
            store: session_store::SessionStore::new(&session_id, aui_protocol::Provider::Muse, workspace.clone()),
            read_only: false,
            #[cfg(feature = "probe")]
            #[cfg(test)]
            test_wire: provider_muse::replay::Folder::new(),
            session_id,
            replay: false,
            provider_id,
            lane: lane::Lane::unattached(),
            shutdown_executor: cx.background_executor().clone(),
            external_approvals: ExternalApprovalStore::empty(),
            external_outbox: Vec::new(),
            external_questions: lane::ExternalQuestions::default(),
            memory_watch: lane::MemoryWatch::default(),
            workspace,
            sent_quote_spans: HashMap::new(),
            last_tick_secs: None,
            running: None,
            completed_turns: RecentTurns::default(),
            steer_splits: HashMap::new(),
            turn_aliases: RecentTurns::default(),
            submitting: false,
            pending_optimistic: Vec::new(),
            held: Vec::new(),
            unread_steers: Vec::new(),
            stopped_turns: Vec::new(),
            shell_notes: Vec::new(),
            own_asks: Default::default(),
            reply_done: None,
            models_fixture: false,
            tail_queued: HashMap::new(),
            provider_skills: Vec::new(),
            loading_history: false,
            backfill_running: false,
            backfill_stale_retried: false,
            backfill_first: false,
            lease_notice: None,
            banner: None,
            mode_notice: None,
            shared_folder_warned: false,
            checkpoints,
            undo: super::undo::UndoBook::default(),
            lost_at: None,
            child_failure: None,
            banner_action: None,
            folder_seen: FolderSeen::default(),
            billing_hold: None,
            shared_child_starting: false,
            answers: HashMap::new(),
            parked_card_drafts: None,
            escalations: HashMap::new(),
            last_event_ms: baaz_core::clock::now_ms() as i64,
            workers: Vec::new(),
            delegated: Vec::new(),
            workers_open: None,
            // docs/90 3.7 (F-065): the session's goal comes back with it
            // (open, reopen, a cached view landing), unless stopped or met:
            // it lands with the rest of the stored state ([`Self::load_stored`]).
            goal: None,
            goal_offer: None,
            branch_counts: HashMap::new(),
            branches_share_folder,
            question_started: HashMap::new(),
            retry_started: None,
            countdown: None,
            pending_prompt: None,
            retry_view: None,
            models: Vec::new(),
            models_error: None,
            pending_model: None,
            mode_pick_in_flight: false,
            mode_pick_queued: None,
            claude_named_model: std::cell::OnceCell::new(),
            history_model: None,
            codex_efforts: HashMap::new(),
            claude_efforts: HashMap::new(),
            mode_limits: HashMap::new(),
            effort: None,
            plan: false,
            plan_previous_mode: None,
            plan_turns: HashSet::new(),
            plan_seq: 0,
            images: Vec::new(),
            image_seq: 0,
            files: Vec::new(),
            file_seq: 0,
            failed_chips: Vec::new(),
            quotes: Vec::new(),
            quote_seq: 0,
            annotation_draft: Vec::new(),
            sent_items: Vec::new(),
            created_files_through: None,
            history: history::Cursor::new(Vec::new()),
            unqueueing: HashMap::new(),
            full_outputs: HashMap::new(),
            fake_context: None,
            auto_compact: Default::default(),
            ticker: None,
            send_trace_turns: None,
            handoff_card: None,
            handed_off_to: None,
            input_locked: false,
            start: StartState::Started,
            switching_to: None,
            fresh_thread_model: None,
            launch_mark: None,
            new_row: None,
            handoff_origin: None,
            handoff_prefix: Rc::new(Vec::new()),
            held_effort: None,
            handoff_divider: None,
            handoff_pack_full: None,
            handoff_pack_display: None,
            display_overrides: Default::default(),
            restore: Default::default(),
            pending_displays: Vec::new(),
            tasks: Vec::new(),
        };
        this.load_stored(cx);
        this.start_memory_watch(cx);
        this
    }

    /// Reserve the snapshot's place before subsequent sends, renames and
    /// branch copies. Only the latest request can install its result.
    pub(super) fn load_stored(&mut self, cx: &mut Context<Self>) {
        self.restore.generation += 1;
        self.restore.retired.clear();
        self.restore.goals.get_or_insert_with(Vec::new);
        let generation = self.restore.generation;
        let previous = self.sent_items.iter().map(|item| item.turn_id.clone()).collect();
        let (provider, session) = (self.provider_id.clone(), self.session_id.clone());
        let read = crate::db::queued_read(crate::db::path(), move |db| {
            let sent = crate::db::attachments::load(&db.conn, &provider, &session).unwrap_or_default();
            let goal = crate::db::goals::restorable(&db.conn, &session).unwrap_or_default();
            let displays = crate::db::turns::displays(&db.conn, &provider, &session).unwrap_or_default();
            (sent, goal, displays)
        });
        self.wire_call(cx, move || read.wait().unwrap_or_default(), move |rt, stored, cx| {
            if rt.restore.generation == generation {
                rt.land_stored(previous, stored, cx);
            }
        });
    }

    fn land_stored(
        &mut self,
        previous: HashSet<String>,
        (mut sent, goal, displays): (Vec<crate::sent::SentItem>, Option<baaz_core::goals::Goal>, crate::db::turns::Displays),
        cx: &mut Context<Self>,
    ) {
        sent.retain(|item| !self.restore.retired.contains(&item.turn_id));
        self.restore.retired.clear();
        sent.extend(self.sent_items.iter().filter(|item| !previous.contains(&item.turn_id)).cloned());
        if sent != self.sent_items {
            self.sent_items = sent;
            cx.emit(RuntimeEvent::SentItemsChanged);
        }
        if self.goal.is_none() {
            self.goal = goal;
        }
        for (turn, shown) in displays.by_turn {
            self.display_overrides.by_turn.entry(turn).or_insert(shown);
        }
        self.display_overrides.branch_inputs.extend(displays.branch_inputs);

        // Replay may already have folded the expanded input. Update the
        // existing turn in place, preserving its id, position and metadata.
        let mut corrections = Vec::new();
        if !self.display_overrides.by_turn.is_empty() || !self.display_overrides.branch_inputs.is_empty() {
            for turn in self.session().into_iter().flat_map(|s| &s.turns) {
                if let Turn::User { id, text, .. } = turn {
                    if let Some(shown) = self.stored_display(id, text).filter(|shown| *shown != text) {
                        let mut turn = turn.clone();
                        if let Turn::User { text, .. } = &mut turn { text.clone_from(shown); }
                        corrections.push(Delta::TurnReplaced { turn });
                    }
                }
            }
        }
        if !corrections.is_empty() {
            let landed = self.store.apply_deltas(corrections);
            self.announce_landed(&landed, cx);
        }
        for input in self.restore.goals.take().unwrap_or_default() {
            match input {
                GoalInput::Command(text) => self.send_with_goal(text, cx),
                GoalInput::Status(status) => self.provider_goal_status(&status, cx),
                GoalInput::Progress(tokens) => self.provider_goal_progress(tokens, cx),
            }
        }
        cx.emit(RuntimeEvent::Changed);
    }

}

impl SessionRuntime {
    /// Tell the view what one fold batch did to the transcript, as one
    /// event: turns appended, turns removed, or turns changed in place.
    /// Nothing landed, nothing said.
    pub(super) fn announce_landed(&self, landed: &[aui_protocol::Delta], cx: &mut Context<Self>) {
        use aui_protocol::Delta;
        if landed.is_empty() {
            return;
        }
        if landed.iter().any(|delta| matches!(delta, Delta::TurnStarted { .. })) {
            cx.emit(RuntimeEvent::EntriesAppended);
            return;
        }
        if landed.iter().any(|delta| matches!(delta, Delta::TurnRemoved { .. })) {
            cx.emit(RuntimeEvent::EntriesRemoved);
            return;
        }
        cx.emit(RuntimeEvent::EntryUpdated);
    }
}
