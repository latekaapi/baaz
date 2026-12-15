//! [`BrowserView`](super::BrowserView)'s state owners (docs/95 5.2): its
//! fields grouped by lifetime and reader, the owners architecture.md lists
//! for the browser region. Each owner is a plain struct the view owns;
//! behaviour that reads one owner alone lives on it.

use std::collections::{HashMap, HashSet};

use aui_webview::WebviewState;
use gpui::{Entity, Subscription};

use super::{peek_split, TabId};

/// Tab and page lifecycle: the live pages and their watches, sign-ins and
/// zoom, the reconcile and discard timers, the warm-up.
#[derive(Default)]
pub(crate) struct PageLifecycle {
    /// One live state per tab. Hidden tabs can release their pages and
    /// rebuild them at their saved URLs when shown.
    pub states: HashMap<TabId, Entity<WebviewState>>,
    /// One observation per live page ([`super::BrowserView::adopt_page`]): a page's change
    /// runs the page reconcile. Pruned with the pages.
    pub(super) page_watch: HashMap<TabId, Subscription>,
    /// The sign-ins each live page was built in ([`super::signins`]): a page
    /// cannot leave its profile, so one whose tab changed side is dropped.
    /// Pruned with the pages.
    pub(crate) page_signins: HashMap<TabId, baaz_browser_core::signins::SignIns>,
    /// The site each live page's zoom was last set for: a
    /// page that reaches another site takes that site's kept zoom (or
    /// 100 %) once, on arrival.
    pub(crate) zoomed_for: HashMap<TabId, String>,
    /// The centre tab the last frame's occlusion saw: a switch dismisses the chrome
    /// popovers (they point at the old tab's state) but never the find
    /// strip, which is per tab and restores on return.
    pub last_centre_shown: Option<TabId>,
    /// The page reconcile's wake-ups (dwell, ad-box second pass, answers
    /// still out on a hidden page), owned here so they die with the view.
    pub(super) reconcile_timer: Option<(std::time::Instant, gpui::Task<()>)>,
    /// A reconcile is queued for the next turn ([`super::BrowserView::adopt_page`]).
    pub(super) reconcile_queued: bool,
    /// The discard sweep's timer: hidden pages idle past the timeout are
    /// dropped though no page changes ([`super::BrowserEvent::DiscardDue`]).
    pub(super) discard_timer: Option<gpui::Task<()>>,
    /// How many webviews the open actions built (B7fix2): the spy the
    /// render-must-not-construct test reads. Incremented wherever a
    /// webview is actually constructed, never when an existing one is
    /// reused — so one open action plus any number of frames stays one.
    pub(crate) browser_builds: u64,
    /// Whether the one idle-time Browser warmup already ran (B7fix2): set
    /// the first time the shell is up with a session open
    /// (`Harness::maybe_idle_prewarm`), so no frame constructs even when a
    /// restore left the pane open on Browser.
    pub(crate) browser_idle_warmed: bool,
}

/// Reads of a page's contents in flight and their results: text,
/// selections, cosmetic passes, the dwell timer and pending screenshots.
pub(crate) struct PageReads {
    /// Page-word reads in flight: request id → (tab, url, title).
    pub text_reads: HashMap<u64, (TabId, String, String)>,
    /// Selection reads in flight, by request id: the tab
    /// whose page was asked for its selected text.
    pub(crate) selection_reads: HashMap<u64, TabId>,
    /// Each live page's selected text, as its last answer gave it: what
    /// "Send selection to session…" sends, and whether it is offered. Asked
    /// again whenever a menu or the Field opens on the tab. Never persists.
    pub(crate) selections: HashMap<TabId, String>,
    /// The next page-word request id (a range no other caller uses).
    pub next_text_read: u64,
    /// Ad-box scans in flight: request id → (tab, url) (`adblock` cosmetics).
    pub cosmetic_reads: HashMap<u64, (TabId, String)>,
    /// Stylesheet installs in flight: request id → tab. Their answers are only drained.
    pub cosmetic_injects: HashMap<u64, TabId>,
    /// Each tab's scans: the page they were for, how many ran, when the first.
    pub cosmetic_pass: HashMap<TabId, (String, u8, std::time::Instant)>,
    /// A wake-up is armed for the shown tab's dwell, at this page.
    pub dwell_armed: Option<(TabId, String)>,
    /// Sessions whose Screenshot intent still waits for bytes.
    pub shot_pending: HashSet<String>,
}

