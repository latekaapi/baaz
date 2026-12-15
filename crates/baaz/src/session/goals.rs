//! A session's goal: "keep going until the tests
//! pass" on every provider. The session holds the record
//! ([`baaz_core::goals::Goal`]); the app judges each goal turn
//! (`crate::goals`), so this half only starts, counts, pauses and stops.
//!
//! How a goal reaches the provider:
//! * [`provider::ProviderTrait::GoalCommand`] (Codex, Muse since docs/90
//!   3.8): `SetGoal` with the goal's words; the provider keeps working
//!   toward it and wakes its own turns. On Muse
//!   ([`provider::ProviderTrait::GoalQueuesMessages`], docs/90 3.9) a goal
//!   set by the person's message is set once that message's turn has
//!   finished (held here until then, like Claude Code's `/goal`): set
//!   first, its goal turn ran and the message waited queued behind it.
//! * [`provider::ProviderTrait::GoalSlashCommand`] (Claude Code): its own
//!   `/goal <words>` message, sent once the person's message that set it
//!   has finished (held here until then, so a Stop can still drop it: the
//!   CLI cannot take back a line it was given).
//! * Anything else (an ACP agent): the message alone; Baaz's own evaluator
//!   (or, with none, the person) judges each turn and sends the next.
//!
//! Keyed by session id: the `goal` table (`baaz_core::db::goals`).

use baaz_core::goals::{Detected, Goal, GoalState};
use gpui::Context;

use super::{Banner, RuntimeEvent, SessionEvent, SessionRuntime};

/// The marker row's text after a stop: the prefix, then the condition. The
/// row rides the `SessionStarted` marker kind, which nothing else in Baaz
/// sends; the transcript draws it by this prefix (`crate::transcript`).
pub(crate) const GOAL_STOPPED_PREFIX: &str = "Goal stopped: ";

/// The pill's line when the provider had no goal to pause (docs/90 3.10):
/// nothing more is sent, and Resume sets the goal again. No provider name
/// .
pub(crate) const PAUSE_REFUSED: &str = "Paused here. The agent held no goal to pause; Resume sets it again.";

/// How long a reopened session's own events get to land (a turn the
/// provider woke on the resume) before Baaz sets a goal on it: never a
/// goal set on a busy session, which nothing probed (docs/90 3.9, 3.10).
const REOPEN_SETTLE: std::time::Duration = std::time::Duration::from_secs(2);

/// Whether `text` is one of the messages a goal sends on its own (its
/// first words, a continue, a failing check, a provider's `/goal`).
fn is_goal_message(text: &str) -> bool {
    // A continue or a failing check is framed as Baaz's (docs/90 5.4).
    let text = baaz_core::origin::words(text);
    matches!(typed(text), Some(Typed::Set(_)))
        || text.starts_with("Work toward this goal until it is met: ")
        || text.starts_with("Keep going until the goal is met: ")
        || text.starts_with("Baaz ran `")
}

/// The first words a goal sends on a provider that holds none natively.
pub(crate) fn work_toward_text(condition: &str) -> String {
    format!("Work toward this goal until it is met: {condition}")
}

/// What a typed `/goal` asks for: set one, or one of its verbs (docs/90
/// 3.7: `/goal resume` once made a goal called "resume").
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Typed {
    Set(String),
    Pause,
    Resume,
    Clear,
}

/// `/goal <condition>`, `/goal pause`, `/goal resume` or `/goal clear`;
/// anything else is not a goal line.
pub(crate) fn typed(text: &str) -> Option<Typed> {
    let rest = text.trim().strip_prefix("/goal")?;
    if !rest.is_empty() && !rest.starts_with(char::is_whitespace) {
        return None;
    }
    match rest.trim().to_lowercase().as_str() {
        "" => None,
        "clear" | "stop" => Some(Typed::Clear),
        "pause" => Some(Typed::Pause),
        "resume" | "continue" => Some(Typed::Resume),
        _ => Some(Typed::Set(rest.trim().to_owned())),
    }
}

impl SessionRuntime {
    /// docs/90 12.9: whether the running turn was started by the person's own
    /// message: the one right above its first words — every one, where several
    /// stand there together — and neither framed as someone else's ([`baaz_core::origin::parse`]: a wake, a notice, a
    /// lead's or another session's) nor one a goal sends. A turn the provider
    /// started by itself has none above it. What joins the turn later, from
    /// anyone, changes nothing.
    pub(crate) fn turn_is_the_persons(&self) -> bool {
        let (Some(running), Some(session)) = (&self.turn.running, self.session()) else { return false };
        let Some(first) = session.turns.iter().position(|turn| turn.id() == running.turn_id) else { return false };
        let mut above = session.turns[..first].iter().rev().map_while(|turn| match turn {
            aui_protocol::Turn::User { text, .. } => Some(text),
            aui_protocol::Turn::Assistant { .. } => None,
        });
        let theirs = |text: &String| baaz_core::origin::parse(text).is_none() && !is_goal_message(text);
        above.next().is_some_and(theirs) && above.all(theirs)
    }

