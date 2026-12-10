//! D6's Page screen in Baaz (docs/43 §2.7): the session's one page under its
//! 44 px nav row (the pane's title bar, ending in the pane's controls); "No page yet" with an address field before the agent (or
//! the person) opens one; Baaz's own "This page couldn’t load" over a failed
//! or crashed page. The pill and the notes panel float over the native page
//! in their own window (`overlay.rs`, `OverlayKind::PageFloat`).

use aui::workbench::{address_field_frame, no_page_state, page_error_state, state_block, RecentRow};
use aui_webview::WebviewState;
use aui_icons::IconName;
use aui_tokens::ActiveAui;
use gpui::{div, prelude::*, px, AnyElement, Context, Entity, IntoElement, SharedString, Window};
use gpui_kit::base::input::{Input, InputEvent, InputState};

use crate::app::Harness;
use crate::right_pane::RightPane;
use crate::right::BrowserPane;

/// A page with nothing in it yet.
pub(crate) fn is_blank(url: &str) -> bool {
    matches!(url.trim(), "" | "about:blank")
}

/// What the engine's error means, as the error page says it after the host.
pub(crate) fn load_failure_words(reason: &str) -> String {
    let code = reason.trim().trim_start_matches("net::");
    match code {
        "ERR_CONNECTION_REFUSED" => "refused the connection.".into(),
        "ERR_NAME_NOT_RESOLVED" => "could not be found.".into(),
        "ERR_INTERNET_DISCONNECTED" => "is out of reach: this Mac is offline.".into(),
        "ERR_CONNECTION_TIMED_OUT" | "ERR_TIMED_OUT" => "took too long to answer.".into(),
        "ERR_CONNECTION_RESET" | "ERR_CONNECTION_CLOSED" | "ERR_EMPTY_RESPONSE" => "closed the connection.".into(),
        "ERR_CERT_AUTHORITY_INVALID" | "ERR_CERT_COMMON_NAME_INVALID" | "ERR_CERT_DATE_INVALID" => "has a certificate Baaz does not trust.".into(),
        other => format!("did not load ({other})."),
    }
}

/// The host part of an address, for the error page.
fn host_of(url: &str) -> String {
    aui::workbench::split_url(url).0.to_string()
}