/// The Field (address and omnibox) and find inputs: their states and
/// subscriptions, the omnibox selection and completion, the URL waiting for
/// a page.
#[derive(Default)]
pub(crate) struct AddressInput {
    /// The person's own Browser open still owes the URL field its focus
    /// (Z7a2). Armed by `show_right`/`toggle_right` when they land open on
    /// Browser, consumed once by the webview ensure that follows — the
    /// root's settle (`Harness::settle`), else the pane's next compose — and
    /// only there, so activation, restore and boot never steal the keyboard
    /// into the URL field. Never persists.
    pub(crate) browser_url_focus_armed: bool,
    /// A link's URL waiting for the Browser pane's next render (B9): set
    /// by [`Harness::open_url_in_browser`](crate::browser) beside the
    /// non-toggling open, consumed once by `ensure_browser_person` where
    /// the window is at hand. The fake backend navigates without a window
    /// and never arms this. Never persists.
    pub(crate) browser_pending_url: Option<String>,
    /// The Browse address field's live input (B2a-H4): `Some` while the
    /// toolbar or the new-tab field is being edited, `None` at rest. One
    /// input for both fields — only one ever renders it per frame — so the
    /// omnibox suggestions read one value everywhere. Never persists.
    pub(crate) browse_address: Option<Entity<gpui_kit::base::input::InputState>>,
    /// The address input's event subscription (Enter commits, blur
    /// restores): held while [`Self::browse_address`] is `Some`, dropped
    /// with it. Never persists.
    pub(crate) browse_address_sub: Option<gpui::Subscription>,
    /// The omnibox suggestion list's highlighted row, across all sections
    /// in order (like the palette's `selected`). Meaningful only while
    /// [`Self::browse_address`] is `Some`. Never persists.
    pub(crate) browse_omnibox_selected: usize,
    /// The new tab's "Pick up" row the pointer is over (its row list's
    /// pointer report), so that row's text lights with its plain hover.
    pub(crate) browse_pickup_hover: Option<usize>,
    /// Whether the highlight moved off the top Ask row (B2a-H4): Enter
    /// activates the highlighted row once moved, and commits the raw text
    /// otherwise — so plain Enter navigates instead of asking. Set by
    /// `move_omnibox`, cleared by typing and whenever editing ends. Never
    /// persists.
    pub(crate) browse_omnibox_moved: bool,
    /// Whether the Browse centre's page held the keyboard on the last
    /// frame's occlusion ([`super::BrowserView::occlude`]): the rising edge ends address editing,
    /// since a click into a Chromium page moves no gpui focus and the input
    /// never blurs. Never persists.
    pub(crate) browse_last_holds: bool,
    /// Whether the Browse centre's page held the keyboard when the address
    /// field took focus (B2a-H4c): leaving the field hands focus back to
    /// the page then, else to the root — never a destroyed handle. Never
    /// persists.
    pub(crate) browse_address_page_focus: bool,
    /// The omnibox row Tab completed into the field (B2a-H4d): completing
    /// remembers the completed ROW's identity, not an index into a
    /// re-ranked list — Enter opens this row even after the ranking moved
    /// under it. Cleared whenever the edit ends or the text changes. Never
    /// persists.
    pub(crate) browse_completed: Option<crate::browser::OmniTarget>,
    /// The text Tab wrote for [`Self::browse_completed`]: any other text in
    /// the field means the person typed past it. Never persists.
    pub(crate) browse_completed_text: Option<String>,
    /// The find strip's live input (B2a-H5): `Some` while the strip renders
    /// on the shown tab, `None` when it closes. One input for every tab —
    /// the render syncs its value to the shown tab's kept query, so
    /// switching tabs never shows another tab's text. Never persists.
    pub(crate) browse_find: Option<Entity<gpui_kit::base::input::InputState>>,
    /// The find input's event subscription (Enter steps, typing searches
    /// debounced): held while [`Self::browse_find`] is `Some`, dropped
    /// with it. Never persists.
    pub(crate) browse_find_sub: Option<gpui::Subscription>,
}

