//! The Browse reconciliation (task 4.5): the centre page's geometry, and the
//! page reconcile that follows every live page.
//!
//! The reconcile runs from observation, never from render (task 4.5b, audit
//! F13/F19): the view observes each `WebviewState` it holds
//! ([`BrowserView::adopt_page`]), and a page's change runs
//! [`BrowserView::reconcile_pages`] — tab URLs, titles and favicons with the
//! debounced tabs write, history and page words, the ad-box cosmetics,
//! back/forward, popups, downloads, permissions. Its wake-ups for what no
//! page reports (the dwell, the cosmetics' second pass, answers still out on
//! a hidden page, the discard sweep, the done task folders) are timers the
//! view owns. The root's half — link gestures,
//! screenshots for the composer, the discard's tool registry, the done task
//! folders — runs on the view's [`BrowserEvent`]
//! ([`Harness::on_browser_event`]). Which page shows, and what covers it, is
//! decided per frame by the one occlusion owner (`occlusion.rs`).

use super::*;
use crate::layout::LayoutGlobal as _;

/// How many pages of the sessions' own tabs stay alive at once
/// ([`Harness::sleep_old_session_pages`]).
pub(crate) const LIVE_SESSION_PAGES: usize = 12;

impl Harness {

    /// Whether the centre's tab itself is blank (its stored URL): a tab
    /// mid-way through its first navigation is not, even while its live
    /// page still reports `about:blank`.
    pub(crate) fn browse_centre_tab_blank(&self, cx: &gpui::App) -> bool {
        self.browser.read(cx).browse_centre_tab_blank(cx)
    }

    /// The Browse centre's live page, when one already exists — the
    /// shown tab's state — never creating. The mouse-down hand-back
    /// reads this instead of the pane's page while in Browse.
    pub(crate) fn browse_centre_state(&self, cx: &gpui::App) -> Option<Entity<WebviewState>> {
        self.browser.read(cx).browse_centre_state(cx)
    }

    /// The open terminal dock's height in window pixels, else zero
    /// (B2a-H2b): the one height behind the centre rect, the occlusion's
    /// dock bounds and the mouse-down hand-back — computed once here,
    /// reused everywhere, so the three can never disagree.
    pub(super) fn open_dock_height_px(&self, window: &Window, cx: &gpui::App) -> Pixels {
        // The dock under the composer only: a terminal in the right pane
        // takes none of the centre's height.
        if !crate::layout::Layout::get(cx).dock_open() {
            return gpui::px(0.0);
        }
        // The centre column runs the window's height (the flat shell has
        // no inset).
        let centre_height = f32::from(window.bounds().size.height).max(0.0);
        let want =
            crate::layout::Layout::get(cx).terminal_height.unwrap_or(crate::terminal::DOCK_DEFAULT_HEIGHT);
        gpui::px(crate::terminal::clamp_dock_height(want, centre_height))
    }

    /// The Browse centre column's rect for the window's `content` box:
    /// past the sidebar when open, short of the right pane when open,
    /// above the open dock. The dock stacks below the centre in the
    /// same `v_flex` — beside it, never over it — so its height
    /// subtracts here, and the column the `webview_pane` fills is
    /// exactly this rect.
    pub(super) fn browse_centre_content_rect(&self, content: Bounds<Pixels>, window: &Window, cx: &gpui::App) -> Bounds<Pixels> {
        let sidebar = if crate::layout::Layout::get(cx).sidebar_open {
            gpui::px(self.sidebar_width(cx))
        } else {
            gpui::px(0.0)
        };
        let right = if crate::layout::Layout::get(cx).right_open {
            gpui::px(self.right_width(cx))
        } else {
            gpui::px(0.0)
        };
        browser_centre_bounds(content, sidebar, right, self.open_dock_height_px(window, cx))
    }

    /// The Browse centre page's rect for the window's `content` box: the
    /// whole column above — the centre page draws with
    /// [`WebviewPane::without_nav`](aui_webview::WebviewPane::without_nav),
    /// so no nav row offsets it. The single source behind placement and
    /// release: the frame's occlusion stores it ([`BrowserView::occlude`],
    /// [`BrowserView::centre_page_rect`]) and the mouse-down
    /// hand-back reads the stored rect, so the slide — a translate
    /// inside the clipped sidebar, which moves no column — changes
    /// nothing either side computes.
    pub(super) fn browse_centre_page_rect(&self, content: Bounds<Pixels>, window: &Window, cx: &gpui::App) -> Bounds<Pixels> {
        // Flat: the page is the centre column edge to edge —
        // between the sidebar column and the right column, the dock below
        // it inside the column.
        if !self.settings_open(cx) {
            let sidebar = if crate::layout::Layout::get(cx).sidebar_open { gpui::px(self.sidebar_width(cx)) } else { gpui::px(0.0) };
            let mut right = if crate::layout::Layout::get(cx).right_open { gpui::px(self.right_width(cx)) } else { gpui::px(0.0) };
            // The docked agent column takes its strip beside the page (R3):
            // the page gives it up rather than sitting under it (the card
            // window puts the column 6 past the page's right edge).
            if crate::layout::Layout::get(cx).mode == crate::layout::Mode::Browse && self.browser.read(cx).agent.agent_window.card_ui == crate::app::agent_window::CardUi::Column {
                right += gpui::px(crate::app::agent_window::COLUMN_W + 6.0);
            }
            return column_page_rect(content, sidebar, right, self.open_dock_height_px(window, cx));
        }
        self.browse_centre_content_rect(content, window, cx)
    }

