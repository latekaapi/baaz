//! Session banners, provider approvals, output fetches and turn retries.
//!
//! Part of [`SessionRuntime`] (the model half: what it does to the
//! session) and [`SessionView`] (the drawing half: fields, menus, focus);
//! see [`crate::session`] for what each entity owns and why these are
//! their own files.

use super::*;
use crate::providers::ExternalApproval;

impl SessionView {
    /// Open (or close) the feedback field a choice asks for.
    pub fn toggle_feedback(&mut self, approval_id: String, choice_id: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        self.feedback_open = choice_id.map(|choice| (approval_id, choice));
        self.feedback.update(cx, |state, cx| state.set_value("", window, cx));
        if let Some((open, _)) = &self.feedback_open {
            window.focus(&self.feedback.focus_handle(cx), cx);
            // The field grows the card by its height and its send row. The
            // newest card sits at the transcript's end, under the floating
            // band: anchor the list at its end, whose tail clears the band
            // and the stack, so the grown card shows whole above them
            // rather than its buttons sliding under the composer.
            if self.newest_pending_approval().is_some_and(|(newest, _)| newest == open) {
                self.list.jump(super::ListJump::Tail);
            }
        }
        cx.notify();
    }

    /// Enter in an open feedback or clarification field; `false` when neither is
    /// open, so the caller can let the key mean what it usually means.
    pub fn confirm_field(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if let Some((approval_id, choice_id)) = self.feedback_open.clone() {
            let text = self.feedback.read(cx).value().to_string();
            let feedback = (!text.trim().is_empty()).then_some(text);
            self.runtime.update(cx, |rt, cx| rt.decide(approval_id, choice_id, feedback, cx));
            // The field is gone with the decision; the keyboard goes back
            // to the composer rather than to a field no longer drawn.
            self.focus_composer(window, cx);
            return true;
        }
        if let Some(block_id) = self.open_clarify(cx) {
            self.send_clarification(&block_id, window, cx);
            return true;
        }
        false
    }

    /// Escape: close an open card field, and say whether it closed one. A
    /// field its card always shows does not close.
    pub fn close_card_field(&mut self, cx: &mut Context<Self>) -> bool {
        let always = self.runtime.read(cx).typed_question();
        let closed = self.feedback_open.take().is_some() || self.clarify_open.take_if(|open| Some(&*open) != always.as_ref()).is_some();
        if closed {
            cx.notify();
        }
        closed
    }
}

impl SessionRuntime {
    // ---------------------------------------------------------- full output

    /// "Show full output" on a truncated tool card: page `item/readOutput` on
    /// a background task (02-app §3 — a page can block) and replace the card's
    /// body on the server's result (D4). A second press while pages are still
    /// arriving does nothing; a failed fetch reports its banner and leaves the
    /// truncated body alone.
    pub fn show_full_output(&mut self, block_id: String, cx: &mut Context<Self>) {
        // A lane reads the whole stored output with one command: the
        // provider pages, decodes and caps it.
        let Some(output) = self.store.side().stored_outputs.get(&block_id).cloned() else { return };
        if matches!(self.full_outputs.get(&block_id), Some(full_output::Fetch::Fetching)) {
            return;
        }
        self.full_outputs.insert(block_id.clone(), full_output::Fetch::Fetching);
        cx.emit(RuntimeEvent::CardsChanged);
        let command = ProviderCommand::ReadStoredOutput {
            session_id: self.session_id.clone(),
            item: block_id.clone(),
            output,
            offset: 0,
            length: None,
        };
        self.provider_send(command, cx, move |this, result, cx| {
            match result {
                Ok(provider::Ack::StoredOutput { content, complete }) => {
                    let lines = full_output::split_output_lines(&content);
                    this.full_outputs.insert(block_id, full_output::Fetch::Ready { lines, capped: !complete });
                }
                Ok(_) => {
                    this.full_outputs.remove(&block_id);
                }
                Err(error) => {
                    this.full_outputs.remove(&block_id);
                    this.report_provider_error(&error, cx);
                }
            }
            cx.emit(RuntimeEvent::CardsChanged);
        });
    }

