//! Quote lines from the right pane (docs/82 7.1): select lines in an open
//! Changes diff or a file preview, and the selection bar's **Quote** puts
//! them in the open session's composer as a code quote carrying the path and
//! line range — the same quote the transcript's bar makes (docs/43 §0),
//! through the pane's one quote event ([`RightPaneEvent::Quote`]).
//!
//! The selection lives here, in the pane's cache: which view it is over and
//! the range of that view's selectable lines (`aui::workbench::diff_rows`
//! for a diff, the file's lines for a preview). The library draws the tint
//! and reports presses; this module turns a range into the quote's text,
//! language and location, and hangs the bar over the screen's body.
//!
//! A diff quote is a `diff` fence with the `+` / `-` / space markers,
//! numbered on the new side; when every selected line was removed it is
//! numbered on the old side and says so: `src/a.rs:40–42 (removed)`.
//!
//! **Comment** beside Quote (docs/90 10.1 on a rendered file's words, 10.9 on
//! lines) opens one note box over the selection; saved, it goes to the
//! composer as the same quote with the note on it.

use std::cell::Cell;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use aui::protocol::Diff;
use aui::workbench::{diff_quote, diff_rows, selected_lines, DiffSide, LineSelectGeometry};
use gpui_kit::base::input::{InputEvent, TextareaState};
use gpui::{px, AnyElement, AppContext as _, Bounds, Context, InteractiveElement as _, IntoElement as _, ParentElement as _, Pixels, Styled as _, Window};

use crate::right_pane::{RightPane, RightPaneEvent};
#[cfg(feature = "probe")]
use crate::layout::LayoutGlobal as _;
use crate::session::{QuoteLocation, QuoteSide};

/// Which view a line selection is over.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum LineTarget {
    /// The open diff of `path` (root-relative) on the Changes screen.
    Diff { root: PathBuf, path: String },
    /// The file preview of `path` (root-relative) on the Files screen.
    Preview { root: PathBuf, path: String },
}

/// The pane's line selection and what its bar needs.
#[derive(Default)]
pub(crate) struct LineSelectUi {
    /// The held selection: its view and the range of that view's lines.
    pub held: Option<(LineTarget, Range<usize>)>,
    /// Where the selected lines were drawn (the views fill it at prepaint).
    pub geometry: LineSelectGeometry,
    /// Where the screen body holding the selection was drawn last frame.
    pub body: Rc<Cell<Option<Bounds<Pixels>>>>,
    /// Whether a Quote has somewhere to go: a session is open (its
    /// composer). No session, no bar.
    pub can_quote: bool,
    /// The Changes screen's keyboard focus while lines are selected there
    /// (Esc clears them); the Files screen uses the pane's own.
    pub focus: Option<gpui::FocusHandle>,
    /// Words selected in a rendered Markdown preview (docs/90 10.1).
    pub md: MdSelectUi,
    /// The comment's field while it stands open over the selection, lines
    /// or words.
    pub note: Option<gpui::Entity<TextareaState>>,
}

/// Which run of a rendered Markdown preview holds a selection: a preview
/// opened at a line draws as three runs (docs/90 8.3), each its own view
/// with its own cells, so a selection names its run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MdRun {
    /// The whole file, drawn as one view.
    Whole,
    /// The lines before the banded block.
    Before,
    /// The banded block.
    Band,
    /// The lines after it.
    After,
}

/// A selection in a rendered Markdown preview (docs/90 10.1, F-039). The
/// selection is the pane's, like
/// its line selection; a saved comment leaves for the session's composer,
/// which holds it with its other quotes (rule 9: the composer runtime).
#[derive(Default)]
pub(crate) struct MdSelectUi {
    /// The held span: the preview it is over, the run, the span.
    pub held: Option<(LineTarget, MdRun, aui::transcript::MessageSelection)>,
    /// The drag in progress (the library's span fold).
    pub session: aui::transcript::SpanSession,
    /// The run the last press landed in: another run's hovers and releases
    /// never fold into it (their cell keys repeat).
    pub pressed: Option<MdRun>,
}

