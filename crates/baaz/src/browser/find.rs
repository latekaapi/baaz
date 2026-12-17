//! Find in page (task 4.5 split of `browser/mod.rs`): the find strip's one
//! input, kept per tab, and its steps.

use super::*;
use crate::layout::LayoutGlobal as _;

impl Harness {

    pub(crate) fn find_next(&mut self, forward: bool, cx: &mut Context<Self>) {
        self.browser.update(cx, |browser, cx| browser.find_next(forward, cx));
    }

    /// Open the find strip on the shown tab (B2a-H5): ⌘F in Browse with a
    /// page shown, or the ⋯ menu's "Find in page". Focuses the input
    /// prefilled with the tab's kept query; a stored query re-searches.
    /// Opening releases the page keyboard first, so typing lands in the
    /// find field instead of the page. A crashed page or a blank tab
    /// opens nothing.
    pub(crate) fn open_browse_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if crate::layout::Layout::get(cx).mode != crate::layout::Mode::Browse {
            return;
        }
        self.ensure_tabs_loaded(cx);
        let Some(id) = self.browser.read(cx).browse_centre_shown(cx) else { return };
        let Some(state) = self.browse_centre_page(window, cx) else { return };
        if state.read(cx).crashed().is_some() {
            return;
        }
        if matches!(state.read(cx).url().as_ref(), "" | BLANK) {
            return;
        }
        state.update(cx, |state, _| state.release_keyboard());
        let (query, match_case, research) = self.browser.update(cx, |browser, _| {
            let strip = browser.find_strips.for_tab(id);
            let research = strip.open();
            (strip.query.clone(), strip.match_case, research)
        });
        // The input's focus redraws the window (it notifies).
        self.focus_browse_find_input(&query, window, cx);
        if research {
            state.update(cx, |state, _| state.find(&query, true, match_case));
        }
    }

    pub(crate) fn close_browse_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.browser.update(cx, |browser, cx| browser.close_browse_find(cx)) {
            window.focus(&self.window_sync.focus_root, cx);
        }
    }

    /// Clear the tab's find highlight as it is left behind (a switch or a
    /// crash): the strip itself stays as it stood, so returning restores
    /// the query — only the page's highlight drops.
    /// Find follows a centre switch the occlusion pass saw
    /// ([`BrowserEvent::CentreSwitched`]): stop the left tab's highlight,
    /// point the shared input at the shown tab's query and search it again
    /// so its count and highlight come back.
    pub(crate) fn apply_find_resync(&mut self, left: Option<TabId>, shown: Option<TabId>, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(left) = left {
            self.browser.update(cx, |browser, cx| browser.stop_find_on_tab(left, cx));
        }
        if let Some(shown) = shown {
            self.sync_find_input_to_tab(shown, window, cx);
            if self.browser.read(cx).find_strips.visible(Some(shown)).is_some() {
                self.find_next(true, cx);
            }
        }
    }

    /// Point the shared find input at the tab's kept query (a tab switch):
    /// the value is set here, on the event — never during render.
    pub(super) fn sync_find_input_to_tab(&mut self, id: TabId, window: &mut Window, cx: &mut Context<Self>) {
        let (open, query) = match self.browser.read(cx).find_strips.visible(Some(id)) {
            Some((_, strip)) => (true, strip.query.clone()),
            None => return,
        };
        if open {
            if let Some(input) = self.browser.read(cx).address.browse_find.clone() {
                input.update(cx, |input, cx| {
                    input.set_value(query, window, cx);
                });
            }
        }
    }

    /// Focus the find input with `text`, creating it on first use. The
    /// subscription types live (debounced) and commits Enter to the next
    /// match; Escape never reaches here (the wrapper owns it, like the
    /// address field), and blur drops nothing — the strip closes through
    /// Done, Esc or a tab switch, never by clicking the page.
    pub(super) fn focus_browse_find_input(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let text = text.to_owned();
        match self.browser.read(cx).address.browse_find.clone() {
            Some(input) => {
                input.update(cx, |input, cx| {
                    input.set_value(text, window, cx);
                    input.select_all(window, cx);
                    input.focus(window, cx);
                });
            }
            None => {
                let input = cx.new(|cx| InputState::new(window, cx));
                input.update(cx, |input, cx| {
                    input.set_placeholder("Find in page", window, cx);
                    input.set_value(text, window, cx);
                    input.select_all(window, cx);
                    input.focus(window, cx);
                });
                let sub = cx.subscribe_in(&input, window, |this, _, event: &InputEvent, _, cx| match event {
                    InputEvent::PressEnter { .. } => this.find_next(true, cx),
                    InputEvent::Change => this.find_input_changed(cx),
                    InputEvent::Blur | InputEvent::Focus => {}
                });
                self.browser.update(cx, |browser, _| browser.address.browse_find = Some(input));
                self.browser.update(cx, |browser, _| browser.address.browse_find_sub = Some(sub));
            }
        }
        cx.notify();
    }

    /// Live search as the query types: a changed non-empty query searches
    /// 100 ms after the last keystroke; clearing the field stops nothing.
    /// The debounce is per tab: the timer fires only for the tab that
    /// armed it, so a switch never searches a stale query on the new tab.
    pub(super) fn find_input_changed(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.browser.read(cx).browse_centre_shown(cx) else { return };
        let typed = self.browser.read(cx).address.browse_find.as_ref().map(|input| input.read(cx).value().to_string());
        let Some(typed) = typed else { return };
        if !self.browser.update(cx, |browser, _| browser.find_strips.for_tab(id).set_query(&typed)) {
            return;
        }
        let generation = self.browser.update(cx, |browser, _| browser.find_strips.arm(id));
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(std::time::Duration::from_millis(chrome::FIND_DEBOUNCE_MS)).await;
            let _ = this.update(cx, |this, cx| {
                if this.browser.read(cx).find_strips.armed_current(id, generation)
                    && this.browser.read(cx).browse_centre_shown(cx) == Some(id)
                {
                    this.find_next(true, cx);
                }
            });
        })
        .detach();
    }
}