    /// The person's message, sent: an explicit form in the typed words sets
    /// the goal ([`baaz_core::goals::detect`], docs/90 3.1, 12.4), a less
    /// certain one or a possible end offers the chip (15.1). `text` is the
    /// composer's words alone: files, folded pastes and quotes join the
    /// message later, in `submit`. A typed `/goal` is the goal itself.
    pub(crate) fn send_with_goal(&mut self, text: String, cx: &mut Context<Self>) {
        if let Some(typed) = typed(&text) {
            if let Some(waiting) = self.restore.goals.as_mut() {
                waiting.push(super::runtime::GoalInput::Command(text));
                return;
            }
            match typed {
                // Where the goal is a command of its own, a typed goal
                // left no words: an empty transcript under "New session".
                // Its words go as the person's message too, as a goal said in
                // a sentence does. Mid-turn it only sets the goal.
                Typed::Set(condition) => {
                    let says = self.provider_kind().has(provider::ProviderTrait::GoalCommand) && !self.turn.turn_running();
                    let first = says.then(|| condition.clone());
                    self.start_goal(condition, first, cx)
                }
                // With no goal of Baaz's to stop (a relaunch dropped it, or
                // it was set outside Baaz), Claude Code's own `/goal clear`
                // still reaches it.
                Typed::Clear if !self.delegation.goal.as_ref().is_some_and(|g| g.state != GoalState::Stopped)
                    && self.provider_kind().has(provider::ProviderTrait::GoalSlashCommand) =>
                {
                    self.submit(text, cx)
                }
                Typed::Clear => self.stop_goal(cx),
                Typed::Pause if self.delegation.goal.as_ref().is_some_and(|g| g.state.active() || g.state == GoalState::WaitingForYou) => {
                    self.pause_goal(Some("Paused by you.".into()), cx)
                }
                Typed::Resume if self.delegation.goal.as_ref().is_some_and(GoalState::resumable) => self.resume_goal(cx),
                Typed::Pause | Typed::Resume => self.set_banner(Some(Banner::plain(
                    if matches!(typed, Typed::Pause) { "No running goal to pause." } else { "No paused goal to resume." },
                )), cx),
            }
            return;
        }
        // The person answered what the goal's last turn asked: the goal
        // carries on, judged again when this turn ends (docs/90 3.3).
        if let Some(goal) = self.delegation.goal.as_mut().filter(|g| g.state == GoalState::WaitingForYou) {
            goal.state = GoalState::Running;
            goal.reason = None;
            self.save_goal(cx);
            cx.emit(RuntimeEvent::Changed);
        }
        let running_goal = self.delegation.goal.as_ref().is_some_and(|g| g.state.active());
        match baaz_core::goals::detect(&text) {
            Detected::Set(condition) if !running_goal => self.start_goal(condition, Some(text), cx),
            Detected::Offer(condition) if !running_goal => {
                self.delegation.goal_offer = Some(condition);
                cx.emit(RuntimeEvent::Changed);
                self.submit_or_steer(text, cx);
            }
            // docs/90 7.3: the person's Enter mid-turn steers or queues by
            // the provider's capability.
            _ => self.submit_or_steer(text, cx),
        }
    }

    /// Start a goal on `condition`, sending `first` (the person's message)
    /// or, when the goal was typed, the words that start the work.
    pub(crate) fn start_goal(&mut self, condition: String, first: Option<String>, cx: &mut Context<Self>) {
        let provider = self.provider_kind();
        // docs/90 3.4: a check only when the condition names one — never
        // the folder's test command for any goal.
        let named = baaz_core::goals::named_check(&condition);
        let check = match &named {
            baaz_core::goals::NamedCheck::Command(command) => Some(command.clone()),
            baaz_core::goals::NamedCheck::ProjectTests => baaz_core::goals::project_check_command(std::path::Path::new(&self.workspace)),
            baaz_core::goals::NamedCheck::None => None,
        };
        let native = provider.has(provider::ProviderTrait::GoalCommand) || provider.has(provider::ProviderTrait::GoalSlashCommand);
        let limits = baaz_core::goals::limits_for(baaz_core::billing::mode(provider));
        let mut goal = Goal::new(&self.session_id, provider.as_str(), &condition, check, native, limits, now());
        goal.project_check = named == baaz_core::goals::NamedCheck::ProjectTests;
        goal.totals_mark = Some(self.store.side().totals.total_tokens);
        let native_text = goal.native_text();
        self.delegation.goal = Some(goal);
        self.delegation.goal_offer = None;
        self.save_goal(cx);
        // docs/90 3.9: on Muse the person's message goes first, as
        // its own turn, and the goal is set when it has finished: Muse's
        // goal turn then starts on an idle session (the probed case) and
        // nothing waits queued behind it.
        let held_command = provider.has(provider::ProviderTrait::GoalQueuesMessages) && first.is_some();
        if provider.has(provider::ProviderTrait::GoalCommand) && !held_command {
            self.send_goal_command(Some(native_text.clone()), false, cx);
        }
        // A provider whose own goal wakes its turn (Codex, Muse: probed in
        // docs/90 2.11 and 3.8) needs no first words of Baaz's; a typed
        // Claude goal's first message is its `/goal`.
        let wakes_itself = provider.has(provider::ProviderTrait::GoalCommand) || provider.has(provider::ProviderTrait::GoalSlashCommand);
        let opening = first.unwrap_or_else(|| if wakes_itself { String::new() } else { work_toward_text(&condition) });
        let slash = provider.has(provider::ProviderTrait::GoalSlashCommand).then(|| format!("/goal {native_text}"));
        let held = if held_command { Some(native_text) } else { slash.clone() };
        if opening.is_empty() {
            // Typed: the provider's own goal is the first message, and it
            // works on until it judges the goal met (probed: "Goal set: …",
            // then the work, inside one turn).
            if let Some(slash) = slash {
                self.send_or_queue(slash, cx);
            }
        } else {
            self.submit(opening, cx);
            // After the person's message, held here until it finishes
            // ([`Self::goal_turn_ended`]), so Stop can drop it.
            if let Some(goal) = self.delegation.goal.as_mut() {
                goal.native_pending = held;
            }
            // Stored with it (docs/90 3.10): a quit during the message
            // keeps the goal the provider has not had yet.
            self.save_goal(cx);
        }
        cx.emit(RuntimeEvent::Changed);
        cx.emit(SessionEvent::GoalChanged);
    }

