//! What the composer's verbs do: send, steer, interrupt, the slash
//! commands, and plan mode.
//!
//! Part of [`SessionRuntime`] (the model half: what it does to the
//! session) and [`SessionView`] (the drawing half: fields, menus, focus);
//! see [`crate::session`] for what each entity owns and why these are
//! their own files.

use super::*;
use aui_protocol::{Delta, Turn};

impl SessionView {
    // -------------------------------------------------------------- commands

    /// Send the draft as a turn (`turn/start`, provider `meta`).
    ///
    /// `displayText` carries what the person typed, verbatim: it is what the
    /// transcript shows, and it stays the person's words even when plan mode
    /// prefixes the model-visible input.
    pub fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.runtime.read(cx).handoff.is_input_locked() {
            self.runtime.update(cx, |rt, cx| rt.set_banner(Some(Banner::plain(
                "Switching provider — sends resume when the new session opens.",
            )), cx));
            return;
        }
        // No session stands behind the view (its start failed): the words
        // stay in the composer and the banner says why — the failure's own
        // reason while it still stands — rather than leaving for nowhere.
        if matches!(self.runtime.read(cx).start, StartState::Failed) {
            if self.runtime.read(cx).notices.banner_text().is_none() {
                self.runtime.update(cx, |rt, cx| rt.set_banner(Some(Banner::plain("This session did not start — open a new one.")), cx));
            }
            return;
        }
        self.apply_restored_prompt(window, cx);
        let text = self.composer.read(cx).value().to_string();
        // The session is still starting: the words as they stand at this
        // Enter are what goes the moment the start lands (`start_landed`),
        // so the field clears like any send and the view reads busy until
        // then. An empty Enter has nothing to wait with — no approval can
        // be pending before the session exists.
        if matches!(self.runtime.read(cx).start, StartState::Starting(_)) {
            let empty = text.trim().is_empty() && !self.runtime.read(cx).carries_a_message();
            if empty || self.runtime.read(cx).attachments_pending() {
                return;
            }
            self.composer.update(cx, |state, cx| state.set_value("", window, cx));
            self.note_draft(cx);
            self.draft_changed(cx);
            self.runtime.update(cx, |rt, cx| rt.queue_start_send(text, cx));
            return;
        }
        if text.trim().is_empty() && !self.runtime.read(cx).carries_a_message() {
            // ⏎ on an empty composer answers a pending approval (its hint).
            self.allow_pending(window, cx);
            return;
        }
        // An image still being read has no bytes to send (finding
        // `performance-14`). The send button is already down; this is the
        // keyboard's path to the same refusal, and the draft stays put.
        if self.runtime.read(cx).attachments_pending() {
            return;
        }
        self.composer.update(cx, |state, cx| state.set_value("", window, cx));
        self.note_draft(cx);
        self.draft_changed(cx);
        self.dispatch_text(text, window, cx);
    }

    /// Retry uses the same editable contents as Enter. A delayed retry
    /// leaves the banner in place if the person changed the draft.
    pub(super) fn retry_draft(&mut self, automatic: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.apply_restored_prompt(window, cx);
        let words = self.draft_text(cx);
        let rt = self.rt(cx);
        let Some(BannerAction::RetryTurn { text, chips }) = rt.notices.banner_action() else { return };
        if rt.handoff.is_input_locked() || rt.attachments_pending() || (words.trim().is_empty() && !rt.carries_a_message()) {
            return;
        }
        if automatic && (&words != text || draft_chip_ids(&rt.attachments.images, &rt.attachments.files, &rt.attachments.quotes) != *chips) {
            return;
        }
        self.runtime.update(cx, |rt, cx| rt.dismiss_banner(cx));
        self.send(window, cx);
    }

    /// What a send does with words already taken from the composer: the
    /// shell escape, a typed command, or a turn. [`Self::send`] runs it at
    /// once; a send made while the session was starting runs it on landing
    /// with the text captured at its Enter.
    pub(super) fn dispatch_text(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        let provider_kind = self.runtime.read(cx).provider_kind();
        // `!` is the shell escape hatch (research §1.12): a command, not a
        // turn. docs/90 10.4: on every provider — the
        // provider's own session shell where it has one (Muse, still under
        // its approval policy), else Baaz runs the line itself and its
        // output goes with the next message.
        if let Some(command) = text.strip_prefix('!') {
            let command = command.trim().to_owned();
            if !command.is_empty() {
                self.jump_list(super::ListJump::Tail, cx);
                if crate::providers::offers(provider_kind, provider::Capability::SessionShell) {
                    self.runtime.update(cx, |rt, cx| rt.run_user_shell(command, cx));
                } else {
                    self.runtime.update(cx, |rt, cx| rt.run_local_shell(command, cx));
                }
                return;
            }
        }
        // A `/` command typed in full and sent is the command, not a prompt.
        // The menu is one way to reach these; typing is the other, and it is
        // the only way to reach the one that takes an argument (`/name`). A
        // command not offered on this provider is not intercepted: the words
        // go to the agent, whose own `/command` it may be.
        if let Some((command, argument)) = Command::parse_line(&text).filter(|(command, _)| command.offered_on(provider_kind)) {
            self.run_command_with(command, argument.to_owned(), window, cx);
            return;
        }
        // The person's own words are where they look next, wherever they
        // were reading.
        self.jump_list(super::ListJump::Tail, cx);
        // a clear end in the message sets a goal, a typed
        // `/goal` is one.
        self.runtime.update(cx, |rt, cx| rt.send_with_goal(text, cx));
    }
}

/// docs/90 10.4: whether the composer's words are a shell line — a leading
/// `!` — which the composer marks with its "Shell" chip and Enter runs on
/// this Mac rather than sending.
pub(crate) fn is_shell_line(text: &str) -> bool {
    text.starts_with('!')
}

impl SessionRuntime {
    #[cfg(feature = "probe")]
    /// Send `text` without touching the composer — the scripting hook. It
    /// stands for the person's Enter, so a goal in the words is set as the
    /// composer would set it.
    pub fn send_text(&mut self, text: String, cx: &mut Context<Self>) {
        self.send_with_goal(text, cx);
    }

    /// Send `text` now, or — while the session is still starting — queue it
    /// to go the moment the start lands (`start_landed`), as the composer's
    /// Enter does. A browser chat sends its first ask before its provider
    /// has answered (R3; seen live: the ask was dropped). Under a running
    /// turn of an agent that takes one prompt at a time (ACP) it waits for
    /// the next turn, as the composer's does: the agent would refuse it.
    pub(crate) fn send_or_queue(&mut self, text: String, cx: &mut Context<Self>) {
        if self.start_queue().is_some() {
            self.queue_start_send(text, cx);
            return;
        }
        if self.turn.busy() && !crate::providers::capability_state(self.provider_kind(), provider::Capability::SteerTurn).allows_attempt() {
            self.hold_send(text, cx);
            return;
        }
        self.submit(text, cx);
    }

    pub(super) fn submit(&mut self, text: String, cx: &mut Context<Self>) {
        // docs/90 5.8: the session's folder is gone: nothing is sent until
        // it is found or located; the words stay in the composer.
        let Some(text) = self.folder_hold(text, cx) else { return };
        // No session stands behind the view (its start failed): nothing may
        // arm the busy state — it would never clear, and the send button
        // stood as a stop square forever. The words go back.
        if matches!(self.start, StartState::Failed) {
            self.restore_prompt(text, cx);
            if self.notices.banner_text().is_none() {
                self.set_banner(Some(Banner::plain("This session did not start — open a new one.")), cx);
            }
            return;
        }
        // A retired source session takes no sends: the work moved to the
        // destination. The draft goes back in the composer untouched.
        if let Some(notice) = self.handoff.handoff_readonly_notice() {
            self.set_banner(Some(Banner::plain(notice)), cx);
            self.restore_prompt(text, cx);
            return;
        }
        // Mid-handoff the source is quiet: a send now would land in a
        // transcript the pack already captured. It resumes if the move
        // fails; the draft is kept either way.
        if self.handoff.handoff_quiescing() {
            self.set_banner(Some(Banner::plain("Continuing in another provider — sends resume if it fails.")), cx);
            self.restore_prompt(text, cx);
            return;
        }
        // Another window holds the session: the turn would never stream
        // back. The draft goes back and the notice is re-shown.
        if let Some(notice) = self.notices.lease_notice.clone() {
            self.set_banner(Some(Banner::plain(notice)), cx);
            self.restore_prompt(text, cx);
            return;
        }
        // One billing rule: the send is held when the
        // provider's billing mode changed since the last send on this
        // account, or went unknown — the same question on every provider.
        // The words go back, and the question itself says why — a held send
        // that only restored the draft read as a dead send button.
        let provider_id = self.provider_kind();
        if let Some(hold) = baaz_core::billing::check(provider_id) {
            self.notices.billing_hold = Some(super::BillingHold { text: hold.question(provider_id.label()) });
            cx.emit(RuntimeEvent::Changed);
            self.restore_prompt(text, cx);
            return;
        }
        // Images moved onto a provider that takes none (a switched draft):
        // the send is held with everything in place, never refused after it
        // left.
        if !self.attachments.images.is_empty() && !self.offers(provider::Capability::ImageInput) {
            self.set_banner(Some(self.images_refused()), cx);
            self.restore_prompt(text, cx);
            return;
        }
        // The send leaves: its billing mode is the one the next send is
        // compared against, and any hold is answered.
        baaz_core::billing::note_sent(provider_id);
        if self.notices.billing_hold.take().is_some() {
            cx.emit(RuntimeEvent::Changed);
        }
        // a message on another topic, above the threshold,
        // compacts first; a check that takes over 2 s sends it as it is.
        if self.topic_check_applies() {
            self.submit_after_topic_check(text, cx);
            return;
        }
        // Text plus the composer's attachments travel as one `SubmitInput`,
        // queued behind a running turn by the provider itself.
        self.submit_on_provider(text, cx);
    }

