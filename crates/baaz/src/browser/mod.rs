//! The browser pane's engine (Z7a, tabs B2a-H1): one webview per tab.
//!
//! [`WebviewState`](aui_webview::WebviewState) holds a
//! [`WebBackend`](aui_webview::WebBackend) and what the pane knows about it.
//! This module owns the tab registry — one live state per open tab, created
//! lazily the first time the Browser kind shows that tab — inside
//! [`BrowserView`] (`view.rs`), Browse mode's entity, held by `Harness` as
//! one handle. Its window-side actions live by seam in the sibling files
//! (`tabs_actions`, `pages`, `sync`, `omnibox`, `find`, `permissions`,
//! `downloads`, `page_actions`, `keys`, `steps`, `agent_tabs`; task 4.5),
//! what covers the native page in `occlusion`, and `browser.db` behind the
//! [`data::BrowserData`] service. The tab model
//! itself ([`tabs`]) is pure: tabs belong to a space and to an
//! owner (the person, or one session). Switching tabs hides the old tab's
//! webview; a tab hidden long enough is discarded (its state dropped, its
//! URL kept) and rebuilt on show.
//!
//! `browser_key` lookups mean "the active tab of the active session (or the
//! person's active tab in the current space when no session is open)".
//!
//! Live pages use Chromium when CEF is available, with WKWebView as the
//! fallback. Captures and tests select a scripted page at boot.
//!
//! # The native-overlay rule
//!
//! The native view is composited ABOVE the gpui scene, so anything gpui draws
//! over the page is invisible. The host therefore calls
//! [`set_obscured`](aui_webview::WebviewState::set_obscured) with `true`
//! while any overlay covers the pane. One owner decides it
//! ([`occlusion::NativeOcclusion`]), and `occlusion::browser_visible` is the
//! one pure predicate behind it: the native view is visible only when the
//! pane is open on the Browser kind for the active session with nothing over
//! it.

use std::collections::HashSet;
use std::path::PathBuf;

use aui::workbench::Annotation;
use aui_tokens::ActiveAui;
use aui_webview::{DownloadState, FakeWebBackend, PermissionDecision, WebBackend, WebviewIntent, WebviewState, WryBackend};
use gpui::{AppContext as _, Bounds, Context, Entity, Pixels, Point, Window};
use gpui_kit::base::input::{InputEvent, InputState};

use crate::app::Harness;
use crate::layout::RightKind;

mod annotation;
pub(crate) use annotation::annotation_bridge;

pub(crate) mod adblock;
pub(crate) use baaz_core::browser_prefs::agents;
pub(crate) mod assistant;
pub(crate) mod chrome;
pub(crate) use baaz_browser_core::bookmarks;
pub(crate) use baaz_browser_core::chrome_import;
pub(crate) use baaz_browser_core::favicons;
pub(crate) use baaz_browser_core::history;
pub(crate) mod peek_split;
mod peek_split_render;
pub(crate) use baaz_browser_core::automation;
pub use baaz_browser_core::clone_sweep;
mod sidebar_actions;
mod view;
mod view_parts;
mod presentation;
pub(crate) use presentation::BROWSE_POPOVER_W;
mod occlusion;
pub(crate) mod data;
pub(crate) mod library;
mod agent_tabs;
mod downloads;
mod find;
pub(crate) mod keys;
#[cfg(target_os = "macos")]
mod webkit_peek;
mod omnibox;
pub(crate) use omnibox::OmniboxStep;
mod page_actions;
mod pages;
mod parcels;
mod tab_moves;
#[cfg(feature = "probe")]
#[cfg(test)]
pub(crate) use tab_moves::page_draft;
pub(crate) use parcels::{NotesParcel, Parcel};
#[cfg(feature = "probe")]
#[cfg(test)]
pub(crate) use parcels::PendingParcel;
mod permissions;
mod signins;
pub(crate) use permissions::PermissionAnswer;
#[cfg(feature = "probe")]
mod steps;
mod sync;
#[cfg(all(test, feature = "probe"))]
pub(crate) use sync::LIVE_SESSION_PAGES;
mod tabs_actions;
pub(crate) use baaz_browser_core::tabs;
pub(crate) mod toolbar;

pub(crate) use view::{BrowserEvent, BrowserView};
#[cfg(feature = "probe")]
#[cfg(test)]
pub(crate) use occlusion::PageShow;
#[cfg(feature = "probe")]
#[cfg(test)]
use occlusion::{browser_visible, centre_visibility, BrowserVisibility};
pub(crate) use tabs::{Owner, TabId, Tabs};
pub(crate) use toolbar::{OmniRow, OmniTarget, SuggestKind};

