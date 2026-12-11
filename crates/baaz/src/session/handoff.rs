//! The handoff card's view half: refusal checks, card writes, the pack
//! submit and the read-only retirement.
//!
//! Part of [`SessionRuntime`](super::SessionRuntime) (the handoff state is
//! the session's: a view over it can be dropped and built again) and
//! [`SessionView`](super::SessionView) (the snapshot it draws); the state
//! machine itself lives in [`crate::handoff`], owned by the application.
//! This file only touches the session's own state, which is why it lives
//! here.

use super::*;
use crate::handoff::{self, HandoffRefusal};

/// The source history drawn above this session and the texts identifying
/// its hidden pack. A branch can supply a divider without carrying a prefix.
#[derive(Default)]
pub(super) struct HandoffDestination {
    origin: Option<crate::handoff::HandoffOrigin>,
    prefix: Vec<Rc<Turn>>,
    divider: Option<Rc<Turn>>,
    pack_full: Option<String>,
    pack_display: Option<String>,
}

impl HandoffDestination {
    fn set_pack(&mut self, full: Option<String>, display: Option<String>) {
        if full.is_some() {
            self.pack_full = full;
        }
        if display.is_some() {
            self.pack_display = display;
        }
    }
}

impl SessionRuntime {
    /// The workspace root this session runs in: what the pack carries and
    /// what the destination opens in.
    pub(crate) fn workspace_path(&self) -> &str {
        &self.workspace
    }

    /// Whether this view is still running a turn the handoff must quiet.
    pub(crate) fn handoff_turn_running(&self) -> bool {
        self.turn.running.is_some()
    }

    /// Why a handoff cannot start here right now: a pending question or
    /// approval, or a running turn this lane cannot interrupt. `None` means
    /// the run may start. Mirrors
    /// [`crate::handoff::HandoffRun::request`]'s own checks, which stay
    /// authoritative — this is the early read for the confirm dialog.
    pub(crate) fn handoff_blockers(&self) -> Option<HandoffRefusal> {
        let (approvals, questions) = self.waiting_on_you().unwrap_or((0, 0));
        if questions > 0 || !self.asks.external_questions.is_empty() {
            return Some(HandoffRefusal::QuestionPending);
        }
        if approvals > 0 {
            return Some(HandoffRefusal::ApprovalPending);
        }
        if self.turn.running.is_some() && self.turn_gate().is_some() {
            return Some(HandoffRefusal::TurnUninterruptible);
        }
        None
    }



    /// Append the run's card to the transcript, in a turn of its own — the
    /// same client-authored write the plan card uses.
    pub(crate) fn append_handoff_card(&mut self, card_id: &str, card: Block, cx: &mut Context<Self>) {
        self.handoff.handoff_card = Some(card.clone());
        self.append_client_block(card_id, card);
        cx.emit(RuntimeEvent::EntriesAppended);
    }

    /// Refresh the card on a transition. A no-op when the card never
    /// landed (a refused request appends nothing).
    pub(crate) fn replace_handoff_card(&mut self, card_id: &str, card: Block, cx: &mut Context<Self>) {
        if self.handoff.handoff_card.is_none() {
            return;
        }
        self.handoff.handoff_card = Some(card.clone());
        let landed = self.replace_client_block(card_id, card);
        self.announce_landed(&landed, cx);
    }

    /// Retire the composer: sends refuse with the read-only notice from
    /// now on, and the sidebar row keeps the destination.
    pub(crate) fn retire_for_handoff(&mut self, to: ProviderId, destination: String, cx: &mut Context<Self>) {
        self.handoff.handed_off_to = Some((to, destination));
        // docs/90 7.3: held messages do not follow a hand-off.
        self.turn.drop_held();
        self.set_banner(self.handoff.handoff_readonly_notice().map(Banner::plain), cx);
    }