    // ----------------------------------------------------------------- retry

    /// The provider owns this retry until it clears the plan, even if the
    /// backoff clock has reached zero.
    pub(super) fn provider_retrying(&self) -> bool {
        self.store.side().retry.is_some()
    }

    /// "Retry" on an error card: resend the failed turn's own input.
    ///
    /// The wire never gives a prompt back, so this only works where the app
    /// remembered it — which is every turn it sent itself. A turn that arrived
    /// through a backfill has no text here, and the card hides the button.
    pub fn retry_turn(&mut self, turn_id: String, cx: &mut Context<Self>) {
        // A click can outlive the frame that offered it.
        if self.provider_retrying() {
            return;
        }
        let Some(text) = self.remembered_text(&turn_id) else { return };
        match text.strip_prefix('!') {
            Some(command) => self.run_user_shell(command.to_owned(), cx),
            None => self.submit(text, cx),
        }
    }

    /// What a turn was sent with, if this app sent it.
    ///
    /// A fresh `turn/start`'s `commandId` **equals** its `turnId`, which is what
    /// makes the command-text map a turn-text map for free.
    pub(super) fn remembered_text(&self, turn_id: &str) -> Option<String> {
        self.store.command_text(turn_id).map(str::to_owned)
    }

    /// Which failed turns the retry button may be offered on.
    pub(super) fn retryable_turns(&self) -> HashSet<String> {
        if self.provider_retrying() {
            return HashSet::new();
        }
        self.store.command_ids().map(str::to_owned).collect()
    }

