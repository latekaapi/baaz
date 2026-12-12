//! Browse mode as its own entity (task 4.5, audit R4): [`BrowserView`]
//! owns every webview and the tab model, the Field and find inputs, the
//! Browse sidebar's menus and drags, the overlay windows over the native
//! page, the agent window, the `browser.db` service ([`super::data`]) and the
//! one owner of what covers the native page ([`super::occlusion`]). Its
//! state sits in owners grouped by lifetime and reader
//! ([`super::view_parts`]): the page lifecycle, page reads, the address and
//! find inputs, Peek and Split, downloads, the default-browser offer, the
//! sidebar's drags and the agent bridge.
//!
//! The view follows its pages itself: [`BrowserView::adopt_page`] observes
//! each live `WebviewState`, and a page's change runs the page reconcile
//! ([`BrowserView::reconcile_pages`] in `sync.rs`: tab URLs and titles,
//! favicons, history, back/forward, popups, downloads, permissions, the
//! debounced tabs write) with no frame drawn. What only the root can do —
//! a screenshot for the composer, the agent tools'
//! registry, the done task folders — goes out as a [`BrowserEvent`] the root
//! maps (`Harness::on_browser_event`). Interactions that need the window
//! go through the intent handler the window supplies.
//!
//! As a [`Region`](crate::region::Region) it draws the Browse centre,
//! including the page, new tab, strips, popovers and loading line. The
//! window supplies frame inputs such as session labels and handles intents
//! that cross into the shell.

use std::collections::{HashMap, HashSet};

use aui_tokens::{scale, ActiveAui};
use gpui::{div, prelude::*, px, AnyElement, App, Bounds, Context, Entity, EventEmitter, FocusHandle, Focusable, Pixels, Render, SharedString, Subscription, Window};

use super::{chrome, history, TabId, Tabs};
use super::favicons;
use super::occlusion::NativeOcclusion;

/// What the view asks of the root (see the module doc).
#[derive(Clone, Debug)]
pub(crate) enum BrowserEvent {
    /// The live pages moved (a navigation, a title, a popup, a screenshot,
    /// an answer): the root runs its half of the reconcile
    /// (`Harness::reconcile_browser_root`).
    PagesChanged,
    /// The discard sweep's timer came due: the root drops long-hidden pages
    /// (it knows which tab the pane shows, and the agent tools' registry).
    DiscardDue,
    /// The next done task folder came due: the root sweeps them (it knows
    /// which sessions still work).
    DoneTasksDue,
    /// The occlusion pass saw the centre switch tabs (`left` → `shown`):
    /// find follows — the left tab stops highlighting and the shared input
    /// takes the shown tab's query, which needs the root's window.
    CentreSwitched { left: Option<TabId>, shown: Option<TabId> },
    /// A click into the Split's other half (it just took the keyboard): the
    /// root makes it the shown tab.
    SplitFocus(TabId),
    /// The centre page just took the keyboard (a click into it moves no
    /// gpui focus): a sidebar name field still up ends, as a press outside
    /// it would.
    PageTookKeyboard,
    /// The centre page's rect, or the pane's shown page's, moved: the
    /// windows floating over the page (the corner, the driving bar, the
    /// notes panel) follow it.
    PageRectMoved,
}

impl EventEmitter<BrowserEvent> for BrowserView {}