/// The fake backend's URL key for the no-session/home webview.
pub(crate) const HOME_KEY: &str = "home";

/// The pending-screenshot key for the tab `id`: the Menu Screenshot
/// capture keys to the shown tab, never the session key.
fn screenshot_tab_key(id: TabId) -> String {
    format!("browse-tab:{}", id.0)
}

/// The tab behind a [`screenshot_tab_key`], or `None` for older
/// session-keyed entries, which drain through the legacy path.
fn screenshot_tab_id(key: &str) -> Option<TabId> {
    key.strip_prefix("browse-tab:")?.parse::<u64>().ok().map(TabId)
}
/// What a webview opens on when its session never navigated anywhere.
const BLANK: &str = "about:blank";

/// The shell header's height in pixels (the bar, 44 incl.
/// its line): the centre's content and the right pane's page hang under it.
const HEADER_PX: f32 = aui_tokens::scale::BAR_DEFAULT;

/// A region divider: the right column's 1 px left edge,
/// which the pane's page sits past.
const DIVIDER_PX: f32 = 1.0;

/// The Browse page's rect for the window's `content` box: the flat shell's
/// centre column edge to edge — past the `sidebar` column (0
/// when closed; its divider is its own last pixel), short of the `right`
/// column (0 when closed; its divider is its own first pixel) and above the
/// open dock. Pure, for tests.
pub(crate) fn column_page_rect(content: Bounds<Pixels>, sidebar: Pixels, right: Pixels, dock: Pixels) -> Bounds<Pixels> {
    Bounds {
        origin: Point { x: content.origin.x + sidebar, y: content.origin.y },
        size: gpui::size(
            (content.size.width - sidebar - right).max(gpui::px(0.0)),
            (content.size.height - dock).max(gpui::px(0.0)),
        ),
    }
}

/// The window's content box in window coordinates. `Window::content_mask`
/// is only valid while painting (a debug assertion aborts a debug build when
/// it is read from a mouse handler); the viewport is valid at any time and,
/// outside paint, is exactly what the mask falls back to.
fn window_content_bounds(window: &Window) -> Bounds<Pixels> {
    Bounds {
        origin: Point::default(),
        size: window.viewport_size(),
    }
}

/// The browser pane's page in window coordinates, derived from the window's
/// content box: the right column hangs off the content's right edge,
/// `right_width` wide, its first pixel the divider; the page sits under the
/// Page's nav row ([`aui::workbench::PAGE_NAV_H`]), which is the pane's
/// title bar at the column's top — Sessions has no tab row over it, and Browse's pane never shows a page. Pure so tests can
/// drive it.
pub(crate) fn browser_page_bounds(content: Bounds<Pixels>, right_width: Pixels) -> Bounds<Pixels> {
    let bar = gpui::px(aui::workbench::PAGE_NAV_H);
    Bounds {
        origin: Point {
            x: content.origin.x + content.size.width - right_width + gpui::px(DIVIDER_PX),
            y: content.origin.y + bar,
        },
        size: gpui::size(
            (right_width - gpui::px(DIVIDER_PX)).max(gpui::px(0.0)),
            (content.size.height - bar).max(gpui::px(0.0)),
        ),
    }
}

/// The Browse centre page's rectangle in window coordinates (B2a-H2):
/// the content box under the header, between the sidebar (`0` when
/// collapsed) and the right pane (`0` when closed), above the terminal
/// dock (`0` when closed). The dock stacks below the centre in the same
/// column — beside it, never over it — so its height subtracts from
/// both placement and the mouse-down hand-back, and it never covers
/// the page. Pure so tests can drive it.
pub(crate) fn browser_centre_bounds(
    content: Bounds<Pixels>,
    sidebar: Pixels,
    right: Pixels,
    dock: Pixels,
) -> Bounds<Pixels> {
    Bounds {
        origin: Point {
            x: content.origin.x + sidebar,
            y: content.origin.y + gpui::px(HEADER_PX),
        },
        size: gpui::size(
            content.size.width - sidebar - right,
            content.size.height - gpui::px(HEADER_PX) - dock,
        ),
    }
}