    /// The chip's "Keep going until …": the offered goal, set. The message
    /// already went; the goal's first turn is the work toward it.
    pub(crate) fn accept_goal_offer(&mut self, cx: &mut Context<Self>) {
        if let Some(condition) = self.delegation.goal_offer.take() {
            self.start_goal(condition, None, cx);
        }
    }

    /// The chip's dismiss: nothing is set.
    pub(crate) fn dismiss_goal_offer(&mut self, cx: &mut Context<Self>) {
        if self.delegation.goal_offer.take().is_some() {
            cx.emit(RuntimeEvent::Changed);
        }
    }

    /// A live turn of the session finished: a running goal counts it and
    /// the app judges it (`crate::goals`).
    pub(super) fn goal_turn_ended(&mut self, turn_id: &str, meta: &aui_protocol::TurnMeta, cx: &mut Context<Self>) {
        // A goal waiting for the person is judged again by the turn that
        // follows their answer to a card (docs/90 3.3).
        let goal_command = self.provider_kind().has(provider::ProviderTrait::GoalCommand);
        let Some(goal) = self.delegation.goal.as_mut().filter(|g| matches!(g.state, GoalState::Running | GoalState::WaitingForYou)) else { return };
        if goal.last_turn.as_deref() == Some(turn_id) {
            // Counted already (a Pause banked it), and resumed before it
            // ended: Muse's goal goes now, unjudged.
            if goal_command {
                self.send_native_pending(cx);
            }
            return;
        }
        // The person's message that set the goal finished: the provider's
        // own goal goes now. Muse's waits for the judgement
        // ([`Self::settle_goal`]): a check that already passes meets the
        // goal without waking a goal turn.
        if !goal_command {
            self.send_native_pending(cx);
        }
        let session_total = self.store.side().totals.total_tokens;
        let Some(goal) = self.delegation.goal.as_mut() else { return };
        goal.last_turn = Some(turn_id.to_owned());
        let shown = goal.shown_tokens(session_total);
        goal.count_turn(meta.tokens_in + meta.tokens_out);
        // A turn's own footer can count less than the running total did
        // (cached input): what the pill showed stays the goal's, so the
        // next turn adds to it.
        if goal.provider_tokens.is_none() {
            goal.tokens = goal.tokens.max(shown);
        }
        goal.totals_mark = Some(session_total);
        goal.stall = None;
        self.save_goal(cx);
        cx.emit(RuntimeEvent::Changed);
        cx.emit(SessionEvent::GoalTurnEnded);
    }

    /// Pause: nothing more is sent until Resume, and the person's own
    /// words are never taken back. What the running
    /// turn spent so far stays the goal's.
    ///
    /// On Muse ([`provider::ProviderTrait::GoalQueuesMessages`]) the pause
    /// is `goal/pause` alone: it ends Muse's goal turn itself (probed), and
    /// a stop beside it once retracted that turn and released the
    /// person's queued message. A goal not set on Muse yet (its message's
    /// turn still runs) has no goal turn to pause: that turn is stopped
    /// (the pill said Paused while it worked on). So it is elsewhere,
    /// without a retract.
    pub(crate) fn pause_goal(&mut self, reason: Option<String>, cx: &mut Context<Self>) {
        let running_turn = self.turn.running.as_ref().map(|r| r.turn_id.clone());
        let session_total = self.store.side().totals.total_tokens;
        let Some(goal) = self.delegation.goal.as_mut().filter(|g| g.state.active() || g.state == GoalState::WaitingForYou) else { return };
        if goal.state == GoalState::Running {
            goal.bank_run(session_total, running_turn.as_deref());
        }
        goal.state = GoalState::Paused;
        goal.reason = reason;
        let native = goal.native_text();
        let held = goal.native_pending.is_some();
        self.save_goal(cx);
        let provider = self.provider_kind();
        if provider.has(provider::ProviderTrait::GoalCommand) && !held {
            self.send_pause_command(native, cx);
        }
        if self.turn.turn_running() && (held || !provider.has(provider::ProviderTrait::GoalQueuesMessages)) {
            self.stop_turn_without_retract(cx);
        }
        cx.emit(RuntimeEvent::Changed);
        cx.emit(SessionEvent::GoalChanged);
    }