/// Browse mode's state and the entity that owns it (see the module doc).
/// One field on [`Harness`](crate::app::Harness).
pub(crate) struct BrowserView {
    /// Window actions shared with the sidebar and the native key router.
    pub(super) host: super::presentation::BrowseHost,
    /// Window-owned inputs for the current centre render.
    pub(super) frame: super::presentation::BrowseFrame,
    /// Favicon URL → local file ([`favicons`]).
    pub favicons: favicons::Favicons,
    /// The tab model: tabs per session and per Space, persisted.
    pub tabs: Tabs,
    /// Whether [`Tabs`] has been loaded yet. Lazy: the
    /// registry is built before the session facts are read, so the first
    /// browser use loads.
    pub tabs_loaded: bool,
    /// The Browse centre page's rect, stored by the frame's occlusion
    /// ([`Self::occlude`]): the mouse-down hand-back measures against this
    /// same rect (see `browse_centre_page_rect`), never a second
    /// computation. `None` outside Browse and before the first frame.
    pub centre_page_rect: Option<Bounds<Pixels>>,
    /// The pane's shown page's rect as the last occlusion pass saw it: the
    /// Page float anchors to it (a change is [`BrowserEvent::PageRectMoved`]).
    pub pane_page_rect: Option<Bounds<Pixels>>,
    /// Every tab's find strip (B2a-H5): per tab, so switching hides the
    /// strip and returning restores the query.
    pub find_strips: chrome::FindStrips,
    /// The Bookmarks and History page ([`super::library`]): made with the
    /// window (its search field needs one, `Harness::new`), then kept.
    pub(crate) library: Option<gpui::Entity<super::library::LibraryPage>>,
    /// The window's overlay stack ([`crate::overlay_stack`]): which Browse
    /// chrome popover (downloads, extensions), Browse menu, site
    /// information or bookmark popover stands open lives there, not here.
    pub(crate) overlays: gpui::Entity<crate::overlays::Overlays>,
    /// Scripted fake-backend events, queued by `--steps` verbs and consumed
    /// when the next scripted page builds (captures only; production never
    /// queues). The events drain through the real poll path, so captures
    /// show the same strips a live page would.
    pub fake_scripts: Vec<chrome::FakePageScript>,
    /// R4 `browser.db` as a service (task 4.5): history, page words and
    /// bookmarks, run on the background executor behind an in-memory front
    /// the UI reads ([`super::data::BrowserData`]).
    pub data: Entity<super::data::BrowserData>,
    /// Which page each person tab was recorded at, and its dwell.
    pub recorder: history::Recorder,
    /// The one owner of what covers the native pages, which shows, and the
    /// holes cut through the centre's ([`NativeOcclusion`]).
    pub(crate) occlusion: NativeOcclusion,
    /// The `browser.db` service's observation: a landing redraws the view.
    _data_watch: Subscription,
    /// The region's focus handle (the region contract); the centre's own
    /// inputs keep theirs.
    focus: FocusHandle,
    /// Tab and page lifecycle ([`PageLifecycle`](super::view_parts::PageLifecycle)).
    pub(crate) pages: super::view_parts::PageLifecycle,
    /// Reads of a page's contents in flight and their results ([`PageReads`](super::view_parts::PageReads)).
    pub(crate) reads: super::view_parts::PageReads,
    /// The Field (address and omnibox) and find inputs ([`AddressInput`](super::view_parts::AddressInput)).
    pub(crate) address: super::view_parts::AddressInput,
    /// Peek and Split ([`PeekSplitState`](super::view_parts::PeekSplitState)).
    pub(crate) peek_split: super::view_parts::PeekSplitState,
    /// Downloads ([`DownloadsState`](super::view_parts::DownloadsState)).
    pub(crate) downloads: super::view_parts::DownloadsState,
    /// Baaz as the default browser ([`DefaultBrowser`](super::view_parts::DefaultBrowser)).
    pub(crate) default_browser: super::view_parts::DefaultBrowser,
    /// The Browse sidebar's drags and naming ([`SidebarDrag`](super::view_parts::SidebarDrag)).
    pub(crate) sidebar_drag: super::view_parts::SidebarDrag,
    /// The agent bridge ([`AgentBridge`](super::view_parts::AgentBridge)).
    pub(crate) agent: super::view_parts::AgentBridge,
}