impl RightPane {
    /// The no-page address field: made once, Enter opens what was typed (an
    /// address, or a search with the person's engine) as the session's page.
    pub(crate) fn ensure_page_address(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<InputState> {
        if let Some(input) = &self.cache.page_address {
            return input.clone();
        }
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Search or enter an address"));
        cx.subscribe(&input, |_: &mut Self, input, event: &InputEvent, cx| {
            if let InputEvent::PressEnter { .. } = event {
                let text = input.read(cx).value().to_string();
                let Some(url) = crate::browser::toolbar::typed_url(&text, cx) else { return };
                cx.emit(crate::right_pane::RightPaneEvent::OpenUrl(url));
            }
        })
        .detach();
        self.cache.page_address = Some(input.clone());
        input
    }

    /// Open or close the Page row's Recent pages menu.
    pub(crate) fn set_page_menu(&mut self, open: bool, cx: &mut Context<Self>) {
        if self.page_menu_open(cx) != open {
            let owner = cx.entity_id();
            self.overlays.update(cx, |o, cx| {
                if open {
                    o.push(crate::overlay_stack::Entry::new(crate::overlay_stack::Layer::PageMenu).owner(owner), cx);
                } else {
                    o.close(crate::overlay_stack::LayerKind::PageMenu, cx);
                }
            });
        }
    }

    /// A Recent pages row: one of the session's other pages shows on the
    /// Page; an address of this page's own goes there. The menu closes.
    pub(crate) fn open_recent_page(&mut self, index: usize, cx: &mut Context<Self>) {
        self.set_page_menu(false, cx);
        if let Some(other) = self.facts.other_pages.get(index) {
            cx.emit(crate::right_pane::RightPaneEvent::ShowPage(other.tab));
            return;
        }
        let index = index - self.facts.other_pages.len();
        let Some(state) = self.facts.page.clone() else { return };
        let url = state.read(cx).recent_pages().get(index).map(|p| p.url.to_string());
        if let Some(url) = url {
            state.update(cx, |s, _| s.navigate(&url));
        }
    }

    /// A Recent pages row's ✕: the address leaves the
    /// list and the menu stays open for the next; the address on screen
    /// closes the page instead ([`Self::close_page`]).
    pub(crate) fn remove_recent_page(&mut self, index: usize, cx: &mut Context<Self>) {
        // Another of the session's pages: its ✕ closes that page.
        if let Some(other) = self.facts.other_pages.get(index) {
            cx.emit(crate::right_pane::RightPaneEvent::ClosePageTab(other.tab));
            return;
        }
        let index = index - self.facts.other_pages.len();
        let Some(state) = self.facts.page.clone() else { return };
        let Some(url) = state.read(cx).recent_pages().get(index).map(|p| p.url.to_string()) else { return };
        if url == state.read(cx).url().as_ref() {
            self.close_page(cx);
            return;
        }
        // The page's own notify redraws whatever draws the menu.
        state.update(cx, |s, cx| {
            if s.forget_recent(&url) {
                cx.notify();
            }
        });
    }

    /// The menu's "Close page": the menu closes and the window closes the
    /// session's page (its tab), leaving "No page yet".
    pub(crate) fn close_page(&mut self, cx: &mut Context<Self>) {
        self.set_page_menu(false, cx);
        cx.emit(crate::right_pane::RightPaneEvent::ClosePage);
    }

}

impl Harness {
    /// The open session's pages other than the one on the Page (A-017):
    /// its own non-blank tabs, strip order. Empty outside Sessions' Page.
    pub(crate) fn other_pages(&self, cx: &gpui::App) -> Vec<OtherPage> {
        let browser = self.browser.read(cx);
        if !browser.tabs_loaded {
            return Vec::new();
        }
        let owner = self.shown_tab_owner(cx);
        if !matches!(owner, crate::browser::Owner::Session(_)) {
            return Vec::new();
        }
        let shown = self.pane_tab(cx);
        browser
            .tabs
            .tabs_of(&owner)
            .into_iter()
            .filter(|tab| Some(tab.id) != shown && !crate::browser::tabs::is_blank_url(&tab.url))
            .map(|tab| OtherPage { tab: tab.id, url: tab.url.clone(), title: tab.title.clone() })
            .collect()
    }

    /// Show the session's page `tab` on the Page: it becomes the session's
    /// active tab, which is what the Page draws.
    pub(crate) fn show_session_page(&mut self, tab: crate::browser::TabId, cx: &mut Context<Self>) {
        self.browser.update(cx, |browser, cx| {
            browser.tabs.activate(tab);
            browser.tabs_changed(cx);
        });
        self.select_right(crate::layout::RightKind::Browser, cx);
    }

    /// Whether the Page screen draws its own state over the session's live
    /// page (no page yet, couldn't load, crashed, a pushed view) — the
    /// native view hides under it. Asked of the page as it stands now, for
    /// the Page float's window, which can draw before the main window has
    /// pushed this frame's facts to the pane.
    pub(crate) fn pane_page_covered(&self, cx: &gpui::App) -> bool {
        self.existing_browser(cx).is_some_and(|state| self.right_pane.read(cx).page_covered(state.read(cx)))
    }
}

/// Whether the Page screen draws over the page, so the native view hides:
/// no page yet, couldn't load, crashed, a full output / image pushed on the
/// Page screen (the page drew over the output view), or a
/// pin's note open — the note is typed in this window, over the page's
/// fresh picture (a note drawn in its own window over the
/// live page showed a caret but took no keys).
pub(crate) fn page_covered(state: &WebviewState, cache: &crate::right::RightCache) -> bool {
    let page_screen = crate::right::screen_index(crate::layout::RightKind::Browser);
    cache.pushed.contains(page_screen)
        || is_blank(&state.url())
        || state.load_failed().is_some()
        || state.crashed().is_some()
        || state.open_note().is_some()
}

/// Another page the session owns: a tab of its own that is not the one on
/// the Page.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct OtherPage {
    pub tab: crate::browser::TabId,
    pub url: String,
    pub title: String,
}

