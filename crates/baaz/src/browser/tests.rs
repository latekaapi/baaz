use crate::test_support::*;
use crate::layout::LayoutGlobal as _;
use super::{
    annotations_draft_block, browser_centre_bounds, browser_page_bounds, browser_pane_showing,
    browser_session_active, browser_visible,
    should_release_keyboard_on_mouse_down,
    Annotation,
    BrowserVisibility, FakeWebBackend, WebviewState,
};
use super::{Owner, TabId};
use aui_webview::WebBackend as _;
use super::tabs::should_remember;

/// Flat: the Browse page fills its column edge to edge —
/// from the sidebar column's edge to the right column's, top to bottom,
/// above the dock.
#[test]
fn column_page_rect_is_the_column_edge_to_edge() {
    use gpui::{point, px, size, Bounds};
    let content = Bounds { origin: point(px(0.0), px(0.0)), size: size(px(1440.0), px(900.0)) };
    let page = super::column_page_rect(content, px(256.0), px(400.0), px(120.0));
    assert_eq!(page.origin, point(px(256.0), px(0.0)));
    assert_eq!(page.size, size(px(1440.0 - 256.0 - 400.0), px(900.0 - 120.0)));
    let closed = super::column_page_rect(content, px(0.0), px(0.0), px(0.0));
    assert_eq!(closed, content, "both columns closed: the whole window");
}

fn all_clear() -> BrowserVisibility {
    BrowserVisibility {
        pane_open: true,
        kind_browser: true,
        centre_browse: false,
        session_active: true,
        settings_open: false,
        overlay_open: false,
        drop_cover: false,
        omnibox_open: false,
        chrome_popover_open: false,
        page_error_open: false,
    }
}

/// Browse's centre page, all clear: no open pane and no Browser kind
/// needed — the centre flag carries the showing half on its own.
fn centre_clear() -> BrowserVisibility {
    BrowserVisibility {
        pane_open: false,
        kind_browser: false,
        centre_browse: true,
        session_active: true,
        settings_open: false,
        overlay_open: false,
        drop_cover: false,
        omnibox_open: false,
        chrome_popover_open: false,
        page_error_open: false,
    }
}

#[test]
fn native_view_shows_only_with_pane_open_on_active_browser() {
    assert!(browser_visible(all_clear()));
}

#[test]
fn browse_centre_shows_with_no_pane_and_no_browser_kind() {
    assert!(
        browser_visible(centre_clear()),
        "the centre page needs no open pane and no Browser kind"
    );
}

#[test]
fn stale_sessions_covers_never_reach_the_browse_centre() {
    let mut base = all_clear();
    base.drop_cover = true;
    assert!(!browser_visible(base), "it still covers the pane's page");
    assert!(
        browser_visible(super::centre_visibility(base, true, true, false)),
        "Browse draws no drop target, so it never freezes its page"
    );
    // What the main window really draws over the centre still covers.
    base.overlay_open = true;
    assert!(!browser_visible(super::centre_visibility(base, true, true, false)));
    base.overlay_open = false;
    assert!(!browser_visible(super::centre_visibility(base, true, true, true)), "a chrome popover");
}

#[test]
fn browse_centre_hides_without_a_shown_tab() {
    let mut inputs = centre_clear();
    inputs.session_active = false;
    assert!(
        !browser_visible(inputs),
        "no shown tab, no centre page — like the pane's inactive session"
    );
}

#[test]
fn every_cover_hides_the_browse_centre_too() {
    // The palette and the settings page obscure the centre page
    // exactly as they obscure the pane's: the same covering rules,
    // not a second set.
    let mut palette = centre_clear();
    palette.overlay_open = true;
    assert!(!browser_visible(palette), "an overlay (the palette) obscures the centre page");
    let mut settings = centre_clear();
    settings.settings_open = true;
    assert!(!browser_visible(settings), "settings obscure the centre page");
}

#[test]
fn open_omnibox_obscures_pane_and_centre() {
    // The suggestion list drops down over the page, so while it is open
    // the page must be obscured (its screenshot stand-in, as with the
    // palette) — on the pane and on the Browse centre alike.
    let mut pane = all_clear();
    pane.omnibox_open = true;
    assert!(!browser_visible(pane), "the omnibox obscures the pane's page");
    let mut centre = centre_clear();
    centre.omnibox_open = true;
    assert!(!browser_visible(centre), "the omnibox obscures the centre page");
}

#[test]
fn chrome_popovers_and_error_pages_obscure_pane_and_centre() {
    // The downloads/extensions/⋯ popovers drop over the page, and the
    // Baaz-drawn crashed page covers its rect: both hide the native
    // view on the pane and on the Browse centre alike.
    let mut popover = all_clear();
    popover.chrome_popover_open = true;
    assert!(!browser_visible(popover), "a chrome popover obscures the pane's page");
    let mut centre_popover = centre_clear();
    centre_popover.chrome_popover_open = true;
    assert!(!browser_visible(centre_popover), "a chrome popover obscures the centre page");
    let mut error = all_clear();
    error.page_error_open = true;
    assert!(!browser_visible(error), "the crashed page covers the pane's page");
    let mut centre_error = centre_clear();
    centre_error.page_error_open = true;
    assert!(!browser_visible(centre_error), "the crashed page covers the centre page");
}

#[test]
fn sessions_visibility_needs_no_centre_flag() {
    // Sessions mode leaves the flag false, so its visibility reads
    // exactly as before: closed pane hides, whatever the flag's
    // absence says.
    let mut inputs = all_clear();
    inputs.pane_open = false;
    assert!(!browser_visible(inputs), "a closed pane still hides the page");
    assert!(!inputs.centre_browse, "sessions never sets the centre flag");
}