/// The source text of `run` of a rendered preview of `text` banded at
/// `band` (8.3's split), and the 0-based line its first line is in the
/// file. `None` when the run is not drawn.
pub(crate) fn md_run_source(text: &str, band: Option<&std::ops::Range<u32>>, run: MdRun) -> Option<(String, usize)> {
    let block = band.and_then(|band| crate::right::markdown_block(text, band.start));
    let lines: Vec<&str> = text.lines().collect();
    match (run, block) {
        (MdRun::Whole, None) => Some((text.to_owned(), 0)),
        (MdRun::Before, Some(b)) => Some((lines[..b.start].join("\n"), 0)),
        (MdRun::Band, Some(b)) => Some((lines[b.clone()].join("\n"), b.start)),
        (MdRun::After, Some(b)) => Some((lines[b.end..].join("\n"), b.end)),
        _ => None,
    }
}

/// The comment chip's payload for `selection` over `run` of the rendered
/// `path` (docs/90 10.1): the words as drawn, and the source lines of the
/// blocks they sit in. `Err` on an empty selection.
pub(crate) fn md_selection_quote(path: &str, text: &str, band: Option<&std::ops::Range<u32>>, run: MdRun, selection: &aui::transcript::MessageSelection) -> Result<LineQuote, String> {
    let (source, first_line) = md_run_source(text, band, run).ok_or("that part of the preview is not drawn")?;
    let words = aui::transcript::document_selected_text(&source, selection).filter(|w| !w.trim().is_empty()).ok_or("the selection is empty")?;
    let (first, last) = aui::transcript::document_source_lines(&source, selection).ok_or("the selection is past the file's end")?;
    let (first, last) = ((first + first_line) as u32, (last + first_line) as u32);
    Ok(LineQuote {
        text: words.trim().to_owned(),
        lang: String::new(),
        lines: (last - first + 1) as usize,
        location: QuoteLocation { path: path.to_string(), first, last, side: QuoteSide::File },
    })
}

impl LineSelectUi {
    /// The held range when it is over `target`.
    pub(crate) fn range_for(&self, target: &LineTarget) -> Option<Range<usize>> {
        self.held.as_ref().filter(|(t, _)| t == target).map(|(_, r)| r.clone())
    }

    /// Whether a comment is being written on lines of `target`.
    pub(crate) fn comments_on(&self, target: &LineTarget) -> bool {
        self.note.is_some() && self.range_for(target).is_some()
    }
}

/// Lines ready for the composer: the quote's text, its fence language,
/// how many lines, and where they came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LineQuote {
    pub text: String,
    pub lang: String,
    pub lines: usize,
    pub location: QuoteLocation,
}

/// A preview's `range` (0-based file lines, end exclusive) of `code` as a
/// quote: the lines as written, in the preview's highlighting language.
pub(crate) fn preview_quote(path: &str, language: &str, code: &str, range: &Range<usize>) -> Option<LineQuote> {
    let lines: Vec<String> = code.lines().map(str::to_string).collect();
    let r = aui::workbench::clamp_lines(range, lines.len())?;
    let text = selected_lines(&lines, &r)?;
    Some(LineQuote {
        text,
        lang: language.to_string(),
        lines: r.len(),
        location: QuoteLocation { path: path.to_string(), first: r.start as u32 + 1, last: r.end as u32, side: QuoteSide::File },
    })
}

/// A diff's `range` (over `aui::workbench::diff_rows`, with the opened
/// gaps `gaps`) as a `diff` quote.
pub(crate) fn diff_line_quote(path: &str, diff: &Diff, gaps: &[(usize, Arc<Vec<String>>)], range: &Range<usize>) -> Option<LineQuote> {
    let rows = diff_rows(diff, gaps);
    let q = diff_quote(&rows, range)?;
    let side = match q.side {
        DiffSide::New => QuoteSide::DiffNew,
        DiffSide::Old => QuoteSide::DiffOld,
    };
    Some(LineQuote { text: q.text, lang: "diff".into(), lines: q.lines, location: QuoteLocation { path: path.to_string(), first: q.first, last: q.last, side } })
}

