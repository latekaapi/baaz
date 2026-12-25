//! The browser's pages (task 4.5 split of `browser/mod.rs`): building or
//! reusing a tab's webview, prewarm, opening a link in Browse, the session
//! pages, popups and the page intents (screenshot, annotate, draft).

use super::*;
use baaz_browser_core::signins::SignIns;
use crate::layout::LayoutGlobal as _;

/// A page carries the policy that its constructor actually received.
pub(super) struct BuiltPage {
    pub(super) state: Entity<WebviewState>,
    pub(super) signins: SignIns,
    pub(super) webkit: bool,
}

impl Harness {

    /// Choose the backend for tabs and Peek before navigating to `initial`.
    /// A scripted prewarm can run before the host window is available.
    pub(super) fn new_page(
        &self,
        initial: &str,
        signins: SignIns,
        window: Option<&Window>,
        scripts: &[chrome::FakePageScript],
        cx: &mut Context<Self>,
    ) -> BuiltPage {
        let fake = crate::runtime::fake_browser();
        let mut webkit = false;
        let state = cx.new(|cx| {
            if let Some(window) = window.filter(|_| !fake) {
                if let Some(backend) = cef_backend(window, initial, &signins) {
                    return WebviewState::new(annotation_bridge(backend), cx);
                }
                let bg = gpui::Rgba::from(cx.aui().colors.surface_1);
                let [r, g, b, a] = [bg.r, bg.g, bg.b, bg.a].map(|c| (c.clamp(0.0, 1.0) * 255.0).round() as u8);
                match signins::open_webkit(&signins, window, initial, (r, g, b, a), WryBackend::new_at_with_data_store) {
                    Ok(backend) => {
                        webkit = true;
                        return WebviewState::new(annotation_bridge(Box::new(backend)), cx);
                    }
                    Err(error) => crate::baaz_log!("browser: no WKWebView ({error}); falling back to the scripted page"),
                }
            }
            let mut backend = FakeWebBackend::new();
            if backend.url().as_ref() != initial {
                backend.navigate(initial);
            }
            for script in scripts {
                script.apply_to_fake(&mut backend);
            }
            WebviewState::new(annotation_bridge(Box::new(backend)), cx)
        });
        BuiltPage { state, signins, webkit }
    }

    /// A page nobody sees, for Baaz to capture a project's screens with
    /// ([`crate::walks`]): the sessions' sign-ins, in no tab and no owner's.
    pub(crate) fn hidden_page(&self, window: &Window, cx: &mut Context<Self>) -> Entity<WebviewState> {
        self.new_page(BLANK, SignIns::Sessions, Some(window), &[], cx).state
    }

    fn build_tab_page(
        &mut self, id: TabId, window: Option<&Window>, scripts: &[chrome::FakePageScript], cx: &mut Context<Self>,
    ) -> Entity<WebviewState> {
        let url = self.browser.read(cx).tabs.get(id).map(|tab| tab.url.clone()).unwrap_or_default();
        let initial = if url.is_empty() { BLANK } else { &url };
        let signins = self.tab_signins(id, cx);
        let BuiltPage { state, signins, .. } = self.new_page(initial, signins, window, scripts, cx);
        self.browser.update(cx, |browser, cx| {
            browser.pages.browser_builds += 1;
            browser.adopt_page_in(id, state.clone(), signins, cx);
        });
        state
    }