    /// The project's memory index as a notice after this session's message: only on a provider that does not load
    /// `MEMORY.md` itself, and only when the project has notes — on the
    /// first message, and again whenever the index changed since this
    /// session's last notice (docs/90 6.5: a note another session saved,
    /// or Claude wrote itself, reaches a session already open). The mark
    /// is [`baaz_core::memory::index_notice`]'s, one per session id; an id
    /// that cannot hold one gets the index on its first message only.
    fn memory_index_notice(&self) -> Option<String> {
        if baaz_core::providers::loads_memory_index_itself(self.provider_kind()) {
            return None;
        }
        let first = !self.store.session().is_some_and(|session| !session.turns.is_empty());
        let workspace = self.workspace_path();
        if workspace.is_empty() {
            return None;
        }
        let dir = baaz_core::memory::project_dir(std::path::Path::new(workspace));
        let state = crate::store::support_dir();
        if !baaz_core::memory::can_mark(&self.session_id) {
            return first.then(|| baaz_core::memory::index_for_prompt(&dir)).flatten();
        }
        baaz_core::memory::index_notice(&dir, &state, &self.session_id, first)
    }

    /// docs/90 4.11: `text` as it leaves: a typed `/name` naming a skill
    /// this provider sees goes out as the mention it runs (`$name` on
    /// Codex), sent or steered.
    fn mention_text(&self, text: &str) -> String {
        let wire = self.provider_kind().as_str();
        crate::skill_folders::wire_text(wire, text, || {
            crate::skill_folders::menu_rows(wire, &self.workspace, self.picks.provider_skills.clone())
        })
    }

    /// Submit the typed prompt and its attachments as one `SubmitInput`.
    /// The transcript displays the person's words, while the provider
    /// receives the model-visible text, files and images.
    /// The reasoning effort is omitted for Default.
    pub(super) fn submit_on_provider(&mut self, text: String, cx: &mut Context<Self>) {
        self.clear_banner_on_send(cx);
        self.fold_settled_workers(cx);
        self.turn.submitting = true;
        crate::log::send_reset();
        #[cfg(feature = "probe")]
        if crate::log::trace_enabled() {
            self.probe.send_trace_turns = Some(self.session().map_or(0, |session| session.turns.len()));
        }
        self.append_history(text.clone(), cx);
        // docs/90 11.9: a message that is only a long paste says the
        // pasted words — its bubble, its title and a retry read them — never
        // the line that frames them for the model. A message that is only a
        // comment on lines says the comment, which then goes as its
        // words rather than as the quote's note.
        let original_text = text.clone();
        let quotes = self.attachments.quotes.clone();
        let annotations = self.attachments.annotation_draft.clone();
        let typed = if text.trim().is_empty() && self.attachments.files.is_empty() { comment_words(&mut self.attachments.quotes).unwrap_or(text) } else { text };
        let text = baaz_core::attachments::said(&typed, &self.attachments.files);
        let request_id = provider::new_request_id();
        // The wire never gives the prompt back, so the fold remembers it
        // before the command leaves: `retry_turn` resubmits it from here.
        self.remember_command(&request_id, &text);
        // Plan mode prefixes the model-visible input, exactly as on the
        // Muse; the display text stays the person's words.
        // docs/90 4.11: the bubble keeps what the person typed.
        let typed = self.mention_text(&typed);
        let quoted = quoted_prompt(&self.attachments.quotes, &typed);
        // Only a plan skill is reached through the prompt; a native plan
        // mode is the provider's own state, and the words go as typed.
        let skill_plan = self.asks_for_a_plan();
        let model_text = if skill_plan { plan::prefix(&quoted) } else { quoted };
        // Undo: what the person put back since the last
        // message rides this one's wire text — after it, through the one
        // notice helper (never ahead of the
        // person's words), and never in the bubble. A send that never
        // leaves puts the notes back.
        let preface = self.folder.take_undo_preface();
        let mut notices: Vec<String> = preface.iter().flatten().map(|(_, note)| note.clone()).collect();
        // the project's memory index rides the first message
        // of a session whose provider does not load it itself — once, so
        // the session's prefix never changes after.
        notices.extend(self.memory_index_notice());
        // docs/90 3.2: after the person stopped a goal, their next message
        // tells the agent it is over.
        notices.extend(self.take_goal_stop_notice(&text, cx));
        // docs/90 8.9: a download in this session's Page that no tool
        // result reported yet.
        notices.extend(crate::download_notes::take(&self.session_id));
        // docs/90 10.4: the `!` lines Baaz ran since the last message, with
        // their output (D25: they wait for this one).
        let shell_notes = self.take_shell_notes();
        notices.extend(shell_notes.iter().cloned());
        let model_text = provider::note::notice_suffix(&model_text, &notices);
        // The provider echoes the whole model-visible input; the bubble
        // shows what the person typed, including across a restart (the
        // record mirrors the map for replayed histories).
        // Files ride ahead of the words in the same input, so they are part
        // of what comes back.
        let parts = self.provider_parts(model_text);
        let echoed: String = parts
            .iter()
            .filter_map(|part| match part {
                provider::SubmissionPart::Text(text) => Some(text.as_str()),
                _ => None,
            })
            .collect();
        self.turn.remember_display_text(echoed, text.clone());
        // From its first turn on, the CLI's word on the effort stands.
        self.picks.held_effort = None;
        let optimistic_id = format!("optimistic-{request_id}");
        let command = ProviderCommand::SubmitInput {
            request_id,
            session_id: self.session_id.clone(),
            parts,
            display_text: Some(text.clone()),
            effort: crate::projects::effort_string(self.picks.effort),
        };
        let created = self.record_sent(&text, &optimistic_id, cx);
        let draft = Draft {
            text: original_text, quotes,
            images: std::mem::take(&mut self.attachments.images),
            files: std::mem::take(&mut self.attachments.files),
        };
        // The first frame after send already shows the turn (X1): fold an
        // optimistic user bubble carrying what the person typed, before
        // the adapter acks. The provider's own user turn replaces it in
        // place when it lands, so the hero is gone on the very next
        // frame instead of waiting on the child's echo.
        let landed = self.store.apply_deltas(
            vec![Delta::TurnStarted {
                turn: Turn::User {
                    id: optimistic_id.clone(),
                    text: text.clone(),
                    attachments: Vec::new(),
                    mentions: Vec::new(),
                    timestamp: None,
                },
            }],
        );
        self.announce_landed(&landed, cx);
        self.turn.pending_optimistic.push(PendingOptimistic {
            id: optimistic_id.clone(), text: text.clone(), state: OptimisticState::Sending,
        });
        // Only a plan skill's reply becomes a plan card: a native plan mode
        // presents its plan through the provider's own approval.
        let planning = self.asks_for_a_plan();
        // A send while the reply is done but the turn still open (Muse
        // saving memories): the provider queues it behind the tail, and its
        // bubble stands from now on, so nothing looks lost.
        let tail = self.saving_memories();
        #[cfg(feature = "probe")]
        let submit_reply = self.probe.submit_reply.take();
        self.provider_send(command, cx, move |this, result, cx| {
            #[cfg(feature = "probe")]
            if let Some((reply, expect_refusal)) = submit_reply {
                let outcome = match &result {
                    Ok(provider::Ack::TurnAccepted { .. }) if !expect_refusal => Ok(()),
                    Ok(provider::Ack::TurnAccepted { .. }) => Err("the provider accepted a send it was expected to refuse".into()),
                    Err(provider::ProviderError::Refused(_)) if expect_refusal => Ok(()),
                    Err(error) => Err(error.to_string()),
                    Ok(_) => Err("the provider did not admit a turn".into()),
                };
                let _ = reply.send(outcome);
            }
            crate::log::send_mark("ack");
            let ack = match result {
                Ok(ack) => ack,
                Err(error) => {
                    if let Some(notes) = preface {
                        this.folder.put_back_undo_preface(notes);
                    }
                    if !shell_notes.is_empty() {
                        this.put_back_shell_notes(shell_notes);
                    }
                    this.turn.submitting = false;
                    this.remove_optimistic_turn(&optimistic_id, cx);
                    if let Some(index) = this.attachments.sent_items.iter().position(|item| item.turn_id == optimistic_id) {
                        this.attachments.sent_items.remove(index);
                        if this.restore.goals.is_some() {
                            this.restore.retired.insert(optimistic_id.clone());
                        }
                        crate::sent::discard_turn(&this.provider_id, &this.session_id, &optimistic_id, created);
                    }
                    let action = BannerAction::RetryTurn { text: draft.text.clone(), chips: draft_chip_ids(&draft.images, &draft.files, &draft.quotes) };
                    this.restore_refused_draft(draft, annotations, cx);
                    if !this.revive_failed(&error, cx) {
                        this.report_provider_retryable(&error, action, cx);
                    }
                    cx.emit(RuntimeEvent::Changed);
                    return;
                }
            };
            this.submitted_provider(ack, text, planning, optimistic_id, tail, cx);
        });
        cx.emit(RuntimeEvent::Changed);
    }