/// The opened gaps of `path`'s diff, as the diff body draws them.
pub(crate) fn open_gaps(cache: &crate::right::RightCache, path: &str, diff: &Diff) -> Vec<(usize, Arc<Vec<String>>)> {
    (0..diff.hunks.len()).filter_map(|i| cache.gap_lines.get(&(path.to_string(), i)).map(|lines| (i, lines.clone()))).collect()
}

impl crate::right::RightCache {
    /// The held selection as a quote, words or lines, read from what the pane
    /// shows now.
    pub(crate) fn held_quote(&self) -> Result<LineQuote, String> {
        if self.line_select.md.held.is_some() {
            self.held_md_quote()
        } else {
            self.held_line_quote()
        }
    }

    fn held_line_quote(&self) -> Result<LineQuote, String> {
        let (target, range) = self.line_select.held.clone().ok_or("no lines are selected")?;
        match target {
            LineTarget::Preview { root, path } => {
                let preview = self.preview_for(&root).filter(|p| p.path == path).ok_or("the preview of those lines is closed")?;
                let crate::right::PreviewContent::Text { language, code } = &preview.content else {
                    return Err("the preview shows no text".into());
                };
                preview_quote(&path, language, code, &range).ok_or_else(|| "the selected lines are past the file's end".into())
            }
            LineTarget::Diff { root, path } => {
                if !self.changes_expanded_for(&root).contains(&path) {
                    return Err("that diff is closed".into());
                }
                let diff = self.drawn_diff(&path).ok_or("that diff is not loaded")?;
                let gaps = open_gaps(self, &path, &diff);
                diff_line_quote(&path, &diff, &gaps, &range).ok_or_else(|| "the selected lines are past the diff's end".into())
            }
        }
    }

    fn held_md_quote(&self) -> Result<LineQuote, String> {
        let (target, run, span) = self.line_select.md.held.clone().ok_or("no words are selected")?;
        let LineTarget::Preview { root, path } = target else {
            return Err("a rendered selection is over a preview".into());
        };
        let preview = self.preview_for(&root).filter(|p| p.path == path).ok_or("the preview of those words is closed")?;
        let crate::right::PreviewContent::Markdown { text } = &preview.content else {
            return Err("the preview is not rendered".into());
        };
        md_selection_quote(&path, text, preview.highlight.as_ref(), run, &span)
    }
}

impl RightPane {
    /// A press or drag over a view's lines: hold the new range, take the
    /// keyboard (so Esc clears it).
    pub(crate) fn select_lines(&mut self, target: LineTarget, range: Range<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let focus = match &target {
            LineTarget::Diff { .. } => self.cache.line_select.focus.clone().unwrap_or_else(|| self.focus.clone()),
            LineTarget::Preview { .. } => self.focus.clone(),
        };
        self.hold_lines(Some((target, range)), cx);
        window.focus(&focus, cx);
    }

    /// Whether quoted lines have somewhere to go: a session is open (its
    /// composer) and no provider switch is pending.
    pub(crate) fn can_quote(&self) -> bool {
        self.facts.session.is_some() && !self.facts.pending_neutral
    }

    /// Drop the held selection; whether there was one.
    pub(crate) fn clear_line_selection(&mut self, cx: &mut Context<Self>) -> bool {
        self.hold_lines(None, cx)
    }