    /// The Browse centre's page (B2a-H2b): the current project's person
    /// tab, when one is open — never creating. Tab creation lives on
    /// the events that need it (entering Browse, closing the last
    /// person tab, the New-tab affordances), never in render: with no
    /// tab the centre draws its empty state instead. The page is built
    /// here, where the centre shows it — the centre twin of
    /// [`Self::browser_for`].
    pub(crate) fn browse_centre_page(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<WebviewState>> {
        self.ensure_tabs_loaded(cx);
        let id = self.browser.read(cx).browse_centre_shown(cx)?;
        Some(self.ensure_tab_page(HOME_KEY, id, window, cx))
    }

    /// Drop hidden tabs' live pages. On the sweep (`force` false) only
    /// tabs idle past the timeout go; `tab-discard-now` forces every hidden
    /// page at once. Audible pages, pinned tabs and the agent's active
    /// tabs are always spared; the shown tabs — the pane's and Browse's
    /// centre — are never candidates. Showing a dropped tab again
    /// rebuilds its page at its URL. The agent tools' registry is the
    /// root's, so the root drops the registrations.
    pub(super) fn discard_hidden_tabs(
        &mut self,
        force: bool,
        shown: Option<TabId>,
        centre: Option<TabId>,
        cx: &mut Context<Self>,
    ) {
        let dropped = self.browser.read(cx).hidden_pages_to_discard(force, shown, centre, cx);
        for id in dropped {
            self.release_page(id, cx);
        }
    }

    /// Release a live page and its tool registrations. The caller owns the
    /// tab's lifetime and may leave its address to rebuild later.
    pub(crate) fn release_page(&mut self, id: TabId, cx: &mut Context<Self>) {
        let page = self.browser.update(cx, |browser, _| browser.forget_live_page(id));
        self.terminal_service.page_tools.unregister_tab_page(id.0, page.as_ref());
    }

    pub(crate) fn forget_browser_sessions(&mut self, sessions: &[String], drop_tabs: bool, cx: &mut Context<Self>) {
        let tabs: Vec<TabId> = self.browser.read(cx).tabs.tabs.iter()
            .filter(|tab| matches!(&tab.owner, Owner::Session(id) if sessions.contains(id)))
            .map(|tab| tab.id)
            .collect();
        for &id in &tabs {
            self.release_page(id, cx);
        }
        self.browser.update(cx, |browser, cx| browser.forget_sessions(sessions, &tabs, drop_tabs, cx));
    }

    /// Keep at most [`LIVE_SESSION_PAGES`] of the sessions' own pages
    /// alive. One research turn opened 129, each a process of its own: 14 GB.
    /// The ones unused longest go to sleep; their tabs stay, and a tool that
    /// names one, or the person opening it, builds it again at its address.
    /// A page on screen, making sound, pinned, a session's current one or one
    /// a tool is at work on is never put to sleep.
    pub(super) fn sleep_old_session_pages(&mut self, cx: &mut Context<Self>) {
        let shown = self.browser.read(cx).occlusion.shown();
        let dropped = {
            let browser = self.browser.read(cx);
            let current: HashSet<TabId> = browser.agent.agent_tabs.values().copied().collect();
            let mut live = 0usize;
            let mut idle: Vec<(Option<std::time::Instant>, TabId)> = Vec::new();
            for (id, state) in &browser.pages.states {
                let Some(tab) = browser.tabs.get(*id).filter(|tab| matches!(tab.owner, Owner::Session(_))) else { continue };
                live += 1;
                let kept = Some(*id) == shown.pane || Some(*id) == shown.centre || tab.pinned || current.contains(id);
                if !kept && !state.read(cx).audible() && !self.terminal_service.page_tools.tab_busy(id.0) {
                    idle.push((self.terminal_service.page_tools.tab_used(id.0), *id));
                }
            }
            idle.sort_by_key(|(used, id)| (*used, id.0));
            idle.truncate(live.saturating_sub(LIVE_SESSION_PAGES));
            idle.into_iter().map(|(_, id)| id).collect::<Vec<_>>()
        };
        for id in dropped {
            self.release_page(id, cx);
        }
    }

    /// One event from the Browse view, mapped to the root's own method.
    pub(crate) fn on_browser_event(
        &mut self,
        _browser: &Entity<BrowserView>,
        event: &BrowserEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            BrowserEvent::PagesChanged => self.reconcile_browser_root(window, cx),
            BrowserEvent::DiscardDue => {
                let shown = self.browser.read(cx).occlusion.shown();
                self.discard_hidden_tabs(false, shown.pane, shown.centre, cx);
                self.browser.update(cx, |browser, cx| browser.arm_discard(cx));
            }
            BrowserEvent::DoneTasksDue => self.close_done_task_tabs(cx),
            BrowserEvent::CentreSwitched { left, shown } => self.apply_find_resync(*left, *shown, window, cx),
            BrowserEvent::SplitFocus(id) => self.select_browse_sidebar_tab(*id, window, cx),
            BrowserEvent::PageRectMoved => {}
            BrowserEvent::PageTookKeyboard => {
                if let Some(target) = self.browser.read(cx).sidebar_drag.browse_naming.clone() {
                    let text = self.rename_input(cx).read(cx).value().to_string();
                    self.leave_browse_name(target, &text, cx);
                }
            }
        }
        // The pages, the find strip and the page's rect are what the floats
        // over the page show and anchor to.
        self.queue_floats(cx);
    }

