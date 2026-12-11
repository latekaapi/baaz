//! The session apart from its view (D Q5 #2).
//!
//! A [`SessionRuntime`] is one session's model: the provider lane (the
//! `Provider` handle and the task draining its events), the
//! [`SessionStore`](session_store::SessionStore) the transcript folds into,
//! the turn state (sending, running, the queue, the optimistic bubbles), the
//! approvals and questions waiting on the person, the model / effort / mode
//! picks, plan mode, the outgoing attachments, the banners and the clocks.
//! Most of that sits in owners grouped by lifetime and reader
//! ([`runtime_parts`](super::runtime_parts)): the runtime holds them, and
//! behaviour that reads one owner alone is a method on that owner.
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
//!   view redraws on every one; the runtime's own methods do not `notify`, so a watcher of its state subscribes as well as
//!   observes (an `Entity::as_mut` write from outside still notifies).
//!
//! Dropping the runtime hangs up its provider child ([`Drop`]); dropping a
//! view does not.

use super::*;

// Unit tests inject saved Muse wire frames into a neutral session lane.
#[cfg(test)]
#[cfg(feature = "probe")]
mod test_replay {
    pub(super) use provider_muse::replay::Folder;
}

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
    pub(super) test_wire: test_replay::Folder,
    /// A `--replay` session: the transcript is a file, and every command is
    /// refused rather than quietly dropped.
    pub(super) replay: bool,
    /// `meta`, or `echo` under `BAAZ_PROVIDER=echo`.
    pub(super) provider_id: String,
    /// The provider event lane owned by this runtime. A new session may
    /// start in [`lane::Lane::Opening`] before its provider attaches.
    pub(super) lane: lane::Lane,
    pub(super) lane_reaper: crate::wire::LaneReaper,
    /// The workspace the session runs in, for the header and the empty
    /// state, and the key its prompt history is written under. Never
    /// reassigned.
    pub(super) workspace: String,
    pub(super) attachments: outgoing_attachments::Attachments,
    /// docs/90 the stopped replies Baaz kept, for a reopened history
    /// that comes back without their words, or without them at all, each
    /// with the turn it came after
    /// ([`SessionRuntime::restore_stopped_turns`]). Emptied as they are used.
    pub(crate) stopped_turns: Vec<crate::transcripts::KeptStop>,
    #[cfg(feature = "probe")]
    pub(super) probe: probe_state::Probe,
    pub(super) picks: picks::Picks,
    pub(super) backfill: events::Backfill,
    /// when the provider last said anything (ms, Baaz's
    /// clock): what the stall rules measure quiet from.
    pub(crate) last_event_ms: i64,
    /// "Show full output" fetches by tool block id: what the server's stored
    /// bytes came back as. The fold keeps the fetch handle (`outputRef`); this
    /// keeps the result, so the card renders fetched lines without the fold
    /// ever changing.
    pub(super) full_outputs: HashMap<String, full_output::Fetch>,
    /// Automatic compaction's state and its one timer.
    pub(super) auto_compact: super::auto_compact::AutoCompact,
    /// Where this view's own `session/start` stands. A new muse session
    /// opens its view on the click, before the server answers, so sends
    /// made meanwhile wait for the start instead of reaching a session the
    /// server does not know yet.
    pub(super) start: StartState,
    /// The new-session row's facts: set by the window when
    /// this session activates as an unsent draft, `None` otherwise. The
    /// row hides on its own once a turn starts.
    pub(super) new_row: Option<crate::session::pickers::NewRow>,
    pub(super) restore: Restore,
    /// Foreground tasks that die with the runtime: the lane's event loop,
    /// command acks, the clocks.
    pub(super) tasks: Vec<Task<()>>,
    /// The turn stream ([`TurnFlow`](runtime_parts::TurnFlow)).
    pub(crate) turn: runtime_parts::TurnFlow,
    /// What waits on the person ([`Asks`](runtime_parts::Asks)).
    pub(crate) asks: runtime_parts::Asks,
    /// Plan mode, a client-side overlay (spec §3.1) ([`PlanMode`](runtime_parts::PlanMode)).
    pub(crate) plan_mode: runtime_parts::PlanMode,
    /// The session's folder ([`FolderState`](runtime_parts::FolderState)).
    pub(crate) folder: runtime_parts::FolderState,
    /// Work this session handed out ([`Delegation`](runtime_parts::Delegation)).
    pub(crate) delegation: runtime_parts::Delegation,
    /// A hand-off from or to this session ([`HandoffState`](runtime_parts::HandoffState)).
    pub(crate) handoff: runtime_parts::HandoffState,
    /// What the session tells the person over its transcript ([`Notices`](runtime_parts::Notices)).
    pub(crate) notices: runtime_parts::Notices,
    /// Words on their way back to the composer ([`Recall`](runtime_parts::Recall)).
    pub(crate) recall: runtime_parts::Recall,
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
        &self.attachments.quotes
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
        &self.attachments.sent_items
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
        let provider = ProviderId::resolve(&provider_id)
            .unwrap_or_else(|error| panic!("a session host names no registered provider: {error}"));
        let agent = baaz_core::handoff::wire_provider(provider);
        let mut this = Self {
            store: session_store::SessionStore::new(&session_id, agent, workspace.clone()),
            read_only: false,
            #[cfg(feature = "probe")]
            #[cfg(test)]
            test_wire: test_replay::Folder::new(),
            session_id,
            replay: false,
            provider_id,
            lane: lane::Lane::unattached(),
            lane_reaper: crate::wire::LaneReaper::for_app(cx),
            workspace,
            attachments: Default::default(),
            stopped_turns: Vec::new(),
            #[cfg(feature = "probe")]
            probe: Default::default(),
            picks: Default::default(),
            backfill: events::Backfill::default(),
            last_event_ms: baaz_core::clock::now_ms() as i64,
            full_outputs: HashMap::new(),
            auto_compact: Default::default(),
            start: StartState::Started,
            new_row: None,
            restore: Default::default(),
            tasks: Vec::new(),
            turn: Default::default(),
            asks: runtime_parts::Asks {
                external_approvals: ExternalApprovalStore::empty(),
                external_questions: lane::ExternalQuestions::default(),
                own_asks: Default::default(),
                answers: HashMap::new(),
                parked_card_drafts: None,
                escalations: HashMap::new(),
                question_started: HashMap::new(),
                retry_started: None,
                countdown: None,
            },
            plan_mode: Default::default(),
            folder: runtime_parts::FolderState {
                memory_watch: lane::MemoryWatch::default(),
                folder_seen: FolderSeen::default(),
                checkpoints,
                undo: super::undo::UndoBook::default(),
                branches_share_folder,
                branch_counts: HashMap::new(),
            },
            delegation: Default::default(),
            handoff: Default::default(),
            notices: Default::default(),
            recall: runtime_parts::Recall {
                pending_prompt: None,
                retry_view: None,
                history: history::Cursor::new(Vec::new()),
            },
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
        let previous = self.attachments.sent_items.iter().map(|item| item.turn_id.clone()).collect();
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
        sent.extend(self.attachments.sent_items.iter().filter(|item| !previous.contains(&item.turn_id)).cloned());
        if sent != self.attachments.sent_items {
            self.attachments.sent_items = sent;
            cx.emit(RuntimeEvent::SentItemsChanged);
        }
        if self.delegation.goal.is_none() {
            self.delegation.goal = goal;
        }
        for (turn, shown) in displays.by_turn {
            self.turn.display_overrides.by_turn.entry(turn).or_insert(shown);
        }
        self.turn.display_overrides.branch_inputs.extend(displays.branch_inputs);

        // Replay may already have folded the expanded input. Update the
        // existing turn in place, preserving its id, position and metadata.
        let mut corrections = Vec::new();
        if !self.turn.display_overrides.by_turn.is_empty() || !self.turn.display_overrides.branch_inputs.is_empty() {
            for turn in self.session().into_iter().flat_map(|s| &s.turns) {
                if let Turn::User { id, text, .. } = turn {
                    if let Some(shown) = self.turn.stored_display(id, text).filter(|shown| *shown != text) {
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