#[test]
fn centre_bounds_fill_between_sidebar_right_and_dock() {
    // A 1440x900 window, sidebar open at 260, right pane at 400, dock
    // at 260: the centre page is what is left under the 44 px header.
    let content = gpui::Bounds {
        origin: gpui::point(gpui::px(0.0), gpui::px(0.0)),
        size: gpui::size(gpui::px(1440.0), gpui::px(900.0)),
    };
    let page = browser_centre_bounds(
        content,
        gpui::px(260.0),
        gpui::px(400.0),
        gpui::px(260.0),
    );
    assert_eq!(page.origin.x, gpui::px(260.0));
    assert_eq!(page.origin.y, gpui::px(44.0));
    assert_eq!(page.size.width, gpui::px(780.0));
    assert_eq!(page.size.height, gpui::px(900.0 - 44.0 - 260.0));
    // Collapsed chrome is zero, not absent: the full content width.
    let full = browser_centre_bounds(
        content,
        gpui::px(0.0),
        gpui::px(0.0),
        gpui::px(0.0),
    );
    assert_eq!(full.origin.x, gpui::px(0.0));
    assert_eq!(full.size.width, gpui::px(1440.0));
    assert_eq!(full.size.height, gpui::px(900.0 - 44.0));
}


/// One truth-table row: which input a case flips off (or on, for covers).
type VisibilityFlip = fn(BrowserVisibility) -> BrowserVisibility;

#[test]
fn every_covering_input_hides_the_native_view() {
    let cases: [(&str, VisibilityFlip); 6] = [
        ("closed pane", |mut inputs| {
            inputs.pane_open = false;
            inputs
        }),
        ("other kind", |mut inputs| {
            inputs.kind_browser = false;
            inputs
        }),
        ("inactive session", |mut inputs| {
            inputs.session_active = false;
            inputs
        }),
        ("settings", |mut inputs| {
            inputs.settings_open = true;
            inputs
        }),
        ("overlay", |mut inputs| {
            inputs.overlay_open = true;
            inputs
        }),
        ("drop overlay", |mut inputs| {
            inputs.drop_cover = true;
            inputs
        }),
    ];
    for (name, flip) in cases {
        assert!(
            !browser_visible(flip(all_clear())),
            "{name} must obscure the native view"
        );
    }
}

/// A 1440x900 window's pane, hanging off the right edge.
fn beside_pane_rect() -> gpui::Bounds<gpui::Pixels> {
    gpui::Bounds {
        origin: gpui::point(gpui::px(1040.0), gpui::px(44.0)),
        size: gpui::size(gpui::px(400.0), gpui::px(856.0)),
    }
}

#[test]
fn the_pane_page_sits_past_the_divider_under_the_bar() {
    let content = gpui::Bounds {
        origin: gpui::point(gpui::px(0.0), gpui::px(0.0)),
        size: gpui::size(gpui::px(1440.0), gpui::px(900.0)),
    };
    let pane = browser_page_bounds(content, gpui::px(400.0));
    assert_eq!(f32::from(pane.origin.x), 1041.0, "past the column's 1 px divider");
    assert_eq!(f32::from(pane.origin.y), 44.0, "under the 44 px nav row, the pane's title bar (no tab row over it)");
    assert_eq!(f32::from(pane.size.width), 399.0);
    assert_eq!(f32::from(pane.size.height), 900.0 - 44.0);
}

#[test]
fn outside_click_releases_only_while_the_page_holds_the_keyboard() {
    let outside = gpui::point(gpui::px(100.0), gpui::px(100.0));
    let inside = gpui::point(gpui::px(1200.0), gpui::px(200.0));
    assert!(beside_pane_rect().contains(&inside));
    assert!(!beside_pane_rect().contains(&outside));
    assert!(should_release_keyboard_on_mouse_down(
        true,
        outside,
        Some(beside_pane_rect())
    ));
    assert!(!should_release_keyboard_on_mouse_down(
        true,
        inside,
        Some(beside_pane_rect())
    ));
    assert!(!should_release_keyboard_on_mouse_down(
        false,
        outside,
        Some(beside_pane_rect())
    ));
    assert!(!should_release_keyboard_on_mouse_down(true, outside, None));
}

/// A fake-backed page holding the keyboard, the way a click in the
/// page leaves it.
fn focused_state(cx: &mut gpui::TestAppContext) -> gpui::Entity<WebviewState> {
    use gpui::AppContext as _;
    let mut backend = FakeWebBackend::new();
    backend.point_clicked((1.0, 1.0));
    cx.new(|cx| WebviewState::new(Box::new(backend), cx))
}

/// The capture releases a real (fake-backed) page: outside the rect
/// the keyboard comes back, inside it the page keeps typing.
#[gpui::test]
fn outside_click_hands_the_fake_pages_keyboard_back(cx: &mut gpui::TestAppContext) {
    let outside = gpui::point(gpui::px(100.0), gpui::px(100.0));
    let state = focused_state(cx);
    assert!(state.update(cx, |state, _| state.holds_keyboard()));
    let released = state.update(cx, |state, _| {
        if should_release_keyboard_on_mouse_down(
            state.holds_keyboard(),
            outside,
            Some(beside_pane_rect()),
        ) {
            state.release_keyboard();
            true
        } else {
            false
        }
    });
    assert!(released, "an outside click while holding releases");
    assert!(!state.update(cx, |state, _| state.holds_keyboard()));

    let inside = gpui::point(gpui::px(1200.0), gpui::px(200.0));
    let state = focused_state(cx);
    let released = state.update(cx, |state, _| {
        if should_release_keyboard_on_mouse_down(
            state.holds_keyboard(),
            inside,
            Some(beside_pane_rect()),
        ) {
            state.release_keyboard();
            true
        } else {
            false
        }
    });
    assert!(!released, "a click in the page never releases");
    assert!(state.update(cx, |state, _| state.holds_keyboard()));
}

#[test]
fn cmd_l_routes_to_the_browser_only_while_it_shows() {
    assert!(browser_pane_showing(true, true));
    assert!(!browser_pane_showing(false, true), "a closed pane eats ⌘L");
    assert!(!browser_pane_showing(true, false), "another kind eats ⌘L");
}

#[test]
fn pending_switch_hides_every_session_page() {
    assert!(
        browser_session_active("a", "a", false),
        "the active session's page shows outside a switch"
    );
    assert!(
        !browser_session_active("b", "a", false),
        "a parked session's page never shows"
    );
    assert!(
        !browser_session_active("a", "a", true),
        "no page shows under the pending loading centre — not even the still-active session's"
    );
    assert!(
        !browser_session_active("b", "a", true),
        "nor any other session's"
    );
}

