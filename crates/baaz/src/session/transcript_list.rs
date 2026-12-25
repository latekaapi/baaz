//! Virtual transcript rows, scrolling, and the snapshots they draw from.

use super::*;
use crate::transcript::{FullOutput, FullOutputState};
use gpui::{ListAlignment, ListState};

pub(super) struct TranscriptList {
    /// Each turn's mapped row count from the last render-cache refresh,
    /// keyed by turn id, holding the snapshot `Rc` it was computed from (so
    /// its address cannot be reused by another turn while memoised), the
    /// settled flag, the toggle generation and the fold switch. A turn whose
    /// snapshot is the same `Rc` under the same inputs keeps its count: a
    /// streaming chunk recounts one turn, not the transcript (perf P1).
    row_memo: HashMap<String, RowMemo>,
    /// `(toggled_gen, fold_finished_turns)` at the last full refresh: a
    /// streaming refresh reuses the rows above its first changed turn only
    /// while these still hold.
    pub(super) suffix_inputs: Option<(u64, bool)>,
    /// The first turn a render-cache refresh rebuilt since the last
    /// `sync_virtual_list`: the rows above it are unchanged there.
    rows_changed_from: Option<usize>,
    /// Virtualized transcript list (gpui `list()`, top-aligned, one item
    /// per row) and the item count it was last synced to. Only visible rows
    /// are built and laid out per frame; `splice` keeps indices stable across
    /// folds (C1). Tail-follow rides `at_transcript_end`/`scroll_to_end`,
    /// gated by the `follow` flag each fold change sets.
    pub(super) list_state: ListState,
    pub(super) list_len: usize,
    /// The list's rows: `(turn index, row within the turn)` for every row of
    /// every cached turn, rebuilt with the render cache. One item per
    /// **row** — a block, a bubble, a silent footer — never per turn: a
    /// visible list item is laid out whole every frame, and a real turn can
    /// run to hundreds of blocks.
    pub(super) rows: Rc<Vec<(usize, usize)>>,
    /// Per cached turn, `(turn id, row count)`, so the next sync can find the
    /// first turn whose rows changed and splice from there, keeping the rows
    /// above it measured.
    pub(super) row_counts: Vec<(String, usize)>,
    /// The list's last laid-out width. gpui forgets every row height, hints
    /// included, when the width changes; the frame after a change re-hints
    /// (`note_list_width`).
    list_width: Option<f32>,
    /// The list's viewport height last frame, and whether the list stood at
    /// its end when this frame began: a viewport that shrinks under a list at
    /// its end (the terminal dock opening, the window resizing) keeps it at
    /// the end instead of leaving "Jump to latest" up.
    list_height: Option<f32>,
    pub(super) at_end_before: bool,
    /// Set when the width changed: the next sync re-hints the rows.
    rehint: bool,
    /// The `(turn id, row count)` list the virtual list was last synced to.
    synced_counts: Vec<(String, usize)>,
    /// B12: the busyness the row mapping was last built against: a settle
    /// flips the tail from live rows to the fold with no new turn, so the
    /// cache rebuilds on the flip.
    synced_busy: bool,
    /// Wheel events applied since the last traced paint, and when the last
    /// one landed (`BAAZ_FRAME_TRACE`, the hand-gesture instrument).
    /// Counted by the capture handler, drained by the next
    /// traced paint; both stay untouched unless the trace is on.
    trace_wheel_pending: usize,
    trace_last_wheel: Option<Instant>,
    /// A re-hint ran since the last traced paint (`BAAZ_FRAME_TRACE`,
    /// the resize instrument). Set beside the `rehint_rows`
    /// call, drained by the next traced paint; untouched unless the trace
    /// is on.
    trace_rehint: bool,
    /// Wheel travel accumulated since the last frame, in pixels (one
    /// offset per frame). The capture handler only adds to this;
    /// `render_transcript` drains it into exactly one `scroll_by` per frame,
    /// so per-frame work no longer grows with the event rate and the main
    /// queue is free for the display-link tick between events.
    pending_wheel: Pixels,
    /// How long the current wheel gesture stays open after its last event.
    /// The momentum tail arrives at 60 Hz, so 150 ms
    /// covers a missed sample; while it is in the future the transcript
    /// keeps presenting every tick, never re-hints, and never re-anchors
    /// the tail under the gesture.
    gesture_until: Option<Instant>,
    /// A re-hint owed but deferred past an in-flight gesture: a page landing or a width change while `gesture_until` is armed.
    /// The next frame after the gesture lapses pays it.
    rehint_deferred: bool,
    /// What `render_transcript` reads every frame (C1): one snapshot shared
    /// by steady-state frames, refreshed only when the fold changes (length
    /// drift or `follow`), so per-frame cost stays bounded as the transcript
    /// grows. Event handlers keep reading the live fold.
    /// Each turn is shared rather than copied: a refresh re-clones the turns
    /// that actually changed and hands the rest back their existing `Rc`, so
    /// a streaming chunk no longer deep-clones the whole transcript
    /// (finding `performance-4`).
    pub(super) cached_turns: Rc<Vec<Rc<Turn>>>,
    /// The truncated-output map for the cached turns (same refresh rule).
    pub(super) cached_full_output: Rc<HashMap<String, FullOutput>>,
    /// The newest undecided approval and its choices, collected when the
    /// refresh walks the folded transcript.
    pub(super) cached_pending_approval: Option<(String, Vec<aui_protocol::ApprovalChoice>)>,
    /// B8c: the Changes pane's "This session" edit list, cached on the list:
    /// [`session_edited_paths`](crate::transcript::session_edited_paths) walks
    /// every block, so the shell render only pays for it when
    /// [`Self::refresh_session_edits`] finds the
    /// [`edited_paths_cache_key`](crate::transcript::edited_paths_cache_key)
    /// moved. Transient view state, never persisted.
    cached_session_edits: Vec<String>,
    /// B8c: the key [`Self::cached_session_edits`] was built for, if ever.
    cached_session_edits_key: Option<(usize, usize)>,
    /// Set by every event that changed the transcript; the next frame consumes
    /// it and scrolls to the tail if the reader was already there.
    pub(super) follow: bool,
    /// The floating composer band's height, reported by the window each
    /// frame it paints: the band sits over the list's bottom, so the list
    /// ends this far up (plus [`Self::stack_h`]) for its last line to
    /// scroll clear (the composer floats over the
    /// transcript).
    pub(super) bottom_inset: f32,
    /// The bottom stack's measured height (status, banners, queue) — it
    /// floats over the list just above the band.
    pub(super) stack_h: Rc<std::cell::Cell<f32>>,
    /// What the needs-you banner takes of [`Self::stack_h`]. It never
    /// covers a card: it is drawn only while none is in front of the
    /// reader, so counting it would hide the card it then uncovers, and
    /// the two would take turns for ever.
    pub(super) banner_h: Rc<std::cell::Cell<f32>>,
    /// Q1b: tool-call id → the wall time (epoch ms) its block first
    /// appeared. Stamped in `refresh_render_cache` where applied deltas
    /// materialise, read back through the transcript `Folds` so live run
    /// rows tick from the run's first member start. An `Rc` the frame's
    /// `Folds` shares; written only when a call is new or gone.
    pub(super) tool_first_seen: Rc<HashMap<String, u64>>,
    /// Sent items paired with the transcript's user turns by turn id.
    /// Refreshed with the render cache.
    pub(super) sent_pairs: Rc<HashMap<String, crate::sent::SentItem>>,
    /// `pair_from`'s item cursor before each cached turn, and the
    /// `sent_items` length it was paired against: a streaming refresh
    /// re-pairs only the turns it rebuilt (speed S4).
    sent_cursors: Vec<usize>,
    sent_cursor_items: usize,
    /// The cached turns that hold card facts — a pending approval, an open
    /// question or a shell call — in turn order, so the per-refresh card
    /// state walks these, not every block of the transcript (speed S4:
    /// 0.79 ms a chunk at 3,000 turns).
    pub(super) card_sites: Vec<CardSite>,
    /// The cards that wait on the person, oldest first: each block's id and
    /// the list item it is drawn in. Rebuilt with [`Self::card_sites`].
    waiting: Vec<(String, usize)>,
    /// The waiting card the reader has in front of them: while it waits,
    /// nothing the turn adds may move it (plan 101 F12, 101b item 29).
    held: Option<HeldCard>,
    /// The waiting cards the last layout placed.
    placed: Vec<String>,
    /// The height kept for the tail (the progress row and the room under
    /// it) while a card is held: the row goes when the turn ends, and what
    /// stands over the composer may, and the list does not close up over the
    /// card.
    tail_floor: f32,
    /// The list stood at its end when a card held it, or grew: it follows
    /// its end again once nothing waits.
    follow_after: bool,
    /// `ts_prefix[i]`: the newest turn timestamp over cached turns `..i`
    /// (0 = none), so the deterministic clock a refresh reads is resumed
    /// at the rebuilt turn instead of re-walking the transcript.
    ts_prefix: Vec<u64>,
    /// The hidden pack bubble's turn id, found on the last cache refresh:
    /// what keeps the per-frame sync check O(1).
    handoff_pack_hidden: Option<String>,
    /// The pack acknowledgement's turn id — the assistant turn immediately
    /// following the hidden pack turn, hidden with it (the divider stands
    /// for both). Found on the same refresh; the turn stays in the provider
    /// history, only undrawn.
    handoff_pack_reply_hidden: Option<String>,
}