/// Whether the frame shows the live browser: the right pane stands open
/// on the Browser kind. Gates both the ⌘L route and the outside-click
/// keyboard release below.
pub(crate) fn browser_pane_showing(pane_open: bool, kind_browser: bool) -> bool {
    pane_open && kind_browser
}

/// Whether `key`'s native view may show as its session's page: only the
/// active session's — and never while a provider switch is pending (Q4c).
/// The centre is then the destination's loading state, so the previous
/// session's page must neither draw nor hit-test under it.
pub(crate) fn browser_session_active(key: &str, active_key: &str, pending_switch: bool) -> bool {
    !pending_switch && key == active_key
}

/// Whether a window-coordinate mouse-down outside the browser page's rect
/// must hand the keyboard back: the page holds it and the click landed
/// outside. Pure; the capture handler resolves the rect and the webview,
/// and tests drive this against the fake backend.
pub(crate) fn should_release_keyboard_on_mouse_down(
    holds_keyboard: bool,
    position: Point<Pixels>,
    page: Option<Bounds<Pixels>>,
) -> bool {
    holds_keyboard && page.is_some_and(|page| !page.contains(&position))
}

/// A session's last-activity time as ms since the epoch, for omnibox
/// recency: `0` when the clock reads before it (never in practice).
fn recency_ms(updated: &chrono::DateTime<chrono::Local>) -> u64 {
    updated.timestamp_millis().max(0) as u64
}

/// The draft text a `SendAnnotations` intent appends: the URL plus one line
/// per pin (`<index>. <element path> — <note>`). Never auto-sent; the person
/// reviews the draft first.
/// The name an annotation batch's screenshot chip carries, so the sent
/// turn draws it as the batch's strip rather than a tile (D4).
pub(crate) const ANNOTATION_SHOT_NAME: &str = "annotated page.png";

/// The batch a sent annotation turn draws (D4, docs/41 §2.2): the page's
/// `host/path`, the screenshot, each note with its pin's place.
pub(crate) fn annotation_batch(
    annotations: &[Annotation],
    url: &str,
    pins: &[Option<(f32, f32)>],
    page_size: (f32, f32),
    screenshot: Option<String>,
) -> crate::sent::SentAnnotations {
    let address = url.split_once("://").map(|(_, rest)| rest).unwrap_or(url).trim_end_matches('/').to_owned();
    crate::sent::SentAnnotations {
        screenshot,
        size: page_size,
        address,
        notes: annotations
            .iter()
            .enumerate()
            .map(|(i, a)| crate::sent::SentNote {
                index: a.index,
                at: pins.get(i).copied().flatten().unwrap_or((-100.0, -100.0)),
                selector: a.selector.to_string(),
                note: a.note.to_string(),
            })
            .collect(),
    }
}

pub(crate) fn annotations_draft_block(annotations: &[Annotation], url: &str) -> String {
    let mut out = format!("Browser annotations — {url}");
    for annotation in annotations {
        out.push_str(&format!(
            "\n{}. {} — {}",
            annotation.index, annotation.selector, annotation.note
        ));
    }
    out
}

/// The words the person sent with an annotation batch: the turn's text
/// without the batch's own block ([`annotations_draft_block`]), which the
/// card draws as the batch (docs/90 10.2, words typed in the
/// composer with a pinned note reached the agent but never the card). A
/// note line the person edited in the draft is still the note's line (it
/// starts with its pin's number); a text with no block is all words.
pub(crate) fn annotation_words(text: &str, batch: &crate::sent::SentAnnotations) -> String {
    const HEAD: &str = "Browser annotations — ";
    let start = if text.starts_with(HEAD) { Some(0) } else { text.find(&format!("\n{HEAD}")).map(|i| i + 1) };
    let Some(start) = start else {
        return text.trim().to_owned();
    };
    let before = &text[..start];
    let mut rest = text[start..].split_once('\n').map_or("", |(_, after)| after);
    for note in &batch.notes {
        let line = format!("{}. {} — {}", note.index, note.selector, note.note);
        let numbered = format!("{}. ", note.index);
        // The draft ends on the last note's line, so words typed at its end
        // follow the note on that line.
        if let Some(after) = rest.strip_prefix(&line) {
            rest = after.strip_prefix('\n').unwrap_or(after);
        } else if rest.starts_with(&numbered) {
            rest = rest.split_once('\n').map_or("", |(_, after)| after);
        }
    }
    match (before.trim(), rest.trim()) {
        ("", after) => after.to_owned(),
        (before, "") => before.to_owned(),
        (before, after) => format!("{before}\n\n{after}"),
    }
}