#[test]
fn send_annotations_builds_the_expected_draft_text() {
    let pins = vec![
        Annotation::new(1, "div.card.starter", "Price is wrong"),
        Annotation::new(2, "p.lede", "Trim this"),
    ];
    assert_eq!(
        annotations_draft_block(&pins, "https://example.com"),
        "Browser annotations — https://example.com\n1. div.card.starter — Price is wrong\n2. p.lede — Trim this",
    );
}

/// docs/90 10.2: the words typed around a batch are the
/// card's words; the batch's own lines are not repeated under it.
#[test]
fn the_words_sent_with_a_batch_are_the_text_without_its_block() {
    let pins = vec![Annotation::new(1, "div.card", "Price is wrong"), Annotation::new(2, "p.lede", "Trim\nthis")];
    let batch = super::annotation_batch(&pins, "https://example.com", &[None, None], (800.0, 600.0), None);
    let block = annotations_draft_block(&pins, "https://example.com");
    assert_eq!(super::annotation_words(&block, &batch), "");
    assert_eq!(super::annotation_words(&format!("{block}\n\nAlso the footer."), &batch), "Also the footer.");
    assert_eq!(super::annotation_words(&format!("Look at this:\n\n{block}\n\nThanks"), &batch), "Look at this:\n\nThanks");
    // Words typed at a note's end are the message's; a note
    // rewritten in the draft is still the note's line.
    assert_eq!(super::annotation_words(&format!("{block} And the footer."), &batch), "And the footer.");
    let edited = block.replace("Price is wrong", "Use $12");
    assert_eq!(super::annotation_words(&format!("{edited}\n\nmore"), &batch), "more");
    // The block deleted from the draft: every word is the person's.
    assert_eq!(super::annotation_words("just words", &batch), "just words");
}

#[test]
fn send_annotations_without_pins_is_still_labelled() {
    assert_eq!(
        annotations_draft_block(&[], "https://example.com"),
        "Browser annotations — https://example.com",
    );
}

#[test]
fn only_real_navigations_persist() {
    assert!(should_remember("https://example.com", None));
    assert!(should_remember(
        "https://example.com/v2",
        Some("https://example.com")
    ));
    assert!(!should_remember(
        "https://example.com",
        Some("https://example.com")
    ));
    assert!(!should_remember("", None));
    assert!(
        !should_remember("about:blank", None),
        "showing the pane is not a navigation"
    );
    assert!(!should_remember("about:blank", Some("https://example.com")));
}

#[test]
fn screenshot_keys_round_trip_through_their_tab() {
    let id = TabId(41);
    let key = super::screenshot_tab_key(id);
    assert_eq!(super::screenshot_tab_id(&key), Some(id), "the capture keys to its tab");
    assert_eq!(super::screenshot_tab_id("home"), None, "session keys drain the legacy way");
    assert_eq!(super::screenshot_tab_id("browse-tab:abc"), None, "garbage keys match nothing");
}

#[test]
fn right_pane_settings_drop_the_old_page_address() {
    let legacy = r#"{"open":true,"kind":"browser","browserUrl":"https://closed.example/"}"#;
    let state: crate::sessions::RightState = serde_json::from_str(legacy).unwrap();
    assert!(state.open);
    assert_eq!(state.kind, crate::layout::RightKind::Browser);
    let stored = serde_json::to_value(&state).unwrap();
    assert!(stored.get("browserUrl").is_none());
}