    /// Resume a paused (or budget-reached, or blocked) goal: the ceiling
    /// starts over from now, and the next turn goes. The pill's turns,
    /// tokens and time carry on (docs/90 3.9).
    pub(crate) fn resume_goal(&mut self, cx: &mut Context<Self>) {
        let session_total = self.store.side().totals.total_tokens;
        let turn_running = self.turn.turn_running();
        let Some(goal) = self.delegation.goal.as_mut().filter(|g| GoalState::resumable(g)) else { return };
        goal.start_run(now());
        goal.state = GoalState::Running;
        goal.reason = None;
        goal.resume_at = None;
        goal.same_failures = 0;
        goal.totals_mark = Some(session_total);
        let (native, text) = (goal.native_text(), goal.continue_text(None));
        // Paused before the message that set it finished: the provider's
        // own goal was never sent, so it goes now, as the next turn.
        let pending = goal.native_pending.take();
        let goal_command = self.provider_kind().has(provider::ProviderTrait::GoalCommand);
        if goal_command && pending.is_some() && turn_running {
            // Muse: the message's turn still runs; its end sets the goal
            // (never a `goal/set` on a busy session, which nothing probed).
            if let Some(goal) = self.delegation.goal.as_mut() {
                goal.native_pending = pending;
            }
            self.save_goal(cx);
        } else if goal_command {
            self.save_goal(cx);
            // The provider's own goal, active again, wakes its turn (Codex,
            // Muse: probed in docs/90 2.11 and 3.8): no words of Baaz's.
            self.send_goal_command(Some(native), false, cx);
        } else {
            self.save_goal(cx);
            self.send_or_queue(pending.unwrap_or(text), cx);
        }
        cx.emit(RuntimeEvent::Changed);
        cx.emit(SessionEvent::GoalChanged);
    }

    /// Stop (the pill's, or a typed `/goal clear`): the goal ends and
    /// nothing else does (docs/90 3.2, D9). The person's running turn and
    /// its prompt stay; a goal message Baaz still holds is dropped; the
    /// provider's own goal is cleared (Codex `SetGoal None`; Claude Code's
    /// `/goal clear`, which the CLI runs after the running turn); a row
    /// says the goal stopped, and the agent is told with the person's next
    /// message. The composer's Stop still stops the turn.
    ///
    /// One turn is ended: Claude Code's own goal loop, which runs inside
    /// the `/goal` turn until the goal is met. That turn
    /// is the goal, not the person's, so it stops without a retract.
    pub(crate) fn stop_goal(&mut self, cx: &mut Context<Self>) {
        let Some(goal) = self.delegation.goal.as_mut().filter(|g| g.state != GoalState::Stopped) else { return };
        let settled = goal.state == GoalState::Met;
        goal.state = GoalState::Stopped;
        goal.stop_told = false;
        // Never sent: the provider never had it, so there is nothing to clear.
        let unsent = goal.native_pending.take().is_some();
        let condition = goal.condition.clone();
        self.save_goal(cx);
        self.drop_held_goal_sends();
        let provider = self.provider_kind();
        if !settled && !unsent && provider.has(provider::ProviderTrait::GoalCommand) {
            self.send_goal_command(None, false, cx);
        }
        if !settled && !unsent && provider.has(provider::ProviderTrait::GoalSlashCommand) {
            if self.turn.turn_running() && self.running_turn_is_goal_command() {
                self.stop_turn_without_retract(cx);
            }
            self.send_or_queue("/goal clear".to_owned(), cx);
        }
        self.note_goal_stopped(&condition, cx);
        cx.emit(RuntimeEvent::Changed);
        cx.emit(SessionEvent::GoalChanged);
    }

    /// The provider's own goal, held until the person's message that set
    /// it finished, goes now: Muse's `goal/set`, Claude Code's `/goal`.
    pub(crate) fn send_native_pending(&mut self, cx: &mut Context<Self>) {
        let Some(pending) = self.delegation.goal.as_mut().and_then(|g| g.native_pending.take()) else { return };
        if self.provider_kind().has(provider::ProviderTrait::GoalCommand) {
            self.send_goal_command(Some(pending), false, cx);
        } else {
            self.send_or_queue(pending, cx);
        }
    }

    /// Goal messages still waiting for the session to start are dropped
    /// (a Stop before the lane landed).
    fn drop_held_goal_sends(&mut self) {
        if let Some(queue) = self.start_queue() {
            queue.sends.retain(|text| !is_goal_message(text));
        }
    }

    /// Whether the newest submission, which the running turn is answering
    /// on a provider that takes one line at a time, is one the goal sent
    /// (its `/goal <condition>`, a continue): then the turn is the goal's
    /// work, not the person's.
    fn running_turn_is_goal_command(&self) -> bool {
        self.store.last_command_text().is_some_and(is_goal_message)
    }