impl BrowserView {
    /// Empty: no tab and no webview exists until the Browser kind first
    /// shows. Tabs load lazily on first use (see `ensure_tabs_loaded`).
    pub(crate) fn new(overlays: gpui::Entity<crate::overlays::Overlays>, host: super::presentation::BrowseHost, cx: &mut gpui::Context<Self>) -> Self {
        let data = cx.new(super::data::BrowserData::new);
        // A `browser.db` landing (hits, history length, bookmarks) changes
        // what the Field, the ★ and the sidebar draw: redraw the view, never
        // the root (task 4.5b).
        let data_watch = cx.observe(&data, |_, _, cx| cx.notify());
        Self {
            host,
            frame: Default::default(),
            favicons: favicons::Favicons::default(),
            tabs: Tabs::default(),
            tabs_loaded: false,
            centre_page_rect: None,
            library: None,
            pane_page_rect: None,
            find_strips: chrome::FindStrips::default(),
            overlays,
            fake_scripts: Vec::new(),
            data,
            recorder: history::Recorder::default(),
            occlusion: NativeOcclusion::default(),
            _data_watch: data_watch,
            focus: cx.focus_handle(),
            pages: Default::default(),
            reads: super::view_parts::PageReads {
                text_reads: HashMap::new(),
                selection_reads: HashMap::new(),
                selections: HashMap::new(),
                next_text_read: 1 << 62,
                cosmetic_reads: HashMap::new(),
                cosmetic_injects: HashMap::new(),
                cosmetic_pass: HashMap::new(),
                dwell_armed: None,
                shot_pending: HashSet::new(),
            },
            address: Default::default(),
            peek_split: super::view_parts::PeekSplitState {
                peek: None,
                peek_watch: None,
                split: None,
                split_ratio: 0.5,
                split_dragging: false,
                partner_held: false,
                focus_back: None,
            },
            downloads: Default::default(),
            default_browser: Default::default(),
            sidebar_drag: Default::default(),
            agent: Default::default(),
        }
    }
}

impl BrowserView {
    /// The page's loading line (canvas BrowseFixes): 2 px,
    /// the foreground filling a border-12 % track in proportion to the
    /// engine's progress. Flat: the line runs the page column's
    /// top edge, end to end (the page has no corners), inside the page's
    /// rect — it is cut through the page as a hole while it shows
    /// ([`Self::cut_holes`]), since the native page covers anything gpui
    /// draws under it.
    pub(super) fn render_page_progress(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        self.occlusion.progress_hole.set(None);
        let state = self.browse_centre_shown(cx).and_then(|id| self.pages.states.get(&id))?;
        let (loading, progress) = {
            let page = state.read(cx);
            (page.loading(), page.progress())
        };
        if !loading {
            return None;
        }
        use aui::util::ElementExt as _;
        let hole = self.occlusion.progress_hole.clone();
        let p = cx.aui().colors;
        let line = px(scale::SP_1);
        let fill = progress.clamp(0.0, 1.0);
        Some(
            div()
                .id("page-progress")
                .role(gpui::Role::ProgressIndicator)
                .aria_label("Loading page")
                .absolute()
                .top_0()
                .left_0()
                .right_0()
                .h(line)
                .overflow_hidden()
                .bg(p.line)
                .flex()
                .flex_row()
                .child(div().h_full().bg(p.fg).flex_grow(fill))
                .child(div().h_full().flex_grow(1.0 - fill))
                .on_prepaint(move |bounds, _, _| hole.set(Some(bounds)))
                .into_any_element(),
        )
    }
}

impl Focusable for BrowserView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl crate::region::Region for BrowserView {
    /// The Browse centre's landmark name.
    fn title(&self, _cx: &App) -> SharedString {
        "Browse".into()
    }

    /// The window owns the shared mode switch. Browse's page controls are
    /// in the sidebar header.
    fn actions(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> Option<AnyElement> {
        None
    }

    /// The view draws over its own centre page — a chrome popover or the
    /// crashed page — as the last frame's occlusion answer said.
    fn covers_page(&self, _cx: &App) -> bool {
        self.occlusion.shown().centre_covered_by_view
    }
}

impl Render for BrowserView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let frame = std::mem::take(&mut self.frame);
        self.render_browse_centre(frame, window, cx)
    }
}