    /// Remember the pack's texts when it submits, so the view can hide the
    /// destination's first user turn (the divider stands for it) live and
    /// after a replay, where the bubble shows the summary instead.
    #[cfg(feature = "probe")]
    #[cfg(test)]
    pub(crate) fn note_handoff_pack(&mut self, pack: String, display: String, cx: &mut Context<Self>) {
        self.handoff.handoff_destination.get_or_insert_default().set_pack(Some(pack), Some(display));
        cx.emit(RuntimeEvent::CardsChanged);
    }

    /// Whether the destination already shows the source prefix above its
    /// divider. Landing sets it before the pack submits, so the
    /// acknowledgement never redraws the transcript to add it — the user
    /// perceives only the divider joining turns that were already there.
    pub(crate) fn has_handoff_prefix(&self) -> bool {
        !self.handoff.handoff_prefix().is_empty()
    }






    /// The pack turn's terminal on this destination: when the first user
    /// turn matching the submitted pack is followed by an assistant turn
    /// whose last word is a failure card, that card's reason. The match
    /// takes either pack text — lanes echo the full pack, muse folds the
    /// short display form its wire echoed. Only the pack's own reply
    /// counts: a later turn failing is that turn's business, never the
    /// handoff's. And only a terminal error counts: an error card with
    /// answering text behind it is a recoverable card inside a reply
    /// that otherwise completed, not a failed turn. `None` while the
    /// pack turn is still running or answered cleanly.
    /// The pack turn's outcome once it is terminal: `None` while it is
    /// still running (no reply yet, or this view is still busy), then
    /// `Some(None)` when it answered and `Some(Some(reason))` when it
    /// failed (see [`Self::pack_turn_failed_reason`]).
    pub(crate) fn pack_turn_outcome(&self) -> Option<Option<String>> {
        if self.turn.busy() || !self.pack_turn_has_reply() {
            return None;
        }
        Some(self.pack_turn_failed_reason())
    }

    /// Whether the pack's user turn exists and an assistant turn follows it.
    fn pack_turn_has_reply(&self) -> bool {
        let (Some(full), display) = self.handoff.handoff_pack_texts() else { return false };
        let Some(session) = self.store.session() else { return false };
        let mut turns = session.turns.iter();
        for turn in turns.by_ref() {
            let is_pack = match turn {
                Turn::User { text, .. } => text == full || display.is_some_and(|d| text == d),
                _ => false,
            };
            if is_pack {
                return turns.any(|t| matches!(t, Turn::Assistant { .. }));
            }
        }
        false
    }

    pub(crate) fn pack_turn_failed_reason(&self) -> Option<String> {
        let (full, display) = self.handoff.handoff_pack_texts();
        let full = full?;
        let session = self.store.session()?;
        let mut turns = session.turns.iter();
        for turn in turns.by_ref() {
            let is_pack = match turn {
                Turn::User { text, .. } => text == full || display.is_some_and(|d| text == d),
                _ => false,
            };
            if !is_pack {
                continue;
            }
            // The pack submits once: the first user turn matching it is
            // the pack turn, and its own reply is the first assistant
            // turn behind it.
            for following in turns.by_ref() {
                if let Turn::Assistant { blocks, .. } = following {
                    return pack_reply_failure(blocks);
                }
            }
            return None;
        }
        None
    }

    /// Show the handoff prefix at activation (or on reopen): the source
    /// transcript's turns above the divider, then this session's own turns.
    /// The caller builds the divider text — the activation divider names the
    /// destination model when known, the fallback divider names the previous
    /// session instead.
    pub(crate) fn show_handoff_prefix(
        &mut self,
        origin: handoff::HandoffOrigin,
        prefix: Vec<Turn>,
        divider_text: String,
        pack_full: Option<String>,
        pack_display: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let to = self.provider_kind();
        let divider = crate::handoff_snapshot::divider_turn(
            &format!("handoff-divider-{}", self.session_id),
            origin.from,
            to,
            divider_text,
        );
        let destination = self.handoff.handoff_destination.get_or_insert_default();
        destination.origin = Some(origin);
        destination.prefix = prefix.into_iter().map(Rc::new).collect();
        destination.divider = Some(Rc::new(divider));
        destination.set_pack(pack_full, pack_display);
        cx.emit(RuntimeEvent::EntriesAppended);
        cx.emit(RuntimeEvent::CardsChanged);
    }
}