impl BrowserView {

    pub(super) fn stop_find_on_tab(&mut self, id: TabId, cx: &mut gpui::App) {
        if self.find_strips.visible(Some(id)).is_some() {
            if let Some(state) = self.pages.states.get(&id).cloned() {
                state.update(cx, |state, _| state.stop_find());
            }
        }
    }
    /// Step the find to the next (`forward`) or previous match: Enter, the
    /// ↑/↓ buttons. A no-op with no open strip or no query.
    pub(crate) fn find_next(&mut self, forward: bool, cx: &mut Context<Self>) {
        let Some(id) = self.browse_centre_shown(cx) else { return };
        let (query, match_case) = {
            let strip = self.find_strips.for_tab(id);
            if !strip.open || strip.query.is_empty() {
                return;
            }
            (strip.query.clone(), strip.match_case)
        };
        if let Some(state) = self.browse_centre_state(cx) {
            state.update(cx, |state, _| state.find(&query, forward, match_case));
        }
    }

    /// Close the find strip (Done, Esc): `stop_find` clears the highlight.
    /// Closing a closed strip is a no-op, never a second `stop_find`. The
    /// shared input lives while any tab's strip stands open, so closing
    /// one tab's strip never strands the others'.
    pub(crate) fn close_browse_find(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(id) = self.browse_centre_shown(cx) else { return false };
        let stop = self.find_strips.for_tab(id).close();
        if !self.find_strips.any_open() {
            self.address.browse_find = None;
            self.address.browse_find_sub = None;
        }
        if stop {
            if let Some(state) = self.browse_centre_state(cx) {
                state.update(cx, |state, _| state.stop_find());
            }
        }
        cx.notify();
        true
    }

    /// Flip "Match case" and re-search the kept query.
    pub(crate) fn toggle_browse_find_case(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.browse_centre_shown(cx) else { return };
        let research = self.find_strips.for_tab(id).toggle_case();
        if research {
            self.find_next(true, cx);
        }
        cx.notify();
    }

}
