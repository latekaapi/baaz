//! [`SessionRuntime`] groups fields by lifetime and reader.
//! Each group lives in a plain struct that owns the state and the
//! methods that operate on it alone.

use super::runtime::{FolderSeen, UnreadSteer};
use super::*;

/// The turn stream: what is running, what was sent and not yet echoed,
/// steers, the queue and the clock. Lives as long as the session; read by
/// the lane and the composer.
#[derive(Default)]
pub(crate) struct TurnFlow {
    /// Last elapsed second the turn ticker painted, so the 1 Hz clock
    /// notifies only when the displayed number changes (P2).
    pub(super) last_tick_secs: Option<u64>,
    pub(super) running: Option<Running>,
    /// Turn ids this view already saw complete. A `turn/started` for one of
    /// them is the re-attach replay, not new work, and never marks running.
    pub(super) completed_turns: RecentTurns<()>,
    /// docs/90 1.4: a provider turn a mid-turn steer split,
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
    /// sent one turn at a time as each turn ends — except what the person's
    /// Stop left queued, which waits for their Send (A-051). per session,
    /// held by this runtime only — dropped with it (delete, archive), never
    /// copied to a fork, emptied when the session is handed off.
    pub(super) held: Vec<super::HeldSend>,
    /// The person opened the queue's count to its rows.
    pub(super) queue_open: bool,
    /// docs/90 messages steered into the running turn the provider has
    /// not read yet. It echoes one only when it next pauses, so until then the
    /// strip above the composer is the only sign of it. per session,
    /// held by this runtime only; a turn that ends takes its own with it.
    pub(super) unread_steers: Vec<UnreadSteer>,
    /// The running turn whose last model call ended on a whole reply: a
    /// token-usage reading landed while its reply stood complete. What
    /// [`SessionRuntime::on_reminder_tail`] stands on, so a reply that completes
    /// while the model is still composing its next tool call never reads
    /// as finished. Cleared when the turn moves on or ends.
    pub(super) reply_done: Option<String>,
    /// The running turn the person pressed Stop on: its end is theirs, not
    /// news, so its row earns no "Finished" dot. Set by
    /// [`SessionRuntime::person_interrupt`], taken by
    /// [`SessionRuntime::took_person_stop`] when that turn's outcome is
    /// reported; keyed by turn so it never speaks for a later one.
    pub(super) person_stopped: Option<String>,
    /// Sends made during the reminder tail that the provider queued, by
    /// request id → their optimistic bubble: the bubble stands for the
    /// queued words (no queue-strip row) until the turn starts and its
    /// echo replaces it.
    pub(super) tail_queued: HashMap<String, String>,
    /// Queued turns whose unqueue is in flight, with the intent and the text
    /// captured when the row's button was clicked.
    pub(super) unqueueing: HashMap<String, PendingUnqueue>,
    /// Held only while a turn runs, so the elapsed time advances.
    pub(super) ticker: Option<Task<()>>,
    /// Submits whose bubble text waits for the provider's echo to name the
    /// user turn it is kept under: (model-visible text, bubble text).
    pub(super) pending_displays: Vec<(String, String)>,
    /// The bubble texts submits that carried `display_text` showed, by the
    /// user turn and by the echoed text, read from the session's turns in
    /// `baaz.db` on first use. `None` until a provider submit records one
    /// or a replayed delta needs a lookup: the lazy load keeps sessions
    /// that never submit with a display text off the database entirely.
    pub(super) display_overrides: crate::db::turns::Displays,
}

/// What waits on the person: provider approvals and questions, Baaz's own
/// asks, escalations, the answers gathered so far and the clocks they count
/// down on.
pub(crate) struct Asks {
    /// Provider approval taps and their in-flight choices for this session.
    pub(super) external_approvals: ExternalApprovalStore,
    /// Questions the provider raised, waiting on the person. The full
    /// prompt arrived as a delta; this is the tap on the shoulder, kept so
    /// the question surface can answer it.
    pub(super) external_questions: lane::ExternalQuestions,
    /// docs/90 11.8, 12.1: Baaz's own cards (a terminal command, a push)
    /// and what the person allowed for the session ([`super::own_ask`]).
    pub(super) own_asks: super::own_ask::OwnAsks,
    /// Answers gathered so far for a multi-question request, keyed by
    /// `userInputId` then `questionId`. MSP settles the whole prompt at once, so
    /// the app holds the earlier answers until the last question is answered.
    pub(super) answers: HashMap<String, HashMap<String, provider::QuestionAnswer>>,
    /// Unfinished card answers while the session has no view under the cap.
    pub(super) parked_card_drafts: Option<Box<ParkedCardDrafts>>,
    /// escalation cards Baaz put up (card id → task id and
    /// the offered options): answered here, never sent to the provider.
    pub(super) escalations: HashMap<String, (String, Vec<String>)>,
    /// When each pending question's auto-resolution clock started, keyed by
    /// `userInputId`. MSP sends a duration, never a deadline.
    pub(super) question_started: HashMap<String, Instant>,
    /// When the live `turn/retryScheduled` was observed, for the same reason.
    pub(super) retry_started: Option<(String, Instant)>,
    /// A 1 s clock, held only while a countdown is on screen.
    pub(super) countdown: Option<Task<()>>,
}