impl TranscriptList {
    pub(super) fn new() -> Self {
        Self {
            row_memo: HashMap::new(),
            suffix_inputs: None,
            rows_changed_from: None,
            list_state: ListState::new(
                0,
                // Top, not Bottom: a short transcript starts at the top
                // instead of leaving a void above it. Tail-follow is owned
                // by the `follow` flag below (`scroll_to_end` when the
                // reader was at the tail), never by the alignment.
                ListAlignment::Top,
                // Overdraw is a viewport's worth (`WINDOW_H`): rows past the
                // visible edge are measured once each and never re-laid out
                // per frame, so the cost is one measurement per row while a
                // flick's whole travel stays on measured heights instead of
                // clamping into zero-height territory (H2).
                px(crate::WINDOW_H),
            ),
            list_len: 0,
            rows: Rc::new(Vec::new()),
            row_counts: Vec::new(),
            list_width: None,
            rehint: false,
            synced_counts: Vec::new(),
            synced_busy: false,
            trace_wheel_pending: 0,
            trace_last_wheel: None,
            trace_rehint: false,
            pending_wheel: px(0.0),
            gesture_until: None,
            rehint_deferred: false,
            cached_turns: Rc::new(Vec::new()),
            cached_full_output: Rc::new(HashMap::new()),
            cached_pending_approval: None,
            cached_session_edits: Vec::new(),
            cached_session_edits_key: None,
            follow: true,
            bottom_inset: 0.0,
            list_height: None,
            at_end_before: true,
            stack_h: Rc::new(std::cell::Cell::new(0.0)),
            banner_h: Rc::new(std::cell::Cell::new(0.0)),
            tool_first_seen: Rc::new(HashMap::new()),
            sent_pairs: Rc::new(HashMap::new()),
            sent_cursors: Vec::new(),
            sent_cursor_items: 0,
            card_sites: Vec::new(),
            waiting: Vec::new(),
            held: None,
            follow_after: false,
            placed: Vec::new(),
            tail_floor: 0.0,
            ts_prefix: Vec::new(),
            handoff_pack_hidden: None,
            handoff_pack_reply_hidden: None,
        }
    }