    /// The one writer of what the pane holds selected — the lines, the
    /// rendered preview's words and the comment over them (docs/90 10.1):
    /// `change` edits [`LineSelectUi`] and answers whether what is drawn
    /// changed; the pane redraws once when it did. Whether it changed. A
    /// diff held still under a comment is read again once the comment is gone
    /// (docs/90 10.9).
    fn change_selection(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut LineSelectUi) -> bool) -> bool {
        let commented = self.cache.line_select.note.is_some();
        let changed = change(&mut self.cache.line_select);
        if changed {
            cx.notify();
        }
        if commented && self.cache.line_select.note.is_none() {
            if let Some((root, _)) = self.facts.project.clone() {
                self.reload_open_diffs(&root, cx);
            }
        }
        changed
    }

    /// Set the held line selection, redrawing when it changed; whether it
    /// changed. Other lines, or none, close a comment being written.
    pub(crate) fn hold_lines(&mut self, held: Option<(LineTarget, Range<usize>)>, cx: &mut Context<Self>) -> bool {
        self.change_selection(cx, |select| {
            if select.held == held {
                return false;
            }
            select.held = held;
            select.note = None;
            true
        })
    }

    /// Open (`Some`) or close the comment's field over the held selection.
    fn set_note(&mut self, note: Option<gpui::Entity<TextareaState>>, cx: &mut Context<Self>) {
        self.change_selection(cx, |select| std::mem::replace(&mut select.note, note.clone()) != note);
    }

    /// Set the rendered preview's held words (docs/90 10.1), redrawing when
    /// they changed; whether they did. A comment on the words before them
    /// closes.
    pub(crate) fn hold_md(&mut self, held: Option<(LineTarget, MdRun, aui::transcript::MessageSelection)>, cx: &mut Context<Self>) -> bool {
        self.change_selection(cx, |select| {
            if select.md.held == held {
                return false;
            }
            select.md.held = held;
            select.note = None;
            true
        })
    }

    /// The selection's Quote (`note` none) or its saved Comment: the words or
    /// lines, with the file and lines they came from, go to the open
    /// session's composer (which takes the keyboard), and the selection
    /// clears.
    pub(crate) fn quote_held(&mut self, note: Option<String>, cx: &mut Context<Self>) -> Result<(), String> {
        if !self.can_quote() {
            return Err("no session is open to quote into".into());
        }
        let quote = self.cache.held_quote()?;
        let note = note.map(|n| n.trim().to_owned()).filter(|n| !n.is_empty());
        self.clear_md_selection(cx);
        self.clear_line_selection(cx);
        cx.emit(RightPaneEvent::Quote { text: quote.text, lang: quote.lang, lines: quote.lines, location: Some(quote.location), note });
        Ok(())
    }

    /// One span event from `run` of the rendered preview of `target`
    /// (docs/90 10.1): folded through the pane's span session into the
    /// held selection. A changed selection closes a comment being written.
    pub(crate) fn md_span_event(&mut self, target: LineTarget, run: MdRun, event: aui::transcript::SpanEvent, window: &mut Window, cx: &mut Context<Self>) {
        use aui::transcript::SpanEvent;
        let md = &mut self.cache.line_select.md;
        match &event {
            SpanEvent::Press { .. } => md.pressed = Some(run),
            SpanEvent::Pick { .. } => md.pressed = Some(run),
            _ if md.pressed != Some(run) => return,
            _ => {}
        }
        let held = md.held.as_ref().filter(|(t, r, _)| *t == target && *r == run).map(|(_, _, s)| s.clone());
        let next = md.session.apply(held, &event).map(|span| (target, run, span));
        if next != md.held {
            self.hold_md(next, cx);
        }
        if self.cache.line_select.md.held.is_some() {
            // Esc clears it from here.
            window.focus(&self.focus.clone(), cx);
        }
    }

    /// Drop the rendered preview's selection and any comment on it;
    /// whether there was one.
    pub(crate) fn clear_md_selection(&mut self, cx: &mut Context<Self>) -> bool {
        self.cache.line_select.md.session = Default::default();
        self.hold_md(None, cx)
    }

    /// The bar's Comment: a field for the note opens over the selection.
    pub(crate) fn open_comment(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.cache.held_quote().is_err() {
            return;
        }
        let input = cx.new(|cx| aui::workbench::note_field(window, cx).placeholder("Comment for the agent"));
        cx.subscribe(&input, |this: &mut Self, input, event: &InputEvent, cx| {
            if let InputEvent::PressEnter { shift: false, .. } = event {
                this.save_comment(&input, cx);
            }
        })
        .detach();
        let focus = gpui::Focusable::focus_handle(input.read(cx), cx);
        self.set_note(Some(input), cx);
        window.focus(&focus, cx);
    }

    fn save_comment(&mut self, input: &gpui::Entity<TextareaState>, cx: &mut Context<Self>) {
        let note = input.read(cx).value().to_string();
        if let Err(reason) = self.quote_held(Some(note), cx) {
            crate::baaz_log!("comment: nothing added ({reason})");
        }
    }

    #[cfg(feature = "probe")]
    /// `md-comment:<note>`: the bar's Comment over the held words or lines,
    /// saved with `note`.
    pub(crate) fn step_md_comment(&mut self, rest: &str, cx: &mut Context<Self>) -> crate::steps::StepResult {
        if rest.trim().is_empty() {
            return Err("the comment is empty".into());
        }
        self.quote_held(Some(rest.trim().to_owned()), cx)
    }

    #[cfg(feature = "probe")]
    /// `select-md:<path>:<words>`: hold a selection over the first place
    /// `<words>` are drawn in the open rendered preview of `path`, as a drag
    /// across them would. Fails, holding nothing, when no rendered preview
    /// of `path` is open or the words are not drawn in one cell of it.
    pub(crate) fn step_select_md(&mut self, rest: &str, cx: &mut Context<Self>) -> crate::steps::StepResult {
        let (path, words) = rest.trim().split_once(':').ok_or("expected <path>:<words>")?;
        if words.trim().is_empty() {
            return Err("the selection is empty".into());
        }
        let (root, _) = self.facts.project.clone().ok_or("no project for the right pane")?;
        let preview = self.cache.preview_for(&root).filter(|p| p.path == path).ok_or_else(|| format!("no preview of `{path}` is open"))?;
        let crate::right::PreviewContent::Markdown { text } = &preview.content else {
            return Err(format!("the preview of `{path}` is not rendered (yet)"));
        };
        let runs: &[MdRun] = if preview.highlight.as_ref().and_then(|b| crate::right::markdown_block(text, b.start)).is_some() { &[MdRun::Before, MdRun::Band, MdRun::After] } else { &[MdRun::Whole] };
        for run in runs {
            let Some((source, _)) = md_run_source(text, preview.highlight.as_ref(), *run) else { continue };
            if let Some(span) = aui::transcript::document_find_selection(&source, words) {
                self.hold_md(Some((LineTarget::Preview { root: root.clone(), path: path.to_string() }, *run, span)), cx);
                return Ok(());
            }
        }
        Err(format!("`{words}` is not drawn in one block of `{path}`"))
    }

    #[cfg(feature = "probe")]
    /// `select-lines:<path>:<a>-<b>` (and `…:old:<a>-<b>`): hold a line
    /// selection over the open preview of `path` (file lines `a..=b`) or,
    /// on Changes, over `path`'s open diff (the rows numbered `a..=b` on
    /// the new side, or on the old side with `old:`). Fails, holding
    /// nothing, when that view is not open or loaded or no line matches.
    pub(crate) fn step_select_lines(&mut self, rest: &str, cx: &mut Context<Self>) -> crate::steps::StepResult {
        let (head, span) = rest.trim().rsplit_once(':').ok_or("expected <path>:<a>-<b>")?;
        let (path, old) = match head.strip_suffix(":old") {
            Some(path) => (path, true),
            None => (head, false),
        };
        let (a, b) = span.split_once('-').ok_or("expected <a>-<b>")?;
        let (a, b): (u32, u32) = (a.trim().parse().map_err(|_| format!("`{a}` is not a line"))?, b.trim().parse().map_err(|_| format!("`{b}` is not a line"))?);
        if a == 0 || b < a {
            return Err(format!("`{a}-{b}` is not a line range"));
        }
        let (root, _) = self.facts.project.clone().ok_or("no project for the right pane")?;
        let kind = crate::layout::right_kind(crate::layout::Layout::get(cx));
        let (target, range) = match kind {
            crate::layout::RightKind::Files => {
                let preview = self.cache.preview_for(&root).filter(|p| p.path == path).ok_or_else(|| format!("no preview of `{path}` is open"))?;
                let crate::right::PreviewContent::Text { code, .. } = &preview.content else {
                    return Err(format!("the preview of `{path}` shows no text (yet)"));
                };
                if old {
                    return Err("a preview has no old side".into());
                }
                let total = code.lines().count() as u32;
                if b > total {
                    return Err(format!("`{path}` has {total} lines"));
                }
                (LineTarget::Preview { root, path: path.to_string() }, (a as usize - 1)..b as usize)
            }
            crate::layout::RightKind::Changes => {
                if !self.cache.changes_expanded_for(&root).contains(path) {
                    return Err(format!("the diff of `{path}` is not open"));
                }
                let diff = self.cache.drawn_diff(path).ok_or_else(|| format!("the diff of `{path}` is not loaded"))?;
                let rows = diff_rows(&diff, &open_gaps(&self.cache, path, &diff));
                let side = |l: &aui::protocol::DiffLine| if old { l.old_no.filter(|_| l.kind == aui::protocol::DiffKind::Del) } else { l.new_no };
                let hits: Vec<usize> = rows.iter().enumerate().filter(|(_, l)| side(l).is_some_and(|n| (a..=b).contains(&n))).map(|(i, _)| i).collect();
                let (Some(first), Some(last)) = (hits.first(), hits.last()) else {
                    return Err(format!("no line {a}-{b} in the diff of `{path}`"));
                };
                (LineTarget::Diff { root, path: path.to_string() }, *first..*last + 1)
            }
            other => return Err(format!("the pane shows {other:?}, not Changes or Files")),
        };
        self.hold_lines(Some((target, range)), cx);
        Ok(())
    }
}

