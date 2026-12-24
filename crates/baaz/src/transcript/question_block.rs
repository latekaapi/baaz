//! A question's card: the block, and what the app wires to it.

use super::*;

/// One question. An answered one is a settled row rather than a card.
pub(super) fn question_block_card(id: ElementId, block: &Block, folds: &Folds) -> AnyElement {
    let Block::Question {
        id: question_id,
        header,
        prompt,
        subtitle,
        options,
        multi,
        allow_other,
        answer,
        timeout_ms,
    } = block
    else {
        return div().into_any_element();
    };
    if let Some(answer) = answer {
        return settled_row(id, header, prompt, options, answer);
    }
    let mut card = question_card(id, prompt.clone(), options)
        .header(header.clone())
        .subtitle(subtitle.clone())
        .multi(*multi)
        .allow_other(*allow_other);
    // The deadline is the block's, so the pill is drawn whether or not
    // anything is wired up to answer; the *countdown* below needs the app's
    // clock and replaces it.
    if let Some(total) = timeout_ms {
        card = card.timeout(*total, *total);
    }
    let Some(cards) = &folds.cards else { return card.into_any_element() };
    // D4: several questions are one card, one at a time (the owner's
    // wizard, 2026-10-13): a pending sibling that is not the current step
    // draws nothing; the current one carries the step, Back and Next.
    if let Some((wizard, current)) = cards.wizard.get(question_id) {
        if !*current {
            return div().into_any_element();
        }
        let back = cards.back.clone();
        let id = question_id.clone();
        card = card.wizard(Some(wizard.clone())).on_back(move |_, window, cx| back(id.clone(), window, cx));
    }
    if let Some(selected) = cards.selections.get(question_id) {
        card = card.selected(selected.clone());
    }
    if let Some(open) = cards.previews.get(question_id) {
        card = card.previews_open(open.clone());
    }
    // The card draws the pill; the clock is the app's, because MSP sends a
    // duration and never a deadline.
    if let Some((remaining, total)) = cards.countdowns.get(question_id) {
        card = card.timeout(*remaining, *total);
    }
    if cards.clarify_open.as_deref() == Some(question_id.as_str()) {
        card = card.clarify_open(true);
        if let Some(slot) = cards.clarify_slot.borrow_mut().take() {
            card = card.clarify_slot(slot);
        }
    }
    let (select, answer, skip, clarify, preview) = (
        cards.select.clone(),
        cards.answer.clone(),
        cards.skip.clone(),
        cards.clarify.clone(),
        cards.toggle_preview.clone(),
    );
    let other = clarify.clone();
    let ids = std::iter::repeat_n(question_id.clone(), 6).collect::<Vec<_>>();
    card.on_select({
        let id = ids[0].clone();
        move |index, window, cx| select(id.clone(), index, window, cx)
    })
    .on_toggle_preview({
        let id = ids[1].clone();
        move |index, window, cx| preview(id.clone(), index, window, cx)
    })
    .on_answer({
        let id = ids[2].clone();
        move |_, window, cx| answer(id.clone(), window, cx)
    })
    .on_skip({
        let id = ids[3].clone();
        move |_, window, cx| skip(id.clone(), window, cx)
    })
    // The field is on another card: this one takes it over.
    .on_other({
        let id = ids[5].clone();
        move |_, window, cx| other(id.clone(), window, cx)
    })
    .on_clarify({
        let id = ids[4].clone();
        move |_, window, cx| clarify(id.clone(), window, cx)
    })
    .into_any_element()
}