    /// Banner `message` with the retry `action`; with `auto`, press it once
    /// on its own after the backoff unless the banner moved meanwhile — "not
    /// now" deserves one unattended attempt before a person's attention.
    pub(super) fn offer_retry(&mut self, message: &str, action: BannerAction, auto: bool, cx: &mut Context<Self>) {
        self.set_banner(Some(Banner::new(message, Some(action.clone()))), cx);
        if !auto {
            return;
        }
        self.tasks.push(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(RETRY_BACKOFF).await;
            let _ = this.update(cx, |this, cx| {
                // Only if nothing else has happened to the banner since: a
                // person who dismissed it, or a newer error, wins.
                if this.notices.banner_action() == Some(&action) {
                    if matches!(&action, BannerAction::RetryTurn { text, .. } if baaz_core::origin::parse(text).is_none()) {
                        if this.recall.retry_view.as_ref().and_then(gpui::WeakEntity::upgrade).is_some() {
                            cx.emit(RuntimeEvent::RetryDraft { automatic: true });
                        } else if let BannerAction::RetryTurn { text, chips } = &action {
                            let unchanged = matches!(&this.recall.pending_prompt, Some(RestoredPrompt::Refused(words)) if words == text)
                                && *chips == draft_chip_ids(&this.attachments.images, &this.attachments.files, &this.attachments.quotes);
                            if unchanged && !this.handoff.is_input_locked() && !this.attachments_pending() {
                                this.recall.pending_prompt.take();
                                this.dismiss_banner(cx);
                                this.submit(text.clone(), cx);
                                cx.emit(SessionEvent::DraftChanged);
                            }
                        }
                    } else {
                        this.run_banner_action(cx);
                    }
                }
            });
        }));
    }

    /// Press the banner's action.
    pub fn run_banner_action(&mut self, cx: &mut Context<Self>) {
        if let Some(BannerAction::RetryTurn { text, .. }) = self.notices.banner_action() {
            if baaz_core::origin::parse(text).is_none() {
                cx.emit(RuntimeEvent::RetryDraft { automatic: false });
                return;
            }
        }
        let action = self.notices.banner_action().cloned();
        if !matches!(&action, Some(BannerAction::Locate)) {
            self.set_banner(None, cx);
        }
        match action {
            Some(BannerAction::RetryTurn { text, .. }) => self.submit(text, cx),
            Some(BannerAction::RetryShell(command)) => self.run_user_shell(command, cx),
            Some(BannerAction::OpenProviders) => cx.emit(SessionEvent::OpenProviders),
            Some(BannerAction::RetryNow) => self.retry_lost_child(cx),
            // The banner stays until the folder is found: the picker may be
            // cancelled, and sends stay held meanwhile.
            Some(BannerAction::Locate) => {
                self.set_banner(Some(Banner::new(crate::session::FOLDER_MISSING_TEXT, Some(BannerAction::Locate))), cx);
                cx.emit(SessionEvent::LocateFolder);
            }
            Some(BannerAction::SharedFolder { worktree: true }) => cx.emit(SessionEvent::RunInWorktree),
            Some(BannerAction::AddToAgentsMd { note, repo }) => {
                if let Err(error) = Self::add_note_to_agents_md(&note, &repo) {
                    self.set_banner(Some(Banner::plain(format!("Could not add the note to AGENTS.md. {error}"))), cx);
                }
            }
            Some(BannerAction::RevealDownload(path)) => {
                // The Browse downloads popover's reveal (`open -R`); a file
                // that moved since says so instead of revealing nothing.
                if path.exists() {
                    #[cfg(not(test))]
                    let _ = crate::system_open::open_detached([std::ffi::OsStr::new("-R"), std::ffi::OsStr::new("--"), path.as_os_str()]);
                } else {
                    self.set_banner(Some(Banner::plain("That download was moved or deleted.")), cx);
                }
            }
            Some(BannerAction::SharedFolder { worktree: false }) | Some(BannerAction::Landed) | None => {}
        }
    }

    #[cfg(feature = "probe")]
    #[cfg(test)]
    /// The banner's action, for the window's tests.
    pub(crate) fn banner_action_for_test(&self) -> Option<BannerAction> {
        self.notices.banner_action().cloned()
    }

    /// Whether the shared-folder warning is the banner up now.
    pub(crate) fn shows_shared_folder(&self) -> bool {
        matches!(self.notices.banner_action(), Some(BannerAction::SharedFolder { .. }))
    }

    /// Take the banner down without running its action (a banner's
    /// secondary Dismiss).
    pub fn dismiss_banner(&mut self, cx: &mut Context<Self>) {
        self.set_banner(None, cx);
    }

    /// The shared-folder warning, once per session: `false`
    /// when this session already showed it. `worktree` offers "Run in a
    /// worktree". It is a fact, not an error: a banner already up (an
    /// error the person has not read) is left alone.
    pub(crate) fn warn_shared_folder(&mut self, worktree: bool, cx: &mut Context<Self>) -> bool {
        if self.notices.shared_folder_warned || self.notices.banner_text().is_some() {
            return false;
        }
        self.notices.shared_folder_warned = true;
        self.set_banner(Some(Banner::new(crate::session::SHARED_FOLDER_TEXT, Some(BannerAction::SharedFolder { worktree }))), cx);
        true
    }

    /// docs/90 5.8: the session's folder is gone — the quiet banner with
    /// Locate…, holding sends ([`Self::folder_hold`]). A banner already up
    /// is replaced: nothing sent from here would work.
    pub(crate) fn show_folder_missing(&mut self, cx: &mut Context<Self>) {
        if self.notices.banner_action() != Some(&BannerAction::Locate) {
            self.set_banner(Some(Banner::new(crate::session::FOLDER_MISSING_TEXT, Some(BannerAction::Locate))), cx);
        }
    }

    /// docs/90 5.8: the session's worktree was removed after
    /// landing; it now belongs to the project folder. Said once, quietly.
    pub(crate) fn show_landed(&mut self, cx: &mut Context<Self>) {
        self.folder.folder_seen.landed = true;
        self.set_banner(Some(Banner::new(crate::session::LANDED_TEXT, Some(BannerAction::Landed))), cx);
    }

    /// docs/90 5.10: the session's folder, there at an earlier
    /// look, is gone and Baaz has not said so yet (no Locate banner, not
    /// re-homed after a landing). A stat, cheap enough for a send.
    pub(super) fn folder_newly_gone(&mut self) -> bool {
        if self.workspace.is_empty() {
            return false;
        }
        if std::path::Path::new(&self.workspace).is_dir() {
            self.folder.folder_seen.present = true;
            return false;
        }
        self.folder.folder_seen.present && !self.folder.folder_seen.landed && self.notices.banner_action() != Some(&BannerAction::Locate)
    }

    /// docs/90 5.10: the folder was found gone at a send or at a
    /// failed turn: the missing-folder banner goes up at once (replacing a
    /// crash banner: nothing crashed, and Retry cannot work), and the
    /// window is asked to look ([`SessionEvent::FolderGone`]), which marks
    /// the session missing — or landed, which takes the hold down.
    pub(super) fn note_folder_gone(&mut self, cx: &mut Context<Self>) {
        crate::baaz_log!("session {}: its folder {} is gone", self.session_id, self.workspace);
        self.show_folder_missing(cx);
        cx.emit(crate::session::SessionEvent::FolderGone);
    }

    /// docs/90 5.8: the folder is back (found again, or located): the
    /// missing-folder banner goes. `false` when it was not up.
    pub(crate) fn clear_folder_missing(&mut self, cx: &mut Context<Self>) -> bool {
        if self.notices.banner_action() != Some(&BannerAction::Locate) {
            return false;
        }
        self.dismiss_banner(cx);
        true
    }

    #[cfg(test)]
    /// The banner's words and action and the words handed back to the
    /// composer, for the window's tests (docs/90 5.8).
    pub(crate) fn banner_for_test(&self) -> (Option<String>, Option<BannerAction>, Option<String>) {
        (self.notices.banner_text().map(str::to_owned), self.notices.banner_action().cloned(), self.recall.pending_prompt.as_deref().map(str::to_owned))
    }

    /// docs/90 5.8: whether a send is held because the session's folder is
    /// gone (checked here before each send, 5.10). The words go back to the
    /// composer and the banner stays.
    pub(super) fn folder_hold(&mut self, text: String, cx: &mut Context<Self>) -> Option<String> {
        // docs/90 5.10: looked at before each send, so the first
        // send after a deletion is held too.
        if self.folder_newly_gone() {
            self.note_folder_gone(cx);
        }
        if self.notices.banner_action() != Some(&BannerAction::Locate) {
            return Some(text);
        }
        self.restore_prompt(text, cx);
        cx.emit(RuntimeEvent::Changed);
        None
    }

    /// the suggestion's yes — the note, under its title, at
    /// the end of the repo's `AGENTS.md` (made when missing). A normal
    /// visible edit; Baaz never commits it.
    fn add_note_to_agents_md(note: &std::path::Path, repo: &std::path::Path) -> std::io::Result<()> {
        use std::io::Write as _;
        let file = note.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let text = std::fs::read_to_string(note)?;
        let parsed = baaz_core::memory::parse(&text, &file);
        let title = note
            .parent()
            .and_then(|dir| baaz_core::memory::list(dir).into_iter().find(|(_, listed, _)| *listed == file).map(|(title, _, _)| title))
            .unwrap_or(parsed.title);
        let section = baaz_core::memory_lint::agents_md_section(&title, &parsed.body);
        std::fs::OpenOptions::new().create(true).append(true).open(repo.join("AGENTS.md"))?
            .write_all(section.as_bytes())
    }

    /// ask once, in one line, to add a well-used note to
    /// `AGENTS.md`.
    /// docs/90 8.9: a download in this session's Page ended — the
    /// row over the composer says where it landed (Show in Finder) or why
    /// nothing did. A banner that holds the session (a lost child, a
    /// missing folder) stays: the agent still hears of it
    /// ([`crate::download_notes`]).
    pub(crate) fn show_download(&mut self, download: &aui_webview::DownloadState, cx: &mut Context<Self>) {
        if matches!(self.notices.banner_action(), Some(BannerAction::RetryNow) | Some(BannerAction::Locate)) {
            return;
        }
        let action = (download.state == aui_webview::DownloadStatus::Complete).then(|| BannerAction::RevealDownload(std::path::PathBuf::from(&download.path)));
        self.set_banner(Some(Banner::new(crate::download_notes::row_text(download), action)), cx);
    }

    pub(crate) fn suggest_agents_md(&mut self, title: &str, note: std::path::PathBuf, repo: std::path::PathBuf, cx: &mut Context<Self>) {
        let message = format!("\u{201C}{title}\u{201D} has helped five sessions. Add it to AGENTS.md?");
        self.set_banner(Some(Banner::new(message, Some(BannerAction::AddToAgentsMd { note, repo }))), cx);
    }

    /// Say something about the mode in the banner (docs/90 11.5): a fact the
    /// person did not do wrong, so it wears the quiet banner, and a later
    /// mode pick takes it down, since the person answered it.
    pub(super) fn show_mode_notice(&mut self, notice: ModeNotice, message: &str, cx: &mut Context<Self>) {
        self.set_banner(Some(Banner::mode(message, notice)), cx);
    }

    /// Take down the mode notice, if that is what shows.
    pub(super) fn dismiss_mode_notice(&mut self, cx: &mut Context<Self>) {
        if self.notices.mode_notice().is_some() {
            self.dismiss_banner(cx);
        }
    }

    /// A send answers the banner, except a mode notice that still holds: why
    /// a model left Auto stays until the person dismisses it or picks again
    /// (it went with the next message, seconds after the pick), and
    /// "from the next turn" while the turn it speaks of runs on.
    pub(super) fn clear_banner_on_send(&mut self, cx: &mut Context<Self>) {
        let holds = match self.notices.mode_notice() {
            Some(ModeNotice::LeftAuto) => true,
            Some(ModeNotice::NextTurn) => self.turn.turn_running(),
            None => false,
        };
        if !holds && self.notices.banner_text().is_some() {
            self.set_banner(None, cx);
        }
    }

    /// A session opened on a disabled provider: readable, but no child
    /// starts — the quiet banner with the way back instead.
    pub fn show_disabled_notice(&mut self, provider: ProviderId, cx: &mut Context<Self>) {
        self.set_banner(Some(Banner::new(
            crate::settings_providers::disabled_banner(provider),
            Some(BannerAction::OpenProviders),
        )), cx);
    }
}

