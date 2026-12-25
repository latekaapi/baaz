//! The band that says a card waits for the person, and the way to it.
//!
//! Part of [`SessionView`]; see [`crate::session`] for what the entity
//! owns and why these are its own files.

use super::*;

impl SessionView {
    /// The needs-you banner: something is waiting on the person and they are
    /// not looking at it. Its press goes to the card, wherever the
    /// transcript has grown to since it asked.
    pub(super) fn render_needs_you(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let detail = self.needs_you_words(cx)?;
        let jump = cx.listener(|this: &mut Self, _: &(), _, cx| this.go_to_waiting_card(cx));
        let banner = needs_you_banner("needs-you", self.runtime.read(cx).provider_kind().waiting_headline(), detail);
        let banner = if crate::runtime::captures() { banner.at_rest() } else { banner };
        Some(
            div()
                .w_full()
                .px(px(TRANSCRIPT_PAD_X))
                .pb(px(scale::SP_3))
                .child(centred(banner.on_jump(move |_, window, cx| jump(&(), window, cx))))
                .into_any_element(),
        )
    }

    /// What that banner says, or `None` when it has nothing to add — a
    /// banner pointing at a card the reader is already reading is noise.
    pub(crate) fn needs_you_words(&self, cx: &gpui::App) -> Option<String> {
        let rt = self.runtime.read(cx);
        let (approvals, questions) = rt.cards_for_you()?;
        // A card with its field open is the one being answered: the reader
        // is at it, and the band would only cover its send row. One that has
        // only just come has no place yet.
        if self.list.card_in_view() || self.list.card_just_came() || self.card_field_open() || (self.list.nothing_waits_in_rows() && self.at_transcript_end()) {
            return None;
        }
        let asks = rt.first_waiting(self.list.waiting_ids()).and_then(|card| rt.question_words(card));
        Some(match (approvals, questions, asks) {
            // One question says what it asks.
            (0, 1, Some(asks)) => format!("It asks: {asks}"),
            (0, q, Some(asks)) => format!("{q} questions. The first asks: {asks}"),
            (a, 0, _) => format!("{a} approval{} to give.", plural(a)),
            (0, q, None) => format!("{q} question{} to answer.", plural(q)),
            (a, q, _) => format!("{a} approval{} and {q} question{}.", plural(a), plural(q)),
        })
    }

    /// Bring what waits on the person, as the banner says it, into view.
    pub(crate) fn go_to_waiting_card(&mut self, cx: &mut Context<Self>) {
        let card = self.rt(cx).first_waiting(self.list.waiting_ids()).map(str::to_owned);
        self.jump_list(super::ListJump::Card(card), cx);
    }
}