impl SessionView {
    /// The source transcript as this view shows it: prefix, divider, own
    /// turns with the pack bubble and its acknowledgement hidden — and never
    /// the handoff card, which is still Prepared here and would freeze that
    /// way in the destination's history (the divider stands for the
    /// handoff). What activation snapshots, so a chain's next hop already
    /// carries this hop's divider. The live source view keeps its card; only
    /// these returned turns leave it out.
    pub(crate) fn handoff_snapshot_turns(&mut self, cx: &mut gpui::App) -> Vec<Turn> {
        self.refresh_render_cache(cx);
        let turns: Vec<Turn> = self.list.cached_turns.iter().map(|turn| (**turn).clone()).collect();
        crate::handoff_snapshot::without_handoff_cards(turns)
    }
}

impl SessionRuntime {
    /// Submit the pack as the destination's first turn: the full pack text
    /// goes to the model, the user bubble shows only the short summary.
    /// The ack comes back as [`SessionEvent::HandoffPackAccepted`]
    /// (or [`SessionEvent::HandoffPackFailed`]), never through the generic
    /// turn-accepted paths, so only the pack's own ack can acknowledge the run.
    pub(crate) fn submit_pack(&mut self, pack: String, display: String, cx: &mut Context<Self>) {
        self.submit_pack_on_provider(pack, display, cx);
    }

    /// The provider-lane half of [`Self::submit_pack`]: one `SubmitInput`
    /// with the pack as its text part and the short summary as
    /// `display_text`. No attachments ride a pack — it is text by
    /// construction (see [`crate::handoff`]).
    fn submit_pack_on_provider(&mut self, pack: String, display: String, cx: &mut Context<Self>) {
        self.set_banner(None, cx);
        self.turn.submitting = true;
        let request_id = provider::new_request_id();
        self.remember_command(&request_id, &display);
        // The provider echoes the whole pack; the bubble shows the short
        // summary, including across a restart (kept under the echoed user
        // turn in `baaz.db` for the replayed history).
        self.turn.remember_display_text(pack.clone(), display.clone());
        let command = ProviderCommand::SubmitInput {
            request_id,
            session_id: self.session_id.clone(),
            parts: vec![provider::SubmissionPart::Text(pack)],
            display_text: Some(display),
            effort: crate::projects::effort_string(self.picks.effort),
        };
        let session_id = self.session_id.clone();
        self.provider_send(command, cx, move |this, result, cx| {
            match result {
                Ok(provider::Ack::TurnAccepted { .. }) => {
                    // X1b: busy until the provider speaks, like a typed
                    // send — the ack only admits the pack, so `submitting`
                    // stays true until the first event hands over to
                    // `running` exactly as before. The pack folds no
                    // optimistic bubble, so its echo lands the one user
                    // turn (the short summary) with nothing to duplicate.
                    this.adopt_open_provider_turn(cx);
                    cx.emit(crate::session::SessionEvent::HandoffPackAccepted { session_id });
                }
                Ok(_) => {
                    // No turn carries the pack, so nothing will ever speak:
                    // idle here rather than sticking busy.
                    this.turn.submitting = false;
                    cx.emit(crate::session::SessionEvent::HandoffPackFailed {
                        session_id,
                        reason: "the provider answered the pack with no turn".to_owned(),
                    });
                }
                Err(error) => {
                    // The pack never left: idle, and say why.
                    this.turn.submitting = false;
                    cx.emit(crate::session::SessionEvent::HandoffPackFailed {
                        session_id,
                        reason: error.to_string(),
                    });
                }
            }
            cx.emit(RuntimeEvent::Changed);
        });
        cx.emit(RuntimeEvent::Changed);
    }