impl SessionRuntime {
    /// Park the provider's request as soon as its tap arrives, even if
    /// the transcript has yet to receive the corresponding inline card.
    pub fn inject_external_approval(&mut self, approval: ExternalApproval, cx: &mut Context<Self>) {
        self.asks.external_approvals.inject(approval);
        cx.emit(RuntimeEvent::ApprovalRequested);
        // docs/90 1.6: a tap with no card yet still moves the row and, for a
        // worker, its lead's Workers row.
        cx.emit(super::SessionEvent::ProviderApprovalsChanged { session_id: self.session_id.clone() });
    }

    /// Send the choice and feedback from an inline card or a parked request.
    /// The provider settles the card. A tap supplies its current stage token
    /// and remembers the press until resolution or refusal.
    pub(crate) fn decide(
        &mut self,
        approval_id: String,
        choice_id: String,
        feedback: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if self.decide_own(&approval_id, &choice_id, cx) {
            return;
        }
        let arrival = self.asks.external_approvals.arrival(&approval_id);
        // An unattached lane cannot send the choice. Keep the tap retryable.
        let stage_token = if arrival.is_some() && self.lane_attached() {
            let Some(tap) = self.asks.external_approvals.mark_sent(&approval_id, &choice_id) else {
                return;
            };
            tap.stage_token.clone()
        } else {
            None
        };
        self.note_terminal_answer(&approval_id, &choice_id);
        // Close feedback on dispatch so the next Enter returns to the composer.
        cx.emit(RuntimeEvent::ApprovalDecided(approval_id.clone()));
        let command = ProviderCommand::DecideApproval {
            request_id: uuid::Uuid::new_v4().to_string(),
            session_id: self.session_id.clone(),
            approval: approval_id.clone(),
            choice: choice_id,
            stage_token,
            feedback,
        };
        self.provider_send(command, cx, move |this, result, cx| {
            let Err(error) = result else { return };
            // A delayed refusal belongs to the request that sent the choice.
            if this.asks.external_approvals.arrival(&approval_id) != arrival {
                return;
            }
            if error.is_unknown_approval() {
                this.drop_gone_approval(&approval_id, cx);
                return;
            }
            if arrival.is_some() {
                this.asks.external_approvals.repark(&approval_id);
                cx.notify();
            }
            match error.hint() {
                provider::RefusalHint::AlreadySettled | provider::RefusalHint::StaleChoice => {
                    crate::baaz_log!("provider approval {approval_id}: lost the race ({error}); the card follows the provider");
                }
                provider::RefusalHint::InvalidChoice => {
                    this.set_banner(Some(Banner::plain("That choice is no longer offered for this command.")), cx);
                }
                provider::RefusalHint::ItemGone => {
                    let agent = this.provider_kind().label();
                    this.set_banner(Some(Banner::plain(format!("{agent} no longer knows about that approval."))), cx);
                }
                _ => this.report_provider_error(&error, cx),
            }
        });
    }
}

