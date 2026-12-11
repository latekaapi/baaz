//! Browse centre drawing. The window supplies session labels, native page
//! creation and the overlays whose inputs it coordinates.

use std::rc::Rc;

use aui::a11y_text::a11y_text_input;
use aui::data::button;
use aui::interact::{dismiss_layer, interactive, menu_panel, MENU_ROW_H, ROW_GAP};
use aui::util::{h_flex, v_flex};
use aui_icons::{icon, IconName};
use aui_tokens::{scale, ActiveAui, AuiStyled, TextRole};
use gpui::{div, prelude::*, px, AnyElement, App, Context, Pixels, Window};

use super::{BrowserView, OmniRow, PickupTarget, TabId, toolbar::PickupRow};
use crate::app::{agent_window, Harness};
use crate::layout::{self, LayoutGlobal as _};

/// The new-tab page's Field width (canvas NewTab board): 560.
const NEWTAB_FIELD_W: f32 = scale::SP_7 * 17.5;
/// The Browse chrome popovers' width (Downloads, Extensions, ⋯).
pub(crate) const BROWSE_POPOVER_W: f32 = 320.0;

pub(super) type BrowseHost = Rc<dyn Fn(BrowseIntent, &mut Window, &mut App)>;

/// Actions that need the window's session, settings or native page lifecycle.
pub(crate) enum BrowseIntent {
    ToggleMode,
    NewTab,
    NewSidebarTab,
    CloseTab,
    ReopenTab,
    SelectNth(usize, bool),
    MoveTab(i32),
    PeekToTab,
    CloseSplitHalf(TabId),
    BookmarkPage,
    ShowLibrary(super::library::Shelf),
    OpenFind,
    CopyLink,
    FocusAddress,
    FocusNewTabAddress,
    CloseFind,
    MoveOmnibox(isize),
    CompleteOmnibox,
    LeaveAddress,
    ActivateOmnibox(usize),
    PickUp(PickupTarget),
    Reload,
    RetryDownload { tab: TabId, url: String, hosted: bool },
    Page(aui_webview::WebviewIntent),
}

pub(crate) struct DownloadRow {
    tab: TabId,
    download: aui_webview::DownloadState,
    credit: Option<String>,
}

#[derive(Default)]
pub(super) struct BrowseFrame {
    field: Option<AnyElement>,
    offer: Option<AnyElement>,
    cursor: Option<AnyElement>,
    suggestions: Vec<OmniRow>,
    pickup: Vec<(PickupRow, PickupTarget)>,
    downloads: Vec<DownloadRow>,
}