/// Peek and Split: the open Peek and its watch, the split pair, its ratio
/// and drag, and the held partner.
pub(crate) struct PeekSplitState {
    /// R4: the open Peek, if any.
    pub peek: Option<peek_split::Peek>,
    /// The open Peek's page, observed like a tab's ([`super::BrowserView::adopt_peek`]):
    /// a link gesture inside it drains on its change.
    pub(super) peek_watch: Option<Subscription>,
    /// R4: the open Split, if any.
    pub split: Option<peek_split::SplitPair>,
    /// The left half's share of a Split (dragged by the divider).
    pub split_ratio: f32,
    /// The Split divider is being dragged.
    pub split_dragging: bool,
    /// Whether the Split partner held the keyboard last frame.
    pub partner_held: bool,
    /// A closed Peek's keyboard: what held it before the Peek took it, left
    /// here by [`super::BrowserView::close_peek`] (which has no window) for the
    /// root's settle to give back through the overlay rule (docs/95 5.8).
    pub focus_back: Option<gpui::FocusHandle>,
}

/// Downloads: where the popover anchors, whether it drew, and each
/// download's start and report.
#[derive(Default)]
pub(crate) struct DownloadsState {
    /// Where the sidebar's downloads button is (D4), in window
    /// coordinates: the popover opens under it.
    pub downloads_anchor: Option<gpui::Bounds<gpui::Pixels>>,
    /// Whether the downloads popover has rendered since it opened: an
    /// emptied list clears the popover only after it rendered once, so a
    /// scripted download's first frame never closes its own capture.
    pub downloads_rendered: bool,
    /// When each live download started arriving, as ms since the epoch
    /// ([`baaz_core::clock::now_ms`]): the popover's "6 s left" estimates read this.
    /// Stamped on first sight, pruned when the download ends.
    pub download_started: HashMap<(TabId, u32), u64>,
    /// Downloads in a session's page already reported to the session
    /// ([`super::BrowserView::take_session_download_ends`]).
    pub download_reported: std::collections::HashSet<(TabId, u32)>,
}

/// Baaz as the default browser: links opened before a window could take
/// them, the cached answer, the confirm and its recheck.
#[derive(Default)]
pub(crate) struct DefaultBrowser {
    /// Outside URLs waiting for the shell (B2a-H7): `ingest_external_urls`
    /// parks them while the login stands open;
    /// `flush_pending_external_urls` opens them once signed in. Never
    /// persists.
    pub(crate) pending_external_urls: Vec<String>,
    /// The cached `https` default handler (B2a-H7b): `None` until the
    /// first read, then the lookup result (`None` inside when the lookup
    /// fails, e.g. off macOS). The Settings page renders this cache
    /// only — never a live LaunchServices lookup — and
    /// [`super::BrowserView::refresh_default_browser_cache`] refreshes it at launch, on
    /// focus-regain (the root's window-activation observer) and when the
    /// Make-default re-read comes due. Never persists.
    pub(crate) default_browser_cache: Option<Option<String>>,
    /// A Make-default click is waiting for macOS to confirm: the row
    /// shows "Waiting for macOS to confirm…" until the next re-read.
    /// Never persists.
    pub(crate) default_browser_confirm_pending: bool,
    /// The post-Make-default re-read (macOS confirms asynchronously —
    /// about a second after the click — plus again on the next
    /// focus-regain): a timer the view owns. Never persists.
    pub(crate) default_browser_recheck: Option<gpui::Task<()>>,
}