#[test]
fn screenshot_pruning_keeps_the_newest_twenty() {
    use std::time::{Duration, SystemTime};
    let dir = std::env::temp_dir().join(format!(
        "baaz-shot-prune-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or(0)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("probe screenshot dir");
    let base = SystemTime::now() - Duration::from_secs(120);
    for index in 0..25 {
        let path = dir.join(format!("browser-test-{index:02}.png"));
        std::fs::write(&path, [index as u8]).expect("probe screenshot");
        std::fs::File::options()
            .write(true)
            .open(&path)
            .expect("probe screenshot")
            .set_modified(base + Duration::from_secs(index))
            .expect("probe mtime");
    }
    // A neighbour the prune must not touch.
    std::fs::write(dir.join("draft-image.png"), [0x89]).expect("probe neighbour");
    super::prune_screenshot_dir(&dir, super::MAX_SCREENSHOTS);
    let mut kept: Vec<String> = std::fs::read_dir(&dir)
        .expect("probe screenshot dir")
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    kept.sort();
    assert_eq!(
        kept.len(),
        21,
        "twenty screenshots plus the untouched neighbour"
    );
    assert!(kept.contains(&"draft-image.png".to_owned()));
    for index in 0..5 {
        assert!(
            !kept.contains(&format!("browser-test-{index:02}.png")),
            "the oldest five go"
        );
    }
    for index in 5..25 {
        assert!(
            kept.contains(&format!("browser-test-{index:02}.png")),
            "the newest twenty stay"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn per_session_urls_never_cross() {
    let mut tabs = super::Tabs::default();
    let a = Owner::Session("session-a".into());
    let b = Owner::Session("session-b".into());
    tabs.open(None, a.clone(), "https://a.example/", None);
    let page = tabs.open(None, b.clone(), super::BLANK, None);
    tabs.set_url_title(page, "https://b.example/", "B");
    assert_eq!(tabs.tabs_of(&a)[0].url, "https://a.example/");
    assert_eq!(tabs.tabs_of(&b)[0].url, "https://b.example/");
}

/// Entering Browse lands on the new-tab page with its field focused
/// (B2a live pass: typing went nowhere after ⌥⌘B and after ⌘T).
#[gpui::test]
fn entering_browse_focuses_the_new_tab_field(cx: &mut gpui::TestAppContext) {
    use gpui::Focusable as _;
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    cx.update(|cx| cx.bind_keys(crate::keymap::build_bindings()));
    let state = hermetic_state("ntfocus");
    let (baaz, vc) = cx.add_window_view(|window, cx| {
        crate::app::Harness::new(
            crate::Args { login: crate::LoginSample::SignedIn, ..crate::Args::test(&state.2) },
            crate::runtime::CaptureToken::default(),
            window,
            cx,
        )
    });
    vc.run_until_parked();
    vc.update(|window, cx| {
        baaz.update(cx, |harness, cx| harness.set_mode(crate::layout::Mode::Browse, window, cx));
    });
    vc.run_until_parked();
    let focused = vc.update(|window, cx| {
        let harness = baaz.read(cx);
        harness.browser.read(cx).address.browse_address.as_ref().is_some_and(|input| input.read(cx).focus_handle(cx).is_focused(window))
    });
    assert!(focused, "the new-tab field holds the keyboard after entering Browse");
    vc.update(|window, cx| {
        baaz.update(cx, |harness, cx| harness.new_browse_sidebar_tab(window, cx));
    });
    vc.run_until_parked();
    let focused = vc.update(|window, cx| {
        let harness = baaz.read(cx);
        harness.browser.read(cx).address.browse_address.as_ref().is_some_and(|input| input.read(cx).focus_handle(cx).is_focused(window))
    });
    assert!(focused, "the new-tab field holds the keyboard after ⌘T");
}

/// A page-routed keystroke dispatches after the Harness lease ends: the
/// delivery runs inside a Harness update — the drain task's old
/// `update_in` shape, which held the lease across the dispatch — first
/// with ⌘L, then with ⌘,. Neither panics ("already being updated"),
/// the address edit lands and Settings opens.
/// ⌘W in Browse closes the shown tab — never the window — even with
/// focus resting on the root (B2a-H3b review: an ancestor `BaazBrowse`
/// lost to the deeper `AuiRoot` CloseWindow binding). A real keystroke
/// dispatch, not a call to the handler.
#[gpui::test]
fn cmd_w_in_browse_closes_a_tab_not_the_window(cx: &mut gpui::TestAppContext) {
    assert_eq!(
        crate::app::BROWSE_ROOT_CONTEXT,
        format!("{} {}", aui::keys::ROOT_CONTEXT, crate::app::BROWSE_CONTEXT)
    );
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    cx.update(|cx| cx.bind_keys(crate::keymap::build_bindings()));
    let state = hermetic_state("cmdw");
    let (baaz, vc) = cx.add_window_view(|window, cx| {
        crate::app::Harness::new(
            crate::Args { login: crate::LoginSample::SignedIn, ..crate::Args::test(&state.2) },
            crate::runtime::CaptureToken::default(),
            window,
            cx,
        )
    });
    vc.update(|window, cx| {
        baaz.update(cx, |harness, cx| {
            harness.set_mode(crate::layout::Mode::Browse, window, cx);
            harness.step_tab_new("https://www.wikipedia.org/", window, cx).expect("tab-new opens wikipedia");
            harness.step_tab_new("https://docs.rs/", window, cx).expect("tab-new opens docs.rs");
        });
    });
    vc.run_until_parked();
    let count = |vc: &mut gpui::VisualTestContext| {
        vc.update(|_, cx| {
            let harness = baaz.read(cx);
            let space = harness.browser.read(cx).browse_space();
            harness.browser.read(cx).tabs.person_tabs(space.as_deref()).len()
        })
    };
    let before = count(vc);
    assert!(before >= 2, "two person tabs to close one of: {before}");
    vc.update(|window, cx| {
        let root = baaz.read(cx).window_sync.focus_root.clone();
        window.focus(&root, cx);
    });
    vc.run_until_parked();
    vc.simulate_keystrokes("cmd-w");
    vc.run_until_parked();
    assert_eq!(count(vc), before - 1, "⌘W closed exactly one tab");
    assert!(
        vc.update(|_, cx| crate::layout::Layout::get(cx).mode == crate::layout::Mode::Browse),
        "still in Browse, window alive"
    );
}

#[gpui::test]
fn cmd_w_on_the_last_tab_closes_the_window_and_leaves_a_blank_tab(cx: &mut gpui::TestAppContext) {
    assert_eq!(
        crate::app::BROWSE_ROOT_CONTEXT,
        format!("{} {}", aui::keys::ROOT_CONTEXT, crate::app::BROWSE_CONTEXT)
    );
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    cx.update(|cx| cx.bind_keys(crate::keymap::build_bindings()));
    let state = hermetic_state("cmdw-last");
    let (baaz, vc) = cx.add_window_view(|window, cx| {
        crate::app::Harness::new(
            crate::Args { login: crate::LoginSample::SignedIn, ..crate::Args::test(&state.2) },
            crate::runtime::CaptureToken::default(),
            window,
            cx,
        )
    });
    vc.update(|window, cx| {
        baaz.update(cx, |harness, cx| {
            harness.set_mode(crate::layout::Mode::Browse, window, cx);
            harness.step_tab_new("https://www.wikipedia.org/", window, cx).expect("tab-new opens wikipedia");
        });
    });
    vc.run_until_parked();
    let count = |vc: &mut gpui::VisualTestContext| {
        vc.update(|_, cx| {
            let harness = baaz.read(cx);
            let space = harness.browser.read(cx).browse_space();
            harness.browser.read(cx).tabs.person_tabs(space.as_deref()).len()
        })
    };
    // Entering Browse made the blank tab; ⌘T made the real one. Close
    // the real one, then the last: the window closes (CloseWindow,
    // the same hide as ⌘W in Sessions) and one fresh blank tab stands
    // ready for its return. Only the real page joins the closed list.
    let before = count(vc);
    assert_eq!(before, 2, "a blank tab and the real one: {before}");
    vc.update(|window, cx| {
        let root = baaz.read(cx).window_sync.focus_root.clone();
        window.focus(&root, cx);
    });
    vc.run_until_parked();
    vc.simulate_keystrokes("cmd-w");
    vc.run_until_parked();
    assert_eq!(count(vc), 1, "⌘W closed the real tab");
    vc.simulate_keystrokes("cmd-w");
    vc.run_until_parked();
    assert_eq!(count(vc), 1, "⌘W on the last tab leaves one fresh blank tab");
    let closed: Vec<String> = vc.update(|_, cx| baaz.read(cx).browser.read(cx).tabs.closed.iter().map(|tab| tab.url.clone()).collect());
    assert_eq!(closed, vec!["https://www.wikipedia.org/".to_owned()], "the blank tabs never join the closed list");
    assert!(
        vc.update(|_, cx| baaz.read(cx).browser.read(cx).tabs.person_tabs(baaz.read(cx).browser.read(cx).browse_space().as_deref()).iter().all(|tab| super::tabs::is_blank_url(&tab.url))),
        "the tab left behind is blank"
    );
}

#[gpui::test]
fn routed_page_keystrokes_dispatch_after_the_harness_lease(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    cx.update(|cx| cx.bind_keys(crate::keymap::build_bindings()));
    let state = hermetic_state("lease");
    let (baaz, vc) = cx.add_window_view(|window, cx| {
        crate::app::Harness::new(
            crate::Args { login: crate::LoginSample::SignedIn, ..crate::Args::test(&state.2) },
            crate::runtime::CaptureToken::default(),
            window,
            cx,
        )
    });
    // Show the Browser pane and build its (scripted) page. Focus stays
    // where Harness parks it on the first frame (its root): parking it
    // on the page's own handle would resolve outside the rendered tree
    // and gpui would fall back above every handler.
    vc.update(|window, cx| {
        baaz.update(cx, |harness, cx| {
            crate::layout::Layout::stage(cx, |layout| {
                layout.right_open = true;
                layout.right_kind = Some(crate::layout::RightKind::Browser);
            });
            harness.prewarm_browser_in(window, cx);
        });
    });
    vc.run_until_parked();
    // Past the login screen (the `SignedIn` sample boots that way): it
    // owns the whole window, so the routed keys would resolve against
    // it instead of the shell.
    assert!(
        vc.update(|_, cx| baaz.read(cx).existing_browser(cx).is_some()),
        "the pane built a page to hand the keyboard back from"
    );
    // ⌘L first: an open Settings page swallows it.
    vc.update(|window, cx| {
        baaz.update(cx, |harness, cx| {
            harness.deliver_cef_keystroke("cmd-l", window, cx);
        });
    });
    // Delivery waits (≤ 200 ms) for the window to be key before it
    // dispatches; the test clock only moves when advanced.
    vc.executor()
        .advance_clock(std::time::Duration::from_millis(300));
    vc.run_until_parked();
    // The prewarmed page is blank, so the Page shows "No page yet" and ⌘L
    // lands in that screen's own address field (A-054); a shown page's
    // address would begin editing instead. Either way the routed key
    // reached the shell.
    let editing = vc.update(|window, cx| {
        let page_editing = baaz.read(cx).existing_browser(cx).is_some_and(|page| page.read(cx).is_editing());
        let empty_field = baaz
            .read(cx)
            .right_pane
            .read(cx)
            .cache
            .page_address
            .clone()
            .is_some_and(|field| gpui::Focusable::focus_handle(field.read(cx), cx).is_focused(window));
        page_editing || empty_field
    });
    assert!(editing, "⌘L from the page reaches the address");
    vc.update(|window, cx| {
        baaz.update(cx, |harness, cx| {
            harness.deliver_cef_keystroke("cmd-,", window, cx);
        });
    });
    // Delivery waits (≤ 200 ms) for the window to be key before it
    // dispatches; the test clock only moves when advanced.
    vc.executor()
        .advance_clock(std::time::Duration::from_millis(300));
    vc.run_until_parked();
    assert!(
        vc.update(|_, cx| baaz.read(cx).settings_open(cx)),
        "⌘, from the page opens Settings"
    );
    restore_state(state);
}

/// B2a-H1: two tabs in one session are two live pages; only the active
/// tab's page is unobscured; the agent registration follows the active
/// tab across a switch; and forcing discard drops the hidden page but
/// keeps its tab for a rebuild.
/// D3: a Browse sidebar row routes by owner — a task-folder tab
/// selects into the centre and closes under its session's key (the
/// person paths refuse it), a person tab still takes the person path.
#[gpui::test]
fn browse_sidebar_tab_routes_session_tabs_by_owner(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    cx.update(|cx| cx.bind_keys(crate::keymap::build_bindings()));
    let state = hermetic_state("sidebar-owner");
    let (baaz, vc) = cx.add_window_view(|window, cx| {
        crate::app::Harness::new(
            crate::Args { login: crate::LoginSample::SignedIn, ..crate::Args::test(&state.2) },
            crate::runtime::CaptureToken::default(),
            window,
            cx,
        )
    });
    vc.update(|window, cx| {
        baaz.update(cx, |harness, cx| {
            harness.ensure_tabs_loaded(cx);
            let owner = super::Owner::Session("owner-probe".to_owned());
            let tab = harness.browser.update(cx, |browser, _| browser.tabs.open(None, owner, "https://a.example/", None));
            harness.browse_sidebar_tab(tab, false, window, cx);
            assert_eq!(harness.browser.read(cx).sidebar_drag.browse_session_tab, Some(tab), "a session tab selects into the centre");
            harness.browse_sidebar_tab(tab, true, window, cx);
            assert!(harness.browser.read(cx).tabs.get(tab).is_none(), "a session tab closes");
            assert_eq!(harness.browser.read(cx).sidebar_drag.browse_session_tab, None, "closing the shown session tab clears the centre");
        });
    });
}

#[gpui::test]
fn two_session_tabs_hold_two_pages_with_one_live(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    cx.update(|cx| cx.bind_keys(crate::keymap::build_bindings()));
    let state = hermetic_state("tabs");
    let (baaz, vc) = cx.add_window_view(|window, cx| {
        crate::app::Harness::new(
            crate::Args { login: crate::LoginSample::SignedIn, ..crate::Args::test(&state.2) },
            crate::runtime::CaptureToken::default(),
            window,
            cx,
        )
    });
    // Two session tabs behind one session key, driven at the registry
    // directly: no session view is open in this harness.
    vc.update(|window, cx| {
        baaz.update(cx, |harness, cx| {
            harness.ensure_tabs_loaded(cx);
            let owner = super::Owner::Session("tab-probe".to_owned());
            let first = harness.browser.update(cx, |browser, _| browser.tabs.open(None, owner.clone(), "https://a.example/", None));
            let second = harness.browser.update(cx, |browser, _| browser.tabs.open(None, owner.clone(), "https://b.example/", Some(first)));
            let page_first = harness.ensure_tab_page("tab-probe", first, window, cx);
            let page_second = harness.ensure_tab_page("tab-probe", second, window, cx);
            assert!(page_first != page_second, "each tab holds its own page");
            assert_eq!(
                harness.browser.read(cx).pages.states.len(),
                2,
                "two tabs in one session are two live pages"
            );
            // The newest tab is active; the agent tools point at it.
            assert_eq!(harness.browser.read(cx).tabs.active_of(&owner, None), Some(second));
            assert_eq!(
                harness.terminal_service.page_tools.test_browser_state("tab-probe"),
                Some(page_second.clone()),
                "registration follows the active tab"
            );
            // Only the active tab's page is unobscured.
            harness.browser.update(cx, |browser, cx| browser.apply_page_visibility(Some(second), true, None, false, cx));
            assert!(
                !page_second.read(cx).obscured(),
                "the active tab's page shows"
            );
            assert!(
                page_first.read(cx).obscured(),
                "the hidden tab's page is obscured"
            );
            // Switching tabs re-registers the agent tools and swaps
            // which page is live.
            harness.select_tab("tab-probe", first, window, cx);
            assert_eq!(harness.browser.read(cx).tabs.active_of(&owner, None), Some(first));
            assert_eq!(
                harness.terminal_service.page_tools.test_browser_state("tab-probe"),
                Some(page_first.clone()),
                "registration follows the switch"
            );
            harness.browser.update(cx, |browser, cx| browser.apply_page_visibility(Some(first), true, None, false, cx));
            assert!(!page_first.read(cx).obscured());
            assert!(page_second.read(cx).obscured());
            // Scoped discard drops only the hidden page: the tab keeps
            // its URL, and showing it again rebuilds at that URL.
            harness.discard_hidden_tabs(true, Some(first), None, cx);
            assert_eq!(
                harness.browser.read(cx).pages.states.len(),
                1,
                "the hidden page is discarded, the shown page kept"
            );
            assert!(
                harness.browser.read(cx).tabs.get(second).is_some(),
                "the discarded tab survives with its URL"
            );
            let rebuilt = harness.ensure_tab_page("tab-probe", second, window, cx);
            assert_eq!(rebuilt.read(cx).url().as_ref(), "https://b.example/");
            // Back on the first tab, the step drops the hidden second
            // page at once but spares the agent's active tab — the
            // live probe drives this verb.
            harness.select_tab("tab-probe", first, window, cx);
            harness.step_tab_discard_now(window, cx).expect("tab-discard-now runs");
            assert_eq!(
                harness.browser.read(cx).pages.states.len(),
                1,
                "tab-discard-now drops hidden pages, never the agent's tab"
            );
            assert_eq!(
                harness.terminal_service.page_tools.test_browser_state("tab-probe"),
                Some(page_first.clone()),
                "the spared page is still the agent's tab"
            );
        });
    });
    vc.run_until_parked();
    restore_state(state);
}

#[gpui::test]
fn closed_session_page_stays_closed_after_loading_stored_tabs(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("closed-session-page");
    let _disk = baaz_browser_core::tabs::DiskTabStore::enter();
    let owner = Owner::Session("session-a".into());
    let mut tabs = super::tabs::Tabs::default();
    let closed = tabs.open(None, owner.clone(), "https://closed.example/", None);
    tabs.open(None, Owner::Person, "https://kept.example/", None);
    tabs.close(closed);
    super::tabs::write(&tabs);
    let stored = crate::test_support::store_legacy_right_state("session-a", r#"{"kind":"browser","browserUrl":"https://closed.example/"}"#);
    assert_eq!(serde_json::from_str::<serde_json::Value>(&stored).unwrap()["browserUrl"], "https://closed.example/");

    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    vc.update(|_, cx| baaz.update(cx, |h, cx| {
        h.ensure_tabs_loaded(cx);
        let tabs = &h.browser.read(cx).tabs;
        assert_eq!(tabs.tabs_of(&Owner::Person)[0].url, "https://kept.example/");
        assert!(tabs.tabs_of(&owner).is_empty(), "a closed session page was restored");
        let fresh = h.ensure_owner_tab(&owner, cx);
        assert_eq!(h.browser.read(cx).tabs.get(fresh).unwrap().url, super::BLANK);
    }));
    restore_state(state);
}

/// B2a-H1b: closing a background tab drops only its page — the active
/// tab, its page and the agent registration stay exactly put — and
/// closing a session's last tab unregisters the agent tools.
#[gpui::test]
fn closing_tabs_follows_only_the_active_tab(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    cx.update(|cx| cx.bind_keys(crate::keymap::build_bindings()));
    let state = hermetic_state("tabs-close");
    let (baaz, vc) = cx.add_window_view(|window, cx| {
        crate::app::Harness::new(
            crate::Args { login: crate::LoginSample::SignedIn, ..crate::Args::test(&state.2) },
            crate::runtime::CaptureToken::default(),
            window,
            cx,
        )
    });
    vc.update(|window, cx| {
        baaz.update(cx, |harness, cx| {
            harness.ensure_tabs_loaded(cx);
            let owner = super::Owner::Session("tab-close".to_owned());
            let first = harness.browser.update(cx, |browser, _| browser.tabs.open(None, owner.clone(), "https://a.example/", None));
            let second = harness.browser.update(cx, |browser, _| browser.tabs.open(None, owner.clone(), "https://b.example/", Some(first)));
            let page_second = harness.ensure_tab_page("tab-close", second, window, cx);
            assert_eq!(harness.browser.read(cx).tabs.active_of(&owner, None), Some(second));
            // Closing the background tab: its page drops, and nothing
            // else moves — no rebuild, no re-registration.
            harness.close_tab("tab-close", first, window, cx);
            assert!(!harness.browser.read(cx).pages.states.contains_key(&first));
            assert_eq!(harness.browser.read(cx).pages.states.len(), 1);
            assert_eq!(harness.browser.read(cx).tabs.active_of(&owner, None), Some(second));
            assert_eq!(
                harness.terminal_service.page_tools.test_browser_state("tab-close"),
                Some(page_second.clone()),
                "a background close never re-registers"
            );
            // Closing the active last tab: the agent tools lose the
            // session's page.
            harness.close_tab("tab-close", second, window, cx);
            assert!(harness.browser.read(cx).pages.states.is_empty());
            assert!(
                harness
                    .terminal_service
                    .page_tools
                    .test_browser_state("tab-close")
                    .is_none(),
                "no page survives the last close through the agent tools"
            );
            assert!(harness.browser.read(cx).tabs.tabs_of(&owner).is_empty());
        });
    });
    vc.run_until_parked();
    restore_state(state);
}

/// B2a-H1c: closing a person tab while another project is current still
/// reads `was_active` off the tab's OWN space. The old code asked the
/// current project's space, so an active tab closed from elsewhere
/// looked like a background close: the neighbour never built and the
/// agent tools stayed pointed at the dead tab.
#[gpui::test]
fn closing_a_person_tab_from_another_space_follows_its_own_space(
    cx: &mut gpui::TestAppContext,
) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    cx.update(|cx| cx.bind_keys(crate::keymap::build_bindings()));
    let state = hermetic_state("tabs-space");
    let (baaz, vc) = cx.add_window_view(|window, cx| {
        crate::app::Harness::new(
            crate::Args { login: crate::LoginSample::SignedIn, ..crate::Args::test(&state.2) },
            crate::runtime::CaptureToken::default(),
            window,
            cx,
        )
    });
    vc.update(|window, cx| {
        baaz.update(cx, |harness, cx| {
            harness.ensure_tabs_loaded(cx);
            let owner = Owner::Person;
            let first = harness.browser.update(cx, |browser, _| browser.tabs.open(Some("p1".into()), owner.clone(), "https://a.example/", None));
            let second = harness.browser.update(cx, |browser, _| browser.tabs.open(Some("p1".into()), owner.clone(), "https://b.example/", Some(first)));
            assert_eq!(
                harness.browser.read(cx).tabs.active_of(&owner, Some("p1")),
                Some(second)
            );
            let page_first = harness.ensure_tab_page("home", first, window, cx);
            let _page_second = harness.ensure_tab_page("home", second, window, cx);
            // Switch projects: the strip now shows p2 (empty), but the
            // close still targets p1's active tab.
            harness.current_project = Some("p2".into());
            harness.close_tab("home", second, window, cx);
            assert_eq!(
                harness.browser.read(cx).tabs.active_of(&owner, Some("p1")),
                Some(first),
                "the model neighbours within the tab's own space"
            );
            assert_eq!(
                harness.browser.read(cx).agent.agent_tabs.get("home"),
                Some(&first),
                "the neighbour takes the agent registration even closed from another space"
            );
            assert_eq!(
                harness.terminal_service.page_tools.test_browser_state("home"),
                Some(page_first),
                "the agent tools point at the live neighbour, never the dead tab"
            );
        });
    });
    vc.run_until_parked();
    restore_state(state);
}

/// The Harness as the window's root with the keymap bound, in Browse on a
/// scripted page at `url`.
fn rooted_browse<'a>(cx: &'a mut gpui::TestAppContext, dir: &std::path::Path, url: &str) -> (gpui::Entity<crate::app::Harness>, &'a mut gpui::VisualTestContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    cx.update(|cx| cx.bind_keys(crate::keymap::build_bindings()));
    let (baaz, vc) = cx.add_window_view(|window, cx| {
        crate::app::Harness::new(
            crate::Args { login: crate::LoginSample::SignedIn, ..crate::Args::test(dir) },
            crate::runtime::CaptureToken::default(),
            window,
            cx,
        )
    });
    vc.update(|window, cx| {
        baaz.update(cx, |h, cx| {
            h.set_mode(crate::layout::Mode::Browse, window, cx);
            h.step_tab_new(url, window, cx).expect("a tab");
        })
    });
    vc.run_until_parked();
    (baaz, vc)
}

/// Plan 92 note: ⌘⇧C copies the shown page's link and says so, as the
/// tab menu's Copy link does.
#[gpui::test]
fn cmd_shift_c_copies_the_link_and_says_so(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("copy-link-toast");
    let (baaz, vc) = rooted_browse(cx, &state.2, "https://example.org/");
    vc.simulate_keystrokes("cmd-shift-c");
    vc.run_until_parked();
    let copied = vc.update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text()));
    assert_eq!(copied.as_deref(), Some("https://example.org/"), "the link is on the clipboard");
    let toast = vc.update(|_, cx| baaz.read(cx).overlays.read(cx).toasts.last().map(|toast| (toast.title.to_string(), toast.body.to_string())));
    assert_eq!(toast, Some(("Link copied".to_owned(), "https://example.org/".to_owned())), "and a toast says so");
    restore_state(state);
}

/// A-060: ⌘↩ and Esc inside Peek — through the window's keymap (gpui holds
/// the keyboard on the Peek's page) and through the page's key router (the
/// native page holds it): ⌘↩ makes it a tab, Esc closes it.
#[gpui::test]
fn peek_answers_cmd_enter_and_escape_from_inside(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("peek-keys");
    let (baaz, vc) = rooted_browse(cx, &state.2, "https://example.org/");
    let open_peek = |vc: &mut gpui::VisualTestContext| {
        vc.update(|window, cx| {
            baaz.update(cx, |h, cx| {
                let opener = h.browser.read(cx).browse_centre_shown(cx).expect("a tab in front");
                h.open_peek(opener, "https://www.iana.org/", window, cx);
            })
        });
        // The Peek takes the keyboard on the frame after it mounts.
        vc.run_until_parked();
        vc.update(|window, cx| window.simulate_next_frame(cx));
        vc.run_until_parked();
        assert!(vc.update(|_, cx| baaz.read(cx).browser.read(cx).peek_split.peek.is_some()), "Peek stands open");
    };
    let tabs = |vc: &mut gpui::VisualTestContext| vc.update(|_, cx| baaz.read(cx).browser.read(cx).tabs.tabs_of(&Owner::Person).len());
    let before = tabs(vc);
    open_peek(vc);
    vc.simulate_keystrokes("cmd-enter");
    vc.run_until_parked();
    assert!(vc.update(|_, cx| baaz.read(cx).browser.read(cx).peek_split.peek.is_none()), "⌘↩ ends the Peek");
    assert_eq!(tabs(vc), before + 1, "as a tab");
    open_peek(vc);
    vc.simulate_keystrokes("escape");
    vc.run_until_parked();
    assert!(vc.update(|_, cx| baaz.read(cx).browser.read(cx).peek_split.peek.is_none()), "Esc closes the Peek");
    assert_eq!(tabs(vc), before + 1, "and opens nothing");
    // The page's router: the native page held the keyboard.
    open_peek(vc);
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.deliver_cef_keystroke("cmd-enter", window, cx)));
    vc.run_until_parked();
    assert!(vc.update(|_, cx| baaz.read(cx).browser.read(cx).peek_split.peek.is_none()), "a routed ⌘↩ ends the Peek");
    assert_eq!(tabs(vc), before + 2, "as a tab");
    restore_state(state);
}

