//! The messages waiting over the composer: sent and not read yet, queued by
//! the provider, and held by Baaz for the next turn.
//!
//! Part of [`SessionView`]; see [`crate::session`] for what the entity
//! owns and why these are its own files.

use super::*;
use aui_tokens::{ActiveAui, AuiStyled as _, TextRole};

/// docs/90 a message sent into the running turn, until the provider
/// reads it: the queued row's look, with nothing to press (it has left).
fn sent_row(at: usize, text: &str, cx: &gpui::App) -> AnyElement {
    let p = cx.aui().colors;
    h_flex()
        .id(("sent-steer", at))
        .role(gpui::Role::Status)
        .aria_label(format!("Sent, not read yet: {text}"))
        .w_full()
        .h(cx.aui().metrics.control)
        .gap(px(scale::SP_3))
        .px(px(scale::SP_4))
        .rounded(px(scale::SP_2))
        .border_1()
        .border_color(p.line)
        .bg(p.surface_1)
        .ui(TextRole::Body, cx)
        .text_color(p.ink)
        .child(div().flex_none().text_color(p.fg_muted).child("Sent, not read yet"))
        .child(div().flex_1().min_w(px(0.0)).truncate().child(text.replace('\n', " ")))
        .into_any_element()
}

impl SessionView {
    /// A-051: under the strip after a Stop, the line that says the queue
    /// waits; each row it left carries its own Send.
    fn stopped_queue_row(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = cx.aui().colors;
        div()
            .id("queue-stopped")
            .w_full()
            .px(px(scale::SP_4))
            .ui(TextRole::Caption, cx)
            .text_color(p.fg_muted)
            .truncate()
            .child("Stopped. Queued messages wait for you.")
            .into_any_element()
    }

    /// The one line a queue of several folds to; a press shows its rows.
    fn queue_count_row(&self, sent: usize, queued: usize, open: bool, cx: &mut Context<Self>) -> AnyElement {
        let p = cx.aui().colors;
        let words = match (sent, queued) {
            (0, queued) => format!("{queued} messages queued"),
            (sent, 0) => format!("{sent} messages sent, not read yet"),
            (sent, queued) => format!("{queued} queued, {sent} sent and not read yet"),
        };
        h_flex()
            .id("queue-count")
            .debug_selector(|| "queue-count".into())
            .w_full()
            .h(cx.aui().metrics.control)
            .gap(px(scale::SP_2))
            .px(px(scale::SP_4))
            .rounded(px(scale::SP_2))
            .border_1()
            .border_color(p.line)
            .bg(p.surface_1)
            .ui(TextRole::Body, cx)
            .text_color(p.fg_muted)
            .cursor_pointer()
            .hover(|row| row.text_color(p.ink))
            .role(gpui::Role::Button)
            .aria_label(words.clone())
            .aria_expanded(open)
            .child(aui_icons::icon(if open { aui_icons::IconName::ChevronDown } else { aui_icons::IconName::Chevron }).size(px(scale::ICON_SM)))
            .child(words)
            .on_click(cx.listener(move |this: &mut Self, _: &gpui::ClickEvent, _, cx| {
                this.runtime.update(cx, |rt, cx| {
                    rt.turn.queue_open = !open;
                    cx.emit(RuntimeEvent::Changed);
                });
            }))
            .into_any_element()
    }