    /// The webview for `key`, creating it on first use. `key` names an
    /// owner (a session id, or [`HOME_KEY`] for the person), and the page
    /// is that owner's active tab's — opening the tab first when the owner
    /// has none. A new page opens on the tab's URL; only an explicit
    /// person open (`focus_fresh`) takes the keyboard into a fresh blank
    /// URL field, so ⌘L is already where the person looks. Activation,
    /// restore and `browse:` steps pass `false`: the composer keeps focus.
    pub(super) fn browser_for(
        &mut self,
        key: &str,
        focus_fresh: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<WebviewState> {
        self.ensure_tabs_loaded(cx);
        let owner = self.browser.read(cx).tab_owner_for_key(key);
        let id = self.ensure_owner_tab(&owner, cx);
        self.settle_page_signins(id, cx);
        if let Some(state) = self.browser.read(cx).pages.states.get(&id).cloned() {
            self.register_tab_page(key, id, &state, cx);
            return state;
        }
        let fresh_blank = self.browser.read(cx).tabs.get(id).is_none_or(|tab| tab.url.is_empty() || tab.url == BLANK);
        let state = self.build_tab_page(id, Some(window), &[], cx);
        if focus_fresh && fresh_blank {
            let focus = state.read(cx).focus_handle().clone();
            window.focus(&focus, cx);
        }
        // The agent's `browser_*` tools act on this same state through the
        // socket service, keyed by session id: always the session's active
        // tab's page.
        self.register_tab_page(key, id, &state, cx);
        state
    }

    /// The page an agent's `browser_navigate` acts on, built (or reused) and
    /// registered under `session` whether or not the pane shows it:
    /// the pane builds a page only for the session on screen, standing open
    /// on the Page in Sessions, so an agent in a background session — or one
    /// working while the window is in Browse or the pane shows another
    /// view — had no page, and its tool waited out the job and said "the
    /// page did not answer". Never focused, never shown by this: the
    /// occlusion shows it only where its session's Page is on screen.
    pub(crate) fn ensure_agent_page(&mut self, session: &str, window: &mut Window, cx: &mut Context<Self>) {
        let _ = self.browser_for(session, false, window, cx);
    }

    /// Close the page the right pane shows (the Recent
    /// pages menu's "Close page"): the shown owner's active tab closes
    /// through [`Self::close_tab`], like a Browse ✕. A session with more
    /// pages shows the next; with none left the pane opens a fresh blank
    /// one ("No page yet"), which no page count counts.
    pub(crate) fn close_session_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.browser.read(cx).tabs_loaded {
            return;
        }
        let key = self.browser_key(cx);
        let owner = self.shown_tab_owner(cx);
        let space = self.browser.read(cx).owner_space(&owner);
        let Some(id) = self.browser.read(cx).tabs.active_of(&owner, space.as_deref()) else { return };
        self.close_tab(&key, id, window, cx);
    }

    /// The live webview the pane shows, when one already exists — the
    /// shown owner's active tab's page — never creating. The closing frame
    /// uses this: the page's last snapshot stays on screen while the column
    /// slides out instead of the "Opening the page" placeholder (B7).
    pub(crate) fn existing_browser(&self, cx: &gpui::App) -> Option<Entity<WebviewState>> {
        if !self.browser.read(cx).tabs_loaded {
            return None;
        }
        let owner = self.shown_tab_owner(cx);
        let space = self.browser.read(cx).owner_space(&owner);
        self.browser
            .read(cx)
            .tabs
            .active_of(&owner, space.as_deref())
            .and_then(|id| self.browser.read(cx).pages.states.get(&id).cloned())
    }


    /// Prepare the shown tab's webview ahead of the pane animating
    /// (B7): `toggle_right`/`show_right` call this when they land open on
    /// Browser, so the opening frame shows the page instead of paying the
    /// construction cost inside `render`. Only the scripted backend can be
    /// prepared without a window — see [`Self::prewarm_browser_in`] for the
    /// real webview, which the windowed open paths build instead. Never
    /// focuses: focus rides only on the person's own open through
    /// [`Self::ensure_browser_person`].
    pub(crate) fn prewarm_browser_if_needed(&mut self, cx: &mut Context<Self>) {
        // B2a-H2b: in Browse the pane never shows a page, so nothing
        // prewarms one for it — the centre builds its own on show.
        if crate::layout::Layout::get(cx).mode == crate::layout::Mode::Browse {
            return;
        }
        if !crate::layout::Layout::get(cx).right_open || crate::layout::right_kind(crate::layout::Layout::get(cx)) != RightKind::Browser
        {
            return;
        }
        if !crate::runtime::fake_browser() {
            return;
        }
        self.ensure_tabs_loaded(cx);
        let owner = self.shown_tab_owner(cx);
        let id = self.ensure_owner_tab(&owner, cx);
        self.settle_page_signins(id, cx);
        if self.browser.read(cx).pages.states.contains_key(&id) {
            return;
        }
        let state = self.build_tab_page(id, None, &[], cx);
        let key = self.browser_key(cx);
        self.register_tab_page(&key, id, &state, cx);
    }

