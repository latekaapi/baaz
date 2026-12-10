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

/// What the composer is told about the context meter's breakdown, given
/// whether its layer is open: pinned open while it is, else nothing — a
/// pinned value (even `false`) turns off the library's hover, which is how
/// the breakdown never opened for a person (A-027).
fn meter_pin(layer_open: bool) -> Option<bool> {
    layer_open.then_some(true)
}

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
        .ui(TextRole::Caption, cx)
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
        // The composer floats over the transcript: the
        // list fills the whole centre and scrolls under the band, and this
        // stack — status, approvals, banners, queue, the caret menus'
        // anchor — floats just above the band, reporting its height so
        // the list's end clears both.
        let stack_h = self.list.stack_h.clone();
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
                    .bottom(px(self.list.bottom_inset))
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

    pub(super) fn apply_restored_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.rt(cx).pending_prompt.is_none() {
            return;
        }
        if let Some(prompt) = self.runtime.update(cx, |rt, _| rt.pending_prompt.take()) {
            let current = self.draft_text(cx);
            let text = prompt.with_draft(&current);
            if text != current {
                self.set_draft(text, window, cx);
            }
        }
    }

    /// The docked composer band, built live by the application root on every
    /// frame — never inside the cached transcript column (see the
    /// [`gpui::Render`] impl above for why). Cheap next to the transcript:
    /// one textarea element plus closed menus.
    pub fn render_composer_band(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        self.apply_restored_prompt(window, cx);
        // docs/90 7.3: while a turn runs the empty composer says what ⏎
        // does on this provider; otherwise it asks as it always did.
        let placeholder: SharedString = match self.runtime.read(cx).enter_hint() {
            Some(hint) => hint.into(),
            None => self.runtime.read(cx).ask_placeholder().into(),
        };
        if self.composer.read(cx).presentation().placeholder() != &placeholder {
            self.composer.update(cx, |state, cx| state.set_placeholder(placeholder, window, cx));
        }
        let composer = self.render_composer(window, cx);
        // The composer is a card on the transcript's measure,
        // COMPOSER_BOTTOM above the column's bottom; no pane-wide band or
        // hairline. The transcript runs under it and takes the wheel in the
        // capture phase over its whole column (`wheel_capture`), so this
        // box occludes: from the card's top edge down the ground is solid,
        // and the wheel and clicks here are the draft's, never the hidden
        // rows' (A-001, A-008).
        let card = div().w_full().max_w(px(TRANSCRIPT_MEASURE)).mx_auto().relative();
        // A capture's `meter-hover` points at the meter from where the
        // composer last painted.
        #[cfg(feature = "probe")]
        let card = {
            let id = cx.entity_id();
            card.on_children_prepainted(move |bounds, _, _| {
                if let Some(bounds) = bounds.first() {
                    super::scripting::note_composer_bounds(id, *bounds);
                }
            })
        };
        div().w_full().occlude().px(px(TRANSCRIPT_PAD_X)).pb(px(COMPOSER_BOTTOM)).child(card.child(composer)).into_any_element()
    }

    /// Jump to latest (docs/41 §2.9): Floating, centred over the measure,
    /// 8 above whatever stands on the composer, while the reader has scrolled
    /// up from the tail — unless the needs-you banner is up, which points the
    /// same way and says why. Seated on the composer it covered their words
    ///. The caller hangs it off the top of the measured
    /// band, the signed-out banner included; the session's own stack floats
    /// right above that and reports its height.
    pub fn render_jump_pill(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.at_transcript_end() || self.list.cached_turns.is_empty() || self.runtime.read(cx).waiting_on_you().is_some() {
            return None;
        }
        let jump = cx.listener(|this: &mut Self, _: &gpui::ClickEvent, _, cx| this.jump_list(super::ListJump::Tail, cx));
        Some(
            div()
                .absolute()
                .left_0()
                .right_0()
                .bottom(gpui::relative(1.0))
                .pb(px(jump_pill_lift(self.list.stack_h.get())))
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
    /// Its subtitle says what this session's provider takes: the library's "images become screenshots" only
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
    /// takes. The library's default promises screenshots, which a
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
    /// (nothing did, so it stood until the next drop here).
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
        if self.list.gesture_active() {
            aui_motion::request_frame(window);
        }
        self.sync_render_cache(cx);
        #[cfg(feature = "probe")]
        if let Some(sent_at) = self.runtime.read(cx).probe.send_trace_turns {
            let replied = self.list.cached_turns.len() >= sent_at + 2
                && matches!(self.list.cached_turns.last().map(|turn| &**turn), Some(aui_protocol::Turn::Assistant { .. }));
            if replied {
                self.runtime.update(cx, |rt, _| rt.probe.send_trace_turns = None);
                crate::log::send_reply_painted();
            }
        }
        if self.list.cached_turns.is_empty() {
            return self.empty_or_loading(window, cx);
        }
        let folds = self.fold_intents(window, cx);
        // A timer checks live terminal output. Request a redraw only when
        // its visible contents change, since a notification dirties ancestors.
        if folds.terminal_live && self.terminal_tick.is_none() {
            self.watch_terminal_mirror(Rc::clone(&folds.terminal_mirror), cx);
        }
        self.quote.advance_quote_scroll(&self.list.list_state, window);
        let quote_bar = self.render_quote_bar(window, cx);
        let element = self.transcript_list(folds, quote_bar, cx);
        record_frame_stats(frame_start.elapsed());

        element
    }

    pub(super) fn sync_render_cache(&mut self, cx: &mut gpui::App) {
        if self.list.needs_refresh(self.runtime.read(cx)) {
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
        if self.runtime.read(cx).backfill.is_loading() {
            super::note_centre_loading_paint();
            return Self::loading_row();
        }
        // The drop overlay does not dim the sheet (docs/41 §2.9), so the
        // hero's text ran through its own: the hero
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
        let hint = self.runtime.read(cx).ask_placeholder();
        transcript::empty_state(self.runtime.read(cx).provider_kind(), &display, &hint, cx)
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
            now_ms: self.list.frame_now_ms(),
            copied: Rc::new(self.copied_turn.iter().cloned().collect()),
            // Only where the fork cuts at the turn (Claude Code, Codex, Muse).
            branchable: self.runtime.read(cx).offers(provider::Capability::ForkSession)
                && self.runtime.read(cx).provider_kind().has(provider::ProviderTrait::ForkAtTurn)
                && crate::providers::fork_works(self.runtime.read(cx).provider_kind()),
            first_message: self.runtime.read(cx).first_message(),
            branches: Rc::new(self.runtime.read(cx).branch_counts.clone()),
            branches_share_folder: self.runtime.read(cx).branches_share_folder(),
            full_output: Rc::clone(&self.list.cached_full_output),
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
            // Cross-block spans (C8b): every text block and tool output
            // holds its own span (A-033),
            // and every event carries its turn's markdown source back, so
            // the fold slices the exact view the person dragged in.
            span_held: self.quote.span_snapshot(),
            span_flash: {
                let flash = self.quote.quote_flash_now();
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
                .rt(cx).handoff_back_origin()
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
            sent: Rc::clone(&self.list.sent_pairs),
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
            tool_starts: Rc::clone(&self.list.tool_first_seen),
            // "Undo turn" on the fold rows of the turns Undo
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
        for turn in self.list.cached_turns.iter() {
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

    fn note_list_layout(&mut self, width: f32, height: f32, cx: &mut Context<Self>) {
        self.list.note_list_width(width);
        if self.list.note_list_height(height) {
            self.jump_list(super::ListJump::Tail, cx);
        }
        self.note_end_after_layout(cx);
    }

    pub(super) fn note_end_after_layout(&mut self, cx: &mut Context<Self>) {
        if self.list.note_end_after_layout(self.runtime.read(cx)) {
            let view = cx.entity().downgrade();
            cx.defer(move |cx| {
                let _ = view.update(cx, |_, cx| cx.notify());
            });
        }
    }

    /// The virtualised list itself, built from the cache and nothing else.
    pub(super) fn transcript_list(&mut self, folds: Folds, quote_bar: Option<gpui::AnyElement>, cx: &mut Context<Self>) -> AnyElement {
        // The turn's progress, inline under the last message (after Claude Desktop): it scrolls with the transcript
        // instead of standing pinned over the composer.
        let progress = self.inline_progress(cx);
        // Whether the list stood at its end as this frame began (see
        // `note_list_height`). Arriving there is the person reading the
        // session to its end: tell the application, outside this draw (an
        // event made inside it would ride the same lost-effect path as an
        // in-draw notify).
        if self.list.begin_layout() && !self.runtime.read(cx).backfill.is_loading() {
            let view = cx.entity().downgrade();
            cx.defer(move |cx| {
                let _ = view.update(cx, |_, cx| cx.emit(SessionEvent::SeenToEnd));
            });
        }
        // The list's end clears the floating band and the stack above it.
        let tail_h = super::TAIL_SPACER_H + self.list.bottom_inset + self.list.stack_h.get();
        self.list.sync_virtual_list(self.runtime.read(cx).backfill.is_loading());
        let last_turn = self.list.cached_turns.len().saturating_sub(1);
        let last_row = self.list.rows.len().saturating_sub(1);
        // `Rc` clones: O(1). Only visible rows are built below.
        let turns = self.list.cached_turns.clone();
        let rows = self.list.rows.clone();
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
            // The quote flow (docs/43 §0): the press and the release in the
            // transcript place the selection bar.
            .capture_any_mouse_down(cx.listener(|this: &mut Self, e: &gpui::MouseDownEvent, _, _| {
                this.quote.note_press(e.position);
            }))
            .capture_any_mouse_up(cx.listener(|this: &mut Self, e: &gpui::MouseUpEvent, _, cx| {
                if this.quote.note_quote_release(e.position, &this.list.list_state) {
                    cx.notify();
                }
            }))
            .on_mouse_up(gpui::MouseButton::Left, cx.listener(|this: &mut Self, _: &gpui::MouseUpEvent, _, cx| {
                this.dismiss_quote_on_click(cx);
            }))
            .on_children_prepainted({
                let view = cx.entity().downgrade();
                move |bounds, _, cx| {
                    if let Some(first) = bounds.first().copied() {
                        let _ = view.update(cx, |v, _| v.quote.note_bounds(first));
                    }
                }
            })
            // The wheel is taken over the whole column, margins included —
            // on the 760 px measure alone, a wheel beside the text scrolled
            // nothing. Positioned, so the capture's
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
                    //. Every row pads back in by the bleed,
                    // so text sits on the measure exactly as before.
                    .max_w(px(TRANSCRIPT_MEASURE + 2.0 * aui::transcript::QUIET_ROW_BLEED))
                    .mx_auto()
                    // `relative` is load-bearing for `wheel_capture` below:
                    // its canvas is absolute and `size_full`, and an absolute
                    // box resolves against its nearest *positioned* ancestor.
                    // Without a positioned wrapper here that ancestor is the
                    // window, and the transcript's wheel handler would sit
                    // over the sidebar too. The list (and so this canvas)
                    // still runs under the floating composer band; the band
                    // occludes, which is what keeps the draft's wheel its
                    // own (`render_composer_band`).
                    .relative()
                    // The list's width, for the re-hint after a change.
                    .on_children_prepainted(move |bounds, _, cx| {
                        if let Some(first) = bounds.first() {
                            let width = f32::from(first.size.width);
                            let height = f32::from(first.size.height);
                            let _ = width_report.update(cx, |view, cx| {
                                view.note_list_layout(width, height, cx);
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
                        list(self.list.list_state.clone(), move |ix, window, cx| {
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
                            // an undone turn ends in its note.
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
            if let Some(from) = self.list.refresh_render_suffix(dirty, fold, self.runtime.read(cx), &self.toggled, self.toggled_gen) {
                self.refresh_card_state(from, cx);
                return;
            }
        }
        self.refresh_render_full(dirty, fold, cx);
    }

    #[cfg(feature = "probe")]
    /// How many turns the render cache holds (`--perf-turn`).
    pub(crate) fn cached_turn_count(&self) -> usize {
        self.list.cached_turns.len()
    }

    #[cfg(feature = "probe")]
    /// The newest assistant turn's last text block as the render cache
    /// holds it: the markdown the transcript draws for a streaming answer
    /// (`--perf-turn`).
    pub(crate) fn last_answer_text(&self) -> String {
        self.list.cached_turns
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

    fn refresh_card_state(&mut self, from: usize, cx: &gpui::App) {
        self.list.refresh_card_state(from, self.runtime.read(cx), &mut self.feedback_open, &mut self.clarify_open, &mut self.selections, &mut self.previews);
    }

    fn refresh_render_full(&mut self, dirty: Option<HashSet<String>>, fold: bool, cx: &gpui::App) {
        self.list.refresh_render_full(dirty, fold, self.runtime.read(cx), &self.toggled, self.toggled_gen);
        self.refresh_card_state(0, cx);
    }

    /// Flip one card's fold override (C8: group headers and per-call cards
    /// share this, keyed stably). B12 fold headers and live-run rows share
    /// it too, so a toggle rebuilds the row mapping at once — counts and
    /// clicks never disagree for a frame.
    pub(super) fn toggle_fold(&mut self, key: String, cx: &mut Context<Self>) {
        self.toggled_gen += 1;
        // A fold opened at the end keeps its head in view: the growth is
        // the person's, not the turn's.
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
    /// [`Self::reveal_workspace_path`] (open inside the project, reveal outside); so do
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
                cx.emit(SessionEvent::RevealPath { abs, highlight });
            }
        }
    }

    /// Command-click opens an existing project path in its default app.
    /// Finder reveals an outside path, including a link out of the project.
    pub(super) fn reveal_workspace_path(&mut self, raw: &str, cx: &mut Context<Self>) {
        let workspace = PathBuf::from(&self.runtime.read(cx).workspace);
        let path = resolve_link_path(&workspace, raw);
        if let Some(inside) = external_open_in_workspace(&workspace, &path) {
            open_externally(&inside, cx);
        } else if path.exists() {
            cx.reveal_path(&path);
        } else {
            // A-031: name where Baaz looked (`~/…` under home), not the link text.
            self.toast("Link", format!("No such file: {}", crate::layout::tilde_path(&path)), cx);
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

    /// A user turn's hover action (D4): Copy is local; Edit and Branch
    /// open a branch (A-038: Edit's holds the conversation up to the
    /// message and its composer takes the message back).
    pub(super) fn user_action(
        &mut self,
        turn_id: String,
        text: String,
        action: aui::transcript::UserTurnAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let _ = window;
        match action {
            aui::transcript::UserTurnAction::Copy => {
                if !text.is_empty() {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                    self.hold_copy(turn_id, cx);
                }
            }
            // A-038: edit and resend from here — a branch through the
            // answer before this message, its composer holding the message.
            aui::transcript::UserTurnAction::Edit => {
                self.runtime.update(cx, |rt, cx| rt.edit_from(&turn_id, cx));
            }
            // a new session through this message's answer.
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
        if self.quote.apply_span(turn_id, source, &event) {
            cx.notify();
        }
    }

    /// ⌘C at the root (C8b): copy the held span, if any, sliced out of its
    /// own turn's markdown source — document order, a blank line between
    /// blocks, list markers kept, code byte-exact. Returns whether a span
    /// was held, so the caller passes ⌘C on when there is none: the
    /// binding's own predicate already excludes the composer and card
    /// fields, so this never steals copy from an editor.
    pub fn copy_selected(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(text) = self.quote.selected_text() else { return false };
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        true
    }

    /// Clear the transcript spans (C8b). Returns whether one was held, so
    /// Escape prefers it over heavier dismissals.
    pub fn clear_selection(&mut self, cx: &mut Context<Self>) -> bool {
        if self.quote.clear_selection() {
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
        if self.quote.hold_span(turn_id, source, span) {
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
        if self.quote.hold_span(turn_id, source, span) {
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
            this.runtime.update(cx, |rt, cx| rt.decide(approval.clone(), choice.clone(), feedback.clone(), cx));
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
        // (the heavy blue box was off the design system).
        let feedback_slot = self.feedback_open.is_some().then(|| {
            aui::data::field_frame("approval-feedback-field", &self.feedback, window, cx)
                .w_full()
                .child(
                    Textarea::new(&self.feedback)
                        .appearance(false)
                        .bordered(false)
                        .role_size(TextRole::Caption, cx),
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
                        .role_size(TextRole::Caption, cx),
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
        let row = if self.runtime.read(cx).backfill.is_loading() {
            status_row("status", "Loading history\u{2026}").lead(StatusLead::Spinner).shimmer(true)
        } else if self.runtime.read(cx).start_pending() {
            // docs/90 7.8: the first message shows at Enter; this says it
            // waits on the session's start (no provider name).
            status_row("status", "Starting\u{2026}").lead(StatusLead::Spinner).shimmer(true)
        } else if self.runtime.read(cx).saving_memories() {
            // The reply is done and the provider is saving memories before
            // it closes the turn: one quiet line by the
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
        if self.runtime.read(cx).backfill.is_loading() || !self.runtime.read(cx).working() || self.runtime.read(cx).retry_countdown().is_some() {
            return None;
        }
        // "Starting…" stands by the composer until the session is up.
        if self.runtime.read(cx).start_pending() {
            return None;
        }
        let queued = self.runtime.read(cx).store.side().queued.len() + self.runtime.read(cx).held.len();
        let note = (queued > 0).then(|| format!("{queued} queued"));
        if let Some(silent_ms) = self.waiting_on_provider(cx) {
            // The registry's label, as the row's own name.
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

    /// docs/90 11.9: how long the provider has said nothing while the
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
        // its service can stall for minutes.
        let waits = running.is_empty() || running.contains(&false);
        (waits && !asks).then_some(silent_ms as u64)
    }

    /// The turn drawing the running work (docs/90 1.4: a steer's live part,
    /// else the running turn), from the transcript's end.
    fn live_cached_turn(&self, cx: &gpui::App) -> Option<&Rc<Turn>> {
        let live = self.runtime.read(cx).live_turn_id()?;
        self.list.cached_turns.iter().rev().find(|turn| turn.id() == live)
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
        let rt = self.runtime.read(cx);
        let message = rt.banner_text()?.to_owned();
        if let Some(failure) = rt.child_failure().cloned() {
            return Some(self.render_child_failure(&failure, cx));
        }
        let action = rt.banner_action();
        let mode = rt.mode_notice().is_some();
        if let Some(crate::session::BannerAction::SharedFolder { worktree }) = action {
            return Some(self.render_shared_folder(&message, *worktree, cx));
        }
        // the one-line AGENTS.md suggestion — a question, not
        // an error: the quiet banner, its yes and its "Not now".
        if matches!(action, Some(crate::session::BannerAction::AddToAgentsMd { .. })) {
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
        if matches!(action, Some(crate::session::BannerAction::RevealDownload(_))) {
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
        let label = match action {
            Some(crate::session::BannerAction::OpenProviders) => "Enable",
            Some(crate::session::BannerAction::RetryNow) => "Retry now",
            Some(crate::session::BannerAction::Locate) => "Locate…",
            Some(crate::session::BannerAction::Landed) => "Dismiss",
            Some(_) => "Retry",
            None => "Dismiss",
        };
        // A lost child is not an error the person made: the quiet banner
        // (docs/71 §2), with its way back.
        let lost = action == Some(&crate::session::BannerAction::RetryNow);
        // docs/90 5.8: a missing folder wears the same quiet banner.
        let missing = action == Some(&crate::session::BannerAction::Locate);
        let landed = action == Some(&crate::session::BannerAction::Landed);
        // docs/90 11.5: what happened to the mode is a fact too.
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

    /// The shared-folder warning: a fact, not an error — the
    /// quiet banner (`surface-2`, radius 10, no border, 36 px,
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
    /// and over the composer, with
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
            body = body.child(div().ui(TextRole::Caption, cx).text_color(p.fg_muted).child(detail));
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
                    .mono(TextRole::Caption, cx)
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
    /// the thing the composer is for: one question, the same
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
            this.list.list_state.scroll_to_end();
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

    /// A-051: under the strip after a Stop, the line that says the queue
    /// waits and the Send that starts its oldest message.
    fn stopped_queue_row(&self, next: &str, cx: &mut Context<Self>) -> AnyElement {
        let p = cx.aui().colors;
        let send = cx.listener(|this: &mut Self, _: &gpui::ClickEvent, _, cx| {
            this.runtime.update(cx, |rt, cx| rt.send_held_now(cx));
        });
        h_flex()
            .id("queue-stopped")
            .w_full()
            .gap(px(scale::SP_3))
            .px(px(scale::SP_4))
            .items_center()
            .ui(TextRole::Caption, cx)
            .child(div().flex_1().min_w(px(0.0)).truncate().text_color(p.fg_muted).child("Stopped. Queued messages wait for you."))
            .child(
                div()
                    .id("queue-send-next")
                    .flex_none()
                    .role(gpui::Role::Button)
                    .aria_label(format!("Send the next queued message: {}", next.replace('\n', " ")))
                    .child(button("queue-send-next-button", "Send").size(aui::data::ButtonSize::Xs).primary().on_click(send)),
            )
            .into_any_element()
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
        let stopped = self.runtime.read(cx).stopped_held().map(|held| held.text.clone()).map(|text| self.stopped_queue_row(&text, cx));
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
                        })
                        .children(stopped),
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
        // panel is never clipped from outside (an outer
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
    /// The skills the `/` menu lists: the session provider's own — the managed catalog for a provider whose skills the Skills
    /// page manages (Muse), else what the provider itself listed (Claude
    /// Code's `init`), else none. Never another provider's list.
    ///
    /// plus the shared skill folders — the ones this
    /// provider loads, described and minus the switched-off; on a provider
    /// that loads no folder, the same skills to paste.
    pub(super) fn menu_skills(&self, cx: &gpui::App) -> Vec<skills::Skill> {
        let rt = self.runtime.read(cx);
        let base = if rt.provider_kind().has(provider::ProviderTrait::ManagedSkills) {
            self.overlays.read(cx).skills_for(&rt.workspace).to_vec()
        } else {
            rt.picks.provider_skills.clone()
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

    pub(super) fn render_composer(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let blocked = self.runtime.read(cx).context().is_some_and(|meter| meter.pressure == ContextPressure::Blocked);
        let intent = cx.listener(|this: &mut Self, intent: &ComposerIntent, window, cx| match intent {
            ComposerIntent::Send => this.send(window, cx),
            ComposerIntent::Stop => this.runtime.update(cx, |rt, cx| rt.person_interrupt(cx)),
            ComposerIntent::Steer => this.steer(window, cx),
            ComposerIntent::Compact => this.runtime.update(cx, |rt, cx| rt.compact(cx)),
            // A-027: the ring's click pins the breakdown, as ⌘⇧U does.
            ComposerIntent::Context => {
                this.toggle_meter(cx);
            }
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
                // Photos only where the provider takes images: a Codex session attaches files.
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
        let rt = self.runtime.read(cx);
        let acp = rt.provider_kind() == ProviderId::Acp;
        let agent = rt.configured_agent();
        let agent_mode = rt.agent_modes().and_then(|modes| {
            modes.available.into_iter().find(|mode| Some(&mode.id) == modes.current.as_ref()).map(|mode| mode.name)
        });
        let mut element = composer("composer", &self.composer, self.runtime.read(cx).display_provider().icon(), self.runtime.read(cx).model())
            .continue_in(self.runtime.read(cx).has_turns())
            .docked(true)
            .raised(true)
            .mode(agent_mode.unwrap_or_else(|| rt.mode_label().into()))
            .plan(!acp && rt.plan)
            // docs/90 10.4: a leading `!` makes the draft a shell line.
            .shell(crate::session::is_shell_line(&self.composer.read(cx).value()))
            .chips(
                self.runtime.read(cx).attachments.images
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
                    .chain(self.runtime.read(cx).attachments.files.iter().map(|file| ComposerChip {
                        id: file.id.clone().into(),
                        kind: ComposerChipKind::File,
                        label: file.name.clone().into(),
                        removable: true,
                        thumbnail: None,
                        detail: Some(file.detail().into()),
                        state: ComposerChipState::Ready,
                    }))
                    .chain(self.runtime.read(cx).attachments.failed_chips.iter().map(|(id, name, reason)| ComposerChip {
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
                self.runtime.read(cx).attachments.quotes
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
        if acp {
            element = element.model_choices(0);
        } else {
            element = element.effort(crate::overlays::effort_label(rt.picks.effort));
        }
        // The meter only where the provider reported real context: absent, never a running token sum.
        if let Some(meter) = self.runtime.read(cx).context() {
            element = element.context(meter);
        }
        // Pinned only while its layer is open (the ring's click, the
        // keyboard's opener, a capture's `meter`); otherwise the pointer's
        // hover opens it (A-027).
        if let Some(open) = meter_pin(self.overlays.read(cx).stack.is_open(crate::overlay_stack::LayerKind::Meter)) {
            element = element.context_open(open);
        }
        for (anchor, menu) in self.render_pickers(cx) {
            element = element.chip_menu(anchor, menu);
        }
        if let Some(agent) = agent {
            crate::providers::with_agent_name(agent.name, || gpui::RenderOnce::render(element, window, cx).into_any_element())
        } else {
            element.into_any_element()
        }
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
    /// composer's own chip: a row opens no submenu.
    pub(crate) fn model_menu_rows(&self, cx: &gpui::App) -> Vec<PickerRow> {
        let mut rows: Vec<PickerRow> = self
            .rt(cx).picks.models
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
            if let Some(reason) = self.runtime.read(cx).picks.models_error.clone() {
                rows.push(PickerRow::new(
                    MODEL_UNAVAILABLE_ROW.to_owned(),
                    "Models unavailable".to_owned(),
                    reason,
                ));
            }
        }
        rows
    }

    /// The new-session row for the composer: the folder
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
                // A note says more than the base line, and the row has one
                // line: the two joined cut the note off.
                let default_detail = listed.note().map_or(base, str::to_owned);
                let default_row = PickerRow::new(crate::overlays::effort_row_id(None), crate::overlays::effort_label(None), default_detail);
                let current = self.runtime.read(cx).picks.effort.and_then(|e| self.runtime.read(cx).effort_levels().iter().position(|l| *l == e));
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
                            note.to_owned(),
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
                // The session provider's own modes, in its words: the registry's declaration, never a fixed list.
                let agent_modes = self.runtime.read(cx).agent_modes();
                let rows: Vec<PickerRow> = if let Some(modes) = agent_modes {
                    modes.available.into_iter().map(|mode| PickerRow::new(mode.id, mode.name, "")).collect()
                } else { self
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
                    .collect() };
                let pick = cx.listener(|this: &mut Self, id: &SharedString, _, cx| {
                    if this.runtime.read(cx).agent_modes().is_some() {
                        this.pick_agent_mode(id.to_string(), cx);
                        return;
                    }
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
                let rows = provider_picker_rows(self.provider_choices(cx));
                let pick = cx.listener(|this: &mut Self, id: &SharedString, _, cx| {
                    this.pick_provider(id.as_ref(), cx);
                });
                // A started session hands its conversation off to the selected provider.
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

fn provider_picker_rows(rows: Vec<super::composer::ProviderRow>) -> Vec<PickerRow> {
    rows.into_iter().map(|row| {
        let mark = if row.id.starts_with("acp:") {
            Some(ProviderId::Acp.icon())
        } else {
            ProviderId::parse_known(&row.id).map(|id| id.icon())
        };
        let row = PickerRow::new(row.id, row.label, row.detail);
        match mark {
            Some(mark) => row.mark(mark),
            None => row,
        }
    }).collect()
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
/// as is (even outside the session workspace), expand a leading `~/` against
/// the person's home (A-002), join any other relative one onto the
/// workspace, and normalise `..` lexically. Whether anything opens is the
/// caller's decision: only an existing path ever does.
pub(crate) fn resolve_link_path(workspace: &Path, raw: &str) -> PathBuf {
    let home = std::env::var_os("HOME").filter(|home| !home.is_empty()).map(PathBuf::from);
    resolve_link_path_from(workspace, raw, home.as_deref())
}

/// [`resolve_link_path`] with the home folder passed in, so tests pin it.
pub(crate) fn resolve_link_path_from(workspace: &Path, raw: &str, home: Option<&Path>) -> PathBuf {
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
    } else if let Some(expanded) = home.and_then(|home| crate::layout::expand_tilde(path_part, home)) {
        expanded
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
mod tests;


/// Hand the system opener the precise path that passed the boundary check.
fn external_open_in_workspace(workspace: &Path, path: &Path) -> Option<PathBuf> {
    let root = workspace.canonicalize().ok()?;
    let target = path.canonicalize().ok()?;
    target.starts_with(root).then_some(target)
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

}