/// Chromium's own default canvas: white. A page that paints no background
/// of its own (HN's margins, many articles) shows this, as in Chrome. It was
/// Baaz's dark surface — a WKWebView-era guard against a white about:blank —
/// which drew black bands beside such pages and baked dark grounds into
/// every cover snapshot (owner screenshots 2026-10-11). Blank tabs never
/// show their native view (the new-tab page is gpui), so white costs nothing.
#[cfg(feature = "cef")]
const PAGE_CANVAS: (u8, u8, u8, u8) = (255, 255, 255, 255);

/// The Chromium page engine for a new pane page, when the bundle carries CEF
/// and `BAAZ_BROWSER_ENGINE=webkit` does not ask for WebKit. `None` means
/// "use WKWebView": CEF unavailable, or it failed to open a page (logged).
#[cfg(feature = "cef")]
fn cef_backend(window: &Window, url: &str, owner: &baaz_browser_core::signins::SignIns) -> Option<Box<dyn WebBackend>> {
    if !aui_cef::available() || std::env::var("BAAZ_BROWSER_ENGINE").as_deref() == Ok("webkit") {
        return None;
    }
    match signins::open_cef(owner, &baaz_browser_core::signins::root(), window, url, PAGE_CANVAS, aui_cef::CefBackend::new_at_in) {
        Ok(backend) => Some(Box::new(backend)),
        Err(error) => {
            crate::baaz_log!("browser: no Chromium page ({error}); falling back to WKWebView");
            None
        }
    }
}

#[cfg(not(feature = "cef"))]
fn cef_backend(_window: &Window, _url: &str, _owner: &baaz_browser_core::signins::SignIns) -> Option<Box<dyn WebBackend>> {
    None
}

/// How many page screenshots one run keeps.
pub(crate) const MAX_SCREENSHOTS: usize = 20;

/// This run's page screenshots live here: `$BAAZ_STATE_DIR/attachments/browser/`
/// (else the system temp dir), away from the composer's own attachments.
fn screenshot_dir() -> Option<PathBuf> {
    let base = std::env::var_os("BAAZ_STATE_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    Some(base.join("attachments").join("browser"))
}

/// Writes PNG `bytes` into [this run's screenshot dir](screenshot_dir) and
/// answers with the path, pruning back to [`MAX_SCREENSHOTS`]. The composer
/// chip carries the bytes; this file is the durable copy. Failures are
/// silent: the draft attach is primary.
fn write_screenshot_temp(bytes: &[u8]) -> Option<PathBuf> {
    let dir = screenshot_dir()?;
    std::fs::create_dir_all(&dir).ok()?;
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or(0);
    let path = dir.join(format!("browser-{}-{nanos}.png", std::process::id()));
    std::fs::write(&path, bytes).ok()?;
    prune_screenshot_dir(&dir, MAX_SCREENSHOTS);
    Some(path)
}

/// Drop every `browser-*.png` in `dir` but the newest `keep`, oldest first
/// by mtime (file name breaks ties). Pure over the directory, so tests can
/// drive it; failures are silent, like the write it follows.
pub(crate) fn prune_screenshot_dir(dir: &std::path::Path, keep: usize) {
    let mut shots: Vec<(std::time::SystemTime, PathBuf)> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let name = entry.file_name();
            let name = name.to_str()?;
            if !name.starts_with("browser-") || !name.ends_with(".png") {
                return None;
            }
            let modified = entry
                .metadata()
                .ok()?
                .modified()
                .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
            Some((modified, entry.path()))
        })
        .collect();
    shots.sort_by(|left, right| left.0.cmp(&right.0).then_with(|| left.1.cmp(&right.1)));
    if shots.len() > keep {
        for (_, path) in shots.drain(..shots.len() - keep) {
            let _ = std::fs::remove_file(&path);
        }
    }
}

/// Delete this run's page screenshots (quit): captures are per-run working
/// files, and the prune above only bounds the live run. Silent when there
/// is nothing to delete.
pub(crate) fn cleanup_screenshots() {
    if let Some(dir) = screenshot_dir() {
        let _ = std::fs::remove_dir_all(&dir);
    }
}