/// docs/95 5.8: closing a Peek gives the keyboard back to what had it —
/// the page beneath — by the overlay rule.
#[gpui::test]
fn closing_a_peek_gives_the_keyboard_back_to_the_page_beneath(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("peek-focus");
    let (baaz, vc) = rooted_browse(cx, &state.2, "https://example.org/");
    let page = vc.update(|window, cx| {
        let opener = baaz.read(cx).browser.read(cx).browse_centre_shown(cx).expect("a tab in front");
        let page = baaz.read(cx).browser.read(cx).pages.states.get(&opener).expect("the tab has a page").read(cx).focus_handle().clone();
        window.focus(&page, cx);
        (opener, page)
    });
    let (opener, page) = page;
    vc.run_until_parked();
    let peek = |vc: &mut gpui::VisualTestContext, url: &str| {
        vc.update(|window, cx| baaz.update(cx, |h, cx| h.open_peek(opener, url, window, cx)));
        vc.run_until_parked();
        vc.update(|window, cx| window.simulate_next_frame(cx));
        vc.run_until_parked();
    };
    let focused_page = |vc: &mut gpui::VisualTestContext| vc.update(|window, cx| page.is_focused(window) && window.focused(cx).is_some());
    peek(vc, "https://www.iana.org/");
    assert!(!focused_page(vc), "the Peek took the keyboard");
    vc.simulate_keystrokes("escape");
    vc.run_until_parked();
    vc.update(|window, cx| window.simulate_next_frame(cx));
    vc.run_until_parked();
    assert!(vc.update(|_, cx| baaz.read(cx).browser.read(cx).peek_split.peek.is_none()), "Esc closed it");
    assert!(focused_page(vc), "the page beneath has the keyboard again");
    // A Peek opened over an open Peek (same sign-ins) navigates it and
    // keeps what the first took: one Esc still gives the page back.
    peek(vc, "https://www.iana.org/");
    peek(vc, "https://example.com/");
    vc.simulate_keystrokes("escape");
    vc.run_until_parked();
    vc.update(|window, cx| window.simulate_next_frame(cx));
    vc.run_until_parked();
    assert!(focused_page(vc), "back to the page, not the first Peek's");
    restore_state(state);
}