    /// The root's half of the page reconcile (see the module doc): what
    /// the live pages changed that only the root can act on.
    fn reconcile_browser_root(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // ⌘-, ⇧- and ⌥-clicks the page script reported: new tabs, a Peek,
        // a Split (the Peek and Split build their page with the window).
        self.drain_link_gestures(window, cx);
        // docs/90 8.9: a download that ended in a session's Page.
        self.report_session_downloads(cx);
        // A Screenshot whose bytes were not there yet goes on arrival.
        // Pending captures key to the tab they were taken on
        // ([`screenshot_tab_key`]): the bytes go only while that tab still
        // shows, so a switch can never misattribute them — to the visible
        // composer, else through the "Add to which session?" picker
        //.
        let active_key = self.browser_key(cx);
        let shown_now = self.browser.read(cx).browse_centre_shown(cx);
        let pending: Vec<String> = self.browser.read(cx).reads.shot_pending.iter().cloned().collect();
        for key in pending {
            if let Some(id) = screenshot_tab_id(&key) {
                let ready = self
                    .browser
                    .read(cx)
                    .pages.states
                    .get(&id)
                    .and_then(|state| state.read(cx).screenshot().map(<[u8]>::to_vec));
                if let Some(bytes) = ready {
                    if shown_now == Some(id) {
                        self.browser.update(cx, |browser, _| browser.reads.shot_pending.remove(&key));
                        self.attach_browser_screenshot(bytes, window, cx);
                    }
                }
                continue;
            }
            let owner = self.browser.read(cx).tab_owner_for_key(&key);
            let space = self.browser.read(cx).owner_space(&owner);
            let bytes = self
                .browser
                .read(cx)
                .tabs
                .active_of(&owner, space.as_deref())
                .and_then(|id| self.browser.read(cx).pages.states.get(&id))
                .and_then(|state| state.read(cx).screenshot().map(<[u8]>::to_vec));
            if let Some(bytes) = bytes {
                if key == active_key {
                    self.browser.update(cx, |browser, _| browser.reads.shot_pending.remove(&key));
                    self.attach_browser_screenshot(bytes, window, cx);
                }
            }
        }
        // Long-hidden pages drop their native views (but keep their tabs);
        // the shown tabs are never candidates.
        let shown = self.browser.read(cx).occlusion.shown();
        self.discard_hidden_tabs(false, shown.pane, shown.centre, cx);
        self.browser.update(cx, |browser, cx| browser.arm_discard(cx));
        // Task folders done for 15 minutes close their tabs (R3).
        self.close_done_task_tabs(cx);
        // The person's first page loaded in front in Browse raises the
        // one-time default-browser offer.
        if crate::layout::Layout::get(cx).onboarding.default_browser == crate::layout::Once::NotYet {
            let browser = self.browser.read(cx);
            let person_page_loaded = shown_now.is_some_and(|id| {
                browser.tabs.get(id).is_some_and(|tab| matches!(tab.owner, Owner::Person))
                    && browser.pages.states.get(&id).is_some_and(|state| {
                        let page = state.read(cx);
                        !page.loading() && history::recordable(page.url().as_ref())
                    })
            });
            if person_page_loaded {
                self.note_browse_used(cx);
            }
        }
    }
}

impl BrowserView {
    /// The Browse centre's shown tab, when Browse shows one (B2a-H2): the
    /// session tab it holds, else the current space's person-tab page. `None`
    /// in Sessions mode, before the tabs load, or with no tab yet.
    pub(crate) fn browse_centre_shown(&self, cx: &gpui::App) -> Option<TabId> {
        if crate::layout::Layout::get(cx).mode != crate::layout::Mode::Browse || !self.tabs_loaded {
            return None;
        }
        // A session-owned tab the centre holds: ownership never moves, and
        // any person-tab select clears it back to the space's own tab.
        if let Some(id) = self.sidebar_drag.browse_session_tab {
            if self.tabs.get(id).is_some_and(|tab| matches!(tab.owner, Owner::Session(_))) {
                return Some(id);
            }
        }
        let space = self.browse_space();
        self.tabs.active_of(&Owner::Person, space.as_deref())
    }

    /// [`Self::adopt_page`] for a page built in `signins`.
    pub(crate) fn adopt_page_in(&mut self, id: TabId, state: Entity<WebviewState>, signins: baaz_browser_core::signins::SignIns, cx: &mut Context<Self>) {
        self.pages.page_signins.insert(id, signins);
        self.adopt_page(id, state, cx);
    }