impl SessionView {
    /// Close the feedback field when it belongs to `approval_id`: the
    /// decision it was opened for is on its way.
    pub(super) fn close_feedback_for(&mut self, approval_id: &str) {
        if self.feedback_open.as_ref().is_some_and(|(open, _)| open == approval_id) {
            self.feedback_open = None;
        }
    }
}

impl SessionRuntime {
    /// The provider answered a decision with "unknown approval": no pending
    /// request carries that id there any more (answered already, expired,
    /// or its child is gone), so no notification will ever settle it. It
    /// leaves here too — the parked tap, a field open on it, and the
    /// inline card, which settles the way muse's `approvalNotFound` does:
    /// `Cancelled` ("Not run — `<Provider>` withdrew it"), never `Denied`,
    /// which would tell the person they refused it — so it can never hold
    /// a key again.
    pub(super) fn drop_gone_approval(&mut self, approval_id: &str, cx: &mut Context<Self>) {
        crate::baaz_log!("provider approval {approval_id}: the provider holds nothing under that id; dropping the card");
        self.withdraw_approval(approval_id, cx);
    }

    /// docs/90 1.5 (F-073b): the running turn ended — finished, stopped or
    /// removed — so nothing it parked can still be answered: every tap
    /// leaves, and a card still pending says the provider withdrew it. A
    /// later plain wait then reads Working, not "Waiting for approval…", and
    /// no longer counts as Needs you. What a background sub-agent asked
    /// stays: it still waits for the answer.
    pub(crate) fn withdraw_turn_taps(&mut self, cx: &mut Context<Self>) {
        for id in self.asks.external_approvals.ids_of_turn() {
            crate::baaz_log!("provider approval {id}: its turn ended unanswered; withdrawing it");
            self.withdraw_approval(&id, cx);
        }
        // docs/90 6.9: a question tap is the turn's too. Kept past
        // its turn, it stood the row on "Needs you" after the answer, for
        // good.
        if self.asks.external_questions.clear() {
            cx.emit(super::SessionEvent::ProviderApprovalsChanged { session_id: self.session_id.clone() });
        }
    }