    /// The queued strip: exactly what `SideState::queued` holds, in server
    /// order, then the messages Baaz holds for the next turn (docs/90 7.3).
    /// Above them, what was sent into the running turn and is not read yet.
    pub(super) fn render_queue(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let side = self.runtime.read(cx).store.side();
        let held = &self.runtime.read(cx).turn.held;
        let sent: Vec<AnyElement> = self.runtime.read(cx).turn.unread_steers().enumerate().map(|(at, text)| sent_row(at, text, cx)).collect();
        // A tail send's row is drawn as its bubble instead.
        if sent.is_empty() && held.is_empty() && side.queued.iter().all(|q| self.runtime.read(cx).turn.tail_queued.contains_key(&q.turn_id)) {
            return None;
        }
        let editing = self.runtime.read(cx).turn.unqueueing.clone();
        // A-051: what a Stop left queued goes by its own row's Send.
        let waiting = self.runtime.read(cx).stopped_held().is_some();
        let held_rows: Vec<QueueStripRow> = held
            .iter()
            .map(|held| {
                let row = QueueStripRow::new(held.id.clone(), held.text.clone());
                if waiting && held.stopped { row.sendable() } else { row }
            })
            .collect();
        let rows: Vec<QueueStripRow> = side
            .queued
            .iter()
            .filter(|q| !self.runtime.read(cx).turn.tail_queued.contains_key(&q.turn_id))
            .map(|q| {
                let row = QueueStripRow::new(
                    q.turn_id.clone(),
                    self.runtime.read(cx).store.command_text(&q.request_id).unwrap_or_default().to_owned(),
                );
                if editing.get(&q.turn_id).is_some_and(|pending| pending.kind == Unqueue::Edit) {
                    row.editing()
                } else {
                    row
                }
            })
            .chain(held_rows)
            .collect();
        let intent = cx.listener(|this: &mut Self, (id, intent): &(SharedString, QueueIntent), _, cx| {
            // docs/90 7.3: a row Baaz holds never reached the provider.
            if id.starts_with(crate::session::HELD_ROW_PREFIX) {
                if *intent == QueueIntent::Send {
                    this.runtime.update(cx, |rt, cx| rt.send_held_now(Some(id.as_ref()), cx));
                    return;
                }
                let (edit, steer) = (matches!(intent, QueueIntent::Edit), matches!(intent, QueueIntent::Steer));
                this.runtime.update(cx, |rt, cx| rt.act_on_held(id.as_ref(), edit, steer, cx));
                return;
            }
            let why = match intent {
                QueueIntent::Edit => Unqueue::Edit,
                QueueIntent::Remove => Unqueue::Remove,
                QueueIntent::Steer => Unqueue::Steer,
                // Only a row Baaz holds offers Send.
                QueueIntent::Send => return,
            };
            // The row's text, captured now: by the time `turn/unqueued`
            // lands the fold may no longer be able to echo it back.
            let text = this
                .rt(cx).store
                .side()
                .queued
                .iter()
                .find(|row| row.turn_id == id.as_ref())
                .and_then(|row| this.runtime.read(cx).store.command_text(&row.request_id))
                .unwrap_or_default()
                .to_owned();
            this.runtime.update(cx, |rt, cx| rt.unqueue(id.as_ref(), why, text, cx));
        });
        let stopped = waiting.then(|| self.stopped_queue_row(cx));
        // More than one folds to a count, so a queue never buries the card
        // or the reply behind it. What a Stop left waiting stays open: each
        // row's Send is the only way on.
        let total = sent.len() + rows.len();
        let folds = total > 1 && !waiting;
        if !folds && self.runtime.read(cx).turn.queue_open {
            // The next queue folds again.
            self.runtime.update(cx, |rt, _| rt.turn.queue_open = false);
        }
        let open = !folds || self.runtime.read(cx).turn.queue_open;
        let count = folds.then(|| self.queue_count_row(sent.len(), rows.len(), open, cx));
        Some(
            div()
                .w_full()
                .px(px(TRANSCRIPT_PAD_X))
                .pb(px(scale::SP_3))
                .child(centred(
                    v_flex()
                        .w_full()
                        .gap(px(scale::SP_2))
                        .children(count)
                        .children(sent.into_iter().filter(|_| open))
                        .when(open && !rows.is_empty(), |strip| {
                            strip.child(queue_strip("queue", rows).on_intent(move |id, i, window, cx| intent(&(id.clone(), i), window, cx)))
                        })
                        .children(stopped),
                ))
                .into_any_element(),
        )
    }
}