    /// The `SubmitInput` ack. Admission only — the authority for what the
    /// turn is doing is always the delta stream, never here.
    fn submitted_provider(
        &mut self,
        ack: provider::Ack,
        text: String,
        planning: bool,
        optimistic_id: String,
        tail: bool,
        cx: &mut Context<Self>,
    ) {
        let stopped = self.turn.pending_optimistic.iter_mut().find(|pending| pending.id == optimistic_id).is_some_and(|pending| {
            let stopped = matches!(pending.state, OptimisticState::StoppedBeforeAck);
            pending.state = OptimisticState::Acknowledged;
            stopped
        });
        let reclaim = stopped && !matches!(ack, provider::Ack::TurnAccepted { queued: true, .. });
        if let (true, provider::Ack::TurnAccepted { turn_id, queued: true }) = (planning, &ack) {
            self.plan_mode.plan_turns.insert(turn_id.clone());
        }
        match ack {
            // Queued behind a finished reply's tail: the turn reads done, so
            // the words read sent — the bubble stays (no queue-strip row)
            // and the turn's own echo replaces it when it starts.
            provider::Ack::TurnAccepted { turn_id, queued: true } if tail => {
                self.turn.submitting = false;
                self.turn.tail_queued.insert(turn_id, optimistic_id.clone());
            }
            // Queued behind the running turn: the queue strip shows it, not
            // a bubble — its user turn arrives when it starts.
            provider::Ack::TurnAccepted { queued: true, .. } => {
                self.turn.submitting = false;
                self.remove_optimistic_turn(&optimistic_id, cx);
            }
            provider::Ack::TurnAccepted { turn_id, .. } => {
                // Events can beat acks: when the adapter already said
                // which turn this ack names, use the streamed id; else
                // `TurnIdentified` re-keys what this records when it lands.
                let turn_id = self.streamed_turn_id(&turn_id).to_owned();
                // The turn carries the words too, so a failure card on it
                // can resend them (Retry): the provider's turn
                // id is not the request id the words were kept under.
                self.remember_command(&turn_id, &text);
                // Busy until the provider speaks (X1): the ack only admits
                // the send, so `submitting` stays true — the status row
                // keeps reading Working — until the first provider event
                // for the turn hands over to `running` exactly as before.
                // When the delta already landed (events beat acks), sync
                // onto it.
                self.adopt_open_provider_turn(cx);
                // The lane's admission: the application reveals the row,
                // titles it and touches the record. The
                // admitted turn id travels along so a late ack — one
                // that arrives after its turn already finished — cannot
                // re-arm the row as new work (W8c).
                cx.emit(crate::session::SessionEvent::ProviderTurnAccepted {
                    session_id: self.session_id.clone(),
                    prompt: text.clone(),
                    turn_id: turn_id.clone(),
                });
                if planning {
                    self.plan_mode.plan_turns.insert(turn_id);
                }
            }
            _ => {
                self.turn.submitting = false;
                // No turn carries the input, so the optimistic bubble
                // must go too — otherwise it sticks with no turn behind
                // it. The prompt stays sent, as before.
                self.remove_optimistic_turn(&optimistic_id, cx);
            }
        }
        if reclaim && self.turn.running.is_none() {
            self.remove_optimistic_turn(&optimistic_id, cx);
            self.restore_prompt(text, cx);
        }
        cx.emit(RuntimeEvent::Changed);
    }

    /// The provider lane's content parts: attached files inline as text
    /// (the `@` mentions stay inline text too — no neutral spelling),
    /// then the prompt text, then every attached image by value.
    /// Whether what is attached is a message without any typed words: a
    /// picture, a file or a comment on quoted lines. A bare quote is
    /// not: it waits for what the person wants to say about it.
    pub(crate) fn carries_a_message(&self) -> bool {
        let commented = |quote: &super::QuoteDraft| quote.note.as_deref().is_some_and(|note| !note.trim().is_empty());
        !self.attachments.images.is_empty() || !self.attachments.files.is_empty() || self.attachments.quotes.iter().any(commented)
    }

    fn provider_parts(&self, text: String) -> Vec<provider::SubmissionPart> {
        let mut parts = Vec::new();
        parts.extend(
            self.attachments.files
                .iter()
                .map(|file| provider::SubmissionPart::Text(baaz_core::attachments::framed(file))),
        );
        if !text.trim().is_empty() {
            parts.push(provider::SubmissionPart::Text(text));
        }
        parts.extend(self.attachments.images.iter().map(|image| provider::SubmissionPart::Image {
            base64_data: image.base64_data.clone(),
            media_type: image.media_type.clone(),
            size: Some((image.width, image.height)),
        }));
        if parts.is_empty() {
            parts.push(provider::SubmissionPart::Text(String::new()));
        }
        parts
    }

    /// docs/90 7.3: the person's message while a turn runs
    /// does one thing per capability — steers into the running turn where
    /// steering is Native (Codex, Muse), waits as a labelled, removable row
    /// for the next turn where it is Emulated (Claude Code) — and the
    /// composer's hint says which ([`Self::enter_hint`]). Anything else, and
    /// any message while nothing runs, is an ordinary send. A message with
    /// attachments still goes at once: the queued row holds words only.
    pub(crate) fn submit_or_steer(&mut self, text: String, cx: &mut Context<Self>) {
        // A reply already whole while the provider saves memories (Muse's
        // tail) is not a turn to steer: the send queues behind the tail as
        // before (`submit_on_provider`'s tail path).
        if self.turn.running.is_some() && !self.saving_memories() {
            let words_only = !self.carries_a_message() && self.attachments.quotes.is_empty();
            match crate::providers::capability_state(self.provider_kind(), provider::Capability::SteerTurn) {
                provider::CapabilityState::Native if !self.asks_for_a_plan() => return self.steer_text(text, cx),
                provider::CapabilityState::Native | provider::CapabilityState::Emulated { .. } if words_only => {
                    self.hold_send(text, cx);
                    return;
                }
                _ => {}
            }
        }
        self.submit(text, cx);
    }

    /// `text` waits as a row of its own for the next turn.
    fn hold_send(&mut self, text: String, cx: &mut Context<Self>) {
        self.turn.held.push(super::HeldSend { id: format!("{}{}", super::HELD_ROW_PREFIX, provider::new_request_id()), text, stopped: false });
        cx.emit(SessionEvent::DraftChanged);
        cx.emit(RuntimeEvent::Changed);
    }

    /// docs/90 plan mode through a plan skill is asked for in the
    /// message itself and answered with the plan card, so it needs a turn of
    /// its own: what is sent while another runs waits for it.
    fn asks_for_a_plan(&self) -> bool {
        self.plan_mode.plan && self.plan_support() == provider::PlanMode::Skill
    }

