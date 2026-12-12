//! Keyboard and wheel routing into the native page (task 4.5 split of
//! `browser/mod.rs`): the outside-click hand-back and the CEF key and wheel
//! routers.

use super::*;
use crate::layout::LayoutGlobal as _;

use gpui::{Div, InteractiveElement as _};

use super::presentation::BrowseIntent;
use crate::layout::Mode;

gpui::actions!(
    baaz,
    [
        /// Switch between Sessions and Browse (⌥⌘B).
        ToggleBrowseMode,
        /// Open a blank person tab (⌘T), entering Browse if needed.
        NewBrowserTab,
        /// Close the active Browse tab (⌘W in Browse; in Sessions ⌘W
        /// keeps closing the window).
        CloseBrowseTab,
        /// Reopen the most recently closed tab (⌘⇧T), selecting it.
        ReopenBrowseTab,
        /// Select the n-th person tab on screen (⌘1–⌘8).
        BrowseTab1,
        BrowseTab2,
        BrowseTab3,
        BrowseTab4,
        BrowseTab5,
        BrowseTab6,
        BrowseTab7,
        BrowseTab8,
        /// Select the last person tab on screen (⌘9).
        BrowseTabLast,
        /// Move the active Browse tab down one slot (⌥⌘↓).
        MoveBrowseTabDown,
        /// Move the active Browse tab up one slot (⌥⌘↑).
        MoveBrowseTabUp,
        /// Open the find strip on the shown Browse tab (⌘F in Browse).
        FindInPage,
        /// Zoom the shown Browse page in one step (⌘=), kept for its site.
        ZoomIn,
        /// Zoom the shown Browse page out one step (⌘-).
        ZoomOut,
        /// The shown Browse page back to 100 % (⌘0).
        ZoomReset,
        /// The History page in Browse (⌘Y), or shut it.
        ShowHistory,
        /// The Bookmarks page in Browse (⇧⌘Y), or shut it.
        ShowBookmarks,
        BookmarkPage,
        ClosePeek,
        PeekToTab,
        /// Copy the shown Browse tab's link (⇧⌘C in Browse).
        CopyLink,
        /// Open the shown Browse tab's developer tools (⌥⌘I in Browse).
        DevTools,
    ]
);

impl Harness {
    /// Switch between Sessions and Browse (⌥⌘B, the sidebar switch, the
    /// rail toggle, the View menu): whatever the window shows now, show
    /// the other half.
    pub(crate) fn toggle_browse_mode(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.set_mode(crate::layout::Layout::get(cx).mode.other(), window, cx);
    }