    #[cfg(feature = "probe")]
    /// `handoff:<provider>`: the step verb for live runs. The same
    /// [`SessionView::pick_provider`] path the menu uses, forced onto the
    /// handoff row, and headless — the command line already asked, so no
    /// confirm dialog. Fails and changes nothing on an unknown id, on this
    /// session's own provider (a model change, not a handoff), or on a
    /// session with no turns to carry, like `setprovider:`.
    pub(crate) fn step_handoff(&mut self, rest: &str, cx: &mut Context<Self>) -> crate::steps::StepResult {
        let id = rest.trim();
        let picked = ProviderId::all()
            .iter()
            .find(|p| p.as_str() == id)
            .copied()
            .ok_or_else(|| format!("unknown provider `{rest}`; known providers are muse, claude-code, codex"))?;
        if picked == self.provider_kind() {
            return Err(format!("`handoff:{id}` names this session's own provider: a model change, not a handoff"));
        }
        if !self.has_turns() {
            return Err(format!("`handoff:{id}` needs turns to carry: this session has none"));
        }
        cx.emit(SessionEvent::HandoffRequested { provider: picked, headless: true });
        Ok(())
    }
}

/// A pack reply's terminal failure, if it has one: the reason of its
/// last error card, but only when no answering text comes behind it.
/// A reply that ends on an error never reached its model — its turn
/// settled failed. A reply that answers past the error card completed
/// around it: a recoverable card inside a successful reply, never the
/// handoff's failure. Blank text does not count as answering.
fn pack_reply_failure(blocks: &[Block]) -> Option<String> {
    let mut failure: Option<(String, String)> = None;
    for block in blocks {
        match block {
            Block::Error { title, detail, .. } => {
                failure = Some((title.clone(), detail.clone()));
            }
            Block::Text { text, .. } if !text.trim().is_empty() => {
                failure = None;
            }
            _ => {}
        }
    }
    failure.map(|(title, detail)| {
        let reason = detail.trim();
        if reason.is_empty() { title } else { reason.to_owned() }
    })
}

impl super::runtime_parts::HandoffState {
    /// Whether this view is mid-handoff and takes no sends: a card in
    /// Quiescing, Checkpointed or Prepared. Requested just opened the card
    /// and still sends; terminal states never block again.
    pub(crate) fn handoff_quiescing(&self) -> bool {
        match &self.handoff_card {
            Some(Block::Handoff { state, .. }) => matches!(
                state,
                aui_protocol::HandoffState::Quiescing
                    | aui_protocol::HandoffState::Checkpointed
                    | aui_protocol::HandoffState::Prepared
            ),
            _ => false,
        }
    }

    /// The composer's read-only notice once this session retired into a
    /// handoff's destination: "Continued in <Provider> — open the new
    /// session". `None` while the session takes sends.
    pub(crate) fn handoff_readonly_notice(&self) -> Option<String> {
        let (to, _) = self.handed_off_to.as_ref()?;
        Some(format!("Continued in {} — open the new session", to.label()))
    }

    pub(super) fn handoff_prefix(&self) -> &[Rc<Turn>] {
        self.handoff_destination.as_ref().map_or(&[], |destination| destination.prefix.as_slice())
    }

    pub(super) fn handoff_divider(&self) -> Option<&Turn> {
        self.handoff_destination.as_ref()?.divider.as_deref()
    }

    pub(super) fn handoff_back_origin(&self) -> Option<&crate::handoff::HandoffOrigin> {
        let destination = self.handoff_destination.as_ref()?;
        destination.origin.as_ref().filter(|_| destination.prefix.is_empty())
    }

    pub(super) fn handoff_pack_texts(&self) -> (Option<&str>, Option<&str>) {
        self.handoff_destination.as_ref().map_or((None, None), |destination| {
            (destination.pack_full.as_deref(), destination.pack_display.as_deref())
        })
    }

    pub(super) fn set_branch_divider(&mut self, divider: Turn) {
        self.handoff_destination.get_or_insert_default().divider = Some(Rc::new(divider));
    }
}