    /// End the running turn and keep what it wrote: no retract, so nothing
    /// goes back to the composer.
    fn stop_turn_without_retract(&mut self, cx: &mut Context<Self>) {
        let command = provider::Command::InterruptTurn {
            request_id: provider::new_request_id(),
            session_id: self.session_id.clone(),
            turn: self.turn.running.as_ref().map(|r| r.turn_id.clone()),
            retract: false,
        };
        self.provider_send(command, cx, |this, result, cx| {
            if let Err(error) = result {
                this.report_provider_error(&error, cx);
            }
        });
    }

    /// The transcript's one-line row: "Goal stopped · `<condition>`"
    /// (what Baaz did is drawn as a row, never a bubble).
    fn note_goal_stopped(&mut self, condition: &str, cx: &mut Context<Self>) {
        let id = format!("goal-stopped-{}", now());
        let text = format!("{GOAL_STOPPED_PREFIX}{condition}");
        self.append_client_block(&id, aui_protocol::Block::Marker { kind: aui_protocol::MarkerKind::SessionStarted, text });
        cx.emit(RuntimeEvent::EntriesAppended);
    }

    /// The notice the person's next message carries after a stop, once
    /// (a stopped goal kept steering the next turn). Never on a
    /// `/` command, which the provider would no longer read as one.
    pub(super) fn take_goal_stop_notice(&mut self, text: &str, cx: &mut Context<Self>) -> Option<String> {
        if text.starts_with('/') {
            return None;
        }
        let goal = self.delegation.goal.as_mut().filter(|g| g.state == GoalState::Stopped && !g.stop_told)?;
        goal.stop_told = true;
        let notice = goal.stopped_notice();
        self.save_goal(cx);
        Some(notice)
    }

    /// Whether the session waits on the person now (docs/90 3.3): a
    /// question card the last turn left unanswered, or a prompt or approval
    /// the provider holds open. A reply that merely ends in "?" is not one.
    pub(crate) fn asks_the_person(&self) -> bool {
        if self.waiting_on_you().is_some() {
            return true;
        }
        let Some(session) = self.session() else { return false };
        session.turns.iter().rev().find_map(|turn| match turn {
            aui_protocol::Turn::Assistant { blocks, .. } => Some(blocks.iter().any(|block| matches!(block, aui_protocol::Block::Question { answer: None, .. }))),
            _ => None,
        }) == Some(true)
    }

    /// docs/90 3.6: the provider's own count of the goal's tokens moved
    /// (a live tick): refresh the pill and store the high-water mark
    /// so a quit at any moment keeps it (docs/90 11.8).
    pub(super) fn provider_goal_progress(&mut self, tokens_used: u64, cx: &mut Context<Self>) {
        if let Some(waiting) = self.restore.goals.as_mut() {
            waiting.push(super::runtime::GoalInput::Progress(tokens_used));
            return;
        }
        let Some(goal) = self.delegation.goal.as_mut().filter(|g| g.state == GoalState::Running) else { return };
        if goal.provider_tokens != Some(tokens_used) {
            goal.provider_tokens = Some(tokens_used);
            self.save_goal(cx);
            cx.emit(RuntimeEvent::Changed);
        }
    }

    /// The session's running token total (the provider's own count, when
    /// it reports one): what the goal pill counts a running turn from.
    pub(crate) fn store_totals(&self) -> u64 {
        self.store.side().totals.total_tokens
    }

    /// Nothing can judge the goal (docs/90 3.5): the pill says the person
    /// does ("Stop it when you are satisfied").
    pub(crate) fn judge_by_person(&mut self, cx: &mut Context<Self>) {
        let Some(goal) = self.delegation.goal.as_mut().filter(|g| !g.judged_by_person) else { return };
        goal.judged_by_person = true;
        self.save_goal(cx);
        cx.emit(RuntimeEvent::Changed);
    }

    /// docs/87 18.10: the backend's own word on the goal
    /// ([`provider::ProviderEvent::GoalStatus`]). A running goal the agent
    /// calls `blocked` waits for the person now, rather than after three
    /// identical failing checks. `complete` meets a goal that names no
    /// check (docs/90 3.5: the provider's own completion is its only
    /// judge); with a check, Baaz's check decides at the turn's end.
    pub(super) fn provider_goal_status(&mut self, status: &str, cx: &mut Context<Self>) {
        if let Some(waiting) = self.restore.goals.as_mut() {
            waiting.push(super::runtime::GoalInput::Status(status.to_owned()));
            return;
        }
        if !self.delegation.goal.as_ref().is_some_and(|goal| goal.state == GoalState::Running) {
            return;
        }
        if status == "complete" {
            let unchecked = self.delegation.goal.as_ref().is_some_and(|goal| {
                goal.check.is_none() && !(goal.project_check && baaz_core::goals::project_check_command(std::path::Path::new(&self.workspace)).is_some())
            });
            if unchecked {
                self.bank_running_turn();
                self.settle_goal(GoalState::Met, Some("met, by the agent's goal status".into()), None, None, cx);
            }
            return;
        }
        if status != "blocked" {
            return;
        }
        // Plain words: the pill's caption draws no Markdown; no provider
        // name in the copy.
        self.bank_running_turn();
        let reason = "The agent says it is blocked. It needs you: answer it, then Resume.".to_owned();
        self.settle_goal(GoalState::Blocked, None, Some(reason), None, cx);
    }