    /// ⌘T, at window level so it fires with a page focused (B2a-H3): a
    /// person tab in the current project — from Sessions mode it
    /// switches to Browse first, then opens there. Sessions keep ⌘N;
    /// ⌘T never leaves the browser.
    pub(crate) fn new_browser_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if crate::layout::Layout::get(cx).mode != Mode::Browse {
            self.set_mode(Mode::Browse, window, cx);
        }
        self.new_browse_sidebar_tab(window, cx);
    }

    pub(crate) fn on_browse_intent(&mut self, intent: BrowseIntent, window: &mut Window, cx: &mut Context<Self>) {
        match intent {
            BrowseIntent::ToggleMode => self.toggle_browse_mode(window, cx),
            BrowseIntent::NewTab => self.new_browser_tab(window, cx),
            BrowseIntent::NewSidebarTab => self.new_browse_sidebar_tab(window, cx),
            BrowseIntent::CloseTab => self.close_browse_shortcut(window, cx),
            BrowseIntent::ReopenTab => self.reopen_browse_shortcut(window, cx),
            BrowseIntent::SelectNth(index, last) => self.select_browse_nth(index, last, window, cx),
            BrowseIntent::MoveTab(delta) => self.move_browse_shortcut(delta, window, cx),
            BrowseIntent::PeekToTab => self.peek_to_tab(cx),
            BrowseIntent::CloseSplitHalf(tab) => self.close_split_half(tab, window, cx),
            BrowseIntent::BookmarkPage => self.bookmark_shown_page(window, cx),
            BrowseIntent::ShowLibrary(shelf) => self.toggle_library(shelf, window, cx),
            BrowseIntent::OpenFind => self.open_browse_find(window, cx),
            BrowseIntent::CopyLink => self.copy_shown_browse_link(cx),
            BrowseIntent::FocusAddress => {
                if !self.settings_open(cx) {
                    self.focus_browser_address(window, cx);
                }
            }
            BrowseIntent::FocusNewTabAddress => self.focus_browse_address_with("", window, cx),
            BrowseIntent::CloseFind => self.close_browse_find(window, cx),
            BrowseIntent::MoveOmnibox(delta) => self.move_omnibox(delta, cx),
            BrowseIntent::CompleteOmnibox => self.complete_omnibox(window, cx),
            BrowseIntent::LeaveAddress => self.leave_browse_address(window, cx),
            BrowseIntent::ActivateOmnibox(index) => self.activate_omnibox_row(index, window, cx),
            BrowseIntent::PickUp(target) => self.open_pickup_target(&target, window, cx),
            BrowseIntent::Reload => self.reload_browse_shown(window, cx),
            BrowseIntent::RetryDownload { tab, url, hosted: true } => {
                self.run_on_main(cx, move |this, window, cx| this.retry_browse_download(tab, &url, window, cx));
            }
            BrowseIntent::RetryDownload { tab, url, hosted: false } => self.retry_browse_download(tab, &url, window, cx),
            BrowseIntent::Page(intent) => self.handle_browser_intent(intent, window, cx),
        }
    }


    /// Capture-phase mouse-down anywhere in the window: a click outside
    /// the browser page's rect hands the keyboard back when the page
    /// holds it (the WKWebView keeps the NSWindow first responder after
    /// one click in the page, which used to kill typing app-wide until
    /// relaunch). Never consumes the event — the click still reaches its
    /// target. No-ops unless the right pane shows the Browser, and never
    /// creates a webview as a side effect.
    pub(crate) fn release_browser_keyboard_on_mouse_down(
        &mut self,
        event: &gpui::MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // In Browse the keyboard sits with the centre page, whose rect
        // is the stored centre rect — the very rect the frame's occlusion
        // placed — never the pane's and never a second computation. Before
        // the first frame the live computation stands in.
        if crate::layout::Layout::get(cx).mode == crate::layout::Mode::Browse {
            let Some(state) = self.browse_centre_state(cx) else {
                return;
            };
            let page = match self.browser.read(cx).centre_page_rect {
                Some(page) => page,
                None => {
                    let content = window_content_bounds(window);
                    self.browse_centre_page_rect(content, window, cx)
                }
            };
            if should_release_keyboard_on_mouse_down(
                state.read(cx).holds_keyboard(),
                event.position,
                Some(page),
            ) {
                state.update(cx, |state, _| state.release_keyboard());
            }
            return;
        }
        if !browser_pane_showing(
            crate::layout::Layout::get(cx).right_open,
            crate::layout::right_kind(crate::layout::Layout::get(cx)) == RightKind::Browser,
        ) {
            return;
        }
        let Some(state) = self.existing_browser(cx) else {
            return;
        };
        let content = window_content_bounds(window);
        // The live page sits under the pane's nav row (its title bar): a
        // press on it is outside the page and takes the keyboard back too.
        // Maximised, the pane is everything right of the sidebar.
        let shown = self.shown_right_width(f32::from(content.size.width), cx);
        let page = browser_page_bounds(content, gpui::px(shown));
        if should_release_keyboard_on_mouse_down(
            state.read(cx).holds_keyboard(),
            event.position,
            Some(page),
        ) {
            state.update(cx, |state, _| state.release_keyboard());
        }
    }

    /// Deliver one keystroke routed out of a focused Chromium page: first
    /// hand the keyboard back to the gpui window through the existing
    /// hand-back path (the active browser's `release_keyboard`), then
    /// dispatch the keystroke into the window — so ⌘L ends with the address
    /// field focused, exactly as if gpui had seen the key. Blocked Chromium
    /// command ids drained here are logged for later mapping.
    ///
    /// Not behind the `cef` feature alone: the delivery (hand-back plus
    /// deferred dispatch) is plain gpui, and the regression test drives it
    /// without a page. Only the blocked-command drain needs CEF.
    #[cfg(any(all(test, feature = "probe"), feature = "cef"))]
    pub(crate) fn deliver_cef_keystroke(
        &mut self,
        keystroke: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // R4: Esc closes the Peek and ⌘↩ makes it a tab, from inside it.
        if self.handle_peek_shortcut(keystroke, cx) {
            return;
        }
        if let Some(state) = self.existing_browser(cx) {
            state.update(cx, |state, _| state.release_keyboard());
        }
        // In Browse the keyboard may sit with the centre page instead.
        if let Some(state) = self.browse_centre_state(cx) {
            state.update(cx, |state, _| state.release_keyboard());
        }
        #[cfg(feature = "cef")]
        for id in aui_cef::take_blocked_commands() {
            crate::baaz_log!("browser: blocked Chromium command {id}");
        }
        match crate::keymap::parse_keystroke(keystroke) {
            Ok(parsed) => {
                crate::baaz_log!("browser: page routed {keystroke}");
                // Deferred, never inline: `dispatch_keystroke` runs action
                // listeners synchronously, and every Harness listener
                // re-enters Harness — dispatching here would nest an update
                // inside this one and panic ("already being updated").
                // `Window::defer` runs the dispatch after this update's
                // lease on Harness has ended.
                // And only once AppKit has made the gpui window key again:
                // handing the keyboard back is asynchronous, and a dispatch
                // that lands first has its focus (⌘L's address field) reset
                // when the window's key change arrives (B1b, live: the second
                // ⌘L after clicking the page opened nothing).
                cx.spawn_in(window, async move |this, cx| {
                    for _ in 0..20 {
                        let key = cx
                            .update(|window, _| window.is_window_active())
                            .unwrap_or(true);
                        if key {
                            break;
                        }
                        cx.background_executor()
                            .timer(std::time::Duration::from_millis(10))
                            .await;
                    }
                    // With gpui focus stale (the address field unmounted when
                    // the page took the keyboard) a keystroke reaches no key
                    // context and no binding: the second ⌘L after clicking the
                    // page did nothing (B1b, live). Focus the root first so
                    // `AuiRoot` bindings resolve. The handle is cloned out
                    // first: dispatching inside a Harness update re-enters it.
                    let root = this.update(cx, |this, _| this.window_sync.focus_root.clone()).ok();
                    let _ = cx.update(|window, cx| {
                        // Unconditionally: the keystroke came from a page, so
                        // whatever gpui still calls focused is stale — often the
                        // unmounted address input, which `focused()` reports
                        // but no rendered node carries, so it matched nothing.
                        if let Some(root) = &root {
                            window.focus(root, cx);
                        }
                        window.dispatch_keystroke(parsed, cx);
                    });
                })
                .detach();
            }
            Err(_) => {
                crate::baaz_log!("browser: ignoring unparseable routed keystroke {keystroke:?}");
            }
        }
    }

    /// Install the Chromium key router for this window: `claims` is membership
    /// in the current claimed-set snapshot (a thread-local, never gpui state,
    /// which the CEF callback must not borrow) and `deliver` posts into a
    /// channel that one task drains through [`Self::deliver_cef_keystroke`].
    /// Still called where each shell window is created (`open_shell_window`),
    /// never from `cef_backend` — the router must exist before the first page
    /// takes the keyboard — but installed once per process: a second window
    /// re-installing would let its close strand every claimed key. Delivery
    /// resolves the window per keystroke (the active shell window), so the
    /// installing window closing never strands the rest.
    #[cfg(feature = "cef")]
    pub(crate) fn install_cef_key_router(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use std::sync::atomic::{AtomicBool, Ordering};
        static INSTALLED: AtomicBool = AtomicBool::new(false);
        if INSTALLED.swap(true, Ordering::SeqCst) {
            return;
        }
        let (tx, mut rx) = futures::channel::mpsc::unbounded::<String>();
        // A-061: with a window of Chromium's key (DevTools, say) gpui has
        // no active window, and ⌥⌘I pressed there was dropped: the keys go
        // to the window the router was installed from.
        let home = window.window_handle();
        adblock::start(&crate::layout::Layout::get(cx).adblock);
        aui_cef::set_key_router(|k| crate::keymap::claims_keystroke(k) || peek_split::peek_claims(k), move |keystroke| {
            let _ = tx.unbounded_send(keystroke);
        });
        // One task awaiting the channel — no polling timer, no idle wakeups.
        // A `spawn`, not a `spawn_in`: the drain resolves the window on every
        // keystroke instead of pinning the installing one.
        let task = cx.spawn(async move |weak, cx| {
            use futures::StreamExt as _;
            while let Some(keystroke) = rx.next().await {
                let Some(harness) = weak.upgrade() else {
                    crate::baaz_log!(
                        "browser: routed {keystroke} after the window closed; dropping"
                    );
                    break;
                };
                cx.update(|cx| {
                    let target = cx.active_window().unwrap_or(home);
                    let delivered = target.update(cx, |_, window, cx| {
                        harness.update(cx, |this, cx| {
                            this.deliver_cef_keystroke(&keystroke, window, cx);
                        });
                    });
                    if delivered.is_err() {
                        crate::baaz_log!(
                            "browser: routed {keystroke} with no live window; dropping"
                        );
                    }
                });
            }
        });
        self.tasks.push(task);
        self.install_cef_wheel_router(cx);
        self.install_cef_pointer_router(home, cx);
    }

    /// The native wheel router (D6 follow-up; docs/43 §3): the right pane's
    /// page is a child window, so a Shift + sideways swipe over it went to
    /// the page and the strip never moved. The shim's monitor asks
    /// [`page_wheel_claimed`] (plain state only); a claimed swipe is queued
    /// and replayed into the active window as the wheel event it is, so
    /// the pane's own Shift-swipe listener moves the strip unchanged.
    #[cfg(feature = "cef")]
    pub(super) fn install_cef_wheel_router(&mut self, cx: &mut Context<Self>) {
        let (tx, mut rx) = futures::channel::mpsc::unbounded::<aui_cef::PageWheel>();
        aui_cef::set_wheel_router(page_wheel_claimed, move |wheel| {
            let _ = tx.unbounded_send(wheel);
        });
        let task = cx.spawn(async move |_, cx| {
            use futures::StreamExt as _;
            while let Some(wheel) = rx.next().await {
                cx.update(|cx| {
                    let Some(target) = cx.active_window() else { return };
                    let _ = target.update(cx, |_, window, cx| {
                        window.dispatch_event(gpui::PlatformInput::Scroll(page_wheel_event(&wheel)), cx);
                    });
                });
            }
        });
        self.tasks.push(task);
    }
}