    /// docs/90 5.5 (P2-11, residue): this worker's task was stopped
    /// (the person's Stop or `task_stop`), so nothing it parked waits for
    /// the person any more: every tap leaves at once — not when the
    /// provider's turn end arrives, which a released worker never hears —
    /// and its lead's Workers row and its own row stop reading Needs you.
    /// How many there were.
    pub(crate) fn withdraw_taps_of_stopped_task(&mut self, cx: &mut Context<Self>) -> usize {
        let ids = self.asks.external_approvals.ids();
        for id in &ids {
            crate::baaz_log!("provider approval {id}: its task was stopped; withdrawing it");
            self.withdraw_approval_as(id, "Not needed: the task was stopped.".to_owned(), cx);
        }
        // docs/90 6.9: its question taps too.
        if self.asks.external_questions.clear() {
            cx.emit(super::SessionEvent::ProviderApprovalsChanged { session_id: self.session_id.clone() });
        }
        ids.len()
    }

    /// Take `approval_id` off the surface: the tap goes, and its card, if
    /// still pending, settles as withdrawn — `Cancelled`, never `Denied`.
    fn withdraw_approval(&mut self, approval_id: &str, cx: &mut Context<Self>) {
        let reason = format!("{} withdrew it", self.provider_kind().label());
        self.withdraw_approval_as(approval_id, reason, cx);
    }