    /// Build the real webview outside `render` (B7fix2): the open action's
    /// own construction, with the window in hand. Callers are the
    /// click/key handlers that land open on Browser, the deferred warmup
    /// behind [`crate::app::Harness::defer_browser_prewarm`], and the first
    /// signed-in frame. Never more than one webview per session (an
    /// existing one is reused), never focused: focus rides only on the
    /// person's own open through [`Self::ensure_browser_person`].
    pub(crate) fn prewarm_browser_in(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // B2a-H2b: like `prewarm_browser_if_needed` — no pane page in
        // Browse, so no prewarm for one.
        if crate::layout::Layout::get(cx).mode == crate::layout::Mode::Browse {
            return;
        }
        if !crate::layout::Layout::get(cx).right_open || crate::layout::right_kind(crate::layout::Layout::get(cx)) != RightKind::Browser
        {
            return;
        }
        let key = self.browser_key(cx);
        let owner = self.browser.read(cx).tab_owner_for_key(&key);
        let exists = self.browser.read(cx).tabs_loaded
            && self
                .browser
                .read(cx)
                .tabs
                .active_of(&owner, self.browser.read(cx).owner_space(&owner).as_deref())
                .is_some_and(|id| self.browser.read(cx).pages.states.contains_key(&id));
        if exists {
            return;
        }
        let _ = self.browser_for(&key, false, window, cx);
    }

    /// The webview the pane shows this frame, creating it on first use.
    /// The caller gates on pane-open-on-Browser, so activation, boot and
    /// every other kind never create a webview as a side effect; the
    /// `browse:` step and agent tools create through [`Self::browser_for`]
    /// directly instead. Focus rides only on the person's own open: the
    /// root's settle (else the pane's compose) consumes one armed
    /// `show_right`/`toggle_right` onto a blank page, and a restore leaves
    /// the composer's keyboard alone.
    /// Open a link's URL in Baaz's Browser pane (B9): the non-toggling
    /// open onto Browser, then the navigation. The scripted backend needs
    /// no window, so it navigates at once; the real webview navigates on
    /// the next render, when [`Self::ensure_browser_person`] consumes the
    /// pending URL with the window at hand. Never arms URL-field focus: a
    /// link is not the person's own open.
    pub(crate) fn open_url_in_browser(&mut self, url: String, cx: &mut Context<Self>) {
        self.open_right_on(RightKind::Browser, cx);
        // A person's own open earns URL-field focus; a link never does —
        // undo the arm `open_right_on` owes the person.
        self.browser.update(cx, |browser, _| browser.address.browser_url_focus_armed = false);
        if crate::runtime::fake_browser() {
            self.ensure_tabs_loaded(cx);
            let owner = self.shown_tab_owner(cx);
            let id = self.ensure_owner_tab(&owner, cx);
            let state = self.browser.read(cx).pages.states.get(&id).cloned().or_else(|| {
                self.prewarm_browser_if_needed(cx);
                self.browser.read(cx).pages.states.get(&id).cloned()
            });
            if let Some(state) = state {
                if state.read(cx).url().as_ref() != url.as_str() {
                    let title = state.read(cx).title().to_string();
                    state.update(cx, |state, _cx| state.navigate(&url));
                    if self.browser.update(cx, |browser, _| browser.tabs.set_url_title(id, &url, &title)) {
                        self.browser.update(cx, |browser, cx| browser.tabs_changed(cx));
                    }
                }
            } else {
                self.browser.update(cx, |browser, _| browser.address.browser_pending_url = Some(url));
            }
        } else {
            self.browser.update(cx, |browser, _| browser.address.browser_pending_url = Some(url));
        }
        cx.notify();
    }