impl Harness {
    /// The native pointer router (A-039): the pointer moving from host
    /// content onto a page window never reached gpui, so a tooltip ("Copy
    /// reply") stayed up over the page. Each arrival the shim reports is
    /// replayed as a mouse move at that point, in the active shell window
    /// (or the installing one while Chromium holds the key).
    #[cfg(feature = "cef")]
    pub(super) fn install_cef_pointer_router(&mut self, home: gpui::AnyWindowHandle, cx: &mut Context<Self>) {
        let (tx, mut rx) = futures::channel::mpsc::unbounded::<(f64, f64)>();
        aui_cef::set_pointer_router(move |x, y| {
            let _ = tx.unbounded_send((x, y));
        });
        let task = cx.spawn(async move |_, cx| {
            use futures::StreamExt as _;
            while let Some((x, y)) = rx.next().await {
                cx.update(|cx| {
                    let target = cx.active_window().unwrap_or(home);
                    let _ = target.update(cx, |_, window, cx| {
                        let event = super::page_pointer_event(x, y, window.modifiers());
                        window.dispatch_event(gpui::PlatformInput::MouseMove(event), cx);
                    });
                });
            }
        });
        self.tasks.push(task);
    }
}

impl BrowserView {
    /// Install on the window's focus root. The same listeners receive keys
    /// when the sidebar or a field has focus and when the native page hands
    /// a chord back to GPUI.
    pub(crate) fn window_actions(browser: &Entity<Self>, root: Div, cx: &mut gpui::App) -> Div {
        use super::library::Shelf;

        browser.update(cx, |this, cx| {
            let peek = browser.downgrade();
            let to_tab = this.host_listener(|_: &PeekToTab| BrowseIntent::PeekToTab);
            let bookmark = this.host_listener(|_: &BookmarkPage| BrowseIntent::BookmarkPage);
            let find = this.host_listener(|_: &FindInPage| BrowseIntent::OpenFind);
            // The root copies it and its toast says so.
            let copy_link = this.host_listener(|_: &CopyLink| BrowseIntent::CopyLink);
            let in_browse = |cx: &gpui::App| crate::layout::Layout::get(cx).mode == Mode::Browse;

            root
                .on_action(this.host_listener(|_: &ToggleBrowseMode| BrowseIntent::ToggleMode))
                .on_action(this.host_listener(|_: &NewBrowserTab| BrowseIntent::NewTab))
                .on_action(this.host_listener(|_: &CloseBrowseTab| BrowseIntent::CloseTab))
                .on_action(this.host_listener(|_: &ReopenBrowseTab| BrowseIntent::ReopenTab))
                .on_action(this.host_listener(|_: &BrowseTab1| BrowseIntent::SelectNth(1, false)))
                .on_action(this.host_listener(|_: &BrowseTab2| BrowseIntent::SelectNth(2, false)))
                .on_action(this.host_listener(|_: &BrowseTab3| BrowseIntent::SelectNth(3, false)))
                .on_action(this.host_listener(|_: &BrowseTab4| BrowseIntent::SelectNth(4, false)))
                .on_action(this.host_listener(|_: &BrowseTab5| BrowseIntent::SelectNth(5, false)))
                .on_action(this.host_listener(|_: &BrowseTab6| BrowseIntent::SelectNth(6, false)))
                .on_action(this.host_listener(|_: &BrowseTab7| BrowseIntent::SelectNth(7, false)))
                .on_action(this.host_listener(|_: &BrowseTab8| BrowseIntent::SelectNth(8, false)))
                .on_action(this.host_listener(|_: &BrowseTabLast| BrowseIntent::SelectNth(9, true)))
                .on_action(this.host_listener(|_: &MoveBrowseTabDown| BrowseIntent::MoveTab(1)))
                .on_action(this.host_listener(|_: &MoveBrowseTabUp| BrowseIntent::MoveTab(-1)))
                .on_action(cx.listener(|this, _: &ClosePeek, _, cx| {
                    if this.peek_split.peek.is_some() {
                        this.close_peek(cx);
                    } else {
                        cx.propagate();
                    }
                }))
                .on_action(move |action: &PeekToTab, window, cx| {
                    if peek.upgrade().is_some_and(|browser| browser.read(cx).peek_split.peek.is_some()) {
                        to_tab(action, window, cx);
                    } else {
                        cx.propagate();
                    }
                })
                .on_action(move |action: &BookmarkPage, window, cx| {
                    if in_browse(cx) {
                        bookmark(action, window, cx);
                    }
                })
                .on_action(cx.listener(move |this, _: &ZoomIn, _, cx| {
                    if in_browse(cx) {
                        this.zoom_shown_page(1, cx);
                    }
                }))
                .on_action(cx.listener(move |this, _: &ZoomOut, _, cx| {
                    if in_browse(cx) {
                        this.zoom_shown_page(-1, cx);
                    }
                }))
                .on_action(cx.listener(move |this, _: &ZoomReset, _, cx| {
                    if in_browse(cx) {
                        this.zoom_shown_page(0, cx);
                    }
                }))
                .on_action(this.host_listener(|_: &ShowHistory| BrowseIntent::ShowLibrary(Shelf::History)))
                .on_action(this.host_listener(|_: &ShowBookmarks| BrowseIntent::ShowLibrary(Shelf::Bookmarks)))
                .on_action(move |action: &FindInPage, window, cx| {
                    if in_browse(cx) {
                        find(action, window, cx);
                    }
                })
                .on_action(move |action: &CopyLink, window, cx| {
                    if in_browse(cx) {
                        copy_link(action, window, cx);
                    }
                })
                .on_action(cx.listener(move |this, _: &DevTools, window, cx| {
                    if in_browse(cx)
                        && this.browse_centre_state(cx).is_some_and(|state| state.read(cx).supports(aui_webview::BackendFeature::DevTools))
                    {
                        this.open_browse_devtools(Some(super::page_actions::devtools_place(window.bounds())), cx);
                    }
                }))
                .on_action(this.host_listener(|_: &aui_webview::FocusAddress| BrowseIntent::FocusAddress))
        })
    }
}