/// The Recent pages rows: the session's other pages first (A-017, so the
/// menu reaches every page "N pages" counts), then `state`'s own
/// addresses, newest first, the page on screen checked. A row's index
/// counts across both ([`RightPane::open_recent_page`]).
pub(crate) fn recent_rows(state: &WebviewState, others: &[OtherPage]) -> Vec<RecentRow> {
    let current = state.url();
    others
        .iter()
        .map(|other| RecentRow::new(&other.url, &other.title, false))
        .chain(state.recent_pages().iter().map(|p| RecentRow::new(&p.url, &p.title, p.url == current)))
        .collect()
}

/// Whether the Page reads "Opening the page": its address is still blank
/// while it loads, and its tab was asked for an address. A blank tab
/// nobody asked anything of shows "No page yet" at once.
pub(crate) fn page_opening(blank: bool, loading: bool, asked: bool) -> bool {
    blank && loading && asked
}

/// Whether the Page screen shows a page (not the "No page yet" state): then
/// its nav row is the screen's row, the pane's title bar.
pub(crate) fn shows_page(state: Option<&Entity<WebviewState>>, cx: &gpui::App) -> bool {
    state.is_some_and(|s| !is_blank(&s.read(cx).url()))
}

/// Where the Recent pages menu hangs, inside the screen: under the nav row
/// from the address field's left edge while a page shows, else at the
/// screen's top-left corner. The nav row ends in the pane's controls (its
/// title bar), so it narrows by their width, as the row itself does.
pub(crate) fn recent_menu_seat(merged: bool, width: f32) -> (f32, f32) {
    if merged {
        (aui::workbench::page_address_left(width - aui::workbench::PANE_CONTROLS_W), aui::workbench::RECENT_MENU_TOP)
    } else {
        (6.0, 2.0)
    }
}

/// The pane width the menu sizes itself from, so that from its seat it ends
/// 6 in from the pane's right edge (the menu is `min(320, w − 12)` wide).
/// Live 2026-10-21: hung from the address field at full width it ran past
/// the pane's edge and lost its right corner.
pub(crate) fn recent_menu_room(merged: bool, width: f32) -> f32 {
    let (left, _) = recent_menu_seat(merged, width);
    width - left + 6.0
}

/// The menu drawn inside the window, for a page that is not a native view
/// (the scripted page captures and tests run); a native page gets it in its
/// overlay window ([`crate::overlay`]), since it draws above gpui.
#[allow(clippy::too_many_arguments)]
pub(crate) fn page_menu_in_window(open: bool, state: Option<&Entity<WebviewState>>, offers: aui::workbench::PageNavExtras, others: &[OtherPage], cache: &crate::right::RightCache, width: f32, merged: bool, cx: &mut Context<RightPane>) -> Option<AnyElement> {
    let state = state?;
    // In the window unless a live native page is showing (that one gets the
    // overlay window): a covered page — its error page, say — hides it.
    let native_showing = state.read(cx).is_native() && !page_covered(state.read(cx), cache);
    if !open || native_showing {
        return None;
    }
    let tools = menu_tools(state, offers, merged, width, cx.weak_entity(), cx);
    let menu = recent_menu(&recent_rows(state.read(cx), others), recent_menu_room(merged, width), cx.weak_entity(), tools);
    let close = cx.listener(|this: &mut RightPane, _: &gpui::MouseDownEvent, _, cx| this.set_page_menu(false, cx));
    let (left, top) = recent_menu_seat(merged, width);
    Some(div().absolute().left(px(left)).top(px(top)).on_mouse_down_out(close).child(menu).into_any_element())
}