/// The selection bar over a screen's body when the held selection is over
/// `target`, the screen draws that view (`shown`) and a session can take
/// the quote; the body must be `relative` and record its bounds in
/// `LineSelectUi::body`.
pub(crate) fn screen_bar(cache: &crate::right::RightCache, target: &LineTarget, shown: bool, window: &mut Window, cx: &mut Context<RightPane>) -> Option<AnyElement> {
    let ui = &cache.line_select;
    let present = shown && ui.can_quote && ui.range_for(target).is_some();
    let (quote, comment) = bar_actions(cx);
    let note = note_box(cache, present, cx);
    let id = match target {
        LineTarget::Diff { .. } => "right-changes-quote-bar",
        LineTarget::Preview { .. } => "right-file-quote-bar",
    };
    aui::workbench::line_selection_bar(id, present, &ui.geometry, ui.body.get(), quote, Some(comment), note, window, cx)
}

type BarAction = Box<dyn Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App)>;

/// Quote and Comment, as every selection bar of the pane does them.
fn bar_actions(cx: &mut Context<RightPane>) -> (BarAction, BarAction) {
    let quote = cx.listener(|this: &mut RightPane, _: &gpui::ClickEvent, _, cx| {
        if let Err(reason) = this.quote_held(None, cx) {
            crate::baaz_log!("quote: nothing quoted ({reason})");
        }
    });
    (Box::new(quote), Box::new(cx.listener(|this: &mut RightPane, _: &gpui::ClickEvent, window, cx| this.open_comment(window, cx))))
}

