//! Transcript selections, quote placement, and the return to a sent quote's source.

use super::*;
use aui::transcript::MessageSelection;

type HeldSpans = HashMap<String, (String, MessageSelection)>;
type QuoteScroll = (Instant, gpui::Point<Pixels>, gpui::Point<Pixels>, gpui::ListOffset);

/// Where the quote bar hangs: the selection's two ends as pressed and
/// released (window coordinates) and the transcript's scroll offset then,
/// so the bar rides with the text.
#[derive(Clone, Copy, Debug)]
struct QuoteAnchor {
    start: gpui::Point<Pixels>,
    end: gpui::Point<Pixels>,
    scroll_y: Pixels,
}

/// How long a sent quote's source span flashes, fading out: the Changes
/// rows' flash (right_changes `FLASH`).
const QUOTE_FLASH: std::time::Duration = std::time::Duration::from_millis(900);

#[derive(Default)]
pub(super) struct QuoteFlow {
    /// The transcript's cross-block spans (library span model), keyed by
    /// turn id: `(markdown source, span)`, plus one drag session per turn.
    /// One span at a time — a hover or pick that commits in one turn clears
    /// whatever another held — cleared on Escape or a plain click; ⌘C copies
    /// the held one (C8b). Per turn, not one shared cell: the library scopes
    /// cell keys (`p0`, `q0-b0`, …) to the markdown view that rendered them,
    /// so a single shared span would light up the same key in every turn at
    /// once. Keyed, not positional, so the span survives the transcript
    /// scrolling mid-drag.
    span_held: Rc<HeldSpans>,
    span_sessions: HashMap<String, aui::transcript::SpanSession>,
    /// The quote flow (docs/43 §0): where the last press in the transcript
    /// landed, and the bar's anchor after a release that left a selection.
    quote_press: Option<gpui::Point<Pixels>>,
    quote_anchor: Option<QuoteAnchor>,
    /// The press began while the selection bar was up: a click (no drag)
    /// then dismisses the selection.
    quote_dismiss: bool,
    /// A sent quote's way back to its source in flight (docs/43 §0): the
    /// start, the from / to scroll offsets, and the turn it lands on.
    quote_scroll: Option<QuoteScroll>,
    /// The span to flash once the quote's scroll lands: (owner, span).
    quote_flash_pending: Option<(String, MessageSelection)>,
    /// The source span flashing now (docs/43 §0 "flashes the source span's
    /// tint once"): start, span owner, span. Fades over [`QUOTE_FLASH`].
    quote_flash: Option<(std::time::Instant, String, MessageSelection)>,
    /// The transcript box in window coordinates (the bar's frame).
    transcript_bounds: Option<gpui::Bounds<Pixels>>,
}

impl QuoteFlow {
    pub(super) fn note_press(&mut self, position: gpui::Point<Pixels>) {
        self.quote_press = Some(position);
        self.quote_dismiss = self.quote_anchor.is_some();
        self.quote_anchor = None;
    }

    pub(super) fn note_bounds(&mut self, bounds: gpui::Bounds<Pixels>) {
        self.transcript_bounds = Some(bounds);
    }

    fn take_dismissal(&mut self) -> bool {
        if std::mem::take(&mut self.quote_dismiss) {
            self.quote_anchor = None;
            true
        } else {
            false
        }
    }

    pub(super) fn span_snapshot(&self) -> Rc<HeldSpans> {
        Rc::clone(&self.span_held)
    }

    pub(super) fn apply_span(&mut self, owner: String, source: String, event: &SpanEvent) -> bool {
        super::spans::apply_span_event(Rc::make_mut(&mut self.span_held), &mut self.span_sessions, owner, source, event)
    }

    pub(super) fn selected_text(&self) -> Option<String> {
        super::spans::span_copy_text(&self.span_held)
    }

    pub(super) fn clear_selection(&mut self) -> bool {
        super::spans::clear_spans(Rc::make_mut(&mut self.span_held), &mut self.span_sessions)
    }

    #[cfg(feature = "probe")]
    pub(super) fn hold_span(&mut self, owner: String, source: String, span: MessageSelection) -> bool {
        super::spans::hold_span(Rc::make_mut(&mut self.span_held), owner, source, Some(span))
    }

    fn first_selection(&self) -> Option<(String, super::spans::HeldSpan)> {
        self.span_held.iter().next().map(|(k, v)| (k.clone(), v.clone()))
    }

    #[cfg(all(test, feature = "probe"))]
    pub(super) fn expire_flash_for_test(&mut self) {
        self.quote_flash = self.quote_flash.take().map(|(_, turn, span)| (Instant::now() - QUOTE_FLASH, turn, span));
    }