    /// docs/90 7.3: what ⏎ does now, said in the empty composer while a turn
    /// runs — `None` when nothing runs (the provider's own placeholder).
    pub(crate) fn enter_hint(&self) -> Option<&'static str> {
        if self.turn.running.is_none() || self.saving_memories() {
            return None;
        }
        match crate::providers::capability_state(self.provider_kind(), provider::Capability::SteerTurn) {
            provider::CapabilityState::Native if !self.asks_for_a_plan() => Some("Add to this turn"),
            provider::CapabilityState::Native | provider::CapabilityState::Emulated { .. } => Some("Write the next message: it goes when this turn ends"),
            _ => None,
        }
    }

    /// docs/90 7.3: once nothing runs, the oldest held message goes as its
    /// own turn — one at a time, so each waits for the turn before it. One
    /// held when the person pressed Stop stays queued (A-051): only their
    /// Send takes it ([`Self::send_held_now`]).
    pub(crate) fn send_next_held(&mut self, cx: &mut Context<Self>) {
        if self.turn.busy() || !matches!(self.start, StartState::Started) {
            return;
        }
        let Some(at) = self.turn.held.iter().position(|held| !held.stopped) else { return };
        let next = self.turn.held.remove(at);
        cx.emit(SessionEvent::DraftChanged);
        self.submit(next.text, cx);
    }

    /// A-051: a message the provider queued itself (Muse, in plan mode or
    /// behind its memory tail) would start as the server's next turn once
    /// the stopped one ends. Each is reclaimed before the interrupt goes
    /// out; its words then join the held messages, stopped
    /// ([`Unqueue::Hold`]). A reclaim that loses the race leaves the row,
    /// which runs, as only the provider removes it.
    fn hold_server_queued(&mut self, cx: &mut Context<Self>) {
        let rows: Vec<(String, String)> = self
            .store
            .side()
            .queued
            .iter()
            .filter(|row| !self.turn.unqueueing.contains_key(&row.turn_id))
            .map(|row| (row.turn_id.clone(), self.store.command_text(&row.request_id).unwrap_or_default().to_owned()))
            .collect();
        for (turn_id, text) in rows {
            self.unqueue(&turn_id, Unqueue::Hold, text, cx);
        }
    }

    /// The oldest message a Stop left queued, if nothing runs to wait for.
    pub(crate) fn stopped_held(&self) -> Option<&super::HeldSend> {
        if self.turn.busy() {
            return None;
        }
        self.turn.held.iter().find(|held| held.stopped)
    }

    /// A-051: a queued row's Send after a Stop: that message (`id`), or
    /// with `None` the oldest one the Stop left queued, goes now as its own
    /// turn; the rest keep waiting for theirs. `false` when it does not
    /// wait or a turn still runs.
    pub(crate) fn send_held_now(&mut self, id: Option<&str>, cx: &mut Context<Self>) -> bool {
        if self.stopped_held().is_none() || !matches!(self.start, StartState::Started) {
            return false;
        }
        let Some(at) = self.turn.held.iter().position(|held| held.stopped && id.is_none_or(|id| held.id == id)) else { return false };
        let next = self.turn.held.remove(at);
        cx.emit(SessionEvent::DraftChanged);
        self.submit(next.text, cx);
        cx.emit(RuntimeEvent::Changed);
        true
    }

    /// docs/90 7.3: the queued strip's buttons on a held row: Edit puts the
    /// words back in the composer, Remove drops them, Steer sends them into
    /// the running turn now. `false` when `id` is not a held row.
    pub(crate) fn act_on_held(&mut self, id: &str, edit: bool, steer: bool, cx: &mut Context<Self>) -> bool {
        let Some(at) = self.turn.held.iter().position(|held| held.id == id) else { return false };
        let held = self.turn.held.remove(at);
        cx.emit(SessionEvent::DraftChanged);
        if steer {
            self.steer_text(held.text, cx);
        } else if edit {
            self.restore_prompt(held.text, cx);
        }
        cx.emit(RuntimeEvent::Changed);
        true
    }

    /// The turn the person's Stop is marked on.
    #[cfg(test)]
    pub(crate) fn person_stop_for_test(&self) -> Option<String> {
        self.turn.person_stopped.clone()
    }

    #[cfg(test)]
    pub(crate) fn hold_for_test(&mut self, text: &str, cx: &mut Context<Self>) {
        self.turn.held.push(super::HeldSend { id: format!("{}t", super::HELD_ROW_PREFIX), text: text.to_owned(), stopped: false });
        cx.emit(SessionEvent::DraftChanged);
    }

    #[cfg(test)]
    pub(crate) fn drop_held_for_test(&mut self, cx: &mut Context<Self>) {
        self.turn.held.clear();
        cx.emit(SessionEvent::DraftChanged);
    }

    /// The agent card's ↩ (R3): steer `text` into the running turn, or send
    /// it as the next turn when nothing runs (queued while the session
    /// starts).
    pub(crate) fn steer_or_send(&mut self, text: String, cx: &mut Context<Self>) {
        if self.turn.running.is_some() {
            self.steer_text(text, cx);
        } else {
            self.send_or_queue(text, cx);
        }
    }
}

impl SessionView {
    /// ⌘↩: interject into the running turn instead of queueing behind it.
    pub fn steer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.composer.read(cx).value().to_string();
        if text.trim().is_empty() && !self.runtime.read(cx).carries_a_message() {
            return;
        }
        if self.runtime.read(cx).turn.running.is_none() {
            // Nothing to steer into; the honest thing is an ordinary send.
            self.send(window, cx);
            return;
        }
        self.composer.update(cx, |state, cx| state.set_value("", window, cx));
        self.note_draft(cx);
        self.draft_changed(cx);
        self.runtime.update(cx, |rt, cx| rt.steer_text(text, cx));
    }
}

impl SessionRuntime {
    pub(crate) fn steer_text(&mut self, text: String, cx: &mut Context<Self>) {
        // The capability gate, before any wire: on a provider where
        // steering is `Unavailable` the seam would refuse the command, so
        // the control must not invite the press — the words stay and the
        // banner carries the provider's own reason. `Unverified` stays
        // attemptable (the seam never refuses it); the strip above the
        // composer says it is unverified.
        if !crate::providers::capability_state(self.provider_kind(), provider::Capability::SteerTurn)
            .allows_attempt()
        {
            let reason = self.steer_gate().unwrap_or_else(|| "Steering is not available on this provider.".into());
            self.set_banner(Some(Banner::plain(reason)), cx);
            self.restore_prompt(text, cx);
            return;
        }
        let Some(turn_id) = self.turn.running.as_ref().map(|r| r.turn_id.clone()) else {
            // The turn ended while the reclaim was in flight: the steer has
            // nowhere to go, so the words go back where they came from — with
            // the reason, so a message that reappears does not read as sent.
            self.set_banner(Some(Banner::plain(
                "The turn ended before the message could be steered — kept it in the composer.",
            )), cx);
            self.restore_prompt(text, cx);
            return;
        };
        let command_id = provider::new_request_id();
        self.append_history(text.clone(), cx);
        // What the person quoted goes with the words that answer it.
        // A steered message has no strip of its own, so its bubble reads the
        // quotes as the agent does: the place, the lines, the comment.
        let quotes = std::mem::take(&mut self.attachments.quotes);
        let shown = quoted_prompt(&quotes, &text);
        let wire = quoted_prompt(&quotes, &self.mention_text(&text));
        self.remember_command(&command_id, &shown);
        if wire != shown {
            self.turn.remember_display_text(wire.clone(), shown.clone());
        }
        let steer_id = command_id.clone();
        // The provider lane steers with `expected_turn`, the race guard
        // that keeps input for turn A out of turn B.
        let command = ProviderCommand::SteerInput {
            request_id: command_id,
            session_id: self.session_id.clone(),
            expected_turn: turn_id.clone(),
            parts: self.provider_parts(wire.clone()),
            effort: crate::projects::effort_string(self.picks.effort),
        };
        let draft = Draft {
            text, quotes,
            images: std::mem::take(&mut self.attachments.images),
            files: std::mem::take(&mut self.attachments.files),
        };
        self.turn.unread_steers.retain(|steer| steer.turn_id == turn_id);
        let steer = super::runtime::UnreadSteer { command_id: steer_id.clone(), turn_id, shown, wire };
        self.turn.unread_steers.push(steer);
        self.provider_send(command, cx, move |this, result, cx| {
            if let Err(error) = result {
                this.turn.unread_steers.retain(|steer| steer.command_id != steer_id);
                // The steer never landed: the banner says why, and the
                // words go back in the composer instead of evaporating.
                this.report_provider_error(&error, cx);
                this.restore_refused_draft(draft, Vec::new(), cx);
            }
        });
        cx.emit(RuntimeEvent::Changed);
    }

    /// The person's Stop where they see this window: with workers still
    /// running it asks first, since they go on; else [`Self::person_interrupt`].
    /// Whether it stopped now.
    pub fn ask_stop(&mut self, cx: &mut Context<Self>) -> bool {
        let workers = self.delegation.workers.iter().filter(|worker| !worker.state.settled()).count();
        if self.turn.busy() && workers > 0 {
            let turn = self.running_turn_id();
            cx.emit(SessionEvent::ConfirmStop { session_id: self.session_id.clone(), turn, workers });
            false
        } else {
            self.person_interrupt(cx);
            true
        }
    }

    /// The turn that runs, for a confirm that means this one.
    pub(crate) fn running_turn_id(&self) -> Option<String> {
        self.turn.running.as_ref().map(|running| running.turn_id.clone())
    }

    /// The person's Stop once it is settled ([`Self::ask_stop`] comes first
    /// where the window is; the phone and a Stop on the desktop have no
    /// confirm): [`Self::interrupt`],
    /// and — when a turn was running — the window hears it was the person's
    /// (docs/90 5.5: a worker's task stops with it). Baaz's own interrupts
    /// (a stall step, `task_stop`) call `interrupt` and say nothing.
    pub fn person_interrupt(&mut self, cx: &mut Context<Self>) {
        let was_busy = self.turn.busy();
        let running = self.running_turn_id();
        self.interrupt(cx);
        if was_busy {
            self.turn.person_stopped = running;
            cx.emit(SessionEvent::PersonStopped { session_id: self.session_id.clone() });
        }
    }

    /// docs/90 7.1: whether anything from the agent has arrived since the
    /// newest ask — a block in any assistant turn after the last user turn.
    /// Stop retracts only when nothing has; otherwise the partial answer
    /// stays and the turn ends on its "Stopped" row.
    pub(crate) fn agent_spoke_since_ask(&self) -> bool {
        let Some(session) = self.session() else { return false };
        for turn in session.turns.iter().rev() {
            match turn {
                Turn::User { .. } => return false,
                Turn::Assistant { blocks, .. } if !blocks.is_empty() => return true,
                Turn::Assistant { .. } => {}
            }
        }
        false
    }

