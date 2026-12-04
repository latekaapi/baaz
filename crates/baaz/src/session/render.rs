//! One frame of the centre pane: the transcript column (cached) and the
//! composer band (live, composed by the application root).
//!
//! Part of [`SessionView`]; see [`crate::session`] for what the entity
//! owns and why these are its own files.

use super::*;
use aui_tokens::TextRole;
use std::path::Path;
use aui::data::button;
use aui_tokens::{ActiveAui, AuiStyled as _};
use crate::layout::LayoutGlobal as _;
use crate::providers::ProviderMark as _;

/// How far above the measured band's top edge the jump pill's bottom sits: 8
/// clear of `stack_h`, the measured height of what stands on it (status,
/// approvals, banners, the queue). With nothing there, 8 above the band.
fn jump_pill_lift(stack_h: f32) -> f32 {
    stack_h.max(0.0) + 8.0
}

/// How often a running terminal card's mirror re-reads its tab: 10 Hz is
/// live to the eye and a twelfth of a 120 Hz display's frames.
const TERMINAL_MIRROR_TICK: std::time::Duration = std::time::Duration::from_millis(100);
/// How often it looks once a command has printed nothing for a while.
const TERMINAL_MIRROR_QUIET: std::time::Duration = std::time::Duration::from_secs(1);

/// The wait before the mirror's next look, after `looks` that found nothing
/// new: quick for three seconds, then a second apart.
fn terminal_mirror_pace(looks: u32) -> std::time::Duration {
    if looks < 30 { TERMINAL_MIRROR_TICK } else { TERMINAL_MIRROR_QUIET }
}

/// The transcript column as its own cached entity:
/// the root embeds the active [`SessionView`] through gpui's `.cached`, so
/// a sidebar-only frame (wheel, reveal, resize tick) reuses the retained
/// transcript instead of rebuilding it. The cache reuses only while the
/// view is clean — every state change that must repaint the transcript
/// notifies the view (streaming deltas, approvals, the loading mark,
/// context pushes in `activate`), while the wire banner, the header and
/// the no-session screen stay inline in the root and paint fresh every
/// frame. Window resize and theme bust through the bounds/style part of
/// the cache key.
///
/// The composer band deliberately lives OUTSIDE this entity, composed live
/// by the application root (`Harness::render_centre`): the library composer
/// embeds its textarea state as a stateful child view, and gpui-base's input
/// element rewrites that state at the end of every paint
/// (`gpui-base-0.6.0/src/input/base/element.rs:2374-2385`). An in-draw notify
/// schedules no frame — gpui-pre only wakes the platform outside the draw
/// phase (`gpui-pre-0.3.3/src/window.rs:167-193`, `invalidate_view`) and
/// clears the dirty set at draw end — so the paint write never self-drives;
/// the band stays out of the cached column anyway, so typing and caret
/// blinks rebuild one row instead of the transcript. The column's own
/// per-tick work is the running animations (status-row braille/shimmer and
/// running activity rows, all infinite while a turn runs) plus the 1 Hz
/// turn ticker — legitimate running work, never an idle loop — so a settled
/// transcript stays clean across sidebar-only frames.
impl gpui::Render for SessionView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl gpui::IntoElement {
        self.render_transcript_column(window, cx)
    }
}

/// docs/90 F-266: a message sent into the running turn, until the provider
/// reads it: the queued row's look, with nothing to press (it has left).
fn sent_row(at: usize, text: &str, cx: &gpui::App) -> AnyElement {
    let p = cx.aui().colors;
    h_flex()
        .id(("sent-steer", at))
        .role(gpui::Role::Status)
        .aria_label(format!("Sent, not read yet: {text}"))
        .w_full()
        .h(aui_tokens::Metrics::active().control)
        .gap(px(scale::SP_3))
        .px(px(scale::SP_4))
        .rounded(px(scale::SP_2))
        .border_1()
        .border_color(p.line)
        .bg(p.surface_1)
        .ui(TextRole::Caption)
        .text_color(p.ink)
        .child(div().flex_none().text_color(p.fg_muted).child("Sent, not read yet"))
        .child(div().flex_1().min_w(px(0.0)).truncate().child(text.replace('\n', " ")))
        .into_any_element()
}

impl SessionView {
    // ----------------------------------------------------------------- render

    /// The transcript column: transcript, status row, banners, queue, caret
    /// menus. What [`gpui::Render`] builds, and what the root caches.
    pub fn render_transcript_column(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        super::note_centre_render();
        let transcript = self.render_transcript(window, cx);
        // A `--screenshot` run that asked for an approval waits for one; this
        // is where the capture learns that it arrived (finding F9). After the
        // transcript, because that is what refreshes the render cache the
        // pending-approval answer is now read from (finding `performance-2`).
        self.capture.set_pending_approval(
            self.newest_pending_approval().is_some() || self.runtime.read(cx).external_approvals.has_pending(),
        );
        let status = self.render_status(cx);
        let needs_you = self.render_needs_you(cx);
        let banner = self.render_banner(cx);
        let billing_hold = self.render_billing_hold(cx);
        let queue = self.render_queue(cx);
        let caret_menu = self.render_caret_menu(window, cx);
        // The composer floats over the transcript (owner 2026-10-15): the
        // list fills the whole centre and scrolls under the band, and this
        // stack — status, approvals, banners, queue, the caret menus'
        // anchor — floats just above the band, reporting its height so
        // the list's end clears both.
        let stack_h = self.stack_h.clone();
        let stack = v_flex()
            .w_full()
            .children(status)
            .children(needs_you)
            .children(banner)
            .children(billing_hold)
            .children(queue)
            // The caret menus anchor to the measure: the positioned ancestor is
            // the centred inner wrapper, so the popover spans the 760 px measure, not the
            // pane.
            .child(
                div().w_full().px(px(TRANSCRIPT_PAD_X)).child(
                    div()
                        .w_full()
                        .max_w(px(TRANSCRIPT_MEASURE))
                        .mx_auto()
                        .relative()
                        .children(caret_menu),
                ),
            );
        let view = cx.entity().downgrade();
        div()
            .size_full()
            .relative()
            .child(div().absolute().inset_0().flex().flex_col().child(transcript))
            .child(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .bottom(px(self.bottom_inset))
                    .debug_selector(|| "session-stack".into())
                    .on_children_prepainted(move |bounds, _, cx| {
                        let height = bounds.first().map(|b| f32::from(b.size.height)).unwrap_or(0.0);
                        if (stack_h.get() - height).abs() > 0.5 {
                            let _ = view.update(cx, |view, cx| view.note_stack_height(height, cx));
                        }
                    })
                    .child(stack),
            )
            .into_any_element()
    }

    /// The docked composer band, built live by the application root on every
    /// frame — never inside the cached transcript column (see the
    /// [`gpui::Render`] impl above for why). Cheap next to the transcript:
    /// one textarea element plus closed menus.
    pub fn render_composer_band(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        // A restored prompt lands only in an empty composer: a stop's ack
        // can arrive after the person has started typing the next message,
        // and that text wins over the retracted one.
        if let Some(text) = self.runtime.update(cx, |rt, _| rt.pending_prompt.take()) {
            if self.composer.read(cx).value().trim().is_empty() {
                self.composer.update(cx, |state, cx| state.set_value(text, window, cx));
                self.note_draft(cx);
            }
        }
        // docs/90 7.3: while a turn runs the empty composer says what ⏎
        // does on this provider; otherwise it asks as it always did.
        let placeholder: SharedString = match self.runtime.read(cx).enter_hint() {
            Some(hint) => hint.into(),
            None => self.runtime.read(cx).provider_kind().composer_placeholder().into(),
        };
        if self.composer.read(cx).presentation().placeholder() != &placeholder {
            self.composer.update(cx, |state, cx| state.set_placeholder(placeholder, window, cx));
        }
        let composer = self.render_composer(cx);
        // The composer is a card on the transcript's measure,
        // COMPOSER_BOTTOM above the column's bottom; no pane-wide band or
        // hairline.
        div().w_full().px(px(TRANSCRIPT_PAD_X)).pb(px(COMPOSER_BOTTOM)).child(
            div()
                .w_full()
                .max_w(px(TRANSCRIPT_MEASURE))
                .mx_auto()
                .relative()
                .child(composer),
        ).into_any_element()
    }

    /// Jump to latest (docs/41 §2.9): Floating, centred over the measure,
    /// 8 above whatever stands on the composer, while the reader has scrolled
    /// up from the tail — unless the needs-you banner is up, which points the
    /// same way and says why. Seated on the composer it covered their words
    /// (owner 2026-11-04). The caller hangs it off the top of the measured
    /// band, the signed-out banner included; the session's own stack floats
    /// right above that and reports its height.
    pub fn render_jump_pill(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.at_transcript_end() || self.cached_turns.is_empty() || self.runtime.read(cx).waiting_on_you().is_some() {
            return None;
        }
        let jump = cx.listener(|this: &mut Self, _: &gpui::ClickEvent, _, cx| this.jump_list(super::ListJump::Tail, cx));
        Some(
            div()
                .absolute()
                .left_0()
                .right_0()
                .bottom(gpui::relative(1.0))
                .pb(px(jump_pill_lift(self.stack_h.get())))
                .flex()
                .justify_center()
                .child(aui::transcript::jump_pill("jump-latest", "Jump to latest").on_jump(jump))
                .into_any_element(),
        )
    }


    /// The file-drop overlay, mounted only while a drag is over the pane:
    /// hidden it still samples its exit presence every render, and a running
    /// presence asks for the next frame — notifying the session view, so the
    /// cached transcript rebuilds on every frame. Absolute positioning means
    /// mounting moves no layout; a deterministic drag capture still draws it
    /// statically through `at_rest`. Composed live by the application root
    /// beside the composer band, so the overlay covers the whole pane.
    ///
    /// Its subtitle says what this session's provider takes (docs/90 8.8,
    /// F-025, rule 13): the library's "images become screenshots" only
    /// where the lane takes images. A flag that stands with no drag in
    /// progress comes down here: a drag that ended while a session switch
    /// was pending never reached [`Self::end_drag_over`] (the root's
    /// `with_session` skips then), and this view showed it again when it
    /// came back. A capture's `drop` step stands it with no drag on purpose.
    pub fn render_drop_overlay(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.dragging && !cx.has_active_drag() && !crate::runtime::captures() {
            self.set_dragging(false, cx);
            return None;
        }
        let subtitle = self.drop_overlay_subtitle(cx);
        self.dragging.then(|| {
            let overlay = aui::composer::drop_overlay("drop", true).subtitle(subtitle);
            if crate::runtime::captures() {
                overlay.at_rest()
            } else {
                overlay
            }
            .into_any_element()
        })
    }