    /// A release in the transcript: a held selection inside one turn puts
    /// the quote bar up at its first line (docs/43 §0); none takes it down.
    pub(super) fn note_quote_release(&mut self, at: gpui::Point<Pixels>, list: &gpui::ListState) -> bool {
        let press = self.quote_press.take().unwrap_or(at);
        // A click — press and release in one place — is "a click elsewhere"
        // (docs/43 §0): the held selection and its bar go (live 2026-10-19:
        // the bar moved to the click instead).
        let moved = (f32::from(at.x) - f32::from(press.x)).abs() + (f32::from(at.y) - f32::from(press.y)).abs();
        if moved < 3.0 && self.quote_dismiss {
            // Dismissed in the bubble phase (`dismiss_quote_on_click`),
            // after the Quote button itself has had the click.
            return false;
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
            QuoteAnchor { start, end, scroll_y: list.scroll_px_offset_for_scrollbar().y }
        });
        true
    }

    /// Measure a jump and travel back to that offset over 260 ms.
    fn scroll_to(&mut self, target: gpui::ListOffset, list: &gpui::ListState, reduce_motion: bool) {
        let from = list.scroll_px_offset_for_scrollbar();
        list.scroll_to(target);
        let to = list.scroll_px_offset_for_scrollbar();
        if reduce_motion || crate::runtime::captures() || (f32::from(to.y) - f32::from(from.y)).abs() < 1.0 {
            self.quote_scroll = None;
        } else {
            list.set_offset_from_scrollbar(from);
            self.quote_scroll = Some((std::time::Instant::now(), from, to, target));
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
    pub(super) fn quote_flash_now(&mut self) -> Option<(String, MessageSelection, f32)> {
        let (at, turn, span) = self.quote_flash.clone()?;
        let elapsed = at.elapsed();
        if elapsed >= QUOTE_FLASH {
            self.quote_flash = None;
            return None;
        }
        Some((turn, span, 1.0 - elapsed.as_secs_f32() / QUOTE_FLASH.as_secs_f32()))
    }

    /// One frame of a quote's scroll back to its source.
    pub(super) fn advance_quote_scroll(&mut self, list: &gpui::ListState, window: &mut Window) {
        let Some((at, from, to, target)) = self.quote_scroll else { return };
        let t = (at.elapsed().as_secs_f32() / 0.26).min(1.0);
        if t >= 1.0 {
            list.scroll_to(target);
            self.quote_scroll = None;
            self.start_quote_flash();
            aui_motion::request_frame(window);
            return;
        }
        let eased = 1.0 - (1.0 - t).powi(3);
        let y = f32::from(from.y) + (f32::from(to.y) - f32::from(from.y)) * eased;
        list.set_offset_from_scrollbar(gpui::point(from.x, px(y)));
        aui_motion::request_frame(window);
    }
}

impl SessionView {
    /// A sent quote was pressed (docs/43 §0): scroll back to its source
    /// turn, then flash the span it was taken from, once the scroll lands.
    pub(super) fn scroll_to_quote(&mut self, turn: &str, words: &str, cx: &mut Context<Self>) {
        self.quote.quote_flash_pending = self.runtime.read(cx).attachments.sent_quote_spans.get(&(turn.to_string(), words.trim_end().to_string())).cloned();
        if let Some(target) = self.list.turn_start(turn) {
            self.list.follow = false;
            self.quote.scroll_to(target, &self.list.list_state, cx.reduce_motion());
            cx.notify();
        }
        if self.quote.quote_scroll.is_none() {
            self.quote.start_quote_flash();
        }
    }

    /// The bubble half of a click that dismisses the selection bar.
    pub(super) fn dismiss_quote_on_click(&mut self, cx: &mut Context<Self>) {
        if self.quote.take_dismissal() {
            self.clear_selection(cx);
            cx.notify();
        }
    }

    /// Quote the held selection into the composer (docs/43 §0): one quote
    /// block, Markdown kept; a selection inside one code block is a code
    /// quote with its language.
    fn quote_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((turn_id, (source, span))) = self.quote.first_selection() else { return };
        let Some(text) = self.quote.selected_text() else { return };
        let cell = span.anchor.cell.as_str().to_string();
        let code = (span.anchor.cell == span.focus.cell && cell.contains("code")).then(|| {
            let index: usize = cell.rsplit("code").next().and_then(|n| n.parse().ok()).unwrap_or(0);
            let lang = aui::transcript::markdown_fences(&source).into_iter().find(|f| f.index == index).and_then(|f| f.language).unwrap_or_default();
            (lang, text.lines().count().max(1))
        });
        self.quote.quote_anchor = None;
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
        if self.quote.span_held.is_empty() {
            return Err("no selection is held".into());
        }
        if self.quote.selected_text().is_none() {
            return Err("the held selection has no text to quote".into());
        }
        self.quote_selection(window, cx);
        Ok(())
    }

    /// The selection bar over the transcript, when a selection is held.
    pub(super) fn render_quote_bar(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        if self.quote.span_held.is_empty() {
            self.quote.quote_anchor = None;
        }
        let anchor = self.quote.quote_anchor;
        let bounds = self.quote.transcript_bounds?;
        let present = anchor.is_some();
        let quote = cx.listener(|this: &mut Self, _: &gpui::ClickEvent, window, cx| this.quote_selection(window, cx));
        let bar = aui::transcript::quote_bar("transcript-quote-bar", present, quote, window, cx)?;
        let anchor = anchor?;
        // The bar rides with the text: the scroll since the release moves it.
        let dy = anchor.scroll_y - self.list.list_state.scroll_px_offset_for_scrollbar().y;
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

/// A composer quote as the sent bubble's attachment: the words in `name`,
/// the source turn in `quote_of`, and a code quote's language — then, for
/// lines from the right pane, their location after a newline — in `meta`
/// (`code` / `code:<lang>[\n<location>]`, read by
/// `aui::transcript::quote_code` / `quote_location`; docs/43 §0, docs/82
/// 7.1).
pub(crate) fn quote_attachment(quote: super::QuoteDraft) -> aui_protocol::Attachment {
    use aui_protocol::{Attachment, AttachmentKind, UploadState};
    let location = quote.location.as_ref().map(|at| at.label());
    let meta = quote.code.map(|(lang, _)| aui::transcript::quote_meta_with_note(&lang, location.as_deref(), quote.note.as_deref()));
    Attachment { name: quote.text, kind: AttachmentKind::Quote, size_bytes: None, meta, state: UploadState::Ready, path: None, quote_of: quote.source }
}

#[cfg(feature = "probe")]
#[cfg(test)]
mod quote_tests {
    use super::super::{QuoteDraft, QuoteLocation, QuoteSide};
    use super::quote_attachment;
    use aui::transcript::{quote_code, quote_location, quote_source_line};

    fn draft(code: Option<(&str, usize)>, location: Option<QuoteLocation>) -> QuoteDraft {
        QuoteDraft { id: "q".into(), text: "x".into(), source: None, code: code.map(|(l, n)| (l.into(), n)), span: None, location, note: None }
    }

    /// docs/90 10.1: a comment's note rides in the sent quote's meta and
    /// reads back beside its location; a plain quote carries none.
    #[test]
    fn a_comment_round_trips_its_note_through_the_bubble_meta() {
        let at = QuoteLocation { path: "brief.md".into(), first: 3, last: 4, side: QuoteSide::File };
        let mut comment = draft(Some(("", 2)), Some(at.clone()));
        comment.note = Some("Who owns it?".into());
        let a = quote_attachment(comment);
        assert_eq!(quote_location(&a), Some("brief.md:3–4"));
        assert_eq!(aui::transcript::quote_note(&a), Some("Who owns it?"));
        assert_eq!(aui::transcript::quote_note(&quote_attachment(draft(Some(("", 2)), Some(at)))), None);
    }

    /// (d) The sent quote's meta carries the location, and reads back.
    #[test]
    fn a_pane_quote_round_trips_through_the_bubble_meta() {
        let at = QuoteLocation { path: "src/a b:c.rs".into(), first: 40, last: 42, side: QuoteSide::DiffOld };
        let a = quote_attachment(draft(Some(("diff", 3)), Some(at)));
        assert_eq!(a.meta.as_deref(), Some("code:diff\nsrc/a b:c.rs:40–42 (removed)"));
        assert_eq!(quote_code(&a), Some("diff"));
        assert_eq!(quote_location(&a), Some("src/a b:c.rs:40–42 (removed)"));
        assert_eq!(quote_source_line(quote_code(&a), quote_location(&a)), "from src/a b:c.rs:40–42 (removed) · diff");
    }

    /// (d) Transcript quotes write the metas they always did.
    #[test]
    fn transcript_quotes_keep_their_old_metas() {
        assert_eq!(quote_attachment(draft(None, None)).meta, None);
        assert_eq!(quote_attachment(draft(Some(("", 2)), None)).meta.as_deref(), Some("code"));
        let a = quote_attachment(draft(Some(("rust", 2)), None));
        assert_eq!(a.meta.as_deref(), Some("code:rust"));
        assert_eq!((quote_code(&a), quote_location(&a)), (Some("rust"), None));
    }
}