    /// Stop (docs/90 7.1, one result on every provider): a turn stopped
    /// before anything from the agent arrived is retracted and its prompt
    /// comes back; a turn that already said something keeps it and ends on
    /// one "Stopped" row.
    pub fn interrupt(&mut self, cx: &mut Context<Self>) {
        if !self.turn.busy() {
            return;
        }
        // Stop while the session is still starting takes back the sends
        // waiting on it: nothing has left, so the words go back in the
        // composer and the view stops reading busy.
        if let Some(queue) = self.start_queue() {
            let sends = std::mem::take(&mut queue.sends);
            let bubbles = std::mem::take(&mut queue.bubbles);
            self.remove_start_bubbles(&bubbles, cx);
            if !sends.is_empty() {
                self.turn.submitting = false;
                self.restore_prompt(sends.join("\n\n"), cx);
            }
            return;
        }
        // Same gate as steering: an `Unavailable` stop button must say why
        // instead of sending a command the seam refuses.
        if !crate::providers::capability_state(self.provider_kind(), provider::Capability::TurnControl)
            .allows_attempt()
        {
            let reason = self.turn_gate().unwrap_or_else(|| "Stopping is not available on this provider.".into());
            self.set_banner(Some(Banner::plain(reason)), cx);
            return;
        }
        // A-051: what waits in the queue does not start when this turn ends.
        self.turn.stop_held();
        self.hold_server_queued(cx);
        // The provider lane stops with `retract` only while nothing from
        // the agent has arrived: Muse retracts
        // natively; the Claude Code and Codex folds retract or keep by the
        // same rule themselves.
        // X1b: a stop before the provider's first event — reachable
        // from the moment of send, while `submitting` holds and no
        // running turn exists yet — carries no turn id, and a turn
        // that never started emits no delta to settle it. The ack
        // itself settles the view (see `settle_early_stop`), whether
        // the provider acks, errors, or later emits nothing.
        let early = self.turn.running.is_none();
        if early && self.stop_held_submits(cx) {
            return;
        }
        let command = ProviderCommand::InterruptTurn {
            request_id: provider::new_request_id(),
            session_id: self.session_id.clone(),
            turn: self.turn.running.as_ref().map(|r| r.turn_id.clone()),
            retract: !self.agent_spoke_since_ask(),
        };
        self.provider_send(command, cx, move |this, result, cx| {
            if early {
                this.settle_early_stop(cx);
            }
            if let Err(error) = result {
                // The provider saying there is nothing to stop is a
                // better answer about the turn than the local state,
                // which still believes it runs — so take it, and let
                // the window settle instead of banner-counting.
                if interrupt_provider_found_turn_over(&error) {
                    crate::baaz_log!("interrupt: the provider turn was already over; settling the view");
                    this.checkpoint_running_ended(cx);
                    this.clear_running();
                    this.turn.submitting = false;
                    cx.emit(RuntimeEvent::Changed);
                    return;
                }
                this.report_provider_error(&error, cx);
            }
        });
    }

    /// A Stop before the provider's first event idles the view. An
    /// acknowledged submission can hand its words back now. A submission
    /// still waiting for its ack lets that callback restore it, so a
    /// refusal can return the whole draft exactly once.
    fn settle_early_stop(&mut self, cx: &mut Context<Self>) {
        if self.turn.running.is_some() {
            return;
        }
        self.turn.submitting = false;
        let mut restored = None;
        for mut pending in std::mem::take(&mut self.turn.pending_optimistic) {
            if matches!(pending.state, OptimisticState::Acknowledged) {
                self.remove_optimistic_turn(&pending.id, cx);
                restored = Some(pending.text);
            } else {
                pending.state = OptimisticState::StoppedBeforeAck;
                self.turn.pending_optimistic.push(pending);
            }
        }
        if let Some(text) = restored {
            self.restore_prompt(text, cx);
        }
        cx.emit(RuntimeEvent::Changed);
    }

    /// `turn/unqueue`, remembering why — and the row's text, captured now —
    /// so `turn/unqueued` needs no fold echo to know what was reclaimed.
    pub(super) fn unqueue(&mut self, turn_id: &str, why: Unqueue, text: String, cx: &mut Context<Self>) {
        // The provider lane reclaims with `ReclaimQueued` — refused when
        // the row already launched, which is a banner rather than a
        // missing row. Only the provider's answer removes the row.
        self.turn.unqueueing.insert(turn_id.to_owned(), PendingUnqueue { kind: why, text });
        let command = ProviderCommand::ReclaimQueued {
            request_id: provider::new_request_id(),
            session_id: self.session_id.clone(),
            turn: turn_id.to_owned(),
        };
        let turn_id = turn_id.to_owned();
        self.provider_send(command, cx, move |this, result, cx| {
            if let Err(error) = result {
                // The reclaim lost the race; the row stays, because
                // only the provider removes it.
                this.turn.unqueueing.remove(&turn_id);
                this.report_provider_error(&error, cx);
            }
        });
        cx.emit(RuntimeEvent::Changed);
    }

    /// Note the model this session's thread starts (or started) on, for a
    /// fresh open on a provider whose thread takes its model at its start
    /// ([`provider::ProviderTrait::ModelAtThreadStart`]); any other
    /// provider keeps no note, and its picks switch as always.
    pub(crate) fn note_fresh_thread(&mut self, model: Option<String>) {
        if self.provider_kind().has(provider::ProviderTrait::ModelAtThreadStart) {
            self.picks.fresh_thread_model = Some(model.filter(|model| !model.is_empty()));
        }
    }

    /// Note what this fresh session reads as it opens.
    pub(crate) fn note_launch(&mut self) {
        self.picks.launch_mark = Some(baaz_core::providers::launch_mark(self.provider_kind()));
    }

    /// Whether what this fresh session read at its start has changed since
    /// (an MCP server added, a skill switched off): a draft then starts
    /// again before it is used.
    pub(crate) fn launch_is_stale(&self) -> bool {
        self.picks.launch_mark.is_some_and(|mark| mark != baaz_core::providers::launch_mark(self.provider_kind()))
    }

    /// The model this session stands on, for a draft that starts again.
    pub(crate) fn standing_model(&self) -> Option<String> {
        self.picks.models.iter().find(|m| m.is_active).map(|m| m.model_id.clone()).or_else(|| self.picks.pending_model.clone())
    }

    /// Whether a pick of `model_id` restarts this session instead of
    /// switching it: its thread was started fresh here on another model
    /// ([`Self::note_fresh_thread`]), nothing was ever sent or queued for
    /// it, it is live, and no switch is already replacing it. A switch on
    /// such a thread would cost every later request the new model's
    /// instructions; a restart costs a new child.
    pub(crate) fn restarts_on_model(&self, model_id: &str) -> bool {
        let Some(started_on) = &self.picks.fresh_thread_model else { return false };
        let queued = matches!(&self.start, StartState::Starting(queue) if !queue.sends.is_empty());
        started_on.as_deref() != Some(model_id)
            && !self.read_only
            && !self.has_turns()
            && !queued
            && self.picks.switching_to.is_none()
            && !self.handoff.input_locked
            && self.handoff.handed_off_to.is_none()
    }

    /// Record the pick for the chip. An opening session queues the model
    /// for its start, a live session sends it to the provider, and a
    /// read-only session keeps the pick locally. An empty thread whose
    /// model was set at launch restarts on a new pick.
    pub(crate) fn set_model(&mut self, model_id: &str, cx: &mut Context<Self>) {
        // A still-empty thread that took its model at its start is not
        // switched: the window restarts the session on the pick, so its
        // first turn runs on the model its thread started on (see
        // [`Self::restarts_on_model`]).
        if self.restarts_on_model(model_id) {
            self.apply_model_selected(model_id, cx);
            self.leave_auto_on(true, cx);
            cx.emit(SessionEvent::RestartOnModel { model: model_id.to_owned() });
            return;
        }
        // The session is not known yet (a muse start, or a provider child
        // still answering its open): the latest pick waits for the start
        // and goes when it lands; the chip reads it meanwhile.
        if let Some(queue) = self.start_queue() {
            queue.model = Some(model_id.to_owned());
            self.apply_model_selected(model_id, cx);
            self.leave_auto_on(true, cx);
            return;
        }
        let previous = self.picks.pending_model.clone();
        let had_row = self.picks.models.iter().any(|row| row.model_id == model_id);
        self.apply_model_selected(model_id, cx);
        if self.read_only {
            self.leave_auto_on(true, cx);
            return;
        }
        let command = ProviderCommand::SelectModel {
            request_id: provider::new_request_id(),
            session_id: self.session_id.clone(),
            model: model_id.to_owned(),
            model_provider: None,
        };
        let picked = model_id.to_owned();
        self.provider_send(command, cx, move |this, result, cx| {
            if let Err(error) = result {
                // The pick never landed: drop the recording so the chip
                // stops claiming a model the child never took, and banner
                // the reason — never silence. A row the failed pick itself
                // added leaves with it.
                if this.picks.pending_model.as_deref() == Some(picked.as_str()) {
                    this.picks.pending_model = previous;
                    if !had_row {
                        this.picks.models.retain(|row| row.model_id != picked);
                    }
                    for row in &mut this.picks.models {
                        row.is_active =
                            this.picks.pending_model.as_deref().is_some_and(|pending| pending == row.model_id);
                    }
                }
                this.report_provider_error(&error, cx);
            }
        });
        self.leave_auto_on(true, cx);
    }

    /// A model pick onto a model the catalog says cannot run Auto, made
    /// while the chip reads Auto: the requested mode becomes Ask at once —
    /// the chip, the picker's check and the banner saying why all move on
    /// the pick, not on the child's confirmation (Claude Code accepts the
    /// switch and keeps reporting `auto`, so waiting showed a mode the
    /// model cannot run). The provider's own report still has the last
    /// word when it comes, and a later mode pick takes the banner down. So
    /// does a model that can run Auto: the words are no longer true. The
    /// mode itself stays where it is until the person picks one.
    ///
    /// Also run wherever the chip's model or mode can come to rest on such
    /// a pair without a pick: a catalog folding in (the child's own word on
    /// which models lack Auto), and the provider reporting Auto (a launch
    /// or resume in Auto on a remembered model). A session reopened like
    /// that was told when its model was picked: the mode moves without the
    /// words, which stood there again at each open.
    pub(super) fn leave_auto_if_unsupported(&mut self, cx: &mut Context<Self>) {
        self.leave_auto_on(false, cx);
    }