impl BrowserView {
    pub(super) fn host_listener<E>(
        &self,
        intent: impl Fn(&E) -> BrowseIntent + 'static,
    ) -> impl Fn(&E, &mut Window, &mut App) + 'static {
        let host = self.host.clone();
        move |event, window, cx| host(intent(event), window, cx)
    }

    /// The address field's live input with its omnibox keys (B2a-H4), as
    /// the new-tab field draws it; the Field panel (`field_panel`) draws the
    /// same input in its own query row — only one of them renders per frame. ↑/↓ move the highlight, Tab completes,
    /// Escape restores; plain Enter commits and ⌘↵ asks, both through the
    /// input's own PressEnter (⌘↵ rides the input context's
    /// `secondary-enter` binding, so it never also fires the commit).
    fn browse_address_input(&self, _window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(input) = self.browse_address.clone() else {
            return div().into_any_element();
        };
        let host = self.host.clone();
        let keys = move |event: &gpui::KeyDownEvent, window: &mut Window, cx: &mut App| {
            let intent = match event.keystroke.key.as_str() {
                "up" => BrowseIntent::MoveOmnibox(-1),
                "down" => BrowseIntent::MoveOmnibox(1),
                "tab" => BrowseIntent::CompleteOmnibox,
                "escape" => BrowseIntent::LeaveAddress,
                _ => return,
            };
            host(intent, window, cx);
        };
        div()
            .id("hd-browse-address-keys")
            .flex_1()
            .min_w_0()
            .on_key_down(keys)
            .child(
                a11y_text_input("browse-address-field", "Address and search", &input, cx)
                    .flex_1()
                    .min_w_0(),
            )
            .into_any_element()
    }

    /// A small chrome button (B2a-H5): the library's small ghost button,
    /// named for assistive tech, with its click. Find-strip,
    /// permission-strip and popover rows share it.
    fn browse_chrome_button(
        &self,
        id: impl Into<gpui::ElementId>,
        label: &str,
        aria: &str,
        click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
        _cx: &mut Context<Self>,
    ) -> aui::data::Button {
        button(id, label.to_owned()).ghost().sm().accessibility_label(aria.to_owned()).on_click(click)
    }

    /// One ⋯/popover menu row (B2a-H5): label plus an optional shortcut
    /// hint on the menu row's height, a MenuItem named for assistive tech,
    /// painting its hover with the one model.
    fn browse_menu_row(
        &self,
        id: &'static str,
        label: &str,
        hint: Option<&str>,
        click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
        cx: &mut Context<Self>,
    ) -> aui::interact::Interactive {
        let p = cx.aui().colors;
        let metrics = cx.aui().metrics;
        let content = h_flex()
            .debug_selector(move || id.into())
            .w_full()
            .h(px(MENU_ROW_H))
            .px(metrics.item_px)
            .gap(metrics.gap)
            .child(div().flex_1().min_w_0().truncate().text_role(TextRole::Body, cx).child(label.to_owned()))
            // Shortcut hints: `t-micro` in `ink-4`.
            .children(hint.map(|hint| div().flex_none().text_role(TextRole::Micro, cx).text_color(p.ink_4).child(hint.to_owned())));
        interactive(id, content).role("menuitem").label(label.to_owned()).on_click(click)
    }

    /// A Browse chrome popover (B2a-H5): the one floating panel, its rows
    /// in a column. Absolute under the toolbar, over the page (which the
    /// covering rule obscures while it stands). Downloads, extensions and ⋯
    /// share it.
    fn browse_popover(&self, id: impl Into<gpui::ElementId>, aria: &str, hosted: bool, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        // In the overlay window (the footer's popovers, R4) it sits in flow,
        // so the window can put it right above its button; in the main
        // window it hangs from the top-right of the page.
        menu_panel(gpui::Empty, cx)
            .id(id)
            .when(!hosted, |d| d.absolute().top(px(scale::SP_2)).right(px(scale::SP_3)))
            .w(px(BROWSE_POPOVER_W))
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(ROW_GAP))
            .role(gpui::Role::Menu)
            .aria_label(aria.to_owned())
    }

    /// The find strip (B2a-H5): a row above the page — a styled query
    /// field, "3 / 12", ↑/↓, a Match case chip, Done. Only the shown
    /// tab's open strip renders, never on a crashed page; the input value
    /// is set when the strip opens or the tab switches — never here, so
    /// render mutates nothing. Esc closes (the wrapper owns it, like the
    /// address field); Enter steps through the input's own PressEnter and
    /// Shift+Enter steps back.
    fn render_browse_find(&self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        use crate::browser::chrome::find_count_text;
        let shown = self.browse_centre_shown(cx);
        let (query, match_case) = match self.find_strips.visible(shown) {
            Some((_, strip)) => (strip.query.clone(), strip.match_case),
            None => return None,
        };
        if self.browse_centre_state(cx).is_some_and(|state| state.read(cx).crashed().is_some()) {
            return None;
        }
        let input = self.browse_find.clone()?;
        let p = cx.aui().colors;
        let count = self
            .browse_centre_state(cx)
            .and_then(|state| state.read(cx).find_state())
            .filter(|found| found.query == query)
            .map(|found| (find_count_text(found.active, found.total), found.active, found.total));
        let host = self.host.clone();
        let keys = move |event: &gpui::KeyDownEvent, window: &mut Window, cx: &mut App| {
            if event.keystroke.key.as_str() == "escape" {
                host(BrowseIntent::CloseFind, window, cx);
            }
        };
        // Shift+Enter steps back in the capture phase and stops there, so
        // the input never also sees it and emits its own forward PressEnter.
        let back = cx.listener(|this: &mut Self, event: &gpui::KeyDownEvent, _window, cx| {
            if event.keystroke.key.as_str() == "enter" && event.keystroke.modifiers.shift {
                this.find_next(false, cx);
                cx.stop_propagation();
            }
        });
        let mut row = h_flex()
            .id("browse-find")
            .w_full()
            .flex_none()
            .items_center()
            .h(px(scale::H_XL))
            .px(px(scale::SP_3))
            .gap(px(scale::SP_2))
            .bg(p.surface_1)
            .border_b_1()
            .border_color(p.line)
            .role(gpui::Role::Group)
            .aria_label("Find in page")
            .capture_key_down(back)
            .on_key_down(keys)
            .child(
                aui::data::field_frame("browse-find-frame", &input, window, cx)
                    .flex_1()
                    .min_w_0()
                    .gap(px(scale::SP_2))
                    .child(icon(IconName::Search).size(px(scale::ICON_SM)).color(p.fg_muted))
                    .child(
                        a11y_text_input("browse-find-field", "Find in page", &input, cx).flex_1().min_w_0(),
                    ),
            );
        match count {
            Some((text, active, total)) => {
                row = row.child(
                    div()
                        .id("browse-find-count")
                        .flex_none()
                        .ui(TextRole::Caption, cx)
                        .text_color(p.fg_muted)
                        .role(gpui::Role::Label)
                        .aria_label(format!("{active} of {total} matches"))
                        .child(text),
                );
            }
            None => {
                row = row.child(
                    div()
                        .id("browse-find-count")
                        .flex_none()
                        .ui(TextRole::Caption, cx)
                        .text_color(p.fg_muted)
                        .role(gpui::Role::Label)
                        .aria_label("No matches yet")
                        .child("…"),
                );
            }
        }
        let prev = button("browse-find-prev", "↑")
            .ghost()
            .sm()
            .accessibility_label("Previous match")
            .on_click(cx.listener(|this: &mut Self, _: &gpui::ClickEvent, _, cx| {
                this.find_next(false, cx);
            }));
        let next = button("browse-find-next", "↓")
            .ghost()
            .sm()
            .accessibility_label("Next match")
            .on_click(cx.listener(|this: &mut Self, _: &gpui::ClickEvent, _, cx| {
                this.find_next(true, cx);
            }));
        let case = button("browse-find-case", "Match case")
            .sm()
            .accessibility_label(if match_case { "Match case on" } else { "Match case off" })
            .on_click(cx.listener(|this: &mut Self, _: &gpui::ClickEvent, _, cx| {
                this.toggle_browse_find_case(cx);
            }));
        let case = if match_case { case.primary() } else { case.ghost() };
        let done = button("browse-find-done", "Done").sm().on_click(self.host_listener(|_| BrowseIntent::CloseFind));
        row = row.child(prev).child(next).child(case).child(done);
        Some(row.into_any_element())
    }

    /// The permission strip (B2a-H5): a row above the page while the shown
    /// tab holds an unanswered ask — a site glyph, the host in bold, the
    /// ask, then Block and Always block (ghost), Allow once (secondary) and
    /// Always allow (primary). Asks with a kept answer never reach it (the
    /// page reconcile answers them), and a page dismissal drops it with no
    /// state here.
    fn render_browse_permission(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        use crate::browser::chrome::{permission_sentence, permission_want};
        let p = cx.aui().colors;
        let state = self.browse_centre_state(cx)?;
        let request = state.read(cx).permissions().first()?.clone();
        let sentence = permission_sentence(&request.origin, &request.kinds);
        let want = permission_want(&request.kinds);
        let id = request.id;
        let mut row = h_flex()
            .id("browse-permission")
            .w_full()
            .flex_none()
            .items_center()
            .h(px(scale::H_XL))
            .px(px(scale::SP_3))
            .gap(px(scale::SP_2))
            .bg(p.surface_1)
            .border_b_1()
            .border_color(p.line)
            .role(gpui::Role::Group)
            .aria_label("Permission request")
            .child(icon(IconName::Globe).size(px(scale::ICON_SM)).color(p.fg_muted))
            .child(
                div()
                    .id("browse-permission-host")
                    .flex_none()
                    .ui(TextRole::Body, cx)
                    .semibold()
                    .text_color(p.ink)
                    // The host, as the toolbar shows it (userinfo and scheme
                    // dropped) — never a spoofable raw origin string.
                    .child({
                        let (_, host, _) = crate::browser::toolbar::split_host_path(&request.origin);
                        if host.is_empty() { request.origin.clone() } else { host }
                    }),
            )
            .child(
                div()
                    .id("browse-permission-text")
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .ui(TextRole::Body, cx)
                    .text_color(p.ink)
                    .role(gpui::Role::Label)
                    .aria_label(sentence.clone())
                    .child(format!("wants to {want}")),
            );
        use crate::browser::PermissionAnswer;
        let answer = |id_str: &'static str, label: &'static str, answer: PermissionAnswer, cx: &mut Context<Self>| {
            button(id_str, label).sm().on_click(cx.listener(move |this: &mut Self, _: &gpui::ClickEvent, _, cx| {
                this.answer_shown_permission(id, answer, cx);
            }))
        };
        // This time, or for good on this site: the "always"
        // answers are kept and Settings › Browser › Site permissions lists
        // them.
        let block = answer("browse-permission-block", "Block", PermissionAnswer::Block, cx).ghost();
        let never = answer("browse-permission-always-block", "Always block", PermissionAnswer::AlwaysBlock, cx).ghost();
        let once = answer("browse-permission-once", "Allow once", PermissionAnswer::AllowOnce, cx);
        let always = answer("browse-permission-always-allow", "Always allow", PermissionAnswer::AlwaysAllow, cx).primary();
        let can_keep = self.browse_centre_shown(cx).is_some_and(|id| self.uses_browse_permissions(id));
        row = row.child(block).when(can_keep, |row| row.child(never))
            .child(once).when(can_keep, |row| row.child(always));
        Some(row.into_any_element())
    }

    /// The Baaz crashed page (B2a-H5): gpui in the page rect while the
    /// native view hides under it. The library reports no load-error
    /// event — only `Crashed` — so every Baaz error page renders from
    /// that state, with Reload navigating the tab again at its own URL.
    fn render_browse_crashed(&self, reason: String, cx: &mut Context<Self>) -> AnyElement {
        let p = cx.aui().colors;
        let reload = self.browse_chrome_button(
            "browse-crashed-reload",
            "Reload",
            "Reload page",
            self.host_listener(|_| BrowseIntent::Reload),
            cx,
        );
        // A-065: the headline in words, the signal named in the detail.
        let (headline, detail) = super::chrome::crash_words(&reason);
        v_flex()
            .size_full()
            .id("browse-crashed")
            .items_center()
            .justify_center()
            .gap(px(scale::SP_3))
            .role(gpui::Role::Group)
            .aria_label(headline)
            .child(div().ui(TextRole::Subtitle, cx).text_color(p.ink).child(headline))
            .children(detail.map(|detail| div().ui(TextRole::Caption, cx).text_color(p.fg_muted).child(detail)))
            .child(reload)
            .into_any_element()
    }

    /// The downloads popover (B2a-H5): every download's name, its
    /// size-and-ETA line (or Done/Cancelled/Failed), the session credit on
    /// agent-saved files — with Reveal in Finder on landed files, Cancel
    /// download while active, Try again on failed ones — plus All
    /// downloads for the configured folder.
    pub(crate) fn render_browse_downloads(&self, hosted: bool, downloads: &[DownloadRow], cx: &mut Context<Self>) -> Option<AnyElement> {
        self.downloads_menu(hosted, downloads, crate::system_open::open_detached, cx)
    }

    pub(crate) fn downloads_menu(
        &self,
        hosted: bool,
        downloads: &[DownloadRow],
        open: impl Fn([std::path::PathBuf; 1]) -> std::io::Result<()> + 'static,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        use super::chrome::download_line;
        if !self.overlays.read(cx).stack.is_open(crate::overlay_stack::LayerKind::Downloads) {
            return None;
        }
        let p = cx.aui().colors;
        let now = crate::browser::tabs::now_ms();
        let mut menu = self.browse_popover("browse-downloads", "Downloads", hosted, cx);
        if downloads.is_empty() {
            // R4: the button is always in the footer; an empty list says so.
            menu = menu.child(
                div().w_full().px(cx.aui().metrics.item_px).py(px(scale::SP_2)).ui(TextRole::Body, cx).text_color(p.fg_muted).child("No downloads yet."),
            );
            let folder = self.browse_menu_row(
                "browse-downloads-folder",
                "Open Downloads folder",
                None,
                cx.listener(move |this: &mut Self, _: &gpui::ClickEvent, _, cx| {
                    this.dismiss_browse_popovers(cx);
                    crate::browser::BrowserView::open_downloads_folder(layout::Layout::get(cx), &open);
                }),
                cx,
            );
            return Some(menu.child(folder).into_any_element());
        }
        for DownloadRow { tab, download, credit } in downloads {
            let tab = *tab;
            let id = download.id;
            let started = self.download_started.get(&(tab, id)).copied().unwrap_or(now);
            let elapsed = now.saturating_sub(started) / 1000;
            let line = download_line(download, elapsed);

            let detail = match credit {
                Some(credit) => format!("{line} · {credit}"),
                None => line,
            };
            let mut item = v_flex()
                .w_full()
                .flex_none()
                .gap(px(scale::SP_1))
                .px(cx.aui().metrics.item_px)
                .py(px(scale::SP_2))
                .child(
                    div()
                        .w_full()
                        .truncate()
                        .ui(TextRole::Body, cx)
                        .text_color(p.ink)
                        .child(download.file_name.clone()),
                )
                .child(
                    div()
                        .id(("browse-download-line", id))
                        .ui(TextRole::Caption, cx)
                        .text_color(p.fg_muted)
                        .role(gpui::Role::Label)
                        .aria_label(detail.clone())
                        .child(detail),
                );
            let actions: Option<AnyElement> = match download.state {
                aui_webview::DownloadStatus::Downloading => {
                    let cancel = self.browse_chrome_button(
                        ("browse-download-cancel", id),
                        "Cancel download",
                        "Cancel download",
                        cx.listener(move |this: &mut Self, _: &gpui::ClickEvent, _, cx| {
                            this.cancel_browse_download(tab, id, cx);
                        }),
                        cx,
                    );
                    Some(div().flex().flex_row().child(cancel).into_any_element())
                }
                aui_webview::DownloadStatus::Complete => {
                    let path = download.path.clone();
                    let reveal = self.browse_chrome_button(
                        ("browse-download-reveal", id),
                        "Reveal in Finder",
                        "Reveal in Finder",
                        cx.listener(move |this: &mut Self, _: &gpui::ClickEvent, _, cx| {
                            let path = path.clone();
                            this.reveal_browse_download(&path, cx);
                        }),
                        cx,
                    );
                    Some(div().flex().flex_row().child(reveal).into_any_element())
                }
                aui_webview::DownloadStatus::Failed => {
                    let url = download.url.clone();
                    let retry = self.browse_chrome_button(
                        ("browse-download-retry", id),
                        "Try again",
                        "Try again",
                        self.host_listener(move |_| BrowseIntent::RetryDownload { tab, url: url.clone(), hosted }),
                        cx,
                    );
                    Some(div().flex().flex_row().child(retry).into_any_element())
                }
                aui_webview::DownloadStatus::Cancelled => None,
            };
            if let Some(actions) = actions {
                item = item.child(actions);
            }
            menu = menu.child(item);
        }
        let all = self.browse_menu_row(
            "browse-downloads-all",
            "All downloads",
            None,
            move |_, _, cx| crate::browser::BrowserView::open_downloads_folder(layout::Layout::get(cx), &open),
            cx,
        );
        menu = menu.child(all);
        // D4: opened from the sidebar's button, the popover hangs under it
        // (window coordinates), its left edge on the button's.
        if hosted {
            return Some(menu.relative().top_0().right_0().into_any_element());
        }
        if let Some(anchor) = self.downloads_anchor {
            let at = gpui::point(anchor.left(), anchor.bottom() + px(scale::SP_2));
            return Some(gpui::deferred(gpui::anchored().position(at).child(menu.relative().top_0().right_0())).with_priority(2).into_any_element());
        }
        Some(menu.into_any_element())
    }

    /// Hands the shell's hover zones (the peek's corner) to the Browse page,
    /// so a pointer resting there over the native page still reaches the
    /// shell; none outside Browse.
    pub(crate) fn set_browse_hover_zones(&mut self, zones: Vec<gpui::Bounds<Pixels>>, cx: &mut Context<Self>) {
        let zones: Vec<[f32; 4]> = if crate::layout::Layout::get(cx).mode == layout::Mode::Browse {
            zones.iter().map(|b| [f32::from(b.origin.x), f32::from(b.origin.y), f32::from(b.size.width), f32::from(b.size.height)]).collect()
        } else {
            Vec::new()
        };
        if let Some(state) = self.browse_centre_state(cx) {
            state.update(cx, |state, _| state.set_hover_zones(zones));
        }
    }

    /// The Browse centre (B2a-H2): the current project's active person
    /// tab's page. With no person tab open the centre names itself and
    /// offers a New tab — drawing the centre never opens one.
    pub(super) fn render_browse_centre(&mut self, frame: BrowseFrame, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        // Bookmarks and History fill the centre while open;
        // the occlusion hides the native page under them.
        if self.library_open(cx) {
            if let Some(page) = self.library.clone() {
                return page.into_any_element();
            }
        }
        let mut blank_page = false;
        let body = match self.browse_centre_state(cx) {
            Some(state) => {
                // `about:blank` tabs render the Baaz new-tab page instead of
                // a white page — gpui, since about:blank is hidden by the
                // library.
                if self.centre_page_is_new_tab(&state, cx) {
                    blank_page = true;
                    self.render_browse_newtab(&frame.suggestions, frame.pickup, window, cx)
                } else if let Some(reason) =
                    state.read(cx).crashed().map(|crashed| crashed.to_string())
                {
                    // A crashed tab renders the Baaz error page in the page
                    // rect (B2a-H5) — gpui, while the covering rule hides
                    // the native view under it. Reload navigates again at
                    // the tab's own URL, which clears the crash.
                    self.render_browse_crashed(reason, cx)
                } else {
                    // Browse draws its own toolbar above, so the page fills
                    // the centre with no library nav row of its own.
                    // (Annotate and Screenshot stay reachable through the
                    // header's ⋯ menu.)
                    // The agent cursor over a page gpui draws;
                    // over a native page its own float draws it.
                    let page = aui_webview::webview_pane("browse-centre-page", &state)
                        .without_nav()
                        .on_intent({
                            let host = self.host.clone();
                            move |intent, window, cx| host(BrowseIntent::Page(intent), window, cx)
                        })
                        .into_any_element();
                    let page = match frame.cursor {
                        Some(cursor) => div().relative().size_full().child(page).child(cursor).into_any_element(),
                        None => page,
                    };
                    match self.render_split(page, cx) {
                        Ok(split) => split,
                        Err(page) => page,
                    }
                }
            }
            None => self.render_browse_empty(cx),
        };
        // The find and permission strips are rows in the chrome above the
        // page (B2a-H5): in flow, so the page rect shrinks under them —
        // never drawn over it. The omnibox dropdown and the chrome
        // popovers drop down over the page instead — painted after it, so
        // gpui draws them above the screenshot stand-in the covering rule
        // shows while they stand open.
        let find = (!blank_page).then(|| self.render_browse_find(window, cx)).flatten();
        let permission = (!blank_page).then(|| self.render_browse_permission(cx)).flatten();
        // The one-time default-browser offer stands in the same
        // place, behind a permission ask.
        let offer = frame.offer;
        let body = if find.is_some() || permission.is_some() || offer.is_some() {
            div().flex_1().min_h_0().w_full().child(body).into_any_element()
        } else {
            body
        };
        // With the sidebar hidden there is no overlay window for the Field:
        // its panel draws in this window over the page — painted after it,
        // so gpui draws it above the screenshot stand-in the covering rule
        // shows while it has rows. The new-tab field renders its own list
        // in flow, under the centred field; the Field overlay carries its
        // own rows over the page, so no second list draws under it.
        let omnibox = frame.field;
        // The sidebar's downloads popover draws in the overlay window, over the live page.
        let downloads = (!self.downloads_overlay_wanted(cx)).then(|| self.render_browse_downloads(false, &frame.downloads, cx)).flatten();
        // A click outside the popovers dismisses them, like the tab menu:
        // the catcher is a sibling below the popovers in the same relative
        // column, so popover clicks still land on the popovers.
        let scrim: Option<AnyElement> =
            downloads.is_some().then(|| {
                let dismiss = cx.listener(|this: &mut Self, _: &(), _, cx| {
                    this.dismiss_browse_popovers(cx);
                });
                dismiss_layer("browse-popover-scrim", "Dismiss menu", move |w, cx| dismiss(&(), w, cx)).into_any_element()
            });
        let peek = self.render_peek(cx);
        let peeking = peek.is_some();
        let centre = v_flex()
            .size_full()
            .relative()
            .id("browse-centre")
            // R4: Esc closes the Peek and ⌘↩ makes it a tab while gpui holds
            // the keyboard (the page's own keys come through the router).
            .when(peeking, |d| {
                let close = cx.listener(|this: &mut Self, _: &(), _, cx| this.close_peek(cx));
                let to_tab = self.host_listener(|_: &()| BrowseIntent::PeekToTab);
                d.on_key_down(move |event: &gpui::KeyDownEvent, window, cx| {
                    let k = &event.keystroke;
                    if k.key == "escape" && !k.modifiers.platform {
                        close(&(), window, cx);
                        cx.stop_propagation();
                    } else if k.key == "enter" && k.modifiers.platform {
                        to_tab(&(), window, cx);
                        cx.stop_propagation();
                    }
                })
            })
            .role(gpui::Role::Group)
            .aria_label("Browse")
            .children(find)
            .children(permission)
            .children(offer)
            .child(body)
            .children(omnibox)
            .children(scrim)
            .children(downloads)
            .children(peek);
        // Flat: this fills the shell's centre column edge to
        // edge; the native page's rect and its square corners match
        // (`browse_centre_page_rect`, `set_corner_radius`). The loading line
        // rides the column's top edge.
        // The docked agent column (R3) takes a strip on the column's right:
        // the page narrows beside it (its own window covers the strip), and
        // `browse_centre_page_rect` agrees.
        let column = if self.agent_window.card_ui == agent_window::CardUi::Column { agent_window::COLUMN_W + 6.0 } else { 0.0 };
        div()
            .size_full()
            .relative()
            .pr(px(column))
            .child(centre)
            .children(self.render_page_progress(cx))
            .into_any_element()
    }

    /// A slow first load can still report about:blank after the tab has
    /// navigated. Show the new-tab page only while both are blank.
    fn centre_page_is_new_tab(&self, state: &gpui::Entity<aui_webview::WebviewState>, cx: &App) -> bool {
        matches!(state.read(cx).url().as_ref(), "" | super::tabs::BLANK)
            && self.browse_centre_tab_blank(cx)
    }

    /// Start the new tab's ground bake once per launch (off the main
    /// thread; [`crate::newtab_ground`]). Captures under the deterministic
    /// clock skip the desktop picture and bake the mesh, so they never
    /// depend on the machine's wallpaper.
    fn ensure_newtab_ground(&mut self, cx: &mut Context<Self>) {
        if self.newtab_ground_asked {
            return;
        }
        self.newtab_ground_asked = true;
        let source = if crate::runtime::captures() { None } else { crate::newtab_ground::current_source() };
        let bake = cx.background_executor().spawn(async move { crate::newtab_ground::bake(source) });
        cx.spawn(async move |this, cx| {
            let baked = bake.await;
            let _ = this.update(cx, |this, cx| {
                this.newtab_ground = baked;
                cx.notify();
            });
        })
        .detach();
    }

    /// The Baaz new-tab page (canvas v27,: board NewTab2 on
    /// "B with C's background"). The ground is the desktop picture, blurred
    /// and dimmed with B's centre scrim ([`crate::newtab_ground`]). On it,
    /// one 560 column a quarter of the way down holds:
    /// - the Field inline on FF's composer chrome (`input-message.tsx`: p-2,
    ///   container radius, subtitle 14/20; surface-3, edge = foreground 20 %
    ///   when focused, else the border; the float shadow over the picture);
    /// - "Pick up where you left off" as FF menu rows (36 tall, px-2, gap-2,
    ///   item radius; muted at rest, foreground when hovered) on a panel.
    ///
    /// Adaptation: gpui has no backdrop blur, so the panel is surface-1 at
    /// 62 % over the already-blurred ground, which reads as the mock's frost.
    /// The rows are a row list: each row hovers plainly with the library's
    /// one hover model (no gliding block).
    fn render_browse_newtab(&self, suggestions: &[OmniRow], pickup: Vec<(PickupRow, PickupTarget)>, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let p = cx.aui().colors;
        let metrics = cx.aui().metrics;
        let editing = self.browse_address.is_some();
        let field_w = px(NEWTAB_FIELD_W);
        let lit = |on: bool| icon(IconName::Search).size(metrics.icon).color(if on { p.fg } else { p.fg_muted }).lit(on);
        let shell = |editing: bool| {
            aui::interact::Shape::Container.rounded(
                h_flex()
                    .w(field_w)
                    .h(metrics.control + metrics.item_px * 2.0)
                    .px(metrics.item_px * 2.0)
                    .gap(metrics.gap)
                    .items_center()
                    .bg(p.surface(3))
                    .border_1()
                    .border_color(if editing { p.fg.alpha(0.2) } else { p.line })
                    .shadow(p.floating_shadow())
                    // FF's composer text: subtitle 14/20 at weight 400 (our
                    // Subtitle role carries the semibold heading weight).
                    .text_role(TextRole::Subtitle, cx)
                    .font_weight(gpui::FontWeight::NORMAL),
            )
        };
        let asks = div().flex_none().text_role(TextRole::Micro, cx).text_color(p.fg_muted).child("⌘↵ asks");
        let field: AnyElement = if editing {
            shell(true).child(lit(true)).child(div().flex_1().min_w_0().child(self.browse_address_input(window, cx))).child(asks).into_any_element()
        } else {
            let focus = self.host_listener(|_| BrowseIntent::FocusNewTabAddress);
            interactive("browse-newtab-field", shell(false).text_color(p.fg_muted).child(lit(false)).child(div().flex_1().child("Search, open a page, or ask")).child(asks))
                .shape(aui::interact::Shape::Container)
                .label("New tab. Search, open a page, or ask")
                .on_click(focus)
                .into_any_element()
        };
        let mut column = v_flex().w(field_w).mt(px(scale::SP_7 * 6.25)).gap(px(scale::SP_6)).child(field);
        // Typing drops the Field's own rows under it (the omnibox list);
        // the pick-up panel steps aside while they show.
        let dropdown = self.render_omnibox_dropdown(suggestions, window, cx);
        if let Some(list) = dropdown {
            column = column.child(list);
        }
        if !pickup.is_empty() {
            let mut rows = v_flex()
                .id("browse-pickup-list")
                .w_full()
                .p(metrics.item_px / 2.0)
                .role(gpui::Role::List)
                .aria_label("Pick up where you left off")
                .child(
                    div()
                        .h(metrics.control_md)
                        .px(metrics.item_px)
                        .flex()
                        .items_center()
                        .text_role(TextRole::Caption, cx)
                        .text_color(p.fg_muted)
                        .child("Pick up where you left off"),
                );
            let hover = self.browse_pickup_hover;
            let report = cx.entity().downgrade();
            // Pick-up rows press on mouse-down (pointer timing: the press
            // must land before the address input's blur drops the field)
            // and also answer clicks for accessibility presses; the second
            // call of the pair is a no-op (selecting the same tab, reopening
            // an already-reopened tab, or opening the now-active session
            // again changes nothing).
            let mut targets: Vec<crate::browser::PickupTarget> = Vec::new();
            let mut list = aui::interact::row_list("browse-pickup-rows")
                .label("Pick up where you left off")
                .gap(Pixels::ZERO)
                .on_highlight(move |index, _, cx| {
                    let _ = report.update(cx, |this, cx| {
                        if this.browse_pickup_hover != index {
                            this.browse_pickup_hover = index;
                            cx.notify();
                        }
                    });
                });
            for (index, (row, target)) in pickup.into_iter().enumerate() {
                let lit = hover == Some(index);
                // A tab row's favicon when it has one (open or recently
                // closed), else its letter tile; a session row its glyph.
                let favicon = match &target {
                    crate::browser::PickupTarget::Tab(id) => self.tabs.get(*id).and_then(|tab| tab.favicon.clone()),
                    crate::browser::PickupTarget::Closed(id) => self.tabs.closed.iter().find(|tab| tab.id == *id).and_then(|tab| tab.favicon.clone()),
                    crate::browser::PickupTarget::Session(_) => None,
                }
                .and_then(|url| self.favicons.file(&url).cloned());
                let lead: AnyElement = match (&target, favicon) {
                    (crate::browser::PickupTarget::Session(_), _) => icon(IconName::List).size(metrics.icon).color(p.fg_muted).into_any_element(),
                    (_, Some(path)) => gpui::img(path).size(metrics.icon).into_any_element(),
                    _ => aui::interact::Shape::Item
                        .rounded(
                            div()
                                .size(metrics.icon)
                                .flex()
                                .items_center()
                                .justify_center()
                                .bg(p.surface(4))
                                .text_role(TextRole::Micro, cx)
                                .semibold()
                                .text_color(p.fg_muted)
                                // The title's own letter: `tab_initial` reads an
                                // empty URL as a blank tab ("N").
                                .child(row.title.chars().find(|c| c.is_alphanumeric()).map(|c| c.to_uppercase().collect::<String>()).unwrap_or_else(|| "•".to_owned())),
                        )
                        .into_any_element(),
                };
                let content = aui::interact::Shape::Item.rounded(
                    h_flex()
                        .w_full()
                        .h(metrics.control)
                        .px(metrics.item_px)
                        .gap(metrics.gap)
                        .items_center()
                        .text_color(if lit { p.fg } else { p.fg_muted })
                        .child(div().flex_none().size(metrics.icon).flex().items_center().justify_center().child(lead))
                        .child(div().flex_shrink(1.0).min_w_0().truncate().text_role(TextRole::Body, cx).child(row.title.clone()))
                        .child(div().flex_1())
                        .child(div().flex_none().pl(px(scale::SP_4)).text_role(TextRole::Caption, cx).text_color(p.fg_muted).child(row.detail.clone())),
                );
                let (verb, key) = match &target {
                    crate::browser::PickupTarget::Tab(_) => ("Open", "browse-pickup"),
                    crate::browser::PickupTarget::Session(_) => ("Open", "browse-pickup-session"),
                    crate::browser::PickupTarget::Closed(_) => ("Reopen", "browse-pickup-closed"),
                };
                targets.push(target);
                list = list.item(index, content.id((key, index)).role(gpui::Role::Button).aria_label(format!("{verb} {}", row.title)));
            }
            let targets = std::rc::Rc::new(targets);
            let host = self.host.clone();
            let pick = move |index: usize, window: &mut Window, cx: &mut App| {
                if let Some(target) = targets.get(index) {
                    host(BrowseIntent::PickUp(target.clone()), window, cx);
                }
            };
            let press = pick.clone();
            let list = list.on_press(press).on_activate(pick);
            rows = rows.child(list);
            // The frosted panel: the ground at 62 %, a `line-strong` edge and
            // the float shadow. The picture under it is dimmed
            // dark in both themes, so light's white at 62 % came out mid-grey
            // under `fg-muted` text (2.4:1): light fills it opaque with the
            // Field's own `surface-3` (the light theme).
            let panel_fill = if cx.aui().kind.is_dark() { p.bg.alpha(0.62) } else { p.surface(3) };
            let panel = aui::interact::Shape::Container.rounded(div().w_full().bg(panel_fill).border_1().border_color(p.line_strong).shadow(p.floating_shadow()).child(rows));
            column = column.child(panel);
        }
        // The new tab is the page column, square like a page.
        let ground = self.newtab_ground.clone().map(|path| {
            gpui::img(path).absolute().top_0().left_0().size_full().object_fit(gpui::ObjectFit::Cover).into_any_element()
        });
        div()
            .size_full()
            .relative()
            .id("browse-newtab")
            .role(gpui::Role::Group)
            .aria_label("New tab")
            .children(ground)
            .child(div().size_full().flex().flex_col().items_center().child(column))
            .into_any_element()
    }

    /// The new-tab Field's suggestion list (B2a-H4): Ask the agent, Tabs and
    /// sessions, History and pages you read, then the engine row — in flow
    /// under the new-tab page's own centred field. Everywhere else the Field
    /// is the library overlay panel. Rows are list-box
    /// options; ↑/↓/Tab/⌘↵/Enter ride the field's own keys. Rows press on
    /// mouse-down (pointer timing: before the address input's blur drops
    /// the field) and also answer clicks for accessibility presses; the
    /// second call is a no-op.
    fn render_omnibox_dropdown(&self, rows: &[OmniRow], window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        (!rows.is_empty()).then(|| self.omnibox_list(rows, window, cx).w(px(NEWTAB_FIELD_W)).into_any_element())
    }

    /// The new-tab list box itself, unsized: section headers and rows for
    /// the already-ranked `rows` ([`Self::render_omnibox_dropdown`]).
    /// Row-list indices for the suggestion lists' group labels: past any
    /// row index, static (never lit, never activated).
    pub(crate) const OMNI_HEADER_BASE: usize = 10_000;

    fn omnibox_list(
        &self,
        rows: &[crate::browser::OmniRow],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let p = cx.aui().colors;
        let metrics = cx.aui().metrics;
        let selected = self.browse_omnibox_selected.min(rows.len().saturating_sub(1));
        // FF's dropdown chrome (`dropdown.tsx`): the popup surface, a 4 px
        // inset, 36 px rows on the item radius lit by the hover overlay,
        // Caption group labels — the same rows the Field overlay draws.
        let list = menu_panel(gpui::Empty, cx)
            .id("browse-omni-list")
            .debug_selector(|| "browse-omni-list".into())
            .flex()
            .flex_col()
            .role(gpui::Role::ListBox)
            .aria_label("Address suggestions");
        // One highlight that the pointer and the arrows both drive — a hover
        // moves the selection, so Enter opens what is lit. The row list paints
        // only the selection (`pointer(false)`), so the two never light two
        // rows at once.
        let report = cx.entity().downgrade();
        // Rows press on mouse-down (pointer timing: before the address
        // input's blur drops the field) and also answer clicks, so an
        // accessibility press reaches them. The second call of the pair is
        // a no-op: every arm drops the field first, so the click re-ranks to
        // no rows — and the session arms guard anyway.
        let press = self.host_listener(|index: &usize| BrowseIntent::ActivateOmnibox(*index));
        let activate = self.host_listener(|index: &usize| BrowseIntent::ActivateOmnibox(*index));
        let mut rows_list = aui::interact::row_list("browse-omni-rows")
            .pointer(false)
            .label("Address suggestions")
            .gap(Pixels::ZERO)
            .highlighted(Some(selected))
            .on_press(move |index, w, cx| press(&index, w, cx))
            .on_activate(move |index, w, cx| activate(&index, w, cx))
            .on_highlight(move |index, _, cx| {
                if let Some(index) = index {
                    let _ = report.update(cx, |this, cx| this.move_omnibox(crate::browser::OmniboxStep::Hover(index), cx));
                }
            });
        let mut last_kind: Option<crate::browser::SuggestKind> = None;
        for (index, row) in rows.iter().enumerate() {
            let header = match row.suggestion.kind {
                crate::browser::SuggestKind::Ask => Some("Ask the agent"),
                crate::browser::SuggestKind::Tab | crate::browser::SuggestKind::Session
                    if !matches!(last_kind, Some(crate::browser::SuggestKind::Tab) | Some(crate::browser::SuggestKind::Session)) =>
                {
                    Some("Tabs and sessions")
                }
                crate::browser::SuggestKind::Command
                    if !matches!(last_kind, Some(crate::browser::SuggestKind::Command)) =>
                {
                    Some("Commands")
                }
                crate::browser::SuggestKind::Bookmark
                    if !matches!(last_kind, Some(crate::browser::SuggestKind::Bookmark)) =>
                {
                    Some("Bookmarks")
                }
                crate::browser::SuggestKind::History
                    if !matches!(last_kind, Some(crate::browser::SuggestKind::History)) =>
                {
                    Some("History and pages you read")
                }
                _ => None,
            };
            if let Some(header) = header {
                rows_list = rows_list.item_static(
                    Self::OMNI_HEADER_BASE + index,
                    div().h(metrics.control_md).px(metrics.item_px).flex().items_center().text_role(TextRole::Caption, cx).text_color(p.fg_muted).child(header),
                );
            }
            last_kind = Some(row.suggestion.kind);
            let lit = index == selected;
            let mut item = h_flex()
                .w_full()
                .items_center()
                .gap(metrics.gap)
                .px(metrics.item_px)
                .h(metrics.control)
                .rounded(px(scale::SHAPE_ITEM))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_role(TextRole::Body, cx)
                        .text_color(if lit { p.fg } else { p.fg_muted })
                        .child(row.suggestion.title.clone()),
                );
            // A history row's address, or the line its words matched (R4).
            if let Some(detail) = row.suggestion.detail.clone() {
                item = item.child(
                    div().flex_shrink(1.0).min_w_0().max_w(gpui::relative(0.5)).truncate().text_role(TextRole::Caption, cx).text_color(p.fg_muted).child(detail),
                );
            }
            if !row.suggestion.hint.is_empty() {
                item = item.child(div().flex_none().text_role(TextRole::Micro, cx).text_color(p.fg_muted).child(row.suggestion.hint.clone()));
            }
            rows_list = rows_list.item(
                index,
                item.id(("browse-omni", index)).role(gpui::Role::ListBoxOption).aria_label(row.suggestion.title.clone()),
            );
        }
        let _ = window;
        list.child(rows_list)
    }

    /// The Browse centre with no person tab (B2a-H2b): the empty state
    /// names the key that opens one and carries its own New-tab button
    /// (role and label from the library button). Render-only: the
    /// button — like entering Browse or closing the last person tab —
    /// is what opens tabs, never this.
    fn render_browse_empty(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = cx.aui().colors;
        let new_tab = self.host_listener(|_| BrowseIntent::NewSidebarTab);
        v_flex()
            .size_full()
            .id("browse-empty")
            .items_center()
            .justify_center()
            .gap(px(scale::SP_4))
            .role(gpui::Role::Group)
            .aria_label("Browse, no tabs")
            .child(
                div()
                    .ui(TextRole::Caption, cx)
                    .text_color(p.fg_muted)
                    .child("No tabs — ⌘T for a new tab"),
            )
            .child(button("browse-new-tab", "New tab").primary().on_click(new_tab))
            .into_any_element()
    }

}