    /// Decide whether a frame must refresh the render cache.
    ///
    /// Steady-state frames share one snapshot: re-snapshot only when the fold
    /// grew or shrank under us, or when `follow` says the content changed.
    pub(super) fn needs_refresh(&mut self, rt: &SessionRuntime) -> bool {
        let live_len = rt.store.session().map(|s| s.turns.len()).unwrap_or(0);
        // The cache holds more than the fold: the view-side handoff prefix
        // and its one divider, minus the hidden pack bubble and the pack's
        // hidden acknowledgement.
        let expected = live_len
            + rt.handoff.handoff_prefix().len()
            + usize::from(rt.handoff.handoff_divider().is_some())
            - usize::from(self.handoff_pack_hidden.is_some())
            - usize::from(self.handoff_pack_reply_hidden.is_some());
        // B12: a settle flips the last turn from live rows to the fold
        // without adding a turn, so a busy flip rebuilds the row mapping
        // too — otherwise the settled mapping would draw on live rows.
        let busy = rt.working();
        if expected != self.cached_turns.len() || self.follow || busy != self.synced_busy {
            self.synced_busy = busy;
            return true;
        }
        false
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
    pub(super) fn sync_virtual_list(&mut self, loading: bool) {
        let counts = &self.row_counts;
        let count: usize = counts.iter().map(|(_, n)| n).sum();
        // Rows above the first turn a refresh rebuilt since the last sync
        // are unchanged, so only the rebuilt suffix is compared and copied
        // (perf P1: a 3,000-turn transcript compared and cloned every id
        // string per streamed chunk). No rebuild since: nothing to compare.
        let shared = counts.len().min(self.synced_counts.len());
        let hint = self.rows_changed_from.take().unwrap_or(shared).min(shared);
        // Check the seam without walking the unchanged prefix in debug builds.
        debug_assert!(
            hint.checked_sub(1).is_none_or(|last| counts[last] == self.synced_counts[last]),
            "the last retained turn should still match the last splice"
        );
        debug_assert_eq!(count, self.rows.len(), "turn counts must describe the rendered rows");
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
            let stood = self.list_state.logical_scroll_top().item_ix;
            // The first row of the first turn whose `(id, rows)` differs from
            // what the list was last synced to; everything before it is
            // unchanged and stays measured.
            let same = same_rows;
            let mut from: usize = counts.iter().take(same).map(|(_, n)| n).sum();
            // A turn that only gained rows keeps the ones it had: replacing
            // the row a reader stands in throws them to the turn's top
            //. Visible rows are laid out afresh every frame anyway.
            if let (Some((id, rows)), Some((old_id, old_rows))) = (counts.get(same), self.synced_counts.get(same)) {
                if id == old_id && rows > old_rows {
                    from += old_rows;
                }
            }
            self.list_len = count;
            self.synced_counts.truncate(same);
            self.synced_counts.extend_from_slice(&counts[same..]);
            if old == 0 || loading {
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
                // The row at the top of the view was replaced (a turn that
                // ended folds its steps), and the list went to the first of
                // the new ones: the held card is what the reader keeps.
                if !gesture && (from..old).contains(&stood) {
                    self.stand_on_card();
                }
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
        debug_assert_eq!(self.synced_counts.len(), self.row_counts.len(), "a sync must record each turn's count");
        debug_assert_eq!(self.list_state.item_count(), self.list_len, "the splice must install the recorded length");
        debug_assert!(gesture || !self.rehint_deferred, "an idle sync must pay an owed re-hint");
        // Tail-follow re-engages only at the end, and never under a gesture:
        // a downward flick the reader started stays theirs until it lapses.
        // A swallowed `follow` is re-raised by the next fold change.
        // Where the list stood before this sync (`transcript_list` reads it
        // first): a splice above leaves rows of unknown height, and asking
        // after it reads every reader as at the end.
        //
        // A card in front of the reader keeps its place instead: rows added
        // under it move nothing, and the end is followed again once it is
        // answered. One that has only just come is not held yet, so the
        // list goes to it.
        let follow = std::mem::take(&mut self.follow);
        if self.holds_a_card() {
            self.follow_after |= follow && self.at_end_before;
        } else if !gesture && ((self.follow_after && self.waiting.is_empty()) || (follow && self.at_end_before)) {
            self.follow_after = false;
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
        debug_assert!(!self.gesture_active(), "reset would interrupt an active scroll gesture");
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
                self.let_go();
                self.keep_end();
            }
        }
        self.list_width = Some(width);
    }

    /// The list's viewport height, reported with its width: a change under
    /// a list that stood at its end keeps it there.
    pub(super) fn note_list_height(&mut self, height: f32) -> bool {
        let changed = self.list_height.is_some_and(|last| (last - height).abs() > 0.5);
        self.list_height = Some(height);
        changed && self.at_end_before
    }

    /// Whether a waiting card is in front of the reader.
    pub(super) fn card_in_view(&self) -> bool {
        self.held.is_some()
    }

    /// Whether the card in front of the reader waits still: it is what
    /// keeps its place, not the end.
    fn holds_a_card(&self) -> bool {
        self.held.as_ref().is_some_and(|held| self.waiting.iter().any(|(id, _)| *id == held.id))
    }

    /// The rows the held card stood among are new and have no height yet:
    /// lay the list out from the card, and [`Self::hold_card`] puts it back
    /// where it was once they have.
    fn stand_on_card(&mut self) {
        let top = f32::from(self.list_state.viewport_bounds().top());
        let Some(held) = &mut self.held else { return };
        let Some(item_ix) = self.waiting.iter().find(|(id, _)| *id == held.id).map(|(_, item)| *item) else { return };
        held.list_moved = true;
        self.list_state.scroll_to(gpui::ListOffset { item_ix, offset_in_item: px((top - held.top).max(0.0)) });
    }

    /// The least the tail may take: what it did at its tallest while the
    /// card in front of the reader was held, and nothing when none is.
    pub(super) fn tail_floor(&mut self) -> f32 {
        if !self.holds_a_card() {
            self.tail_floor = 0.0;
        }
        self.tail_floor
    }

    /// Whether a waiting card has come that no layout has placed yet:
    /// where it stands is not known, so nothing says it is out of view.
    pub(super) fn card_just_came(&self) -> bool {
        !self.waiting.iter().all(|(id, _)| self.placed.contains(id))
    }

    /// The waiting cards drawn as rows, from the top down.
    pub(super) fn waiting_ids(&self) -> impl Iterator<Item = &str> {
        self.waiting.iter().map(|(id, _)| id.as_str())
    }

    /// The window or a pane beside the list gave it another size, so no
    /// place in the view means what it did: the end wins over the card in
    /// front of a reader who is there. The next layout says anew where the
    /// card stands, and until then nothing calls it out of view.
    pub(super) fn let_go(&mut self) {
        if self.held.take().is_some() {
            self.placed.clear();
        }
    }

    /// Something under the transcript changed its height, or its width
    /// did: a list at its end stays there, and one with a waiting card in
    /// front of the reader leaves the card where it is and goes to the end
    /// once it is answered.
    pub(super) fn keep_end(&mut self) {
        if self.holds_a_card() {
            self.follow_after = true;
        } else {
            self.follow = true;
            self.list_state.scroll_to_end();
        }
    }

    /// The reader goes somewhere of their own choosing: neither the end nor
    /// a waiting card pulls them back.
    pub(super) fn leave(&mut self) {
        self.follow = false;
        self.follow_after = false;
        self.held = None;
    }

    /// Whether no waiting card is drawn as a row: what waits, if anything,
    /// stands elsewhere.
    pub(super) fn nothing_waits_in_rows(&self) -> bool {
        self.waiting.is_empty()
    }

    /// Bring waiting card `id` to the top of the view. A reader who was at
    /// the end goes back to it once nothing waits. False when it is not
    /// drawn as a row.
    pub(super) fn show_waiting_card(&mut self, id: &str) -> bool {
        let Some(item_ix) = self.waiting.iter().find(|(card, _)| card == id).map(|(_, item)| *item) else { return false };
        let back = self.follow_after || self.at_transcript_end();
        self.leave();
        self.follow_after = back;
        self.list_state.scroll_to(gpui::ListOffset { item_ix, offset_in_item: gpui::Pixels::ZERO });
        true
    }

    /// After a layout: put the held card back where the reader had it if
    /// the rows above it changed height, and note which card is in front of
    /// them now. One that was clear of what stands over the composer is moved
    /// clear of it again when that grew over its buttons (the workers' row,
    /// a queue), or it grew itself (its text field, its next step): covered,
    /// they could not be pressed where they were. True when it changed
    /// something the next frame draws.
    fn hold_card(&mut self) -> bool {
        // Sent to its end since that layout, the list has no places to tell.
        if !self.waiting.is_empty() && self.list_state.viewport_bounds().size.height > gpui::Pixels::ZERO && self.list_state.logical_scroll_top().item_ix >= self.list_state.item_count() {
            return true;
        }
        let view = self.list_state.viewport_bounds();
        let (top, bottom) = (f32::from(view.top()), f32::from(view.bottom()) - self.bottom_inset - (self.stack_h.get() - self.banner_h.get()));
        let place = |list: &ListState, item: usize| list.bounds_for_item(item).map(|b| (f32::from(b.top()), f32::from(b.bottom())));
        let anchor = self.list_state.logical_scroll_top();
        let mut moved = 0.0;
        let was = self.held.take();
        if let (Some(was), false) = (&was, self.gesture_active()) {
            let now = self.waiting.iter().find(|(id, _)| *id == was.id).and_then(|(_, item)| place(&self.list_state, *item));
            if let Some((card_top, card_bottom)) = now {
                // The reader did not scroll, so only the rows above can have
                // moved it.
                if was.list_moved || (anchor.item_ix, anchor.offset_in_item) == (was.anchor.item_ix, was.anchor.offset_in_item) {
                    moved = card_top - was.top;
                }
                let under = card_bottom - moved - bottom;
                if card_bottom - card_top > was.height + 0.5 {
                    // It pushed the end away from a reader who was there.
                    self.follow_after |= self.at_end_before;
                    if under > 0.5 {
                        moved += under.min((card_top - moved - top).max(0.0));
                    }
                } else if was.clear && under > 1.0 {
                    moved += under.min((card_top - moved - top).max(0.0));
                }
            }
        }
        if moved.abs() > 0.5 {
            self.list_state.scroll_by(px(moved));
        }
        // In front: its foot, where it is answered, and most of the rest
        // are in view, or it is so tall that it fills the view.
        let shown = |(id, item): &(String, usize)| {
            let (card_top, card_bottom) = place(&self.list_state, *item)?;
            let height = card_bottom - card_top;
            let seen = card_bottom.min(bottom) - card_top.max(top);
            let in_front = (card_bottom <= bottom + 1.0 && seen * 2.0 >= height) || seen >= (bottom - top) * 0.8;
            (seen > 0.0 && in_front).then(|| HeldCard { id: id.clone(), top: card_top, height, clear: card_bottom <= bottom + 1.0, anchor: self.list_state.logical_scroll_top(), list_moved: false })
        };
        let same = was.as_ref().and_then(|was| self.waiting.iter().find(|(id, _)| *id == was.id));
        self.held = same.and_then(shown).or_else(|| self.waiting.iter().find_map(shown));
        if let (true, Some((tail_top, tail_bottom))) = (self.holds_a_card(), place(&self.list_state, self.rows.len().saturating_sub(1))) {
            self.tail_floor = self.tail_floor.max(tail_bottom - tail_top);
        }
        let came = self.card_just_came();
        if came || self.placed.len() != self.waiting.len() {
            self.placed = self.waiting.iter().map(|(id, _)| id.clone()).collect();
        }
        came || moved.abs() > 0.5 || self.held.is_some() != was.is_some()
    }

    pub(super) fn jump(&mut self, to: ListJump) {
        // Whether the reader goes back to the end afterwards is read first.
        if let ListJump::Card(Some(card)) = &to {
            if self.show_waiting_card(card) {
                return;
            }
        }
        self.held = None;
        self.follow_after = false;
        match to {
            ListJump::Card(_) => self.list_state.scroll_to_end(),
            ListJump::Tail => {
                self.follow = true;
                self.list_state.scroll_to_end();
            }
            #[cfg(feature = "probe")]
            ListJump::End => self.list_state.scroll_to_end(),
            #[cfg(feature = "probe")]
            ListJump::Row(item_ix) => {
                self.leave();
                self.list_state.scroll_to(gpui::ListOffset { item_ix, offset_in_item: gpui::Pixels::ZERO });
            }
        }
    }

    /// Record where the reader stood before the next layout can change it.
    /// Returns true when the reader has just reached the end.
    pub(super) fn begin_layout(&mut self) -> bool {
        let was_at_end = self.at_end_before;
        self.at_end_before = self.at_transcript_end();
        self.at_end_before && !was_at_end
    }

    /// The list item block `id` of turn `turn_ix` is drawn in, if it takes a
    /// row now.
    fn item_of(&self, turn_ix: usize, id: &str, toggled: &HashSet<String>) -> Option<usize> {
        let turn = self.cached_turns.get(turn_ix)?;
        let at = turn.blocks().iter().position(|block| matches!(block, Block::Approval { id: card, .. } | Block::Question { id: card, .. } if card == id))?;
        let (settled, _, fold) = self.row_memo.get(turn.id())?.inputs;
        let first: usize = self.row_counts.iter().take(turn_ix).map(|(_, rows)| rows).sum();
        let rows = self.row_counts.get(turn_ix)?.1;
        (0..rows).find(|row| matches!(transcript::turn_slot_at(turn, settled, toggled, fold, *row), Some(transcript::TurnSlot::Block(block)) if block == at)).map(|row| first + row)
    }

    /// First rendered row of a turn, for the quote source link.
    pub(super) fn turn_start(&self, turn: &str) -> Option<gpui::ListOffset> {
        let mut ix = 0usize;
        for (id, rows) in &self.row_counts {
            if id == turn {
                return Some(gpui::ListOffset { item_ix: ix, offset_in_item: gpui::Pixels::ZERO });
            }
            ix += rows;
        }
        None
    }

    /// Bring a match into view, placing it a third down if its row is tall.
    /// Returns false while its row still needs a measurement.
    pub(super) fn scroll_to_match(&mut self, ix: usize, position: f32) -> bool {
        let viewport = self.list_state.viewport_bounds();
        let height = self.list_state.bounds_for_item(ix).map(|b| (f32::from(b.top()), f32::from(b.size.height)));
        if let Some((top, h)) = height {
            let y = top + position * h;
            let visible_bottom = f32::from(viewport.bottom()) - self.bottom_inset - self.stack_h.get();
            if viewport.size.height > px(0.0) && y >= f32::from(viewport.top()) && y + scale::SP_6 <= visible_bottom {
                return true;
            }
        }
        let view_h = f32::from(viewport.size.height).max(1.0);
        let inner = match height {
            Some((_, h)) if h > view_h * 0.6 => (position * h - view_h / 3.0).max(0.0),
            _ => 0.0,
        };
        self.leave();
        self.at_end_before = false;
        // The bar opening shrinks the list by its height on the next layout;
        // a list that stood at its end would follow its end through that
        // change (`note_list_height`) and undo this scroll. Forgetting the
        // last height makes that layout a first measurement, not a change.
        self.list_height = None;
        self.list_state.scroll_to(gpui::ListOffset { item_ix: ix, offset_in_item: px(inner) });
        height.is_some()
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
    /// docs/90 a row at the end can grow in a layout no sync asked
    /// for (an approval card opening to its full height, a fold's own
    /// animation). While a turn runs, a list that stood at its end before
    /// that layout is pinned back; a person's own scroll or fold is not.
    pub(super) fn note_end_after_layout(&mut self, rt: &SessionRuntime) -> bool {
        let card = self.hold_card();
        if self.held.is_none()
            && self.at_end_before
            && self.list_height.is_some()
            && !self.at_transcript_end()
            && !self.gesture_active()
            && rt.working()
        {
            self.follow = true;
            self.list_state.scroll_to_end();
        }
        card || self.rehint || self.at_transcript_end() != self.at_end_before
    }

    /// The whole-transcript refresh: every turn reconsidered, every row
    /// counted. What a fresh session, a handoff view, a removed turn or a
    /// toggle takes; streaming takes [`Self::refresh_render_suffix`].
    pub(super) fn refresh_render_full(&mut self, dirty: Option<HashSet<String>>, fold: bool, rt: &SessionRuntime, toggled: &HashSet<String>, toggled_gen: u64) {
        if rt.store.session().is_some() {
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
                rt.store.session().map(|s| s.turns.as_slice()).unwrap_or(empty);
            let (pack_full, pack_display) = rt.handoff.handoff_pack_texts();
            let hidden = crate::handoff_snapshot::first_pack_user_id(own, pack_full, pack_display);
            self.handoff_pack_hidden = hidden.clone();
            let hidden_reply =
                hidden.as_deref().and_then(|id| crate::handoff_snapshot::pack_acknowledgement_id(own, id));
            self.handoff_pack_reply_hidden = hidden_reply.clone();
            // `true` marks a fold turn (the dirty set speaks for it); the
            // view-side prefix and divider always compare.
            let visible: Vec<(&Turn, bool)> = rt.handoff.handoff_prefix()
                .iter()
                .map(|rc| (rc as &Turn, false))
                .chain(rt.handoff.handoff_divider().map(|turn| (turn, false)))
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
            crate::sent::pair_from(&self.cached_turns, &rt.attachments.sent_items, 0, &mut self.sent_cursors, &mut pairs);
            self.sent_pairs = Rc::new(pairs);
            self.sent_cursor_items = rt.attachments.sent_items.len();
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
        self.rebuild_rows_from(0, fold, rt, toggled, toggled_gen);
        self.suffix_inputs = Some((toggled_gen, fold));
    }

    /// Bring `rows` and `row_counts` up to date from turn `from` on, keeping
    /// everything before it: one item per block row through the shared slot
    /// mapping, the same settled rule the list renderer draws with (only
    /// the live tail draws live rows), plus one trailing spacer below the
    /// final block so it never sits against the status row or a banner — a
    /// real, hinted list item that renders as one fixed-height row
    /// (`TAIL_SPACER_H`) in `transcript_list`. Each turn's count is
    /// memoised against its snapshot `Rc` (see `row_memo`).
    fn rebuild_rows_from(&mut self, from: usize, fold: bool, rt: &SessionRuntime, toggled: &HashSet<String>, toggled_gen: u64) {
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
        debug_assert!(from <= self.cached_turns.len() && from <= self.row_counts.len());
        debug_assert!(
            from.checked_sub(1).is_none_or(|last| self.row_counts[last].0 == self.cached_turns[last].id()),
            "the last retained row count must belong to the last retained turn"
        );
        let last_turn = self.cached_turns.len().saturating_sub(1);
        let live_tail = rt.working() && !crate::runtime::captures();
        // docs/90 1.4: live by the running turn's id, not by being last.
        let live_turn = rt.turn.live_turn_id();
        self.row_counts.truncate(from);
        let rows = Rc::make_mut(&mut self.rows);
        rows.truncate(offset);
        for (turn_ix, turn) in self.cached_turns.iter().enumerate().skip(from) {
            let is_live = match &live_turn {
                Some(live) => turn.id() == live.as_str(),
                None => turn_ix == last_turn,
            };
            let settled = !is_live || !live_tail;
            let inputs = (settled, toggled_gen, fold);
            let n = match self.row_memo.get(turn.id()) {
                Some(hit) if Rc::ptr_eq(&hit.turn, turn) && hit.inputs == inputs => hit.rows,
                _ => {
                    let n = transcript::turn_mapped_rows(turn, settled, toggled, fold);
                    self.row_memo.insert(turn.id().to_owned(), RowMemo { turn: Rc::clone(turn), inputs, rows: n });
                    n
                }
            };
            rows.extend((0..n).map(|row| (turn_ix, row)));
            self.row_counts.push((turn.id().to_owned(), n));
        }
        rows.push((self.cached_turns.len(), 0));
        self.row_counts.push((TAIL_SPACER_ID.to_owned(), 1));
        debug_assert_eq!(self.row_counts.len(), self.cached_turns.len() + 1, "only the spacer has no turn");
        debug_assert_eq!(rows.len() - offset, self.row_counts[from..].iter().map(|(_, count)| count).sum::<usize>());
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
    /// turn transcript per chunk (perf P1: 6.7 ms → see docs/51). On success
    /// returns the rebuilt turn index for the card cache. On `None` the
    /// caller runs the full refresh with the same dirty set.
    pub(super) fn refresh_render_suffix(&mut self, dirty: &HashSet<String>, fold: bool, rt: &SessionRuntime, toggled: &HashSet<String>, toggled_gen: u64) -> Option<usize> {
        /// More changed turns than this is a page or a replay, not a stream.
        const SUFFIX_LIMIT: usize = 64;
        // A handoff view interleaves view-side turns and hides two of the
        // fold's: the full refresh owns that mapping.
        if !rt.handoff.handoff_prefix().is_empty()
            || rt.handoff.handoff_divider().is_some()
            || rt.handoff.handoff_pack_texts().0.is_some()
            || self.handoff_pack_hidden.is_some()
            || self.handoff_pack_reply_hidden.is_some()
        {
            return None;
        }
        // A toggle or the fold switch can change any turn's rows.
        if self.suffix_inputs != Some((toggled_gen, fold)) {
            return None;
        }
        let session = rt.store.session()?;
        let own = &session.turns;
        let old_len = self.cached_turns.len();
        if old_len == 0 || own.len() < old_len || self.row_counts.len() != old_len + 1 {
            return None;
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
            return None;
        }
        // The old last turn too: a new turn after it, or a busy flip,
        // changes its settled rows.
        let from = first.min(old_len - 1);
        if own.len() - from > SUFFIX_LIMIT {
            return None;
        }
        if from > 0 && own[from - 1].id() != self.cached_turns[from - 1].id() {
            return None;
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
        if self.sent_cursor_items == rt.attachments.sent_items.len() && self.sent_cursors.len() > from {
            let pairs = Rc::make_mut(&mut self.sent_pairs);
            for turn in &tail_old {
                pairs.remove(turn.id());
            }
            crate::sent::pair_from(&self.cached_turns, &rt.attachments.sent_items, from, &mut self.sent_cursors, pairs);
        } else {
            let mut pairs = HashMap::new();
            crate::sent::pair_from(&self.cached_turns, &rt.attachments.sent_items, 0, &mut self.sent_cursors, &mut pairs);
            self.sent_pairs = Rc::new(pairs);
            self.sent_cursor_items = rt.attachments.sent_items.len();
        }
        let now_ms = self.frame_clock_ms(from);
        transcript::note_tool_starts(&self.cached_turns[from..], &mut self.tool_first_seen, now_ms);
        self.rebuild_rows_from(from, fold, rt, toggled, toggled_gen);
        Some(from)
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
    pub(super) fn frame_now_ms(&self) -> u64 {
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
    pub(super) fn refresh_card_state(
        &mut self,
        from: usize,
        rt: &SessionRuntime,
        toggled: &HashSet<String>,
        feedback_open: &mut Option<(String, String)>,
        clarify_open: &mut Option<String>,
        [selections, previews]: [&mut HashMap<String, Vec<usize>>; 2],
    ) {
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
        //. The same walk finds whether each still waits.
        let mut feedback_live = false;
        let mut clarify_live = false;
        let mut live_questions = HashSet::new();
        let mut waiting = Vec::new();
        let keep_picks = !selections.is_empty() || !previews.is_empty();
        let stored = &rt.store.side().stored_outputs;
        for site in &self.card_sites {
            // An approval on a completed turn can no longer be answered.
            // The newest turn can still end on a question awaiting input.
            let over = rt.turn.turn_over(&site.turn_id);
            if !over {
                for (id, choices) in &site.pending {
                    pending = Some((id.clone(), choices.clone()));
                    waiting.push((site.turn_ix, id.as_str()));
                    feedback_live |= feedback_open.as_ref().is_some_and(|(open, _)| open == id);
                }
            }
            if !site.questions.is_empty() {
                let turn_waits = !over || rt.ended_on_questions(&self.cached_turns[site.turn_ix]);
                // A worker's question waits however its turn stands.
                for id in site.questions.iter().filter(|id| turn_waits || rt.asks.escalation_of(id).is_some()) {
                    if keep_picks {
                        live_questions.insert(id.as_str());
                    }
                    clarify_live |= clarify_open.as_ref() == Some(id);
                    waiting.push((site.turn_ix, id.as_str()));
                }
            }
            for id in &site.shells {
                if stored.contains_key(id.as_str()) {
                    let state = match rt.full_outputs.get(id) {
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
        self.waiting = waiting.into_iter().filter_map(|(turn_ix, id)| Some((id.to_owned(), self.item_of(turn_ix, id, toggled)?))).collect();
        self.cached_full_output = Rc::new(full_output);
        self.cached_pending_approval = pending;
        selections.retain(|id, _| live_questions.contains(id.as_str()));
        previews.retain(|id, _| live_questions.contains(id.as_str()));
        if !feedback_live {
            *feedback_open = None;
        }
        if !clarify_live {
            *clarify_open = None;
        }
    }

    /// B8c: the cached Changes-pane edit list when it is still fresh — `Some`
    /// when the turns have not moved under it — so the shell render pays no
    /// block scan on a steady frame. `None` means the caller must
    /// [`Self::refresh_session_edits`] under update.
    pub(super) fn fresh_session_edits(&self, rt: &SessionRuntime) -> Option<Vec<String>> {
        let key = match rt.session() {
            Some(session) => crate::transcript::edited_paths_cache_key(&session.turns),
            None => crate::transcript::edited_paths_cache_key(&[]),
        };
        (self.cached_session_edits_key == Some(key)).then(|| self.cached_session_edits.clone())
    }

    /// B8c: recompute the Changes-pane edit list, store it with its key, and
    /// return it. Call only when [`Self::fresh_session_edits`] reports stale;
    /// with no session open this stores (and returns) the empty list.
    pub(super) fn refresh_session_edits(&mut self, rt: &SessionRuntime) -> Vec<String> {
        let (key, edits) = match rt.session() {
            Some(session) => (
                crate::transcript::edited_paths_cache_key(&session.turns),
                crate::transcript::session_edited_paths(&session.turns),
            ),
            None => (crate::transcript::edited_paths_cache_key(&[]), Vec::new()),
        };
        self.cached_session_edits = edits.clone();
        self.cached_session_edits_key = Some(key);
        edits
    }

    /// Whether the transcript stands at its end — the person can see the
    /// newest turn. A list never laid out counts as there.
    ///
    /// gpui answers only when every row's height is known. Rows added since
    /// the last fill have none until they are on screen, so a long running
    /// turn often has some above the reader; its "unknown" was read as "at
    /// the end", and a reader who scrolled up while a reply streamed was
    /// snapped back by the next chunk. What is on screen
    /// settles it then: the last row's foot is in the viewport, or not.
    pub(super) fn at_transcript_end(&self) -> bool {
        if let Some(at_end) = self.list_state.is_scrolled_to_end() {
            return at_end;
        }
        let viewport = self.list_state.viewport_bounds();
        let count = self.list_state.item_count();
        if viewport.size.height <= px(0.0) || self.list_state.logical_scroll_top().item_ix >= count {
            return true;
        }
        self.list_state.bounds_for_item(count - 1).is_some_and(|last| last.bottom() <= viewport.bottom() + px(1.0))
    }

    /// Accumulate one capture-phase wheel delta. The
    /// handler applies nothing: `render_transcript` drains the sum into one
    /// `scroll_by` per frame. An upward delta leaves the tail, as everywhere
    /// else; every event re-arms the gesture horizon for the momentum tail.
    pub(super) fn push_wheel(&mut self, dy: Pixels) {
        self.pending_wheel += dy;
        self.follow_after = false;
        if dy > px(0.0) {
            self.follow = false;
        }
        self.gesture_until = Some(Instant::now() + GESTURE_HORIZON);
        self.note_wheel_event();
    }

    /// The person is changing the transcript's height themselves: nothing
    /// re-engages the tail until that settles.
    pub(super) fn hold_the_end(&mut self) {
        self.gesture_until = Some(Instant::now() + GESTURE_HORIZON);
    }

    /// Whether a wheel gesture is in flight: an event
    /// landed within the horizon. While this holds the transcript presents
    /// every tick and neither re-hints nor re-anchors under the gesture.
    pub(super) fn gesture_active(&self) -> bool {
        self.gesture_until.is_some_and(|until| Instant::now() < until)
    }

    /// Drain the accumulated wheel travel into exactly one `scroll_by`.
    /// Called once per frame from `render_transcript`,
    /// before the cache sync, so N events between paints become one SumTree
    /// seek with their full travel. A zero delta is gpui's own early-return,
    /// so an idle frame pays one comparison; only applied drains count.
    /// `pub(crate)` for the `--steps wheel:` verb, which applies eagerly so
    /// its before/after log stays a movement check.
    pub(super) fn drain_pending_wheel(&mut self) {
        let pending = std::mem::replace(&mut self.pending_wheel, px(0.0));
        self.list_state.scroll_by(-pending);
        if pending != px(0.0) {
            WHEEL_SCROLL_BYS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// Count one applied wheel event for the frame trace. Called from the
    /// capture handler's view update, beside the `follow` bookkeeping.
    fn note_wheel_event(&mut self) {
        if !frame_trace_enabled() {
            return;
        }
        self.trace_wheel_pending += 1;
        self.trace_last_wheel = Some(Instant::now());
    }

    /// Count one applied re-hint for the frame trace. Called beside every
    /// `rehint_rows` run; drained by the next traced paint.
    fn note_trace_rehint(&mut self) {
        if frame_trace_enabled() {
            self.trace_rehint = true;
        }
    }

    /// Take the traced re-hint flag above, for the resize sweep's per-tick
    /// log. A resize tick that re-hints re-measures its visible rows; one
    /// that does not rides the old measurements.
    pub(super) fn take_trace_rehint(&mut self) -> bool {
        std::mem::take(&mut self.trace_rehint)
    }

    pub(super) fn pixel_offset(&self) -> f32 {
        f32::from(self.list_state.scroll_px_offset_for_scrollbar().y)
    }

    /// Peek and drain this session's per-tick trace fields: the transcript list's pixel offset, the wheel events
    /// applied since the last traced tick, and whether a wheel gesture is
    /// still active. Replaces the old centre-scoped `note_frame_trace`
    /// (v2), which only ever fired when the cached transcript column itself
    /// rebuilt — silent through a sidebar-only or resize-only tick since
    /// those stopped touching the centre at all. Called once per root
    /// render from `Harness::trace_root_frame`, not
    /// from `render_transcript`, so it sees every tick regardless of which
    /// subtree actually rebuilt.
    pub(super) fn trace_tick(&mut self) -> (f32, usize, bool) {
        let list_px = self.pixel_offset();
        let events = std::mem::take(&mut self.trace_wheel_pending);
        let gesture = self.trace_last_wheel.is_some_and(|at| at.elapsed().as_millis() < TRACE_GESTURE_MS);
        (list_px, events, gesture)
    }
}

/// One cached turn's card facts, kept so a refresh only re-walks rebuilt turns.
#[derive(Default)]
pub(super) struct CardSite {
    pub(super) turn_ix: usize,
    pub(super) turn_id: String,
    /// Pending approvals, in block order, with their choices.
    pending: Vec<(String, Vec<aui_protocol::ApprovalChoice>)>,
    /// Unanswered questions.
    questions: Vec<String>,
    /// Shell tool calls (the full-output fetch keys).
    pub(super) shells: Vec<String>,
}

/// The waiting card in front of the reader, as the last layout drew it.
struct HeldCard {
    /// Its block's id.
    id: String,
    /// Where its top stood in the window.
    top: f32,
    height: f32,
    /// Its foot stood clear of what is over the composer.
    clear: bool,
    /// Where the list was scrolled to.
    anchor: gpui::ListOffset,
    /// The list moved since, not the reader ([`TranscriptList::stand_on_card`]).
    list_moved: bool,
}

/// One turn's memoised row count.
struct RowMemo {
    /// The snapshot the count was computed from; held, so its address
    /// stays this turn's while memoised.
    turn: Rc<Turn>,
    /// `(settled, toggled_gen, fold_finished_turns)` at the count.
    inputs: (bool, u64, bool),
    rows: usize,
}