    /// Whether this session was told why its mode left Auto: it has turns.
    pub(super) fn told_of_auto(&self) -> bool {
        self.session().is_some_and(|session| !session.turns.is_empty())
    }

    fn leave_auto_on(&mut self, picked: bool, cx: &mut Context<Self>) {
        let limited = self.provider_kind().has(provider::ProviderTrait::ModelsLimitModes)
            && self.mode_unavailable(PermissionMode::OnRequest).is_some();
        if !limited && self.notices.mode_notice() == Some(ModeNotice::LeftAuto) {
            self.dismiss_mode_notice(cx);
        }
        if !limited || self.mode() != PermissionMode::OnRequest {
            return;
        }
        let ask = PermissionMode::PromptUnmatched;
        let text = format!(
            "Auto is not available for {}; {} will ask before acting.",
            self.model_label_for(&self.model_id()),
            self.provider_kind().label()
        );
        if picked || !self.told_of_auto() {
            self.show_mode_notice(ModeNotice::LeftAuto, &text, cx);
        }
        if let Some(queue) = self.start_queue() {
            queue.mode = Some(ask);
            cx.emit(RuntimeEvent::MenusStale);
            return;
        }
        let previous = self.stand_on_mode(ask);
        cx.emit(RuntimeEvent::MenusStale);
        let command = ProviderCommand::SelectApprovalMode {
            request_id: provider::new_request_id(),
            session_id: self.session_id.clone(),
            mode: ask,
        };
        self.provider_send(command, cx, move |this, result, cx| {
            if let Err(error) = result {
                this.restore_unreported_mode(ask, previous);
                this.report_provider_error(&error, cx);
            }
        });
    }

    /// docs/90 9.7: drop the rows of models the account was refused
    /// ([`super::refused_models`]) from a catalog already shown.
    pub(crate) fn drop_refused_models(&mut self, cx: &mut Context<Self>) {
        let refused = super::refused_models(self.provider_kind());
        let before = self.picks.models.len();
        self.picks.models.retain(|row| !refused.contains(&row.model_id));
        if self.picks.models.len() != before {
            cx.emit(RuntimeEvent::MenusStale);
        }
    }

    /// Update the model picker and reconcile the session's selected mode.
    /// An empty answer keeps the picker open with the provider's failure.
    pub(super) fn apply_model_catalog(
        &mut self,
        rows: Vec<provider::ModelSummary>,
        provider_id: &str,
        cx: &mut Context<Self>,
    ) {
        if rows.is_empty() {
            self.models_unavailable(Some("the model catalog answered with no usable model".to_owned()), true, cx);
            return;
        }
        let provider = self.provider_kind();
        let current = self.model_id();
        self.picks.apply_catalog(rows, provider, provider_id, &self.provider_id, current);
        cx.emit(RuntimeEvent::MenusStale);
        self.leave_auto_if_unsupported(cx);
    }
}

impl SessionView {
    /// Keep an open model menu's check on the row the chip names. The
    /// menu's check is its keyboard row, an index picked when it opened —
    /// and a catalog that folds while it stands open (the picker asks the
    /// child for one on every open) reorders the rows under it: the supplied
    /// three-alias list had no row for the CLI's `default`, so the check
    /// sat past its end, at index 3, which the child's five-row catalog
    /// names Sonnet while the chip read Default (recommended).
    pub(super) fn sync_model_menu_check(&mut self, cx: &mut Context<Self>) {
        let checked = self.runtime.read(cx).model_menu_checked().unwrap_or(self.runtime.read(cx).picks.models.len());
        self.check_chip(super::pickers::Chip::Model, checked, cx);
    }
}

impl SessionRuntime {
    /// Record a model pick on the provider lane: the matching row marks
    /// active and the chip reads the pick at once. A bare id still
    /// applies (aliases travel): when no row names it — a model the catalog
    /// omits — the menu gains a checked row for it, so the pick stays
    /// visible instead of unmarking every row.
    pub(super) fn apply_model_selected(&mut self, model_id: &str, cx: &mut Context<Self>) {
        if !self.picks.models.iter().any(|row| row.model_id == model_id) {
            let label = self.provider_kind().descriptor().model_menu.label_for(model_id);
            self.picks.models.push(ModelCatalogEntry {
                context_limit: None,
                description: None,
                display_label: label,
                is_active: false,
                is_default: false,
                model_id: model_id.to_owned(),
                provider_id: self.provider_id.clone(),
                ..Default::default()
            });
        }
        for row in &mut self.picks.models {
            row.is_active = row.model_id == model_id;
        }
        self.picks.pending_model = Some(model_id.to_owned());
        cx.emit(RuntimeEvent::MenusStale);
    }

    /// `session/setApprovalMode`. The chip and the marker both come from
    /// `session/approvalModeChanged`. On a provider lane the mode travels
    /// as a neutral `SelectApprovalMode` — the seam's closed mode set,
    /// mapped one-to-one, never reinterpreted — and a refusal banners its
    /// reason. The chip moves on the adapter's `ApprovalModeChanged`, not
    /// here: Claude Code switches live over `set_permission_mode` (Full
    /// access relaunches on the next turn), Codex overrides on the next
    /// `turn/start`.
    pub(crate) fn set_mode(&mut self, mode: PermissionMode, cx: &mut Context<Self>) {
        // The session is not known yet: the latest pick waits for the
        // start, and the chip reads it meanwhile (see `mode`).
        if let Some(queue) = self.start_queue() {
            queue.mode = Some(mode);
            cx.emit(RuntimeEvent::MenusStale);
            return;
        }
        // A request still standing unreported (the open's, or the
        // fallback out of Auto) is superseded by this one: the chip
        // reads the newest request until the provider reports.
        let previous = self.opening_mode().and_then(|_| self.stand_on_mode(mode));
        // One pick on the wire at a time: a pick can be two wire steps
        // (Muse moves the sandbox profile with the mode), and two picks
        // interleaving could land the mode of one and the profile of the
        // other. The latest pick made meanwhile waits and goes when this one
        // settles; one superseded while waiting never goes out.
        if self.picks.mode_pick_in_flight {
            self.picks.mode_pick_queued = Some(mode);
            cx.emit(RuntimeEvent::MenusStale);
            return;
        }
        // Only a send that will answer holds the slot (a view with no lane
        // banners at once and never calls back).
        self.picks.mode_pick_in_flight = self.lane_attached();
        let command = ProviderCommand::SelectApprovalMode {
            request_id: provider::new_request_id(),
            session_id: self.session_id.clone(),
            mode,
        };
        self.provider_send(command, cx, move |this, result, cx| {
            this.picks.mode_pick_in_flight = false;
            match result {
                // The running turn keeps its mode: the chip already reads
                // the pick, so say when it starts to count.
                Ok(provider::Ack::FromNextTurn) if this.turn.turn_running() && this.picks.mode_pick_queued.is_none() => {
                    let text = format!("{} applies from the next turn.", mode.label());
                    this.show_mode_notice(ModeNotice::NextTurn, &text, cx);
                }
                Ok(_) => {}
                Err(error) => {
                    if previous.is_some() {
                        this.restore_unreported_mode(mode, previous);
                    }
                    cx.emit(SessionEvent::StandingChanged);
                    this.report_provider_error(&error, cx);
                }
            }
            if let Some(next) = this.picks.mode_pick_queued.take() {
                this.set_mode(next, cx);
            }
        });
    }

    /// `session/compact`. An ack of `noop` is a success, and says why.
    /// On a provider lane the request travels as a neutral
    /// `CompactSession` where the capability is anything but `Unavailable`
    /// — and a refusal banners its reason rather than going quiet (a
    /// provider without it, or a turn still running). Claude Code sends
    /// `/compact`, Codex `thread/compact/start`; either way
    /// the session shows one "Context compacted" row.
    pub(crate) fn compact(&mut self, cx: &mut Context<Self>) {
        self.compact_with(None, cx);
    }

    /// [`Self::compact`] with a focus line for the summary (Baaz's own automatic compaction names what to keep).
    pub(crate) fn compact_with(&mut self, focus: Option<String>, cx: &mut Context<Self>) {
        if !crate::providers::capability_state(self.provider_kind(), provider::Capability::CompactSession)
            .allows_attempt()
        {
            let reason = crate::providers::gate(
                self.provider_kind(),
                provider::Capability::CompactSession,
            )
            .unwrap_or_else(|| "Compacting is not available on this provider.".into());
            self.set_banner(Some(Banner::plain(reason)), cx);
            return;
        }
        let command = ProviderCommand::CompactSession {
            request_id: provider::new_request_id(),
            session_id: self.session_id.clone(),
            through_turn: None,
            focus,
        };
        self.provider_send(command, cx, move |this, result, cx| match result {
            Ok(provider::Ack::Noop { reason }) => cx.emit(RuntimeEvent::Toast { title: "Nothing to compact".to_owned(), body: reason }),
            Ok(_) => {}
            Err(error) => this.report_provider_error(&error, cx),
        });
    }