    /// [`Self::withdraw_approval`], its card settled with `reason`.
    fn withdraw_approval_as(&mut self, approval_id: &str, reason: String, cx: &mut Context<Self>) {
        use aui_protocol::{ApprovalState, Block, Delta};
        self.asks.external_approvals.resolve(approval_id);
        self.asks.drop_own(approval_id);
        cx.emit(RuntimeEvent::ApprovalDecided(approval_id.to_owned()));
        let pending = self.store.session().and_then(|session| {
            session.turns.iter().find_map(|turn| {
                let index = turn.blocks().iter().position(|block| {
                    matches!(block, Block::Approval { id, state: ApprovalState::Pending, .. } if id == approval_id)
                })?;
                Some((turn.id().to_owned(), index, turn.blocks()[index].clone()))
            })
        });
        if let Some((turn_id, block_index, mut block)) = pending {
            if let Block::Approval { state, .. } = &mut block {
                *state = ApprovalState::Cancelled { reason: Some(reason) };
            }
            let landed = self.store.apply_deltas(vec![Delta::BlockUpdated { turn_id, block_index, block }]);
            self.announce_landed(&landed, cx);
        }
        cx.emit(super::SessionEvent::ProviderApprovalsChanged { session_id: self.session_id.clone() });
    }

    /// Settle an external approval from the server's notification: the
    /// only thing that ever moves the card after the press. Returns
    /// whether anything was waiting under that id.
    ///
    /// The provider lane calls this when a landed delta settles the
    /// approval block, and tests call it to stand in for that delta.
    pub fn resolve_external_approval(&mut self, approval_id: &str, cx: &mut Context<Self>) -> bool {
        let settled = self.asks.external_approvals.resolve(approval_id);
        if settled {
            cx.emit(RuntimeEvent::EntriesAppended);
        }
        settled
    }
}

impl SessionView {
    /// The newest approval still awaiting a decision, and its current choices.
    ///
    /// The render cache keeps the newest inline card in transcript order
    /// with the choices the person sees, including choices that take feedback.
    /// [`Self::refresh_render_cache`] fills it, and every fold change sets
    /// `follow`, so the cache is refreshed before the frame that could show a
    /// new card and before any keystroke that frame's reader could send.
    pub(super) fn newest_pending_approval(
        &self,
    ) -> Option<&(String, Vec<aui_protocol::ApprovalChoice>)> {
        self.list.cached_pending_approval.as_ref()
    }
}

impl SessionRuntime {
    /// The newest question still awaiting an answer, and its option labels.
    pub(super) fn newest_pending_question(&self) -> Option<(String, Vec<String>)> {
        let session = self.session()?;
        session.turns.iter().rev().flat_map(|turn| turn.blocks().iter().rev()).find_map(|block| match block {
            Block::Question { id, options, answer: None, .. } => {
                Some((id.clone(), options.iter().map(|o| o.label.clone()).collect()))
            }
            _ => None,
        })
    }

    /// F10. The transcript's own first user prompt, as a title: a session is
    /// named after what the person said, never after a command the agent
    /// ran. The newest submission is not the question — the earliest is —
    /// so this reads the fold's map oldest-first where `first_prompt_text`
    /// reads it newest-first for the local row.
    ///
    /// The fold is already in memory, so this costs nothing at all — and it
    /// reaches the case `session/read` cannot, because the history of a session
    /// nobody has loaded is not served.
    pub fn first_user_title(&self) -> Option<String> {
        let session = self.session()?;
        let mut submissions: Vec<&str> = Vec::new();
        submissions.extend(self.store.command_ids().filter_map(|id| self.store.command_text(id)));
        crate::sessions::first_user_title(&submissions, &session.turns)
    }