    /// The backend settles its goal before the turn that did the work ends,
    /// and a settled goal counts no turn: that turn is counted here, once
    ///.
    fn bank_running_turn(&mut self) {
        let turn = self.turn.running.as_ref().map(|r| r.turn_id.clone());
        let total = self.store.side().totals.total_tokens;
        if let Some(goal) = self.delegation.goal.as_mut() {
            goal.bank_run(total, turn.as_deref());
        }
    }

    /// The app's verdict on the goal: its new state (met, still running
    /// with the next message, paused at a limit) and the check's line.
    pub(crate) fn settle_goal(&mut self, state: GoalState, check_line: Option<String>, reason: Option<String>, next: Option<String>, cx: &mut Context<Self>) {
        let goal_command = self.provider_kind().has(provider::ProviderTrait::GoalCommand);
        let Some(goal) = self.delegation.goal.as_mut() else { return };
        goal.state = state;
        if check_line.is_some() {
            goal.last_check = check_line;
        }
        goal.reason = reason;
        // Muse's goal held for this judgement (docs/90 3.9): met, it was
        // never needed (nothing to clear); still running, it goes now.
        let held = goal_command && matches!(state, GoalState::Met | GoalState::Running) && goal.native_pending.is_some();
        let pending = if held { goal.native_pending.take() } else { None };
        let clear_native = state == GoalState::Met && goal_command && !held;
        self.save_goal(cx);
        if clear_native {
            self.send_goal_command(None, false, cx);
        }
        if state == GoalState::Running && pending.is_some() {
            self.send_goal_command(pending, false, cx);
        }
        if let Some(text) = next {
            self.send_or_queue(text, cx);
        }
        cx.emit(RuntimeEvent::Changed);
        cx.emit(SessionEvent::GoalChanged);
    }

    /// A usage limit stopped the goal: it waits, and resumes by itself at
    /// `resume_at` (15.4).
    pub(crate) fn wait_goal_for_usage(&mut self, resume_at: i64, cx: &mut Context<Self>) {
        let Some(goal) = self.delegation.goal.as_mut().filter(|g| g.state == GoalState::Running) else { return };
        goal.state = GoalState::UsageWait;
        goal.resume_at = Some(resume_at);
        goal.reason = Some("the provider's usage limit".to_owned());
        self.save_goal(cx);
        cx.emit(RuntimeEvent::Changed);
    }

    /// The wait is over: the goal runs again. A provider that holds the
    /// goal (Codex, Muse) has its own goal set again, which wakes its turn:
    /// no words of Baaz's, which would wait queued behind that turn
    /// (docs/90 3.10, addendum). Elsewhere the continue goes.
    pub(crate) fn end_usage_wait(&mut self, cx: &mut Context<Self>) {
        let goal_command = self.provider_kind().has(provider::ProviderTrait::GoalCommand);
        let Some(goal) = self.delegation.goal.as_mut().filter(|g| g.state == GoalState::UsageWait) else { return };
        goal.state = GoalState::Running;
        goal.resume_at = None;
        goal.reason = None;
        let text = goal.continue_text(None);
        let objective = goal.native_pending.take().unwrap_or_else(|| goal.native_text());
        self.save_goal(cx);
        if goal_command {
            self.send_goal_command(Some(objective), false, cx);
        } else {
            self.send_or_queue(text, cx);
        }
        cx.emit(RuntimeEvent::Changed);
    }

