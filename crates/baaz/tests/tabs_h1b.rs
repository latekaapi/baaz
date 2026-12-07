//! B2a-H1b: wiring contracts the unit tests cannot see.
//!
//! Like `browser_z7b.rs`, this suite cannot boot the app (baaz is a
//! binary), so it pins the wiring in source text: the quit-time flush in
//! both quit hooks, the off-UI-thread debounced write, the unregister
//! calls on close and discard, and the strip's close semantics. Each
//! assertion fails on the pre-H1b code.

mod support;
use support::*;


/// A pending tabs write lands synchronously at quit — every quit (menu,
/// Dock, signal, confirmed) runs the one `quit_sequence` from the
/// `on_app_quit` hook (3.6) — next to the layout/sessions flushes, and
/// `browser.db`'s queued writes drain there too, bounded (task 4.5b).
#[test]
fn quit_flushes_a_pending_tabs_write_in_both_quit_paths() {
    let app = source("app.rs");
    let start = app.find("pub(crate) fn quit_sequence(").expect("one quit sequence");
    let sequence = &app[start..start + app[start..].find("\n}\n").expect("it ends")];
    assert!(sequence.contains("browser.flush_at_quit(cx)"), "the quit sequence flushes tabs");
    assert!(sequence.contains("flush_stores()"), "next to the sessions flush");
    assert!(source("main.rs").contains("crate::app::quit_sequence(cx)"), "the app-quit hook runs it");
    let browser = browser_source();
    let start = browser.find("fn flush_at_quit(").expect("the quit flush exists");
    let quit = &browser[start..start + browser[start..].find("\n    }\n").expect("it ends")];
    assert!(quit.contains("self.flush_tabs_save();"), "the quit flush writes the tabs now");
    assert!(quit.contains("drain_at_quit(super::data::BrowserData::QUIT_DRAIN)"), "and drains browser.db, bounded");
}

/// The debounced write leaves the UI thread through the tabs store's one
/// writer (docs/82 1.7): `save_soon` queues a snapshot that waits the
/// store's delay, a newer one replaces it while keeping the first due time
/// (the max-delay cap), and the quit flush writes the current model
/// synchronously, superseding anything queued. The ordering and the cap
/// themselves are tested on the store (`store::tests`).
#[test]
fn the_debounced_tabs_write_leaves_the_ui_thread_with_a_cap() {
    let body = browser_source();
    assert!(body.contains("tabs::save_soon(&self.tabs);"), "the tab change queues a delayed save");
    assert!(body.contains("fn flush_tabs_save"), "a synchronous quit-time flush exists");
    assert!(body.contains("tabs::write(&self.tabs);"), "the quit flush writes the current model now");
    let tabs = source("browser/tabs.rs");
    assert!(tabs.contains("JsonStore::new(\"Browser/tabs.json\")"), "tabs.json has one writer");
}

/// Closing and discarding run the same release and drop the tool registry's
/// strong references. The background-close guard still precedes any rebuild.
#[test]
fn close_and_discard_unregister_the_agent_page() {
    let actions = source("browser/tabs_actions.rs");
    let close = fn_body(&actions, "close_tab");
    assert!(close.contains("self.release_page(id, cx);"), "close releases the page");
    let guard = close.find("if !was_active {").expect("background close skips rebuilding");
    let rebuild = close.find("self.ensure_tab_page(").expect("active close can open the replacement");
    assert!(guard < rebuild, "a background close rebuilds and re-registers nothing");
    let sync = source("browser/sync.rs");
    let discard = fn_body(&sync, "discard_hidden_tabs");
    assert!(discard.contains("self.release_page(id, cx);"), "discard releases the page");
    let release = fn_body(&sync, "release_page");
    assert!(release.contains("self.terminal_service.page_tools.unregister_tab_page("), "release unregisters the page");
    let pages = source("terminal/service/page_tools.rs");
    let unregister = fn_body(&pages, "unregister_tab_page");
    assert!(unregister.contains("self.tab_pages") && unregister.contains("self.browsers"), "explicit and current tab handles both go");
    assert!(unregister.contains("retain(|_, page| !is_released(page))"), "only current registrations for the released page go");
}

/// Loading and opening pages consult only the tab model.
#[test]
fn a_closed_last_tab_never_resurrects() {
    let actions = source("browser/tabs_actions.rs");
    for entry in ["ensure_tabs_loaded", "ensure_owner_tab"] {
        assert!(!fn_body(&actions, entry).contains("overrides"), "{entry} reads a second session store");
    }
    let tabs = source("browser/tabs.rs");
    assert!(
        tabs.contains("tabs.next_id = tabs.next_id.max(max + 1);"),
        "load repairs next_id past every stored tab"
    );
}

/// A visible page never dirties `tabs.json` on its own: the shown stamp
/// stays in memory and rides along with the next real change (or the quit
/// flush), so an idle visible page writes about never instead of about
/// once per second forever.
#[test]
fn a_visible_page_never_dirties_tabs_json() {
    let tabs = source("browser/tabs.rs");
    assert!(
        tabs.contains("pub fn mark_shown(&mut self, id: TabId, now: u64) {"),
        "the stamp carries no dirty bit out"
    );
    assert!(
        !tabs.contains("saturating_sub(last) >= 1_000"),
        "no re-stamp throttle: a stamp costs no write"
    );
    let body = browser_source();
    assert!(
        !body.contains("mark_shown(id, tabs::now_ms()) {"),
        "the frame's occlusion schedules no write for a merely visible page"
    );
}

/// Closing from another space reads `was_active` off the tab's OWN space
/// (like `Tabs::close` does), never the current project's — and window
/// activation is no cover at all: the page is a child window of ours, so a
/// menu-bar menu or the DevTools window taking the keyboard left the page
/// blank (owner screenshots 2026-10-11).
#[test]
fn close_and_keyboard_follow_the_shown_tab_not_the_project() {
    let body = browser_source();
    assert!(
        body.contains("active_of(&tab.owner, tab.space.as_deref())"),
        "was_active comes from the tab's own owner+space"
    );
    assert!(!body.contains("pub window_active: bool"), "window activation is not a visibility input");
    assert!(!body.contains("shown_window_active("), "no window-active rule remains to hide the page");
}

/// Captures never touch the owner's tabs: the store is skipped in both
/// directions on the runtime's in-memory browser backend (every capture),
/// like `layout::read` on an isolated state dir.
#[test]
fn captures_never_touch_tabs_json() {
    let tabs = source("browser/tabs.rs");
    assert!(
        tabs.contains("if crate::runtime::browser_backend().in_memory() {\n        return Tabs::default();"),
        "in-memory loads read nothing"
    );
    assert!(
        tabs.contains("if crate::runtime::browser_backend().in_memory() {\n        return None;"),
        "in-memory saves write nothing"
    );
}