    /// Fetch the catalog for this session. A snapshot, on every open: MSP has
    /// no catalog subscription, so a stale list would be worse than a wait.
    ///
    /// Per lane: muse lists over its own wire; Claude Code and Codex ask
    /// their session child with `ListModels` after open, and the menu lists
    /// what the child returns — Claude Code's `initialize` answer, Codex's
    /// `model/list`. With no lane attached the picker says why instead of
    /// opening empty; a Claude Code view with no lane folds Baaz's supplied
    /// alias list, the offline fallback. Whatever cannot answer explains
    /// itself in the picker's typed-reason row — never a dead click and
    /// never a silently empty menu. A background fetch that fails stays
    /// quiet apart from that row: it never banners (see
    /// `request_provider_models`).
    pub(super) fn load_models(&mut self, cx: &mut Context<Self>) {
        #[cfg(feature = "probe")]
        if self.probe.models_fixture {
            return;
        }
        // A provider whose one catalog is shared across its sessions lists
        // over its own connection, whatever the view holds.
        if self.provider_kind().has(provider::ProviderTrait::CatalogFlagsSessionModel) {
            // The catalog is the session's: an open picker fills when
            // the start lands rather than staying silently empty.
            if let Some(queue) = self.start_queue() {
                queue.models = true;
                self.models_unavailable(Some("Models list once the session has started…".to_owned()), false, cx);
                return;
            }
            self.request_provider_models(cx);
            return;
        }
        if self.lane_live() {
            self.request_provider_models(cx);
            return;
        }
        if self.use_offline_model_catalog(cx) {
            return;
        }
        if self.is_starting() {
            self.models_unavailable(Some("Models list once the session has started…".to_owned()), false, cx);
        } else {
            self.models_unavailable(Some(format!(
                "{} lists models from its own session child, and this view holds none: \
                 open the session to list them",
                self.provider_kind().label(),
            )), false, cx);
        }
    }

    /// Why the model picker lists nothing (`None`: it lists), dropping the
    /// rows it held when `clear_rows`. The picker reads it on its next
    /// frame.
    pub(crate) fn models_unavailable(&mut self, why: Option<String>, clear_rows: bool, cx: &mut Context<Self>) {
        if clear_rows {
            self.picks.models = Vec::new();
        }
        self.picks.models_error = why;
        cx.emit(RuntimeEvent::MenusStale);
    }

    /// The lease is gone: banner the view and refuse sends
    /// until a later resume succeeds. The banner dismisses like any other;
    /// the refusal re-shows it, so the notice outlives a dismissal everywhere
    /// except a successful resume.
    pub(crate) fn set_lease_lost(&mut self, message: &str, cx: &mut Context<Self>) {
        self.notices.lease_notice = Some(message.to_owned());
        self.set_banner(Some(Banner::plain(message.to_owned())), cx);
    }

    /// A later resume succeeded: the lease is back, sends flow again, and the
    /// notice stands down. A banner some other error left since is kept —
    /// only the lease notice itself is cleared.
    pub(crate) fn note_resumed(&mut self, cx: &mut Context<Self>) {
        let Some(notice) = self.notices.lease_notice.take() else { return };
        if self.notices.banner_text() == Some(notice.as_str()) {
            self.set_banner(None, cx);
        } else {
            cx.emit(RuntimeEvent::Changed);
        }
    }
}

impl SessionView {
    /// A toast on the window's floating layer: the stack redraws it, and
    /// every caller that also changes this view (a menu closing) redraws
    /// that through its own change.
    pub(super) fn toast(&mut self, title: impl Into<String>, body: impl Into<String>, cx: &mut Context<Self>) {
        self.overlays.update(cx, |overlays, cx| overlays.toast(title, body, cx));
    }
}

impl SessionRuntime {
    /// Keep the elapsed time honest while a turn runs: 1 Hz, notifying only
    /// when the displayed second changes, so the clock costs one frame per
    /// second instead of four whole-transcript rebuilds (P2).
    pub(super) fn start_ticker(&mut self, cx: &mut Context<Self>) {
        if self.turn.ticker.is_some() {
            return;
        }
        self.turn.ticker = Some(cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(TICK).await;
            let alive = this.update(cx, |this, cx| {
                let secs = this.turn.running.as_ref().map(|r| crate::clock::elapsed_since(r.started).as_secs());
                if secs != this.turn.last_tick_secs {
                    this.turn.last_tick_secs = secs;
                    cx.emit(RuntimeEvent::Changed);
                }
                this.turn.running.is_some()
            });
            if !matches!(alive, Ok(true)) {
                return;
            }
        }));
    }

    // -------------------------------------------------------------- plan mode

    /// The session provider's plan mode: what the one Plan
    /// toggle turns on, or [`provider::PlanMode::None`] when the toggle is
    /// absent.
    pub(crate) fn plan_support(&self) -> provider::PlanMode {
        self.provider_kind().descriptor().plan
    }

    /// Turn plan mode on or off (Shift+Tab, `/plan`, the pill's `x`): the
    /// session provider's own.
    ///
    /// - A skill (Muse): asks for `denyUnmatched` and remembers what the
    ///   session was in; sends carry the `/plan ` prefix; the chip only
    ///   moves when the provider says the mode did.
    /// - Native (Claude Code): `SetPlanMode` switches the provider's own
    ///   plan mode; the toggle then follows its `PlanModeChanged`.
    /// - None (Codex): the toggle is absent — nothing happens.
    pub fn set_plan(&mut self, on: bool, cx: &mut Context<Self>) {
        if self.plan_mode.plan == on {
            return;
        }
        cx.emit(SessionEvent::StandingChanged);
        match self.plan_support() {
            provider::PlanMode::None => {}
            provider::PlanMode::Native => {
                self.plan_mode.plan = on;
                if let Some(queue) = self.start_queue() {
                    queue.plan = Some(on);
                    cx.emit(RuntimeEvent::Changed);
                    return;
                }
                self.send_native_plan(on, cx);
                cx.emit(RuntimeEvent::Changed);
            }
            provider::PlanMode::Skill => self.set_skill_plan(on, cx),
        }
    }

    /// The provider's own plan mode, on or off: the toggle stands back
    /// down on a refusal, so the pill never claims a mode the child never
    /// took.
    pub(super) fn send_native_plan(&mut self, on: bool, cx: &mut Context<Self>) {
        let command = ProviderCommand::SetPlanMode {
            request_id: provider::new_request_id(),
            session_id: self.session_id.clone(),
            on,
        };
        self.provider_send(command, cx, move |this, result, cx| {
            if let Err(error) = result {
                this.plan_mode.plan = !on;
                cx.emit(SessionEvent::StandingChanged);
                this.report_provider_error(&error, cx);
                cx.emit(RuntimeEvent::Changed);
            }
        });
    }

    /// Plan mode through a plan skill: Read-only while it stands, the prior
    /// mode back when it ends.
    fn set_skill_plan(&mut self, on: bool, cx: &mut Context<Self>) {
        // No plan-mode channel: turning it on asks for `DenyUnmatched`
        // through the mode switch, and the flag stands back down on
        // refusal, so the pill never claims enforcement the child never
        // took.
        self.plan_mode.plan = on;
        let restore = if on {
            self.plan_mode.plan_previous_mode = Some(self.mode());
            PermissionMode::DenyUnmatched
        } else {
            self.plan_mode.plan_previous_mode.take().unwrap_or_default()
        };
        // An opening lane has no child to ask yet: the mode waits in
        // the start queue like a chip pick.
        if let Some(queue) = self.start_queue() {
            queue.mode = Some(restore);
            cx.emit(RuntimeEvent::Changed);
            return;
        }
        let command = ProviderCommand::SelectApprovalMode {
            request_id: provider::new_request_id(),
            session_id: self.session_id.clone(),
            mode: restore,
        };
        self.provider_send(command, cx, move |this, result, cx| {
            if let Err(error) = result {
                this.plan_mode.plan = !on;
                this.plan_mode.plan_previous_mode = (!on).then_some(restore);
                cx.emit(SessionEvent::StandingChanged);
                this.report_provider_error(&error, cx);
            }
        });
        cx.emit(RuntimeEvent::Changed);
    }

    /// The plan turn finished: append the plan card built from its reply.
    ///
    /// Only a turn that finished proposes, and only from what was written
    /// since the last ask: seen 10 Dec (Muse), a stopped plan turn proposed
    /// its cut-off first sentence, and the next, stopped after thinking
    /// alone, proposed that sentence again, read from the turn before.
    pub(super) fn plan_completed(&mut self, turn_id: &str, outcome: &provider::facts::TurnOutcome, cx: &mut Context<Self>) {
        if !self.plan_mode.plan_turns.remove(turn_id) || !matches!(outcome, provider::facts::TurnOutcome::Completed) {
            return;
        }
        let Some(reply) = self.text_since_last_ask() else { return };
        let (items, sections) = plan::steps(&reply);
        if items.is_empty() {
            return;
        }
        self.plan_mode.plan_seq += 1;
        let id = format!("plan-{}", self.plan_mode.plan_seq);
        self.append_client_block(
            &id,
            Block::Plan { id: id.clone(), items, sections, state: PlanState::Proposed },
        );
        cx.emit(RuntimeEvent::EntriesAppended);
    }

    /// The sidebar's description line for this session: the first meaningful
    /// line of the newest assistant text block — blanks, code fences and
    /// markdown markers skipped — cut to the row's own width. Free — the
    /// fold is already in memory — so a completed turn writes it with no
    /// model call. The byline's result half.
    pub fn last_summary_text(&self) -> Option<String> {
        let text = self.last_assistant_text()?;
        crate::byline::excerpt_line(&text)
    }

    /// The byline's ask half: the user's newest request in this session,
    /// excerpted the free way. The newest folded user turn covers replays
    /// and restarts; the newest recorded submission covers a turn whose
    /// `userMessage` has not echoed yet.
    pub fn last_user_text(&self) -> Option<String> {
        self.last_user_line().as_deref().map(crate::sidebar::one_line)
    }

    /// The same request before the row's width limit, for rewrite eligibility.
    pub(crate) fn last_user_line(&self) -> Option<String> {
        let sent = self.store.last_command_text().map(str::to_owned);
        let said = self.session()?.turns.iter().rev().find_map(|turn| match turn {
            Turn::User { text, .. } => Some(text.clone()),
            _ => None,
        });
        let text = sent.or(said)?;
        // An agent's or Baaz's message reads as its words, never its frame.
        crate::byline::source_line(baaz_core::origin::words(&text))
    }

    /// The newest assistant text written after the last ask: the plan reply
    /// to it, never an earlier turn's.
    fn text_since_last_ask(&self) -> Option<String> {
        let session = self.session()?;
        for turn in session.turns.iter().rev() {
            match turn {
                aui_protocol::Turn::User { .. } => return None,
                aui_protocol::Turn::Assistant { blocks, .. } => {
                    let text = blocks.iter().rev().find_map(|block| match block {
                        Block::Text { text, .. } if !text.trim().is_empty() => Some(text.clone()),
                        _ => None,
                    });
                    if text.is_some() {
                        return text;
                    }
                }
            }
        }
        None
    }

    /// The text of the newest assistant text block, in any turn.
    pub(crate) fn last_assistant_text(&self) -> Option<String> {
        let session = self.session()?;
        for turn in session.turns.iter().rev() {
            if let aui_protocol::Turn::Assistant { blocks, .. } = turn {
                for block in blocks.iter().rev() {
                    if let Block::Text { text, .. } = block {
                        if !text.trim().is_empty() {
                            return Some(text.clone());
                        }
                    }
                }
            }
        }
        None
    }
}