/// A-062: a tab whose own navigation turned into a download is not left
/// naming the file's address over a blank page: it reads as the page it
/// never left (here a new tab's blank).
#[gpui::test]
fn a_download_leaves_its_tab_on_the_page_it_never_left(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let state = hermetic_state("download-tab");
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    let file = "https://example.org/report.zip";
    let id = vc.update(|_, cx| {
        baaz.update(cx, |h, cx| {
            h.ensure_tabs_loaded(cx);
            h.browser.update(cx, |b, _| b.tabs.open(None, Owner::Person, file, None))
        })
    });
    let page = vc.update(|_, cx| {
        gpui::AppContext::new(cx, |cx| {
            let mut backend = FakeWebBackend::new();
            backend.navigate("about:blank");
            backend.script_download(aui_webview::DownloadState {
                id: 1,
                url: file.into(),
                file_name: "report.zip".into(),
                path: "/tmp/report.zip".into(),
                received: 0,
                total: None,
                state: aui_webview::DownloadStatus::Downloading,
            });
            WebviewState::new(Box::new(backend), cx)
        })
    });
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.browser.update(cx, |b, cx| b.adopt_page(id, page, cx))));
    vc.run_until_parked();
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.browser.update(cx, |b, cx| b.reconcile_pages(cx))));
    vc.run_until_parked();
    let (url, title) = vc.update(|_, cx| {
        let tab = baaz.read(cx).browser.read(cx).tabs.get(id).cloned().expect("the tab stays");
        (tab.url, tab.title)
    });
    assert_eq!(url, "about:blank", "the tab is back on the page it never left");
    assert_eq!(super::tabs::tab_label(&title, &url), "New tab");
    restore_state(state);
}

/// A-039: a pointer arriving on a native page replays as a plain move at
/// the arrival point, so the element it left sees it go.
#[test]
fn a_page_arrival_replays_as_a_move_at_its_point() {
    let shift = gpui::Modifiers { shift: true, ..Default::default() };
    let event = super::page_pointer_event(812.0, 233.5, shift);
    assert_eq!(event.position, gpui::point(gpui::px(812.0), gpui::px(233.5)));
    assert_eq!(event.pressed_button, None, "no drag: the page has the button if one is down");
    assert_eq!(event.modifiers, shift);
}
