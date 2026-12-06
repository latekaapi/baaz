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
        if self.runtime.read(cx).is_input_locked() {
            // The `as_mut` borrows notify the runtime, which this view observes.
            self.runtime.as_mut(cx).banner = Some("Switching provider — sends resume when the new session opens.".to_owned());
            self.runtime.as_mut(cx).banner_action = None;
            return;
        }
        // No session stands behind the view (its start failed): the words
        // stay in the composer and the banner says why — the failure's own
        // reason while it still stands — rather than leaving for nowhere.
        if matches!(self.runtime.read(cx).start, StartState::Failed) {
            if self.runtime.read(cx).banner.is_none() {
                self.runtime.update(cx, |rt, cx| rt.set_banner("This session did not start — open a new one.", None, cx));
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
        let Some(BannerAction::RetryTurn { text, chips }) = &rt.banner_action else { return };
        if rt.is_input_locked() || rt.attachments_pending() || (words.trim().is_empty() && !rt.carries_a_message()) {
            return;
        }
        if automatic && (&words != text || draft_chip_ids(&rt.images, &rt.files, &rt.quotes) != *chips) {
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
        // turn. docs/90 10.4 (F-040, rule 34): on every provider — the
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
        // go to the agent, whose own `/command` it may be (docs/82 5.5).
        if let Some((command, argument)) = Command::parse_line(&text).filter(|(command, _)| command.offered_on(provider_kind)) {
            self.run_command_with(command, argument.to_owned(), window, cx);
            return;
        }
        // The person's own words are where they look next, wherever they
        // were reading (docs/90 F-263).
        self.jump_list(super::ListJump::Tail, cx);
        // docs/85 15.1: a clear end in the message sets a goal, a typed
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
    /// composer would set it (docs/85 15.1).
    pub fn send_text(&mut self, text: String, cx: &mut Context<Self>) {
        self.send_with_goal(text, cx);
    }

    /// Send `text` now, or — while the session is still starting — queue it
    /// to go the moment the start lands (`start_landed`), as the composer's
    /// Enter does. A browser chat sends its first ask before its provider
    /// has answered (R3; seen live: the ask was dropped).
    pub(crate) fn send_or_queue(&mut self, text: String, cx: &mut Context<Self>) {
        if self.start_queue().is_some() {
            self.queue_start_send(text, cx);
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
        // stood as a stop square forever (QA 2026-10-30). The words go back.
        if matches!(self.start, StartState::Failed) {
            self.restore_prompt(text, cx);
            if self.banner.is_none() {
                self.set_banner("This session did not start — open a new one.", None, cx);
            }
            return;
        }
        // A retired source session takes no sends: the work moved to the
        // destination. The draft goes back in the composer untouched.
        if let Some(notice) = self.handoff_readonly_notice() {
            self.banner = Some(notice);
            self.banner_action = None;
            self.restore_prompt(text, cx);
            return;
        }
        // Mid-handoff the source is quiet: a send now would land in a
        // transcript the pack already captured. It resumes if the move
        // fails; the draft is kept either way.
        if self.handoff_quiescing() {
            self.banner = Some("Continuing in another provider — sends resume if it fails.".to_owned());
            self.banner_action = None;
            self.restore_prompt(text, cx);
            return;
        }
        // Another window holds the session: the turn would never stream
        // back. The draft goes back and the notice is re-shown.
        if let Some(notice) = self.lease_notice.clone() {
            self.banner = Some(notice);
            self.banner_action = None;
            self.restore_prompt(text, cx);
            return;
        }
        // One billing rule (docs/85 11.6): the send is held when the
        // provider's billing mode changed since the last send on this
        // account, or went unknown — the same question on every provider.
        // The words go back, and the question itself says why — a held send
        // that only restored the draft read as a dead send button.
        let provider_id = self.provider_kind();
        if let Some(hold) = baaz_core::billing::check(provider_id) {
            self.billing_hold = Some(super::BillingHold { text: hold.question(provider_id.label()) });
            cx.emit(RuntimeEvent::Changed);
            self.restore_prompt(text, cx);
            return;
        }
        // Images moved onto a provider that takes none (a switched draft):
        // the send is held with everything in place, never refused after it
        // left (docs/82 0.7).
        if !self.images.is_empty() && !self.offers(provider::Capability::ImageInput) {
            self.refuse_images();
            self.restore_prompt(text, cx);
            return;
        }
        // The send leaves: its billing mode is the one the next send is
        // compared against, and any hold is answered.
        baaz_core::billing::note_sent(provider_id);
        if self.billing_hold.take().is_some() {
            cx.emit(RuntimeEvent::Changed);
        }
        // docs/85 12.1: a message on another topic, above the threshold,
        // compacts first; a check that takes over 2 s sends it as it is.
        if self.topic_check_applies() {
            self.submit_after_topic_check(text, cx);
            return;
        }
        // Text plus the composer's attachments travel as one `SubmitInput`,
        // queued behind a running turn by the provider itself.
        self.submit_on_provider(text, cx);
    }

    /// Submit on the provider lane: the typed text plus the composer's
    /// attachments as one `SubmitInput`. `display_text` is what the person
    /// typed, verbatim — what the transcript shows — while the model-visible
    /// parts carry the files inline and the images by value.
    ///
    /// The chip's effort rides the turn, as on the muse lane: Codex maps it
    /// onto `turn/start`'s `effort`, and Claude Code onto its `--effort`
    /// launch flag (relaunching with `--resume` when the pick changed).
    /// `None` is Default: the field is omitted and the provider decides.
    /// The project's memory index as a notice after this session's message
    /// (docs/85 12.3, rule 17): only on a provider that does not load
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
    /// Codex), sent or steered (docs/90 11.8, F-122).
    fn mention_text(&self, text: &str) -> String {
        let wire = self.provider_kind().as_str();
        crate::skill_folders::wire_text(wire, text, || {
            crate::skill_folders::menu_rows(wire, &self.workspace, self.provider_skills.clone())
        })
    }

    pub(super) fn submit_on_provider(&mut self, text: String, cx: &mut Context<Self>) {
        self.clear_banner_on_send();
        self.fold_settled_workers(cx);
        self.submitting = true;
        crate::log::send_reset();
        if crate::log::trace_enabled() {
            self.send_trace_turns = Some(self.session().map_or(0, |session| session.turns.len()));
        }
        self.append_history(text.clone(), cx);
        // docs/90 11.9 (F-148): a message that is only a long paste says the
        // pasted words — its bubble, its title and a retry read them — never
        // the line that frames them for the model. A message that is only a
        // comment on lines (F-193) says the comment, which then goes as its
        // words rather than as the quote's note.
        let original_text = text.clone();
        let quotes = self.quotes.clone();
        let annotations = self.annotation_draft.clone();
        let typed = if text.trim().is_empty() && self.files.is_empty() { comment_words(&mut self.quotes).unwrap_or(text) } else { text };
        let text = baaz_core::attachments::said(&typed, &self.files);
        let request_id = provider::new_request_id();
        // The wire never gives the prompt back, so the fold remembers it
        // before the command leaves: `retry_turn` resubmits it from here.
        self.remember_command(&request_id, &text);
        // Plan mode prefixes the model-visible input, exactly as on the
        // muse lane; the display text stays the person's words.
        // docs/90 4.11: the bubble keeps what the person typed.
        let typed = self.mention_text(&typed);
        let quoted = quoted_prompt(&self.quotes, &typed);
        // Only a plan skill is reached through the prompt; a native plan
        // mode is the provider's own state, and the words go as typed.
        let skill_plan = self.asks_for_a_plan();
        let model_text = if skill_plan { plan::prefix(&quoted) } else { quoted };
        // Undo (docs/82 6.4): what the person put back since the last
        // message rides this one's wire text — after it, through the one
        // notice helper (docs/85 10.5, rule 17: never ahead of the
        // person's words), and never in the bubble. A send that never
        // leaves puts the notes back.
        let preface = self.take_undo_preface();
        let mut notices: Vec<String> = preface.iter().flatten().map(|(_, note)| note.clone()).collect();
        // docs/85 12.3: the project's memory index rides the first message
        // of a session whose provider does not load it itself — once, so
        // the session's prefix never changes after.
        notices.extend(self.memory_index_notice());
        // docs/90 3.2: after the person stopped a goal, their next message
        // tells the agent it is over (F-078).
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
        self.remember_display_text(echoed, text.clone());
        // From its first turn on, the CLI's word on the effort stands.
        self.held_effort = None;
        let optimistic_id = format!("optimistic-{request_id}");
        let command = ProviderCommand::SubmitInput {
            request_id,
            session_id: self.session_id.clone(),
            parts,
            display_text: Some(text.clone()),
            effort: crate::projects::effort_string(self.effort),
        };
        let (created, write) = self.record_sent(&text, &optimistic_id, cx);
        // Without a written file nothing waits: the refusal discards at once.
        let write = write.unwrap_or_else(|| gpui::Task::ready(()));
        let draft = Draft {
            text: original_text, quotes,
            images: std::mem::take(&mut self.images),
            files: std::mem::take(&mut self.files),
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
        self.pending_optimistic.push(PendingOptimistic { id: optimistic_id.clone(), text: text.clone() });
        // Only a plan skill's reply becomes a plan card: a native plan mode
        // presents its plan through the provider's own approval.
        let planning = self.asks_for_a_plan();
        // A send while the reply is done but the turn still open (Muse
        // saving memories): the provider queues it behind the tail, and its
        // bubble stands from now on, so nothing looks lost.
        let tail = self.saving_memories();
        self.provider_send(command, cx, move |this, result, cx| {
            crate::log::send_mark("ack");
            let ack = match result {
                Ok(ack) => ack,
                Err(error) => {
                    if let Some(notes) = preface {
                        this.put_back_undo_preface(notes);
                    }
                    if !shell_notes.is_empty() {
                        this.put_back_shell_notes(shell_notes);
                    }
                    this.submitting = false;
                    this.remove_optimistic_turn(&optimistic_id, cx);
                    if let Some(index) = this.sent_items.iter().position(|item| item.turn_id == optimistic_id) {
                        this.sent_items.remove(index);
                        // Discard only after this turn's files are written,
                        // so a late write never recreates a discarded file.
                        let (provider, session, turn) = (this.provider_id.clone(), this.session_id.clone(), optimistic_id.clone());
                        cx.background_spawn(async move {
                            write.await;
                            crate::sent::discard_turn(&provider, &session, &turn, created);
                        })
                        .detach();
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
        if let (true, provider::Ack::TurnAccepted { turn_id, queued: true }) = (planning, &ack) {
            self.plan_turns.insert(turn_id.clone());
        }
        match ack {
            // Queued behind a finished reply's tail: the turn reads done, so
            // the words read sent — the bubble stays (no queue-strip row)
            // and the turn's own echo replaces it when it starts.
            provider::Ack::TurnAccepted { turn_id, queued: true } if tail => {
                self.submitting = false;
                self.tail_queued.insert(turn_id, optimistic_id);
            }
            // Queued behind the running turn: the queue strip shows it, not
            // a bubble — its user turn arrives when it starts.
            provider::Ack::TurnAccepted { queued: true, .. } => {
                self.submitting = false;
                self.remove_optimistic_turn(&optimistic_id, cx);
            }
            provider::Ack::TurnAccepted { turn_id, .. } => {
                // Events can beat acks: when the adapter already said
                // which turn this ack names, use the streamed id; else
                // `TurnIdentified` re-keys what this records when it lands.
                let turn_id = self.streamed_turn_id(&turn_id).to_owned();
                // The turn carries the words too, so a failure card on it
                // can resend them (Retry, docs/82 5.5): the provider's turn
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
                    self.plan_turns.insert(turn_id);
                }
            }
            _ => {
                self.submitting = false;
                // No turn carries the input, so the optimistic bubble
                // must go too — otherwise it sticks with no turn behind
                // it. The prompt stays sent, as before.
                self.remove_optimistic_turn(&optimistic_id, cx);
            }
        }
        cx.emit(RuntimeEvent::Changed);
    }

    /// The provider lane's content parts: attached files inline as text
    /// (the `@` mentions stay inline text too — no neutral spelling),
    /// then the prompt text, then every attached image by value.
    /// Whether what is attached is a message without any typed words: a
    /// picture, a file or a comment on quoted lines (F-193). A bare quote is
    /// not: it waits for what the person wants to say about it.
    pub(crate) fn carries_a_message(&self) -> bool {
        let commented = |quote: &super::QuoteDraft| quote.note.as_deref().is_some_and(|note| !note.trim().is_empty());
        !self.images.is_empty() || !self.files.is_empty() || self.quotes.iter().any(commented)
    }

    fn provider_parts(&self, text: String) -> Vec<provider::SubmissionPart> {
        let mut parts = Vec::new();
        parts.extend(
            self.files
                .iter()
                .map(|file| provider::SubmissionPart::Text(baaz_core::attachments::framed(file))),
        );
        if !text.trim().is_empty() {
            parts.push(provider::SubmissionPart::Text(text));
        }
        parts.extend(self.images.iter().map(|image| provider::SubmissionPart::Image {
            base64_data: image.base64_data.clone(),
            media_type: image.media_type.clone(),
            size: Some((image.width, image.height)),
        }));
        if parts.is_empty() {
            parts.push(provider::SubmissionPart::Text(String::new()));
        }
        parts
    }

    /// docs/90 7.3 (F-021, F-022): the person's message while a turn runs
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
        if self.running.is_some() && !self.saving_memories() {
            let words_only = !self.carries_a_message() && self.quotes.is_empty();
            match crate::providers::capability_state(self.provider_kind(), provider::Capability::SteerTurn) {
                provider::CapabilityState::Native if !self.asks_for_a_plan() => return self.steer_text(text, cx),
                provider::CapabilityState::Native | provider::CapabilityState::Emulated { .. } if words_only => {
                    self.held.push(super::HeldSend { id: format!("{}{}", super::HELD_ROW_PREFIX, provider::new_request_id()), text });
                    cx.emit(SessionEvent::DraftChanged);
                    cx.emit(RuntimeEvent::Changed);
                    return;
                }
                _ => {}
            }
        }
        self.submit(text, cx);
    }

    /// docs/90 F-268: plan mode through a plan skill is asked for in the
    /// message itself and answered with the plan card, so it needs a turn of
    /// its own: what is sent while another runs waits for it.
    fn asks_for_a_plan(&self) -> bool {
        self.plan && self.plan_support() == provider::PlanMode::Skill
    }

    /// docs/90 7.3: what ⏎ does now, said in the empty composer while a turn
    /// runs — `None` when nothing runs (the provider's own placeholder).
    pub(crate) fn enter_hint(&self) -> Option<&'static str> {
        if self.running.is_none() || self.saving_memories() {
            return None;
        }
        match crate::providers::capability_state(self.provider_kind(), provider::Capability::SteerTurn) {
            provider::CapabilityState::Native if !self.asks_for_a_plan() => Some("\u{23ce} adds to this turn"),
            provider::CapabilityState::Native | provider::CapabilityState::Emulated { .. } => Some("\u{23ce} queues for the next turn"),
            _ => None,
        }
    }

    /// docs/90 7.3: once nothing runs, the oldest held message goes as its
    /// own turn — one at a time, so each waits for the turn before it.
    pub(crate) fn send_next_held(&mut self, cx: &mut Context<Self>) {
        if self.held.is_empty() || self.busy() || !matches!(self.start, StartState::Started) {
            return;
        }
        let next = self.held.remove(0);
        cx.emit(SessionEvent::DraftChanged);
        self.submit(next.text, cx);
    }

    /// docs/90 7.3: the queued strip's buttons on a held row: Edit puts the
    /// words back in the composer, Remove drops them, Steer sends them into
    /// the running turn now. `false` when `id` is not a held row.
    pub(crate) fn act_on_held(&mut self, id: &str, edit: bool, steer: bool, cx: &mut Context<Self>) -> bool {
        let Some(at) = self.held.iter().position(|held| held.id == id) else { return false };
        let held = self.held.remove(at);
        cx.emit(SessionEvent::DraftChanged);
        if steer {
            self.steer_text(held.text, cx);
        } else if edit {
            self.restore_prompt(held.text, cx);
        }
        cx.emit(RuntimeEvent::Changed);
        true
    }

    #[cfg(test)]
    pub(crate) fn hold_for_test(&mut self, text: &str, cx: &mut Context<Self>) {
        self.held.push(super::HeldSend { id: format!("{}t", super::HELD_ROW_PREFIX), text: text.to_owned() });
        cx.emit(SessionEvent::DraftChanged);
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

    /// The agent card's ↩ (R3): steer `text` into the running turn, or send
    /// it as the next turn when nothing runs (queued while the session
    /// starts).
    pub(crate) fn steer_or_send(&mut self, text: String, cx: &mut Context<Self>) {
        if self.running.is_some() {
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
        if self.runtime.read(cx).running.is_none() {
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
            self.banner = Some(reason);
            self.banner_action = None;
            self.restore_prompt(text, cx);
            return;
        }
        let Some(turn_id) = self.running.as_ref().map(|r| r.turn_id.clone()) else {
            // The turn ended while the reclaim was in flight: the steer has
            // nowhere to go, so the words go back where they came from — with
            // the reason, so a message that reappears does not read as sent.
            self.banner = Some(
                "The turn ended before the message could be steered — kept it in the composer."
                    .to_owned(),
            );
            self.banner_action = None;
            self.restore_prompt(text, cx);
            return;
        };
        let command_id = provider::new_request_id();
        self.append_history(text.clone(), cx);
        // F-193: what the person quoted goes with the words that answer it.
        // A steered message has no strip of its own, so its bubble reads the
        // quotes as the agent does: the place, the lines, the comment.
        let quotes = std::mem::take(&mut self.quotes);
        let shown = quoted_prompt(&quotes, &text);
        let wire = quoted_prompt(&quotes, &self.mention_text(&text));
        self.remember_command(&command_id, &shown);
        if wire != shown {
            self.remember_display_text(wire.clone(), shown.clone());
        }
        let steer_id = command_id.clone();
        // The provider lane steers with `expected_turn`, the race guard
        // that keeps input for turn A out of turn B.
        let command = ProviderCommand::SteerInput {
            request_id: command_id,
            session_id: self.session_id.clone(),
            expected_turn: turn_id.clone(),
            parts: self.provider_parts(wire.clone()),
            effort: crate::projects::effort_string(self.effort),
        };
        let draft = Draft {
            text, quotes,
            images: std::mem::take(&mut self.images),
            files: std::mem::take(&mut self.files),
        };
        self.unread_steers.retain(|steer| steer.turn_id == turn_id);
        let steer = super::runtime::UnreadSteer { command_id: steer_id.clone(), turn_id, shown, wire };
        self.unread_steers.push(steer);
        self.provider_send(command, cx, move |this, result, cx| {
            if let Err(error) = result {
                this.unread_steers.retain(|steer| steer.command_id != steer_id);
                // The steer never landed: the banner says why, and the
                // words go back in the composer instead of evaporating.
                this.report_provider_error(&error, cx);
                this.restore_refused_draft(draft, Vec::new(), cx);
            }
        });
        cx.emit(RuntimeEvent::Changed);
    }

    /// The person's Stop (the composer's button, ⌃C, Escape on an empty
    /// composer, a task folder's Stop in the browser sidebar): [`Self::interrupt`],
    /// and — when a turn was running — the window hears it was the person's
    /// (docs/90 5.5: a worker's task stops with it). Baaz's own interrupts
    /// (a stall step, `task_stop`) call `interrupt` and say nothing.
    pub fn person_interrupt(&mut self, cx: &mut Context<Self>) {
        let was_busy = self.busy();
        self.interrupt(cx);
        if was_busy {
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
        if !self.busy() {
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
                self.submitting = false;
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
            self.plain_banner(reason, cx);
            return;
        }
        // The provider lane stops with `retract` only while nothing from
        // the agent has arrived (docs/90 7.1, F-014): Muse retracts
        // natively; the Claude Code and Codex folds retract or keep by the
        // same rule themselves.
        // X1b: a stop before the provider's first event — reachable
        // from the moment of send, while `submitting` holds and no
        // running turn exists yet — carries no turn id, and a turn
        // that never started emits no delta to settle it. The ack
        // itself settles the view (see `settle_early_stop`), whether
        // the provider acks, errors, or later emits nothing.
        let early = self.running.is_none();
        let command = ProviderCommand::InterruptTurn {
            request_id: provider::new_request_id(),
            session_id: self.session_id.clone(),
            turn: self.running.as_ref().map(|r| r.turn_id.clone()),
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
                    this.submitting = false;
                    cx.emit(RuntimeEvent::Changed);
                    return;
                }
                this.report_provider_error(&error, cx);
            }
        });
    }

    /// Settle a stop pressed before the provider's first event (X1b): the
    /// optimistic turns come out, `submitting` drops, and the newest
    /// pending words go back in the composer — retract semantics — so the
    /// view ends settled whether the provider acked, errored, or later
    /// emits nothing at all. A pack submit holds no pending turn, so its
    /// pack text never lands in the composer; only `submitting` drops.
    ///
    /// Idempotent: a late echo that already consumed the queue leaves
    /// nothing to do. And when the turn opened while the stop was in
    /// flight (`running` is set), this is no longer an early stop — the
    /// turn runs and settles normally, untouched here.
    ///
    /// Late-turn policy, picked and documented: a turn the provider starts
    /// anyway after an early stop is SHOWN and settles normally. With the
    /// pending queue drained, its echo folds as an ordinary user turn and
    /// its start, blocks and finish drive `running` exactly as usual — so
    /// it can never resurrect a stuck busy.
    fn settle_early_stop(&mut self, cx: &mut Context<Self>) {
        if self.running.is_some() {
            return;
        }
        let pending = std::mem::take(&mut self.pending_optimistic);
        for optimistic in &pending {
            self.remove_optimistic_turn(&optimistic.id, cx);
        }
        self.submitting = false;
        if let Some(restored) = pending.into_iter().last().map(|stopped| stopped.text) {
            self.restore_prompt(restored, cx);
        }
        cx.emit(RuntimeEvent::Changed);
    }

    /// `turn/unqueue`, remembering why — and the row's text, captured now —
    /// so `turn/unqueued` needs no fold echo to know what was reclaimed.
    pub(super) fn unqueue(&mut self, turn_id: &str, why: Unqueue, text: String, cx: &mut Context<Self>) {
        // The provider lane reclaims with `ReclaimQueued` — refused when
        // the row already launched, which is a banner rather than a
        // missing row. Only the provider's answer removes the row.
        self.unqueueing.insert(turn_id.to_owned(), PendingUnqueue { kind: why, text });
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
                this.unqueueing.remove(&turn_id);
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
            self.fresh_thread_model = Some(model.filter(|model| !model.is_empty()));
        }
    }

    /// Note what this fresh session reads as it opens.
    pub(crate) fn note_launch(&mut self) {
        self.launch_mark = Some(baaz_core::providers::launch_mark(self.provider_kind()));
    }

    /// Whether what this fresh session read at its start has changed since
    /// (an MCP server added, a skill switched off): a draft then starts
    /// again before it is used (docs/90 F-363).
    pub(crate) fn launch_is_stale(&self) -> bool {
        self.launch_mark.is_some_and(|mark| mark != baaz_core::providers::launch_mark(self.provider_kind()))
    }

    /// The model this session stands on, for a draft that starts again.
    pub(crate) fn standing_model(&self) -> Option<String> {
        self.models.iter().find(|m| m.is_active).map(|m| m.model_id.clone()).or_else(|| self.pending_model.clone())
    }

    /// Whether a pick of `model_id` restarts this session instead of
    /// switching it: its thread was started fresh here on another model
    /// ([`Self::note_fresh_thread`]), nothing was ever sent or queued for
    /// it, it is live, and no switch is already replacing it. A switch on
    /// such a thread would cost every later request the new model's
    /// instructions (docs/85-evidence/s17); a restart costs a new child.
    pub(crate) fn restarts_on_model(&self, model_id: &str) -> bool {
        let Some(started_on) = &self.fresh_thread_model else { return false };
        let queued = matches!(&self.start, StartState::Starting(queue) if !queue.sends.is_empty());
        started_on.as_deref() != Some(model_id)
            && !self.read_only
            && !self.has_turns()
            && !queued
            && self.switching_to.is_none()
            && !self.input_locked
            && self.handed_off_to.is_none()
    }

    /// Switch the session's model. On the muse lane that is the existing
    /// `session/setModel` path, and the chip moves only on
    /// `session/modelChanged`, never here. On a provider kind (Claude
    /// Code / Codex) the pick travels as a neutral `SelectModel` — never
    /// past the seam to the muse wire — and the chip reads the recorded
    /// pick at once, since no echo flows back into this fold for those
    /// sessions. A live lane sends it now through the dispatch point; with
    /// no lane attached the command parks on the outbox the lane drains,
    /// so an offline pick still records. Both lanes apply to a session
    /// with turns in it exactly as to a fresh one: model is switchable,
    /// provider is not. The one exception counts turns: a thread that took
    /// its model at its start and has none yet is restarted on the pick,
    /// not switched ([`Self::restarts_on_model`]).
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
        let command = ProviderCommand::SelectModel {
            request_id: provider::new_request_id(),
            session_id: self.session_id.clone(),
            model: model_id.to_owned(),
            model_provider: None,
        };
        let previous = self.pending_model.clone();
        let had_row = self.models.iter().any(|row| row.model_id == model_id);
        self.apply_model_selected(model_id, cx);
        // Nothing live to ask: the pick stands on the chip and waits in the
        // outbox for whoever attaches.
        if self.read_only {
            self.external_outbox.push(command);
            self.leave_auto_on(true, cx);
            return;
        }
        let picked = model_id.to_owned();
        self.provider_send(command, cx, move |this, result, cx| {
            if let Err(error) = result {
                // The pick never landed: drop the recording so the chip
                // stops claiming a model the child never took, and banner
                // the reason — never silence. A row the failed pick itself
                // added leaves with it.
                if this.pending_model.as_deref() == Some(picked.as_str()) {
                    this.pending_model = previous;
                    if !had_row {
                        this.models.retain(|row| row.model_id != picked);
                    }
                    for row in &mut this.models {
                        row.is_active =
                            this.pending_model.as_deref().is_some_and(|pending| pending == row.model_id);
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
    /// words, which stood there again at each open (docs/90 F-330).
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
        if !limited && self.mode_notice() == Some(ModeNotice::LeftAuto) {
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

    /// Fold a neutral model catalog into the picker: human labels shown,
    /// wire ids kept, the current model marked. An empty answer is a
    /// failure with its reason, never an empty menu: the picker renders
    /// the reason row instead of nothing. A session model the catalog omits
    /// still lists as a checked row, so the menu never hides what the
    /// session runs (hidden rows arrive pre-filtered: the adapter lists one
    /// only when it is the session's model). The per-model effort levels
    /// fold into the effort maps beside the menu, so the effort picker
    /// follows the selected model with no second fetch.
    /// docs/90 9.7: drop the rows of models the account was refused
    /// ([`super::refused_models`]) from a catalog already shown.
    pub(crate) fn drop_refused_models(&mut self, cx: &mut Context<Self>) {
        let refused = super::refused_models(self.provider_kind());
        let before = self.models.len();
        self.models.retain(|row| !refused.contains(&row.model_id));
        if self.models.len() != before {
            cx.emit(RuntimeEvent::MenusStale);
        }
    }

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
        let current = self.model_id();
        if self.provider_kind() == ProviderId::Codex {
            self.codex_efforts = rows
                .iter()
                .map(|row| {
                    (
                        row.id.clone(),
                        row.efforts
                            .iter()
                            .map(|level| provider_codex::child::SupportedEffort {
                                id: level.clone(),
                                description: None,
                            })
                            .collect(),
                    )
                })
                .collect();
        } else if self.provider_kind() == ProviderId::ClaudeCode
            && rows.iter().any(|row| !row.efforts.is_empty())
        {
            // A fold that names no levels anywhere is the supplied offline
            // fallback, not the child's answer: it leaves the map alone so
            // the menu keeps offering only Default until the levels land.
            self.claude_efforts =
                rows.iter().map(|row| (row.id.clone(), row.efforts.clone())).collect();
        }
        self.mode_limits = rows
            .iter()
            .filter(|row| !row.unavailable_modes.is_empty())
            .map(|row| (row.id.clone(), row.unavailable_modes.clone()))
            .collect();
        let muse = self.provider_kind().has(provider::ProviderTrait::CatalogEfforts);
        // docs/90 9.7 (F-101): a model the account was refused stays out.
        let refused = super::refused_models(self.provider_kind());
        self.models = rows
            .into_iter()
            .filter(|row| !refused.contains(&row.id))
            .map(|row| ModelCatalogEntry {
                // Muse's own tiers, default and notes ride the row: the
                // effort menu reads them off it (`muse_effort_options`).
                efforts: if muse { row.efforts.clone() } else { Vec::new() },
                default_reasoning_effort: row.default_effort.clone(),
                effort_notes: row.effort_notes.clone(),
                context_limit: None,
                description: row.description,
                display_label: if muse { SessionRuntime::muse_row_label(&row.id, &row.label) } else { row.label },
                is_active: row.active,
                is_default: row.is_default,
                model_id: row.id,
                provider_id: provider_id.to_owned(),
            })
            .collect();
        // The session's model names no catalog row (Codex serves models its
        // list omits; Claude Code reports resolved full ids): list it as a
        // checked row rather than hiding what the session runs. A refold
        // never duplicates the pick path's row.
        // A provider id is never a model: it is what `model_id` falls back
        // to when nothing names one yet (a fresh Muse session before its
        // first turn), so it earns no row.
        if !current.is_empty()
            && current != self.provider_id
            && !self.models.iter().any(|row| row.model_id == current)
        {
            let label = match self.provider_kind() {
                ProviderId::ClaudeCode => crate::providers::claude_code_model_label(&current),
                _ => current.clone(),
            };
            self.models.push(ModelCatalogEntry {
                context_limit: None,
                description: None,
                display_label: label,
                is_active: true,
                is_default: false,
                model_id: current,
                provider_id: provider_id.to_owned(),
                ..Default::default()
            });
        }
        self.models_error = None;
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
        let checked = self.runtime.read(cx).model_menu_checked().unwrap_or(self.runtime.read(cx).models.len());
        if let Some(picker) = self.model_picker(cx) {
            picker.update(cx, |picker, cx| picker.select(checked, cx));
        }
    }
}

impl SessionRuntime {
    /// Record a model pick on the provider lane: the matching row marks
    /// active and the chip reads the pick at once. A bare id still
    /// applies (aliases travel): when no row names it — a model the catalog
    /// omits — the menu gains a checked row for it, so the pick stays
    /// visible instead of unmarking every row.
    pub(super) fn apply_model_selected(&mut self, model_id: &str, cx: &mut Context<Self>) {
        if !self.models.iter().any(|row| row.model_id == model_id) {
            let label = match self.provider_kind() {
                ProviderId::ClaudeCode => crate::providers::claude_code_model_label(model_id),
                _ => model_id.to_owned(),
            };
            self.models.push(ModelCatalogEntry {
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
        for row in &mut self.models {
            row.is_active = row.model_id == model_id;
        }
        self.pending_model = Some(model_id.to_owned());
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
        if self.mode_pick_in_flight {
            self.mode_pick_queued = Some(mode);
            cx.emit(RuntimeEvent::MenusStale);
            return;
        }
        // Only a send that will answer holds the slot (a view with no lane
        // banners at once and never calls back).
        self.mode_pick_in_flight = self.lane_attached();
        let command = ProviderCommand::SelectApprovalMode {
            request_id: provider::new_request_id(),
            session_id: self.session_id.clone(),
            mode,
        };
        self.provider_send(command, cx, move |this, result, cx| {
            this.mode_pick_in_flight = false;
            match result {
                // The running turn keeps its mode: the chip already reads
                // the pick, so say when it starts to count (F-114).
                Ok(provider::Ack::FromNextTurn) if this.turn_running() && this.mode_pick_queued.is_none() => {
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
            if let Some(next) = this.mode_pick_queued.take() {
                this.set_mode(next, cx);
            }
        });
    }

    /// `session/compact`. An ack of `noop` is a success, and says why.
    /// On a provider lane the request travels as a neutral
    /// `CompactSession` where the capability is anything but `Unavailable`
    /// — and a refusal banners its reason rather than going quiet (a
    /// provider without it, or a turn still running). Claude Code sends
    /// `/compact`, Codex `thread/compact/start` (docs/85 10.4); either way
    /// the session shows one "Context compacted" row.
    pub(crate) fn compact(&mut self, cx: &mut Context<Self>) {
        self.compact_with(None, cx);
    }

    /// [`Self::compact`] with a focus line for the summary (docs/85 12.1:
    /// Baaz's own automatic compaction names what to keep).
    pub(crate) fn compact_with(&mut self, focus: Option<String>, cx: &mut Context<Self>) {
        if !crate::providers::capability_state(self.provider_kind(), provider::Capability::CompactSession)
            .allows_attempt()
        {
            let reason = crate::providers::gate(
                self.provider_kind(),
                provider::Capability::CompactSession,
            )
            .unwrap_or_else(|| "Compacting is not available on this provider.".into());
            self.plain_banner(reason, cx);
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
        if self.models_fixture {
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
        match self.provider_kind() {
            ProviderId::ClaudeCode => {
                // An opening lane lists Baaz's supplied aliases (below)
                // until its child lands; the attach asks the child itself.
                if self.lane_live() {
                    self.request_provider_models(cx);
                    return;
                }
                let current = self.model_id();
                let rows = crate::providers::claude_code_catalog(Some(current.as_str()));
                let provider = self.provider_id.clone();
                self.apply_model_catalog(rows, &provider, cx);
            }
            _ => {
                if self.lane_live() {
                    self.request_provider_models(cx);
                    return;
                }
                // The child is still answering its open, and attaching it
                // asks for the catalog, so an open picker fills then.
                if self.is_starting() {
                    self.models_unavailable(Some("Models list once the session has started…".to_owned()), false, cx);
                    return;
                }
                self.models_unavailable(Some(format!(
                    "{} lists models from its own session child, and this view holds none: \
                     open the session to list them",
                    self.provider_kind().label(),
                )), false, cx);
            }
        }
    }

    /// Why the model picker lists nothing (`None`: it lists), dropping the
    /// rows it held when `clear_rows`. The picker reads it on its next
    /// frame.
    pub(crate) fn models_unavailable(&mut self, why: Option<String>, clear_rows: bool, cx: &mut Context<Self>) {
        if clear_rows {
            self.models = Vec::new();
        }
        self.models_error = why;
        cx.emit(RuntimeEvent::MenusStale);
    }

    /// A plain banner (no action) saying `message`. Unlike
    /// [`Self::set_banner`] it leaves a grown lost banner's failure and the
    /// mode-fallback mark as they were.
    pub(crate) fn plain_banner(&mut self, message: String, cx: &mut Context<Self>) {
        self.banner = Some(message);
        self.banner_action = None;
        cx.emit(RuntimeEvent::Changed);
    }

    /// The lease is gone: banner the view and refuse sends
    /// until a later resume succeeds. The banner dismisses like any other;
    /// the refusal re-shows it, so the notice outlives a dismissal everywhere
    /// except a successful resume.
    pub(crate) fn set_lease_lost(&mut self, message: &str, cx: &mut Context<Self>) {
        self.lease_notice = Some(message.to_owned());
        self.plain_banner(message.to_owned(), cx);
    }

    /// A later resume succeeded: the lease is back, sends flow again, and the
    /// notice stands down. A banner some other error left since is kept —
    /// only the lease notice itself is cleared.
    pub(crate) fn note_resumed(&mut self, cx: &mut Context<Self>) {
        let Some(notice) = self.lease_notice.take() else { return };
        if self.banner.as_deref() == Some(notice.as_str()) {
            self.banner = None;
            self.banner_action = None;
        }
        cx.emit(RuntimeEvent::Changed);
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
        if self.ticker.is_some() {
            return;
        }
        self.ticker = Some(cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(TICK).await;
            let alive = this.update(cx, |this, cx| {
                let secs = this.running.as_ref().map(|r| crate::clock::elapsed_since(r.started).as_secs());
                if secs != this.last_tick_secs {
                    this.last_tick_secs = secs;
                    cx.emit(RuntimeEvent::Changed);
                }
                this.running.is_some()
            });
            if !matches!(alive, Ok(true)) {
                return;
            }
        }));
    }

    // -------------------------------------------------------------- plan mode

    /// The session provider's plan mode (docs/82 5.5): what the one Plan
    /// toggle turns on, or [`provider::PlanMode::None`] when the toggle is
    /// absent.
    pub(crate) fn plan_support(&self) -> provider::PlanMode {
        self.provider_kind().descriptor().plan
    }

    /// Turn plan mode on or off (Shift+Tab, `/plan`, the pill's `x`): the
    /// session provider's own (docs/82 5.5).
    ///
    /// - A skill (Muse): asks for `denyUnmatched` and remembers what the
    ///   session was in; sends carry the `/plan ` prefix; the chip only
    ///   moves when the provider says the mode did.
    /// - Native (Claude Code): `SetPlanMode` switches the provider's own
    ///   plan mode; the toggle then follows its `PlanModeChanged`.
    /// - None (Codex): the toggle is absent — nothing happens.
    pub fn set_plan(&mut self, on: bool, cx: &mut Context<Self>) {
        if self.plan == on {
            return;
        }
        cx.emit(SessionEvent::StandingChanged);
        match self.plan_support() {
            provider::PlanMode::None => {}
            provider::PlanMode::Native => {
                self.plan = on;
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
                this.plan = !on;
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
        self.plan = on;
        let restore = if on {
            self.plan_previous_mode = Some(self.mode());
            PermissionMode::DenyUnmatched
        } else {
            self.plan_previous_mode.take().unwrap_or_default()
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
                this.plan = !on;
                this.plan_previous_mode = (!on).then_some(restore);
                cx.emit(SessionEvent::StandingChanged);
                this.report_provider_error(&error, cx);
            }
        });
        cx.emit(RuntimeEvent::Changed);
    }

    /// The plan turn finished: append the plan card built from its reply.
    pub(super) fn plan_completed(&mut self, turn_id: &str, cx: &mut Context<Self>) {
        if !self.plan_turns.remove(turn_id) {
            return;
        }
        let Some(reply) = self.last_assistant_text() else { return };
        let (items, sections) = plan::steps(&reply);
        if items.is_empty() {
            return;
        }
        self.plan_seq += 1;
        let id = format!("plan-{}", self.plan_seq);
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
        let sent = self.store.last_command_text().map(str::to_owned);
        let said = self.session()?.turns.iter().rev().find_map(|turn| match turn {
            Turn::User { text, .. } => Some(text.clone()),
            _ => None,
        });
        let text = sent.or(said)?;
        // An agent's or Baaz's message reads as its words, never its frame.
        crate::byline::excerpt_line(baaz_core::origin::words(&text))
    }

    /// The text of the newest assistant text block, which is the plan reply.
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
    /// Accept / Refine / Reject on a plan card (spec §3.1).
    pub(super) fn plan_action(&mut self, id: &str, action: PlanAction, window: &mut Window, cx: &mut Context<Self>) {
        // docs/90 7.5 (F-027): a provider's own plan approval drawn as this
        // card (Claude Code's `ExitPlanMode`; the card's id is the ask's).
        // Accept allows it, and the provider leaves plan mode and runs the
        // plan itself; Refine and Reject deny it with a note saying which.
        // The provider's answer settles the card; nothing is sent besides.
        if self.runtime.read(cx).provider_plan_pending(id) {
            let (choice, note) = match action {
                PlanAction::Accept => ("allow", None),
                PlanAction::Refine => ("deny", Some(provider::plan::REFINE_NOTE)),
                PlanAction::Reject => ("deny", Some(provider::plan::REJECT_NOTE)),
            };
            let (approval, note) = (id.to_owned(), note.map(str::to_owned));
            self.runtime.update(cx, |rt, cx| rt.decide_provider_approval(approval, choice.to_owned(), note, cx));
            // The provider's answer redraws the card; nothing here to draw.
            if action == PlanAction::Refine {
                self.focus_composer(window, cx);
            }
            return;
        }
        let state = match action {
            PlanAction::Accept => PlanState::Accepted,
            PlanAction::Reject => PlanState::Rejected,
            PlanAction::Refine => PlanState::Proposed,
        };
        if action != PlanAction::Refine {
            if let Some(block) = self.runtime.read(cx).plan_block(id) {
                let Block::Plan { items, sections, .. } = &block else { return };
                let replaced =
                    Block::Plan { id: id.to_owned(), items: items.clone(), sections: sections.clone(), state };
                self.runtime.as_mut(cx).replace_client_block(id, replaced);
                self.follow = true;
            }
        }
        match action {
            PlanAction::Accept => {
                self.runtime.update(cx, |rt, cx| rt.set_plan(false, cx));
                self.runtime.update(cx, |rt, cx| rt.submit(plan::ACCEPT_PROMPT.to_owned(), cx));
            }
            PlanAction::Reject => self.runtime.update(cx, |rt, cx| rt.set_plan(false, cx)),
            PlanAction::Refine => self.focus_composer(window, cx),
        }
        cx.notify();
    }
}

impl SessionRuntime {
    /// Whether plan card `id` is a provider's plan approval still waiting
    /// on the person (docs/90 7.5): its id is a pending ask's.
    pub(super) fn provider_plan_pending(&self, id: &str) -> bool {
        self.external_approvals.get(id).is_some()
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

/// The words of a message that is only comments (F-193): one comment becomes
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
/// lines named on the line above their fence (docs/82 7.1) — then the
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

#[cfg(feature = "probe")]
#[cfg(test)]
mod tests {
    use crate::test_support::*;
    /// F-193: one comment is the message; several keep their lines and the
    /// message names the files; a bare quote has nothing to say.
    #[test]
    fn a_message_of_comments_alone_has_words() {
        use super::super::{QuoteDraft, QuoteLocation, QuoteSide};
        let q = |path: &str, note: Option<&str>| QuoteDraft { id: "q".into(), text: "x".into(), source: None, code: Some((String::new(), 1)), span: None, location: Some(QuoteLocation { path: path.into(), first: 1, last: 1, side: QuoteSide::File }), note: note.map(Into::into) };
        let mut one = [q("a.py", Some("Swap them. ")), q("b.py", None)];
        assert_eq!(super::comment_words(&mut one).as_deref(), Some("Swap them."));
        assert!(one[0].note.is_none(), "said once");
        let mut two = [q("a.py", Some("x")), q("b.py", Some("y"))];
        assert_eq!(super::comment_words(&mut two).as_deref(), Some("See my comments on a.py, b.py."));
        assert!(two.iter().all(|q| q.note.is_some()));
        assert_eq!(super::comment_words(&mut [q("a.py", None)]), None);
    }

    /// Live 2026-10-21: a quoted pair of lines reached the bubble but not
    /// the model. The prompt carries every quote ahead of the words.
    #[test]
    fn quotes_ride_ahead_of_the_typed_words() {
        use super::super::QuoteDraft;
        let q = |text: &str, code: Option<(&str, usize)>| QuoteDraft { id: "q".into(), text: text.into(), source: Some("t".into()), code: code.map(|(l, n)| (l.into(), n)), span: None, location: None, note: None };
        assert_eq!(super::quoted_prompt(&[], "hi"), "hi");
        assert_eq!(
            super::quoted_prompt(&[q("first line\n\nsecond", None)], "Why?"),
            "> first line\n>\n> second\n\nWhy?"
        );
        assert_eq!(
            super::quoted_prompt(&[q("-rw big.txt\ndrwx docs", Some(("shell", 2))), q("a ``` b", Some(("", 1)))], "Which is a folder?"),
            "```shell\n-rw big.txt\ndrwx docs\n```\n\n````\na ``` b\n````\n\nWhich is a folder?"
        );
    }

    /// (c) docs/82 7.1: lines from the right pane name their file and lines
    /// on the line above the fence, so the agent knows where they are.
    #[test]
    fn pane_quotes_name_their_file_and_lines() {
        use super::super::{QuoteDraft, QuoteLocation, QuoteSide};
        let q = |text: &str, lang: &str, n, path: &str, first, last, side| QuoteDraft {
            id: "q".into(),
            text: text.into(),
            source: None,
            code: Some((lang.into(), n)),
            span: None,
            location: Some(QuoteLocation { path: path.into(), first, last, side }),
            note: None,
        };
        // docs/90 10.1: a comment on words in a rendered file rides under
        // them, with their file and lines.
        let mut comment = q("Ship the importer", "", 2, "brief.md", 3, 4, QuoteSide::File);
        comment.note = Some("Who owns it?".into());
        assert_eq!(
            super::quoted_prompt(&[comment], "Fix these."),
            "From brief.md, lines 3–4:\n```\nShip the importer\n```\nComment: Who owns it?\n\nFix these."
        );
        assert_eq!(
            super::quoted_prompt(&[q("fn a() {}\nfn b() {}", "rust", 2, "src/a.rs", 12, 13, QuoteSide::File)], "Why two?"),
            "From src/a.rs, lines 12–13:\n```rust\nfn a() {}\nfn b() {}\n```\n\nWhy two?"
        );
        assert_eq!(
            super::quoted_prompt(&[q("+    both();", "diff", 1, "src/a.rs", 39, 39, QuoteSide::DiffNew)], "Ok?"),
            "From the diff of src/a.rs, line 39:\n```diff\n+    both();\n```\n\nOk?"
        );
        assert_eq!(
            super::quoted_prompt(&[q("-    one();\n-    two();", "diff", 2, "src/a.rs", 39, 40, QuoteSide::DiffOld)], "Why gone?"),
            "From the diff of src/a.rs, removed lines 39–40 (old numbering):\n```diff\n-    one();\n-    two();\n```\n\nWhy gone?"
        );
    }

    use super::*;

    /// The real `model/list` response out of `fixtures/codex/basic.jsonl`,
    /// mapped the way provider-codex's `ListModels` maps it: `displayName`
    /// into the seam's `label`, each row's own `supportedReasoningEfforts`
    /// into `efforts`, the id kept for the wire.
    fn codex_fixture_catalog() -> Vec<provider::ModelSummary> {
        let text = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../fixtures/codex/basic.jsonl"
        ))
        .expect("codex fixture reads");
        let mut result = None;
        for line in text.lines() {
            let frame: serde_json::Value = serde_json::from_str(line).expect("fixture decodes");
            let is_answer = frame.get("_dir").and_then(serde_json::Value::as_str)
                == Some("server->client")
                && frame.get("frame").and_then(|frame| frame.get("id"))
                    == Some(&serde_json::json!(10));
            if is_answer {
                result = frame.get("frame").and_then(|frame| frame.get("result")).cloned();
            }
        }
        let result = result.expect("model/list response id 10");
        result
            .get("data")
            .and_then(serde_json::Value::as_array)
            .expect("the key is data, not models")
            .iter()
            .map(|row| {
                let id = row.get("id").and_then(serde_json::Value::as_str).expect("row id");
                provider::ModelSummary { default_effort: None, effort_notes: Vec::new(),
                    unavailable_modes: Vec::new(),
                    id: id.to_owned(),
                    label: row
                        .get("displayName")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or(id)
                        .to_owned(),
                    active: id == "gpt-5.6-sol",
                    efforts: provider_codex::child::supported_efforts(&result, id)
                        .into_iter()
                        .map(|level| level.id)
                        .collect(),
                    hidden: row
                        .get("hidden")
                        .and_then(serde_json::Value::as_bool)
                        .unwrap_or(false),
                    is_default: row
                        .get("isDefault")
                        .and_then(serde_json::Value::as_bool)
                        .unwrap_or(false),
                    description: row
                        .get("description")
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_owned),
                }
            })
            .collect()
    }

    /// A Claude Code catalog in the seam's neutral shape, mapped the way
    /// provider-claude-code's `ListModels` maps the `initialize` answer:
    /// `value` into the id, `displayName` into the label, the description
    /// plus the resolved id into the detail, each row's own
    /// `supportedEffortLevels` into `efforts`. Values mirror the real
    /// answer (`fixtures/claude-code/permission.jsonl`, `models[]`), with
    /// one deliberate deviation: Fable carries a subset of levels, so the
    /// off-catalog intersection differs from the union.
    fn claude_fixture_catalog() -> Vec<provider::ModelSummary> {
        vec![
            provider::ModelSummary { default_effort: None, effort_notes: Vec::new(),
                unavailable_modes: Vec::new(),
                id: "default".into(),
                label: "Default (recommended)".into(),
                active: false,
                efforts: vec!["low", "medium", "high", "xhigh", "max"]
                    .into_iter()
                    .map(str::to_owned)
                    .collect(),
                hidden: false,
                is_default: true,
                description: Some(
                    "Opus 5 with 1M context · Best for everyday, complex tasks (claude-opus-5[1m])"
                        .into(),
                ),
            },
            provider::ModelSummary { default_effort: None, effort_notes: Vec::new(),
                unavailable_modes: Vec::new(),
                id: "opus[1m]".into(),
                label: "Opus (1M context)".into(),
                active: false,
                efforts: vec!["low", "medium", "high", "xhigh", "max"]
                    .into_iter()
                    .map(str::to_owned)
                    .collect(),
                hidden: false,
                is_default: false,
                description: Some(
                    "Opus 5 with 1M context · Best for everyday, complex tasks (claude-opus-5[1m])"
                        .into(),
                ),
            },
            provider::ModelSummary { default_effort: None, effort_notes: Vec::new(),
                unavailable_modes: Vec::new(),
                id: "claude-fable-5-1[1m]".into(),
                label: "Fable".into(),
                active: false,
                efforts: vec!["medium", "high", "xhigh", "max"]
                    .into_iter()
                    .map(str::to_owned)
                    .collect(),
                hidden: false,
                is_default: false,
                description: Some(
                    "Fable 5.1 · Most capable for your hardest and longest-running tasks \
                     (claude-fable-5-1)"
                        .into(),
                ),
            },
            provider::ModelSummary { default_effort: None, effort_notes: Vec::new(),
                unavailable_modes: Vec::new(),
                id: "sonnet".into(),
                label: "Sonnet".into(),
                active: false,
                efforts: vec!["low", "medium", "high", "xhigh", "max"]
                    .into_iter()
                    .map(str::to_owned)
                    .collect(),
                hidden: false,
                is_default: false,
                description: Some("Sonnet 5 · Efficient for routine tasks (claude-sonnet-5)".into()),
            },
            provider::ModelSummary { default_effort: None, effort_notes: Vec::new(),
                // Haiku's row omits `supportsAutoMode`: the CLI refuses
                // `set_permission_mode{auto}` on it.
                unavailable_modes: vec![aui_protocol::PermissionMode::OnRequest],
                id: "haiku".into(),
                label: "Haiku".into(),
                active: false,
                efforts: Vec::new(),
                hidden: false,
                is_default: false,
                description: Some("Haiku 4.5 · Fastest for quick answers".into()),
            },
        ]
    }

    /// P3, codex: the catalog folds into `self.models` from the real
    /// fixture, human labels shown, wire ids kept, the current one marked.
    #[gpui::test]
    fn codex_catalog_from_the_fixture_folds_with_display_names(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let rows = codex_fixture_catalog();
        assert_eq!(rows.len(), 4, "the fixture lists four models");
        let view = lane_view(vc, "codex", "s-codex");
        vc.update(|_, cx| {
            view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.apply_model_catalog(rows, "openai", cx)));
            view.update(cx, |view, cx| {
                assert!(view.rt(cx).models_error.is_none());
                let ids: Vec<&str> =
                    view.rt(cx).models.iter().map(|m| m.model_id.as_str()).collect();
                assert_eq!(ids, ["gpt-5.6-sol", "gpt-5.6-terra", "gpt-5.6-luna", "gpt-5.5"]);
                let labels: Vec<&str> =
                    view.rt(cx).models.iter().map(|m| m.display_label.as_str()).collect();
                assert_eq!(labels, ["GPT-5.6-Sol", "GPT-5.6-Terra", "GPT-5.6-Luna", "GPT-5.5"]);
                assert!(
                    view.rt(cx).models.iter().all(|m| m.display_label != m.model_id),
                    "no raw slug where a display name exists"
                );
                let active: Vec<&str> = view
                    .rt(cx).models
                    .iter()
                    .filter(|m| m.is_active)
                    .map(|m| m.model_id.as_str())
                    .collect();
                assert_eq!(active, ["gpt-5.6-sol"], "the current one is marked");
                let sol = view.rt(cx).models.iter().find(|m| m.model_id == "gpt-5.6-sol").expect("sol");
                assert!(sol.is_default, "the default flag folds");
                assert!(
                    sol.description.as_deref().is_some_and(|detail| !detail.is_empty()),
                    "the description folds: {:?}",
                    sol.description
                );
            });
        });
    }

    /// P3, claude-code: the picker lists Baaz's supplied aliases with
    /// human labels, and the chip follows the pick on the lane.
    #[gpui::test]
    fn claude_code_supplied_list_folds_with_current_marked(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let supplied = crate::providers::claude_code_models();
        assert_eq!(
            supplied.map(|row| row.id),
            ["sonnet", "opus", "haiku"],
            "Baaz owns this list: aliases --model accepts"
        );
        assert!(
            supplied.iter().all(|row| row.label != row.id),
            "the raw alias never renders"
        );
        let view = lane_view(vc, "claude-code", "s-claude");
        vc.update(|_, cx| {
            // Opening the chip folds the supplied list; nothing marks yet
            // because the session names no supplied alias.
            view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.load_models(cx)));
            view.update(cx, |view, cx| {
                assert_eq!(view.rt(cx).models.len(), 3);
                assert!(view.rt(cx).models_error.is_none());
                assert!(view.rt(cx).models.iter().all(|m| !m.is_active));
            });
            // The pick routes through the seam (outbox `SelectModel`) and
            // the chip updates at once, with the human name.
            view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.set_model("opus", cx)));
            view.update(cx, |view, cx| {
                assert_eq!(view.rt(cx).model().as_ref(), "Opus");
                assert!(view.runtime().clone().update(cx, |rt, _| rt.take_external_outbox()).iter().any(|command| matches!(
                    command,
                    ProviderCommand::SelectModel { model, .. } if model == "opus"
                )));
                // Reopening the chip marks the pick.
                view.runtime().clone().update(cx, |rt, cx| rt.load_models(cx));
            });
            view.update(cx, |view, cx| {
                let active: Vec<&str> = view
                    .rt(cx).models
                    .iter()
                    .filter(|m| m.is_active)
                    .map(|m| m.model_id.as_str())
                    .collect();
                assert_eq!(active, ["opus"]);
            });
        });
    }

    #[gpui::test]
    fn a_session_with_turns_changes_model_and_the_chip_updates(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let view = lane_view(vc, "codex", "s-turns");
        vc.update(|_, cx| {
            view.update(cx, |view, cx| {
                // A transcript already in the session, not a fresh one.
                view.runtime().clone().update(cx, |rt, _| rt.append_client_block("t-seed",
                    Block::Text { text: "earlier work".into(), streaming: false },
                ));
                assert!(view.rt(cx).has_turns(), "the session has turns in it");
                view.runtime().clone().update(cx, |rt, cx| rt.apply_model_catalog(codex_fixture_catalog(), "openai", cx));
            });
            // The pick routes through the seam and the chip updates, with
            // turns in the session exactly as without.
            view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.set_model("gpt-5.6-terra", cx)));
            view.update(cx, |view, cx| {
                assert_eq!(view.rt(cx).model().as_ref(), "GPT-5.6-Terra");
                let active: Vec<&str> = view
                    .rt(cx).models
                    .iter()
                    .filter(|m| m.is_active)
                    .map(|m| m.model_id.as_str())
                    .collect();
                assert_eq!(active, ["gpt-5.6-terra"]);
                assert_eq!(view.rt(cx).provider_kind(), ProviderId::Codex, "the lane never moves");
                let outbox = view.runtime().clone().update(cx, |rt, _| rt.take_external_outbox());
                assert_eq!(outbox.len(), 1, "one seam command, never past it");
                assert!(
                    matches!(
                        &outbox[0],
                        ProviderCommand::SelectModel { session_id, model, .. }
                        if session_id == "s-turns" && model == "gpt-5.6-terra"
                    ),
                    "the pick travels as SelectModel: {outbox:?}"
                );
            });
        });
    }

    /// P4, codex: the effort list for `gpt-5.6-sol` comes from the fixture
    /// catalog's own `efforts` — folded through the neutral seam, never a
    /// raw `model/list` answer — and selecting a different model changes
    /// the list. That second half is the per-model proof: a hardcoded menu
    /// cannot pass it.
    #[gpui::test]
    fn codex_effort_list_comes_from_the_fixture_and_follows_the_model(cx: &mut gpui::TestAppContext) {
        use crate::overlays::{EffortOptions, effort_label, effort_row_id};
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let view = lane_view(vc, "codex", "s-effort");
        vc.update(|_, cx| {
            view.update(cx, |view, cx| {
                view.runtime().clone().update(cx, |rt, cx| rt.apply_model_catalog(codex_fixture_catalog(), "openai", cx));
            });
            view.update(cx, |view, cx| {
                let EffortOptions::Available(options) = view.rt(cx).effort_options() else {
                    panic!("sol names a catalog row with levels");
                };
                let ids: Vec<String> = options.iter().map(|o| effort_row_id(o.effort)).collect();
                assert_eq!(ids, ["default", "Low", "Medium", "High", "Xhigh", "Max", "Ultra"]);
                let low = options.iter().find(|o| effort_row_id(o.effort) == "Low").expect("low");
                assert_eq!(effort_label(low.effort), "Low");
            });
            // Selecting a different model changes the list: gpt-5.5 stops
            // at xhigh, where sol reaches ultra.
            view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.set_model("gpt-5.5", cx)));
            view.update(cx, |view, cx| {
                let EffortOptions::Available(options) = view.rt(cx).effort_options() else {
                    panic!("gpt-5.5 names a catalog row with levels");
                };
                let ids: Vec<String> = options.iter().map(|o| effort_row_id(o.effort)).collect();
                assert_eq!(ids, ["default", "Low", "Medium", "High", "Xhigh"]);
                assert!(
                    !ids.iter().any(|id| id == "Ultra" || id == "Max"),
                    "the old model's levels are gone: {ids:?}"
                );
            });
            // The open menu counts the new list, not the old constant.
            view.update(cx, |view, cx| view.toggle_picker(MenuKind::Effort, cx));
            let rows = view.read(cx).menu_rows(cx);
            assert_eq!(rows, 5, "the menu follows the new model, not the old constant");
        });
    }

    /// Y1, codex: the session runs `gpt-6-astra`, which the catalog omits.
    /// The model menu still lists the current model as a checked row, and
    /// the effort menu offers the catalog's union with the muted note —
    /// never "unavailable", never "reopen the session on its lane".
    #[gpui::test]
    fn codex_off_catalog_model_lists_and_offers_the_union(cx: &mut gpui::TestAppContext) {
        use crate::overlays::{EffortOptions, effort_row_id};
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let view = lane_view(vc, "codex", "s-off-catalog");
        vc.update(|_, cx| {
            view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.apply_model_catalog(codex_fixture_catalog(), "openai", cx)));
            // The session runs a model the catalog omits.
            view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.set_model("gpt-6-astra", cx)));
            view.update(cx, |view, cx| {
                let current: Vec<&str> = view
                    .rt(cx).models
                    .iter()
                    .filter(|m| m.is_active)
                    .map(|m| m.model_id.as_str())
                    .collect();
                assert_eq!(current, ["gpt-6-astra"], "the current model lists, checked");
                assert_eq!(view.rt(cx).model().as_ref(), "gpt-6-astra");
            });
            view.update(cx, |view, cx| {
                let EffortOptions::AvailableWithNote { options, note } = view.rt(cx).effort_options()
                else {
                    panic!("an off-catalog model still gets an effort list");
                };
                let ids: Vec<String> = options.iter().map(|o| effort_row_id(o.effort)).collect();
                assert_eq!(
                    ids,
                    ["default", "Low", "Medium", "High", "Xhigh", "Max", "Ultra"],
                    "the union of levels the catalog reports: {ids:?}"
                );
                assert_eq!(note, "Not in Codex's model list — Codex validates the level");
                assert!(
                    !note.contains("reopen"),
                    "no reopen-the-session wording: {note:?}"
                );
            });
            // The open menu counts the union, note included in no extra row.
            view.update(cx, |view, cx| view.toggle_picker(MenuKind::Effort, cx));
            let rows = view.read(cx).menu_rows(cx);
            assert_eq!(rows, 7, "Default plus the six union levels");
        });
    }

    /// Owner round B3: a Codex session runs a model its `model/list` omits
    /// (an older CLI under a config naming a newer model). The model menu
    /// opens with the note under the rows saying why and what fixes it; a
    /// listed model, and a Claude Code session, get none.
    #[gpui::test]
    fn codex_unlisted_model_gets_the_menu_note(cx: &mut gpui::TestAppContext) {
        use crate::session::pickers::ModelPicker;
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let view = lane_view(vc, "codex", "s-unlisted");
        vc.update(|_, cx| {
            view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.apply_model_catalog(codex_fixture_catalog(), "openai", cx)));
            // A listed model: no note.
            view.update(cx, |view, cx| {
                assert_eq!(view.rt(cx).model_id(), "gpt-5.6-sol");
                assert_eq!(view.rt(cx).unlisted_model_note(), None, "a listed model gets no note");
            });
            view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.set_model("gpt-6.2-sol", cx)));
            view.update(cx, |view, cx| {
                let note = view.rt(cx).unlisted_model_note().expect("an unlisted model gets the note");
                assert!(note.starts_with("gpt-6.2-sol isn't in this Codex's model list"), "{note}");
                assert!(note.contains("Update Codex"), "it says what fixes it: {note}");
            });
            // The open menu carries it under the rows.
            view.update(cx, |view, cx| view.toggle_picker(MenuKind::Model, cx));
            view.update(cx, |view, cx| {
                let picker: gpui::Entity<ModelPicker> = view.model_picker(cx).expect("the model picker is open");
                let note = picker.read(cx).delegate.note.clone();
                assert!(note.is_some_and(|n| n.starts_with("gpt-6.2-sol")), "the menu draws the note");
            });
        });
        // Claude Code: a resolved full id beside the catalog's aliases is
        // not "unlisted".
        let view = lane_view(vc, "claude-code", "s-unlisted-claude");
        vc.update(|_, cx| {
            view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.apply_model_catalog(claude_fixture_catalog(), "anthropic", cx)));
            view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.set_model("claude-opus-5-5", cx)));
            view.update(cx, |view, cx| assert_eq!(view.rt(cx).unlisted_model_note(), None));
        });
    }

    /// Auto on a Claude Code model without it: the mode picker's Auto row
    /// says "Not available for Haiku" while the chip's model is Haiku —
    /// alias or the resolved full id the stream reports — and nothing on
    /// a model that has auto, or for any other mode.
    #[gpui::test]
    fn claude_code_auto_is_unavailable_on_a_model_without_it(cx: &mut gpui::TestAppContext) {
        use aui_protocol::PermissionMode;
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let view = lane_view(vc, "claude-code", "s-auto");
        vc.update(|_, cx| {
            view.update(cx, |view, cx| {
                view.runtime().clone().update(cx, |rt, cx| rt.apply_model_catalog(claude_fixture_catalog(), "anthropic", cx))
            });
            view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.set_model("haiku", cx)));
            view.update(cx, |view, cx| {
                assert_eq!(
                    view.rt(cx).mode_unavailable(PermissionMode::OnRequest).as_deref(),
                    Some("Not available for Haiku")
                );
                for mode in [PermissionMode::AllowAll, PermissionMode::PromptUnmatched, PermissionMode::DenyUnmatched] {
                    assert_eq!(view.rt(cx).mode_unavailable(mode), None, "{mode:?} stays available");
                }
                assert_eq!(
                    SessionRuntime::resolve_mode_limits("claude-haiku-4-5-20251001", &view.rt(cx).mode_limits),
                    vec![PermissionMode::OnRequest],
                    "the resolved id finds Haiku's row"
                );
                assert!(SessionRuntime::resolve_mode_limits("claude-sonnet-5", &view.rt(cx).mode_limits).is_empty());
            });
            view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.set_model("sonnet", cx)));
            view.update(cx, |view, cx| {
                assert_eq!(view.rt(cx).mode_unavailable(PermissionMode::OnRequest), None);
            });
        });
    }

    /// Y1, claude-code: folding the `initialize` catalog lists the real
    /// rows — Fable included, with the resolved id in the detail — and the
    /// effort menu follows each row: sonnet's own levels, Haiku's reason.
    #[gpui::test]
    fn claude_code_catalog_folds_with_fable_and_per_row_effort(cx: &mut gpui::TestAppContext) {
        use crate::overlays::{EffortOptions, effort_row_id};
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let view = lane_view(vc, "claude-code", "s-catalog");
        vc.update(|_, cx| {
            view.update(cx, |view, cx| {
                view.runtime().clone().update(cx, |rt, cx| rt.apply_model_catalog(claude_fixture_catalog(), "anthropic", cx))
            });
            view.update(cx, |view, cx| {
                let ids: Vec<&str> =
                    view.rt(cx).models.iter().map(|m| m.model_id.as_str()).collect();
                assert_eq!(
                    ids,
                    ["default", "opus[1m]", "claude-fable-5-1[1m]", "sonnet", "haiku"]
                );
                let labels: Vec<&str> =
                    view.rt(cx).models.iter().map(|m| m.display_label.as_str()).collect();
                assert_eq!(
                    labels,
                    ["Default (recommended)", "Opus (1M context)", "Fable", "Sonnet", "Haiku"]
                );
                let fable = view
                    .rt(cx).models
                    .iter()
                    .find(|m| m.model_id == "claude-fable-5-1[1m]")
                    .expect("fable folds");
                assert!(
                    fable.description.as_deref().is_some_and(|detail| detail
                        .contains("claude-fable-5-1")),
                    "the detail line names the resolved id: {:?}",
                    fable.description
                );
            });
            // Sonnet's row names five levels: the menu lists them.
            view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.set_model("sonnet", cx)));
            view.update(cx, |view, cx| {
                let EffortOptions::Available(options) = view.rt(cx).effort_options() else {
                    panic!("sonnet names effort levels");
                };
                let ids: Vec<String> = options.iter().map(|o| effort_row_id(o.effort)).collect();
                assert_eq!(ids, ["default", "Low", "Medium", "High", "Xhigh", "Max"]);
            });
            // Fable's row names a subset: the menu lists only those.
            view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.set_model("claude-fable-5-1[1m]", cx)));
            view.update(cx, |view, cx| {
                let EffortOptions::Available(options) = view.rt(cx).effort_options() else {
                    panic!("fable names effort levels");
                };
                let ids: Vec<String> = options.iter().map(|o| effort_row_id(o.effort)).collect();
                assert_eq!(ids, ["default", "Medium", "High", "Xhigh", "Max"]);
            });
            // Haiku's row names none: the menu says why instead of listing
            // the launch flag's levels.
            view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.set_model("haiku", cx)));
            view.update(cx, |view, cx| {
                let EffortOptions::Unavailable(reason) = view.rt(cx).effort_options() else {
                    panic!("haiku names no effort levels");
                };
                assert!(
                    reason.contains("haiku"),
                    "the reason names the model: {reason:?}"
                );
            });
        });
    }

    /// H3: two catalog rows of one family (`opus[1m]`, `opus-4`) and a
    /// resolved id that matches neither exactly. The menu is the levels
    /// both support — the same answer every run, never one row picked by
    /// map order.
    #[test]
    fn a_same_family_collision_offers_only_the_shared_levels() {
        let levels = |names: &[&str]| names.iter().map(|name| name.to_string()).collect::<Vec<_>>();
        let efforts: std::collections::HashMap<String, Vec<String>> = [
            ("opus[1m]".to_string(), levels(&["low", "medium", "high", "xhigh", "max"])),
            ("opus-4".to_string(), levels(&["low", "medium", "high"])),
            ("sonnet".to_string(), levels(&["low", "medium"])),
        ]
        .into_iter()
        .collect();
        for _ in 0..16 {
            assert_eq!(
                SessionRuntime::resolve_claude_row("claude-opus-5[1m]", &efforts),
                Some(levels(&["low", "medium", "high"])),
                "the shared levels of both opus rows, whatever the map order"
            );
        }
        let one: std::collections::HashMap<String, Vec<String>> =
            [("opus[1m]".to_string(), levels(&["low", "high"]))].into_iter().collect();
        assert_eq!(SessionRuntime::resolve_claude_row("claude-opus-5[1m]", &one), Some(levels(&["low", "high"])));
        assert_eq!(SessionRuntime::resolve_claude_row("claude-haiku-4-5", &efforts), None, "no haiku row: no match");
    }

    /// H3, claude-code: the session runs `claude-opus-5[1m]` — the
    /// resolved full id the stream reports after a turn, which the catalog
    /// never lists as a value. It resolves to the `opus[1m]` row, so the
    /// menu lists that row's levels with no off-catalog note.
    #[gpui::test]
    fn claude_code_resolved_id_resolves_to_its_catalog_row(cx: &mut gpui::TestAppContext) {
        use crate::overlays::{EffortOptions, effort_row_id};
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let view = lane_view(vc, "claude-code", "s-claude-resolved");
        vc.update(|_, cx| {
            view.update(cx, |view, cx| {
                view.runtime().clone().update(cx, |rt, cx| rt.apply_model_catalog(claude_fixture_catalog(), "anthropic", cx))
            });
            // The stream's resolved id, never a catalog value.
            view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.set_model("claude-opus-5[1m]", cx)));
            view.update(cx, |view, cx| {
                let EffortOptions::Available(options) = view.rt(cx).effort_options() else {
                    panic!("the resolved id finds its catalog row");
                };
                let ids: Vec<String> = options.iter().map(|o| effort_row_id(o.effort)).collect();
                assert_eq!(
                    ids,
                    ["default", "Low", "Medium", "High", "Xhigh", "Max"],
                    "the opus row's levels: {ids:?}"
                );
            });
            // A dated full id resolves through its family too — here to
            // Haiku, whose row names no levels, so the menu says why.
            view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.set_model("claude-haiku-4-5-20251001", cx)));
            view.update(cx, |view, cx| {
                let EffortOptions::Unavailable(reason) = view.rt(cx).effort_options() else {
                    panic!("the dated id finds Haiku's level-less row");
                };
                assert!(
                    reason.contains("claude-haiku-4-5-20251001"),
                    "the reason names the model: {reason:?}"
                );
            });
        });
    }

    /// H3, claude-code: the session runs `claude-quantum-9`, which no
    /// catalog row matches even after normalising. The effort menu offers
    /// the levels every row supports (the intersection — Fable's subset
    /// drops Low) with the muted note, never the union, never
    /// "unavailable".
    #[gpui::test]
    fn claude_code_unmatched_model_offers_the_intersection_with_a_note(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::overlays::{EffortOptions, effort_row_id};
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let view = lane_view(vc, "claude-code", "s-claude-off-catalog");
        vc.update(|_, cx| {
            view.update(cx, |view, cx| {
                view.runtime().clone().update(cx, |rt, cx| rt.apply_model_catalog(claude_fixture_catalog(), "anthropic", cx))
            });
            // The session runs a model no catalog row matches.
            view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.set_model("claude-quantum-9", cx)));
            view.update(cx, |view, cx| {
                let EffortOptions::AvailableWithNote { options, note } = view.rt(cx).effort_options()
                else {
                    panic!("an unmatched model still gets an effort list");
                };
                let ids: Vec<String> = options.iter().map(|o| effort_row_id(o.effort)).collect();
                assert_eq!(
                    ids,
                    ["default", "Medium", "High", "Xhigh", "Max"],
                    "the intersection of levels the catalog reports: {ids:?}"
                );
                assert_eq!(note, "Not in Claude Code's model list — Claude Code validates the level");
            });
            // The open menu counts the intersection, note in no extra row.
            view.update(cx, |view, cx| view.toggle_picker(MenuKind::Effort, cx));
            let rows = view.read(cx).menu_rows(cx);
            assert_eq!(rows, 5, "Default plus the four intersection levels");
        });
    }

    /// H3 (was W4c), claude-code: before any catalog folds the effort menu
    /// offers only Default, with the note saying the levels load when the
    /// session starts — never the `--effort` launch flag's levels as if a
    /// model validated them. The flag list stays argv validation only.
    #[gpui::test]
    fn claude_code_pre_catalog_menu_offers_only_default(cx: &mut gpui::TestAppContext) {
        use crate::overlays::{EffortOptions, effort_label, effort_row_id};
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let view = lane_view(vc, "claude-code", "s-effort");
        vc.update(|window, cx| {
            view.update(cx, |view, cx| {
                let EffortOptions::AvailableWithNote { options, note } = view.rt(cx).effort_options()
                else {
                    panic!("pre-catalog offers only Default");
                };
                let ids: Vec<String> = options.iter().map(|o| effort_row_id(o.effort)).collect();
                assert_eq!(ids, ["default"], "no hardcoded flag levels: {ids:?}");
                assert!(
                    note.contains("when the session starts"),
                    "the note says when the levels arrive: {note:?}"
                );
                assert_eq!(
                    provider_claude_code::argv::CLAUDE_EFFORT_LEVELS,
                    ["low", "medium", "high", "xhigh", "max"],
                    "the flag list itself is unchanged for argv validation"
                );
            });
            view.update(cx, |view, cx| view.toggle_picker(MenuKind::Effort, cx));
            let rows = view.read(cx).menu_rows(cx);
            assert_eq!(rows, 1, "Default alone");
            view.update(cx, |view, cx| view.confirm_menu(window, cx));
            view.update(cx, |view, cx| {
                assert_eq!(effort_label(view.rt(cx).effort), "Default", "the chip stays on Default");
            });
        });
    }

    /// P4, existing session: a session with turns in it changes effort —
    /// the pick applies and the chip reads it at once, exactly as on a
    /// fresh session.
    #[gpui::test]
    fn an_existing_session_changes_effort_and_the_chip_updates(cx: &mut gpui::TestAppContext) {
        use crate::overlays::effort_label;
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let view = lane_view(vc, "codex", "s-effort-turns");
        vc.update(|_, cx| {
            view.update(cx, |view, cx| {
                // A transcript already in the session, not a fresh one.
                view.runtime().clone().update(cx, |rt, _| rt.append_client_block("t-seed",
                    Block::Text { text: "earlier work".into(), streaming: false },
                ));
                assert!(view.rt(cx).has_turns(), "the session has turns in it");
                view.runtime().clone().update(cx, |rt, cx| rt.apply_model_catalog(codex_fixture_catalog(), "openai", cx));
            });
            view.update(cx, |view, cx| {
                view.pick_effort(Some(aui_protocol::ReasoningEffort::High), cx)
            });
            view.update(cx, |view, cx| {
                assert_eq!(view.rt(cx).effort, Some(aui_protocol::ReasoningEffort::High));
                assert_eq!(effort_label(view.rt(cx).effort), "High", "the chip follows the pick");
            });
            // The open menu highlights the picked row.
            view.update(cx, |view, cx| view.toggle_picker(MenuKind::Effort, cx));
            view.update(cx, |view, cx| {
                use crate::overlays::EffortOptions;
                let selected = view.overlays.read(cx).menu().map(|m| m.selected);
                let EffortOptions::Available(options) = view.rt(cx).effort_options() else {
                    panic!("the picked row lists while turns are in");
                };
                let position = options.iter().position(|o| o.effort == view.rt(cx).effort);
                assert_eq!(selected, position, "the highlight sits on the pick");
            });
        });
    }

    /// P4, muse: the lane that always worked keeps its full menu —
    /// `Default` plus the whole closed enum, with today's detail lines.
    #[gpui::test]
    fn muse_keeps_the_full_menu(cx: &mut gpui::TestAppContext) {
        use crate::overlays::{EffortOptions, effort_row_id};
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let view = lane_view(vc, "muse", "s-muse-effort");
        vc.update(|_, cx| {
            view.update(cx, |view, cx| {
                let EffortOptions::Available(options) = view.rt(cx).effort_options() else {
                    panic!("the muse lane always offers effort");
                };
                let ids: Vec<String> = options.iter().map(|o| effort_row_id(o.effort)).collect();
                assert_eq!(
                    ids,
                    [
                        "default", "None", "Minimal", "Low", "Medium", "High", "Xhigh", "Max",
                        "Ultra"
                    ]
                );
                let ultra = options.iter().find(|o| effort_row_id(o.effort) == "Ultra").expect("ultra");
                assert_eq!(ultra.detail, "The largest budget MSP accepts.");
            });
        });
    }

    /// muse 1.4.9: a row naming its tiers narrows the menu to them, with
    /// the host's own text and the row's default as what Default means; a
    /// tier the closed enum cannot spell is skipped; a row naming none
    /// (an older host) keeps the full menu; and the list follows the model.
    #[gpui::test]
    fn muse_effort_list_follows_the_rows_own_tiers(cx: &mut gpui::TestAppContext) {
        use crate::overlays::{EffortOptions, effort_row_id};
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let view = lane_view(vc, "muse", "s-muse-tiers");
        vc.update(|_, cx| {
            view.update(cx, |view, cx| {
                view.runtime().as_mut(cx).models = vec![
                    ModelCatalogEntry {
                        display_label: "Tiered".into(),
                        is_active: true,
                        model_id: "tiered".into(),
                        provider_id: "meta".into(),
                        default_reasoning_effort: Some("medium".into()),
                        efforts: ["low", "medium", "hyper", "high"].map(str::to_owned).to_vec(),
                        effort_notes: vec![("low".into(), "Quick answers".into())],
                        ..Default::default()
                    },
                    ModelCatalogEntry {
                        display_label: "Old host".into(),
                        model_id: "untiered".into(),
                        provider_id: "meta".into(),
                        ..Default::default()
                    },
                ];
            });
            view.update(cx, |view, cx| {
                let EffortOptions::Available(options) = view.rt(cx).effort_options() else {
                    panic!("the tiered row offers levels");
                };
                let ids: Vec<String> = options.iter().map(|o| effort_row_id(o.effort)).collect();
                assert_eq!(ids, ["default", "Low", "Medium", "High"], "only the row's own tiers");
                assert_eq!(options[0].detail, "The model's default: Medium.");
                assert_eq!(options[1].detail, "Quick answers");
                assert_eq!(view.rt(cx).effort_levels().len(), 3, "the slider walks the same stops");
            });
        });
    }

    /// P3, unavailable catalog: the chip's menu explains itself in the
    /// typed-reason row — never a dead click, never a silent empty menu.
    #[gpui::test]
    fn an_unanswered_catalog_explains_itself(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let view = lane_view(vc, "codex", "s-nolane");
        vc.update(|window, cx| {
            // Opening the chip cannot list: no live lane, so a reason.
            view.update(cx, |view, cx| view.toggle_picker(MenuKind::Model, cx));
            view.update(cx, |view, cx| {
                assert!(view.rt(cx).models.is_empty());
                assert!(
                    view.rt(cx).models_error.as_ref().is_some_and(|reason| !reason.is_empty()),
                    "the chip says why"
                );
            });
            // The menu still counts one row — the reason — and Enter on it
            // restates the reason and closes, rather than going dead.
            let rows = view.read(cx).menu_rows(cx);
            assert_eq!(rows, 1, "the reason row, never zero rows");
            view.update(cx, |view, cx| view.confirm_menu(window, cx));
            view.update(cx, |view, cx| {
                assert!(view.overlays.read(cx).menu().is_none(), "the row acted and closed");
            });
        });
    }

    /// P6: `setprovider:<id>` is the provider picker's menu row as a
    /// A disabled provider leaves the composer menu: the filtered rows
    /// name only the enabled providers (plus the session's own lane,
    /// which always stays so it can describe itself). Pure rows, no
    /// window.
    #[test]
    fn disabled_providers_leave_the_composer_menu() {
        let rows = SessionRuntime::provider_rows_for(
            ProviderId::Muse,
            false,
            &[ProviderId::Muse, ProviderId::Codex],
        );
        assert!(
            rows.iter().all(|row| !row.id.contains("claude-code")),
            "claude-code left the menu: {:?}",
            rows.iter().map(|row| &row.id).collect::<Vec<_>>()
        );
        assert!(rows.iter().any(|row| row.id == "codex"));
        // The session's own lane stays even switched off mid-run.
        let rows =
            SessionRuntime::provider_rows_for(ProviderId::ClaudeCode, false, &[ProviderId::Muse]);
        assert!(rows.iter().any(|row| row.id == "claude-code"));
    }

    /// docs/82 8.7 (docs/81 F A5.3): one provider order everywhere. The
    /// registry's order is Claude Code, Codex, Muse, and every list of
    /// providers reads it — the first-run Connect rows and its "New
    /// sessions start in" picker (Settings › Providers draws the same
    /// picker), Settings › Providers' rows and cards (the live statuses),
    /// the composer's provider menu (also "Continue in…" on a started
    /// session, and the new-session choice), the account menu's usage bars,
    /// and the default when nothing is picked. A surface that kept an
    /// order of its own fails here.
    #[test]
    fn one_provider_order_on_every_surface() {
        use crate::provider_status::{Advisory, Auth, Installed, ProviderStatus};
        let one = ProviderId::all();
        assert_eq!(&one[..3], &[ProviderId::ClaudeCode, ProviderId::Codex, ProviderId::Muse], "the one order");
        assert_eq!(ProviderId::first(), ProviderId::ClaudeCode);
        // Statuses handed in back to front: no surface may take their order.
        let connected = |id: ProviderId| ProviderStatus {
            provider: id,
            installed: Installed::yes("1.0", "/bin/x"),
            auth: Auth::SignedIn { email: Some("a@x.com".into()), plan: None, method: None, source: None },
            enabled: true,
            advisory: Advisory::None,
            checked_at: Some(1),
            usage: None,
        };
        let statuses: Vec<ProviderStatus> = one.iter().rev().copied().map(connected).collect();
        let keys = |ids: Vec<ProviderId>| ids.into_iter().map(ProviderId::as_str).collect::<Vec<_>>();
        let want = keys(one.clone());
        // Connect rows and the default picker's choices.
        let rows = crate::connect::build_rows(&statuses, &crate::connect::CodexLogin::Idle);
        assert_eq!(rows.iter().map(|row| row.id.to_string()).collect::<Vec<_>>(), want, "connect rows");
        assert_eq!(keys(crate::connect::connected_choices(&statuses)), want, "new sessions start in");
        // Settings › Providers: rows and cards draw the live statuses.
        let live: Vec<ProviderId> = crate::provider_status::live_statuses().iter().map(|s| s.provider).collect();
        assert_eq!(keys(live), want, "settings rows and cards");
        // The composer's provider menu / Continue in… / the new-session choice.
        let menu_ids: Vec<ProviderId> = one.iter().rev().copied().collect();
        for has_turns in [false, true] {
            let menu = SessionRuntime::provider_rows_for(ProviderId::Muse, has_turns, &menu_ids);
            assert_eq!(menu.iter().map(|row| row.id.clone()).collect::<Vec<_>>(), want, "composer menu");
        }
        assert_eq!(keys(crate::settings_providers::visible_provider_ids(&statuses)), want, "enabled for menus");
        // The account menu's usage bars.
        let bars: Vec<ProviderId> = crate::account_usage::usage_rows(&statuses, None, 0)
            .iter()
            .filter_map(|row| crate::providers::provider_from_icon(row.provider))
            .collect();
        assert_eq!(keys(bars), want, "usage bars");
        // Nothing picked, everything connected: the first in the one order.
        assert_eq!(crate::settings_providers::default_new_provider(&statuses), Some(ProviderId::first()));
    }

    /// verb — the same `pick_provider` the click and Enter paths call.
    /// A fresh session emits the swap; a session with turns keeps its
    /// lane (the verb still routes through the menu, so a new session
    /// starts on the pick) and fails loudly saying so; an unknown id
    /// fails loudly and changes nothing. No child spawns anywhere:
    /// the pick and the failure accounting are what this drives,
    /// offline throughout.
    #[gpui::test]
    fn setprovider_verbs_route_through_the_menu_path(cx: &mut gpui::TestAppContext) {
        use std::cell::RefCell;
        use std::rc::Rc;
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let view = lane_view(vc, "muse", "s-setprovider");
        // The picks the verb asks for, as the application would see
        // them. gpui activates the listener on defer, so subscribe in
        // one update and emit in the next.
        let swaps: Rc<RefCell<Vec<ProviderId>>> = Rc::default();
        let new_on: Rc<RefCell<Vec<ProviderId>>> = Rc::default();
        let sub = vc.update(|_, cx| {
            let (swaps, new_on) = (swaps.clone(), new_on.clone());
            cx.subscribe(&view, move |_, event: &SessionEvent, _| match event {
                SessionEvent::SwitchProvider { provider } => swaps.borrow_mut().push(*provider),
                SessionEvent::HandoffRequested { provider, .. } => new_on.borrow_mut().push(*provider),
                _ => {}
            })
        });
        // A fresh session on Muse moves to Claude Code.
        vc.update(|window, cx| {
            view.update(cx, |view, cx| {
                crate::steps::session_step(view, "setprovider:claude-code", window, cx)
            })
        })
        .expect("a fresh session swaps lanes through the application");
        vc.update(|_, cx| {
            assert_eq!(*swaps.borrow(), [ProviderId::ClaudeCode]);
            assert!(new_on.borrow().is_empty(), "no new-session detour on a fresh session");
            assert_eq!(view.read(cx).rt(cx).provider_kind(), ProviderId::Muse, "the view never swaps lanes live");
        });
        // Picking the session's own lane is a no-op success, like its
        // menu row — a setter, not a toggle — and an unknown id fails
        // loudly instead of falling back to Muse for a typo.
        let (same, unknown) = vc.update(|window, cx| {
            view.update(cx, |view, cx| {
                (
                    crate::steps::session_step(view, "setprovider:muse", window, cx),
                    crate::steps::session_step(view, "setprovider:not-a-lane", window, cx),
                )
            })
        });
        same.expect("picking the session's own lane is a no-op success");
        let reason = unknown.expect_err("an unknown provider id is a failure, not a silent no-op");
        assert!(reason.contains("not-a-lane"), "the failure names the id: {reason}");
        vc.update(|_, cx| {
            assert_eq!(swaps.borrow().len(), 1, "the unknown id emitted nothing");
            assert!(new_on.borrow().is_empty());
            assert_eq!(view.read(cx).rt(cx).provider_kind(), ProviderId::Muse);
        });
        // A session with turns keeps its lane: the verb behaves exactly
        // as the menu does (a new session starts on the pick) and says
        // so as a failure rather than reading as an in-place swap.
        vc.update(|_, cx| {
            view.update(cx, |view, cx| {
                view.runtime().clone().update(cx, |rt, _| rt.append_client_block("t-seed",
                    Block::Text { text: "earlier work".into(), streaming: false },
                ));
            });
            assert!(view.read(cx).rt(cx).has_turns(), "the session has turns in it");
        });
        let detour = vc.update(|window, cx| {
            view.update(cx, |view, cx| {
                crate::steps::session_step(view, "setprovider:codex", window, cx)
            })
        });
        assert_eq!(*new_on.borrow(), [ProviderId::Codex], "the menu's new-session path, verbatim");
        let reason = detour.expect_err("the detour is a failure, never a silent non-swap");
        assert!(reason.contains("new session"), "the failure says a new session started: {reason}");
        vc.update(|_, cx| {
            assert_eq!(view.read(cx).rt(cx).provider_kind(), ProviderId::Muse, "the live session never changes lanes");
        });
        // `seteffort:` rides the same shape: a known level applies
        // through the menu's own pick, an unknown spelling fails loudly.
        let (known, unknown) = vc.update(|window, cx| {
            view.update(cx, |view, cx| {
                (
                    crate::steps::session_step(view, "seteffort:high", window, cx),
                    crate::steps::session_step(view, "seteffort:sideways", window, cx),
                )
            })
        });
        known.expect("a known effort level applies");
        let reason = unknown.expect_err("an unknown effort level is a failure");
        assert!(reason.contains("sideways"), "the failure names the spelling: {reason}");
        vc.update(|_, cx| {
            assert_eq!(view.read(cx).rt(cx).effort, Some(aui_protocol::ReasoningEffort::High), "the unknown spelling changed nothing");
        });
        drop(sub);
    }

    /// The case that stranded a session for twelve hours: Stop is the only
    /// way out of a turn the window thinks is running, and the provider
    /// answers that there is nothing to stop — by its typed hint, or (Codex)
    /// in words.
    #[test]
    fn a_turn_over_refusal_settles_and_others_report() {
        let refused = |hint| {
            provider::ProviderError::Refused(provider::Refusal {
                hint,
                title: "Muse refused the command".into(),
                reason: "rejected".into(),
                severity: provider::Severity::Banner,
                session_scoped: true,
            })
        };
        assert!(interrupt_provider_found_turn_over(&refused(provider::RefusalHint::TurnOver)));
        assert!(!interrupt_provider_found_turn_over(&refused(provider::RefusalHint::None)));
        assert!(interrupt_provider_found_turn_over(&provider::ProviderError::Rejected {
            reason: "no running turn was ever observed; nothing to stop".into(),
        }));
        assert!(!interrupt_provider_found_turn_over(&provider::ProviderError::Unavailable {
            reason: "the agent process exited".into(),
        }));
    }
}