    /// Take `state` as tab `id`'s live page and follow it: every change the
    /// page reports runs [`Self::reconcile_pages`], frame or no frame. The
    /// one way a page joins [`Self::states`], and redrawn here: the centre
    /// (and the root, which reads this view every frame) shows the new page.
    pub(crate) fn adopt_page(&mut self, id: TabId, state: Entity<WebviewState>, cx: &mut Context<Self>) {
        self.pages.page_watch.insert(id, cx.observe(&state, |this, _, cx| this.reconcile_pages(cx)));
        self.pages.states.insert(id, state);
        // A page built at its URL has nothing to report yet: reconcile it
        // once on the next turn, so it reaches its tab and history now.
        self.reconcile_soon(cx);
        cx.notify();
    }

    /// Run the page reconcile on the next turn (once, however many ask).
    fn reconcile_soon(&mut self, cx: &mut Context<Self>) {
        if self.pages.reconcile_queued {
            return;
        }
        self.pages.reconcile_queued = true;
        cx.spawn(async move |this, cx| {
            let _ = this.update(cx, |this, cx| {
                this.pages.reconcile_queued = false;
                this.reconcile_pages(cx);
            });
        })
        .detach();
    }

    /// Open `peek` over the centre and follow its page like a tab's: a link
    /// gesture inside the Peek drains on the page's change.
    pub(crate) fn adopt_peek(&mut self, peek: peek_split::Peek, cx: &mut Context<Self>) {
        self.peek_split.peek_watch = Some(cx.observe(&peek.state, |this, _, cx| this.reconcile_pages(cx)));
        self.peek_split.peek = Some(peek);
    }

    /// The page reconcile (see the module doc): pull the live pages into
    /// their tabs and the feature state that follows them, then tell the
    /// root ([`BrowserEvent::PagesChanged`]). Runs on a page's change and
    /// on the view's own timers — never from render. No SQLite here: the
    /// history and page words queue to the `browser.db` worker.
    pub(crate) fn reconcile_pages(&mut self, cx: &mut Context<Self>) {
        if !self.tabs_loaded {
            return;
        }
        // Live pages report into their tabs — debounced to actual changes,
        // never one write per poll.
        let live: Vec<(TabId, String, String, Option<String>)> = self
            .pages.states
            .iter()
            .map(|(id, state)| {
                let page = state.read(cx);
                (*id, page.url().to_string(), page.title().to_string(), page.favicon().map(|url| url.to_string()))
            })
            .collect();
        let mut tabs_dirty = false;
        for (id, url, title, favicon) in &live {
            if self.tabs.set_url_title(*id, url, title) {
                tabs_dirty = true;
            }
            if let Some(favicon) = favicon {
                if self.tabs.set_favicon(*id, favicon) {
                    tabs_dirty = true;
                }
            }
        }
        self.fetch_favicons(cx);
        self.record_history(&live, cx);
        self.zoom_new_sites(&live, cx);
        // B2a-H5: popups become tabs (foreground ones select, so the centre
        // follows) and downloads stamp their start for the popover's
        // estimates.
        if self.drain_browse_popups(cx) {
            tabs_dirty = true;
        }
        self.prune_split();
        if self.stamp_browse_downloads(cx) {
            tabs_dirty = true;
        }
        // Asks with a kept answer answer themselves; background asks mark
        // their rows while in Browse.
        let in_browse = crate::layout::Layout::get(cx).mode == crate::layout::Mode::Browse;
        let centre = self.browse_centre_shown(cx);
        self.route_browse_permissions(centre, in_browse, cx);
        if tabs_dirty {
            // The sidebar's rows and the header read the tabs: it redraws.
            self.tabs_changed(cx);
        }
        cx.emit(BrowserEvent::PagesChanged);
    }