    /// The drop overlay's line under its title: what this session's provider
    /// takes (rule 13). The library's default promises screenshots, which a
    /// lane that takes no images refuses on drop.
    pub(crate) fn drop_overlay_subtitle(&self, cx: &gpui::App) -> &'static str {
        if self.runtime.read(cx).offers(provider::Capability::ImageInput) {
            "files and images; images become screenshots the agent can see"
        } else {
            "files only; images can't be sent in this session"
        }
    }

    /// An external drag started moving over the pane: raise the overlay.
    /// Called by the application root's drag listener, which owns the pane
    /// edge the transcript column never sees.
    pub(crate) fn note_drag_over(&mut self, cx: &mut Context<Self>) {
        self.set_dragging(true, cx);
    }

    /// The overlay flag's one writer that redraws: a change notifies once,
    /// since the empty-state hero stands down under it (docs/90 8.8). The
    /// drag listener, the stale-flag clear, the `drop` step and the tests
    /// all come through here (the notify ratchet, docs/90 Gate 8).
    pub(crate) fn set_dragging(&mut self, on: bool, cx: &mut Context<Self>) {
        if self.dragging != on {
            self.dragging = on;
            cx.notify();
        }
    }

    /// An external drag ended anywhere but on this column — it left the
    /// window, was cancelled, or dropped on the right pane or the sidebar
    /// ([`crate::app::Harness::end_file_drag`]): take the overlay down
    /// (F-028: nothing did, so it stood until the next drop here).
    /// The root composes the overlay every frame; the notify brings back
    /// the empty-state hero the overlay hid (docs/90 8.8).
    pub(crate) fn end_drag_over(&mut self, cx: &mut Context<Self>) {
        self.set_dragging(false, cx);
    }

    /// An external drop landed: take the overlay down and attach the paths.
    pub(crate) fn drop_external(&mut self, paths: &ExternalPaths, cx: &mut Context<Self>) {
        self.dragging = false;
        self.runtime.update(cx, |rt, cx| rt.attach_paths(paths.paths().to_vec(), cx));
    }

    /// One frame of the transcript: sync the cache, then compose from it.
    ///
    /// The split is the whole point (finding `app-core-11`). Everything that
    /// writes happens in [`Self::sync_render_cache`] and
    /// [`Self::sync_virtual_list`]; everything below them reads
    /// `cached_turns` / `cached_full_output` and never the live fold, so one
    /// frame draws one consistent snapshot rather than whatever the wire
    /// happened to have folded by the time a given row was built.
    pub(super) fn render_transcript(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        crate::log::trace_first_frame();
        let frame_start = std::time::Instant::now();
        // One offset per frame. The capture handler only
        // accumulates; this drain is the frame's single `scroll_by`.
        self.drain_pending_wheel();
        // Keep presenting through the tail. A frame every
        // tick while the gesture is open — what `InputRateTracker` does for
        // a second after ≥ 60 inputs/s, but the 60 Hz momentum tail sits on
        // its threshold. A settled transcript requests nothing once it
        // lapses, which is what `bench-idle` asserts.
        if self.gesture_active() {
            aui_motion::request_frame(window);
        }
        self.sync_render_cache(cx);
        if let Some(sent_at) = self.runtime.read(cx).send_trace_turns {
            let replied = self.cached_turns.len() >= sent_at + 2
                && matches!(self.cached_turns.last().map(|turn| &**turn), Some(aui_protocol::Turn::Assistant { .. }));
            if replied {
                self.runtime.update(cx, |rt, _| rt.send_trace_turns = None);
                crate::log::send_reply_painted();
            }
        }
        if self.cached_turns.is_empty() {
            return self.empty_or_loading(window, cx);
        }
        let folds = self.fold_intents(window, cx);
        // A running terminal block refreshes its D51 mirror on a timer, not
        // every frame, and redraws only when what it shows changed: gpui
        // dirties every ancestor of a notified view, so a frame per look drew
        // the whole window for as long as a dev server ran (perf audit
        // 2026-10-16; F-382). A settled transcript requests nothing — which
        // is what `bench-idle` asserts.
        if folds.terminal_live && self.terminal_tick.is_none() {
            self.watch_terminal_mirror(Rc::clone(&folds.terminal_mirror), cx);
        }
        self.advance_quote_scroll(window);
        let quote_bar = self.render_quote_bar(window, cx);
        let element = self.transcript_list(folds, quote_bar, cx);
        record_frame_stats(frame_start.elapsed());

        element
    }

    /// D4: scrolls the transcript so `turn`'s first row is at the top —
    /// the quote's way back to its source. D6 (docs/43 §0): eased over
    /// 260 ms, out — the jump is measured, undone, then travelled.
    pub(super) fn scroll_to_turn(&mut self, turn: &str, cx: &mut Context<Self>) {
        let mut ix = 0usize;
        for (id, rows) in &self.row_counts {
            if id == turn {
                self.follow = false;
                let target = gpui::ListOffset { item_ix: ix, offset_in_item: px(0.0) };
                let from = self.list_state.scroll_px_offset_for_scrollbar();
                self.list_state.scroll_to(target);
                let to = self.list_state.scroll_px_offset_for_scrollbar();
                if cx.reduce_motion() || crate::runtime::captures() || (f32::from(to.y) - f32::from(from.y)).abs() < 1.0 {
                    self.quote_scroll = None;
                } else {
                    self.list_state.set_offset_from_scrollbar(from);
                    self.quote_scroll = Some((std::time::Instant::now(), from, to, target));
                }
                cx.notify();
                return;
            }
            ix += rows;
        }
    }

    /// A sent quote was pressed (docs/43 §0): scroll back to its source
    /// turn, then flash the span it was taken from, once the scroll lands.
    pub(super) fn scroll_to_quote(&mut self, turn: &str, words: &str, cx: &mut Context<Self>) {
        self.quote_flash_pending = self.runtime.read(cx).sent_quote_spans.get(&(turn.to_string(), words.trim_end().to_string())).cloned();
        self.scroll_to_turn(turn, cx);
        if self.quote_scroll.is_none() {
            self.start_quote_flash();
        }
    }

    fn start_quote_flash(&mut self) {
        if let Some((turn, span)) = self.quote_flash_pending.take() {
            self.quote_flash = Some((std::time::Instant::now(), turn, span));
        }
    }

    /// The flashing source span for the folds: its turn, span and tint
    /// strength now (1 → 0, linear, as the Changes rows fade); clears itself
    /// when done. The render asks for the next frame while it runs.
    pub(super) fn quote_flash_now(&mut self) -> Option<(String, aui::transcript::MessageSelection, f32)> {
        let (at, turn, span) = self.quote_flash.clone()?;
        let elapsed = at.elapsed();
        if elapsed >= super::QUOTE_FLASH {
            self.quote_flash = None;
            return None;
        }
        Some((turn, span, 1.0 - elapsed.as_secs_f32() / super::QUOTE_FLASH.as_secs_f32()))
    }

    /// One frame of a quote's scroll back to its source.
    pub(super) fn advance_quote_scroll(&mut self, window: &mut Window) {
        let Some((at, from, to, target)) = self.quote_scroll else { return };
        let t = (at.elapsed().as_secs_f32() / 0.26).min(1.0);
        if t >= 1.0 {
            self.list_state.scroll_to(target);
            self.quote_scroll = None;
            self.start_quote_flash();
            aui_motion::request_frame(window);
            return;
        }
        let eased = 1.0 - (1.0 - t).powi(3);
        let y = f32::from(from.y) + (f32::from(to.y) - f32::from(from.y)) * eased;
        self.list_state.set_offset_from_scrollbar(gpui::point(from.x, px(y)));
        aui_motion::request_frame(window);
    }

    /// The one place a frame writes the render cache.
    ///
    /// Steady-state frames share one snapshot: re-snapshot only when the fold
    /// grew or shrank under us, or when `follow` says the content changed.
    pub(super) fn sync_render_cache(&mut self, cx: &mut gpui::App) {
        let live_len = self.runtime.read(cx).store.session().map(|s| s.turns.len()).unwrap_or(0);
        // The cache holds more than the fold: the view-side handoff prefix
        // and its one divider, minus the hidden pack bubble and the pack's
        // hidden acknowledgement.
        let expected = live_len
            + self.runtime.read(cx).handoff_prefix.len()
            + usize::from(self.runtime.read(cx).handoff_divider.is_some())
            - usize::from(self.handoff_pack_hidden.is_some())
            - usize::from(self.handoff_pack_reply_hidden.is_some());
        // B12: a settle flips the last turn from live rows to the fold
        // without adding a turn, so a busy flip rebuilds the row mapping
        // too — otherwise the settled mapping would draw on live rows.
        let busy = self.runtime.read(cx).working();
        if expected != self.cached_turns.len() || self.follow || busy != self.synced_busy {
            self.synced_busy = busy;
            self.refresh_render_cache(cx);
        }
    }

    /// Nothing to show yet, and the two reasons are different.
    ///
    /// Loading is not empty: while the first backfill page is still on the
    /// wire this neutral row stands in — never `empty_state`. The switch
    /// itself is immediate, so this is what a fresh session shows on its
    /// first frames.
    pub(super) fn empty_or_loading(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        if self.runtime.read(cx).loading_history {
            super::note_centre_loading_paint();
            return Self::loading_row();
        }
        // The drop overlay does not dim the sheet (docs/41 §2.9), so the
        // hero's text ran through its own (docs/90 8.8, F-025): the hero
        // stands down while a drag is over the column.
        if self.dragging {
            return div().size_full().into_any_element();
        }
        super::note_centre_hero_paint();
        let _ = window;
        // The project's display name, not the folder's: a rename changes one
        // without touching the other.
        let display = self.project_name.clone().unwrap_or_else(|| {
            std::path::Path::new(&self.runtime.read(cx).workspace)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| self.runtime.read(cx).workspace.clone())
        });
        transcript::empty_state(self.runtime.read(cx).provider_kind(), &display, cx)
    }

    /// Every intent a card can raise, bound once per frame.
    pub(super) fn fold_intents(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Folds {
        // The D51 mirror is read before the literal: the borrow of `self`
        // below is the snapshot, and the struct build after it only moves
        // refcounts.
        let (mirror, live) = self.terminal_mirror_snapshot(cx);
        Folds {
            toggled: Rc::clone(&self.toggled),
            toggle: {
                let toggle = cx.listener(|this: &mut Self, key: &String, _, cx| {
                    this.toggle_fold(key.clone(), cx);
                });
                Rc::new(move |key: String, window: &mut Window, cx: &mut gpui::App| toggle(&key, window, cx))
            },
            plan: {
                let act = cx.listener(|this: &mut Self, (id, action): &(String, PlanAction), window, cx| {
                    this.plan_action(id, *action, window, cx);
                });
                Some(Rc::new(move |id: String, action: PlanAction, window: &mut Window, cx: &mut gpui::App| {
                    act(&(id, action), window, cx)
                }))
            },
            // A replayed capture gets the same wiring: opening a preview and
            // picking an option are local, and anything that would reach the
            // wire is refused by `wire_client` with a banner that says why.
            cards: Some(self.card_intents(window, cx)),
            titles: Rc::clone(&self.titles),
            at_rest: self.at_rest,
            // One clock per frame for every turn age, and the one turn (if
            // any) holding its copy check.
            now_ms: self.frame_now_ms(),
            copied: Rc::new(self.copied_turn.iter().cloned().collect()),
            // Rule 13: only where the fork cuts at the turn (Claude Code, Codex, Muse).
            branchable: self.runtime.read(cx).offers(provider::Capability::ForkSession)
                && self.runtime.read(cx).provider_kind().has(provider::ProviderTrait::ForkAtTurn)
                && crate::providers::fork_works(self.runtime.read(cx).provider_kind()),
            branches: Rc::new(self.runtime.read(cx).branch_counts.clone()),
            branches_share_folder: self.runtime.read(cx).branches_share_folder(),
            full_output: Rc::clone(&self.cached_full_output),
            show_full_output: {
                let show = cx.listener(|this: &mut Self, id: &String, _, cx| {
                    this.runtime.update(cx, |rt, cx| rt.show_full_output(id.clone(), cx));
                });
                Some(Rc::new(move |id: String, window: &mut Window, cx: &mut gpui::App| {
                    show(&id, window, cx)
                }))
            },
            // D6: "N more lines" on a shell card opens the full output in
            // the right pane (fetching the rest when the provider has it).
            open_output: {
                let open = cx.listener(|this: &mut Self, out: &transcript::OutputOpen, _, cx| {
                    if out.fetchable {
                        this.runtime.update(cx, |rt, cx| rt.show_full_output(out.block_id.clone(), cx));
                    }
                    cx.emit(SessionEvent::OpenOutput(out.clone()));
                });
                Some(Rc::new(move |out: transcript::OutputOpen, window: &mut Window, cx: &mut gpui::App| open(&out, window, cx)))
            },
            // Turn links and bottom-row actions (C5, C6): `http(s)` URLs
            // open in Baaz's Browser pane (B9), workspace paths reveal in
            // the Files pane, and every wire action is live-only — replay
            // answers with a toast. A ⌘-click stays external (system
            // browser / default app).
            link: {
                let link = cx.listener(
                    |this: &mut Self, (target, cmd): &(LinkTarget, bool), _, cx| {
                        this.handle_link(target.clone(), *cmd, cx);
                    },
                );
                Some(Rc::new(move |target: LinkTarget, window: &mut Window, cx: &mut gpui::App| {
                    let cmd = window.modifiers().platform;
                    link(&(target, cmd), window, cx)
                }))
            },
            assistant_action: {
                let act = cx.listener(
                    |this: &mut Self, (id, action): &(String, AssistantTurnAction), window, cx| {
                        this.assistant_action(id.clone(), *action, window, cx);
                    },
                );
                Some(Rc::new(
                    move |id: String, action: AssistantTurnAction, window: &mut Window, cx: &mut gpui::App| {
                        act(&(id, action), window, cx)
                    },
                ))
            },
            user_action: {
                let act = cx.listener(
                    |this: &mut Self, (id, text, action): &(String, String, UserTurnAction), window, cx| {
                        this.user_action(id.clone(), text.clone(), *action, window, cx);
                    },
                );
                Some(Rc::new(
                    move |id: String,
                          text: String,
                          action: UserTurnAction,
                          window: &mut Window,
                          cx: &mut gpui::App| { act(&(id, text, action), window, cx) },
                ))
            },
            // Cross-block spans (C8b): every turn gets its own held span,
            // and every event carries its turn's markdown source back, so
            // the fold slices the exact view the person dragged in.
            span_held: Rc::clone(&self.span_held),
            span_flash: {
                let flash = self.quote_flash_now();
                if flash.is_some() {
                    aui_motion::request_frame(window);
                }
                flash
            },
            span_event: {
                let changed = cx.listener(
                    |this: &mut Self,
                     (turn_id, source, event): &(String, String, SpanEvent),
                     _,
                     cx| {
                        this.apply_span(turn_id.clone(), source.clone(), event.clone(), cx);
                    },
                );
                Some(Rc::new(
                    move |turn_id: String,
                          source: String,
                          event: SpanEvent,
                          window: &mut Window,
                          cx: &mut gpui::App| { changed(&(turn_id, source, event), window, cx) },
                ))
            },
            tool_group: {
                let act = cx.listener(
                    |this: &mut Self, (key, intent): &(String, ToolGroupIntent), window, cx| {
                        this.tool_group_action(key.clone(), *intent, window, cx);
                    },
                );
                Some(Rc::new(
                    move |key: String, intent: ToolGroupIntent, window: &mut Window, cx: &mut gpui::App| {
                        act(&(key, intent), window, cx)
                    },
                ))
            },
            // A skill row's tap (D63): the name goes to the application as
            // an event, and the scope beside it comes from the `/` menu's
            // own cache for this workspace — the same catalog the page
            // shows, omitted when it knows no such skill.
            skill_scopes: {
                let mut scopes = std::collections::HashMap::new();
                for row in &self.menu_skills(cx) {
                    scopes.insert(row.name.clone(), crate::skills::scope_word(row.scope()).to_owned());
                }
                Rc::new(scopes)
            },
            open_skill: {
                let open = cx.listener(|_: &mut Self, name: &String, _, cx| {
                    cx.emit(crate::session::SessionEvent::OpenSkill { name: name.clone() });
                });
                Some(Rc::new(move |name: String, window: &mut Window, cx: &mut gpui::App| {
                    open(&name, window, cx)
                }))
            },
            // B12: the fold switch, read from the layout global (default
            // on), and the turn diff chip, out as a window-level event like the
            // skill tap above.
            fold_finished_turns: crate::layout::Layout::get(cx).fold_finished_turns,
            open_turn_diff: {
                let open = cx.listener(|_: &mut Self, id: &String, _, cx| {
                    cx.emit(crate::session::SessionEvent::OpenTurnChanges { turn_id: id.clone() });
                });
                Some(Rc::new(move |id: String, window: &mut Window, cx: &mut gpui::App| {
                    open(&id, window, cx)
                }))
            },
            // The hand-off marker's "Open the new session" and the
            // destination marker's back-link: session ids out to the
            // application as events, like the skill tap above — honoured
            // under `--replay` too, where they navigate rather than send.
            handoff: {
                let open = cx.listener(|_: &mut Self, id: &String, _, cx| {
                    cx.emit(crate::session::SessionEvent::HandoffOpenSession { destination: id.clone() });
                });
                let cancel = cx.listener(|_: &mut Self, id: &String, _, cx| {
                    cx.emit(crate::session::SessionEvent::HandoffCancel { card_id: id.clone() });
                });
                Some(crate::transcript::HandoffCards {
                    open: Rc::new(move |id: String, window: &mut Window, cx: &mut gpui::App| {
                        open(&id, window, cx)
                    }),
                    cancel: Rc::new(move |id: String, window: &mut Window, cx: &mut gpui::App| {
                        cancel(&id, window, cx)
                    }),
                })
            },
            // "Open the source session" rides the divider only when no
            // snapshot exists (the fallback divider, with its empty prefix):
            // with the carried turns on screen the back-link has nothing to
            // add, so a snapshot divider stands alone.
            handoff_back: self
                .rt(cx).handoff_origin
                .as_ref()
                .filter(|_| self.runtime.read(cx).handoff_prefix.is_empty())
                .map(|origin| {
                    let source = origin.source_session.clone();
                    let open = cx.listener(|_: &mut Self, id: &String, _, cx| {
                        cx.emit(crate::session::SessionEvent::HandoffOpenSource { source: id.clone() });
                    });
                    crate::transcript::HandoffBack {
                        source,
                        open: Rc::new(move |id: String, window: &mut Window, cx: &mut gpui::App| {
                            open(&id, window, cx)
                        }),
                    }
                }),
            // docs/90 10.5: a branch's first row links back to its source.
            open_source: {
                let open = cx.listener(|_: &mut Self, id: &String, _, cx| {
                    cx.emit(crate::session::SessionEvent::HandoffOpenSession { destination: id.clone() });
                });
                Some(Rc::new(move |id: String, window: &mut Window, cx: &mut gpui::App| open(&id, window, cx)))
            },
            // D51 live mirror, snapshotted once per frame from the window's
            // terminal host: empty in replays and tests, where there is no
            // host and cards render their folded result text.
            terminal_mirror: Rc::new(mirror),
            terminal_live: live,
            // Z6b: file-card headers shorten against this workspace.
            // Display only — the blocks keep their full targets.
            workspace_root: self.runtime.read(cx).workspace.clone(),
            // Q1b: first-seen tool-call starts for the live run rows,
            // stamped where applied deltas materialise below.
            sent: Rc::clone(&self.sent_pairs),
            open_attachment: {
                // D6 (docs/43 §4): an image tile opens the image view; any
                // other file reveals in Files.
                let open = cx.listener(|_: &mut Self, path: &String, _, cx| {
                    if crate::right::is_image_path(path) {
                        cx.emit(SessionEvent::OpenImage(PathBuf::from(path)));
                    } else {
                        cx.emit(SessionEvent::RevealPath { abs: PathBuf::from(path), highlight: None });
                    }
                });
                Some(Rc::new(move |path: String, window: &mut Window, cx: &mut gpui::App| open(&path, window, cx)))
            },
            scroll_to_turn: {
                let scroll = cx.listener(|this: &mut Self, (turn, words): &(String, String), _, cx| this.scroll_to_quote(turn, words, cx));
                Some(Rc::new(move |turn: String, words: String, window: &mut Window, cx: &mut gpui::App| scroll(&(turn, words), window, cx)))
            },
            tool_starts: Rc::clone(&self.tool_first_seen),
            // docs/82 6.4: "Undo turn" on the fold rows of the turns Undo
            // can act on now, and the note under an undone turn.
            undo_turn: self.rt(cx).undo_offered().map(|offered| {
                let ask = cx.listener(|this: &mut Self, turn_id: &String, _, cx| {
                    let asked = this.runtime.update(cx, |rt, cx| rt.ask_undo_turn(turn_id, cx));
                    if let Err(why) = asked {
                        crate::baaz_log!("undo: {why}");
                    }
                });
                let tap: crate::transcript::CardHandler = Rc::new(move |id: String, window: &mut Window, cx: &mut gpui::App| ask(&id, window, cx));
                (offered, tap)
            }),
            undone: self.rt(cx).undone_notes(),
            find_marks: self.find_marks_for_frame(cx),
        }
    }

    /// Look at the running terminal cards until they read otherwise than
    /// `drawn`, then redraw once; the next frame looks on from what it drew.
    pub(crate) fn watch_terminal_mirror(&mut self, drawn: Rc<std::collections::HashMap<String, transcript::TerminalMirror>>, cx: &mut Context<Self>) {
        self.terminal_tick = Some(cx.spawn(async move |this, cx| {
            let mut looks = 0;
            loop {
                cx.background_executor().timer(terminal_mirror_pace(looks)).await;
                looks += 1;
                let same = this.update(cx, |this, cx| {
                    let same = this.terminal_mirror_snapshot(cx).0 == *drawn;
                    if !same {
                        this.terminal_tick = None;
                        cx.notify();
                    }
                    same
                });
                if !same.unwrap_or(false) {
                    break;
                }
            }
        }));
    }

    /// One frame's D51 live mirror: every lone terminal card's block text
    /// from the window's terminal host, plus whether any of it still runs.
    ///
    /// The scan walks the cached turns (what the frame renders), matches
    /// each terminal card to its tab's block by command — the last block
    /// with the card's command, else the tab's last block — and takes the
    /// block's last [`crate::transcript::TERMINAL_MIRROR_LINES`] lines.
    /// Grouped members keep their folded text: the group card owns no
    /// per-call mirror slot.
    fn terminal_mirror_snapshot(
        &self,
        cx: &gpui::App,
    ) -> (std::collections::HashMap<String, crate::transcript::TerminalMirror>, bool) {
        let mut mirror = std::collections::HashMap::new();
        let mut live = false;
        let Some(host) = &self.terminal_host else { return (mirror, live) };
        let host = host.read(cx);
        for turn in self.cached_turns.iter() {
            for block in turn.blocks() {
                let aui_protocol::Block::ToolCall { id, kind, verb, target, .. } = block else {
                    continue;
                };
                if !matches!(kind, aui_protocol::ToolKind::Shell)
                    || (verb != crate::transcript::TERMINAL_RUNNING_VERB
                        && verb != crate::transcript::TERMINAL_RAN_VERB)
                {
                    continue;
                }
                let Some(tab) = crate::transcript::terminal_tab_id(target) else { continue };
                let Some(tab_handle) = host.get(&tab) else { continue };
                let command = crate::transcript::terminal_command(target);
                let session = tab_handle.session.read(cx);
                let blocks = session.blocks();
                let index = blocks
                    .iter()
                    .rposition(|term_block| term_block.command.trim() == command.trim())
                    .or_else(|| blocks.len().checked_sub(1));
                let Some(index) = index else { continue };
                let running = blocks.get(index).is_some_and(|term_block| term_block.running());
                let lines = session
                    .block_text(index)
                    .map(|text| {
                        let lines: Vec<String> =
                            text.lines().map(str::to_owned).collect();
                        let skip = lines.len().saturating_sub(crate::transcript::TERMINAL_MIRROR_LINES);
                        lines.into_iter().skip(skip).collect()
                    })
                    .unwrap_or_default();
                live = live || running;
                mirror.insert(
                    id.clone(),
                    crate::transcript::TerminalMirror { lines, live: running },
                );
            }
        }
        (mirror, live)
    }

    /// Bring the virtual list in step with the cache.
    ///
    /// One item per row (a block, a bubble, a silent footer), never per
    /// turn: gpui lays a visible item out whole every frame, and a real turn
    /// can run to hundreds of blocks, so per-turn items cost a frame what
    /// the biggest visible turn cost — 8 ms p90 on a real session, past a
    /// 120 Hz budget.
    ///
    /// Heights: an unmeasured row with no hint counts as 0 px in the list's
    /// sum tree, so an upward flick over such rows clamps at the head and
    /// teleports there (H2). Every row therefore carries a hint until it is
    /// measured — on the first fill, after every history page (the
    /// 2026-09-12 fix hinted the first fill only), and again after gpui
    /// forgot every height on a width change. The splice is the changed
    /// range only: the rows above the first turn whose row count changed
    /// keep their measurements. A pure append (a streaming block) measures
    /// the new tail and nothing else; a page landing during the backfill
    /// re-hints instead, because a thousand events of unhinted rows above a
    /// tail-pinned reader is exactly the H2 stack.
    pub(super) fn sync_virtual_list(&mut self, counts: &[(String, usize)], cx: &gpui::App) {
        let count: usize = counts.iter().map(|(_, n)| n).sum();
        // Rows above the first turn a refresh rebuilt since the last sync
        // are unchanged, so only the rebuilt suffix is compared and copied
        // (perf P1: a 3,000-turn transcript compared and cloned every id
        // string per streamed chunk). No rebuild since: nothing to compare.
        let shared = counts.len().min(self.synced_counts.len());
        let hint = self.rows_changed_from.take().unwrap_or(shared).min(shared);
        let same_rows = hint
            + counts[hint..shared]
                .iter()
                .zip(self.synced_counts[hint..shared].iter())
                .take_while(|(a, b)| a == b)
                .count();
        let changed = count != self.list_len || same_rows != counts.len() || counts.len() != self.synced_counts.len();
        // Never re-anchor under a gesture. While one is in
        // flight no `reset` runs and the tail does not re-engage; whatever
        // is owed lands on the first frame after it lapses.
        let gesture = self.gesture_active();
        if changed {
            let old = self.list_len;
            // The first row of the first turn whose `(id, rows)` differs from
            // what the list was last synced to; everything before it is
            // unchanged and stays measured.
            let same = same_rows;
            let mut from: usize = counts.iter().take(same).map(|(_, n)| n).sum();
            // A turn that only gained rows keeps the ones it had: replacing
            // the row a reader stands in throws them to the turn's top
            // (F-256). Visible rows are laid out afresh every frame anyway.
            if let (Some((id, rows)), Some((old_id, old_rows))) = (counts.get(same), self.synced_counts.get(same)) {
                if id == old_id && rows > old_rows {
                    from += old_rows;
                }
            }
            self.list_len = count;
            self.synced_counts.truncate(same);
            self.synced_counts.extend_from_slice(&counts[same..]);
            if old == 0 || self.runtime.read(cx).loading_history {
                if gesture {
                    // The count still moves (a splice never resets), but the
                    // re-hint waits: new rows ride no hint for a few frames
                    // rather than paying a `reset`'s dropped wheel events
                    // mid-gesture.
                    self.list_state.splice(from..old, count - from);
                    self.rehint_deferred = true;
                } else {
                    self.rehint_rows(count);
                    self.note_trace_rehint();
                }
            } else {
                self.list_state.splice(from..old, count - from);
            }
        } else if std::mem::take(&mut self.rehint) {
            if gesture {
                self.rehint_deferred = true;
            } else {
                self.rehint_rows(count);
                self.note_trace_rehint();
            }
        }
        if !gesture && std::mem::take(&mut self.rehint_deferred) {
            self.rehint_rows(count);
            self.note_trace_rehint();
        }
        // Tail-follow re-engages only at the end, and never under a gesture:
        // a downward flick the reader started stays theirs until it lapses.
        // A swallowed `follow` is re-raised by the next fold change.
        // Where the list stood before this sync (`transcript_list` reads it
        // first): a splice above leaves rows of unknown height, and asking
        // after it reads every reader as at the end (F-256).
        if std::mem::take(&mut self.follow) && !gesture && self.at_end_before {
            self.list_state.scroll_to_end();
        }
    }

    /// Give every unmeasured row a hint, keeping measured heights (they
    /// become their own hints) and the scroll position. `reset` drops the
    /// scroll position and the wheel events until the next paint, so the
    /// position is put back by hand; one frame of dropped wheel events is the
    /// price, paid only on a page landing or a width change.
    ///
    /// The hint stays uniform: gpui-pre 0.3.3 exposes no
    /// per-item hint — `ListItem` is a private enum, and `splice` and
    /// `splice_focusable` both build `Unmeasured { size_hint: None }`, so
    /// only `reset_with_uniform_height` can hint at all. Per-kind estimates
    /// would need a gpui fork, which the round rules out.
    fn rehint_rows(&mut self, count: usize) {
        let at_end = self.at_end_before;
        let top = self.list_state.logical_scroll_top();
        self.list_state.reset_with_uniform_height(count, px(ROW_HEIGHT_HINT));
        if at_end {
            self.list_state.scroll_to_end();
        } else if top.item_ix < count {
            self.list_state.scroll_to(top);
        }
    }

    /// The list's laid-out width, reported once per frame from the wrapper's
    /// prepaint. A change means gpui has just dropped every row height and
    /// hint; the next sync re-hints.
    ///
    /// The layout that just ran at the new width reflowed the visible rows
    /// (a narrower list wraps them taller) under the anchor the last layout
    /// left, so a list that stood at its end before it is now short of it:
    /// the tail, and the progress row in it, slid under the composer (task
    /// 5.9, `right-changes-full`: 36 px, the approval footer's wrapped
    /// line). Only the re-hint put it back, and the re-hint runs in a
    /// render that nothing asked for: this report comes from inside a draw,
    /// where a notify is lost, and the column is cached — a capture's hand-
    /// drawn frames, or a window with its frame source stopped, kept the
    /// short list for good. So an owed re-hint asks for the render past the
    /// draw ([`Self::note_end_after_layout`], reported right after this),
    /// and the end is pinned here from where the list stood before this
    /// layout, never from where the reflow left it.
    pub(super) fn note_list_width(&mut self, width: f32) {
        if self.list_width.is_some_and(|last| (last - width).abs() > 0.5) {
            self.rehint = true;
            if self.at_end_before && !self.gesture_active() {
                self.follow = true;
                self.list_state.scroll_to_end();
            }
        }
        self.list_width = Some(width);
    }

    /// The list's viewport height, reported with its width: a change under
    /// a list that stood at its end keeps it there.
    pub(super) fn note_list_height(&mut self, height: f32, cx: &mut Context<Self>) {
        let changed = self.list_height.is_some_and(|last| (last - height).abs() > 0.5);
        self.list_height = Some(height);
        if changed && self.at_end_before {
            self.jump_list(super::ListJump::Tail, cx);
        }
    }

    /// Whether the list stands at its end changed while it laid out: this
    /// frame's needs-you banner and `SeenToEnd` were decided from the
    /// position before the layout (`at_end_before`), so draw once more.
    /// A jump that lands while rows are still unmeasured reads "at the end"
    /// (gpui answers `None`) and, with nothing else to wake the window, the
    /// banner pointing at a waiting card above never came (the
    /// `transcript-full-top` capture flake). Deferred: a notify made inside
    /// the draw is dropped.
    ///
    /// A re-hint owed by a width change ([`Self::note_list_width`]) asks
    /// for the same deferred draw: it runs in a render, and a cached column
    /// is rendered only when something asks.
    ///
    /// docs/90 F-320: a row at the end can grow in a layout no sync asked
    /// for (an approval card opening to its full height, a fold's own
    /// animation). While a turn runs, a list that stood at its end before
    /// that layout is pinned back; a person's own scroll or fold is not.
    pub(super) fn note_end_after_layout(&mut self, cx: &mut Context<Self>) {
        if self.at_end_before
            && self.list_height.is_some()
            && !self.at_transcript_end()
            && !self.gesture_active()
            && self.runtime.read(cx).working()
        {
            self.follow = true;
            self.list_state.scroll_to_end();
        }
        if self.rehint || self.at_transcript_end() != self.at_end_before {
            let view = cx.entity().downgrade();
            cx.defer(move |cx| {
                let _ = view.update(cx, |_, cx| cx.notify());
            });
        }
    }

    /// The virtualised list itself, built from the cache and nothing else.
    pub(super) fn transcript_list(&mut self, folds: Folds, quote_bar: Option<gpui::AnyElement>, cx: &mut Context<Self>) -> AnyElement {
        // The turn's progress, inline under the last message (owner
        // 2026-10-14, after Claude Desktop): it scrolls with the transcript
        // instead of standing pinned over the composer.
        let progress = self.inline_progress(cx);
        // Whether the list stood at its end as this frame began (see
        // `note_list_height`). Arriving there is the person reading the
        // session to its end: tell the application, outside this draw (an
        // event made inside it would ride the same lost-effect path as an
        // in-draw notify).
        let was_at_end = self.at_end_before;
        self.at_end_before = self.at_transcript_end();
        if self.at_end_before && !was_at_end && !self.runtime.read(cx).loading_history {
            let view = cx.entity().downgrade();
            cx.defer(move |cx| {
                let _ = view.update(cx, |_, cx| cx.emit(SessionEvent::SeenToEnd));
            });
        }
        // The list's end clears the floating band and the stack above it.
        let tail_h = super::TAIL_SPACER_H + self.bottom_inset + self.stack_h.get();
        let counts = std::mem::take(&mut self.row_counts);
        self.sync_virtual_list(&counts, cx);
        self.row_counts = counts;
        let last_turn = self.cached_turns.len().saturating_sub(1);
        let last_row = self.rows.len().saturating_sub(1);
        // `Rc` clones: O(1). Only visible rows are built below.
        let turns = self.cached_turns.clone();
        let rows = self.rows.clone();
        // Read before the `'static` row closure below: replayed history
        // draws settled while nothing is live (see the `settled` flag).
        let idle = !self.runtime.read(cx).working();
        // docs/90 1.4: the turn drawing the running work, by id — a running
        // turn that a steer bubble follows is still live, never folded.
        let live_turn = self.runtime.read(cx).live_turn_id();
        let folds = Rc::new(folds);
        let width_report = cx.entity().downgrade();
        // The wrapper is a flex column so the virtual list's own
        //  resolves to the leftover centre height; without it the
        // list lays out at zero height and paints nothing. It carries
        // the pre-virtualised transcript's own gutters (pt/px/pb) because
        // the list items themselves are full-bleed rows; the px step is
        // the same TRANSCRIPT_PAD_X the status and banner rows use, so
        // the turns line up with them. The list itself sits in the centred
        // measure wrapper, so turns are capped at TRANSCRIPT_MEASURE.
        div()
            .w_full()
            .flex_1()
            .min_h(px(0.0))
            .flex()
            .flex_col()
            .px(px(TRANSCRIPT_PAD_X))
            // No bottom padding: the list runs to the column's edge, under
            // the floating composer; its tail row carries the inset.
            .key_context(TRANSCRIPT_CONTEXT)
            // The quote flow (docs/43 §0): the press and the release in the
            // transcript place the selection bar.
            .capture_any_mouse_down(cx.listener(|this: &mut Self, e: &gpui::MouseDownEvent, _, _| {
                this.quote_press = Some(e.position);
                this.quote_dismiss = this.quote_anchor.is_some();
                this.quote_anchor = None;
            }))
            .capture_any_mouse_up(cx.listener(|this: &mut Self, e: &gpui::MouseUpEvent, _, cx| {
                this.note_quote_release(e.position, cx);
            }))
            .on_mouse_up(gpui::MouseButton::Left, cx.listener(|this: &mut Self, _: &gpui::MouseUpEvent, _, cx| {
                this.dismiss_quote_on_click(cx);
            }))
            .on_children_prepainted({
                let view = cx.entity().downgrade();
                move |bounds, _, cx| {
                    if let Some(first) = bounds.first().copied() {
                        let _ = view.update(cx, |v, _| v.transcript_bounds = Some(first));
                    }
                }
            })
            // The wheel is taken over the whole column, margins included —
            // on the 760 px measure alone, a wheel beside the text scrolled
            // nothing (owner 2026-10-15). Positioned, so the capture's
            // absolute canvas spans this box.
            .relative()
            .child(wheel_capture(cx))
            .child(
                div()
                    .w_full()
                    .flex_1()
                    .min_h(px(0.0))
                    .flex()
                    .flex_col()
                    // The measure plus the quiet rows' bleed on each side:
                    // the list clips its rows to this box, and on the bare
                    // measure it cut the rows' rounded hover ends off square
                    // (owner 2026-10-15). Every row pads back in by the bleed,
                    // so text sits on the measure exactly as before.
                    .max_w(px(TRANSCRIPT_MEASURE + 2.0 * aui::transcript::QUIET_ROW_BLEED))
                    .mx_auto()
                    // `relative` is load-bearing for `wheel_capture` below:
                    // its canvas is absolute and `size_full`, and an absolute
                    // box resolves against its nearest *positioned* ancestor.
                    // Without a positioned wrapper here that ancestor is the
                    // window, and the transcript's wheel handler would sit
                    // over the sidebar and the composer too — taking their
                    // scroll events and scrolling the transcript instead.
                    .relative()
                    // The list's width, for the re-hint after a change.
                    .on_children_prepainted(move |bounds, _, cx| {
                        if let Some(first) = bounds.first() {
                            let width = f32::from(first.size.width);
                            let height = f32::from(first.size.height);
                            let _ = width_report.update(cx, |view, cx| {
                                view.note_list_width(width);
                                view.note_list_height(height, cx);
                                view.note_end_after_layout(cx);
                            });
                        }
                    })
                    // D7. The wheel accumulates on the view here, in the
                    // capture phase, and never reaches `list()`'s own handler;
                    // `render_transcript` drains the sum into one `scroll_by`
                    // per frame.
                    //
                    // `list()` accumulates a frame's wheel deltas with
                    // `ScrollDelta::coalesce` and applies the running sum
                    // against the offset it captured at paint. `coalesce`
                    // *overrides* instead of summing when the two signs
                    // differ, and `0.0f32.signum()` is `+1.0` — so a
                    // `scrollingDeltaY == 0.0` sample, which AppKit emits
                    // constantly (the MayBegin/Began pair, a finger-down
                    // pause, the momentum tail), throws away everything
                    // accumulated so far whenever the travel is negative, and
                    // nothing when it is positive. Measured on the 300-turn
                    // capture: a six-event burst with one zero in it kept
                    // 432 px of 864 scrolling up and all 864 scrolling down.
                    // That is the "visibly stepped" scrolling the
                    // measurement showed, and it is asymmetric by direction.
                    //
                    // `scroll_by` is what every other scrollable surface in
                    // the app already does — gpui's `div` adds each event's
                    // own delta to the offset as it arrives — so the
                    // transcript now moves by the same arithmetic as the
                    // sidebar, the menus and the palettes. The hitbox is
                    // gpui's own, so an overlay above the transcript takes the
                    // wheel instead of us; `line_height` matches `div`'s
                    // conversion for a real mouse wheel, where `list()` used a
                    // hardcoded 20 px; and a gesture that is more horizontal
                    // than vertical is left alone, so a wide markdown table
                    // still scrolls sideways.
                    .child(
                        list(self.list_state.clone(), move |ix, window, cx| {
                            // One item per row of a turn: only visible rows are
                            // built and laid out per frame, so per-frame cost
                            // stays bounded by what is on screen, not by the
                            // size of the turns on screen. The 8 px gap between
                            // a turn's blocks is the design's `.grp2{gap:8px}`;
                            // the 16 px below each turn's last row is the
                            // transcript column's `.tr{gap:16px}`.
                            let Some(&(turn_ix, row)) = rows.get(ix) else {
                                return div().into_any_element();
                            };
                            let Some(turn) = turns.get(turn_ix) else {
                                // The trailing spacer below the final block
                                // (P7): the one row no turn owns. Anything
                                // else unresolvable is an empty row, as
                                // before.
                                if turn_ix == turns.len() {
                                    let tail = div()
                                        .w_full()
                                        .px(px(aui::transcript::QUIET_ROW_BLEED))
                                        .pb(px(tail_h))
                                        .debug_selector(|| "transcript-tail".into());
                                    return match &progress {
                                        Some(progress) => tail.child(progress.row(cx)).into_any_element(),
                                        None => tail.into_any_element(),
                                    };
                                }
                                return div().into_any_element();
                            };
                            let last_of_turn = ix == last_row || rows.get(ix + 1).is_some_and(|(t, _)| *t != turn_ix);
                            let mut item = div().w_full().px(px(aui::transcript::QUIET_ROW_BLEED)).pb(px(if last_of_turn { TURN_GAP } else { BLOCK_GAP }));
                            if ix == 0 {
                                item = item.pt(px(TRANSCRIPT_PAD_TOP));
                            }
                            // Under the deterministic flag every turn draws settled:
                            // the newest turn's reveal (fade + rise) never lands on
                            // the same frame twice. And a turn draws settled
                            // whenever nothing is live: replayed history on a
                            // reopened session is finished work, not a turn
                            // still arriving — leaving the last turn on its
                            // entrance animation dimmed the reply, its
                            // actions and its meta row forever.
                            let is_live = match &live_turn {
                                Some(live) => turn.id() == live.as_str(),
                                None => turn_ix == last_turn,
                            };
                            let settled = !is_live || crate::runtime::captures() || idle;
                            let item = item.child(transcript::turn_row(turn, row, settled, &folds, window, cx));
                            // docs/82 6.4: an undone turn ends in its note.
                            match folds.undone.get(turn.id()).filter(|_| last_of_turn) {
                                Some(note) => item.child(transcript::undone_note(note, cx)).into_any_element(),
                                None => item.into_any_element(),
                            }
                        })
                        .flex_1()
                        .into_any_element(),
                    )
            )
            .children(quote_bar)
            .into_any_element()
    }

    /// The centre while history is still paging in: an empty pane that
    /// keeps its height, so the composer stays docked and the status row
    /// above it ("Loading history…", `render_status`) is the one indicator.
    /// Never the "New session" empty state.
    pub(super) fn loading_row() -> AnyElement {
        div().w_full().flex_1().min_h(px(0.0)).into_any_element()
    }

    /// Re-snapshot what `render_transcript` reads every frame: the turn list
    /// and the truncated-output map.
    ///
    /// The fold owns the fetch handle (`outputRef`); this view owns the
    /// result. Called when the fold changes (length drift or `follow`), never
    /// per frame, so steady-state frames share one `Rc`.
    pub(crate) fn refresh_render_cache(&mut self, cx: &mut gpui::App) {
        // Settings › General › "Fold finished turns", from the layout global.
        let fold = crate::layout::Layout::get(cx).fold_finished_turns;
        // The fold names the turns it wrote since the last refresh (perf
        // P1, docs/51 #6). Taken once: both paths below read the same set.
        let dirty = self
            .runtime
            .update(cx, |rt, _| if rt.store.session().is_some() { rt.store.take_dirty() } else { None });
        if let Some(dirty) = dirty.as_ref() {
            if self.refresh_render_suffix(dirty, fold, cx) {
                return;
            }
        }
        self.refresh_render_full(dirty, fold, cx);
    }

    #[cfg(feature = "probe")]
    /// How many turns the render cache holds (`--perf-turn`).
    pub(crate) fn cached_turn_count(&self) -> usize {
        self.cached_turns.len()
    }

    #[cfg(feature = "probe")]
    /// The newest assistant turn's last text block as the render cache
    /// holds it: the markdown the transcript draws for a streaming answer
    /// (`--perf-turn`).
    pub(crate) fn last_answer_text(&self) -> String {
        self.cached_turns
            .iter()
            .rev()
            .find_map(|turn| match &**turn {
                Turn::Assistant { blocks, .. } => blocks.iter().rev().find_map(|block| match block {
                    Block::Text { text, .. } => Some(text.clone()),
                    _ => None,
                }),
                _ => None,
            })
            .unwrap_or_default()
    }

    /// The whole-transcript refresh: every turn reconsidered, every row
    /// counted. What a fresh session, a handoff view, a removed turn or a
    /// toggle takes; streaming takes [`Self::refresh_render_suffix`].
    fn refresh_render_full(&mut self, dirty: Option<HashSet<String>>, fold: bool, cx: &gpui::App) {
        if self.runtime.read(cx).store.session().is_some() {
            // Only the turns that changed are copied. The rest hand back the
            // `Rc` the previous snapshot already held, so a streaming chunk
            // costs one turn's clone rather than the transcript's
            // (finding `performance-4`). The comparison is what makes it
            // safe without a dirty list: an unequal turn is always re-cloned,
            // whatever produced the change.
            // Every fold turn the dirty set leaves out is the snapshot's own
            // `Rc`, taken without comparing it (the deep compare was 2.1 ms a
            // refresh at 3,000 turns). `None` — a fresh or re-folded session
            // — compares everything, as before. Exactness is pinned by
            // the Muse fold's every-capture dirty-set test, and debug builds
            // re-check every reuse below.
            let mut held: HashMap<&str, &Rc<Turn>> = HashMap::with_capacity(self.cached_turns.len());
            for turn in self.cached_turns.iter() {
                held.insert(turn.id(), turn);
            }
            // The visible transcript: the view-side handoff prefix, exactly
            // one divider, then the fold's own turns with the pack's user
            // bubble and the pack's acknowledgement hidden (the divider
            // stands for both). The prefix and the divider never enter the
            // fold, so provider deltas never touch them — and both hidden
            // turns stay in history, only undrawn.
            let empty: &[Turn] = &[];
            let own: &[Turn] =
                self.runtime.read(cx).store.session().map(|s| s.turns.as_slice()).unwrap_or(empty);
            let hidden = crate::handoff_snapshot::first_pack_user_id(
                own,
                self.runtime.read(cx).handoff_pack_full.as_deref(),
                self.runtime.read(cx).handoff_pack_display.as_deref(),
            );
            self.handoff_pack_hidden = hidden.clone();
            let hidden_reply =
                hidden.as_deref().and_then(|id| crate::handoff_snapshot::pack_acknowledgement_id(own, id));
            self.handoff_pack_reply_hidden = hidden_reply.clone();
            // `true` marks a fold turn (the dirty set speaks for it); the
            // view-side prefix and divider always compare.
            let visible: Vec<(&Turn, bool)> = self
                .rt(cx).handoff_prefix
                .iter()
                .map(|rc| (rc as &Turn, false))
                .chain(self.runtime.read(cx).handoff_divider.iter().map(|rc| (rc as &Turn, false)))
                .chain(
                    own.iter()
                        .filter(|turn| {
                            hidden.as_deref() != Some(turn.id()) && hidden_reply.as_deref() != Some(turn.id())
                        })
                        .map(|turn| (turn, true)),
                )
                .collect();
            let turns: Vec<Rc<Turn>> = visible
                .into_iter()
                .map(|(turn, from_fold)| {
                    let clean = from_fold && dirty.as_ref().is_some_and(|dirty| !dirty.contains(turn.id()));
                    match held.get(turn.id()) {
                        Some(previous) if clean => {
                            debug_assert!(***previous == *turn, "turn {} changed but the fold did not mark it", turn.id());
                            Rc::clone(previous)
                        }
                        Some(previous) if ***previous == *turn => Rc::clone(previous),
                        _ => Rc::new(turn.clone()),
                    }
                })
                .collect();
            self.cached_turns = Rc::new(turns);
            // D4: what each user turn was sent with, paired by text.
            let mut pairs = HashMap::new();
            crate::sent::pair_from(&self.cached_turns, &self.runtime.read(cx).sent_items, 0, &mut self.sent_cursors, &mut pairs);
            self.sent_pairs = Rc::new(pairs);
            self.sent_cursor_items = self.runtime.read(cx).sent_items.len();
            // Q1b: first-seen wall times for tool calls, on the frame's
            // own clock — the live run rows tick from these, never from
            // summed durations.
            let now_ms = self.frame_clock_ms(0);
            transcript::refresh_tool_starts(&self.cached_turns, &mut self.tool_first_seen, now_ms);
        }
        // The list's rows, one per block, and the per-turn counts the next
        // `sync_virtual_list` diffs against — plus one trailing spacer below
        // the final block, so the last block never sits against the status
        // row or a banner. A real list item (not padding), hinted like any
        // row, so the virtual list's measurement rules hold: it counts in
        // the totals, splices and hints exactly like a block row, and
        // renders as one fixed-height row (`TAIL_SPACER_H`) in
        // `transcript_list`.
        self.row_counts.clear();
        Rc::make_mut(&mut self.rows).clear();
        self.rebuild_rows_from(0, fold, cx);
        self.suffix_inputs = Some((self.toggled_gen, fold));
        self.refresh_card_state(0, cx);
    }

    /// Bring `rows` and `row_counts` up to date from turn `from` on, keeping
    /// everything before it: one item per block row through the shared slot
    /// mapping, the same settled rule the list renderer draws with (only
    /// the live tail draws live rows), plus one trailing spacer below the
    /// final block so it never sits against the status row or a banner — a
    /// real, hinted list item that renders as one fixed-height row
    /// (`TAIL_SPACER_H`) in `transcript_list`. Each turn's count is
    /// memoised against its snapshot `Rc` (see `row_memo`).
    fn rebuild_rows_from(&mut self, from: usize, fold: bool, cx: &gpui::App) {
        // Everything above `from` keeps its rows: the offset is what is left
        // once the tail's rows (and the spacer) come off — summed over the
        // tail, never the prefix, so a chunk at 3,000 turns adds 3 counts,
        // not 3,000 (speed S4).
        let offset: usize = if from == 0 {
            0
        } else if self.row_counts.len() >= from {
            let tail: usize = self.row_counts[from..].iter().map(|(_, n)| n).sum();
            self.rows.len().saturating_sub(tail)
        } else {
            self.row_counts.iter().map(|(_, n)| n).sum()
        };
        let last_turn = self.cached_turns.len().saturating_sub(1);
        let live_tail = self.runtime.read(cx).working() && !crate::runtime::captures();
        // docs/90 1.4: live by the running turn's id, not by being last.
        let live_turn = self.runtime.read(cx).live_turn_id();
        self.row_counts.truncate(from);
        let rows = Rc::make_mut(&mut self.rows);
        rows.truncate(offset);
        for (turn_ix, turn) in self.cached_turns.iter().enumerate().skip(from) {
            let is_live = match &live_turn {
                Some(live) => turn.id() == live.as_str(),
                None => turn_ix == last_turn,
            };
            let settled = !is_live || !live_tail;
            let inputs = (settled, self.toggled_gen, fold);
            let n = match self.row_memo.get(turn.id()) {
                Some(hit) if Rc::ptr_eq(&hit.turn, turn) && hit.inputs == inputs => hit.rows,
                _ => {
                    let n = transcript::turn_mapped_rows(turn, settled, &self.toggled, fold);
                    self.row_memo.insert(turn.id().to_owned(), RowMemo { turn: Rc::clone(turn), inputs, rows: n });
                    n
                }
            };
            rows.extend((0..n).map(|row| (turn_ix, row)));
            self.row_counts.push((turn.id().to_owned(), n));
        }
        rows.push((self.cached_turns.len(), 0));
        self.row_counts.push((TAIL_SPACER_ID.to_owned(), 1));
        // A turn the session no longer has leaves the memo with the full
        // refresh (the only path a removal takes).
        if from == 0 {
            let live: HashSet<&str> = self.cached_turns.iter().map(|turn| turn.id()).collect();
            self.row_memo.retain(|id, _| live.contains(id.as_str()));
        }
        self.rows_changed_from = Some(self.rows_changed_from.map_or(from, |earlier| earlier.min(from)));
    }

    /// The streaming refresh: a fold change confined to the last few turns
    /// rebuilds from the first changed turn and keeps everything above it
    /// — turns, rows, counts, tool clocks — instead of re-walking a 3,000-
    /// turn transcript per chunk (perf P1: 6.7 ms → see docs/51). `false`
    /// means "not this kind of change": the caller runs the full refresh
    /// with the same dirty set.
    fn refresh_render_suffix(&mut self, dirty: &HashSet<String>, fold: bool, cx: &gpui::App) -> bool {
        /// More changed turns than this is a page or a replay, not a stream.
        const SUFFIX_LIMIT: usize = 64;
        // A handoff view interleaves view-side turns and hides two of the
        // fold's: the full refresh owns that mapping.
        if !self.runtime.read(cx).handoff_prefix.is_empty()
            || self.runtime.read(cx).handoff_divider.is_some()
            || self.runtime.read(cx).handoff_pack_full.is_some()
            || self.handoff_pack_hidden.is_some()
            || self.handoff_pack_reply_hidden.is_some()
        {
            return false;
        }
        // A toggle or the fold switch can change any turn's rows.
        if self.suffix_inputs != Some((self.toggled_gen, fold)) {
            return false;
        }
        let Some(session) = self.runtime.read(cx).store.session() else { return false };
        let own = &session.turns;
        let old_len = self.cached_turns.len();
        if old_len == 0 || own.len() < old_len || self.row_counts.len() != old_len + 1 {
            return false;
        }
        // The first changed turn, from the tail: a dirty id the session no
        // longer has is a removal, which the full refresh owns.
        let mut first = own.len();
        let mut found = 0usize;
        for (ix, turn) in own.iter().enumerate().rev() {
            if found == dirty.len() {
                break;
            }
            if dirty.contains(turn.id()) {
                found += 1;
                first = ix;
            }
        }
        if found != dirty.len() {
            return false;
        }
        // The old last turn too: a new turn after it, or a busy flip,
        // changes its settled rows.
        let from = first.min(old_len - 1);
        if own.len() - from > SUFFIX_LIMIT {
            return false;
        }
        if from > 0 && own[from - 1].id() != self.cached_turns[from - 1].id() {
            return false;
        }
        // Keep the prefix in place: only the tail is cut and rebuilt (a
        // shared snapshot is cloned once by `make_mut`, as before; an
        // unshared one costs the suffix alone).
        let cached = Rc::make_mut(&mut self.cached_turns);
        let tail_old: Vec<Rc<Turn>> = cached.split_off(from);
        cached.reserve(own.len() - from);
        for turn in &own[from..] {
            let previous = tail_old.iter().find(|old| old.id() == turn.id());
            cached.push(match previous {
                Some(previous) if !dirty.contains(turn.id()) => {
                    debug_assert!(**previous == *turn, "turn {} changed but the fold did not mark it", turn.id());
                    Rc::clone(previous)
                }
                Some(previous) if **previous == *turn => Rc::clone(previous),
                _ => Rc::new(turn.clone()),
            });
        }
        // D4 pairs: re-paired from `from` only, unless what was sent moved
        // (a new item can pair an older turn), which re-pairs everything.
        if self.sent_cursor_items == self.runtime.read(cx).sent_items.len() && self.sent_cursors.len() > from {
            let pairs = Rc::make_mut(&mut self.sent_pairs);
            for turn in &tail_old {
                pairs.remove(turn.id());
            }
            crate::sent::pair_from(&self.cached_turns, &self.runtime.read(cx).sent_items, from, &mut self.sent_cursors, pairs);
        } else {
            let mut pairs = HashMap::new();
            crate::sent::pair_from(&self.cached_turns, &self.runtime.read(cx).sent_items, 0, &mut self.sent_cursors, &mut pairs);
            self.sent_pairs = Rc::new(pairs);
            self.sent_cursor_items = self.runtime.read(cx).sent_items.len();
        }
        let now_ms = self.frame_clock_ms(from);
        transcript::note_tool_starts(&self.cached_turns[from..], &mut self.tool_first_seen, now_ms);
        self.rebuild_rows_from(from, fold, cx);
        self.refresh_card_state(from, cx);
        true
    }

    /// [`transcript::transcript_now_ms`] over the cached turns, resumed at
    /// turn `from`: under the deterministic flag the clock is the newest
    /// turn timestamp, kept as a prefix maximum so a streaming refresh
    /// walks only the turns it rebuilt (speed S4); otherwise wall time.
    fn frame_clock_ms(&mut self, from: usize) -> u64 {
        if !crate::runtime::clock().is_frozen() {
            return transcript::transcript_now_ms(&self.cached_turns);
        }
        let from = if self.ts_prefix.len() > from { from } else { 0 };
        self.ts_prefix.truncate(from + 1);
        if self.ts_prefix.is_empty() {
            self.ts_prefix.push(0);
        }
        let mut newest = self.ts_prefix[from];
        for turn in self.cached_turns.iter().skip(from) {
            newest = newest.max(turn.timestamp().unwrap_or(0));
            self.ts_prefix.push(newest);
        }
        if newest == 0 {
            transcript::transcript_now_ms(&[])
        } else {
            newest
        }
    }

    /// The frame's clock, read without walking the transcript: under the
    /// deterministic flag the newest turn timestamp is the last refresh's
    /// prefix maximum ([`Self::frame_clock_ms`] runs wherever
    /// `cached_turns` is written, so a prefix one longer than the cache is
    /// its own); otherwise wall time. docs/90 6.8: `fold_intents` walked
    /// every turn per frame for this, a cost that grew with the session.
    fn frame_now_ms(&self) -> u64 {
        if crate::runtime::clock().is_frozen() && self.ts_prefix.len() == self.cached_turns.len() + 1 {
            return match self.ts_prefix.last().copied() {
                Some(newest) if newest > 0 => newest,
                _ => transcript::transcript_now_ms(&[]),
            };
        }
        transcript::transcript_now_ms(&self.cached_turns)
    }

    /// The per-refresh card facts: the newest pending approval, which open
    /// card fields still wait, and each shell call's full-output state.
    ///
    /// The block walk covers turns `from..` only and keeps the
    /// [`CardSite`]s above it (speed S4: the whole-transcript walk was
    /// 0.79 ms a chunk at 3,000 turns, more than everything else a chunk
    /// costs); the summary then reads the sites, which are the few turns
    /// holding a pending card, an open question or a shell call.
    fn refresh_card_state(&mut self, from: usize, cx: &gpui::App) {
        let keep = self.card_sites.partition_point(|site| site.turn_ix < from);
        self.card_sites.truncate(keep);
        for (turn_ix, turn) in self.cached_turns.iter().enumerate().skip(from) {
            let mut site = CardSite { turn_ix, turn_id: turn.id().to_owned(), ..CardSite::default() };
            for block in turn.blocks() {
                match block {
                    Block::Approval { id, state: aui_protocol::ApprovalState::Pending, choices, .. } => {
                        site.pending.push((id.clone(), choices.clone()));
                    }
                    Block::Question { id, answer: None, .. } => site.questions.push(id.clone()),
                    Block::ToolCall { id, body: aui_protocol::ToolBody::Shell { .. }, .. } => {
                        site.shells.push(id.clone());
                    }
                    _ => {}
                }
            }
            if !site.pending.is_empty() || !site.questions.is_empty() || !site.shells.is_empty() {
                self.card_sites.push(site);
            }
        }
        let mut full_output = HashMap::new();
        // The newest pending approval: forward order, keeping the last hit,
        // is the block the old per-frame reverse scan found first.
        let mut pending: Option<(String, Vec<aui_protocol::ApprovalChoice>)> = None;
        // An open card field stays open only while its card still waits:
        // a field whose approval settled (or whose question was answered)
        // is never drawn, yet it kept the composer's ⏎ bound to
        // `ConfirmField` — every later Enter re-sent a decided approval
        // (live 2026-10-17). The same walk finds whether each still waits.
        let mut feedback_live = false;
        let mut clarify_live = false;
        let stored = &self.runtime.read(cx).store.side().stored_outputs;
        for site in &self.card_sites {
            // A turn that is over settles its cards for key purposes, as it
            // does for the row (`row_pending`): nothing can answer them.
            let over = self.runtime.read(cx).turn_over(&site.turn_id);
            if !over {
                for (id, choices) in &site.pending {
                    pending = Some((id.clone(), choices.clone()));
                    feedback_live |= self.feedback_open.as_ref().is_some_and(|(open, _)| open == id);
                }
                for id in &site.questions {
                    clarify_live |= self.clarify_open.as_ref() == Some(id);
                }
            }
            for id in &site.shells {
                if stored.contains_key(id.as_str()) {
                    let state = match self.runtime.read(cx).full_outputs.get(id) {
                        Some(full_output::Fetch::Fetching) => FullOutputState::Fetching,
                        Some(full_output::Fetch::Ready { lines, capped }) => {
                            FullOutputState::Ready { lines: lines.clone(), capped: *capped }
                        }
                        None => FullOutputState::Idle,
                    };
                    full_output.insert(id.clone(), FullOutput { fetchable: true, state });
                }
            }
        }
        self.cached_full_output = Rc::new(full_output);
        self.cached_pending_approval = pending;
        if !feedback_live {
            self.feedback_open = None;
        }
        if !clarify_live {
            self.clarify_open = None;
        }
    }

    /// Flip one card's fold override (C8: group headers and per-call cards
    /// share this, keyed stably). B12 fold headers and live-run rows share
    /// it too, so a toggle rebuilds the row mapping at once — counts and
    /// clicks never disagree for a frame.
    pub(super) fn toggle_fold(&mut self, key: String, cx: &mut Context<Self>) {
        self.toggled_gen += 1;
        // A fold opened at the end keeps its head in view: the growth is
        // the person's, not the turn's (F-320).
        self.hold_the_end();
        let toggled = Rc::make_mut(&mut self.toggled);
        if !toggled.remove(&key) {
            toggled.insert(key);
        }
        self.refresh_render_cache(cx);
        cx.notify();
    }

    /// A markdown link click (C5, B9): `http(s)` URLs ride
    /// [`SessionEvent::OpenUrl`] to the Browser pane, workspace paths ride
    /// [`SessionEvent::RevealPath`] to the Files pane — no filesystem work
    /// on the way there. `cmd` is the ⌘ modifier: held, a URL rides
    /// `external: true` (the system browser) and a path keeps the old
    /// [`Self::reveal_workspace_path`] ("open in default app"); so do
    /// `mailto:` and other non-http schemes, which only a browser
    /// resolves.
    ///
    /// Baaz's own session link (`baaz://session/<id>`, docs/90 6.10: what
    /// `session_new` and `session_list` hand an agent to write as a
    /// markdown link) opens that session here, as the hand-off card's "Open
    /// the new session" does — whichever arm the markdown classified it in.
    pub(crate) fn handle_link(&mut self, target: LinkTarget, cmd: bool, cx: &mut Context<Self>) {
        let (LinkTarget::Url(link) | LinkTarget::Path(link)) = &target;
        // docs/90 8.5: a `session_search` citation's Open.
        if let Some(found) = baaz_core::origin::found_of_link(link) {
            cx.emit(SessionEvent::OpenFound { session: found.session, query: found.query, copy: found.copy.map(PathBuf::from) });
            return;
        }
        if let Some(session) = baaz_core::origin::session_of_link(link) {
            cx.emit(SessionEvent::HandoffOpenSession { destination: session.to_owned() });
            return;
        }
        match target {
            LinkTarget::Url(url) => {
                let external = cmd || !(url.starts_with("http://") || url.starts_with("https://"));
                cx.emit(SessionEvent::OpenUrl { url, external });
            }
            LinkTarget::Path(path) => {
                if cmd {
                    self.reveal_workspace_path(&path, cx);
                    return;
                }
                let highlight = parse_link_lines(&path);
                let workspace = PathBuf::from(&self.runtime.read(cx).workspace);
                let abs = resolve_link_path(&workspace, &path);
                // A picture opens in the image view (an agent's screenshot
                // lives outside the workspace, where Files cannot show it).
                if crate::right::is_image_path(&abs.to_string_lossy()) && abs.is_file() {
                    cx.emit(SessionEvent::OpenImage(abs));
                    return;
                }
                cx.emit(SessionEvent::RevealPath { abs, highlight });
            }
        }
    }

    /// Open a linked path in its default place (C5): a folder opens in
    /// Finder, a file in its default app. Absolute paths open as is, even
    /// outside the session workspace; relative ones resolve against it.
    /// Only an existing path opens — through the OS default-app / Finder
    /// dispatch, never executed and never created (these paths come from
    /// model output) — and anything else toasts quietly.
    pub(super) fn reveal_workspace_path(&mut self, raw: &str, cx: &mut Context<Self>) {
        // A trailing `:line` is a viewer hint, not part of the path.
        let path_part = raw.split(':').next().unwrap_or(raw);
        let workspace = PathBuf::from(&self.runtime.read(cx).workspace);
        let path = resolve_link_path(&workspace, raw);
        match std::fs::metadata(&path) {
            Ok(_) => open_externally(&path, cx),
            Err(_) => self.toast("Link", format!("No such file: {path_part}"), cx),
        }
    }

    /// Hold a turn's copy button on its success check for the library's
    /// hold, then clear it. Only one turn holds the check at a time — a
    /// second copy moves it, and the first timer clears nothing that is no
    /// longer its own.
    fn hold_copy(&mut self, turn_id: String, cx: &mut Context<Self>) {
        self.copied_turn = Some(turn_id.clone());
        cx.notify();
        self.tasks.push(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(aui::transcript::COPY_HOLD).await;
            let _ = this.update(cx, |this, cx| {
                if this.copied_turn.as_ref() == Some(&turn_id) {
                    this.copied_turn = None;
                    cx.notify();
                }
            });
        }));
    }

    /// An assistant turn's hover action (D4): copy, the only one — a retry
    /// is a typed ask and fork lives in the session's ⋯ menu.
    pub(super) fn assistant_action(
        &mut self,
        turn_id: String,
        action: AssistantTurnAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let _ = window;
        match action {
            AssistantTurnAction::Copy => {
                let text = self.assistant_text(&turn_id, cx).unwrap_or_default();
                if !text.is_empty() {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                    self.hold_copy(turn_id, cx);
                }
            }
        }
    }

    /// A user turn's hover action (D4): Copy is local, Edit drops the text
    /// into the composer draft.
    pub(super) fn user_action(
        &mut self,
        turn_id: String,
        text: String,
        action: aui::transcript::UserTurnAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            aui::transcript::UserTurnAction::Copy => {
                if !text.is_empty() {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                    self.hold_copy(turn_id, cx);
                }
            }
            aui::transcript::UserTurnAction::Edit => {
                self.set_draft(text, window, cx);
                self.focus_composer(window, cx);
            }
            // docs/85 16.3: a new session through this message's answer.
            aui::transcript::UserTurnAction::Branch => {
                self.runtime.update(cx, |rt, cx| rt.branch_from(&turn_id, cx));
            }
        }
    }

    /// A tool group's intents (C8, D4): the header toggles the group, a
    /// call's header toggles its row, and its "N more lines" row unfolds
    /// that call's output in place.
    pub(super) fn tool_group_action(
        &mut self,
        key: String,
        intent: ToolGroupIntent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let _ = window;
        match intent {
            ToolGroupIntent::Toggle => self.toggle_fold(key, cx),
            ToolGroupIntent::Call { index, intent } => match intent {
                ToolCardIntent::Unfold => self.toggle_fold(crate::transcript::unfold_key(&format!("{key}:{index}")), cx),
                ToolCardIntent::Toggle => self.toggle_fold(format!("{key}:{index}"), cx),
            },
        }
    }

    /// An assistant turn's prose, for Copy: every text block joined.
    pub(super) fn assistant_text(&self, turn_id: &str, cx: &gpui::App) -> Option<String> {
        let session = self.runtime.read(cx).store.session()?;
        session.turns.iter().find_map(|turn| match turn {
            Turn::Assistant { id, blocks, .. } if id == turn_id => {
                let texts: Vec<&str> = blocks
                    .iter()
                    .filter_map(|block| match block {
                        Block::Text { text, .. } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect();
                Some(texts.join("\n\n"))
            }
            _ => None,
        })
    }

    /// A turn's span event (C8b): folded through the turn's drag session
    /// into the held span. A drag that starts in one paragraph and ends in
    /// another — or in a code block — highlights everything between; a
    /// plain click clears; a new drag clears the old span. The turn's
    /// markdown source travels with the event so ⌘C slices the exact view
    /// the person dragged in. Keyed, not positional, so the span survives
    /// the transcript scrolling mid-drag.
    pub(super) fn apply_span(
        &mut self,
        turn_id: String,
        source: String,
        event: SpanEvent,
        cx: &mut Context<Self>,
    ) {
        let held = Rc::make_mut(&mut self.span_held);
        if super::spans::apply_span_event(held, &mut self.span_sessions, turn_id, source, &event) {
            cx.notify();
        }
    }

    /// ⌘C in the transcript context (C8b): copy the held span, if any,
    /// sliced out of its own turn's markdown source — document order, a
    /// blank line between blocks, list markers kept, code byte-exact. With
    /// no span held this does nothing, exactly as before: the binding's own
    /// predicate already excludes the composer and card fields, so this
    /// never steals copy from an editor.
    pub fn copy_selected(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = super::spans::span_copy_text(&self.span_held) {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    /// Clear the transcript spans (C8b). Returns whether one was held, so
    /// Escape prefers it over heavier dismissals.
    pub fn clear_selection(&mut self, cx: &mut Context<Self>) -> bool {
        let held = Rc::make_mut(&mut self.span_held);
        if super::spans::clear_spans(held, &mut self.span_sessions) {
            cx.notify();
            true
        } else {
            false
        }
    }

    #[cfg(feature = "probe")]
    /// The turn's own markdown source for the scripted selection steps: a
    /// user turn is one view, an assistant turn's first text block is the
    /// source the step holds. `None` for a turn with no text to hold.
    fn step_turn_source(&self, index: usize, cx: &gpui::App) -> Option<(String, String)> {
        self.runtime.read(cx).store.session().and_then(|session| {
            session.turns.get(index).and_then(|turn| match turn {
                Turn::User { id, text, .. } => Some((id.clone(), text.clone())),
                Turn::Assistant { id, blocks, .. } => blocks.iter().find_map(|block| match block {
                    Block::Text { text, .. } => Some((id.clone(), text.clone())),
                    _ => None,
                }),
            })
        })
    }

    #[cfg(feature = "probe")]
    /// `--steps select-text:<turn>:<from>-<to>`: hold a scripted selection
    /// over the turn's first paragraph (`p0`), for the selection screenshot.
    /// `<turn>` is the turn's index in the live transcript; the range is
    /// byte offsets, clamped to the paragraph. The hold travels the span
    /// path — a single-cell span renders exactly like the legacy single-cell
    /// selection it replaces — so the verb, its arguments and its screenshot
    /// are unchanged. Fails, holding nothing, on a payload that does not
    /// parse, a turn with no text paragraph, or a range that clamps to
    /// nothing. Holding the same span again is a success.
    pub(crate) fn step_select_text(&mut self, rest: &str, cx: &mut Context<Self>) -> crate::steps::StepResult {
        let (turn, range) = rest.split_once(':').unwrap_or((rest, ""));
        let (from, to) = range.split_once('-').unwrap_or((range, ""));
        let (Ok(index), Ok(mut from), Ok(mut to)) =
            (turn.parse::<usize>(), from.parse::<usize>(), to.parse::<usize>())
        else {
            return Err(format!("`{rest}` is not <turn>:<from>-<to>"));
        };
        if from > to {
            std::mem::swap(&mut from, &mut to);
        }
        let (turn_id, source) =
            self.step_turn_source(index, cx).ok_or_else(|| format!("turn {index} has no text to select"))?;
        // Clamp to the source so the highlight never addresses bytes that
        // are not there; an emptied range holds nothing rather than a lie.
        from = from.min(source.len());
        to = to.min(source.len());
        if from >= to {
            return Err(format!("the range selects nothing in turn {index} ({} bytes)", source.len()));
        }
        let single = TextSelection { cell: SelectionKey::paragraph("", 0), range: from..to };
        let span = MessageSelection::from_single(single);
        let held = Rc::make_mut(&mut self.span_held);
        if super::spans::hold_span(held, turn_id, source, Some(span)) {
            cx.notify();
        }
        Ok(())
    }

    #[cfg(feature = "probe")]
    /// `--steps select-span:<turn>`: hold the whole turn — first non-empty
    /// cell to last — for the cross-block highlight screenshot (a paragraph,
    /// a list and a code block in one drag's span). `<turn>` is the turn's
    /// index in the live transcript. Fails, holding nothing, on a payload
    /// that is not a number or a turn with no selectable text. Holding the
    /// same span again is a success.
    pub(crate) fn step_select_span(&mut self, rest: &str, cx: &mut Context<Self>) -> crate::steps::StepResult {
        let index = rest.trim().parse::<usize>().map_err(|_| format!("`{rest}` is not a turn index"))?;
        let (turn_id, source) =
            self.step_turn_source(index, cx).ok_or_else(|| format!("turn {index} has no text to select"))?;
        let span = aui::transcript::message_select_all(&source)
            .ok_or_else(|| format!("turn {index} has no selectable text"))?;
        let held = Rc::make_mut(&mut self.span_held);
        if super::spans::hold_span(held, turn_id, source, Some(span)) {
            cx.notify();
        }
        Ok(())
    }

    #[cfg(feature = "probe")]
    /// `--steps copy:<turn>`: press the turn's copy button for the copy-tick
    /// screenshot. `<turn>` is the turn's index in the live transcript, like
    /// `select-span`; it travels the same button arms a press would, so the
    /// hold the capture shows is the hold a person sees. Fails on a payload
    /// that is not a number, or an index past the transcript.
    pub(crate) fn step_copy(&mut self, rest: &str, window: &mut Window, cx: &mut Context<Self>) -> crate::steps::StepResult {
        let index = rest.trim().parse::<usize>().map_err(|_| format!("`{rest}` is not a turn index"))?;
        let session = self.runtime.read(cx).store.session().cloned().ok_or("no transcript to copy from")?;
        let turn = session
            .turns
            .get(index)
            .ok_or_else(|| format!("the transcript has {} turns; there is no turn {index}", session.turns.len()))?;
        match turn {
            Turn::User { id, text, .. } => {
                self.user_action(id.clone(), text.clone(), aui::transcript::UserTurnAction::Copy, window, cx);
            }
            Turn::Assistant { id, .. } => {
                self.assistant_action(id.clone(), AssistantTurnAction::Copy, window, cx);
            }
        }
        Ok(())
    }

    #[cfg(feature = "probe")]
    /// Open every tool group for a screenshot: group keys default closed, so
    /// marking them toggled opens them; calls default open.
    pub(crate) fn expand_all_groups(&mut self, cx: &mut Context<Self>) {
        let Some(session) = self.runtime.read(cx).store.session().cloned() else {
            return;
        };
        for turn in &session.turns {
            let Turn::Assistant { id, blocks, .. } = turn else {
                continue;
            };
            for (index, block) in blocks.iter().enumerate() {
                if matches!(block, Block::ToolGroup { .. }) {
                    self.toggled_gen += 1;
                    Rc::make_mut(&mut self.toggled).insert(transcript::block_key(id, index));
                }
            }
        }
        cx.notify();
    }

    /// Everything the pending approval and question cards need to talk back.
    ///
    /// One struct built once a frame: every closure here is a `cx.listener`, so
    /// a click on a card and a keystroke on the same card run the same code.
    pub(super) fn card_intents(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Cards {
        let choose = cx.listener(|this: &mut Self, (approval, choice, feedback): &(String, String, Option<String>), _, cx| {
            this.runtime.update(cx, |rt, cx| rt.decide_approval(approval.clone(), choice.clone(), feedback.clone(), cx));
        });
        let feedback_toggle = cx.listener(|this: &mut Self, (approval, choice): &(String, Option<String>), window, cx| {
            this.toggle_feedback(approval.clone(), choice.clone(), window, cx);
        });
        let select = cx.listener(|this: &mut Self, (id, index): &(String, usize), _, cx| {
            this.select_option(id.clone(), *index, cx);
        });
        let toggle_preview = cx.listener(|this: &mut Self, (id, index): &(String, usize), _, cx| {
            this.toggle_preview(id.clone(), *index, cx);
        });
        let answer = cx.listener(|this: &mut Self, id: &String, _, cx| this.answer_question(id.clone(), cx));
        let skip = cx.listener(|this: &mut Self, id: &String, _, cx| this.runtime.update(cx, |rt, cx| rt.skip_question(id.clone(), cx)));
        let clarify = cx.listener(|this: &mut Self, id: &String, window, cx| {
            this.clarify_question(id.clone(), window, cx);
        });
        let retry = cx.listener(|this: &mut Self, id: &String, _, cx| this.runtime.update(cx, |rt, cx| rt.retry_turn(id.clone(), cx)));
        let back = cx.listener(|this: &mut Self, id: &String, _, cx| this.wizard_back(id.clone(), cx));
        // The two text fields are the app's, exactly as the composer's editor
        // is: the cards are handed an element and never a character.
        // Each sits in the library's field frame: the composer's quiet edge
        // that brightens with focus, never the kit's accent ring and halo
        // (owner 2026-10-31: the heavy blue box was off the design system).
        let feedback_slot = self.feedback_open.is_some().then(|| {
            aui::data::field_frame("approval-feedback-field", &self.feedback, window, cx)
                .w_full()
                .child(
                    Textarea::new(&self.feedback)
                        .appearance(false)
                        .bordered(false)
                        .role_size(TextRole::Caption),
                )
                .into_any_element()
        });
        let clarify_open = self.open_clarify(cx);
        let clarify_slot = clarify_open.is_some().then(|| {
            aui::data::field_frame("question-clarify-field", &self.clarify, window, cx)
                .w_full()
                .child(
                    Textarea::new(&self.clarify)
                        .appearance(false)
                        .bordered(false)
                        .role_size(TextRole::Caption),
                )
                .into_any_element()
        });
        let feedback_text = self.feedback.read(cx).value().to_string();
        Cards {
            choose: Rc::new(move |a, c, f, window, cx| choose(&(a, c, f), window, cx)),
            feedback_toggle: Rc::new(move |a, c, window, cx| feedback_toggle(&(a, c), window, cx)),
            feedback_open: self.feedback_open.clone(),
            feedback_slot: std::cell::RefCell::new(feedback_slot),
            feedback_text,
            select: Rc::new(move |id, index, window, cx| select(&(id, index), window, cx)),
            selections: self.selections.clone(),
            toggle_preview: Rc::new(move |id, index, window, cx| toggle_preview(&(id, index), window, cx)),
            previews: self.previews.clone(),
            answer: Rc::new(move |id, window, cx| answer(&id, window, cx)),
            skip: Rc::new(move |id, window, cx| skip(&id, window, cx)),
            clarify: Rc::new(move |id, window, cx| clarify(&id, window, cx)),
            clarify_open,
            clarify_slot: std::cell::RefCell::new(clarify_slot),
            countdowns: self.runtime.read(cx).countdowns(),
            wizard: self.runtime.read(cx).wizards(),
            back: Rc::new(move |id, window, cx| back(&id, window, cx)),
            retry: Rc::new(move |id, window, cx| retry(&id, window, cx)),
            retryable_turns: self.runtime.read(cx).retryable_turns(),
        }
    }

    /// The status row's leading words: the most specific phase the fold can
    /// source truthfully, one calm line. A turn blocked on the person (a
    /// pending approval, an unanswered question) says so rather than reading
    /// as working; a running tool names its family; a growing reasoning
    /// trace reads as thinking; otherwise the generic working/finishing pair
    /// the row always had. The timer, the `esc` hint and the queued/memory
    /// notes are unchanged.
    fn status_phase(&self, cx: &gpui::App) -> String {
        // Blocked on the person beats everything, in the muse words: a
        // provider-lane approval lives beside the fold, never inside it,
        // so the block scan below cannot see it — without this the status
        // read "Finishing up…" while a Codex approval waited.
        if let Some((approvals, questions)) = self.runtime.read(cx).waiting_on_you() {
            if approvals > 0 {
                return "Waiting for approval…".to_owned();
            }
            if questions > 0 {
                return "Waiting for your answer…".to_owned();
            }
        }
        if self.runtime.read(cx).running.is_some() {
            let blocks = self.live_cached_turn(cx).and_then(
                |turn| match turn.as_ref() {
                    Turn::Assistant { blocks, .. } => Some(blocks.as_slice()),
                    Turn::User { .. } => None,
                },
            );
            if let Some(blocks) = blocks {
                if let Some(phase) = Self::status_phase_for_blocks(blocks) {
                    return phase;
                }
            }
        }
        "Working…".to_owned()
    }

    /// The live status line: history loading, or a running turn with its
    /// elapsed time and the interrupt hint.
    pub(super) fn render_status(&self, cx: &gpui::App) -> Option<AnyElement> {
        // A scheduled retry outranks "Working…": the turn is not working, it is
        // waiting out a backoff, and saying which is the whole point of the row.
        if let Some((attempt, max, remaining_ms, reason)) = self.runtime.read(cx).retry_countdown() {
            return Some(
                h_flex()
                    .w_full()
                    .px(px(TRANSCRIPT_PAD_X))
                    .pb(px(scale::SP_4))
                    .child(centred(retry_row("retry", attempt, max, remaining_ms, reason)))
                    .into_any_element(),
            );
        }
        let row = if self.runtime.read(cx).loading_history {
            status_row("status", "Loading history\u{2026}").lead(StatusLead::Spinner).shimmer(true)
        } else if self.runtime.read(cx).start_pending() {
            // docs/90 7.8: the first message shows at Enter; this says it
            // waits on the session's start (rule 14: no provider name).
            status_row("status", "Starting\u{2026}").lead(StatusLead::Spinner).shimmer(true)
        } else if self.runtime.read(cx).saving_memories() {
            // The reply is done and the provider is saving memories before
            // it closes the turn (owner 2026-10-30): one quiet line by the
            // composer — no spinner, no timer — gone at `turn/completed`.
            status_row("status", format!("{} is saving memories\u{2026}", self.runtime.read(cx).provider_kind().label()))
        } else {
            // A running turn reports inline, in the transcript
            // ([`Self::inline_progress`]); nothing stands over the composer.
            return None;
        };
        Some(
            h_flex()
                .w_full()
                .px(px(TRANSCRIPT_PAD_X))
                .pb(px(scale::SP_4))
                // The transcript scrolls under this row: its words never mix
                // with the line's.
                .child(centred(div().w_full().bg(cx.aui().colors.surface_1).child(row)))
                .into_any_element(),
        )
    }

    /// What the running turn is doing, for the inline progress row under the
    /// last message — `None` while something else already says it: a tool
    /// in flight has its own live row (verb, target, timer, newest output
    /// line) and streaming text has its caret. Otherwise the phase off the
    /// fold (`Thinking…`, `Waiting for approval…`, `Finishing up…`,
    /// `Working…`), the turn's elapsed time and what is queued.
    pub(super) fn inline_progress(&self, cx: &gpui::App) -> Option<InlineProgress> {
        if self.runtime.read(cx).loading_history || !self.runtime.read(cx).working() || self.runtime.read(cx).retry_countdown().is_some() {
            return None;
        }
        // "Starting…" stands by the composer until the session is up.
        if self.runtime.read(cx).start_pending() {
            return None;
        }
        let queued = self.runtime.read(cx).store.side().queued.len() + self.runtime.read(cx).held.len();
        let note = (queued > 0).then(|| format!("{queued} queued"));
        if let Some(silent_ms) = self.waiting_on_provider(cx) {
            // The registry's label, as the row's own name (rule 14).
            let phase = format!("Waiting on {}", self.runtime.read(cx).provider_kind().label());
            let runtime = self.runtime.downgrade();
            let stop: StopHandler = Rc::new(move |cx| {
                let _ = runtime.update(cx, |rt, cx| rt.person_interrupt(cx));
            });
            return Some(InlineProgress { phase, elapsed: Some(transcript::elapsed(silent_ms)), note, stop: Some(stop) });
        }
        let phase = self.status_phase(cx);
        if phase.starts_with("Running ") || self.running_text_streams(cx) {
            return None;
        }
        {
            let elapsed = self.runtime.read(cx).running.as_ref().map(|r| crate::clock::elapsed_since(r.started).as_millis() as u64).unwrap_or(0);
            // The reminder tail never reaches here: it reads as a finished
            // turn (`working` is false), with its quiet note by the composer.
            let elapsed = (elapsed > 0).then(|| transcript::elapsed(elapsed));
            Some(InlineProgress { phase, elapsed, note, stop: None })
        }
    }

    /// docs/90 11.9 (F-147): how long the provider has said nothing while the
    /// next word is its own — one of its calls has neither a result nor a
    /// question for the person (a long command, an approval the CLI parked
    /// on itself), or nothing runs at all — once that
    /// passes [`SILENT_AFTER_MS`]. `None` while the person is the one waited
    /// on, and for a call Baaz itself answers (its tools, its terminal).
    fn waiting_on_provider(&self, cx: &gpui::App) -> Option<u64> {
        use aui_protocol::{ToolKind, ToolStatus};
        let rt = self.runtime.read(cx);
        if rt.running.is_none() || rt.waiting_on_you().is_some() {
            return None;
        }
        let silent_ms = (baaz_core::clock::now_ms() as i64).saturating_sub(rt.last_event_ms);
        if silent_ms < SILENT_AFTER_MS {
            return None;
        }
        let blocks = self.live_cached_turn(cx).map(|turn| turn.blocks()).unwrap_or_default();
        let asks = blocks.iter().any(|block| {
            matches!(block, Block::Approval { state: aui_protocol::ApprovalState::Pending, .. } | Block::Question { answer: None, .. })
        });
        let runs = |call: &aui_protocol::ToolCall| matches!(call.status, ToolStatus::Pending | ToolStatus::Running);
        let ours = |call: &aui_protocol::ToolCall| {
            matches!(call.kind, ToolKind::Mcp { .. } | ToolKind::Browser | ToolKind::SubAgent) || transcript::is_terminal_card(call)
        };
        let running: Vec<bool> = blocks
            .iter()
            .flat_map(|block| match block {
                Block::ToolGroup { calls, .. } => calls.iter().filter(|call| runs(call)).map(ours).collect::<Vec<_>>(),
                other => other.as_tool_call().filter(runs).iter().map(ours).collect(),
            })
            .collect();
        // With nothing running at all the provider owes the next words:
        // its service can stall for minutes (F-374).
        let waits = running.is_empty() || running.contains(&false);
        (waits && !asks).then_some(silent_ms as u64)
    }

    /// The turn drawing the running work (docs/90 1.4: a steer's live part,
    /// else the running turn), from the transcript's end.
    fn live_cached_turn(&self, cx: &gpui::App) -> Option<&Rc<Turn>> {
        let live = self.runtime.read(cx).live_turn_id()?;
        self.cached_turns.iter().rev().find(|turn| turn.id() == live)
    }

    /// Whether the running turn's newest block is text still arriving: the
    /// caret is then the progress, and the inline row stands down.
    fn running_text_streams(&self, cx: &gpui::App) -> bool {
        self.live_cached_turn(cx).is_some_and(|turn| match turn.as_ref() {
            Turn::Assistant { blocks, .. } => matches!(blocks.last(), Some(Block::Text { streaming: true, .. })),
            Turn::User { .. } => false,
        })
    }

/// The specific phase for a running turn's blocks, when one reads truthfully
/// off the fold: waiting (a pending approval, an unanswered question)
/// outranks running (a tool in flight names its family), which outranks a
/// growing reasoning trace. `None` is the generic working/finishing pair —
/// nothing here was specific enough to name.
fn status_phase_for_blocks(blocks: &[Block]) -> Option<String> {
    use aui_protocol::{ApprovalState, ThinkingState};
    if blocks.iter().any(|block| matches!(block, Block::Approval { state: ApprovalState::Pending, .. })) {
        return Some("Waiting for approval…".to_owned());
    }
    if blocks.iter().any(|block| matches!(block, Block::Question { answer: None, .. })) {
        return Some("Waiting for your answer…".to_owned());
    }
    if let Some(word) = blocks.iter().find_map(Self::running_tool_word) {
        return Some(format!("{word}…"));
    }
    if blocks
        .iter()
        .any(|block| matches!(block, Block::Thinking { state: ThinkingState::Thinking, .. }))
    {
        return Some("Thinking…".to_owned());
    }
    None
}

/// What the first still-running call in `block` is, if any: "Running
/// command" from the fold's own kind, or the words of Baaz's own tool
/// ("Taking a screenshot"), never a guessed activity. A group with more than one
/// call in flight reads as tools.
fn running_tool_word(block: &Block) -> Option<String> {
    use aui_protocol::{ActivityState, ToolStatus};
    let open = |status: &ToolStatus| matches!(status, ToolStatus::Pending | ToolStatus::Running);
    match block {
        Block::ToolCall { kind, status, .. } if open(status) => Some(block.as_tool_call().map_or_else(|| format!("Running {}", Self::tool_word(kind)), |call| Self::running_words(&call))),
        Block::ToolGroup { calls, state, .. }
            if *state == ActivityState::Working || calls.iter().any(|call| open(&call.status)) =>
        {
            let mut running = calls.iter().filter(|call| open(&call.status));
            match (running.next(), running.next()) {
                (Some(call), None) => Some(Self::running_words(call)),
                _ => Some("Running tools".to_owned()),
            }
        }
        _ => None,
    }
}

/// The grown lost banner's words: a bold lead, then what it means for this
/// kind. A crash says why it stopped coming back and what Retry does; any
/// other kind says its own sentence (signed out, too old, …).
fn child_failure_words(kind: crate::provider_status::FailureKind, label: &str) -> (String, String) {
    let lead = format!("{label} stopped twice in a row.");
    let tail = match kind {
        crate::provider_status::FailureKind::Crashed => {
            "Baaz stopped restarting it. Retry picks up where it left off.".to_owned()
        }
        other => other.sentence(label),
    };
    (lead, tail)
}

/// A running call in words: Baaz's own tool by what it does, any other by
/// its family.
fn running_words(call: &aui_protocol::ToolCall) -> String {
    crate::tool_words::own_tool_words(call).map_or_else(|| format!("Running {}", Self::tool_word(&call.kind)), |(verb, _)| verb)
}

/// One calm word for a tool family, from the fold's kind. An MCP tool keeps
/// the server's own tool name, verbatim.
fn tool_word(kind: &aui_protocol::ToolKind) -> &str {
    match kind {
        aui_protocol::ToolKind::Shell => "command",
        aui_protocol::ToolKind::Read => "read",
        aui_protocol::ToolKind::Edit => "edit",
        aui_protocol::ToolKind::Write => "write",
        aui_protocol::ToolKind::Search => "search",
        aui_protocol::ToolKind::Web => "web lookup",
        aui_protocol::ToolKind::Browser => "browser task",
        aui_protocol::ToolKind::SubAgent => "subagent",
        aui_protocol::ToolKind::Mcp { tool, .. } => tool,
    }
}

    /// The inline banner over the composer, for a recoverable command error.
    ///
    /// Its action is the error's own way out where there is one — "Retry" for a
    /// wire that said "not now" — and a plain dismiss otherwise.
    pub(super) fn render_banner(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let message = self.runtime.read(cx).banner.clone()?;
        if self.runtime.read(cx).banner_action == Some(crate::session::BannerAction::RetryNow) {
            if let Some(failure) = self.runtime.read(cx).child_failure.clone() {
                return Some(self.render_child_failure(&failure, cx));
            }
        }
        if let Some(crate::session::BannerAction::SharedFolder { worktree }) = self.runtime.read(cx).banner_action {
            return Some(self.render_shared_folder(&message, worktree, cx));
        }
        // docs/85 12.5: the one-line AGENTS.md suggestion — a question, not
        // an error: the quiet banner, its yes and its "Not now".
        if matches!(self.runtime.read(cx).banner_action, Some(crate::session::BannerAction::AddToAgentsMd { .. })) {
            let press = cx.listener(|this: &mut Self, _: &(), _, cx| this.runtime.update(cx, |rt, cx| rt.run_banner_action(cx)));
            let dismiss = cx.listener(|this: &mut Self, _: &(), _, cx| this.runtime.update(cx, |rt, cx| rt.dismiss_banner(cx)));
            let row = banner("session-banner-agents-md", BannerKind::Info, vec![BannerRun::Text(message.clone().into())])
                .action("Add to AGENTS.md", BannerActionStyle::Ghost)
                .on_action(move |window, cx| press(&(), window, cx))
                .secondary_action("Not now", BannerActionStyle::Ghost)
                .on_secondary(move |window, cx| dismiss(&(), window, cx));
            return Some(div().w_full().px(px(TRANSCRIPT_PAD_X)).pb(px(scale::SP_3)).child(centred(row)).into_any_element());
        }
        // docs/90 8.9: a download in the session's Page landed — a fact,
        // the quiet banner with Show in Finder and Dismiss.
        if matches!(self.runtime.read(cx).banner_action, Some(crate::session::BannerAction::RevealDownload(_))) {
            let press = cx.listener(|this: &mut Self, _: &(), _, cx| this.runtime.update(cx, |rt, cx| rt.run_banner_action(cx)));
            let dismiss = cx.listener(|this: &mut Self, _: &(), _, cx| this.runtime.update(cx, |rt, cx| rt.dismiss_banner(cx)));
            let row = banner("session-banner-download", BannerKind::Info, vec![BannerRun::Text(message.clone().into())])
                .action("Show in Finder", BannerActionStyle::Ghost)
                .on_action(move |window, cx| press(&(), window, cx))
                .secondary_action("Dismiss", BannerActionStyle::Ghost)
                .on_secondary(move |window, cx| dismiss(&(), window, cx));
            let row = div().id("session-banner-download-row").role(gpui::Role::Status).aria_label(message.clone()).child(row);
            return Some(div().w_full().px(px(TRANSCRIPT_PAD_X)).pb(px(scale::SP_3)).child(centred(row)).into_any_element());
        }
        let label = match self.runtime.read(cx).banner_action {
            Some(crate::session::BannerAction::OpenProviders) => "Enable",
            Some(crate::session::BannerAction::RetryNow) => "Retry now",
            Some(crate::session::BannerAction::Locate) => "Locate…",
            Some(crate::session::BannerAction::Landed) => "Dismiss",
            Some(_) => "Retry",
            None => "Dismiss",
        };
        // A lost child is not an error the person made: the quiet banner
        // (docs/71 §2), with its way back.
        let lost = self.runtime.read(cx).banner_action == Some(crate::session::BannerAction::RetryNow);
        // docs/90 5.8: a missing folder wears the same quiet banner.
        let missing = self.runtime.read(cx).banner_action == Some(crate::session::BannerAction::Locate);
        let landed = self.runtime.read(cx).banner_action == Some(crate::session::BannerAction::Landed);
        // docs/90 11.5: what happened to the mode is a fact too.
        let mode = self.runtime.read(cx).mode_notice().is_some();
        let kind = if lost || missing || landed || mode { BannerKind::Info } else { BannerKind::Error };
        let press = cx.listener(|this: &mut Self, _: &(), _, cx| this.runtime.update(cx, |rt, cx| rt.run_banner_action(cx)));
        let row = banner("session-banner", kind, vec![BannerRun::Text(message.clone().into())])
            .action(label, BannerActionStyle::Ghost)
            .on_action(move |window, cx| press(&(), window, cx));
        // The banner's button is the library's and takes no role of its
        // own: the lost-child banner names itself and its action here, so
        // a screen reader (and relay) can find "Retry now".
        let row = if lost || missing || landed || mode {
            div()
                .id(if mode { "session-banner-mode" } else if lost { "session-banner-lost" } else if missing { "session-banner-folder-missing" } else { "session-banner-landed" })
                .role(gpui::Role::Status)
                .aria_label(format!("{message} {label}"))
                .child(row)
                .into_any_element()
        } else {
            row.into_any_element()
        };
        Some(div().w_full().px(px(TRANSCRIPT_PAD_X)).pb(px(scale::SP_3)).child(centred(row)).into_any_element())
    }

    /// The shared-folder warning (docs/82 6.2): a fact, not an error — the
    /// quiet banner (docs/83 §5: `surface-2`, radius 10, no border, 36 px,
    /// `t-body`) with its text actions at the right: "Run in a worktree"
    /// when the session is an unsent draft that can move, and Dismiss.
    /// Each library button names itself (role Button, its label).
    fn render_shared_folder(&self, message: &str, worktree: bool, cx: &mut Context<Self>) -> AnyElement {
        let press = cx.listener(|this: &mut Self, _: &(), _, cx| this.runtime.update(cx, |rt, cx| rt.run_banner_action(cx)));
        let dismiss = cx.listener(|this: &mut Self, _: &(), _, cx| this.runtime.update(cx, |rt, cx| rt.dismiss_banner(cx)));
        let mut row = banner("session-banner-shared-folder", BannerKind::Info, vec![BannerRun::Text(message.to_owned().into())]);
        row = if worktree {
            row.action("Run in a worktree", BannerActionStyle::Ghost)
                .on_action(move |window, cx| press(&(), window, cx))
                .secondary_action("Dismiss", BannerActionStyle::Ghost)
                .on_secondary(move |window, cx| dismiss(&(), window, cx))
        } else {
            row.action("Dismiss", BannerActionStyle::Ghost).on_action(move |window, cx| dismiss(&(), window, cx))
        };
        let row = div().id("session-banner-shared").role(gpui::Role::Status).aria_label(message.to_owned()).child(row);
        div().w_full().px(px(TRANSCRIPT_PAD_X)).pb(px(scale::SP_3)).child(centred(row)).into_any_element()
    }

    /// The lost banner grown into the typed failure (docs/71 §2–§3): the
    /// lane's child died twice in a row, so it stops coming back on its
    /// own. Same frame and place as the quiet banner, under the transcript
    /// and over the composer — both stay (owner 2026-10-30) — now with
    /// the kind's sentence, the failure's words when they add anything,
    /// the child's last stderr lines in a mono well (at most twelve), and
    /// Retry · the kind's action · Providers…, each with a role and label.
    fn render_child_failure(&self, failure: &crate::session::ChildFailure, cx: &mut Context<Self>) -> AnyElement {
        let p = cx.aui().colors;
        let label = self.runtime.read(cx).provider_kind().label();
        let (lead, tail) = Self::child_failure_words(failure.kind, label);
        let sentence = format!("{lead} {tail}");
        let retry = cx.listener(|this: &mut Self, _: &gpui::ClickEvent, _, cx| this.runtime.update(cx, |rt, cx| rt.run_banner_action(cx)));
        let providers = cx.listener(|_: &mut Self, _: &gpui::ClickEvent, _, cx| cx.emit(SessionEvent::OpenProviders));
        let mut actions = h_flex().gap(px(scale::SP_2)).child(
            div()
                .id("child-failed-retry")
                .role(gpui::Role::Button)
                .aria_label(format!("Retry starting {label}"))
                .child(button("child-failed-retry-button", "Retry").size(aui::data::ButtonSize::Xs).primary().on_click(retry)),
        );
        if let Some(action) = failure.kind.action() {
            let run = cx.listener(move |_: &mut Self, _: &gpui::ClickEvent, _, cx| {
                cx.emit(SessionEvent::FailureAction(action));
            });
            actions = actions.child(
                div()
                    .id("child-failed-action")
                    .role(gpui::Role::Button)
                    .aria_label(format!("{} {label}", action.label()))
                    .child(button("child-failed-kind", action.label()).size(aui::data::ButtonSize::Xs).on_click(run)),
            );
        }
        actions = actions.child(
            div()
                .id("child-failed-providers")
                .role(gpui::Role::Button)
                .aria_label("Open Providers settings")
                .child(button("child-failed-providers-button", "Providers…").size(aui::data::ButtonSize::Xs).on_click(providers)),
        );
        let mut body = v_flex().w_full().gap(px(scale::SP_2));
        if let Some(detail) = failure.kind.detail(&failure.message, &sentence, &failure.stderr_excerpt) {
            body = body.child(div().ui(TextRole::Caption).text_color(p.fg_muted).child(detail));
        }
        if !failure.stderr_excerpt.is_empty() {
            // The child's own last words, verbatim and at most twelve lines.
            let lines = failure.stderr_excerpt.len().saturating_sub(provider::STDERR_TAIL_LINES);
            body = body.child(
                div()
                    .id("child-failed-stderr")
                    .role(gpui::Role::Log)
                    .aria_label(format!("{label}'s last output"))
                    .w_full()
                    .px(px(scale::SP_3))
                    .py(px(scale::SP_2))
                    .rounded(px(scale::R_SM))
                    .bg(p.surface_2)
                    .border_1()
                    .border_color(p.line)
                    .mono(TextRole::Caption)
                    .text_color(p.fg_muted)
                    .child(failure.stderr_excerpt[lines..].join("\n")),
            );
        }
        let row = banner(
            "session-banner-failed",
            BannerKind::Info,
            vec![BannerRun::Bold(lead.into()), BannerRun::Text(format!(" {tail}").into())],
        )
        .body(body.child(actions));
        let row = div()
            .id("session-banner-child-failed")
            .role(gpui::Role::Status)
            .aria_label(sentence)
            .child(row);
        div().w_full().px(px(TRANSCRIPT_PAD_X)).pb(px(scale::SP_3)).child(centred(row)).into_any_element()
    }

    /// The billing hold, directly over the composer because it is about
    /// the thing the composer is for (docs/85 11.6): one question, the same
    /// on every provider — "Send anyway" answers it, "Check again" re-reads
    /// the mode.
    pub(super) fn render_billing_hold(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let hold = self.runtime.read(cx).billing_hold.clone()?;
        let through = cx.listener(move |view: &mut Self, _: &(), window, cx| view.send_anyway(window, cx));
        let recheck = cx.listener(|_: &mut Self, _: &(), _, cx| cx.emit(SessionEvent::BillingRecheck));
        let row = banner("billing-hold", BannerKind::Waiting, vec![BannerRun::Text(hold.text.clone().into())])
            .secondary_action("Check again", BannerActionStyle::Ghost)
            .on_secondary(move |window, cx| recheck(&(), window, cx))
            .action("Send anyway", BannerActionStyle::Secondary)
            .on_action(move |window, cx| through(&(), window, cx));
        Some(
            div()
                .w_full()
                .px(px(TRANSCRIPT_PAD_X))
                .pb(px(scale::SP_3))
                .child(centred(row))
                .into_any_element(),
        )
    }

    /// The needs-you banner: something is waiting on the person and they are
    /// not looking at it.
    ///
    /// Only when the pending card is actually out of view — a banner pointing at
    /// a card the reader is already reading is noise.
    pub(super) fn render_needs_you(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (approvals, questions) = self.runtime.read(cx).waiting_on_you()?;
        let at_tail = self.at_transcript_end();
        // A card with its field open is the one being answered: the reader
        // is at it, and the band would only cover its send row.
        if at_tail || self.card_field_open() {
            return None;
        }
        let detail = match (approvals, questions) {
            (a, 0) => format!("{a} approval{} below.", plural(a)),
            (0, q) => format!("{q} question{} below.", plural(q)),
            (a, q) => format!("{a} approval{} and {q} question{} below.", plural(a), plural(q)),
        };
        let jump = cx.listener(|this: &mut Self, _: &(), _, cx| {
            this.list_state.scroll_to_end();
            cx.notify();
        });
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

    /// The queued strip: exactly what `SideState::queued` holds, in server
    /// order, then the messages Baaz holds for the next turn (docs/90 7.3).
    /// Above them, what was sent into the running turn and is not read yet.
    pub(super) fn render_queue(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let side = self.runtime.read(cx).store.side();
        let held = &self.runtime.read(cx).held;
        let sent: Vec<AnyElement> = self.runtime.read(cx).unread_steers().enumerate().map(|(at, text)| sent_row(at, text, cx)).collect();
        // A tail send's row is drawn as its bubble instead.
        if sent.is_empty() && held.is_empty() && side.queued.iter().all(|q| self.runtime.read(cx).tail_queued.contains_key(&q.turn_id)) {
            return None;
        }
        let editing = self.runtime.read(cx).unqueueing.clone();
        let held_rows: Vec<QueueStripRow> =
            held.iter().map(|held| QueueStripRow::new(held.id.clone(), held.text.clone())).collect();
        let rows: Vec<QueueStripRow> = side
            .queued
            .iter()
            .filter(|q| !self.runtime.read(cx).tail_queued.contains_key(&q.turn_id))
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
                let (edit, steer) = (matches!(intent, QueueIntent::Edit), matches!(intent, QueueIntent::Steer));
                this.runtime.update(cx, |rt, cx| rt.act_on_held(id.as_ref(), edit, steer, cx));
                return;
            }
            let why = match intent {
                QueueIntent::Edit => Unqueue::Edit,
                QueueIntent::Remove => Unqueue::Remove,
                QueueIntent::Steer => Unqueue::Steer,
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
        Some(
            div()
                .w_full()
                .px(px(TRANSCRIPT_PAD_X))
                .pb(px(scale::SP_3))
                .child(centred(
                    v_flex()
                        .w_full()
                        .gap(px(scale::SP_2))
                        .children(sent)
                        .when(!rows.is_empty(), |strip| {
                            strip.child(queue_strip("queue", rows).on_intent(move |id, i, window, cx| intent(&(id.clone(), i), window, cx)))
                        }),
                ))
                .into_any_element(),
        )
    }

    /// The `/` menu and the `@` picker, floating above the composer.
    pub(super) fn render_caret_menu(&self, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let menu = self.own_menu(cx)?;
        let (kind, selected, filter) = (menu.kind, menu.selected, menu.filter.clone());
        // The rows' cap: the room above the composer, under the centre
        // header, less the panel's padding and footer — so the whole
        // panel, footer and bottom corners included, always fits. The
        // panel is never clipped from outside (owner 2026-10-14: an outer
        // 560 px clip around a 560 px row column cut the footer and the
        // bottom corners off a long `/` menu).
        let room = f32::from(window.viewport_size().height) - CARET_MENU_CHROME;
        let max_rows = room.min(POPOVER_MAX_H);
        // The pointer moving over a row makes it the selection, so an arrow
        // continues from the row that is lit rather than the last one the
        // keyboard reached (live, 2026-10-16). The library only reports a
        // real move, so a resting pointer never takes the highlight.
        let overlays = self.overlays.clone();
        let hover = move |index: usize, _: &mut Window, cx: &mut gpui::App| {
            overlays.update(cx, |overlays, cx| {
                overlays.edit_menu(Some(kind), |menu| std::mem::replace(&mut menu.selected, index) != index, cx);
            });
        };
        let element = match kind {
            MenuKind::Command => {
                let (commands, skill_rows) = self.command_rows(&filter, cx);
                let mut sections = Vec::new();
                if !commands.is_empty() {
                    sections.push(CommandSection::new(
                        "Commands",
                        commands
                            .iter()
                            .map(|c| CommandItem::new(c.slash(), c.slash(), c.description()))
                            .collect(),
                    ));
                }
                if !skill_rows.is_empty() {
                    let wire = self.runtime.read(cx).provider_kind().as_str();
                    sections.push(CommandSection::new(
                        "Skills",
                        skill_rows
                            .iter()
                            .map(|s| {
                                // D64: Only / skills are marked with their
                                // mode; the rest wear their scope.
                                let tag = if matches!(
                                    s.activation,
                                    crate::skills::Activation::UserInvocableOnly
                                ) {
                                    format!("Only /{}", s.name)
                                } else {
                                    s.scope().to_owned()
                                };
                                // docs/90 4.11: the row reads as this provider
                                // mentions the skill (`$name` on Codex).
                                CommandItem::new(s.id.clone(), crate::skill_folders::mention(wire, s), s.summary())
                                    .source_tag(tag)
                            })
                            .collect(),
                    ));
                }
                if sections.is_empty() {
                    return None;
                }
                let pick = cx.listener(|this: &mut Self, id: &SharedString, window, cx| {
                    this.select_command(id, window, cx);
                });
                let menu = command_menu("command-menu", format!("/{filter}"), sections, selected).max_rows_height(max_rows);
                let menu = if crate::runtime::captures() { menu.at_rest() } else { menu };
                menu.on_select(move |id, window, cx| pick(id, window, cx)).on_hover(hover).into_any_element()
            }
            MenuKind::Mention => {
                let rows = self.mention_rows(&filter, cx);
                if rows.is_empty() {
                    return None;
                }
                // The `@` picker is its own view (plan 4.6): the ranked rows
                // are pushed in (it draws right after, in this same frame).
                let picker = self.mention_picker(cx)?;
                picker.update(cx, |picker, cx| {
                    picker.push_facts(cx, |delegate| {
                        delegate.paths = rows;
                        delegate.max_rows = max_rows;
                    })
                });
                picker.into_any_element()
            }
            // The chip pickers are anchored to their chips, and the shell's
            // menus to their own buttons — none of them hangs off the caret.
            MenuKind::Model | MenuKind::Effort | MenuKind::Mode | MenuKind::Provider | MenuKind::Folder => return None,
            MenuKind::Overflow
            | MenuKind::ViewOptions
            | MenuKind::Account
            | MenuKind::Project
                | MenuKind::SessionRow
                | MenuKind::RightViews
                | MenuKind::Plus => return None,
        };
        Some(
            popover_layer(
                div()
                    .id("caret-popover")
                    .absolute()
                    .bottom(px(POPOVER_GAP))
                    .left(px(0.0))
                    .right(px(0.0))
                    .child(element),
            )
            .into_any_element(),
        )
    }

    /// The `/` menu's two sections, filtered by what has been typed.
    /// The skills the `/` menu lists: the session provider's own (docs/82
    /// 5.5) — the managed catalog for a provider whose skills the Skills
    /// page manages (Muse), else what the provider itself listed (Claude
    /// Code's `init`), else none. Never another provider's list.
    ///
    /// docs/85 16.2: plus the shared skill folders — the ones this
    /// provider loads, described and minus the switched-off; on a provider
    /// that loads no folder, the same skills to paste.
    pub(super) fn menu_skills(&self, cx: &gpui::App) -> Vec<skills::Skill> {
        let rt = self.runtime.read(cx);
        let base = if rt.provider_kind().has(provider::ProviderTrait::ManagedSkills) {
            self.overlays.read(cx).skills_for(&rt.workspace).to_vec()
        } else {
            rt.provider_skills.clone()
        };
        crate::skill_folders::menu_rows(rt.provider_kind().as_str(), &rt.workspace, base)
    }

    pub(super) fn command_rows(&self, filter: &str, cx: &gpui::App) -> (Vec<Command>, Vec<skills::Skill>) {
        let needle = filter.to_lowercase();
        let commands: Vec<Command> = Command::ALL
            .into_iter()
            .filter(|c| c.slash().trim_start_matches('/').to_lowercase().starts_with(&needle))
            .filter(|c| c.offered_on(self.runtime.read(cx).provider_kind()))
            .filter(|c| *c != Command::Skills || crate::skills_page::skills_offered(cx))
            .collect();
        // D64: the menu shares the page's catalog — Off hidden — then the
        // menu's own prefix match and the F7 command-name shadow rule.
        let skill_rows: Vec<skills::Skill> = self
            .menu_skills(cx)
            .iter()
            .filter(|s| s.in_slash_menu())
            .filter(|s| s.name.to_lowercase().starts_with(&needle))
            // F7: a skill whose name is already a client command is hidden.
            // Muse ships `plan`, and the menu offering both `/plan` the mode and
            // `/plan` the skill — which do different things — was a trap.
            .filter(|s| !Command::ALL.iter().any(|c| c.slash().trim_start_matches('/') == s.name))
            // D64: the menu shares the page's catalog — Off hidden.
            .filter(|s| s.in_slash_menu())
            .take(SKILL_ROWS)
            .cloned()
            .collect();
        (commands, skill_rows)
    }

    /// The `@` picker's candidates, from the last background rank.
    ///
    /// The rank itself runs in [`SessionView::refresh_mentions`] off the UI
    /// thread; this only reads the cache, so render-adjacent code never scans
    /// 5 000 paths per keystroke. An empty query is the head of the walk
    /// order, which is a slice, not a rank. Everything is keyed by this
    /// session's root: a rank for another root's files never shows here.
    pub(super) fn mention_rows(&self, filter: &str, cx: &gpui::App) -> Vec<String> {
        let overlays = self.overlays.read(cx);
        let files = overlays.files_for(&self.runtime.read(cx).workspace);
        if filter.is_empty() {
            return files.iter().take(files::VISIBLE).map(|entry| entry.path.clone()).collect();
        }
        if self.mention.cache_for == filter
            && self.mention.root == self.runtime.read(cx).workspace
            && self.mention.files_len == files.len()
        {
            return self.mention.cache.clone();
        }
        // A rank is in flight (or not yet started): show the previous rank
        // while it narrows this filter, rather than an empty menu for a frame.
        if !self.mention.cache_for.is_empty()
            && self.mention.root == self.runtime.read(cx).workspace
            && filter.starts_with(&self.mention.cache_for)
        {
            return self.mention.cache.clone();
        }
        Vec::new()
    }

    /// Rank the `@` picker off the UI thread, latest keystroke wins.
    ///
    /// One filter in flight at a time; a rank that finishes after a newer
    /// keystroke started is dropped, so a fast typist never sees a stale list.
    pub(super) fn refresh_mentions(&mut self, filter: String, cx: &mut Context<Self>) {
        if filter.is_empty() {
            return;
        }
        let root = self.runtime.read(cx).workspace.clone();
        let files: Vec<files::FileEntry> = self.overlays.read(cx).files_for(&root).to_vec();
        let files_len = files.len();
        if self.mention.cache_for == filter && self.mention.root == root && self.mention.files_len == files_len {
            return;
        }
        if self.mention.pending.as_deref() == Some(filter.as_str())
            && self.mention.root == root
            && self.mention.files_len == files_len
        {
            return;
        }
        self.mention.epoch += 1;
        let epoch = self.mention.epoch;
        self.mention.pending = Some(filter.clone());
        self.mention.files_len = files_len;
        // The cache says what it was ranked for, exactly: a newer keystroke
        // always starts a newer rank (bumping the epoch), so whatever lands
        // here is either current or dropped above. The root rides along, so a
        // rank for another root's files can never land in this session.
        let wanted = filter.clone();
        let wanted_root = root.clone();
        let work =
            move || files::filter(&files, &filter).into_iter().map(|entry| entry.path.clone()).collect::<Vec<_>>();
        self.wire_call(cx, work, move |this: &mut Self, rows, cx| {
            if this.mention.epoch != epoch {
                return;
            }
            this.mention.pending = None;
            this.mention.cache_for = wanted;
            this.mention.root = wanted_root;
            this.mention.cache = rows;
            cx.notify();
        });
    }

    pub(super) fn render_composer(&self, cx: &mut Context<Self>) -> AnyElement {
        let blocked = self.runtime.read(cx).context().is_some_and(|meter| meter.pressure == ContextPressure::Blocked);
        let intent = cx.listener(|this: &mut Self, intent: &ComposerIntent, window, cx| match intent {
            ComposerIntent::Send => this.send(window, cx),
            ComposerIntent::Stop => this.runtime.update(cx, |rt, cx| rt.person_interrupt(cx)),
            ComposerIntent::Steer => this.steer(window, cx),
            ComposerIntent::Compact => this.runtime.update(cx, |rt, cx| rt.compact(cx)),
            ComposerIntent::ExitPlan => this.runtime.update(cx, |rt, cx| rt.set_plan(false, cx)),
            ComposerIntent::Attach => this.prompt_for_image(window, cx),
            ComposerIntent::Model => this.toggle_picker(MenuKind::Model, cx),
            ComposerIntent::Effort => this.toggle_picker(MenuKind::Effort, cx),
            ComposerIntent::Mode => this.toggle_picker(MenuKind::Mode, cx),
            ComposerIntent::Provider => this.toggle_picker(MenuKind::Provider, cx),
            ComposerIntent::TogglePlus => {
                this.toggle_plus_menu(cx);
            }
            ComposerIntent::RemoveChip(id) => this.runtime.update(cx, |rt, cx| rt.remove_chip(id, cx)),
            ComposerIntent::Folder => this.toggle_folder_picker(cx),
            ComposerIntent::Worktree => {
                if this.runtime.read(cx).new_row().is_some_and(|row| row.worktree.is_some()) && !this.runtime.read(cx).is_moving() {
                    cx.emit(SessionEvent::ToggleWorktree);
                }
            }
        });
        let plus = cx.listener(|this: &mut Self, id: &SharedString, window, cx| {
            this.close_plus_menu(cx);
            match id.as_ref() {
                "attach" => this.prompt_for_image(window, cx),
                "mention" => this.insert_sigil("@", window, cx),
                "commands" => this.insert_sigil("/", window, cx),
                _ => {}
            }
        });
        // An outside press reports here through the menu's occluding
        // catcher, so a click on `+` while open closes instead of
        // close-then-reopen.
        let plus_close = cx.listener(|this: &mut Self, _: &(), _, cx| {
            this.close_plus_menu(cx);
        });
        let plus_open = self.plus_open(cx);
        let plus_item = plus_menu(
            "plus",
            vec![
                // Photos only where the provider takes images (docs/82
                // 5.5): a Codex session attaches files.
                PlusMenuItem::new(
                    "attach",
                    IconName::Paperclip,
                    if self.runtime.read(cx).offers(provider::Capability::ImageInput) { "Attach file or photo" } else { "Attach file" },
                )
                .key("⌘U"),
                PlusMenuItem::new("mention", IconName::At, "Mention file").key("@"),
                PlusMenuItem::new("commands", IconName::Slash, "Slash commands").key("/"),
            ],
            plus_open,
        )
        .on_activate(move |id, window, cx| plus(id, window, cx))
        .on_close(move |window, cx| plus_close(&(), window, cx));
        let plus_item = if crate::runtime::captures() { plus_item.at_rest() } else { plus_item };
        // The chip wears the session's own provider mark: a Codex session
        // never shows the Muse "M".
        // v3 (canvas "Baaz v3", Composer A): one raised card with text
        // controls, on the transcript measure.
        let mut element = composer("composer", &self.composer, self.runtime.read(cx).display_provider().icon(), self.runtime.read(cx).model())
            .continue_in(self.runtime.read(cx).has_turns())
            .docked(true)
            .raised(true)
            .mode(self.runtime.read(cx).mode_label())
            .effort(crate::overlays::effort_label(self.runtime.read(cx).effort))
            .context_open(self.overlays.read(cx).stack.is_open(crate::overlay_stack::LayerKind::Meter))
            .plan(self.runtime.read(cx).plan)
            // docs/90 10.4: a leading `!` makes the draft a shell line.
            .shell(crate::session::is_shell_line(&self.composer.read(cx).value()))
            .chips(
                self.runtime.read(cx).images
                    .iter()
                    .map(|image| ComposerChip {
                        id: image.id.clone().into(),
                        kind: ComposerChipKind::Image,
                        label: image.name.clone().into(),
                        removable: true,
                        thumbnail: image.thumb.clone(),
                        detail: None,
                        state: if image.pending { ComposerChipState::Uploading } else { ComposerChipState::Ready },
                    })
                    .chain(self.runtime.read(cx).files.iter().map(|file| ComposerChip {
                        id: file.id.clone().into(),
                        kind: ComposerChipKind::File,
                        label: file.name.clone().into(),
                        removable: true,
                        thumbnail: None,
                        detail: Some(file.detail().into()),
                        state: ComposerChipState::Ready,
                    }))
                    .chain(self.runtime.read(cx).failed_chips.iter().map(|(id, name, reason)| ComposerChip {
                        id: id.clone().into(),
                        kind: ComposerChipKind::File,
                        label: name.clone().into(),
                        removable: true,
                        thumbnail: None,
                        detail: None,
                        state: ComposerChipState::Failed(reason.clone().into()),
                    }))
                    .collect(),
            )
            .quotes(
                self.runtime.read(cx).quotes
                    .iter()
                    .map(|quote| aui::composer::ComposerQuote {
                        id: quote.id.clone().into(),
                        text: quote_block_text(&quote.text, quote.code.is_some()).into(),
                        code: quote.code.clone().map(|(lang, n)| (lang.into(), n)),
                        location: quote.location.as_ref().map(|at| at.label().into()),
                        note: quote.note.clone().map(Into::into),
                    })
                    .collect(),
            )
            .streaming(self.runtime.read(cx).working())
            // Blocked context is the server refusing to take more, so the
            // composer refuses too and the meter offers the way out.
            // The draft's emptiness is a maintained flag, not a copy of the
            // whole draft made once a frame to be trimmed (finding
            // `performance-8`).
            .can_send(
                !blocked
                    && !self.runtime.read(cx).input_locked
                    && !self.runtime.read(cx).attachments_pending()
                    && (!self.draft_empty || self.runtime.read(cx).carries_a_message()),
            )
            .plus_menu(plus_open, Some(plus_item))
            .new_row(self.composer_new_row(cx))
            .on_intent(move |i, window, cx| intent(&i, window, cx));
        // The meter only where the provider reported real context (docs/82
        // 5.5): absent, never a running token sum.
        if let Some(meter) = self.runtime.read(cx).context() {
            element = element.context(meter);
        }
        for (anchor, menu) in self.render_pickers(cx) {
            element = element.chip_menu(anchor, menu);
        }
        element.into_any_element()
    }

    /// The chip pickers, each anchored to the chip that opens it.
    ///
    /// None of them is given an `on_hover`, on purpose: the component already
    /// lets the pointer win the highlight for as long as it is over a row, so an
    /// app that *also* wrote the pointer's row into `selected` would give the
    /// selection two owners — and the check, which marks the session's actual
    /// value, would wander with the mouse. The keyboard owns `selected`; the
    /// pointer owns its own highlight and reports only a click.
    /// The model picker's rows: the catalog, each model with its context
    /// limit and its `default` / `active` badges; with no catalog and a
    /// reason, the one reason row (never an empty menu). Effort is the
    /// composer's own chip: a row opens no submenu (owner 2026-11-27).
    pub(crate) fn model_menu_rows(&self, cx: &gpui::App) -> Vec<PickerRow> {
        let mut rows: Vec<PickerRow> = self
            .rt(cx).models
            .iter()
            .map(|m| {
                let mut row = PickerRow::new(
                    m.model_id.clone(),
                    m.display_label.clone(),
                    m.description.clone().unwrap_or_default(),
                );
                if let Some(limit) = m.context_limit {
                    row = row.meta(format!("{} ctx", compact_count(limit)));
                }
                // A catalog may flag any number of rows either way, so
                // both badges are drawn wherever they appear.
                if m.is_default {
                    row = row.badge("default");
                }
                if m.is_active {
                    row = row.badge("active");
                }
                row
            })
            .collect();
        // No catalog and a reason why: the row carries the typed
        // reason in its detail line, the way an `Unavailable`
        // capability explains itself. Never an empty menu.
        if rows.is_empty() {
            if let Some(reason) = self.runtime.read(cx).models_error.clone() {
                rows.push(PickerRow::new(
                    MODEL_UNAVAILABLE_ROW.to_owned(),
                    "Models unavailable".to_owned(),
                    reason,
                ));
            }
        }
        rows
    }

    /// The new-session row (docs/83 §5) for the composer: the folder
    /// control and, where it works, the worktree toggle — on an unsent
    /// draft only; both wait while the draft moves.
    fn composer_new_row(&self, cx: &gpui::App) -> Option<aui::composer::ComposerNewRow> {
        let rt = self.runtime.read(cx);
        let row = rt.new_row()?;
        let busy = rt.is_moving();
        let worktree = row.worktree.map(|on| match (busy, on) {
            (true, _) => aui::composer::ComposerWorktree::Busy,
            (false, true) => aui::composer::ComposerWorktree::On,
            (false, false) => aui::composer::ComposerWorktree::Off,
        });
        Some(aui::composer::ComposerNewRow { folder: row.folder.clone().into(), worktree, busy })
    }

    pub(super) fn render_pickers(&self, cx: &mut Context<Self>) -> Vec<(ComposerChipAnchor, AnyElement)> {
        let Some((kind, selected)) = self.own_menu(cx).map(|m| (m.kind, m.selected)) else {
            return Vec::new();
        };
        let close = cx.listener(|this: &mut Self, _: &(), _, cx| this.close_menu(cx));
        match kind {
            MenuKind::Model => {
                // The model picker is its own view (plan 4.6): the rows are
                // pushed in (it draws right after, in this same frame).
                let Some(picker) = self.model_picker(cx) else { return Vec::new() };
                let rows = self.model_menu_rows(cx);
                let note = self.runtime.read(cx).unlisted_model_note().map(SharedString::from);
                picker.update(cx, |picker, cx| {
                    picker.push_facts(cx, |delegate| {
                        delegate.rows = rows;
                        delegate.note = note;
                    })
                });
                vec![(ComposerChipAnchor::Model, picker.into_any_element())]
            }
            // The folder picker is its own view too; its rows were pushed
            // when it opened.
            MenuKind::Folder => {
                let Some(picker) = self.folder_picker(cx) else { return Vec::new() };
                vec![(ComposerChipAnchor::Folder, picker.into_any_element())]
            }
            MenuKind::Effort if !self.runtime.read(cx).effort_levels().is_empty() => {
                // D4 (docs/41 §2.10; the owner chose the slider, 2026-10-14):
                // the levels as stops, Default a row under the separator.
                let listed = self.runtime.read(cx).effort_options();
                let options = listed.options().unwrap_or_default();
                let levels: Vec<PickerRow> = options
                    .iter()
                    .filter(|o| o.effort.is_some())
                    .map(|o| PickerRow::new(crate::overlays::effort_row_id(o.effort), crate::overlays::effort_label(o.effort), o.detail.clone()))
                    .collect();
                // The Default row's own detail: the model's default level
                // where the provider names one (muse 1.4.9).
                let base = options
                    .iter()
                    .find(|o| o.effort.is_none())
                    .map_or_else(|| crate::overlays::effort_detail(None).to_owned(), |o| o.detail.clone());
                let default_detail = match listed.note() {
                    Some(note) => format!("{base} — {note}"),
                    None => base,
                };
                let default_row = PickerRow::new(crate::overlays::effort_row_id(None), crate::overlays::effort_label(None), default_detail);
                let current = self.runtime.read(cx).effort.and_then(|e| self.runtime.read(cx).effort_levels().iter().position(|l| *l == e));
                let change = cx.listener(|this: &mut Self, id: &SharedString, _, cx| {
                    if let Some(effort) = this.runtime.read(cx).effort_levels().into_iter().find(|e| crate::overlays::effort_row_id(Some(*e)) == id.as_ref()) {
                        this.runtime.update(cx, |rt, cx| rt.set_effort(Some(effort), cx));
                    }
                });
                let pick_default = cx.listener(|this: &mut Self, _: &SharedString, _, cx| this.pick_effort(None, cx));
                let menu = effort_slider_menu("effort-menu", levels, current, default_row, true)
                    .align_end(true)
                    .on_change(move |id, window, cx| change(id, window, cx))
                    .on_pick(move |id, window, cx| pick_default(id, window, cx))
                    .on_close(move |window, cx| close(&(), window, cx));
                let menu = if crate::runtime::captures() { menu.at_rest() } else { menu };
                vec![(ComposerChipAnchor::Effort, menu.into_any_element())]
            }
            MenuKind::Effort => {
                // The rows come from the provider for the selected model,
                // never from a constant: a model change re-derives them.
                // With no control the menu carries the typed reason row,
                // the way the model picker does for an empty catalog.
                let listed = self.runtime.read(cx).effort_options();
                let mut rows: Vec<PickerRow> = listed
                    .options()
                    .map(|options| {
                        options
                            .iter()
                            .map(|option| {
                                PickerRow::new(
                                    crate::overlays::effort_row_id(option.effort),
                                    crate::overlays::effort_label(option.effort),
                                    option.detail.clone(),
                                )
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                if rows.is_empty() {
                    if let crate::overlays::EffortOptions::Unavailable(reason) = &listed {
                        rows.push(PickerRow::new(
                            crate::overlays::EFFORT_UNAVAILABLE_ROW.to_owned(),
                            "Effort unavailable".to_owned(),
                            reason.clone(),
                        ));
                    }
                }
                // The off-catalog note rides the Default row's muted detail
                // line: the rows stay the levels, and the note explains
                // whose validation they carry.
                if let Some(note) = listed.note() {
                    if let Some(first) = rows.first_mut() {
                        *first = PickerRow::new(
                            crate::overlays::effort_row_id(None),
                            crate::overlays::effort_label(None),
                            format!(
                                "{} — {note}",
                                crate::overlays::effort_detail(None)
                            ),
                        );
                    }
                }
                let pick = cx.listener(|this: &mut Self, id: &SharedString, _, cx| {
                    if id.as_ref() == crate::overlays::EFFORT_UNAVAILABLE_ROW {
                        if let crate::overlays::EffortOptions::Unavailable(reason) =
                            this.runtime.read(cx).effort_options()
                        {
                            this.toast("Effort unavailable", reason, cx);
                        }
                        this.close_menu(cx);
                        return;
                    }
                    if let Some(options) = this.runtime.read(cx).effort_options().options() {
                        if let Some(option) = options
                            .iter()
                            .find(|o| crate::overlays::effort_row_id(o.effort) == id.as_ref())
                        {
                            this.pick_effort(option.effort, cx);
                        }
                    }
                });
                let menu = effort_menu("effort-menu", rows, selected, true)
                    .align_end(true)
                    .on_pick(move |id, window, cx| pick(id, window, cx))
                    .on_close(move |window, cx| close(&(), window, cx));
                let menu = if crate::runtime::captures() { menu.at_rest() } else { menu };
                vec![(ComposerChipAnchor::Effort, menu.into_any_element())]
            }
            MenuKind::Mode => {
                // The session provider's own modes, in its words (docs/82
                // 5.5): the registry's declaration, never a fixed list.
                let rows: Vec<PickerRow> = self
                    .runtime
                    .read(cx)
                    .provider_kind()
                    .descriptor()
                    .modes
                    .iter()
                    .map(|declared| {
                        // An unavailable mode says why on its detail line;
                        // the pick restates it rather than switching.
                        let detail = self
                            .rt(cx)
                            .mode_unavailable(declared.id)
                            .unwrap_or_else(|| declared.description.to_owned());
                        PickerRow::new(format!("{:?}", declared.id), declared.label, detail)
                    })
                    .collect();
                let pick = cx.listener(|this: &mut Self, id: &SharedString, _, cx| {
                    let mode = this.runtime.read(cx).modes().into_iter().find(|m| format!("{m:?}") == id.as_ref());
                    if let Some(mode) = mode {
                        this.pick_mode(mode, cx);
                    }
                });
                let menu = mode_menu("mode-menu", rows, selected, true)
                    .align_end(true)
                    .on_pick(move |id, window, cx| pick(id, window, cx))
                    .on_close(move |window, cx| close(&(), window, cx));
                let menu = if crate::runtime::captures() { menu.at_rest() } else { menu };
                vec![(ComposerChipAnchor::Mode, menu.into_any_element())]
            }
            MenuKind::Provider => {
                let rows = provider_picker_rows(self.runtime.read(cx).provider_kind(), self.runtime.read(cx).has_turns());
                let pick = cx.listener(|this: &mut Self, id: &SharedString, _, cx| {
                    this.pick_provider(id.as_ref(), cx);
                });
                // D4: the provider picker — marks and names only, 240 wide.
                // A session that has started cannot switch in place: picking
                // another provider continues it there (a hand-off), so the
                // menu says "Continue in…" (docs/82 8.5); a draft's says
                // "Provider".
                let title = if self.runtime.read(cx).has_turns() { "Continue in…" } else { "Provider" };
                let menu = provider_menu("provider-menu", rows, selected, true)
                    .title(title)
                    .on_pick(move |id, window, cx| pick(id, window, cx))
                    .on_close(move |window, cx| close(&(), window, cx));
                let menu = if crate::runtime::captures() { menu.at_rest() } else { menu };
                vec![(ComposerChipAnchor::Provider, menu.into_any_element())]
            }
            MenuKind::Command
            | MenuKind::Mention
            | MenuKind::Overflow
            | MenuKind::ViewOptions
            | MenuKind::Account
            | MenuKind::Project
                | MenuKind::SessionRow
                | MenuKind::RightViews
                | MenuKind::Plus => Vec::new(),
        }
    }
}

/// The provider menu's rows for a session on `current`, drawn from
/// [`SessionRuntime::provider_rows`]: the enabled providers, mark and name,
/// the current one checked. A fresh session swaps to the pick; a session
/// with turns keeps its lane, so the pick opens the hand-off confirm (the
/// menu reads "Continue in…" there).
fn provider_picker_rows(current: ProviderId, has_turns: bool) -> Vec<PickerRow> {
    SessionRuntime::provider_rows_for(
        current,
        has_turns,
        &crate::settings_providers::live_visible_provider_ids(),
    )
    .into_iter()
    .map(|row| {
        let mark = ProviderId::parse_known(&row.id).map(|id| id.icon());
        let row_ = PickerRow::new(row.id, row.label, row.detail);
        match mark {
            Some(mark) => row_.mark(mark),
            None => row_,
        }
    })
    .collect()
}

/// The 1-based line highlight a link target carries (B9), end exclusive:
/// `#L42` bands line 42, `#L10-L20` bands lines 10 through 20, `:42`
/// (and `:42:3`, a `line:col` viewer hint) bands line 42. `None` when the
/// target names no lines. Pure: the `#…` fragment never reaches
/// [`resolve_link_path`], and a bare `:line` never reaches the path.
pub(crate) fn parse_link_lines(raw: &str) -> Option<std::ops::Range<u32>> {
    let no_scheme = raw.strip_prefix("file://").unwrap_or(raw);
    if let Some((_base, frag)) = no_scheme.split_once('#') {
        let nums = frag.strip_prefix('L').unwrap_or(frag);
        let (first, rest) = match nums.split_once('-') {
            Some((first, rest)) => (first, Some(rest.strip_prefix('L').unwrap_or(rest))),
            None => (nums, None),
        };
        let start: u32 = first.parse().ok().filter(|line| *line >= 1)?;
        let end: u32 = match rest {
            Some(rest) => rest.parse().ok().filter(|line| *line >= start).unwrap_or(start),
            None => start,
        };
        return Some(start..end.saturating_add(1));
    }
    // No fragment: up to two trailing `:digits` groups (`:line`, then an
    // optional `:col`); stripping runs inside-out, so the last group
    // stripped is the line.
    let mut base = no_scheme;
    let mut line: Option<u32> = None;
    for _ in 0..2 {
        let Some(ix) = base.rfind(':') else { break };
        let tail = &base[ix + 1..];
        if tail.is_empty() || !tail.bytes().all(|byte| byte.is_ascii_digit()) {
            break;
        }
        line = tail.parse().ok().filter(|parsed| *parsed >= 1);
        base = &base[..ix];
    }
    line.map(|start| start..start.saturating_add(1))
}

/// `%XX` escapes decoded; anything malformed stays as written.
pub(crate) fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = text.get(i + 1..i + 3).filter(|hex| hex.bytes().all(|b| b.is_ascii_hexdigit()));
            if let Some(byte) = hex.and_then(|hex| u8::from_str_radix(hex, 16).ok()) {
                out.push(byte);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| text.to_owned())
}

/// Resolve a markdown link target to a filesystem path, without touching the
/// filesystem: accept `file://`, strip the `#L…` fragment and the trailing
/// `:line` viewer hint (see [`parse_link_lines`]), take an absolute path
/// as is (even outside the session workspace), join a relative one onto the
/// workspace, and normalise `..` lexically. Whether anything opens is the
/// caller's decision: only an existing path ever does.
pub(crate) fn resolve_link_path(workspace: &Path, raw: &str) -> PathBuf {
    // A `file://` URL is percent-encoded (an agent screenshot under
    // `Application Support` is `…/Application%20Support/…`); a bare path is not.
    let decoded;
    let no_scheme = match raw.strip_prefix("file://") {
        Some(url) => {
            decoded = percent_decode(url);
            decoded.as_str()
        }
        None => raw,
    };
    let base = no_scheme.split_once('#').map(|(base, _)| base).unwrap_or(no_scheme);
    let mut path_part = base;
    for _ in 0..2 {
        let Some(ix) = path_part.rfind(':') else { break };
        if path_part[ix + 1..].is_empty()
            || !path_part[ix + 1..].bytes().all(|byte| byte.is_ascii_digit())
        {
            break;
        }
        path_part = &path_part[..ix];
    }
    let candidate = if Path::new(path_part).is_absolute() {
        PathBuf::from(path_part)
    } else {
        workspace.join(path_part.trim_start_matches('/'))
    };
    let mut normalized = PathBuf::new();
    for component in candidate.components() {
        match component {
            std::path::Component::ParentDir => {
                normalized.pop();
            }
            std::path::Component::CurDir => {}
            other => normalized.push(other.as_os_str()),
        }
    }
    normalized
}

/// The transcript's wheel handler: a zero-size canvas over the list that
/// takes every scroll event in the **capture** phase and accumulates its
/// vertical delta on the view. `render_transcript` drains
/// the sum into exactly one [`gpui::ListState::scroll_by`] per frame, so one
/// frame's work no longer grows with the event rate.
///
/// Capture, not bubble, is the only phase that can win here. `list()`
/// registers its own handler during its paint, and `Interactivity::paint`
/// registers a container's listeners *before* painting its children, so in
/// the bubble phase — which runs in reverse registration order — the list
/// always runs before anything wrapping it. A parent `on_scroll_wheel` plus
/// `stop_propagation` is useless against it. Capture runs in registration
/// order and precedes every bubble handler, so this one gets there first and
/// stops the event before `list()` ever sees it.
///
/// See the call site for why `list()`'s own arithmetic had to go.
fn wheel_capture(cx: &mut Context<SessionView>) -> gpui::AnyElement {
    let view = cx.entity().downgrade();
    gpui::canvas(
        // Prepaint: gpui's own hitbox, so the wheel goes to whatever is
        // actually on top. A palette or menu over the transcript owns the
        // pointer, and `should_handle_scroll` is the same test `list()` and
        // every `div` scroll container use.
        move |bounds, window, _cx| window.insert_hitbox(bounds, gpui::HitboxBehavior::Normal),
        move |_bounds, hitbox, window, _cx| {
            window.on_mouse_event(move |event: &gpui::ScrollEvent, phase, window, cx| {
                if phase != gpui::DispatchPhase::Capture || !hitbox.should_handle_scroll(window) {
                    return;
                }
                let delta = event.delta.pixel_delta(window.line_height());
                // A gesture that is more sideways than not belongs to
                // whatever is under it — a wide markdown table is the one
                // horizontally scrollable thing inside a turn.
                if delta.y.abs() < delta.x.abs() {
                    return;
                }
                // Taken whether or not it moves us: a zero sample that
                // reaches `list()` is exactly what resets its accumulator.
                // The list counts pixels from the top, the wheel counts
                // travel, and they run opposite ways; the drain negates.
                cx.stop_propagation();
                let _ = view.update(cx, |view, cx| {
                    view.push_wheel(delta.y);
                    cx.notify();
                });
            });
        },
    )
    .absolute()
    .size_full()
    .into_any_element()
}

impl SessionView {
    // The always-on capability strip is gone (X4): refusals surface at
    // the point of use — the steer/stop/shell/compact/fork controls
    // banner the registry's own reason when invoked — and "Answer
    // questions" has no control, so it simply disappears.

}

/// The inline progress row's words (see [`SessionView::inline_progress`]).
#[derive(Clone)]
pub(super) struct InlineProgress {
    pub(super) phase: String,
    elapsed: Option<SharedString>,
    note: Option<String>,
    /// The row's own Stop, when the wait may never end by itself.
    pub(super) stop: Option<StopHandler>,
}

/// What [`InlineProgress`]'s Stop does.
type StopHandler = Rc<dyn Fn(&mut gpui::App)>;

/// How long the provider may be silent over an open call before the row says
/// Baaz is waiting on it.
const SILENT_AFTER_MS: i64 = 120_000;

impl InlineProgress {
    /// The row: the braille lead and the shimmering phase, then the elapsed
    /// time and what is queued, faint. No key hint — Esc still interrupts.
    fn row(&self, cx: &gpui::App) -> AnyElement {
        let mut row = status_row("progress", self.phase.clone()).lead(StatusLead::Braille).shimmer(true);
        if let Some(elapsed) = self.elapsed.clone() {
            row = row.elapsed(elapsed);
        }
        if let Some(note) = self.note.clone() {
            row = row.note(note);
        }
        let Some(stop) = self.stop.clone() else { return row.into_any_element() };
        h_flex()
            .items_center()
            .child(row)
            .child(
                aui::workbench::text_action("progress-stop", "Stop", None, scale::H_SM, cx)
                    .aria_label("Stop this turn")
                    .on_click(move |_, _, cx| stop(cx)),
            )
            .into_any_element()
    }
}


#[cfg(feature = "probe")]
#[cfg(test)]
mod tests {
    use super::*;

    /// The pill clears whatever stands on the composer. Seated on the
    /// composer alone it covered the plan banner's words (owner 2026-11-04);
    /// with nothing there it stays where docs/41 §2.9 has it.
    #[test]
    fn the_jump_pill_clears_the_stack_over_the_composer() {
        assert_eq!(jump_pill_lift(0.0), 8.0);
        assert_eq!(jump_pill_lift(44.0), 52.0);
    }

    /// Speed S4: a streamed refresh — the resumed pairing, the resumed
    /// clock, the row offset and the card sites kept above the rebuilt
    /// turn — leaves exactly what a whole-transcript refresh builds.
    #[gpui::test]
    fn a_streamed_refresh_matches_a_full_one(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        use super::super::events::bench_support::{capture_events, last_turn_lines, renamed_turn};
        let (mut folder, events) = capture_events("synthetic-stress-300.jsonl");
        let last_turn = last_turn_lines("synthetic-stress-300.jsonl", "t-stress-300");
        let vc = cx.add_empty_window();
        vc.update(|window, cx| {
            let host = crate::session::SessionHost {
                provider_id: "meta".to_owned(),
                workspace: "/tmp/streamed-refresh".to_owned(),
                overlays: cx.new(|_| crate::overlays::Overlays::default()),
                capture: crate::runtime::CaptureToken::default(),
                terminal_host: None,
            };
            let view = cx.new(|cx| crate::session::SessionView::new("synthetic-stress-300".to_owned(), host, window, cx));
            view.update(cx, |view, cx| {
                view.runtime().clone().update(cx, |rt, cx| rt.fold_provider_events(events, cx));
                view.refresh_render_cache(cx);
                // Something sent with an attachment pairs with a user turn.
                let text = match view.cached_turns.iter().find(|turn| matches!(&***turn, Turn::User { .. })).map(|t| &**t) {
                    Some(Turn::User { text, .. }) => text.clone(),
                    _ => panic!("the capture has a user turn"),
                };
                view.runtime().as_mut(cx).sent_items.push(crate::sent::SentItem { text, annotations: Some(Default::default()), ..Default::default() });
                view.refresh_render_full(None, crate::layout::Layout::get(cx).fold_finished_turns, cx);
                for n in 0..5 {
                    for event in renamed_turn(&mut folder, &last_turn, 900 + n) {
                        view.runtime().clone().update(cx, |rt, cx| rt.fold_provider_events(vec![event], cx));
                        view.refresh_render_cache(cx);
                    }
                }
                let streamed = (
                    view.rows.as_ref().clone(),
                    view.row_counts.clone(),
                    view.cached_pending_approval.clone(),
                    view.sent_pairs.keys().cloned().collect::<std::collections::BTreeSet<_>>(),
                    view.cached_full_output.keys().cloned().collect::<std::collections::BTreeSet<_>>(),
                    view.card_sites.iter().map(|site| (site.turn_ix, site.turn_id.clone(), site.shells.clone())).collect::<Vec<_>>(),
                    view.cached_turns.len(),
                );
                assert!(!streamed.3.is_empty(), "the sent item paired");
                view.refresh_render_full(None, crate::layout::Layout::get(cx).fold_finished_turns, cx);
                let full = (
                    view.rows.as_ref().clone(),
                    view.row_counts.clone(),
                    view.cached_pending_approval.clone(),
                    view.sent_pairs.keys().cloned().collect::<std::collections::BTreeSet<_>>(),
                    view.cached_full_output.keys().cloned().collect::<std::collections::BTreeSet<_>>(),
                    view.card_sites.iter().map(|site| (site.turn_ix, site.turn_id.clone(), site.shells.clone())).collect::<Vec<_>>(),
                    view.cached_turns.len(),
                );
                assert_eq!(streamed, full);
            });
        });
    }

    /// docs/82 5.7: an ACP recording (`fixtures/acp/permission.jsonl`) folds
    /// through the registry — its provider's own `replay`, no adapter named
    /// here — into the blocks the transcript draws, on a session of that
    /// provider, and the view draws them.
    #[cfg(feature = "probe")]
    #[gpui::test]
    fn an_acp_recording_renders_its_blocks(cx: &mut gpui::TestAppContext) {
        use aui_protocol::{ApprovalState, Block, ToolKind, ToolStatus};
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/acp/permission.jsonl");
        let text = std::fs::read_to_string(&path).expect("the fixture reads");
        let (id, replay) = crate::providers::replay(&text).expect("a registered provider reads the recording");
        assert_eq!(id.as_str(), "acp", "the recording is ACP's own");
        let vc = cx.add_empty_window();
        let view = vc.update(|window, cx| {
            let host = crate::session::SessionHost {
                provider_id: id.as_str().to_owned(),
                workspace: "/tmp/acp-recording".to_owned(),
                overlays: cx.new(|_| crate::overlays::Overlays::default()),
                capture: crate::runtime::CaptureToken::default(),
                terminal_host: None,
            };
            let view = cx.new(|cx| crate::session::SessionView::new("acp-recording".to_owned(), host, window, cx));
            view.update(cx, |view, cx| {
                view.runtime().clone().update(cx, |rt, cx| rt.load_replay(replay, cx));
                view.refresh_render_cache(cx);
            });
            view
        });
        vc.update(|_, cx| {
            let view = view.read(cx);
            assert_eq!(view.rt(cx).session_id, "sess-permission", "the view follows the recording's session");
            let turns: Vec<&Turn> = view.cached_turns.iter().map(|turn| &**turn).collect();
            assert!(matches!(turns.first(), Some(Turn::User { text, .. }) if text == "Run the test suite."), "{turns:?}");
            let Some(Turn::Assistant { blocks, .. }) = turns.get(1) else { panic!("the agent's turn: {turns:?}") };
            assert!(matches!(&blocks[0], Block::Text { text, streaming: false } if text == "I'll run the tests."), "{blocks:?}");
            assert!(
                matches!(&blocks[1], Block::ToolCall { kind: ToolKind::Shell, status: ToolStatus::Success, target, .. } if target == "cargo test --workspace"),
                "{blocks:?}"
            );
            assert!(
                matches!(&blocks[2], Block::Approval { state: ApprovalState::AllowedOnce { exit_code: 0, .. }, choices, .. } if choices.len() == 3),
                "{blocks:?}"
            );
            assert!(matches!(&blocks[3], Block::Text { text, .. } if text == "All 42 tests pass."), "{blocks:?}");
            assert!(!view.rows.is_empty(), "the transcript has rows to draw");
        });
        vc.draw(gpui::point(gpui::px(0.), gpui::px(0.)), gpui::size(gpui::px(900.), gpui::px(800.)), |_, _| {
            view.clone().into_any_element()
        });
    }

    /// The render cache (docs/51 #6, P2): one streamed turn's events at the
    /// end of a 300-turn-and-growing session — apply plus
    /// `refresh_render_cache` per event, the work streaming costs before
    /// layout, which must not grow with the transcript — and the
    /// whole-transcript refresh a fresh or handoff view takes.
    #[gpui::test]
    #[ignore = "bench: run with --ignored --nocapture"]
    fn bench_render_cache(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        use super::super::events::bench_support::{capture_events, last_turn_lines, renamed_turn};
        let (folder, events) = capture_events("synthetic-stress-300.jsonl");
        let folder = std::cell::RefCell::new(folder);
        let last_turn = last_turn_lines("synthetic-stress-300.jsonl", "t-stress-300");
        let vc = cx.add_empty_window();
        vc.update(|window, cx| {
            let new_view = |window: &mut Window, cx: &mut gpui::App| {
                let host = crate::session::SessionHost {
                    provider_id: "meta".to_owned(),
                    workspace: "/tmp/bench-render-cache".to_owned(),
                    overlays: cx.new(|_| crate::overlays::Overlays::default()),
                    capture: crate::runtime::CaptureToken::default(),
                    terminal_host: None,
                };
                // The capture's own session id: any other folds nothing.
                let session_id = "synthetic-stress-300".to_owned();
                cx.new(|cx| crate::session::SessionView::new(session_id, host, window, cx))
            };
            let mut c = crate::perf_budget::bench_criterion();
            // A view holding the capture plus `extra` more turns (the
            // capture's last turn, renamed), each iteration streaming one
            // turn more into it. Rebuilt (untimed) every 50 turns, so each
            // bench measures at its own length and the two lengths compare:
            // the per-turn cost must not grow with the transcript.
            let mut next = 0usize;
            let grown_view = |extra: usize, next: &mut usize, window: &mut Window, cx: &mut gpui::App| {
                let view = new_view(window, cx);
                view.update(cx, |view, cx| {
                    view.runtime().clone().update(cx, |rt, cx| rt.fold_provider_events(events.clone(), cx));
                    for _ in 0..extra {
                        *next += 1;
                        let turn = renamed_turn(&mut folder.borrow_mut(), &last_turn, *next);
                        view.runtime().clone().update(cx, |rt, cx| rt.fold_provider_events(turn, cx));
                    }
                    view.refresh_render_cache(cx);
                });
                view
            };
            for (label, extra) in [("render_cache/stream_turn_at_300", 0usize), ("render_cache/stream_turn_at_3000", 2_700)] {
                let mut view = grown_view(extra, &mut next, window, cx);
                let base = view.read(cx).cached_turns.len();
                assert!(base >= 300 + extra, "the capture and {extra} more turns folded: {base}");
                let mut appended = 0usize;
                c.bench_function(label, |b| {
                    b.iter_custom(|iters| {
                        let mut total = std::time::Duration::ZERO;
                        for _ in 0..iters {
                            if appended == 50 {
                                view = grown_view(extra, &mut next, window, cx);
                                appended = 0;
                            }
                            next += 1;
                            appended += 1;
                            let at = std::time::Instant::now();
                            let turn = renamed_turn(&mut folder.borrow_mut(), &last_turn, next);
                            view.update(cx, |view, cx| {
                                for event in turn {
                                    view.runtime().clone().update(cx, |rt, cx| rt.fold_provider_events(vec![event], cx));
                                    view.refresh_render_cache(cx);
                                }
                            });
                            total += at.elapsed();
                        }
                        total
                    })
                });
                assert!(view.read(cx).cached_turns.len() > base, "the streamed turns landed");
            }
            let view = new_view(window, cx);
            view.update(cx, |view, cx| {
                view.runtime().clone().update(cx, |rt, cx| rt.fold_provider_events(events.clone(), cx));
                view.refresh_render_cache(cx);
                assert!(view.cached_turns.len() >= 300, "the capture folded: {} turns", view.cached_turns.len());
            });
            c.bench_function("render_cache/full_300", |b| {
                b.iter(|| view.update(cx, |view, cx| view.refresh_render_full(None, crate::layout::Layout::get(cx).fold_finished_turns, cx)))
            });
            c.final_summary();
        });
    }

    fn workspace() -> PathBuf {
        PathBuf::from("/Users/someone/Projects/baaz")
    }

    #[test]
    fn an_absolute_path_inside_the_workspace_is_used_as_is() {
        assert_eq!(
            resolve_link_path(&workspace(), "/Users/someone/Projects/baaz/assets"),
            PathBuf::from("/Users/someone/Projects/baaz/assets")
        );
    }

    #[test]
    fn a_relative_path_joins_onto_the_workspace() {
        assert_eq!(
            resolve_link_path(&workspace(), "assets/logo.png"),
            PathBuf::from("/Users/someone/Projects/baaz/assets/logo.png")
        );
    }

    /// Item 4: an absolute path outside the workspace resolves as is — the
    /// existence check at open time, not the workspace boundary, decides.
    #[test]
    fn an_absolute_path_outside_the_workspace_resolves_as_is() {
        assert_eq!(resolve_link_path(&workspace(), "/etc/passwd"), PathBuf::from("/etc/passwd"));
        assert_eq!(resolve_link_path(&workspace(), "/tmp/scratch/note.txt"), PathBuf::from("/tmp/scratch/note.txt"));
    }

    #[test]
    fn dotdot_normalises_lexically_without_rejection() {
        assert_eq!(resolve_link_path(&workspace(), "../outside"), PathBuf::from("/Users/someone/Projects/outside"));
        assert_eq!(
            resolve_link_path(&workspace(), "assets/../../outside"),
            PathBuf::from("/Users/someone/Projects/outside")
        );
        assert_eq!(
            resolve_link_path(&workspace(), "assets/../src/main.rs"),
            PathBuf::from("/Users/someone/Projects/baaz/src/main.rs")
        );
    }

    fn tool_block(kind: aui_protocol::ToolKind, status: aui_protocol::ToolStatus) -> Block {
        Block::ToolCall {
            id: "call-1".to_owned(),
            kind,
            verb: "Ran".to_owned(),
            target: "npm test".to_owned(),
            status,
            duration_ms: None,
            body: aui_protocol::ToolBody::Shell { output_lines: Vec::new(), exit_code: None, live: true },
            diff_stat: None,
        }
    }

    fn approval_block(state: aui_protocol::ApprovalState) -> Block {
        Block::Approval {
            id: "appr-1".to_owned(),
            tool: "Bash".to_owned(),
            command: "rm -rf /tmp/x".to_owned(),
            reason: "clean up".to_owned(),
            cwd: "/tmp".to_owned(),
            capabilities: Vec::new(),
            scope: aui_protocol::ApprovalScope::ThisCommand,
            body_kind: aui_protocol::ApprovalBodyKind::Command,
            state,
            rule: None,
            choices: Vec::new(),
            stages: Vec::new(),
            current_stage: None,
            badges: aui_protocol::ApprovalBadges::default(),
            feedback: None,
            resolved_by: None,
            changes: Vec::new(),
        }
    }

    #[test]
    fn a_pending_approval_outranks_a_running_tool() {
        let blocks = vec![
            tool_block(aui_protocol::ToolKind::Shell, aui_protocol::ToolStatus::Running),
            approval_block(aui_protocol::ApprovalState::Pending),
        ];
        assert_eq!(SessionView::status_phase_for_blocks(&blocks).as_deref(), Some("Waiting for approval…"));
    }

    #[test]
    fn a_running_tool_names_its_family() {
        let blocks = vec![tool_block(aui_protocol::ToolKind::Shell, aui_protocol::ToolStatus::Running)];
        assert_eq!(SessionView::status_phase_for_blocks(&blocks).as_deref(), Some("Running command…"));
        let done = vec![tool_block(aui_protocol::ToolKind::Shell, aui_protocol::ToolStatus::Success)];
        assert_eq!(SessionView::status_phase_for_blocks(&done), None);
    }

    #[test]
    fn a_growing_trace_reads_as_thinking() {
        let blocks = vec![Block::Thinking {
            text: "hmm".to_owned(),
            elapsed_ms: 0,
            summary: None,
            state: aui_protocol::ThinkingState::Thinking,
        }];
        assert_eq!(SessionView::status_phase_for_blocks(&blocks).as_deref(), Some("Thinking…"));
        let settled = vec![Block::Text { text: "done".into(), streaming: false }];
        assert_eq!(SessionView::status_phase_for_blocks(&settled), None);
    }

    #[test]
    fn a_trailing_line_number_is_not_part_of_the_path() {
        assert_eq!(
            resolve_link_path(&workspace(), "src/main.rs:12"),
            PathBuf::from("/Users/someone/Projects/baaz/src/main.rs")
        );
        assert_eq!(
            resolve_link_path(&workspace(), "/Users/someone/Projects/baaz/src/main.rs:12"),
            PathBuf::from("/Users/someone/Projects/baaz/src/main.rs")
        );
    }

    /// B9: `#L…` fragments, `:line` suffixes and `file://` all resolve to
    /// the bare path — the viewer hint rides the event, never the path.
    #[test]
    fn link_suffixes_resolve_to_the_bare_path() {
        assert_eq!(
            resolve_link_path(&workspace(), "src/main.rs#L42"),
            PathBuf::from("/Users/someone/Projects/baaz/src/main.rs")
        );
        assert_eq!(
            resolve_link_path(&workspace(), "src/main.rs#L10-L20"),
            PathBuf::from("/Users/someone/Projects/baaz/src/main.rs")
        );
        assert_eq!(
            resolve_link_path(&workspace(), "file:///Users/someone/Projects/baaz/src/main.rs"),
            PathBuf::from("/Users/someone/Projects/baaz/src/main.rs")
        );
        assert_eq!(
            resolve_link_path(&workspace(), "file:///Users/someone/Projects/baaz/src/main.rs#L42"),
            PathBuf::from("/Users/someone/Projects/baaz/src/main.rs")
        );
        assert_eq!(
            resolve_link_path(&workspace(), "src/main.rs:42:3"),
            PathBuf::from("/Users/someone/Projects/baaz/src/main.rs")
        );
        // An agent screenshot's link: the URL's escapes decode, a bare path's do not.
        assert_eq!(
            resolve_link_path(&workspace(), "file:///Users/someone/Library/Application%20Support/baaz/agent-shots/shot-1.png"),
            PathBuf::from("/Users/someone/Library/Application Support/baaz/agent-shots/shot-1.png")
        );
        assert_eq!(resolve_link_path(&workspace(), "file:///a/b%2"), PathBuf::from("/a/b%2"));
        assert_eq!(resolve_link_path(&workspace(), "/a/100%20"), PathBuf::from("/a/100%20"));
    }

    /// B9: the line highlight each suffix form carries (end exclusive).
    #[test]
    fn link_suffixes_parse_to_line_ranges() {
        assert_eq!(parse_link_lines("src/main.rs#L42"), Some(42..43));
        assert_eq!(parse_link_lines("src/main.rs#L10-L20"), Some(10..21));
        assert_eq!(parse_link_lines("src/main.rs#L10-20"), Some(10..21));
        assert_eq!(parse_link_lines("src/main.rs:42"), Some(42..43));
        assert_eq!(parse_link_lines("src/main.rs:42:3"), Some(42..43));
        assert_eq!(parse_link_lines("file:///x/src/main.rs#L7"), Some(7..8));
        assert_eq!(parse_link_lines("src/main.rs"), None);
        assert_eq!(parse_link_lines("src/main.rs#L"), None);
        assert_eq!(parse_link_lines("src/main.rs#section"), None);
    }

    /// D6 follow-up (docs/43 §0): a selection in a tool's output quotes as
    /// code — its text exactly, language "shell", the turn as its source —
    /// and the span stays with the output's owner for the flash.
    #[gpui::test]
    fn a_selection_in_tool_output_quotes_as_shell_code(cx: &mut gpui::TestAppContext) {
        use aui::transcript::{MessageSelection, SelectionEndpoint, SelectionKey};
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let view = vc.update(|window, cx| {
            let host = crate::session::SessionHost {
                provider_id: "echo".to_owned(),
                workspace: std::env::temp_dir().to_string_lossy().into_owned(),
                overlays: cx.new(|_| crate::overlays::Overlays::default()),
                capture: crate::runtime::CaptureToken::default(),
                terminal_host: None,
            };
            cx.new(|cx| crate::session::SessionView::new("s-1".to_owned(), host, window, cx))
        });
        let lines: Vec<String> = vec!["$ cargo test".into(), "\u{1b}[32mok\u{1b}[0m 12 passed".into(), "``` not a fence".into()];
        let text = aui::transcript::output_text(&lines, true);
        let source = crate::transcript::output_source(&text, "shell");
        let owner = crate::transcript::output_owner("t-1", "call-9");
        let start = text.find("ok 12").expect("stripped");
        let end = text.len();
        let span = MessageSelection::new(
            SelectionEndpoint { cell: SelectionKey::new("code0"), offset: start },
            SelectionEndpoint { cell: SelectionKey::new("code0"), offset: end },
        )
        .expect("a span");
        vc.update(|window, cx| {
            view.update(cx, |view, cx| {
                std::rc::Rc::make_mut(&mut view.span_held).insert(owner.clone(), (source.clone(), span.clone()));
                view.step_quote(window, cx).expect("a held span quotes");
                let quote = view.rt(cx).quotes.first().cloned().expect("a quote");
                assert_eq!(quote.text, "ok 12 passed\n``` not a fence", "the output's own text, ANSI stripped, fence kept intact");
                assert_eq!(quote.source.as_deref(), Some("t-1"), "the source is the turn");
                assert_eq!(quote.code, Some(("shell".to_string(), 2)), "a shell code quote of two lines");
                assert_eq!(quote.span.as_ref().map(|(o, _)| o.as_str()), Some(owner.as_str()), "the flash goes to the output");
            })
        });
    }

    /// A fresh Muse session names no model before its first turn: its
    /// catalog lists Muse's models as they are, with no row invented from
    /// the provider id (the chip read "muse" with a checked "muse" row).
    #[gpui::test]
    fn a_fresh_muse_catalog_invents_no_provider_row(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let view = vc.update(|window, cx| {
            let host = crate::session::SessionHost {
                provider_id: "muse".to_owned(),
                workspace: std::env::temp_dir().to_string_lossy().into_owned(),
                overlays: cx.new(|_| crate::overlays::Overlays::default()),
                capture: crate::runtime::CaptureToken::default(),
                terminal_host: None,
            };
            cx.new(|cx| crate::session::SessionView::new("s-1".to_owned(), host, window, cx))
        });
        vc.update(|_, cx| {
            view.update(cx, |view, cx| {
                let row = |id: &str, default: bool| provider::ModelSummary {
                    id: id.to_owned(),
                    label: id.to_owned(),
                    is_default: default,
                    ..Default::default()
                };
                view.runtime().clone().update(cx, |rt, cx| rt.apply_model_catalog(vec![row("spark", false), row("spark-contributor", true)], "meta", cx));
                let ids: Vec<&str> = view.rt(cx).models.iter().map(|m| m.model_id.as_str()).collect();
                assert_eq!(ids, ["spark", "spark-contributor"], "no row for the provider id");
                assert_eq!(view.rt(cx).model_id(), "spark-contributor", "the chip reads the default model");
            })
        });
    }

    /// A Muse session's history can end on a turn that never finished (a run
    /// cut off mid-turn). Reopening it must not read Working: Muse announces
    /// its turns, so the view never infers one from the transcript.
    #[gpui::test]
    fn a_muse_history_turn_that_never_finished_is_not_working(cx: &mut gpui::TestAppContext) {
        use aui_protocol::{Delta, Turn, TurnMeta};
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let view = vc.update(|window, cx| {
            let host = crate::session::SessionHost {
                provider_id: "muse".to_owned(),
                workspace: std::env::temp_dir().to_string_lossy().into_owned(),
                overlays: cx.new(|_| crate::overlays::Overlays::default()),
                capture: crate::runtime::CaptureToken::default(),
                terminal_host: None,
            };
            cx.new(|cx| crate::session::SessionView::new("s-1".to_owned(), host, window, cx))
        });
        vc.update(|_, cx| {
            view.update(cx, |view, cx| {
                assert_eq!(view.rt(cx).provider_kind(), crate::providers::ProviderId::Muse);
                view.runtime().clone().update(cx, |rt, cx| rt.fold_provider_events(
                    vec![provider::ProviderEvent::Deltas {
                        session_id: Some("s-1".to_owned()),
                        deltas: vec![Delta::TurnStarted {
                            turn: Turn::Assistant {
                                id: "a-cut".to_owned(),
                                blocks: Vec::new(),
                                meta: TurnMeta::default(),
                                timestamp: None,
                            },
                        }],
                    }],
                    cx,
                ));
                assert!(!view.rt(cx).busy(), "a history turn with no end is not work in progress");
                // A live start still is.
                view.runtime().clone().update(cx, |rt, cx| rt.fold_provider_events(
                    vec![provider::ProviderEvent::TurnRunning { session_id: "s-1".into(), turn_id: "a-new".into() }],
                    cx,
                ));
                assert!(view.rt(cx).busy(), "the announced turn runs");
            })
        });
    }

    /// docs/43 §0: a sent quote's click scrolls back to its source and
    /// flashes the span it was quoted from, once, fading; a quote whose
    /// span is unknown (a reopened session) scrolls without a flash.
    #[gpui::test]
    fn a_sent_quote_flashes_its_source_span_once(cx: &mut gpui::TestAppContext) {
        use aui::transcript::{MessageSelection, SelectionEndpoint, SelectionKey};
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let view = vc.update(|window, cx| {
            let host = crate::session::SessionHost {
                provider_id: "echo".to_owned(),
                workspace: std::env::temp_dir().to_string_lossy().into_owned(),
                overlays: cx.new(|_| crate::overlays::Overlays::default()),
                capture: crate::runtime::CaptureToken::default(),
                terminal_host: None,
            };
            cx.new(|cx| crate::session::SessionView::new("s-1".to_owned(), host, window, cx))
        });
        let span = MessageSelection::new(
            SelectionEndpoint { cell: SelectionKey::new("p0"), offset: 2 },
            SelectionEndpoint { cell: SelectionKey::new("p0"), offset: 9 },
        )
        .expect("a span");
        // Quoting keeps the span with the draft …
        vc.update(|window, cx| {
            view.update(cx, |view, cx| view.add_quote_with_span("the words".into(), Some("t-1".into()), None, Some(("t-1".into(), span.clone())), window, cx));
            assert_eq!(view.read(cx).rt(cx).quotes[0].span.as_ref().map(|(_, s)| s), Some(&span));
        });
        // … and a sent one is remembered by its source and words.
        vc.update(|_, cx| {
            view.update(cx, |view, cx| {
                view.runtime().as_mut(cx).sent_quote_spans.insert(("t-1".into(), "the words".into()), ("t-1".into(), span.clone()));
            })
        });
        vc.update(|_, cx| {
            view.update(cx, |view, cx| {
                view.scroll_to_quote("t-1", "the words\n", cx);
                let (turn, flashed, strength) = view.quote_flash_now().expect("the source flashes");
                assert_eq!((turn.as_str(), &flashed), ("t-1", &span));
                assert!(strength > 0.5 && strength <= 1.0, "it starts near full tint: {strength}");
                view.quote_flash = view.quote_flash.take().map(|(_, t, s)| (std::time::Instant::now() - super::super::QUOTE_FLASH, t, s));
                assert!(view.quote_flash_now().is_none(), "once: it ends after the flash");
                view.scroll_to_quote("t-1", "other words", cx);
                assert!(view.quote_flash_now().is_none(), "no span known, no flash");
            })
        });
    }

    /// docs/82 7.1: lines from the right pane land as a code quote that
    /// keeps its location, the chip's caption names the file and lines,
    /// and the same lines from another file are a second quote.
    #[gpui::test]
    fn pane_lines_become_a_located_quote(cx: &mut gpui::TestAppContext) {
        use crate::session::{QuoteLocation, QuoteSide};
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let view = vc.update(|window, cx| {
            let host = crate::session::SessionHost {
                provider_id: "echo".to_owned(),
                workspace: std::env::temp_dir().to_string_lossy().into_owned(),
                overlays: cx.new(|_| crate::overlays::Overlays::default()),
                capture: crate::runtime::CaptureToken::default(),
                terminal_host: None,
            };
            cx.new(|cx| crate::session::SessionView::new("s-1".to_owned(), host, window, cx))
        });
        let at = |path: &str| QuoteLocation { path: path.into(), first: 6, last: 8, side: QuoteSide::File };
        vc.update(|window, cx| {
            view.update(cx, |view, cx| {
                view.add_quote("a\nb\nc".into(), None, Some(("rust".into(), 3)), Some(at("src/lib.rs")), None, window, cx);
                view.add_quote("a\nb\nc".into(), None, Some(("rust".into(), 3)), Some(at("src/lib.rs")), None, window, cx);
                view.add_quote("a\nb\nc".into(), None, Some(("rust".into(), 3)), Some(at("src/main.rs")), None, window, cx);
            });
            let quotes = view.read(cx).rt(cx).quotes.clone();
            assert_eq!(quotes.len(), 2, "the same lines from the same file add nothing");
            assert_eq!(quotes[0].location, Some(at("src/lib.rs")));
            assert_eq!(quotes[0].code, Some(("rust".into(), 3)));
            assert_eq!(quotes[0].source, None);
            let chip = aui::composer::ComposerQuote { id: "q".into(), text: "a".into(), code: Some(("rust".into(), 3)), location: quotes[0].location.as_ref().map(|l| l.label().into()), note: None };
            assert_eq!(chip.caption().as_deref(), Some("src/lib.rs:6–8 · 3 lines"));
        });
    }

    /// docs/82 7.3: the quotes become the composer's drafts and the model's prompt the
    /// way 7.1's do: the line comment with its location above the fence.
    #[gpui::test]
    fn sent_quotes_land_as_drafts_with_their_location(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let view = vc.update(|window, cx| {
            let host = crate::session::SessionHost {
                provider_id: "echo".to_owned(),
                workspace: std::env::temp_dir().to_string_lossy().into_owned(),
                overlays: cx.new(|_| crate::overlays::Overlays::default()),
                capture: crate::runtime::CaptureToken::default(),
                terminal_host: None,
            };
            cx.new(|cx| crate::session::SessionView::new("s-pr".to_owned(), host, window, cx))
        });
        let pr = crate::git_ops::pr_fixture("failing").expect("recorded");
        let check = crate::right_pr::check_quote(&pr.check_list[0]);
        let line = crate::right_pr::comment_quote(pr.comments.iter().find(|c| matches!(c.kind, crate::git_ops::CommentKind::Line { old_side: false, .. })).expect("line"));
        vc.update(|window, cx| {
            view.update(cx, |view, cx| {
                for q in [check.clone(), line.clone()] {
                    // Exactly what the root does with the pane's Quote event.
                    view.add_quote(q.text, None, Some((q.lang, q.lines)), q.location, None, window, cx);
                }
            });
            let quotes = view.read(cx).rt(cx).quotes.clone();
            assert_eq!(quotes.len(), 2);
            assert_eq!((quotes[0].location.clone(), quotes[0].code.clone()), (None, Some(("text".into(), 2))));
            assert_eq!(quotes[1].location, line.location);
            let prompt = super::super::commands::quoted_prompt(&quotes, "Fix these.");
            assert!(prompt.contains("```text\nCheck `test` failed (FAILURE)"), "{prompt}");
            assert!(prompt.contains("A review comment on src/lib.rs, line 7:\n```text\nada commented:"), "{prompt}");
            assert!(prompt.ends_with("Fix these."));
        });
    }

    /// B9: a plain URL click emits an in-app open, never the system
    /// browser; a ⌘-click (and a `mailto:` link) stays external.
    #[gpui::test]
    fn url_clicks_emit_open_url_with_cmd_staying_external(cx: &mut gpui::TestAppContext) {
        use std::cell::RefCell;
        use std::rc::Rc;
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let root = std::env::temp_dir().join(format!("baaz-link-url-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("probe dir");
        let vc = cx.add_empty_window();
        let view = vc.update(|window, cx| {
            let overlays = cx.new(|_| crate::overlays::Overlays::default());
            let host = crate::session::SessionHost {
                provider_id: "echo".to_owned(),
                workspace: root.to_string_lossy().into_owned(),
                overlays: overlays.clone(),
                capture: crate::runtime::CaptureToken::default(),
                terminal_host: None,
            };
            cx.new(|cx| crate::session::SessionView::new("s-1".to_owned(), host, window, cx))
        });
        // The subscription outlives the clicks below; emitted events flush
        // when the update that raised them ends.
        let seen: Rc<RefCell<Vec<(String, bool)>>> = Rc::new(RefCell::new(Vec::new()));
        let record = Rc::clone(&seen);
        let _sub = vc.update(|_, cx| {
            cx.subscribe(&view, move |_, event: &crate::session::SessionEvent, _| {
                if let crate::session::SessionEvent::OpenUrl { url, external } = event {
                    record.borrow_mut().push((url.clone(), *external));
                }
            })
        });
        vc.update(|_, cx| {
            view.update(cx, |view, cx| {
                view.handle_link(LinkTarget::Url("https://example.com/page".to_owned()), false, cx);
                view.handle_link(LinkTarget::Url("https://example.com/cmd".to_owned()), true, cx);
                view.handle_link(LinkTarget::Url("mailto:ada@example.com".to_owned()), false, cx);
            });
        });
        vc.update(|_, _| {
            assert_eq!(
                *seen.borrow(),
                vec![
                    ("https://example.com/page".to_owned(), false),
                    ("https://example.com/cmd".to_owned(), true),
                    ("mailto:ada@example.com".to_owned(), true),
                ],
                "a plain click opens in-app; a ⌘-click and mailto: stay external"
            );
        });
        let _ = std::fs::remove_dir_all(&root);
    }

    /// B9: a plain path click emits a reveal with the resolved path and
    /// its lines; a ⌘-click never emits (it keeps "open in default app").
    #[gpui::test]
    fn path_clicks_emit_reveal_with_lines(cx: &mut gpui::TestAppContext) {
        use std::cell::RefCell;
        use std::rc::Rc;
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let root = std::env::temp_dir().join(format!("baaz-link-path-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("src")).expect("probe dir");
        std::fs::write(root.join("src").join("main.rs"), "fn main() {}\n").expect("probe file");
        let vc = cx.add_empty_window();
        type Reveals = Vec<(PathBuf, Option<std::ops::Range<u32>>)>;
        let seen: Rc<RefCell<Reveals>> = Rc::new(RefCell::new(Vec::new()));
        let record = Rc::clone(&seen);
        let view = vc.update(|window, cx| {
            let overlays = cx.new(|_| crate::overlays::Overlays::default());
            let host = crate::session::SessionHost {
                provider_id: "echo".to_owned(),
                workspace: root.to_string_lossy().into_owned(),
                overlays: overlays.clone(),
                capture: crate::runtime::CaptureToken::default(),
                terminal_host: None,
            };
            cx.new(|cx| crate::session::SessionView::new("s-1".to_owned(), host, window, cx))
        });
        let _sub = vc.update(|_, cx| {
            cx.subscribe(&view, move |_, event: &crate::session::SessionEvent, _| {
                if let crate::session::SessionEvent::RevealPath { abs, highlight } = event {
                    record.borrow_mut().push((abs.clone(), highlight.clone()));
                }
            })
        });
        vc.update(|_, cx| {
            view.update(cx, |view, cx| {
                view.handle_link(LinkTarget::Path("src/main.rs#L2".to_owned()), false, cx);
                view.handle_link(LinkTarget::Path("src/main.rs".to_owned()), true, cx);
            });
        });
        vc.update(|_, _| {
            assert_eq!(
                *seen.borrow(),
                vec![(root.join("src").join("main.rs"), Some(2..3))],
                "a plain click reveals with its lines; the ⌘-click emits nothing"
            );
        });
        let opened = OPENED_EXTERNALLY.with(|opened| opened.borrow().clone());
        assert_eq!(opened, vec![root.join("src").join("main.rs")], "the ⌘-click opens in the default app");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Item 4: the existence check behind the open decision — a file inside
    /// the workspace, a directory, and an absolute path outside it all
    /// exist (so they open); only the missing path toasts.
    #[test]
    fn the_existence_check_covers_files_dirs_and_outside_paths() {
        let root = std::env::temp_dir().join(format!("baaz-link-resolve-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("sub")).expect("probe dir");
        std::fs::write(root.join("sub").join("note.txt"), "hi").expect("probe file");
        assert!(std::fs::metadata(resolve_link_path(&root, "sub/note.txt")).is_ok(), "inside file");
        assert!(std::fs::metadata(resolve_link_path(&root, "sub")).is_ok(), "inside dir");
        assert!(std::fs::metadata(resolve_link_path(&root, "/tmp")).is_ok(), "outside dir");
        assert!(std::fs::metadata(resolve_link_path(&root, "sub/gone.txt")).is_err(), "missing file");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[gpui::test]
    fn missing_linked_paths_toast_quietly(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let root = std::env::temp_dir().join(format!("baaz-link-probe-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("sub")).expect("probe dir");
        let vc = cx.add_empty_window();
        vc.update(|window, cx| {
            let overlays = cx.new(|_| crate::overlays::Overlays::default());
            let host = crate::session::SessionHost {
                provider_id: "echo".to_owned(),
                workspace: root.to_string_lossy().into_owned(),
                overlays: overlays.clone(),
                capture: crate::runtime::CaptureToken::default(),
                terminal_host: None,
            };
            let view = cx.new(|cx| crate::session::SessionView::new("s-1".to_owned(), host, window, cx));
            let toasts = |cx: &gpui::App| overlays.read(cx).toasts.len();
            view.update(cx, |view, cx| view.reveal_workspace_path("sub/gone.txt", cx));
            view.update(cx, |view, cx| view.reveal_workspace_path("/tmp/definitely-not-here-xyz", cx));
            view.update(cx, |view, cx| view.reveal_workspace_path("sub/gone.txt:12", cx));
            assert_eq!(toasts(cx), 3, "missing paths toast instead of opening");
            for toast in overlays.read(cx).toasts.iter() {
                assert_eq!(toast.title.as_ref(), "Link");
                assert!(
                    toast.body.starts_with("No such file: "),
                    "quiet missing-file toast, got: {}",
                    toast.body
                );
            }
        });
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_fresh_session_offers_every_provider_as_a_swap() {
        // No turns: every backend is a plain row — picking one swaps the
        // empty session. Ids stay the wire ids the pick handler parses
        // back; only the labels differ per menu state.
        for current in ProviderId::all() {
            let rows = provider_picker_rows(current, false);
            assert_eq!(rows.len(), 3);
            for (row, id) in rows.iter().zip(ProviderId::all()) {
                assert_eq!(row.id.as_ref(), id.as_str());
                assert_eq!(row.label.as_ref(), id.label());
            }
        }
    }

    /// D4 (docs/41 §2.10): the provider picker is the providers only —
    /// three rows, each its own name and mark, whether or not the session
    /// has turns. Picking another one with turns is the hand-off (the
    /// pick, not a row of its own).
    #[test]
    fn a_session_with_turns_still_lists_providers_only() {
        let rows = provider_picker_rows(ProviderId::Muse, true);
        let ids: Vec<&str> = rows.iter().map(|row| row.id.as_ref()).collect();
        assert_eq!(ids, vec!["claude-code", "codex", "muse"], "the one provider order");
        for (row, id) in rows.iter().zip(ProviderId::all()) {
            assert_eq!(row.label.as_ref(), id.label());
        }
    }

    /// §8's transcript half, against the real render cache: fold the
    /// destination's own turns, show the prefix, and read what the frame
    /// would draw.
    fn handoff_user(id: &str, text: &str) -> aui_protocol::Turn {
        aui_protocol::Turn::User {
            id: id.to_owned(),
            text: text.to_owned(),
            attachments: vec![],
            mentions: vec![],
            timestamp: None,
        }
    }

    fn handoff_reply(id: &str, text: &str) -> aui_protocol::Turn {
        aui_protocol::Turn::Assistant {
            id: id.to_owned(),
            blocks: vec![aui_protocol::Block::Text { text: text.to_owned(), streaming: false }],
            meta: Default::default(),
            timestamp: None,
        }
    }

    fn handoff_destination(
        vc: &mut gpui::VisualTestContext,
        session_id: &str,
        provider_id: &str,
    ) -> gpui::Entity<crate::session::SessionView> {
        vc.update(|window, cx| {
            let overlays = cx.new(|_| crate::overlays::Overlays::default());
            let host = crate::session::SessionHost {
                provider_id: provider_id.to_owned(),
                workspace: "/tmp/ws".to_owned(),
                overlays,
                capture: crate::runtime::CaptureToken::default(),
                terminal_host: None,
            };
            cx.new(|cx| crate::session::SessionView::new(session_id.to_owned(), host, window, cx))
        })
    }

    fn handoff_origin(from: ProviderId) -> crate::handoff::HandoffOrigin {
        crate::handoff::HandoffOrigin {
            source_session: "src-1".to_owned(),
            from,
            from_model: String::new(),
        }
    }

    fn cached_ids(
        vc: &mut gpui::VisualTestContext,
        view: &gpui::Entity<crate::session::SessionView>,
    ) -> Vec<String> {
        vc.update(|_, cx| {
            view.read(cx).cached_turns.iter().map(|turn| turn.id().to_owned()).collect()
        })
    }

    fn cached_handoff_dividers(
        vc: &mut gpui::VisualTestContext,
        view: &gpui::Entity<crate::session::SessionView>,
    ) -> Vec<String> {
        vc.update(|_, cx| {
            view.read(cx)
                .cached_turns
                .iter()
                .flat_map(|turn| match &**turn {
                    aui_protocol::Turn::Assistant { blocks, .. } => blocks.clone(),
                    aui_protocol::Turn::User { .. } => vec![],
                })
                .filter_map(|block| match block {
                    aui_protocol::Block::Marker { kind: aui_protocol::MarkerKind::HandOff { .. }, text } => {
                        Some(text)
                    }
                    _ => None,
                })
                .collect()
        })
    }

    #[gpui::test]
    fn a_destination_view_draws_prefix_divider_then_own_turns(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let view = handoff_destination(vc, "dest-1", "codex");
        let pack = "Continuing a session handed off from Claude Code. Context follows.";
        vc.update(|_, cx| {
            view.update(cx, |view, cx| {
                view.runtime().as_mut(cx).store.ensure_live(aui_protocol::Provider::Codex, "gpt-5", "/tmp/ws");
                view.runtime().as_mut(cx).store.apply_deltas(vec![
                        aui_protocol::Delta::TurnStarted { turn: handoff_user("u-pack", pack) },
                        aui_protocol::Delta::TurnStarted {
                            turn: handoff_reply("a2", "Got it — ready to continue…"),
                        },
                        aui_protocol::Delta::TurnStarted { turn: handoff_user("u2", "Keep going") },
                    ],
                );
            });
            view.update(cx, |view, cx| {
                view.runtime().clone().update(cx, |rt, cx| rt.show_handoff_prefix(
                    handoff_origin(ProviderId::ClaudeCode),
                    vec![
                        handoff_user("u1", "Name three ferry routes"),
                        handoff_reply("a1", "Cormorant, Heron, Gull"),
                    ],
                    crate::handoff_snapshot::divider_text(
                        ProviderId::ClaudeCode,
                        ProviderId::Codex,
                        Some("gpt-5"),
                        Some(2),
                    ),
                    Some(pack.to_owned()),
                    Some("Handed off from Claude Code: the goal".to_owned()),
                    cx,
                ));
            });
        });
        assert_eq!(
            cached_ids(vc, &view),
            vec!["u1", "a1", "handoff-divider-dest-1", "u2"],
            "prefix…, one divider, own turns — no user bubble for the pack, \
             and no echo for the pack's one-sentence acknowledgement"
        );
        assert_eq!(
            cached_handoff_dividers(vc, &view),
            vec!["Continued in Codex from Claude Code · gpt-5 · 2 messages carried".to_owned()],
            "the divider says what crossed over"
        );
        // The pack stays in the provider history: the fold still holds it,
        // only the frame does not draw it.
        let folded: Vec<String> = vc.update(|_, cx| {
            view.read(cx)
                .rt(cx).session()
                .map(|s| s.turns.iter().map(|t| t.id().to_owned()).collect())
                .unwrap_or_default()
        });
        assert_eq!(folded, vec!["u-pack", "a2", "u2"]);
    }

    #[gpui::test]
    fn a_replayed_destination_hides_the_pack_by_its_summary(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let view = handoff_destination(vc, "dest-r", "codex");
        vc.update(|_, cx| {
            view.update(cx, |view, cx| {
                view.runtime().as_mut(cx).store.ensure_live(aui_protocol::Provider::Codex, "gpt-5", "/tmp/ws");
                view.runtime().as_mut(cx).store.apply_deltas(vec![
                        // A replay substitutes the summary for the whole pack.
                        aui_protocol::Delta::TurnStarted {
                            turn: handoff_user("u-pack", "Handed off from Muse: the goal"),
                        },
                        aui_protocol::Delta::TurnStarted {
                            turn: handoff_reply("a1", "Got it — ready to continue…"),
                        },
                    ],
                );
            });
            view.update(cx, |view, cx| {
                view.runtime().clone().update(cx, |rt, cx| rt.show_handoff_prefix(
                    handoff_origin(ProviderId::Muse),
                    vec![],
                    crate::handoff_snapshot::fallback_text(ProviderId::Muse),
                    Some("Continuing a session handed off from Muse. Context follows.".to_owned()),
                    Some("Handed off from Muse: the goal".to_owned()),
                    cx,
                ));
            });
        });
        // The pack bubble hides by its summary — and the acknowledgement
        // answering it hides too, so a replayed destination opens on the
        // divider alone until real turns arrive.
        assert_eq!(cached_ids(vc, &view), vec!["handoff-divider-dest-r"]);
        assert_eq!(
            cached_handoff_dividers(vc, &view),
            vec!["Continued from Muse — earlier turns are in the previous session".to_owned()]
        );
    }

    #[gpui::test]
    fn a_real_first_prompt_is_never_hidden_as_a_pack(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let view = handoff_destination(vc, "dest-k", "codex");
        vc.update(|_, cx| {
            view.update(cx, |view, cx| {
                view.runtime().as_mut(cx).store.ensure_live(aui_protocol::Provider::Codex, "gpt-5", "/tmp/ws");
                view.runtime().as_mut(cx).store.apply_deltas(vec![aui_protocol::Delta::TurnStarted {
                        turn: handoff_user("u1", "A real first prompt"),
                    }],
                );
            });
            view.update(cx, |view, cx| {
                view.runtime().clone().update(cx, |rt, cx| rt.show_handoff_prefix(
                    handoff_origin(ProviderId::Muse),
                    vec![],
                    crate::handoff_snapshot::fallback_text(ProviderId::Muse),
                    Some("Continuing a session handed off from Muse".to_owned()),
                    Some("Handed off from Muse: x".to_owned()),
                    cx,
                ));
            });
        });
        assert_eq!(cached_ids(vc, &view), vec!["handoff-divider-dest-k", "u1"]);
    }

    #[gpui::test]
    fn a_two_hop_chain_shows_two_dividers_in_order(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        // B's transcript: A's turns, the A→B divider, B's own reply. C's
        // snapshot is exactly this, so C shows A, divider, B, divider, C.
        let vc = cx.add_empty_window();
        let view_b = handoff_destination(vc, "hop-b", "claude-code");
        vc.update(|_, cx| {
            view_b.update(cx, |view, cx| {
                view.runtime().as_mut(cx).store.ensure_live(aui_protocol::Provider::Claude, "m", "/tmp/ws");
                view.runtime().as_mut(cx).store.apply_deltas(vec![aui_protocol::Delta::TurnStarted {
                        turn: handoff_reply("ab", "Got it — ready to continue…"),
                    }],
                );
            });
            view_b.update(cx, |view, cx| {
                view.runtime().clone().update(cx, |rt, cx| rt.show_handoff_prefix(
                    handoff_origin(ProviderId::Muse),
                    vec![
                        handoff_user("ua", "Plan Greyport"),
                        handoff_reply("aa", "Three ferry routes…"),
                    ],
                    crate::handoff_snapshot::divider_text(
                        ProviderId::Muse,
                        ProviderId::ClaudeCode,
                        None,
                        Some(2),
                    ),
                    Some("pack-a".to_owned()),
                    Some("display-a".to_owned()),
                    cx,
                ));
            });
        });
        let prefix_b: Vec<aui_protocol::Turn> = vc.update(|_, cx| {
            view_b.read(cx).cached_turns.iter().map(|turn| (**turn).clone()).collect()
        });
        let view_c = handoff_destination(vc, "hop-c", "codex");
        vc.update(|_, cx| {
            view_c.update(cx, |view, cx| {
                view.runtime().as_mut(cx).store.ensure_live(aui_protocol::Provider::Codex, "gpt-5", "/tmp/ws");
                view.runtime().as_mut(cx).store.apply_deltas(vec![aui_protocol::Delta::TurnStarted {
                        turn: handoff_reply("ac", "Got it — ready to continue…"),
                    }],
                );
            });
            view_c.update(cx, |view, cx| {
                view.runtime().clone().update(cx, |rt, cx| rt.show_handoff_prefix(
                    crate::handoff::HandoffOrigin {
                        source_session: "hop-b".to_owned(),
                        from: ProviderId::ClaudeCode,
                        from_model: String::new(),
                    },
                    prefix_b,
                    crate::handoff_snapshot::divider_text(
                        ProviderId::ClaudeCode,
                        ProviderId::Codex,
                        Some("gpt-5"),
                        Some(1),
                    ),
                    Some("pack-b".to_owned()),
                    Some("display-b".to_owned()),
                    cx,
                ));
            });
        });
        assert_eq!(
            cached_ids(vc, &view_c),
            vec!["ua", "aa", "handoff-divider-hop-b", "ab", "handoff-divider-hop-c", "ac"]
        );
        let dividers = cached_handoff_dividers(vc, &view_c);
        assert_eq!(dividers.len(), 2, "one divider per hop");
        assert!(dividers[0].contains("in Claude Code from Muse"), "A→B first, got: {}", dividers[0]);
        assert!(dividers[1].contains("in Codex from Claude Code"), "B→C second, got: {}", dividers[1]);
    }

    /// A pack turn that ends failed reports its reason — and only its own
    /// reply counts: the acknowledgement answering it, or a later turn
    /// failing, is never the handoff's failure.
    #[gpui::test]
    fn a_pack_turn_that_fails_reports_its_reason(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let view = handoff_destination(vc, "dest-f", "codex");
        let pack = "Continuing a session handed off from Claude Code. Context follows.";
        let display = "Handed off from Claude Code: the goal";
        let reason = "model `gpt-6-astra` does not exist or you lack access";
        vc.update(|_, cx| {
            view.update(cx, |view, cx| {
                view.runtime().as_mut(cx).store.ensure_live(aui_protocol::Provider::Codex, "gpt-5", "/tmp/ws");
                // turn/started, then the pack's terminal failure.
                view.runtime().as_mut(cx).store.apply_deltas(vec![
                        aui_protocol::Delta::TurnStarted { turn: handoff_user("u-pack", pack) },
                        aui_protocol::Delta::TurnStarted {
                            turn: aui_protocol::Turn::Assistant {
                                id: "a-pack".to_owned(),
                                blocks: vec![],
                                meta: Default::default(),
                                timestamp: None,
                            },
                        },
                        aui_protocol::Delta::BlockAdded {
                            turn_id: "a-pack".to_owned(),
                            block: aui_protocol::Block::Error {
                                title: "Model error".to_owned(),
                                detail: reason.to_owned(),
                                retryable: false,
                            },
                        },
                    ],
                );
            });
            view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.note_handoff_pack(pack.to_owned(), display.to_owned(), cx)));
        });
        assert_eq!(
            vc.update(|_, cx| view.read(cx).rt(cx).pack_turn_failed_reason()),
            Some(reason.to_owned()),
            "the failed pack turn reports the turn's reason"
        );
        // The muse lane folds the short display form, not the full pack:
        // the same failure still reports.
        let view_display = handoff_destination(vc, "dest-fd", "muse");
        vc.update(|_, cx| {
            view_display.update(cx, |view, cx| {
                view.runtime().as_mut(cx).store.ensure_live(aui_protocol::Provider::Muse, "m", "/tmp/ws");
                view.runtime().as_mut(cx).store.apply_deltas(vec![
                        aui_protocol::Delta::TurnStarted { turn: handoff_user("u-pack", display) },
                        aui_protocol::Delta::TurnStarted {
                            turn: aui_protocol::Turn::Assistant {
                                id: "a-pack".to_owned(),
                                blocks: vec![aui_protocol::Block::Error {
                                    title: "Model error".to_owned(),
                                    detail: reason.to_owned(),
                                    retryable: false,
                                }],
                                meta: Default::default(),
                                timestamp: None,
                            },
                        },
                    ],
                );
            });
            view_display.update(cx, |view, cx| {
                view.runtime().clone().update(cx, |rt, cx| rt.note_handoff_pack(pack.to_owned(), display.to_owned(), cx))
            });
        });
        assert_eq!(
            vc.update(|_, cx| view_display.read(cx).rt(cx).pack_turn_failed_reason()),
            Some(reason.to_owned()),
            "the display form matches too"
        );
    }

    /// A pack turn the model acknowledged answers cleanly: no failure to
    /// report, and a later turn failing stays that turn's business.
    #[gpui::test]
    fn an_answered_pack_turn_reports_no_failure(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let view = handoff_destination(vc, "dest-ok", "codex");
        let pack = "Continuing a session handed off from Claude Code. Context follows.";
        vc.update(|_, cx| {
            view.update(cx, |view, cx| {
                view.runtime().as_mut(cx).store.ensure_live(aui_protocol::Provider::Codex, "gpt-5", "/tmp/ws");
                view.runtime().as_mut(cx).store.apply_deltas(vec![
                        aui_protocol::Delta::TurnStarted { turn: handoff_user("u-pack", pack) },
                        aui_protocol::Delta::TurnStarted {
                            turn: handoff_reply("a-pack", "Got it — ready to continue…"),
                        },
                        // A later turn failing is not the handoff failing.
                        aui_protocol::Delta::TurnStarted { turn: handoff_user("u2", "Keep going") },
                        aui_protocol::Delta::TurnStarted {
                            turn: aui_protocol::Turn::Assistant {
                                id: "a2".to_owned(),
                                blocks: vec![aui_protocol::Block::Error {
                                    title: "Model error".to_owned(),
                                    detail: "overloaded".to_owned(),
                                    retryable: true,
                                }],
                                meta: Default::default(),
                                timestamp: None,
                            },
                        },
                    ],
                );
            });
            view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.note_handoff_pack(pack.to_owned(), "display".to_owned(), cx)));
        });
        assert_eq!(
            vc.update(|_, cx| view.read(cx).rt(cx).pack_turn_failed_reason()),
            None,
            "an answered pack turn reports nothing, whatever later turns do"
        );
    }

    /// An error card the pack reply answers past is a recoverable card
    /// inside a successful reply, not a failed pack turn: only a reply
    /// whose last word is the error counts.
    #[gpui::test]
    fn an_error_card_inside_a_completed_reply_reports_no_failure(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let view = handoff_destination(vc, "dest-recoverable", "codex");
        let pack = "Continuing a session handed off from Claude Code. Context follows.";
        vc.update(|_, cx| {
            view.update(cx, |view, cx| {
                view.runtime().as_mut(cx).store.ensure_live(aui_protocol::Provider::Codex,
                    "gpt-5",
                    "/tmp/ws",
                );
                view.runtime().as_mut(cx).store.apply_deltas(vec![
                        aui_protocol::Delta::TurnStarted { turn: handoff_user("u-pack", pack) },
                        aui_protocol::Delta::TurnStarted {
                            turn: aui_protocol::Turn::Assistant {
                                id: "a-pack".to_owned(),
                                blocks: vec![
                                    aui_protocol::Block::Text {
                                        text: "Got it — picking up the ferry routes.".to_owned(),
                                        streaming: false,
                                    },
                                    aui_protocol::Block::Error {
                                        title: "Tool error".to_owned(),
                                        detail: "the shell helper stumbled, retrying".to_owned(),
                                        retryable: true,
                                    },
                                    aui_protocol::Block::Text {
                                        text: "Recovered — ready to continue.".to_owned(),
                                        streaming: false,
                                    },
                                ],
                                meta: Default::default(),
                                timestamp: None,
                            },
                        },
                        aui_protocol::Delta::TurnFinished {
                            turn_id: "a-pack".to_owned(),
                            meta: Default::default(),
                        },
                    ],
                );
            });
            view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.note_handoff_pack(pack.to_owned(), "display".to_owned(), cx)));
        });
        assert_eq!(
            vc.update(|_, cx| view.read(cx).rt(cx).pack_turn_failed_reason()),
            None,
            "a reply that answers past its error card completed; it did not fail"
        );
    }

    /// A pack reply that ends on its error — even past partial answering
    /// text — is a terminal failure: the turn never completed around it.
    #[gpui::test]
    fn a_pack_reply_ending_on_its_error_reports_its_reason(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let view = handoff_destination(vc, "dest-terminal", "codex");
        let pack = "Continuing a session handed off from Claude Code. Context follows.";
        let reason = "model `gpt-6-astra` does not exist or you lack access";
        vc.update(|_, cx| {
            view.update(cx, |view, cx| {
                view.runtime().as_mut(cx).store.ensure_live(aui_protocol::Provider::Codex,
                    "gpt-5",
                    "/tmp/ws",
                );
                view.runtime().as_mut(cx).store.apply_deltas(vec![
                        aui_protocol::Delta::TurnStarted { turn: handoff_user("u-pack", pack) },
                        aui_protocol::Delta::TurnStarted {
                            turn: aui_protocol::Turn::Assistant {
                                id: "a-pack".to_owned(),
                                blocks: vec![
                                    aui_protocol::Block::Text {
                                        text: "Starting on the ferry".to_owned(),
                                        streaming: false,
                                    },
                                    aui_protocol::Block::Error {
                                        title: "Model error".to_owned(),
                                        detail: reason.to_owned(),
                                        retryable: false,
                                    },
                                ],
                                meta: Default::default(),
                                timestamp: None,
                            },
                        },
                        aui_protocol::Delta::TurnFinished {
                            turn_id: "a-pack".to_owned(),
                            meta: Default::default(),
                        },
                    ],
                );
            });
            view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.note_handoff_pack(pack.to_owned(), "display".to_owned(), cx)));
        });
        assert_eq!(
            vc.update(|_, cx| view.read(cx).rt(cx).pack_turn_failed_reason()),
            Some(reason.to_owned()),
            "a reply ending on its error failed, even past partial text"
        );
    }

    /// B6: opening the `+` menu closes any overlay menu first, so the two
    /// never stack. Without the close the old toggle left both open.
    #[gpui::test]
    fn opening_plus_closes_the_overlay_menu(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let view = handoff_destination(vc, "plus-over-overlay", "codex");
        // A chip picker stands open, the way the mode chip leaves it.
        vc.update(|_, cx| view.update(cx, |view, cx| view.toggle_picker(MenuKind::Mode, cx)));
        assert!(
            vc.update(|_, cx| view
                .read(cx)
                .overlays
                .read(cx)
                .menu()
                .is_some_and(|m| m.kind == MenuKind::Mode)),
            "the mode picker opened"
        );
        vc.update(|_, cx| view.update(cx, |view, cx| view.toggle_plus_menu(cx)));
        let (plus, menu) =
            vc.update(|_, cx| (view.read(cx).plus_open(cx), view.read(cx).overlays.read(cx).menu().is_some_and(|m| m.kind != MenuKind::Plus)));
        assert!(plus, "the `+` menu opened");
        assert!(!menu, "opening `+` closed the overlay menu");
    }

    /// B6: opening a chip picker closes the `+` menu first, so the two
    /// never stack. Without the close the picker opened over plus.
    #[gpui::test]
    fn opening_a_picker_closes_the_plus_menu(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let view = handoff_destination(vc, "picker-over-plus", "codex");
        vc.update(|_, cx| view.update(cx, |view, cx| view.step_plus(cx))).expect("plus toggles");
        assert!(vc.update(|_, cx| view.read(cx).plus_open(cx)), "the `+` menu opened");
        vc.update(|_, cx| view.update(cx, |view, cx| view.toggle_picker(MenuKind::Mode, cx)));
        let (plus, mode) = vc.update(|_, cx| {
            let view = view.read(cx);
            (view.plus_open(cx), view.overlays.read(cx).menu().is_some_and(|m| m.kind == MenuKind::Mode))
        });
        assert!(!plus, "opening the picker closed the `+` menu");
        assert!(mode, "the picker still opened");
    }
}


/// Hand a path to the OS default app / Finder. Tests record it instead: the
/// gpui test platform does not implement `open_with_system`.
fn open_externally(path: &std::path::Path, cx: &mut gpui::App) {
    #[cfg(feature = "probe")]
    #[cfg(test)]
    {
        OPENED_EXTERNALLY.with(|opened| opened.borrow_mut().push(path.to_path_buf()));
        let _ = cx;
    }
    #[cfg(not(all(test, feature = "probe")))]
    cx.open_with_system(path);
}

#[cfg(feature = "probe")]
#[cfg(test)]
thread_local! {
    /// Paths a test asked the OS to open (see [`open_externally`]).
    pub(crate) static OPENED_EXTERNALLY: std::cell::RefCell<Vec<PathBuf>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// What a quote block shows (docs/43 §0): a prose quote flattened (the
/// Markdown's list markers and fences fold into one line of words); a code
/// quote as written.
pub(super) fn quote_block_text(text: &str, code: bool) -> String {
    if code {
        return text.to_string();
    }
    text.lines()
        .map(|l| l.trim().trim_start_matches("```").trim_start_matches(['-', '*']).trim())
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" • ")
}

impl SessionView {
    /// A release in the transcript: a held selection inside one turn puts
    /// the quote bar up at its first line (docs/43 §0); none takes it down.
    fn note_quote_release(&mut self, at: gpui::Point<Pixels>, cx: &mut Context<Self>) {
        let press = self.quote_press.take().unwrap_or(at);
        // A click — press and release in one place — is "a click elsewhere"
        // (docs/43 §0): the held selection and its bar go (live 2026-10-19:
        // the bar moved to the click instead).
        let moved = (f32::from(at.x) - f32::from(press.x)).abs() + (f32::from(at.y) - f32::from(press.y)).abs();
        if moved < 3.0 && self.quote_dismiss {
            // Dismissed in the bubble phase ([`Self::dismiss_quote_on_click`]),
            // after the Quote button itself has had the click.
            return;
        }
        self.quote_dismiss = false;
        let has = super::spans::span_copy_text(&self.span_held).is_some_and(|t| !t.trim().is_empty());
        self.quote_anchor = has.then(|| {
            let (start, end) = if (press.y - at.y).abs() < px(13.0) {
                if press.x <= at.x { (press, at) } else { (at, press) }
            } else if press.y < at.y {
                (press, at)
            } else {
                (at, press)
            };
            crate::session::QuoteAnchor { start, end, scroll_y: self.list_state.scroll_px_offset_for_scrollbar().y }
        });
        cx.notify();
    }

    /// The bubble half of a click that dismisses the selection bar.
    fn dismiss_quote_on_click(&mut self, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.quote_dismiss) {
            self.quote_anchor = None;
            self.clear_selection(cx);
            cx.notify();
        }
    }

    /// Quote the held selection into the composer (docs/43 §0): one quote
    /// block, Markdown kept; a selection inside one code block is a code
    /// quote with its language.
    fn quote_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((turn_id, (source, span))) = self.span_held.iter().next().map(|(k, v)| (k.clone(), v.clone())) else { return };
        let Some(text) = super::spans::span_copy_text(&self.span_held) else { return };
        let cell = span.anchor.cell.as_str().to_string();
        let code = (span.anchor.cell == span.focus.cell && cell.contains("code")).then(|| {
            let index: usize = cell.rsplit("code").next().and_then(|n| n.parse().ok()).unwrap_or(0);
            let lang = aui::transcript::markdown_fences(&source).into_iter().find(|f| f.index == index).and_then(|f| f.language).unwrap_or_default();
            (lang, text.lines().count().max(1))
        });
        self.quote_anchor = None;
        self.clear_selection(cx);
        // A tool output's span is held under its own owner; the quote's
        // source is the turn it belongs to (what the click scrolls back to).
        let owner = turn_id.clone();
        let turn_id = crate::transcript::output_owner_turn(&turn_id).to_string();
        self.add_quote_with_span(text, Some(turn_id), code, Some((owner, span)), window, cx);
    }

    #[cfg(feature = "probe")]
    /// `quote`: the selection bar's Quote, for scripted captures. Fails,
    /// quoting nothing, when no selection is held or the held span selects
    /// no text.
    pub(crate) fn step_quote(&mut self, window: &mut Window, cx: &mut Context<Self>) -> crate::steps::StepResult {
        if self.span_held.is_empty() {
            return Err("no selection is held".into());
        }
        if super::spans::span_copy_text(&self.span_held).is_none() {
            return Err("the held selection has no text to quote".into());
        }
        self.quote_selection(window, cx);
        Ok(())
    }

    /// The selection bar over the transcript, when a selection is held.
    fn render_quote_bar(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        if self.span_held.is_empty() {
            self.quote_anchor = None;
        }
        let anchor = self.quote_anchor;
        let bounds = self.transcript_bounds?;
        let present = anchor.is_some();
        let quote = cx.listener(|this: &mut Self, _: &gpui::ClickEvent, window, cx| this.quote_selection(window, cx));
        let bar = aui::transcript::quote_bar("transcript-quote-bar", present, quote, window, cx)?;
        let anchor = anchor?;
        // The bar rides with the text: the scroll since the release moves it.
        let dy = anchor.scroll_y - self.list_state.scroll_px_offset_for_scrollbar().y;
        let first_top = f32::from(anchor.start.y - bounds.origin.y + dy) - 13.0;
        let last_bottom = f32::from(anchor.end.y - bounds.origin.y + dy) + 13.0;
        let top = aui::transcript::quote_bar_top(first_top, last_bottom);
        // Hidden while its anchor is above the list's top (the list starts
        // under the centre header, docs/83 §3) or under the composer.
        if first_top < 0.0 || top > f32::from(bounds.size.height) - 150.0 {
            return None;
        }
        let measure_left = (f32::from(bounds.size.width) - TRANSCRIPT_MEASURE).max(0.0) / 2.0;
        let left = f32::from(anchor.start.x - bounds.origin.x).clamp(measure_left, measure_left + TRANSCRIPT_MEASURE - 96.0);
        // `bounds` is the list's; the bar hangs in the list's padded
        // container, whose absolute origin is before that padding (live
        // 2026-10-19: the bar sat 24 px left of the selection).
        Some(div().absolute().top(px(top)).left(px(left + TRANSCRIPT_PAD_X)).child(bar).into_any_element())
    }
}

/// One turn's memoised row count (see `SessionView::row_memo`).
/// One cached turn's card facts (speed S4): what [`SessionView`]'s card
/// state reads, kept per turn so a refresh re-walks only the turns it
/// rebuilt.
#[derive(Default)]
pub(crate) struct CardSite {
    turn_ix: usize,
    turn_id: String,
    /// Pending approvals, in block order, with their choices.
    pending: Vec<(String, Vec<aui_protocol::ApprovalChoice>)>,
    /// Unanswered questions.
    questions: Vec<String>,
    /// Shell tool calls (the full-output fetch keys).
    shells: Vec<String>,
}

pub(crate) struct RowMemo {
    /// The snapshot the count was computed from; held, so its address
    /// stays this turn's while memoised.
    turn: Rc<Turn>,
    /// `(settled, toggled_gen, fold_finished_turns)` at the count.
    inputs: (bool, u64, bool),
    rows: usize,
}