/// The box the comment is written in (the Page note's popover, docs/43),
/// while it is open over a selection on screen: Save, or ⏎, adds the comment
/// to the composer.
fn note_box(cache: &crate::right::RightCache, present: bool, cx: &mut Context<RightPane>) -> Option<AnyElement> {
    let input = cache.line_select.note.clone().filter(|_| present)?;
    let label = cache.held_quote().map(|quote| quote.location.label()).unwrap_or_default();
    let weak = cx.weak_entity();
    Some(
        aui::workbench::note_popover("right-selection-note", label, "")
            .input(input.clone())
            .on_action(move |action, _, cx| {
                let _ = weak.update(cx, |this: &mut RightPane, cx| match action {
                    aui::workbench::NoteAction::Save => this.save_comment(&input, cx),
                    aui::workbench::NoteAction::Cancel => this.set_note(None, cx),
                });
            })
            .into_any_element(),
    )
}

/// The rendered preview's selection bar (docs/90 10.1): Quote and Comment
/// over the preview's foot while words are held there and a session can take
/// them, the note box above them while it is open.
pub(crate) fn words_bar(cache: &crate::right::RightCache, target: &LineTarget, window: &mut Window, cx: &mut Context<RightPane>) -> Option<AnyElement> {
    let ui = &cache.line_select;
    let present = ui.can_quote && ui.md.held.as_ref().is_some_and(|(t, _, _)| t == target);
    let (quote, comment) = bar_actions(cx);
    let note = note_box(cache, present, cx);
    let bar = aui::transcript::selection_bar("right-file-md-bar", present, quote, Some(comment), window, cx);
    if bar.is_none() && note.is_none() {
        return None;
    }
    Some(
        gpui_kit::base::v_flex()
            .absolute()
            .right(px(12.0))
            .bottom(px(12.0))
            .items_end()
            .gap(px(8.0))
            // A press on the bar or the note is not a press on the page.
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .children(note)
            .children(bar)
            .into_any_element(),
    )
}