    /// Run the page reconcile again after `wait` unless an earlier run is
    /// already due: what no page reports on its own (the dwell, the
    /// cosmetics' second pass, an answer from a hidden page) comes due here.
    pub(super) fn reconcile_after(&mut self, wait: std::time::Duration, cx: &mut Context<Self>) {
        let due = std::time::Instant::now() + wait;
        if self.pages.reconcile_timer.as_ref().is_some_and(|(at, _)| *at <= due) {
            return;
        }
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            let _ = this.update(cx, |this, cx| {
                this.pages.reconcile_timer = None;
                this.reconcile_pages(cx);
            });
        });
        self.pages.reconcile_timer = Some((due, task));
    }

    /// Ad blocking's element hiding (owner, 12 Nov: blocked ads left empty
    /// boxes): each loaded http(s) page is scanned for its classes and ids
    /// once it stops loading, and again 2.5 s later for slots filled in late;
    /// the matching rules go in as one stylesheet. Cheap: a map look-up per
    /// live tab.
    fn adblock_cosmetics(&mut self, live: &[(TabId, String, String, Option<String>)], cx: &mut Context<Self>) {
        const SECOND_PASS: std::time::Duration = std::time::Duration::from_millis(2_500);
        let now = std::time::Instant::now();
        for (id, url, ..) in live {
            if !(url.starts_with("https://") || url.starts_with("http://")) {
                continue;
            }
            let Some(state) = self.pages.states.get(id).cloned() else { continue };
            if state.read(cx).loading() || self.reads.cosmetic_reads.values().any(|(tab, _)| tab == id) {
                continue;
            }
            let pass = match self.reads.cosmetic_pass.get(id) {
                Some((seen, n, _)) if seen == url && *n >= 2 => continue,
                Some((seen, 1, first)) if seen == url => {
                    let since = now.duration_since(*first);
                    if since < SECOND_PASS {
                        // No page reports the second pass coming due.
                        self.reconcile_after(SECOND_PASS - since + std::time::Duration::from_millis(200), cx);
                        continue;
                    }
                    2
                }
                Some((seen, ..)) if seen == url => continue,
                _ => 1,
            };
            let first = if pass == 1 { now } else { self.reads.cosmetic_pass.get(id).map_or(now, |p| p.2) };
            self.reads.cosmetic_pass.insert(*id, (url.clone(), pass, first));
            let request = self.reads.next_text_read;
            self.reads.next_text_read += 1;
            self.reads.cosmetic_reads.insert(request, (*id, url.clone()));
            state.update(cx, |state, _| state.eval_with_result(request, adblock::COSMETIC_SCAN_JS));
            // A shown page reports its answer (it notifies); a hidden one
            // does not, so collect it on the view's own wake-up.
            self.reconcile_after(std::time::Duration::from_millis(1_200), cx);
        }
    }

    /// R4 history: every person tab's page becomes a visit, a
    /// late title updates it, and the page in front gives up its words once
    /// it has stayed [`history::DWELL_MS`]. A session's tabs never record.
    /// Runs from the page reconcile, so it must stay cheap: map lookups, and
    /// a write queued to the `browser.db` worker ([`super::data`]) only when
    /// a page or title changed — never a SQLite call here.
    fn record_history(&mut self, live: &[(TabId, String, String, Option<String>)], cx: &mut Context<Self>) {
        let now = tabs::history_now_ms();
        let front = self.pages.last_centre_shown;
        let mut changed = false;
        let mut want: Vec<(TabId, String, String)> = Vec::new();
        let writer = self.data.read(cx).writer();
        for (id, url, title, _) in live {
            let person = matches!(self.tabs.get(*id).map(|tab| &tab.owner), Some(Owner::Person));
            let before = self.recorder.url_of(*id).map(str::to_owned);
            let note = self.recorder.observe(&writer, *id, person, url, title, front == Some(*id), now);
            // Only a page history keeps is a change: an unrecordable page
            // (a blank tab) is forgotten by the recorder on every pass, and
            // must not ask the Field's history again each time (its answer
            // lands and redraws: task 4.5).
            if before.as_deref() != Some(url.as_str()) && person && history::recordable(url) {
                changed = true;
            }
            if note == history::Note::WantText {
                want.push((*id, url.clone(), title.clone()));
            }
        }
        if changed {
            self.data.read(cx).history_changed();
        }
        for (id, url, title) in want {
            let Some(state) = self.pages.states.get(&id).cloned() else { continue };
            let request = self.reads.next_text_read;
            self.reads.next_text_read += 1;
            crate::baaz_log!("history: reading the words of {}", crate::log::log_url(&url));
            self.reads.text_reads.insert(request, (id, url, title));
            // The page in front answers on its poll and notifies, which
            // runs this reconcile again to collect the words.
            state.update(cx, |state, _| state.eval_with_result(request, history::PAGE_TEXT_JS));
        }
        self.adblock_cosmetics(live, cx);
        // Answers: keep the words if the tab is still on that page. One
        // drain serves every script Baaz runs here (page words, ad-box
        // scans, stylesheet installs): taking a page's answers takes all of
        // them, so each is routed by its request id, never dropped.
        let pending = !self.reads.text_reads.is_empty() || !self.reads.cosmetic_reads.is_empty() || !self.reads.cosmetic_injects.is_empty() || !self.reads.selection_reads.is_empty();
        if pending {
            let states: Vec<(TabId, Entity<WebviewState>)> = self.pages.states.iter().map(|(id, state)| (*id, state.clone())).collect();
            for (id, state) in states {
                let waiting = self.reads.text_reads.values().any(|(tab, _, _)| *tab == id)
                    || self.reads.cosmetic_reads.values().any(|(tab, _)| *tab == id)
                    || self.reads.selection_reads.values().any(|tab| *tab == id)
                    || self.reads.cosmetic_injects.values().any(|tab| *tab == id);
                if !waiting {
                    continue;
                }
                let answers = state.update(cx, |state, _| state.take_eval_results());
                for (request, answer) in answers {
                    if self.reads.cosmetic_injects.remove(&request).is_some() {
                        continue;
                    }
                    if let Some(tab) = self.reads.selection_reads.remove(&request) {
                        if tab == id {
                            self.land_selection(tab, answer, cx);
                        }
                        continue;
                    }
                    if let Some((tab, url)) = self.reads.cosmetic_reads.remove(&request) {
                        if tab == id {
                            self.land_cosmetic_scan(id, &state, &url, answer, cx);
                        }
                        continue;
                    }
                    let Some((tab, url, title)) = self.reads.text_reads.remove(&request) else { continue };
                    // The words were asked for while the tab showed `url`;
                    // a navigation since does not make them another page's.
                    if tab != id {
                        continue;
                    }
                    if answer.is_err() {
                        crate::baaz_log!("history: no words for {}", crate::log::log_url(&url));
                    }
                    if let Ok(text) = answer {
                        let text: String = serde_json::from_str(&text).unwrap_or(text);
                        crate::baaz_log!("history: kept {} characters of {}", text.len(), crate::log::log_url(&url));
                        self.data.update(cx, |data, _| data.set_text(&url, &title, &text));
                    }
                }
            }
        }
        // No page reports its dwell: wake once when the page in front has
        // stayed long enough, so its words are kept without input.
        if let Some(id) = front {
            let url = live.iter().find(|(tab, ..)| *tab == id).map(|(_, url, ..)| url.clone());
            if let Some(url) = url.filter(|url| history::recordable(url)) {
                if self.reads.dwell_armed.as_ref() != Some(&(id, url.clone())) {
                    self.reads.dwell_armed = Some((id, url));
                    self.reconcile_after(std::time::Duration::from_millis(history::DWELL_MS + 250), cx);
                }
            }
        }
    }

    /// A scan answered: install the stylesheet its classes and ids earn.
    fn land_cosmetic_scan(&mut self, id: TabId, state: &Entity<WebviewState>, url: &str, answer: Result<String, String>, cx: &mut gpui::App) {
        let Ok(text) = answer else { return };
        // The script returns a JSON string; the channel may wrap it once more.
        let text: String = serde_json::from_str(&text).unwrap_or(text);
        #[derive(serde::Deserialize)]
        struct Scan {
            #[serde(default)]
            c: Vec<String>,
            #[serde(default)]
            i: Vec<String>,
        }
        let Ok(scan) = serde_json::from_str::<Scan>(&text) else { return };
        let Some(css) = adblock::page_css(url, &scan.c, &scan.i) else { return };
        crate::baaz_log!("adblock: hiding {} ad boxes' rules on {}", css.lines().count(), crate::log::log_url(url));
        let request = self.reads.next_text_read;
        self.reads.next_text_read += 1;
        self.reads.cosmetic_injects.insert(request, id);
        let js = adblock::inject_js(&css);
        state.update(cx, |state, _| state.eval_with_result(request, &js));
    }

    /// Remove what belongs to the live page. Its tab, chat binding and
    /// position in Browse can survive a release and follow the next page.
    fn forget_live_page(&mut self, id: TabId) -> Option<Entity<WebviewState>> {
        self.pages.page_watch.remove(&id);
        self.pages.page_signins.remove(&id);
        self.agent.agent_tabs.retain(|_, tab| *tab != id);
        self.find_strips.remove(id);
        if !self.find_strips.any_open() {
            self.address.browse_find = None;
            self.address.browse_find_sub = None;
        }
        self.pages.zoomed_for.remove(&id);
        self.reads.selections.remove(&id);
        self.reads.text_reads.retain(|_, (tab, ..)| *tab != id);
        self.reads.selection_reads.retain(|_, tab| *tab != id);
        self.reads.cosmetic_reads.retain(|_, (tab, _)| *tab != id);
        self.reads.cosmetic_injects.retain(|_, tab| *tab != id);
        self.reads.cosmetic_pass.remove(&id);
        self.downloads.download_started.retain(|(tab, _), _| *tab != id);
        self.downloads.download_reported.retain(|(tab, _)| *tab != id);
        self.recorder.retain(|tab| tab != id);
        if self.reads.dwell_armed.as_ref().is_some_and(|(tab, _)| *tab == id) {
            self.reads.dwell_armed = None;
        }
        self.pages.states.remove(&id)
    }

    /// Clear session membership after releasing the sessions' pages.
    /// Deleting also removes their open and recently closed tabs; putting
    /// away keeps those tabs for Undo or reopening.
    fn forget_sessions(&mut self, sessions: &[String], tabs: &[TabId], drop_tabs: bool, cx: &mut Context<Self>) {
        self.agent.agent_tabs.retain(|key, _| !sessions.contains(key));
        if self.sidebar_drag.browse_session_tab.is_some_and(|tab| tabs.contains(&tab)) {
            self.sidebar_drag.browse_session_tab = None;
        }
        for session in sessions {
            self.agent.agent_window.browser_chat_pages.remove(session);
            self.agent.agent_window.browser_handoffs.remove(session);
            self.agent.task_seen_working.remove(session);
            self.agent.task_done_at.remove(session);
        }
        self.agent.agent_window.browser_handoffs.retain(|_, (target, _, _)| !sessions.contains(target));
        self.agent.agent_window.tab_chats.retain(|tab, chat| !sessions.contains(chat) && !tabs.contains(tab));
        self.agent.parcels.retain(|pending| !pending.target.as_ref().is_some_and(|target| sessions.contains(target)));
        if drop_tabs {
            let generation = self.tabs.generation;
            for session in sessions {
                self.tabs.forget_session(session);
            }
            if self.tabs.generation != generation {
                self.tabs_changed(cx);
            }
        }
        cx.notify();
    }

    /// A provisional id `old` became the provider's own, `new`: its tabs
    /// (open and recently closed, saved now — a crash before the next tab
    /// change must not leave them under an id no session has), the agent's
    /// current tab, a browser chat's pages, its parcels and its Done timers
    /// follow.
    pub(crate) fn rekey_session(&mut self, old: &str, new: &str, cx: &mut Context<Self>) {
        if self.tabs.rename_session(old, new) {
            self.tabs_changed(cx);
        }
        if let Some(tab) = self.agent.agent_tabs.remove(old) {
            self.agent.agent_tabs.entry(new.to_owned()).or_insert(tab);
        }
        if let Some(pages) = self.agent.agent_window.browser_chat_pages.remove(old) {
            self.agent.agent_window.browser_chat_pages.insert(new.to_owned(), pages);
        }
        if self.agent.task_seen_working.remove(old) {
            self.agent.task_seen_working.insert(new.to_owned());
        }
        if let Some(since) = self.agent.task_done_at.remove(old) {
            self.agent.task_done_at.insert(new.to_owned(), since);
        }
        if let Some(handoff) = self.agent.agent_window.browser_handoffs.remove(old) {
            self.agent.agent_window.browser_handoffs.entry(new.to_owned()).or_insert(handoff);
        }
        for (target, _, _) in self.agent.agent_window.browser_handoffs.values_mut() {
            if target == old { *target = new.to_owned(); }
        }
        self.agent.rekey_parcels(old, new);
    }

    /// Find hidden pages idle past the timeout (or all hidden pages when
    /// `force`), sparing shown tabs, audible and pinned pages and the
    /// agents' current tabs.
    fn hidden_pages_to_discard(&self, force: bool, shown: Option<TabId>, centre: Option<TabId>, cx: &gpui::App) -> Vec<TabId> {
        let now = tabs::now_ms();
        let agent: HashSet<TabId> = self.agent.agent_tabs.values().copied().collect();
        let mut dropped = Vec::new();
        for (&id, state) in &self.pages.states {
            let audible = state.read(cx).audible();
            let pinned = self.tabs.get(id).is_some_and(|tab| tab.pinned);
            if Some(id) == shown || Some(id) == centre || audible || pinned || agent.contains(&id) {
                continue;
            }
            let last = self.tabs.get(id).and_then(|tab| tab.last_shown);
            // Forced (`tab-discard-now`) drops every hidden page at once;
            // the sweep only drops tabs idle past the timeout.
            let due = if force { true } else { tabs::should_discard(now, last, audible, false) };
            if due {
                dropped.push(id);
            }
        }
        dropped
    }

    /// Arm the discard sweep for the next hidden page to come due: no page
    /// reports going idle, so the view wakes itself and asks the root
    /// ([`BrowserEvent::DiscardDue`]), which knows the agent tools'
    /// registry.
    pub(crate) fn arm_discard(&mut self, cx: &mut Context<Self>) {
        if self.pages.discard_timer.is_some() {
            return;
        }
        let shown = self.occlusion.shown();
        let now = tabs::now_ms();
        let next = self
            .pages.states
            .keys()
            .filter(|id| Some(**id) != shown.pane && Some(**id) != shown.centre)
            .filter_map(|id| self.tabs.get(*id)?.last_shown)
            .map(|last| tabs::discard_wait(now, last))
            .min();
        let Some(wait) = next else { return };
        self.pages.discard_timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(std::time::Duration::from_millis(wait)).await;
            let _ = this.update(cx, |this, cx| {
                this.pages.discard_timer = None;
                cx.emit(BrowserEvent::DiscardDue);
            });
        }));
    }

    /// Arm the done task folders' sweep for `wait` ms from now, once: no
    /// page reports a folder coming due ([`BrowserEvent::DoneTasksDue`]).
    pub(crate) fn arm_done_tasks(&mut self, wait: u64, cx: &mut Context<Self>) {
        if self.agent.task_done_timer.is_some() {
            return;
        }
        self.agent.task_done_timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(std::time::Duration::from_millis(wait + 50)).await;
            let _ = this.update(cx, |this, cx| {
                this.agent.task_done_timer = None;
                cx.emit(BrowserEvent::DoneTasksDue);
            });
        }));
    }
}