/// Plan mode, a client-side overlay (spec §3.1): whether it is on, the mode
/// it displaced and the turns sent under it.
#[derive(Default)]
pub(crate) struct PlanMode {
    /// Plan mode, a client-side overlay (spec §3.1).
    pub(super) plan: bool,
    /// The approval mode plan mode displaced, restored on Accept or Reject.
    pub(super) plan_previous_mode: Option<PermissionMode>,
    /// The turns sent in plan mode, whose replies become a `Block::Plan`
    /// each: one may wait behind another's tail.
    pub(super) plan_turns: HashSet<String>,
    /// Monotonic id source for the client-authored plan turns.
    pub(super) plan_seq: u64,
}

/// The session's folder: what it saw of it, the memory folder's watch, turn
/// checkpoints, Undo and the branches that start here.
pub(crate) struct FolderState {
    /// docs/90 6.11: the project's memory folder as the last tool
    /// call left it, so a change there by any tool is a memory event.
    pub(super) memory_watch: lane::MemoryWatch,
    /// docs/90 5.10: what this session saw of its folder, for the
    /// look before each send ([`SessionRuntime::folder_newly_gone`]): whether it was
    /// ever there (a folder never seen is not "gone"), and whether Baaz
    /// re-homed the session after its worktree landed ([`SessionRuntime::show_landed`]),
    /// so its own folder being gone is known and holds nothing.
    pub(super) folder_seen: FolderSeen,
    /// The turn checkpoints of this session's folder: which
    /// turns started and ended, the last snapshot, one job at a time.
    pub(super) checkpoints: crate::checkpoints::Recorder,
    /// Undo's state for this session: what can be undone,
    /// the confirm waiting, what was done, the notes, the provider's preface.
    pub(super) undo: super::undo::UndoBook,
    /// docs/87 18.9: this session's folder is not in a git repository, so
    /// its branches run in the same folder (no worktree to cut); the count
    /// under a message says so. Read once from the folder at construction
    /// (no `.git` at or above it); a capture says git unless a fixture verb
    /// sets it.
    pub(super) branches_share_folder: bool,
    /// how many branches start at each of this session's
    /// messages, by the user turn's id (loaded with the session, counted
    /// up as branches land).
    pub(crate) branch_counts: HashMap<String, u32>,
}

/// Work this session handed out: its workers, their summaries and its goal.
/// Pushed by orchestration.
#[derive(Default)]
pub(crate) struct Delegation {
    /// this session's delegated tasks as its Workers block
    /// shows them, and (once they settle) their per-criterion summary.
    /// Pushed by orchestration; empty for a session that delegated nothing.
    pub(crate) workers: Vec<aui::transcript::WorkerRow>,
    pub(crate) delegated: Vec<aui::transcript::CriteriaTask>,
    /// What the workers spent together, as words (`1.2M tokens · $3.40`):
    /// the block's header and the goal pill show it. `None` before any
    /// worker turn finished (docs/95 8.2).
    pub(crate) workers_cost: Option<String>,
    /// The person folded or unfolded the block (`None`: it folds itself
    /// once every worker has settled).
    pub(crate) workers_open: Option<bool>,
    /// The person folded the delegated work's summary to its header line
    /// (owner, 20 Dec 2026). A new worker opens it again.
    pub(crate) summary_folded: bool,
    /// The task this session works on for a lead, with the lead's id: a
    /// worker's own screen says what it was asked and what it has used.
    pub(crate) own_task: Option<(String, aui::transcript::OwnTask)>,
    /// The person opened that card (it stands folded to its line).
    pub(crate) own_task_open: bool,
    /// the session's goal, when it has one (the pill), and a
    /// possible one offered as a chip under the composer. docs/90 3.7: the
    /// goal comes back with the session (open, reopen, a cached view
    /// landing) unless stopped or met; it lands with the rest of the stored
    /// state ([`SessionRuntime::load_stored`]), so it starts `None`.
    pub(crate) goal: Option<baaz_core::goals::Goal>,
    pub(crate) goal_offer: Option<String>,
}

/// A hand-off from or to this session: its card, where it went, and the
/// lock while a replacement opens.
#[derive(Default)]
pub(crate) struct HandoffState {
    /// The handoff card's render state on this (source) session: the run's
    /// card, refreshed on every transition. `None` when no handoff ever
    /// started here (see [`crate::handoff`]).
    pub(super) handoff_card: Option<Block>,
    /// This session was retired by a handoff: the destination provider and
    /// session id. The composer refuses sends and names the new session.
    pub(super) handed_off_to: Option<(ProviderId, String)>,
    pub(super) handoff_destination: Option<handoff::HandoffDestination>,
    /// A provider switch is replacing this view (Y2b): sends are refused
    /// while the replacement opens, keeping the old view drawable.
    pub(super) input_locked: bool,
}