/// What the page menu carries above Recent pages: under
/// the compact width the nav row's Annotate, Screenshot, Send page and Keep
/// this tab stand here behind its `⋯` (under the narrow width Open in
/// Browse too); a row runs the same action its button would, through the
/// page. `None` when the row has room for them.
pub(crate) fn menu_tools(state: &Entity<WebviewState>, offers: aui::workbench::PageNavExtras, merged: bool, width: f32, pane: gpui::WeakEntity<RightPane>, cx: &gpui::App) -> Option<aui::workbench::PageMenuTools> {
    let row = width - aui::workbench::PANE_CONTROLS_W;
    if !merged || !aui::workbench::page_nav_compact(row) {
        return None;
    }
    let page = state.clone();
    Some(aui::workbench::PageMenuTools {
        annotating: state.read(cx).annotating(),
        extras: offers,
        // Under the narrow width the `⋯` took Open in Browse's seat.
        open_in_browse: aui::workbench::page_nav_narrow(row),
        on_action: std::rc::Rc::new(move |action, window, cx| {
            let _ = pane.update(cx, |this, cx| this.set_page_menu(false, cx));
            let intent = page.update(cx, |page, cx| page.nav_action(action, window, cx));
            if let Some(intent) = intent {
                let _ = pane.update(cx, |_, cx| cx.emit(crate::right_pane::RightPaneEvent::BrowserIntent(intent)));
            }
        }),
    })
}

/// The menu itself, its rows wired to the session's page through the pane
/// (in the main window or the Page float's own): a row opens its address,
/// its ✕ takes it off the list, "Close page" closes the page; `tools` (see
/// [`menu_tools`]) lead it under the compact width.
pub(crate) fn recent_menu(rows: &[RecentRow], width: f32, pane: gpui::WeakEntity<RightPane>, tools: Option<aui::workbench::PageMenuTools>) -> AnyElement {
    let (open, remove, close) = (pane.clone(), pane.clone(), pane);
    let pick = std::rc::Rc::new(move |index: usize, _: &mut Window, cx: &mut gpui::App| {
        let _ = open.update(cx, |this, cx| this.open_recent_page(index, cx));
    });
    let forget = std::rc::Rc::new(move |index: usize, _: &mut Window, cx: &mut gpui::App| {
        let _ = remove.update(cx, |this, cx| this.remove_recent_page(index, cx));
    });
    let close_page = std::rc::Rc::new(move |_: &mut Window, cx: &mut gpui::App| {
        let _ = close.update(cx, |this, cx| this.close_page(cx));
    });
    aui::workbench::page_menu("right-page-recent", tools, rows, width, pick, forget, close_page).into_any_element()
}