#[cfg(feature = "cef")]
thread_local! {
    /// Whether the right pane shows its Page in Sessions mode this frame:
    /// the one place a Shift + sideways swipe over a native page is the
    /// pane's (set by the render, read by the native wheel router).
    pub(crate) static PANE_PAGE_LIVE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether a Shift-held wheel over a native page is the pane strip's: the
/// pane shows its Page, and the swipe is sideways (|dx| > 2|dy|, the strip
/// listener's own rule). Plain state only — it runs inside AppKit's monitor.
#[cfg(feature = "cef")]
pub(crate) fn page_wheel_claimed(wheel: &aui_cef::PageWheel) -> bool {
    PANE_PAGE_LIVE.with(|live| live.get()) && wheel.dx.abs() > 2.0 * wheel.dy.abs()
}

/// The gpui wheel event a claimed page swipe replays as: Shift held, the
/// precise deltas as pixels (a mouse's as lines), its phase.
#[cfg(feature = "cef")]
pub(crate) fn page_wheel_event(wheel: &aui_cef::PageWheel) -> gpui::ScrollEvent {
    let delta = if wheel.precise {
        gpui::ScrollDelta::Pixels(gpui::point(gpui::px(wheel.dx as f32), gpui::px(wheel.dy as f32)))
    } else {
        gpui::ScrollDelta::Lines(gpui::point(wheel.dx as f32, wheel.dy as f32))
    };
    gpui::ScrollEvent {
        position: gpui::point(gpui::px(wheel.x as f32), gpui::px(wheel.y as f32)),
        delta,
        modifiers: gpui::Modifiers { shift: true, ..Default::default() },
        touch_phase: match wheel.phase {
            aui_cef::WheelPhase::Started => gpui::TouchPhase::Started,
            aui_cef::WheelPhase::Moved => gpui::TouchPhase::Moved,
            aui_cef::WheelPhase::Ended => gpui::TouchPhase::Ended,
        },
        source: Default::default(),
    }
}

/// The gpui move a pointer's arrival on a native page replays as (A-039):
/// at the arrival point in the host window, no button. Elements under the
/// old position see the pointer leave, so their tooltips and hover states
/// end there, not when the pointer next crosses host content.
#[cfg(any(test, feature = "cef"))]
pub(crate) fn page_pointer_event(x: f64, y: f64, modifiers: gpui::Modifiers) -> gpui::MouseMoveEvent {
    gpui::MouseMoveEvent { position: gpui::point(gpui::px(x as f32), gpui::px(y as f32)), pressed_button: None, modifiers }
}

/// What a pick-up row opens: a tab selects, a session opens, and a
/// closed tab reopens exactly the tab the row names.
#[derive(Clone)]
pub(crate) enum PickupTarget {
    /// Select this person tab.
    Tab(TabId),
    /// Open this session.
    Session(String),
    /// Reopen this closed tab.
    Closed(TabId),
}

/// The Field's input placeholder outside the Bookmarks scope.
pub(crate) const FIELD_PLACEHOLDER: &str = "Search, open a page, or ask";

/// What a Field command does: one of the page's own actions, or an R4
/// history command Baaz owns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FieldAction {
    Page(aui::screens::sidebar::PageAction),
    /// Never record the shown page's site again, and forget it.
    ForgetSite,
    /// Clear all browsing history (asks first).
    ClearHistory,
    /// ⌘D: bookmark the shown page.
    Bookmark,
    /// Allow (or block again) ads on the shown page's site.
    AdsHere,
    /// The agent window as a card (⌘J, ⌘E) or a docked column (⇧⌘E): one
    /// window in two sizes, each findable by name.
    AgentCard,
    AgentColumn,
}