impl Harness {
    /// Prepare the window-owned inputs before the Browse entity draws.
    pub(crate) fn compose_browse_centre(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let mut frame = BrowseFrame::default();
        if !self.library_open(cx) {
            let page = self.browse_centre_page(window, cx);
            let blank = page.as_ref().is_some_and(|page| self.browser.read(cx).centre_page_is_new_tab(page, cx));
            if blank {
                self.browser.update(cx, |browser, cx| browser.ensure_newtab_ground(cx));
                frame.suggestions = self.browse_suggestions(cx);
                if frame.suggestions.is_empty() {
                    frame.pickup = self.browse_pickup_full(cx);
                }
            } else {
                if let Some(page) = page.as_ref().filter(|page| page.read(cx).crashed().is_none()) {
                    // The native page fills the column with square corners,
                    // including when it was previously the rounded Peek.
                    page.update(cx, |page, _| page.set_corner_radius(0.0));
                    if !page.read(cx).is_native() {
                        frame.cursor = self.agent_cursor_layer(window, cx);
                    }
                    if let Some(partner) = self.browser.read(cx).split_partner(cx) {
                        let state = self.ensure_tab_page(super::HOME_KEY, partner, window, cx);
                        state.update(cx, |state, _| state.set_corner_radius(0.0));
                    }
                }
                if page.as_ref().is_none_or(|page| page.read(cx).permissions().is_empty()) {
                    frame.offer = self.render_default_browser_offer(cx);
                }
                if !self.field_overlay_wanted(cx) {
                    frame.field = self.render_field_in_window(window, cx);
                }
            }
            if !self.browser.read(cx).downloads_overlay_wanted(cx) {
                frame.downloads = self.browse_download_rows(cx);
            }
        }
        self.browser.update(cx, |browser, _| browser.frame = frame);
        self.browser.clone().into_any_element()
    }