impl SessionView {
    /// Accept / Refine / Reject on a plan card (spec §3.1): the runtime acts
    /// ([`SessionRuntime::plan_action`]); the view follows a card it redrew,
    /// and Refine puts the keyboard in the composer.
    pub(super) fn plan_action(&mut self, id: &str, action: PlanAction, window: &mut Window, cx: &mut Context<Self>) {
        if self.runtime.update(cx, |rt, cx| rt.plan_action(id, action, cx)) {
            self.list.follow = true;
        }
        if action == PlanAction::Refine {
            self.focus_composer(window, cx);
        }
        cx.notify();
    }
}

impl SessionRuntime {
    /// Accept / Refine / Reject on a plan card, with or without a view (a
    /// phone answers through this too). True when the card was redrawn
    /// here, a plan of Baaz's own settling.
    pub(crate) fn plan_action(&mut self, id: &str, action: PlanAction, cx: &mut Context<Self>) -> bool {
        // docs/90 7.5: a provider's own plan approval drawn as this
        // card (Claude Code's `ExitPlanMode`; the card's id is the ask's).
        // Accept allows it, and the provider leaves plan mode and runs the
        // plan itself; Refine and Reject deny it with a note saying which.
        // The provider's answer settles the card; nothing is sent besides.
        if self.asks.provider_plan_pending(id) {
            let (choice, note) = match action {
                PlanAction::Accept => ("allow", None),
                PlanAction::Refine => ("deny", Some(provider::plan::REFINE_NOTE)),
                PlanAction::Reject => ("deny", Some(provider::plan::REJECT_NOTE)),
            };
            self.decide(id.to_owned(), choice.to_owned(), note.map(str::to_owned), cx);
            return false;
        }
        let state = match action {
            PlanAction::Accept => PlanState::Accepted,
            PlanAction::Reject => PlanState::Rejected,
            PlanAction::Refine => PlanState::Proposed,
        };
        let mut redrawn = false;
        if action != PlanAction::Refine {
            if let Some(block) = self.plan_block(id) {
                let Block::Plan { items, sections, .. } = &block else { return false };
                let replaced =
                    Block::Plan { id: id.to_owned(), items: items.clone(), sections: sections.clone(), state };
                self.replace_client_block(id, replaced);
                redrawn = true;
            }
        }
        match action {
            PlanAction::Accept => {
                self.set_plan(false, cx);
                self.submit(plan::ACCEPT_PROMPT.to_owned(), cx);
            }
            PlanAction::Reject => self.set_plan(false, cx),
            PlanAction::Refine => {}
        }
        redrawn
    }

    pub(super) fn plan_block(&self, id: &str) -> Option<Block> {
        let session = self.session()?;
        session.turns.iter().find_map(|turn| match turn {
            aui_protocol::Turn::Assistant { id: turn_id, blocks, .. } if turn_id == id => blocks.first().cloned(),
            _ => None,
        })
    }
}

/// Whether a refused interrupt means the turn had already finished: the
/// provider's typed hint ([`provider::RefusalHint::TurnOver`]), or, for a
/// provider with no such code, a refusal that says there is nothing to
/// stop — Codex's "no running turn was ever observed; nothing to stop". Anything else (a blind interrupt Claude Code refuses, a lost
/// child) is a banner, never a settle.
fn interrupt_provider_found_turn_over(error: &provider::ProviderError) -> bool {
    match error {
        provider::ProviderError::Refused(refusal) => refusal.hint == provider::RefusalHint::TurnOver,
        provider::ProviderError::Rejected { reason } => {
            reason.contains("nothing to stop") || reason.contains("no running turn")
        }
        _ => false,
    }
}

/// The words of a message that is only comments: one comment becomes
/// the message and leaves its quote; several stay under their lines, and the
/// message says where they are.
fn comment_words(quotes: &mut [super::QuoteDraft]) -> Option<String> {
    let mut commented: Vec<&mut super::QuoteDraft> = quotes.iter_mut().filter(|q| q.note.as_deref().is_some_and(|n| !n.trim().is_empty())).collect();
    if let [only] = commented.as_mut_slice() {
        return only.note.take().map(|note| note.trim().to_owned());
    }
    let mut places: Vec<String> = commented.iter().filter_map(|q| q.location.as_ref()).map(|at| at.path.clone()).collect();
    places.dedup();
    (!commented.is_empty()).then(|| match places.is_empty() {
        true => "See my comments.".to_owned(),
        false => format!("See my comments on {}.", places.join(", ")),
    })
}

/// The model-visible prompt: the composer's quotes ahead of the person's
/// words (docs/43 §0) — prose as a Markdown blockquote, a code quote as a
/// fence in its language, lines from the right pane with the file and
/// lines named on the line above their fence — then the
/// typed text. The bubble shows the typed
/// text with the quote blocks drawn from the attachments; this is what the
/// model reads. (Live 2026-10-21: quotes reached the bubble but never the
/// model — Claude Code answered "Which two?" to a quoted pair of lines.)
pub(crate) fn quoted_prompt(quotes: &[super::QuoteDraft], text: &str) -> String {
    if quotes.is_empty() {
        return text.to_string();
    }
    let mut out = String::new();
    for quote in quotes {
        match &quote.code {
            Some((lang, _)) => {
                if let Some(at) = &quote.location {
                    out.push_str(&at.prompt_line());
                    out.push('\n');
                }
                let longest = quote.text.split(|c| c != '`').map(str::len).max().unwrap_or(0);
                let fence = "`".repeat(longest.max(2) + 1);
                out.push_str(&format!("{fence}{lang}\n{}\n{fence}\n", quote.text));
                // docs/90 10.1: a comment on the lines rides under them.
                if let Some(note) = quote.note.as_deref().map(str::trim).filter(|n| !n.is_empty()) {
                    out.push_str(&format!("Comment: {note}\n"));
                }
                out.push('\n');
            }
            None => {
                for line in quote.text.lines() {
                    out.push_str(if line.is_empty() { ">" } else { "> " });
                    out.push_str(line);
                    out.push('\n');
                }
                out.push('\n');
            }
        }
    }
    out.push_str(text);
    out.trim_end().to_string()
}

impl super::runtime_parts::TurnFlow {
    /// A-051: the person's Stop stops everything — what waits in the queue
    /// stays there, shown with its Send, instead of starting as the next turn.
    pub(super) fn stop_held(&mut self) {
        for held in &mut self.held {
            held.stopped = true;
        }
    }

    /// Whether messages wait in the queue for this turn to end.
    pub(crate) fn holds_messages(&self) -> bool {
        !self.held.is_empty()
    }

    /// docs/90 7.3: the held messages leave with the session's turn list
    /// (a hand-off moves the work elsewhere).
    pub(crate) fn drop_held(&mut self) {
        self.held.clear();
    }
}

impl super::runtime_parts::Asks {
    /// Whether plan card `id` is a provider's plan approval still waiting
    /// on the person (docs/90 7.5): its id is a pending ask's.
    pub(super) fn provider_plan_pending(&self, id: &str) -> bool {
        self.external_approvals.get(id).is_some()
    }
}

#[cfg(feature = "probe")]
#[cfg(test)]
mod tests;