/// The target of `path`'s diff in `root`.
pub(crate) fn diff_target(root: &Path, path: &str) -> LineTarget {
    LineTarget::Diff { root: root.to_path_buf(), path: path.to_string() }
}

#[cfg(feature = "probe")]
#[cfg(test)]
mod tests {
    use super::*;
    use aui::protocol::{DiffKind, DiffLine, Hunk};

    fn diff() -> Diff {
        let l = |kind, old, new, text: &str| DiffLine { kind, old_no: old, new_no: new, text: text.into() };
        Diff {
            path: "src/a.rs".into(),
            hunks: vec![Hunk {
                header: "@@ -38,6 +38,5 @@".into(),
                lines: vec![
                    l(DiffKind::Context, Some(38), Some(38), "fn a() {"),
                    l(DiffKind::Del, Some(39), None, "    one();"),
                    l(DiffKind::Del, Some(40), None, "    two();"),
                    l(DiffKind::Add, None, Some(39), "    both();"),
                    l(DiffKind::Context, Some(41), Some(40), "}"),
                ],
            }],
            added: 1,
            removed: 2,
        }
    }

    /// (a) A diff selection is a `diff` quote: markers kept, numbered on
    /// the new side.
    #[test]
    fn a_diff_selection_quotes_with_markers_and_new_side_lines() {
        let q = diff_line_quote("src/a.rs", &diff(), &[], &(0..4)).unwrap();
        assert_eq!(q.text, " fn a() {\n-    one();\n-    two();\n+    both();");
        assert_eq!((q.lang.as_str(), q.lines), ("diff", 4));
        assert_eq!(q.location, QuoteLocation { path: "src/a.rs".into(), first: 38, last: 39, side: QuoteSide::DiffNew });
        assert_eq!(q.location.label(), "src/a.rs:38–39");
    }

    /// (a) Removed lines alone are numbered on the old side, and say so.
    #[test]
    fn removed_lines_alone_quote_on_the_old_side() {
        let q = diff_line_quote("src/a.rs", &diff(), &[], &(1..3)).unwrap();
        assert_eq!(q.text, "-    one();\n-    two();");
        assert_eq!(q.location, QuoteLocation { path: "src/a.rs".into(), first: 39, last: 40, side: QuoteSide::DiffOld });
        assert_eq!(q.location.label(), "src/a.rs:39–40 (removed)");
    }

    /// (b) A preview selection quotes the lines as written, in the
    /// preview's language, 1-based.
    #[test]
    fn a_preview_selection_quotes_the_lines_as_written() {
        let code = "fn main() {\n\tlet x = 1;\n    run(x);\n}\n";
        let q = preview_quote("src/main.rs", "rust", code, &(1..3)).unwrap();
        assert_eq!(q.text, "\tlet x = 1;\n    run(x);");
        assert_eq!((q.lang.as_str(), q.lines), ("rust", 2));
        assert_eq!(q.location, QuoteLocation { path: "src/main.rs".into(), first: 2, last: 3, side: QuoteSide::File });
        assert_eq!(q.location.label(), "src/main.rs:2–3");
        // One line reads as one number; past the end quotes nothing.
        assert_eq!(preview_quote("src/main.rs", "rust", code, &(3..4)).unwrap().location.label(), "src/main.rs:4");
        assert_eq!(preview_quote("src/main.rs", "rust", code, &(9..12)), None);
    }
}