    /// a goal the last run left
    /// running, on the runtime that reopened its session. A provider that
    /// holds the goal (Codex, Muse) gets no words of Baaz's — the restart's
    /// "Continue from where you stopped" waited queued behind the turn Muse
    /// woke on its own resume — but its goal, set once the reopened
    /// session's own events have landed and only on an idle session: a
    /// turn running then is judged at its end like any goal turn, and a
    /// goal still held goes then ([`Self::goal_turn_ended`]). Elsewhere
    /// the held `/goal` goes, else the continue. A goal waiting out a usage
    /// limit just comes back; its tick resumes it.
    pub(crate) fn carry_goal_after_restart(&mut self, goal: Goal, cx: &mut Context<Self>) {
        let running = goal.state == GoalState::Running;
        self.delegation.goal = Some(goal);
        if running && self.provider_kind().has(provider::ProviderTrait::GoalCommand) {
            self.save_goal(cx);
            self.tasks.push(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(REOPEN_SETTLE).await;
                let _ = this.update(cx, |rt, cx| rt.set_native_goal_if_idle(cx));
            }));
        } else if running {
            let held = self.delegation.goal.as_mut().and_then(|g| g.native_pending.take());
            self.save_goal(cx);
            self.send_or_queue(held.unwrap_or_else(|| crate::orchestra::CONTINUE_TEXT.to_owned()), cx);
        } else {
            self.save_goal(cx);
        }
        cx.emit(RuntimeEvent::Changed);
        cx.emit(SessionEvent::GoalChanged);
    }

    /// The reopened session has settled: with no turn running, the
    /// provider's goal is set (the held objective, else the goal's own
    /// words), which wakes its turn.
    pub(crate) fn set_native_goal_if_idle(&mut self, cx: &mut Context<Self>) {
        if self.turn.turn_running() || self.turn.submitting {
            return;
        }
        let Some(goal) = self.delegation.goal.as_mut().filter(|g| g.state == GoalState::Running) else { return };
        let objective = goal.native_pending.take().unwrap_or_else(|| goal.native_text());
        self.save_goal(cx);
        self.send_goal_command(Some(objective), false, cx);
    }

    /// Write the record (stamped now) off the UI thread.
    pub(crate) fn save_goal(&mut self, _cx: &mut Context<Self>) {
        let session_total = self.store.side().totals.total_tokens;
        let Some(goal) = self.delegation.goal.as_mut() else { return };
        goal.updated_at = now();
        goal.note_shown(session_total);
        let goal = goal.clone();
        crate::db::run(crate::db::path(), move |opened| {
            if let Err(error) = baaz_core::db::goals::save(&opened.conn, &goal) {
                crate::baaz_log!("db: the session's goal was not saved ({error})");
            }
        });
    }

    /// The app is quitting: a goal still pursued is stored as it stands
    /// now, on this thread (docs/90 11.8, its time was lost back to
    /// the last change).
    pub(crate) fn save_goal_at_quit(&mut self) {
        let session_total = self.store.side().totals.total_tokens;
        let Some(goal) = self.delegation.goal.as_mut().filter(|g| g.state.active()) else { return };
        goal.updated_at = now();
        goal.note_shown(session_total);
        let goal = goal.clone();
        crate::db::call(crate::db::path(), move |opened| baaz_core::db::goals::save(&opened.conn, &goal).ok());
    }

    /// The provider's goal paused. A provider that holds no goal to pause
    /// refuses (Muse's `missing_goal` after a relaunch lost its
    /// `goal/set`): the pill says so rather than a plain "Paused", and
    /// Resume sets the goal again because the provider no longer holds it.
    fn send_pause_command(&mut self, objective: String, cx: &mut Context<Self>) {
        let command = provider::Command::SetGoal { request_id: provider::new_request_id(), session_id: self.session_id.clone(), objective: Some(objective), paused: true };
        self.provider_send(command, cx, |this, result, cx| {
            let Err(error) = result else { return };
            crate::baaz_log!("goal: the provider refused its goal ({error})");
            let Some(goal) = this.delegation.goal.as_mut().filter(|g| g.state == GoalState::Paused) else { return };
            goal.reason = Some(PAUSE_REFUSED.to_owned());
            this.save_goal(cx);
            cx.emit(RuntimeEvent::Changed);
        });
    }

    fn send_goal_command(&mut self, objective: Option<String>, paused: bool, cx: &mut Context<Self>) {
        let command = provider::Command::SetGoal { request_id: provider::new_request_id(), session_id: self.session_id.clone(), objective, paused };
        self.provider_send(command, cx, |_, result, _| {
            if let Err(error) = result {
                crate::baaz_log!("goal: the provider refused its goal ({error})");
            }
        });
    }
}

fn now() -> i64 {
    baaz_core::clock::now_ms() as i64
}

/// `212k`, `1.4M`: tokens as the pill words them.
pub(crate) fn token_words(tokens: u64) -> String {
    match tokens {
        0..=999 => tokens.to_string(),
        1_000..=999_999 => format!("{}k", tokens / 1_000),
        _ => format!("{:.1}M", tokens as f64 / 1_000_000.0),
    }
}

/// The pill's model for `goal` at `now`, with the session's running token
/// total (`session_total`, for the running turn's share);
/// `None` once it was stopped.
pub(crate) fn pill_model(goal: &Goal, now: i64, session_total: u64) -> Option<aui::transcript::GoalPillModel> {
    use aui::transcript::GoalPillState as P;
    let state = match goal.state {
        GoalState::Running => P::Running,
        GoalState::Met => P::Met,
        GoalState::Paused => P::Paused,
        GoalState::Blocked => P::Blocked,
        GoalState::UsageWait => P::UsageWait,
        GoalState::BudgetReached => P::BudgetReached,
        // The pill's own words have no "waiting" state: Paused, with the
        // reason saying whose turn it is.
        GoalState::WaitingForYou => P::Paused,
        GoalState::Stopped => return None,
    };
    // Why it waits, else the last check's line, else how it is judged
    // (docs/90 3.4: "Check: npm test", never a check added unasked).
    let (total, run) = goal.token_counts(session_total);
    let mut check = goal.reason.clone().or_else(|| goal.last_check.clone()).unwrap_or_else(|| goal.judged_by());
    // Only a running goal spends against this ceiling. Keep the pause
    // reason intact (a reached token limit already gives the exact spend).
    if goal.run_base_tokens > 0 && goal.state == GoalState::Running {
        check = format!("{} tokens this run · {check}", token_words(run));
    }
    Some(aui::transcript::GoalPillModel {
        condition: goal.condition.clone().into(),
        state,
        elapsed: goal.elapsed(now).into(),
        turns: goal.turns,
        tokens: token_words(total).into(),
        check: Some(check.into()),
        workers: None,
        criteria: Vec::new(),
    })
}