    pub(crate) fn ensure_browser_person(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<WebviewState> {
        let focus = self.browser.update(cx, |browser, _| std::mem::take(&mut browser.address.browser_url_focus_armed));
        let key = self.browser_key(cx);
        // B7fix: the toggle prewarms the webview before the frame, so the
        // creation-time focus inside `browser_for` no longer fires on a
        // by-hand open — the state already exists by render. Honor the armed
        // focus on the prewarmed blank page here instead. Restores never arm
        // it, so they still leave the composer's keyboard alone, and an
        // armed open onto a navigated page still does not steal focus.
        let owner = self.browser.read(cx).tab_owner_for_key(&key);
        let existed = self.browser.read(cx).tabs_loaded
            && self
                .browser
                .read(cx)
                .tabs
                .active_of(&owner, self.browser.read(cx).owner_space(&owner).as_deref())
                .is_some_and(|id| self.browser.read(cx).pages.states.contains_key(&id));
        let state = self.browser_for(&key, focus, window, cx);
        if focus && existed && state.read(cx).url() == BLANK {
            let focus_handle = state.read(cx).focus_handle().clone();
            window.focus(&focus_handle, cx);
        }
        // A link's pending URL lands here on the next render (B9): the
        // event had no window, so the navigation waited for one. Consumed
        // once — later frames reuse the navigated page.
        if let Some(url) = self.browser.update(cx, |browser, _| browser.address.browser_pending_url.take()) {
            if state.read(cx).url().as_ref() != url.as_str() {
                state.update(cx, |state, _cx| state.navigate(&url));
            }
        }
        state
    }

    /// Build (or reuse) the live page for `id` and register it under `key`.
    /// Showing a discarded tab again recreates its page at its URL.
    pub(crate) fn ensure_tab_page(
        &mut self,
        key: &str,
        id: TabId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<WebviewState> {
        self.settle_page_signins(id, cx);
        if let Some(state) = self.browser.read(cx).pages.states.get(&id).cloned() {
            self.register_tab_page(key, id, &state, cx);
            return state;
        }
        // The `--steps` capture seam: queued scripts land on the fresh
        // scripted backend before it is boxed, then drain through the real
        // poll path. Production never queues, so this takes nothing.
        let scripts = self.browser.update(cx, |browser, _| std::mem::take(&mut browser.fake_scripts));
        let state = self.build_tab_page(id, Some(window), &scripts, cx);
        self.register_tab_page(key, id, &state, cx);
        state
    }

    /// A page screenshot's `bytes`, toward a composer: the
    /// active session's when it is on screen, else the "Add to which
    /// session?" picker — never a composer the person cannot see. The
    /// chip keeps a durable copy under temp/attachments.
    pub(crate) fn attach_browser_screenshot(&mut self, bytes: Vec<u8>, window: &mut Window, cx: &mut Context<Self>) {
        self.send_parcel(Parcel::Screenshot { name: "browser-screenshot".to_owned(), bytes }, window, cx);
    }

    /// One [`WebviewIntent`]: what the pane asks the app to do. Screenshots
    /// and annotations land in a composer draft as attachments and text —
    /// the visible one, else the session the person picks
    /// ([`Self::send_parcel`]); nothing here ever auto-sends.
    pub(crate) fn handle_browser_intent(
        &mut self,
        intent: WebviewIntent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match intent {
            // The page's own address field took the keyboard as it opened;
            // moving it to the pane here left a typed address going nowhere
            //.
            WebviewIntent::FocusUrl => {}
            WebviewIntent::Screenshot => {
                let key = self.browser_key(cx);
                let state = self.browser_for(&key, false, window, cx);
                state.update(cx, |state, _cx| state.capture());
                match state.read(cx).screenshot().map(<[u8]>::to_vec) {
                    Some(bytes) => self.attach_browser_screenshot(bytes, window, cx),
                    None => {
                        self.browser.update(cx, |browser, _| browser.reads.shot_pending.insert(key));
                    }
                }
            }
            WebviewIntent::Annotate(_) => {}
            // the Page's nav row: its tab — the centre's in
            // Browse, else the Page pane's.
            WebviewIntent::SendPage | WebviewIntent::KeepTab => {
                let tab = if crate::layout::Layout::get(cx).mode == crate::layout::Mode::Browse {
                    self.browser.read(cx).browse_centre_shown(cx)
                } else {
                    self.pane_tab(cx)
                };
                if let Some(tab) = tab {
                    if intent == WebviewIntent::SendPage {
                        self.send_tab_page(tab, false, window, cx);
                    } else {
                        self.keep_tab(tab, cx);
                    }
                }
            }
            // The nav row's "Open in Browse": the address, as the person's
            // own tab (docs/90 12.7).
            WebviewIntent::OpenInBrowse => self.open_page_in_browse(window, cx),
            WebviewIntent::SendAnnotations {
                annotations,
                screenshot,
                url,
                pins,
                page_size,
            } => {
                // The notes' own page: the centre's in Browse, else the
                // pane's. It empties once they land.
                let page = if crate::layout::Layout::get(cx).mode == crate::layout::Mode::Browse {
                    self.browse_centre_state(cx)
                } else {
                    let key = self.browser_key(cx);
                    Some(self.browser_for(&key, false, window, cx))
                };
                let notes = NotesParcel { annotations, screenshot, url, pins, page_size, page: page.map(|page| page.downgrade()) };
                self.send_parcel(Parcel::Annotations(Box::new(notes)), window, cx);
            }
        }
    }


    #[cfg(feature = "probe")]
    /// Rebuild the shown tab's page, consuming queued fake-backend scripts
    /// (the `--steps` capture seam; production never queues). Answers
    /// whether a page was rebuilt.
    pub(super) fn rebuild_shown_browse_page(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.ensure_tabs_loaded(cx);
        let Some(id) = self.browser.read(cx).browse_centre_shown(cx) else { return false };
        self.release_page(id, cx);
        self.ensure_tab_page(HOME_KEY, id, window, cx);
        true
    }
}

impl BrowserView {
    /// Start a fetch for every tab favicon not yet asked for this launch
    /// ([`favicons`]); each landing repaints the sidebar through the
    /// favicon generation in its key.
    pub(super) fn fetch_favicons(&mut self, cx: &mut Context<Self>) {
        let wanted: Vec<String> = self.tabs.tabs.iter().filter_map(|tab| tab.favicon.clone()).collect();
        for url in wanted {
            if !self.favicons.needs_fetch(&url) {
                continue;
            }
            let fetch_url = url.clone();
            let task = cx.background_executor().spawn(async move { favicons::fetch(&fetch_url) });
            cx.spawn(async move |this, cx| {
                let path = task.await;
                let _ = this.update(cx, |this, cx| {
                    this.favicons.landed(url, path);
                    cx.notify();
                });
            })
            .detach();
        }
    }
    /// Drain popups and "open in new tab" requests for every live tab, on
    /// the page reconcile (a page reports its popup as a change): each becomes a new tab right after its opener, with the
    /// opener's owner and space, wrapping the given backend for popups — a
    /// fresh tab at that URL for open requests. Only the tab on screen may
    /// bring its popups forward — Browse's centre tab, or in Sessions the
    /// Page's live tab (A-017: a link on the Page made a tab the Page never
    /// showed) — a foreground ask from any other opener lands in the
    /// background instead.
    ///
    /// Answers whether any tab was placed. Each placement redraws the view,
    /// so the root's next render pushes the new row into the cached
    /// sidebar's facts (`Harness::compose_sidebar`): a
    /// popup drained only by the frame waited for the next input —
    /// ⌘-click and the menu's "Open Link in New Tab" showed nothing until
    /// the person clicked again (owner, 9 Nov).
    /// The tab whose popups may come forward: Browse's centre tab, else the
    /// tab the last frame showed live on the Page (never a page under a
    /// cover, and never a background session's agent page).
    fn shown_for_popups(&self, cx: &gpui::App) -> Option<TabId> {
        if crate::layout::Layout::get(cx).mode == crate::layout::Mode::Browse {
            return self.browse_centre_shown(cx);
        }
        let shown = self.occlusion.shown();
        shown.pane.filter(|_| shown.pane_live)
    }

    pub(super) fn drain_browse_popups(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.tabs_loaded {
            return false;
        }
        let mut placed_any = false;
        let shown = self.shown_for_popups(cx);
        let openers: Vec<TabId> = self.pages.states.keys().copied().collect();
        for opener in openers {
            let Some(state) = self.pages.states.get(&opener).cloned() else { continue };
            let popups = state.update(cx, |state, _| state.take_popup_backends());
            for (url, foreground, backend) in popups {
                let foreground = chrome::popup_foreground(foreground, opener, shown);
                let Some(id) = chrome::place_popup_tab(&mut self.tabs, opener, &url, foreground) else { continue };
                let page = cx.new(|cx| WebviewState::new(annotation_bridge(backend), cx));
                // The engine opened it in its opener's profile.
                match self.pages.page_signins.get(&opener).cloned() {
                    Some(signins) => self.adopt_page_in(id, page, signins, cx),
                    None => self.adopt_page(id, page, cx),
                }
                self.find_strips.remove(id);
                self.tabs_changed(cx);
                placed_any = true;
            }
            let opens = state.update(cx, |state, _| state.take_open_requests());
            for (url, foreground) in opens {
                let asked = foreground;
                let foreground = chrome::popup_foreground(foreground, opener, shown);
                let before = self.tabs.get(opener).and_then(|tab| self.tabs.active_of(&tab.owner, tab.space.as_deref()));
                let placed = chrome::place_popup_tab(&mut self.tabs, opener, &url, foreground);
                let after = self.tabs.get(opener).and_then(|tab| self.tabs.active_of(&tab.owner, tab.space.as_deref()));
                crate::baaz_log!(
                    "browse: open request {} from tab {} (asked foreground={asked}, shown={:?}) → tab {:?}, active {:?} → {:?}",
                    crate::log::log_url(&url), opener.0, shown.map(|id| id.0), placed.map(|id| id.0), before.map(|id| id.0), after.map(|id| id.0)
                );
                if placed.is_some() {
                    self.tabs_changed(cx);
                    placed_any = true;
                }
            }
        }
        placed_any
    }


    /// Whether this session key has a live page: its active tab's state
    /// exists. The existing pane tests pin boot and switch on this.
    #[cfg(feature = "probe")]
    #[cfg(test)]
    pub(crate) fn session_has_page(&self, session_id: &str) -> bool {
        self.session_page(session_id).is_some()
    }


    /// The session's live page: its active tab's state, when built. The
    /// existing pane tests reach the session's page through this instead
    /// of the tab-keyed registry.
    #[cfg(feature = "probe")]
    #[cfg(test)]
    pub(crate) fn session_page(&self, session_id: &str) -> Option<Entity<WebviewState>> {
        let owner = Owner::Session(session_id.to_owned());
        self.tabs.active_of(&owner, None).and_then(|id| self.pages.states.get(&id).cloned())
    }
}