/// The Browse sidebar's drags and naming: the drop target, the page cover
/// while dragging, the space being named and the session tab.
#[derive(Default)]
pub(crate) struct SidebarDrag {
    /// The tab row a drag hovers over: the 2 px accent line's slot while
    /// a tab drag is in flight. Transient (cleared on drop), never keyed.
    pub(crate) browse_drop_target: Option<crate::browser::TabId>,
    /// The drop-at-end slot below the last tab row: the accent line's
    /// slot when a tab drag rests past every row (drops append at the
    /// end). Transient like the row target, never keyed.
    pub(crate) browse_drop_at_end: bool,
    /// An external file drag currently covers the window.
    pub drop_cover: bool,
    /// The Browse name field in flight (a folder or a space), edited in
    /// the shared `rename` textarea.
    pub(crate) browse_naming: Option<aui::screens::sidebar::BrowseNaming>,
    /// A session-owned tab the Browse centre shows (a task-folder row). It stays owned by its
    /// session and survives a mode switch. Cleared by any person-tab select,
    /// a new session and a project or space change. Part of the sidebar key
    /// (and read by the centre every frame).
    pub(crate) browse_session_tab: Option<crate::browser::TabId>,
}

/// The agent bridge: the agent window, the tabs agents drive, task parcels
/// and the done-task sweep.
#[derive(Default)]
pub(crate) struct AgentBridge {
    /// The agent window over the page (task 4.5): the ⌘J/⌘E card and ⌘⇧E
    /// column, its float and handoff picker, and the browser chats' pages and
    /// handoffs ([`crate::app::agent_window::AgentWindowState`]).
    pub(crate) agent_window: crate::app::agent_window::AgentWindowState,
    /// The tab the agent tools act on per session key, so discard never
    /// drops the agent's active tab and switches re-register it.
    pub agent_tabs: HashMap<String, TabId>,
    /// Content picked for a session whose view has not landed ([`super::parcels`]): a screenshot, a page's notes, a hand-off.
    /// `activate` writes each into its own session's composer — never sent,
    /// never on the wrong session. Keyed by session id; a new session's
    /// parcel is untargeted while its open is in flight (never taken by an
    /// unrelated landing) and dropped on every early return. Taken on
    /// landing. Never persists.
    pub(crate) parcels: Vec<super::parcels::PendingParcel>,
    /// Done closes tabs: sessions this run saw working, and
    /// when each task folder went done.
    pub(crate) task_seen_working: std::collections::HashSet<String>,
    pub(crate) task_done_at: std::collections::HashMap<String, u64>,
    /// Wakes the done task folders' sweep when the next is due to close
    /// ([`super::BrowserEvent::DoneTasksDue`]).
    pub(crate) task_done_timer: Option<gpui::Task<()>>,
}

#[cfg(test)]
mod tests {
    use super::super::parcels::{Parcel, PendingParcel};
    use super::*;

    fn targets(agent: &AgentBridge) -> Vec<Option<&str>> {
        agent.parcels.iter().map(|pending| pending.target.as_deref()).collect()
    }

    /// Untargeted parcels wait for the session a hand-off opens: keying
    /// gives them to it, a provisional id's parcels follow it to the
    /// provider's own id, and an open that never lands drops only the
    /// untargeted ones.
    #[test]
    fn parcels_follow_the_session_they_are_for() {
        let mut agent = AgentBridge::default();
        agent.parcels.push(PendingParcel { target: None, parcel: Parcel::Text("a".into()), announce: None });
        agent.hold_parcel_for("s-held", Parcel::Text("b".into()));
        agent.key_pending_parcels("draft-1");
        assert_eq!(targets(&agent), [Some("draft-1"), Some("s-held")]);
        agent.rekey_parcels("draft-1", "s-1");
        assert_eq!(targets(&agent), [Some("s-1"), Some("s-held")]);
        agent.parcels.push(PendingParcel { target: None, parcel: Parcel::Text("c".into()), announce: None });
        agent.drop_untargeted_parcels();
        assert_eq!(targets(&agent), [Some("s-1"), Some("s-held")]);
    }

    #[test]
    fn a_fresh_view_holds_no_page_state() {
        let pages = PageLifecycle::default();
        assert!(pages.states.is_empty() && pages.reconcile_timer.is_none() && !pages.reconcile_queued);
        let address = AddressInput::default();
        assert!(address.browse_address.is_none() && address.browse_omnibox_selected == 0);
    }
}