impl super::SessionView {
    /// the goal pill above the composer (Pause or Resume,
    /// Stop), or the offer chip for a possible goal (15.1). `None` with
    /// neither.
    pub(crate) fn render_goal(&self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        use gpui::{prelude::*, px};
        let rt = self.runtime.read(cx);
        let runtime = self.runtime.clone();
        let session_total = rt.store_totals();
        let element = if let Some(mut model) = rt.delegation.goal.as_ref().and_then(|g| pill_model(g, now(), session_total)) {
            model.workers = rt.delegation.workers_cost.clone().map(Into::into);
            aui::transcript::goal_pill("goal-pill", model)
                .preview()
                .on_action(move |action, _, cx| {
                    runtime.update(cx, |rt, cx| match action {
                        aui::transcript::GoalAction::Pause => rt.pause_goal(Some("Paused by you.".into()), cx),
                        aui::transcript::GoalAction::Resume => rt.resume_goal(cx),
                        aui::transcript::GoalAction::Stop => rt.stop_goal(cx),
                    })
                })
                .into_any_element()
        } else {
            let condition = rt.delegation.goal_offer.clone()?;
            aui::transcript::goal_offer("goal-offer", condition)
                .preview()
                .on_action(move |action, _, cx| {
                    runtime.update(cx, |rt, cx| match action {
                        aui::transcript::GoalOfferAction::Accept => rt.accept_goal_offer(cx),
                        aui::transcript::GoalOfferAction::Dismiss => rt.dismiss_goal_offer(cx),
                    })
                })
                .into_any_element()
        };
        // On the transcript's measure, like the composer under it.
        Some(
            gpui::div()
                .w_full()
                .px(px(super::TRANSCRIPT_PAD_X))
                .pb(px(aui_tokens::scale::SP_2))
                .child(gpui::div().w_full().max_w(px(super::TRANSCRIPT_MEASURE)).mx_auto().child(element))
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn goal_pill_and_ceiling_count_the_same_run() {
        let limits = baaz_core::goals::Limits { minutes: 30, tokens: 900 };
        let mut g = Goal::new("s", "codex", "tests pass", None, true, limits, 0);
        g.provider_tokens = Some(23);
        g.count_turn(950);
        let pill = pill_model(&g, 0, 0).unwrap();
        assert_eq!(pill.tokens.as_ref(), "950", "a native tick cannot hide a completed turn");
        assert_eq!(g.over_limit(0, 0).as_deref(), Some("950 tokens of the goal's 900"));

        g.start_run(1);
        assert!(g.over_limit(1, 0).is_none());
        g.provider_tokens = Some(925);
        g.count_turn(24);
        let pill = pill_model(&g, 1, 0).unwrap();
        assert_eq!(pill.tokens.as_ref(), "1k", "the lifetime total survives a resume");
        assert!(pill.check.unwrap().starts_with("925 tokens this run"));
        assert_eq!(g.over_limit(1, 0).as_deref(), Some("925 tokens of the goal's 900"));

        g.start_run(2);
        g.totals_mark = Some(5_000);
        assert!(g.over_limit(2, 5_899).is_none());
        let pill = pill_model(&g, 2, 5_900).unwrap();
        assert!(pill.check.unwrap().starts_with("900 tokens this run"));
        let reason = g.over_limit(2, 5_900);
        assert_eq!(reason.as_deref(), Some("900 tokens of the goal's 900"));
        g.bank_run(5_900, None);
        g.state = GoalState::BudgetReached;
        g.reason = reason.clone();
        let pill = pill_model(&g, 2, 5_900).unwrap();
        assert_eq!(pill.check.as_deref(), reason.as_deref(), "show the exact spend once");
    }

    #[test]
    fn the_pill_words_tokens_and_hides_a_stopped_goal() {
        assert_eq!(token_words(950), "950");
        assert_eq!(token_words(212_400), "212k");
        assert_eq!(token_words(1_400_000), "1.4M");
        let mut g = Goal::new("s", "codex", "tests pass", None, true, baaz_core::goals::limits_for(provider::BillingMode::Subscription), 0);
        g.last_check = Some("cargo test: failed (exit 101)".into());
        let m = pill_model(&g, 14 * 60_000, 0).unwrap();
        assert_eq!((m.elapsed.as_ref(), m.check.as_deref()), ("14m", Some("cargo test: failed (exit 101)")));
        g.state = GoalState::Stopped;
        assert!(pill_model(&g, 0, 0).is_none());
    }

    #[test]
    fn a_typed_goal_line_sets_or_clears() {
        assert_eq!(typed("/goal the tests pass"), Some(Typed::Set("the tests pass".into())));
        // H2, as typed in the acceptance run (docs/90 3.1's positive).
        assert_eq!(typed("/goal make the lighthouse score 100 on all pages"), Some(Typed::Set("make the lighthouse score 100 on all pages".into())));
        assert_eq!(typed("/goal clear"), Some(Typed::Clear));
        assert_eq!(typed("/goal"), None, "no condition");
        assert_eq!(typed("/goals pass"), None, "another word");
        assert_eq!(typed("keep going until done"), None);
    }
}