    pub(crate) fn browse_download_rows(&self, cx: &App) -> Vec<DownloadRow> {
        if !self.overlays.read(cx).stack.is_open(crate::overlay_stack::LayerKind::Downloads) {
            return Vec::new();
        }
        self.browser.read(cx).browse_downloads(cx).into_iter().map(|(tab, owner, download)| {
            let credit = match &owner {
                super::Owner::Session(id) => super::chrome::download_owner_label(&owner, Some(&self.session_display_name(id, cx))),
                super::Owner::Person => None,
            };
            DownloadRow { tab, download, credit }
        }).collect()
    }

    /// What a pick-up row does: select the tab, open the session (unless
    /// it is already the active one), or reopen exactly the closed tab.
    pub(super) fn open_pickup_target(&mut self, target: &crate::browser::PickupTarget, window: &mut Window, cx: &mut Context<Self>) {
        match target {
            crate::browser::PickupTarget::Tab(id) => self.select_browse_sidebar_tab(*id, window, cx),
            crate::browser::PickupTarget::Session(session) => {
                if self.active_id(cx).as_deref() != Some(session.as_str()) {
                    self.set_mode(layout::Mode::Sessions, window, cx);
                    self.resume(session.clone(), window, cx);
                }
            }
            crate::browser::PickupTarget::Closed(id) => self.reopen_browse_closed_tab(*id, window, cx),
        }
    }

}