    /// F10. The first shell command in this session's transcript, as a title.
    ///
    /// Only the fallback for a session with no user text at all (a
    /// shell-only session): [`Self::first_user_title`] answers first.
    ///
    /// The fold is already in memory, so this costs nothing at all — and it
    /// reaches the case `session/read` cannot, because the history of a session
    /// nobody has loaded is not served.
    pub fn first_shell_title(&self) -> Option<String> {
        let session = self.session()?;
        session
            .turns
            .iter()
            .flat_map(|turn| turn.blocks().iter())
            .find_map(|block| match block {
                Block::ToolCall { kind: aui_protocol::ToolKind::Shell, target, .. } => {
                    crate::sessions::shell_title(target)
                }
                _ => None,
            })
    }

}

impl SessionView {
    /// Press the `n`-th choice (from 1) of the newest pending approval —
    /// the digits on the card, and the `choose:<n>` step. With no inline card
    /// pending, the same digits answer the most recently arrived pending tap,
    /// in the order of the options the provider supplied; with neither, they
    /// pick the newest pending question's option (A-040). A choice
    /// that takes feedback opens its field on the first press (the second
    /// sends). Fails with nothing pending or a number past the card's
    /// choices.
    pub(crate) fn choose(&mut self, n: usize, window: &mut Window, cx: &mut Context<Self>) -> Result<(), String> {
        if n == 0 {
            return Err("choices are numbered from 1".into());
        }
        if let Some((approval_id, choices)) = self.newest_pending_approval() {
            let choice = choices
                .get(n - 1)
                .ok_or_else(|| format!("the pending approval has {} choices, not {n}", choices.len()))?;
            let (approval_id, choice) = (approval_id.clone(), choice.clone());
            if choice.accepts_feedback && self.feedback_open.is_none() {
                // The same two-press dance a person does: the first press
                // opens the field, `feedback:` fills it, the second sends.
                self.toggle_feedback(approval_id, Some(choice.id.clone()), window, cx);
                return Ok(());
            }
            let feedback = self.feedback_open.is_some().then(|| self.feedback.read(cx).value().to_string());
            self.runtime.update(cx, |rt, cx| rt.decide(approval_id, choice.id.clone(), feedback, cx));
            return Ok(());
        }
        let pending = self.runtime.read(cx).asks.external_approvals.pending();
        let Some(tap) = pending.last() else {
            // A-040: a question's options wear the same digit badges; the
            // digit picks as a click on the option does.
            let (block_id, labels) = self.runtime.read(cx).newest_pending_question().ok_or("no approval or question is pending")?;
            if n > labels.len() {
                return Err(format!("the pending question has {} options, not {n}", labels.len()));
            }
            self.select_option(block_id, n - 1, window, cx);
            return Ok(());
        };
        let option = tap.options.get(n - 1)
            .ok_or_else(|| format!("the pending approval has {} choices, not {n}", tap.options.len()))?;
        let (id, choice) = (tap.id.clone(), option.choice.clone());
        self.runtime.update(cx, |rt, cx| rt.decide(id, choice, None, cx));
        Ok(())
    }
}

impl super::runtime_parts::FolderState {
    /// The window looked and the folder is there (at each open and after each
    /// turn): its going is told at the very next send, also when nothing was
    /// sent since the session opened.
    pub(crate) fn note_folder_present(&mut self) {
        self.folder_seen.present = true;
    }
}

impl super::runtime_parts::Notices {
    #[cfg(feature = "probe")]
    #[cfg(test)]
    /// Let the shared-folder warning show again (a test re-raises it).
    pub(crate) fn forget_shared_folder_warning(&mut self) {
        self.shared_folder_warned = false;
    }
}