/// The Page screen's body.
/// `controls`, the pane's own, end the nav row while a page shows (the row
/// is then the pane's title bar); otherwise they stay for the caller.
pub(crate) fn page_body(
    browser: BrowserPane<'_>,
    pane_open: bool,
    agent: &str,
    address: Option<Entity<InputState>>,
    menu_open: bool,
    controls: &mut Option<AnyElement>,
    cx: &mut Context<RightPane>,
) -> AnyElement {
    let Some(state) = browser.state else {
        return if pane_open {
            state_block("right-browser-loading", IconName::Globe, "Opening the page").into_any_element()
        } else {
            div().size_full().into_any_element()
        };
    };
    let p = cx.aui().colors;
    let (url, failed, crashed) = {
        let s = state.read(cx);
        (s.url().to_string(), s.load_failed(), s.crashed())
    };
    // A first address that is slow to answer is not "No page yet" — but a
    // fresh blank page (the one a closed last page leaves) starting up is
    // (A-012: it read "Opening the page" for ~8 s).
    if page_opening(is_blank(&url), state.read(cx).loading(), browser.asked) {
        return state_block("right-browser-loading", IconName::Globe, "Opening the page").into_any_element();
    }
    if is_blank(&url) {
        let field = address_field_frame(false, cx).child(match address {
            Some(input) => div().flex_1().min_w(px(0.0)).child(Input::new(&input)).into_any_element(),
            None => div().text_color(p.fg_muted).child("Search or enter an address").into_any_element(),
        });
        return no_page_state("right-page-none", field, agent).into_any_element();
    }
    let weak = cx.weak_entity();
    let has_recent = !state.read(cx).recent_pages().is_empty();
    let mut pane = aui_webview::webview_pane("right-browser", state)
        .agent(SharedString::from(agent.to_string()))
        .send_page(browser.offers.send_page)
        .keep_tab(browser.offers.keep_tab)
        .on_intent(move |intent, _window, cx| {
            let _ = weak.update(cx, |_, cx| cx.emit(crate::right_pane::RightPaneEvent::BrowserIntent(intent)));
        });
    let toggle_menu = {
        let weak = cx.weak_entity();
        move |_: &mut Window, cx: &mut gpui::App| {
            let _ = weak.update(cx, |this, cx| {
                let open = !this.page_menu_open(cx);
                this.set_page_menu(open, cx);
            });
        }
    };
    if has_recent {
        pane = pane.recent_pages(menu_open, toggle_menu.clone());
    }
    // Under the compact width the row's `⋯` opens the same menu, which then
    // leads with the tools the row had no room for (docs/90 8.6).
    pane = pane.page_menu(toggle_menu);
    if let Some(controls) = controls.take() {
        pane = pane.trailing(controls);
    }
    let pane = pane.into_any_element();
    // Couldn't load / crashed: Baaz's own page over the page area, under the
    // nav row, so another address is one field away (canvas D6StatesPage;
    //  the row went with the page).
    let error = if let Some((failed_url, reason)) = failed {
        let retry_state = state.clone();
        let retry_url = failed_url.to_string();
        Some(page_error_state("right-page-error", &host_of(&failed_url), &load_failure_words(&reason), move |_, _, cx| {
            let url = retry_url.clone();
            retry_state.update(cx, |s, _| s.navigate(&url));
        }, cx))
    } else {
        crashed.map(|reason| {
            let retry_state = state.clone();
            let retry_url = url.clone();
            page_error_state("right-page-crashed", &host_of(&url), &format!("stopped: {reason}."), move |_, _, cx| {
                let url = retry_url.clone();
                retry_state.update(cx, |s, _| s.navigate(&url));
            }, cx)
        })
    };
    match error {
        Some(error) => div()
            .relative()
            .size_full()
            .child(pane)
            .child(
                div()
                    .absolute()
                    .top(px(aui::workbench::PAGE_NAV_H))
                    .bottom(px(0.0))
                    .left(px(0.0))
                    .right(px(0.0))
                    .bg(p.surface_1)
                    .child(error),
            )
            .into_any_element(),
        None => pane,
    }
}

#[cfg(feature = "probe")]
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn load_failures_read_as_sentences() {
        assert_eq!(load_failure_words("net::ERR_CONNECTION_REFUSED"), "refused the connection.");
        assert_eq!(load_failure_words("net::ERR_SOMETHING"), "did not load (ERR_SOMETHING).");
        assert!(is_blank("about:blank") && is_blank(" ") && !is_blank("https://x"));
    }

    /// The menu hangs from the address field and still ends inside the pane.
    #[test]
    fn the_recent_menu_fits_from_the_address_field() {
        for width in [280.0, 400.0, 720.0] {
            let (left, top) = recent_menu_seat(true, width);
            let menu = aui::workbench::recent_menu_width(recent_menu_room(true, width));
            assert!(left + menu <= width - 6.0 + 0.5, "width {width}: {left} + {menu}");
            assert_eq!(top, aui::workbench::RECENT_MENU_TOP);
        }
    }
}