/// What the session tells the person over its transcript: the lease and
/// lost-child notices, the billing hold, the one-time shared-folder warning
/// and the banner slot.
#[derive(Default)]
pub(crate) struct Notices {
    /// What the command whose answer is being handled was for, as words
    /// after "couldn't": a failure's banner names it. Set only while
    /// [`SessionRuntime::provider_send`] runs that command's callback.
    pub(super) acting: Option<&'static str>,
    /// The lease is gone — the session is open in another window (or the
    /// child that held it exited) — so nothing is sent until a later resume
    /// succeeds. `Some` is the banner text, re-shown on
    /// every refused send so a dismissal cannot strand a silent refusal.
    pub(super) lease_notice: Option<String>,
    /// When the lane's child last died with no turn finished since: a
    /// second death inside [`LOST_TWICE_WINDOW`] turns the banner into the
    /// failure view. A finished turn clears it.
    pub(super) lost_at: Option<std::time::Instant>,
    /// The shared-folder warning was shown on this session:
    /// it shows once, never again however often the session lands.
    pub(super) shared_folder_warned: bool,
    /// The billing hold over the composer: a send the rule kept back.
    pub(super) billing_hold: Option<BillingHold>,
    pub(super) banner_slot: super::banner::BannerSlot,
}

/// Words on their way back to the composer: the prompt history cursor and a
/// prompt a refusal handed back.
pub(crate) struct Recall {
    /// A prompt handed back by a refusal or retraction, waiting for a
    /// `Window` in it to reach the composer.
    pub(super) pending_prompt: Option<RestoredPrompt>,
    /// The composer currently listening for retries. An evicted view leaves the draft here.
    pub(super) retry_view: Option<gpui::WeakEntity<SessionView>>,
    /// Where the composer is in this workspace's prompt history.
    pub(super) history: history::Cursor,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_turn_is_busy_from_its_submit() {
        let mut turn = TurnFlow::default();
        assert!(!turn.busy() && !turn.turn_running());
        turn.submitting = true;
        assert!(turn.busy(), "submitted, no turn/started yet");
        assert!(!turn.turn_running());
    }

    #[test]
    fn a_completed_turn_is_over() {
        let mut turn = TurnFlow::default();
        assert!(!turn.turn_over("t1"));
        turn.completed_turns.insert("t1".to_owned(), ());
        assert!(turn.turn_over("t1") && !turn.turn_over("t2"));
    }

    /// A steer splits a provider turn into parts at block offsets: a block
    /// index maps to the part it falls in and its index there.
    #[test]
    fn a_block_maps_to_its_steer_part() {
        let mut turn = TurnFlow::default();
        turn.steer_splits.insert("t".to_owned(), vec![(3, "t-2".to_owned()), (7, "t-3".to_owned())]);
        assert_eq!(turn.steer_part_for("t", 1), ("t".to_owned(), 1));
        assert_eq!(turn.steer_part_for("t", 5), ("t-2".to_owned(), 2));
        assert_eq!(turn.steer_part_for("t", 9), ("t-3".to_owned(), 2));
        assert_eq!(turn.steer_part_for("other", 4), ("other".to_owned(), 4));
    }

    /// A bubble text is kept only when it differs from what was sent, and
    /// the queue waiting for echoes is bounded.
    #[test]
    fn display_texts_are_kept_only_when_they_differ() {
        let mut turn = TurnFlow::default();
        turn.remember_display_text("same".into(), "same".into());
        turn.remember_display_text("full".into(), "  ".into());
        assert!(turn.pending_displays.is_empty());
        for i in 0..80 {
            turn.remember_display_text(format!("full {i}"), format!("shown {i}"));
        }
        assert_eq!(turn.pending_displays.len(), 64);
        assert_eq!(turn.stored_display("t", "x"), None);
    }

    #[test]
    fn a_retired_session_names_where_it_went() {
        let mut handoff = HandoffState::default();
        assert_eq!(handoff.handoff_readonly_notice(), None);
        assert!(!handoff.handoff_quiescing() && !handoff.is_input_locked());
        assert!(handoff.handoff_prefix().is_empty() && handoff.handoff_back_origin().is_none());
        let to = ProviderId::resolve("codex").expect("codex is registered");
        handoff.handed_off_to = Some((to, "s-2".into()));
        let notice = handoff.handoff_readonly_notice().expect("a notice");
        assert!(notice.starts_with("Continued in ") && notice.ends_with(" — open the new session"), "{notice}");
    }

    #[test]
    fn a_quiet_session_has_no_notice() {
        let notices = Notices::default();
        assert_eq!(notices.banner_text(), None);
        assert!(notices.child_failure().is_none() && notices.mode_notice().is_none() && notices.banner_action().is_none());
    }
}