#[cfg(all(test, feature = "probe"))]
mod tests {
    use super::*;
    use crate::test_support::{boot_harness, hermetic_state, restore_state};
    use baaz_browser_core::signins::SignIns;

    #[gpui::test]
    fn page_release_clears_the_live_maps_by_each_route(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let state = hermetic_state("page-release");
        let vc = cx.add_empty_window();
        let harness = boot_harness(vc, &state.2);
        let mut leaks = Vec::new();
        for route in ["close", "sign-ins", "discard", "sleep"] {
            vc.update(|window, cx| harness.update(cx, |h, cx| {
                h.ensure_tabs_loaded(cx);
                let id = h.browser.update(cx, |b, _| b.tabs.open(None, Owner::Session(route.into()), BLANK, None));
                let page = h.ensure_tab_page(route, id, window, cx);
                h.terminal_service.page_tools.grant_tab(route, id.0, page.clone(), true);
                h.terminal_service.page_tools.script_driving(route, &page, "working", (1.0, 1.0));
                h.browser.update(cx, |b, cx| {
                    let writer = b.data.read(cx).writer();
                    b.recorder.observe(&writer, id, true, "https://example.com", "Example", false, 0);
                    b.reads.dwell_armed = Some((id, "https://example.com".into()));
                    b.pages.page_signins.insert(id, SignIns::Browse);
                    b.find_strips.for_tab(id).open();
                    b.pages.zoomed_for.insert(id, "example.com".into());
                    b.reads.selections.insert(id, "selection".into());
                    b.reads.text_reads.insert(1, (id, BLANK.into(), String::new()));
                    b.reads.selection_reads.insert(2, id);
                    b.reads.cosmetic_reads.insert(3, (id, BLANK.into()));
                    b.reads.cosmetic_injects.insert(4, id);
                    b.reads.cosmetic_pass.insert(id, (BLANK.into(), 1, std::time::Instant::now()));
                    b.downloads.download_started.insert((id, 7), 1);
                    b.downloads.download_reported.insert((id, 7));
                    if matches!(route, "discard" | "sleep") {
                        b.agent.agent_tabs.remove(route);
                    }
                });

                match route {
                    "close" => h.close_tab(route, id, window, cx),
                    "sign-ins" => assert!(h.settle_page_signins(id, cx)),
                    "discard" => h.discard_hidden_tabs(true, None, None, cx),
                    "sleep" => {
                        for n in 0..LIVE_SESSION_PAGES {
                            let key = format!("filler-{n}");
                            let other = h.browser.update(cx, |b, _| b.tabs.open(None, Owner::Session(key.clone()), BLANK, None));
                            h.ensure_tab_page(&key, other, window, cx);
                        }
                        h.sleep_old_session_pages(cx);
                    }
                    _ => unreachable!(),
                }

                let b = h.browser.read(cx);
                for (map, retained) in [
                    ("states", b.pages.states.contains_key(&id)),
                    ("page_watch", b.pages.page_watch.contains_key(&id)),
                    ("page_signins", b.pages.page_signins.contains_key(&id)),
                    ("agent_tabs", b.agent.agent_tabs.values().any(|tab| *tab == id)),
                    ("find_strips", b.find_strips.visible(Some(id)).is_some()),
                    ("zoomed_for", b.pages.zoomed_for.contains_key(&id)),
                    ("selections", b.reads.selections.contains_key(&id)),
                    ("text_reads", b.reads.text_reads.values().any(|(tab, ..)| *tab == id)),
                    ("selection_reads", b.reads.selection_reads.values().any(|tab| *tab == id)),
                    ("cosmetic_reads", b.reads.cosmetic_reads.values().any(|(tab, _)| *tab == id)),
                    ("cosmetic_injects", b.reads.cosmetic_injects.values().any(|tab| *tab == id)),
                    ("cosmetic_pass", b.reads.cosmetic_pass.contains_key(&id)),
                    ("download_started", b.downloads.download_started.contains_key(&(id, 7))),
                    ("download_reported", b.downloads.download_reported.contains(&(id, 7))),
                    ("history_recorder", b.recorder.url_of(id).is_some()),
                    ("dwell_armed", b.reads.dwell_armed.as_ref().is_some_and(|(tab, _)| *tab == id)),
                    ("tab_used", h.terminal_service.page_tools.tab_used(id.0).is_some()),
                ] {
                    if retained {
                        leaks.push((route, map));
                    }
                }
                leaks.extend(h.terminal_service.holders_of(route).into_iter().map(|map| (route, map)));
                assert_eq!(b.tabs.get(id).is_none(), route == "close", "{route}: tab lifetime");
                if route == "sleep" {
                    assert_eq!(b.pages.states.len(), LIVE_SESSION_PAGES, "the other pages stay awake");
                }
            }));
        }
        restore_state(state);
        assert!(leaks.is_empty(), "released pages are still in {leaks:?}");
    }
}

impl BrowserView {
    /// Whether the centre's tab itself is blank (its stored URL): a tab
    /// mid-way through its first navigation is not, even while its live
    /// page still reports `about:blank`.
    pub(crate) fn browse_centre_tab_blank(&self, cx: &gpui::App) -> bool {
        self.browse_centre_shown(cx)
            .and_then(|id| self.tabs.get(id))
            .is_none_or(|tab| tab.url.is_empty() || tab.url == BLANK)
    }

    /// The Browse centre's live page, when one already exists — the
    /// shown tab's state — never creating. The mouse-down hand-back
    /// reads this instead of the pane's page while in Browse.
    pub(crate) fn browse_centre_state(&self, cx: &gpui::App) -> Option<Entity<WebviewState>> {
        let id = self.browse_centre_shown(cx)?;
        self.pages.states.get(&id).cloned()
    }

}