/// What the Field finds by name: the page's own commands.
const FIELD_COMMANDS: [(&str, &str, FieldAction); 21] = [
    ("new-tab", "New tab", FieldAction::Page(aui::screens::sidebar::PageAction::NewTab)),
    ("find", "Find in page", FieldAction::Page(aui::screens::sidebar::PageAction::Find)),
    ("copy-link", "Copy link", FieldAction::Page(aui::screens::sidebar::PageAction::CopyLink)),
    ("safari", "Open in Safari", FieldAction::Page(aui::screens::sidebar::PageAction::OpenInSafari)),
    ("annotate", "Annotate page", FieldAction::Page(aui::screens::sidebar::PageAction::Annotate)),
    ("screenshot", "Take a screenshot", FieldAction::Page(aui::screens::sidebar::PageAction::Screenshot)),
    ("devtools", "Developer tools", FieldAction::Page(aui::screens::sidebar::PageAction::DevTools)),
    ("settings", "Browser settings", FieldAction::Page(aui::screens::sidebar::PageAction::Settings)),
    ("forget-site", "Never remember this site", FieldAction::ForgetSite),
    ("clear-history", "Clear history…", FieldAction::ClearHistory),
    ("bookmark", "Bookmark this page", FieldAction::Bookmark),
    // the Bookmarks & History page (one row each — docs/07
    // §1a, Bookmarks and History), and the site's own page.
    ("bookmarks", "Bookmarks", FieldAction::Page(aui::screens::sidebar::PageAction::Bookmarks)),
    ("history", "History", FieldAction::Page(aui::screens::sidebar::PageAction::History)),
    ("site-settings", "Site settings…", FieldAction::Page(aui::screens::sidebar::PageAction::SiteSettings)),
    ("ads-here", "Allow ads on this site", FieldAction::AdsHere),
    // The agent window's two sizes: ⌘J or ⌘E, ⇧⌘E.
    ("agent-card", "Ask about this page", FieldAction::AgentCard),
    ("agent-column", "Dock the agent as a column", FieldAction::AgentColumn),
    // listed only where they work (`field_command_offered`).
    ("send-page", "Send page to session…", FieldAction::Page(aui::screens::sidebar::PageAction::SendPage)),
    ("send-selection", "Send selection to session…", FieldAction::Page(aui::screens::sidebar::PageAction::SendSelection)),
    ("keep-tab", "Keep this tab", FieldAction::Page(aui::screens::sidebar::PageAction::Keep)),
    ("collapse", "Back to the session's Page", FieldAction::Page(aui::screens::sidebar::PageAction::Collapse)),
];

/// Whether the Field lists `action` for a page that offers `offers`: the page-and-session commands only where they work; every
/// other command always.
pub(crate) fn field_command_offered(action: FieldAction, offers: aui::screens::sidebar::MenuOffers) -> bool {
    use aui::screens::sidebar::PageAction;
    match action {
        FieldAction::Page(PageAction::SendPage) => offers.send_page,
        FieldAction::Page(PageAction::SendSelection) => offers.send_selection,
        FieldAction::Page(PageAction::Keep) => offers.keep,
        FieldAction::Page(PageAction::Collapse) => offers.collapse,
        _ => true,
    }
}


/// Whether the line's activity `label` is the agent typing into the page
/// (the face looks down at the keys), from `browser_activity_label`'s words.
pub(crate) fn face_types(label: &str) -> bool {
    label.starts_with("typing") || label.starts_with("pressing")
}

#[cfg(feature = "probe")]
#[cfg(test)]
mod tests;

#[cfg(all(test, feature = "cef"))]
mod page_wheel_tests {
    use super::{page_wheel_claimed, page_wheel_event, PANE_PAGE_LIVE};
    use aui_cef::{PageWheel, WheelPhase};

    fn swipe(dx: f64, dy: f64, phase: WheelPhase) -> PageWheel {
        PageWheel { x: 1200.0, y: 300.0, dx, dy, phase, precise: true }
    }

    /// D6 follow-up: a Shift + sideways swipe over the pane's live page is
    /// the strip's; a vertical one, or any swipe while the pane shows no
    /// page (Browse mode's page, a closed pane), stays the page's.
    #[test]
    fn only_a_sideways_swipe_over_the_panes_page_is_claimed() {
        PANE_PAGE_LIVE.with(|live| live.set(true));
        assert!(page_wheel_claimed(&swipe(-40.0, 3.0, WheelPhase::Moved)));
        assert!(!page_wheel_claimed(&swipe(4.0, 30.0, WheelPhase::Moved)), "vertical scrolls the page");
        PANE_PAGE_LIVE.with(|live| live.set(false));
        assert!(!page_wheel_claimed(&swipe(-40.0, 3.0, WheelPhase::Moved)), "not the pane's page");
    }

    /// The replay is the event the strip's listener expects: Shift held,
    /// pixel deltas, the gesture's phase, at the pointer.
    #[test]
    fn a_claimed_swipe_replays_as_a_shift_wheel() {
        let event = page_wheel_event(&swipe(-40.0, 3.0, WheelPhase::Started));
        assert!(event.modifiers.shift);
        assert_eq!(event.touch_phase, gpui::TouchPhase::Started);
        assert_eq!(event.position, gpui::point(gpui::px(1200.0), gpui::px(300.0)));
        assert!(matches!(event.delta, gpui::ScrollDelta::Pixels(p) if p == gpui::point(gpui::px(-40.0), gpui::px(3.0))));
    }
}
