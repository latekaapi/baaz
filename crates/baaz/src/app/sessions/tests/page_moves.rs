//! Pages and sessions, both ways: a session's tab shown in
//! Browse and brought back keeps its one page (no rebuild, no navigation);
//! Keep this tab hands a session's tab to the person, loaded again with
//! Browse's sign-ins; which sign-ins each page is built in, and clearing the
//! sessions'; Send page /
//! selection drafts the page's title, address and quoted selection; and
//! every menu offers these rows only where they work.

use super::*;
use crate::browser::{Owner, TabId};
use crate::overlay_stack::LayerKind;
use baaz_browser_core::signins::SignIns;

fn cef_profile(h: &Harness, tab: TabId, cx: &gpui::App) -> Option<String> {
    h.tab_signins(tab, cx).folder(&baaz_browser_core::signins::root())
}

/// "s-1" open in Sessions with one session tab on `url`, its page live;
/// answers that tab.
fn session_with_a_page(vc: &mut gpui::VisualTestContext, baaz: &Entity<Harness>, dir: &std::path::Path, url: &str) -> TabId {
    vc.update(|window, cx| {
        baaz.update(cx, |h, cx| {
            let view = view_for(h, "s-1", dir, window, cx);
            h.active = Some(view);
            h.session_list.update(cx, |list, _| list.sessions.push(chain_muse_entry("s-1", "Fix login", 2)));
            h.set_mode(crate::layout::Mode::Sessions, window, cx);
            h.ensure_tabs_loaded(cx);
            let space = h.browser.read(cx).browse_space();
            let tab = h.browser.update(cx, |b, _| b.tabs.open(space, Owner::Session("s-1".into()), url, None));
            h.browser.update(cx, |b, cx| b.tabs_changed(cx));
            h.ensure_tab_page("s-1", tab, window, cx);
            tab
        })
    })
}

fn page_of(baaz: &Entity<Harness>, vc: &mut gpui::VisualTestContext, tab: TabId) -> (gpui::EntityId, String) {
    vc.update(|_, cx| {
        let state = baaz.read(cx).browser.read(cx).pages.states.get(&tab).cloned().expect("the tab's page");
        let url = state.read(cx).url().to_string();
        (state.entity_id(), url)
    })
}

#[gpui::test]
fn the_page_shows_in_browse_and_comes_back_without_a_reload(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let state = hermetic_state("page-two-sizes");
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    let tab = session_with_a_page(vc, &baaz, &state.2, "https://example.com/");
    let (page, url) = page_of(&baaz, vc, tab);
    // Its row in Browse's list: that tab, its one page, still the session's.
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.step_page_expand(window, cx))).expect("the tab shows in Browse");
    // (Entering Browse may build the person's own blank tab; none after.)
    let builds = vc.update(|_, cx| baaz.read(cx).browser.read(cx).pages.browser_builds);
    vc.update(|_, cx| {
        let h = baaz.read(cx);
        assert_eq!(crate::layout::Layout::get(cx).mode, crate::layout::Mode::Browse);
        assert_eq!(h.browser.read(cx).browse_centre_shown(cx), Some(tab), "Browse shows the session's tab");
        assert_eq!(h.browse_centre_state(cx).map(|s| s.entity_id()), Some(page), "the same page entity, full width");
        assert!(h.shown_page_offers(cx).collapse, "a session's page in Browse offers the way back");
        // A fresh state has no tab of the person's own, so entering Browse
        // built a blank one with the Field up; the shown page is the
        // session's, and the Field must not stand over it.
        assert!(h.browser.read(cx).address.browse_address.is_none(), "no Field over the session's page");
        assert!(!h.field_overlay_wanted(cx), "and no Field float is wanted");
    });
    // Collapse: Sessions, the session, its Page on the same tab.
    assert!(vc.update(|window, cx| baaz.update(cx, |h, cx| h.collapse_to_session_page(window, cx))));
    vc.run_until_parked();
    vc.update(|_, cx| {
        let h = baaz.read(cx);
        let layout = crate::layout::Layout::get(cx);
        assert_eq!(layout.mode, crate::layout::Mode::Sessions, "back in Sessions");
        assert_eq!(h.active_id(cx).as_deref(), Some("s-1"), "on the session");
        assert!(layout.right_open && crate::layout::right_kind(layout) == crate::layout::RightKind::Browser, "its Page open");
        assert_eq!(h.pane_tab(cx), Some(tab), "on the same tab");
        assert_eq!(h.browser.read(cx).sidebar_drag.browse_session_tab, None, "Browse holds it no more");
    });
    let (after, after_url) = page_of(&baaz, vc, tab);
    assert_eq!(after, page, "the same page entity came back: nothing reloaded");
    assert_eq!(after_url, url, "and it did not navigate");
    assert_eq!(vc.update(|_, cx| baaz.read(cx).browser.read(cx).pages.browser_builds), builds, "no page was built on the way back");
    restore_state(state);
}

/// Which sign-ins `tab`'s live page was built in.
fn built_in(baaz: &Entity<Harness>, vc: &mut gpui::VisualTestContext, tab: TabId) -> Option<SignIns> {
    vc.update(|_, cx| baaz.read(cx).browser.read(cx).pages.page_signins.get(&tab).cloned())
}

#[gpui::test]
fn keep_this_tab_hands_the_session_tab_to_the_person_and_loads_it_again(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let state = hermetic_state("keep-tab");
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    let tab = session_with_a_page(vc, &baaz, &state.2, "https://example.com/");
    let (page, url) = page_of(&baaz, vc, tab);
    assert_eq!(built_in(&baaz, vc, tab), Some(SignIns::Sessions));
    assert!(vc.update(|_, cx| baaz.read(cx).tab_offers(tab, cx).keep), "a session's tab offers Keep");
    // Browse shows it as the session's tab; Keep there.
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.step_page_expand(window, cx))).expect("shown in Browse");
    assert!(vc.update(|_, cx| baaz.update(cx, |h, cx| h.keep_tab(tab, cx))));
    vc.update(|window, cx| {
        baaz.update(cx, |h, cx| {
            {
                let browser = h.browser.read(cx);
                let found = browser.tabs.get(tab).expect("the same tab");
                assert_eq!(found.owner, Owner::Person, "the person's now");
                assert_eq!(found.url, url);
                assert!(browser.tabs.tabs_of(&Owner::Session("s-1".into())).is_empty(), "the task folder no longer lists it");
                assert_eq!(browser.sidebar_drag.browse_session_tab, None, "Browse shows it as the person's");
                assert_eq!(browser.browse_centre_shown(cx), Some(tab), "still on screen");
                assert!(h.terminal_service.page_tools.test_browser_state("s-1").is_none(), "the session's agent has no hold on it");
            }
            assert!(!h.tab_offers(tab, cx).keep, "a person's tab offers no Keep");
            // The centre's next frame builds its page.
            h.browse_centre_page(window, cx);
        })
    });
    let (after, after_url) = page_of(&baaz, vc, tab);
    assert_ne!(after, page, "a new page: the old one had the sessions' sign-ins");
    assert_eq!(after_url, url, "at the same address");
    assert_eq!(built_in(&baaz, vc, tab), Some(SignIns::Browse));
    // A person's tab cannot be kept again.
    assert!(!vc.update(|_, cx| baaz.update(cx, |h, cx| h.keep_tab(tab, cx))));
    restore_state(state);
}

/// Every way a page is built, and whose sign-ins it gets. A
/// project session's are the sessions', in whatever space it opened; the
/// person's tabs and a browser chat's keep Browse's, or their space's own.
#[gpui::test]
fn a_sessions_pages_have_their_own_sign_ins_and_browse_keeps_its(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let state = hermetic_state("page-signins");
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    let page = session_with_a_page(vc, &baaz, &state.2, "https://example.com/");
    let built = |vc: &mut gpui::VisualTestContext, tab| built_in(&baaz, vc, tab);
    assert_eq!(built(vc, page), Some(SignIns::Sessions), "the session's Page");
    let (nav, popup, person, peeked, chat_own, chat_tab) = vc.update(|window, cx| {
        baaz.update(cx, |h, cx| {
            // What `browser_navigate` (and so `browser_fetch`, which runs in
            // the page) opens for a session that is not on screen.
            h.ensure_agent_page("s-2", window, cx);
            let nav = h.browser.read(cx).tabs.active_of(&Owner::Session("s-2".into()), None).expect("its tab");
            assert_eq!(
                h.terminal_service.page_tools.test_browser_state("s-2").map(|s| s.entity_id()),
                h.browser.read(cx).pages.states.get(&nav).map(|s| s.entity_id()),
                "the tools act on that page"
            );
            // A link's new tab joins its opener's session.
            let popup = h.browser.update(cx, |b, _| crate::browser::chrome::place_popup_tab(&mut b.tabs, page, "https://pop.example/", false)).expect("popup");
            h.ensure_tab_page("s-1", popup, window, cx);
            let space = h.browser.read(cx).browse_space();
            let person = h.browser.update(cx, |b, _| b.tabs.open(space.clone(), Owner::Person, "https://mail.example/", None));
            h.ensure_tab_page(crate::browser::HOME_KEY, person, window, cx);
            h.open_peek(person, "https://peek.example/", window, cx);
            h.peek_to_tab(cx);
            let peeked = h.browser.read(cx).tabs.active_of(&Owner::Person, space.as_deref()).expect("the peeked tab");
            // A browser chat: the tab it works in is the person's; one it
            // owns itself (an older chat) is Browse's too.
            h.set_override("chat-1", |meta| meta.browser_chat = true, cx);
            let chat_tab = h.browser.update(cx, |b, _| b.tabs.open(space, Owner::Person, "https://shop.example/", None));
            h.ensure_tab_page(crate::browser::HOME_KEY, chat_tab, window, cx);
            h.bind_chat_tab("chat-1", chat_tab, true, cx);
            h.ensure_agent_page("chat-1", window, cx);
            let chat_own = h.browser.read(cx).tabs.active_of(&Owner::Session("chat-1".into()), None).expect("its tab");
            (nav, popup, person, peeked, chat_own, chat_tab)
        })
    });
    for (tab, want, what) in [
        (nav, SignIns::Sessions, "a background session's page"),
        (popup, SignIns::Sessions, "a session's new tab"),
        (person, SignIns::Browse, "a person's tab"),
        (peeked, SignIns::Browse, "a peek kept as a tab"),
        (chat_tab, SignIns::Browse, "the tab a browser chat is given"),
        (chat_own, SignIns::Browse, "a browser chat's own tab"),
    ] {
        assert_eq!(built(vc, tab), Some(want), "{what}");
    }
    // The folders: one for every session, none of them Browse's.
    vc.update(|_, cx| {
        let h = baaz.read(cx);
        let folder = |tab| cef_profile(h, tab, cx);
        assert!(folder(page).is_some() && folder(page) == folder(nav) && folder(page) == folder(popup));
        assert_eq!(folder(person), None);
        assert_eq!(folder(chat_own), None);
        assert!(baaz_browser_core::signins::root().starts_with(crate::store::support_dir()), "inside Baaz's own state");
    });
    // A space with its own sign-ins moves its person's and chats' tabs only.
    let space = vc.update(|_, cx| baaz.read(cx).browser.read(cx).browse_space()).expect("a space");
    vc.update(|window, cx| {
        baaz.update(cx, |h, cx| {
            h.toggle_space_signins(&space, cx);
            assert!(!h.browser.read(cx).pages.states.contains_key(&person), "the person's page is dropped");
            assert!(h.browser.read(cx).pages.states.contains_key(&page), "the session's is not touched");
            h.ensure_tab_page(crate::browser::HOME_KEY, person, window, cx);
        })
    });
    assert_eq!(built(vc, person), Some(SignIns::Space(space)));
    assert_eq!(built(vc, page), Some(SignIns::Sessions));
    restore_state(state);
}

#[gpui::test]
fn a_peek_rebuilds_if_its_opener_moves_to_a_session(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let state = hermetic_state("peek-session-store");
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    vc.update(|window, cx| baaz.update(cx, |h, cx| {
        h.ensure_tabs_loaded(cx);
        let opener = h.browser.update(cx, |b, _| b.tabs.open(None, Owner::Person, "about:blank", None));
        h.open_peek(opener, "https://peek.example/", window, cx);
        // Script Chromium's first address event, before the requested URL commits.
        let original = h.browser.update(cx, |browser, cx| {
            use aui_webview::{fake::FakeWebBackend, WebBackend, WebviewState};
            let mut backend = FakeWebBackend::new();
            backend.poll_events();
            backend.navigate("about:blank");
            let mut peek = browser.peek_split.peek.take().unwrap();
            peek.state = cx.new(|cx| WebviewState::new(Box::new(backend), cx));
            let id = peek.state.entity_id();
            browser.adopt_peek(peek, cx);
            id
        });
        let owner = Owner::Session("s-1".into());
        h.browser.update(cx, |b, _| assert!(b.tabs.move_to(opener, owner.clone(), None)));
        h.peek_to_tab(cx);
        let tab = h.browser.read(cx).tabs.active_of(&owner, None).unwrap();
        let page = h.ensure_tab_page("s-1", tab, window, cx);
        assert_ne!(page.entity_id(), original, "a session cannot adopt the Browse webview");
        assert_eq!(page.read(cx).url(), "https://peek.example/");
        assert_eq!(h.browser.read(cx).pages.page_signins.get(&tab), Some(&SignIns::Sessions));

        // A committed redirect is the address to take across the boundary.
        h.open_peek(opener, "https://peek.example/", window, cx);
        let page = h.browser.read(cx).peek_split.peek.as_ref().unwrap().state.clone();
        page.update(cx, |page, _| page.navigate("https://redirect.example/"));
        h.browser.update(cx, |b, _| assert!(b.tabs.move_to(opener, Owner::Person, None)));
        h.peek_to_tab(cx);
        let browser = h.browser.read(cx);
        let tab = browser.tabs.active_of(&Owner::Person, None).unwrap();
        assert_eq!(browser.tabs.get(tab).unwrap().url, "https://redirect.example/");

        // A blank reached after a real page is an actual destination.
        h.open_peek(opener, "https://peek.example/", window, cx);
        let peek = h.browser.read(cx).peek_split.peek.as_ref().unwrap();
        peek.state.clone().update(cx, |page, _| page.navigate("about:blank"));
        h.peek_to_tab(cx);
        let browser = h.browser.read(cx);
        let tab = browser.tabs.active_of(&Owner::Person, None).unwrap();
        assert_eq!(browser.tabs.get(tab).unwrap().url, "about:blank");
    }));
    restore_state(state);
}

#[gpui::test]
fn a_second_peek_uses_its_own_openers_store(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let state = hermetic_state("peek-openers");
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    vc.update(|window, cx| baaz.update(cx, |h, cx| {
        h.ensure_tabs_loaded(cx);
        let (person, session) = h.browser.update(cx, |b, _| {
            let person = b.tabs.open(None, Owner::Person, "about:blank", None);
            let session = b.tabs.open(None, Owner::Session("s-1".into()), "about:blank", None);
            (person, session)
        });
        h.open_peek(person, "https://browse.example/", window, cx);
        let original = h.browser.read(cx).peek_split.peek.as_ref().unwrap().state.entity_id();
        h.open_peek(session, "https://session.example/", window, cx);
        let peek = h.browser.read(cx).peek_split.peek.as_ref().unwrap();
        assert_ne!(peek.state.entity_id(), original, "the session's link needs its own store");
        assert_eq!(peek.opener, session);
        let second = peek.state.entity_id();
        h.peek_to_tab(cx);
        let browser = h.browser.read(cx);
        let tab = browser.tabs.active_of(&Owner::Session("s-1".into()), None).expect("promoted tab");
        assert_eq!(browser.pages.page_signins.get(&tab), Some(&SignIns::Sessions));
        assert_eq!(browser.pages.states[&tab].entity_id(), second, "the promoted page keeps its session store");
    }));
    restore_state(state);
}

#[gpui::test]
fn a_webkit_peeks_close_button_is_outside_the_native_page(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let state = hermetic_state("peek-close-bounds");
    let mut args = crate::Args::test(&state.2);
    args.login = crate::LoginSample::SignedIn;
    let (baaz, vc) = cx.add_window_view(|window, cx| Harness::new(args, crate::runtime::CaptureToken::default(), window, cx));
    vc.update(|window, cx| baaz.update(cx, |h, cx| {
        h.set_mode(crate::layout::Mode::Browse, window, cx);
        h.step_tab_new("https://browse.example/", window, cx).unwrap();
        let opener = h.browser.read(cx).browse_centre_shown(cx).unwrap();
        h.open_peek(opener, "https://peek.example/", window, cx);
        // Draw the WebKit chrome over the scripted page in the test window.
        h.browser.update(cx, |b, _| b.peek_split.peek.as_mut().unwrap().webkit = true);
    }));
    vc.run_until_parked();
    let page = vc.debug_bounds("peek-card-bounds").expect("native page card drawn");
    let close = vc.debug_bounds("peek-close-bounds").expect("close button drawn");
    assert!(page.size.width > gpui::px(0.) && page.size.height > gpui::px(0.));
    assert!(!page.intersects(&close), "native page {page:?} covers the close button {close:?}");
    vc.simulate_click(close.center(), gpui::Modifiers::default());
    assert!(vc.update(|_, cx| baaz.read(cx).browser.read(cx).peek_split.peek.is_none()));
    restore_state(state);
}

#[cfg(target_os = "macos")]
#[gpui::test]
fn a_focused_webkit_peek_handles_its_two_shortcuts(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let state = hermetic_state("webkit-peek-keys");
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    vc.update(|window, cx| baaz.update(cx, |h, cx| {
        h.ensure_tabs_loaded(cx);
        let opener = h.browser.update(cx, |b, _| b.tabs.open(None, Owner::Person, "about:blank", None));
        for key in ["escape", "cmd-enter"] {
            h.open_peek(opener, "https://peek.example/", window, cx);
            let page = h.browser.update(cx, |b, _| {
                let peek = b.peek_split.peek.as_mut().unwrap();
                peek.webkit = true;
                peek.state.clone()
            });
            assert!(!h.focused_webkit_peek_key(key, cx), "the host still has the keyboard");
            page.update(cx, |page, _| page.focus_page());
            assert!(!h.focused_webkit_peek_key("enter", cx), "page inputs receive Return");
            assert!(h.focused_webkit_peek_key(key, cx), "focused WebKit swallowed {key}");
            let browser = h.browser.read(cx);
            assert!(browser.peek_split.peek.is_none());
            let active = browser.tabs.active_of(&Owner::Person, None).unwrap();
            if key == "cmd-enter" {
                assert_eq!(browser.pages.states[&active].entity_id(), page.entity_id());
            } else {
                assert_eq!(active, opener);
            }
        }
    }));
    restore_state(state);
}

/// A click on the Page's address opens the field with the keyboard in
/// it, and what the window makes of that click leaves it there.
#[gpui::test]
fn a_click_on_the_address_keeps_the_keyboard_in_its_field(cx: &mut gpui::TestAppContext) {
    use gpui::Focusable as _;
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let state = hermetic_state("address-click");
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    let tab = session_with_a_page(vc, &baaz, &state.2, "https://example.com/");
    let page = vc.update(|_, cx| baaz.read(cx).browser.read(cx).pages.states.get(&tab).cloned().expect("built"));
    vc.update(|window, cx| {
        page.update(cx, |page, cx| page.begin_editing(window, cx));
        baaz.update(cx, |h, cx| h.handle_browser_intent(aui_webview::WebviewIntent::FocusUrl, window, cx));
    });
    vc.update(|window, cx| {
        let input = page.read(cx).address_input().expect("the field");
        assert!(input.focus_handle(cx).is_focused(window), "typing goes into the address");
    });
    restore_state(state);
}

/// "Open in Browse" is the address as the person's own tab,
/// loaded new with Browse's sign-ins; the session keeps its page.
#[gpui::test]
fn open_in_browse_loads_the_address_as_the_persons_tab(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let state = hermetic_state("open-in-browse");
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    let tab = session_with_a_page(vc, &baaz, &state.2, "https://example.com/");
    let before = page_of(&baaz, vc, tab);
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.handle_browser_intent(aui_webview::WebviewIntent::OpenInBrowse, window, cx)));
    let shown = vc.update(|_, cx| {
        let h = baaz.read(cx);
        let browser = h.browser.read(cx);
        assert_eq!(crate::layout::Layout::get(cx).mode, crate::layout::Mode::Browse);
        let shown = browser.browse_centre_shown(cx).expect("a tab shows");
        let found = browser.tabs.get(shown).expect("tab");
        assert_eq!((&found.owner, found.url.as_str()), (&Owner::Person, "https://example.com/"));
        assert_eq!(browser.tabs.tabs_of(&Owner::Person).len(), 1, "no blank tab beside it");
        assert_eq!(h.shown_signins_line(cx).as_deref(), Some("Uses Browse\u{2019}s sign-ins."));
        shown
    });
    assert_ne!(shown, tab, "another tab");
    assert_eq!(built_in(&baaz, vc, shown), Some(SignIns::Browse));
    assert_eq!(page_of(&baaz, vc, tab), before, "the session's page is as it was");
    // The session's own tab in Browse says whose sign-ins it has.
    vc.update(|window, cx| {
        baaz.update(cx, |h, cx| {
            h.browse_sidebar_tab(tab, false, window, cx);
            assert_eq!(h.shown_signins_line(cx).as_deref(), Some("Uses your sessions\u{2019} sign-ins, not Browse\u{2019}s."));
        })
    });
    restore_state(state);
}

/// Clearing the sessions' sign-ins asks, then closes their
/// pages and moves them on to an empty profile; Browse's page stays live.
#[gpui::test]
fn clearing_the_sessions_sign_ins_leaves_browse_alone(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let state = hermetic_state("clear-signins");
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    let tab = session_with_a_page(vc, &baaz, &state.2, "https://example.com/");
    let root = baaz_browser_core::signins::root();
    let old = baaz_browser_core::signins::sessions_folder(&root);
    std::fs::create_dir_all(root.join(&old)).unwrap();
    std::fs::write(root.join(&old).join("Cookies"), b"x").unwrap();
    let person = vc.update(|window, cx| {
        baaz.update(cx, |h, cx| {
            let space = h.browser.read(cx).browse_space();
            let person = h.browser.update(cx, |b, _| b.tabs.open(space, Owner::Person, "https://mail.example/", None));
            h.ensure_tab_page(crate::browser::HOME_KEY, person, window, cx);
            h.set_mode(crate::layout::Mode::Browse, window, cx);
            h.open_field_url(tab, "https://peek.example/", Some(aui_webview::LinkGesture::Peek), window, cx);
            h.open_settings_page("browser", cx);
            h.ask_clear_session_signins(cx);
            assert_eq!(baaz_browser_core::signins::sessions_folder(&root), old, "asking clears nothing");
            h.clear_session_signins_now(cx);
            let browser = h.browser.read(cx);
            assert!(browser.peek_split.peek.is_none(), "the Peek holding the cleared session store closed");
            assert!(!browser.pages.states.contains_key(&tab), "the session's page closed");
            assert!(browser.tabs.get(tab).is_some(), "its tab stays");
            assert!(browser.pages.states.contains_key(&person), "the person's page is live");
            assert!(h.terminal_service.page_tools.test_browser_state("s-1").is_none(), "the agent's hold went with the page");
            person
        })
    });
    let new = vc.update(|_, cx| cef_profile(baaz.read(cx), tab, cx)).expect("a folder");
    assert_ne!(new, old, "the next page opens in an empty profile");
    assert_eq!(vc.update(|_, cx| cef_profile(baaz.read(cx), person, cx)), None);
    vc.executor().advance_clock(std::time::Duration::from_secs(3));
    vc.run_until_parked();
    assert!(!root.join(&old).exists(), "the old sign-ins are deleted");
    vc.update(|window, cx| baaz.update(cx, |h, cx| {
        h.open_peek(person, "https://browse.example/", window, cx);
        let original = h.browser.read(cx).peek_split.peek.as_ref().unwrap().state.entity_id();
        h.clear_session_signins_now(cx);
        assert_eq!(h.browser.read(cx).peek_split.peek.as_ref().unwrap().state.entity_id(), original, "Browse keeps its Peek");
    }));
    restore_state(state);
}

/// The hand-over says whose sign-in it is on a session's page,
/// and nothing for a browser chat or for another kind of ask.
#[gpui::test]
fn the_sign_in_hand_over_says_it_is_for_sessions(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let state = hermetic_state("signin-note");
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    let ask = |kind: &str| crate::browser::automation::PersonAsk { kind: kind.into(), detail: "Sign in to GitHub".into(), approval: false };
    vc.update(|_, cx| {
        baaz.update(cx, |h, cx| {
            h.set_override("chat-1", |meta| meta.browser_chat = true, cx);
            assert_eq!(h.sign_in_note(&ask("login"), "s-1", cx).as_deref(), Some("For your sessions, not Browse"));
            assert_eq!(h.sign_in_note(&ask("login"), "chat-1", cx), None);
            assert_eq!(h.sign_in_note(&ask("captcha"), "s-1", cx), None);
        })
    });
    restore_state(state);
}

#[gpui::test]
fn send_page_and_selection_draft_the_page_into_the_composer_on_screen(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let state = hermetic_state("send-page");
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    let tab = session_with_a_page(vc, &baaz, &state.2, "https://example.com/");
    // No selection read yet: the selection is not offered and not sent.
    assert!(!vc.update(|_, cx| baaz.read(cx).tab_offers(tab, cx).send_selection));
    assert!(!vc.update(|window, cx| baaz.update(cx, |h, cx| h.send_tab_page(tab, true, window, cx))));
    // The Page's composer is on screen: Send page drafts there, no picker.
    assert!(vc.update(|window, cx| baaz.update(cx, |h, cx| h.send_tab_page(tab, false, window, cx))));
    let (title, url) = vc.update(|_, cx| {
        let s = baaz.read(cx).browser.read(cx).pages.states.get(&tab).cloned().expect("page");
        (s.read(cx).title().to_string(), s.read(cx).url().to_string())
    });
    vc.update(|_, cx| {
        let h = baaz.read(cx);
        assert!(!h.overlays.read(cx).stack.is_open(LayerKind::AttachPicker), "the visible composer takes it");
        assert_eq!(h.active.as_ref().expect("open").read(cx).draft_text(cx), crate::browser::page_draft(&title, &url, None));
    });
    // The page answers its selection (the scripted page's fixture line).
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.browser.update(cx, |b, cx| b.ask_selection(tab, cx))));
    // The page's poll drains its answer; the reconcile it arms routes it.
    vc.executor().advance_clock(std::time::Duration::from_millis(500));
    vc.run_until_parked();
    let selection = vc.update(|_, cx| baaz.read(cx).browser.read(cx).reads.selections.get(&tab).cloned());
    assert_eq!(selection.as_deref(), Some(aui_webview::fake::FAKE_SELECTION), "the selection landed");
    assert!(vc.update(|_, cx| baaz.read(cx).tab_offers(tab, cx).send_selection), "now offered");
    assert!(vc.update(|window, cx| baaz.update(cx, |h, cx| h.send_tab_page(tab, true, window, cx))));
    let draft = vc.update(|_, cx| baaz.read(cx).active.as_ref().expect("open").read(cx).draft_text(cx));
    assert!(draft.ends_with(&format!("> {}", aui_webview::fake::FAKE_SELECTION)), "the selection is quoted, got {draft:?}");
    restore_state(state);
}

/// Each menu offers a row only where it works — Send page on a
/// page (never a blank tab), Keep this tab on a session's tab only, Back to
/// the session's Page only for a project session's page in Browse (never a
/// browser chat's), Send selection only with a selection; the Field lists
/// its commands the same way, and so does the Page's nav row.
#[gpui::test]
fn the_rows_show_only_where_they_work(cx: &mut gpui::TestAppContext) {
    use crate::browser::{field_command_offered, FieldAction};
    use aui::screens::sidebar::{MenuOffers, PageAction};
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let state = hermetic_state("rows-work");
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    let session_tab = session_with_a_page(vc, &baaz, &state.2, "https://example.com/");
    let (person_tab, blank_tab, chat_tab) = vc.update(|window, cx| {
        baaz.update(cx, |h, cx| {
            let space = h.browser.read(cx).browse_space();
            let person = h.browser.update(cx, |b, _| b.tabs.open(space.clone(), Owner::Person, "https://docs.rs/", None));
            let blank = h.browser.update(cx, |b, _| b.tabs.open(space.clone(), Owner::Person, crate::browser::tabs::BLANK, None));
            h.set_override("chat-1", |meta| meta.browser_chat = true, cx);
            let chat = h.browser.update(cx, |b, _| b.tabs.open(space, Owner::Session("chat-1".into()), "https://chat.example/", None));
            h.browser.update(cx, |b, cx| b.tabs_changed(cx));
            let _ = window;
            (person, blank, chat)
        })
    });
    vc.update(|_, cx| {
        let h = baaz.read(cx);
        assert_eq!(h.tab_offers(person_tab, cx), MenuOffers { send_page: true, ..Default::default() }, "a person's page: send only");
        assert_eq!(h.tab_offers(blank_tab, cx), MenuOffers::default(), "a blank tab offers nothing");
        assert_eq!(h.tab_offers(session_tab, cx), MenuOffers { send_page: true, keep: true, ..Default::default() }, "a session's page: send and keep");
        assert!(h.tab_offers(chat_tab, cx).keep, "a browser chat's tab can be kept too");
        // The Page pane's nav row: its tab's offers.
        let facts = h.right_facts(cx);
        assert_eq!(facts.page_offers, aui::workbench::PageNavExtras { send_page: true, keep_tab: true, ..Default::default() }, "the Page offers send and keep");
    });
    // Browse on the browser chat's tab: no way back (it has no Page).
    vc.update(|window, cx| {
        baaz.update(cx, |h, cx| {
            h.set_mode(crate::layout::Mode::Browse, window, cx);
            h.browser.update(cx, |b, cx| b.set_session_tab(Some(chat_tab), cx));
        })
    });
    assert!(!vc.update(|_, cx| baaz.read(cx).shown_page_offers(cx).collapse), "a browser chat's page has no Page to go back to");
    // On the person's page: no keep, no way back.
    vc.update(|window, cx| {
        baaz.update(cx, |h, cx| {
            h.browser.update(cx, |b, cx| b.set_session_tab(None, cx));
            h.browser.update(cx, |b, _| b.tabs.activate(person_tab));
            let _ = window;
        })
    });
    let offers = vc.update(|_, cx| baaz.read(cx).shown_page_offers(cx));
    assert_eq!(offers, MenuOffers { send_page: true, ..Default::default() });
    // The Field lists only what works.
    assert!(field_command_offered(FieldAction::Page(PageAction::SendPage), offers));
    for hidden in [PageAction::SendSelection, PageAction::Keep, PageAction::Collapse] {
        assert!(!field_command_offered(FieldAction::Page(hidden), offers), "{hidden:?} is not listed");
    }
    assert!(field_command_offered(FieldAction::ForgetSite, offers), "the other commands stay");
    restore_state(state);
}

/// A session whose agent waits for the person on its page reads as
/// needing them in the sidebar, in the agent's own words, until they answer.
#[cfg(feature = "probe")]
#[gpui::test]
fn a_session_waiting_at_its_page_needs_you_in_the_sidebar(cx: &mut gpui::TestAppContext) {
    use baaz_core::sidebar::{NeedKind, SessionState};
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let state = hermetic_state("page-asks-row");
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    let tab = session_with_a_page(vc, &baaz, &state.2, "https://example.com/");
    let row = |vc: &mut gpui::VisualTestContext| {
        vc.executor().advance_clock(std::time::Duration::from_secs(3));
        vc.run_until_parked();
        vc.update(|_, cx| baaz.read(cx).session_list.read(cx).sessions.iter().find(|row| row.id == "s-1").expect("its row").clone())
    };
    vc.update(|_, cx| {
        let h = baaz.read(cx);
        let page = h.browser.read(cx).pages.states.get(&tab).cloned().expect("the tab's page");
        h.terminal_service.page_tools.script_driving("s-1", &page, "waiting for you", (0.0, 0.0));
        h.terminal_service.page_tools.test_ask("s-1", crate::browser::automation::PersonAsk { kind: "login".into(), detail: "Sign in to GitHub".into(), approval: false });
    });
    let asked = row(vc);
    assert_eq!(asked.session_state(), SessionState::NeedsYou(NeedKind::Question));
    assert_eq!(asked.question_text(), Some("Sign in to GitHub"));
    vc.update(|_, cx| baaz.read(cx).terminal_service.page_tools.answer_person("s-1", true));
    assert_eq!(row(vc).question_text(), None, "answered, it no longer waits");
    restore_state(state);
}

/// Stop on the hand-over did nothing, and the agent waited on.
#[cfg(feature = "probe")]
#[gpui::test]
fn stop_on_the_hand_over_ends_the_wait(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let state = hermetic_state("page-stop");
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    let tab = session_with_a_page(vc, &baaz, &state.2, "https://example.com/");
    vc.update(|_, cx| {
        baaz.update(cx, |h, cx| {
            let page = h.browser.read(cx).pages.states.get(&tab).cloned().expect("the tab's page");
            h.terminal_service.page_tools.script_driving("s-1", &page, "waiting for you", (0.0, 0.0));
            h.terminal_service.page_tools.test_ask("s-1", crate::browser::automation::PersonAsk { kind: "login".into(), detail: "Sign in to GitHub".into(), approval: false });
            assert_eq!(h.terminal_service.page_tools.session_asking().as_deref(), Some("s-1"));
            h.line_intent("s-1", aui::browse::agent_window::LineIntent::Stop, cx);
            assert_eq!(h.terminal_service.page_tools.session_asking(), None);
        })
    });
    restore_state(state);
}

/// A session's old pages go to sleep past the limit and keep their
/// tabs; a page tool that names one wakes it, and the session's current page
/// stays the current one.
#[gpui::test]
fn a_sessions_old_pages_sleep_and_wake_for_a_tool(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let state = hermetic_state("pages-sleep");
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    let first = session_with_a_page(vc, &baaz, &state.2, "https://example.com/0");
    vc.update(|window, cx| baaz.update(cx, |h, _| h.window_sync.handle = Some(window.window_handle())));
    let call = |vc: &mut gpui::VisualTestContext, params: serde_json::Value| -> serde_json::Value {
        let (reply, answers) = std::sync::mpsc::channel();
        let call = crate::terminal::service::TabsCall { session: "s-1".into(), params, id: serde_json::json!(1), reply };
        vc.update(|_, cx| baaz.update(cx, |h, cx| h.agent_tabs_call(call, cx)));
        vc.run_until_parked();
        serde_json::from_str(&answers.recv().expect("an answer")).expect("json")
    };
    let mut last = first;
    for n in 1..30 {
        let answer = call(vc, serde_json::json!({"op": "open", "url": format!("https://example.com/{n}")}));
        last = TabId(answer["result"]["tab"].as_u64().unwrap_or_else(|| panic!("{answer}")));
    }
    let live = |vc: &mut gpui::VisualTestContext| vc.update(|_, cx| baaz.read(cx).browser.read(cx).pages.states.keys().copied().collect::<Vec<_>>());
    let pages = live(vc);
    assert_eq!(pages.len(), crate::browser::LIVE_SESSION_PAGES);
    assert!(pages.contains(&last) && !pages.contains(&first), "the newest live, the oldest asleep");
    let tabs = call(vc, serde_json::json!({"op": "list"}));
    assert_eq!(tabs["result"]["tabs"].as_array().map(Vec::len), Some(30), "every tab stays");
    call(vc, serde_json::json!({"op": crate::terminal::service::WAKE_TAB, "tab": first.0}));
    let pages = live(vc);
    assert!(pages.contains(&first), "woken");
    assert_eq!(pages.len(), crate::browser::LIVE_SESSION_PAGES);
    let current = vc.update(|_, cx| baaz.read(cx).browser.read(cx).agent.agent_tabs.get("s-1").copied());
    assert_eq!(current, Some(last), "waking one is not opening it");
}

#[gpui::test]
fn closing_the_last_find_tab_releases_its_shared_input(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("last-find-tab");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let baaz = boot_signed_in(vc, &state.2);
    let [first, second] = vc.update(|window, cx| baaz.update(cx, |h, cx| {
        h.set_mode(crate::layout::Mode::Browse, window, cx);
        ["https://example.com/one", "https://example.com/two"].map(|url| {
            h.step_tab_new(url, window, cx).expect("fixture tab opens");
            h.open_browse_find(window, cx);
            h.browser.read(cx).browse_centre_shown(cx).expect("the new tab is shown")
        })
    }));
    vc.update(|window, cx| baaz.update(cx, |h, cx| {
        h.close_person_tab(first, window, cx);
        let browser = h.browser.read(cx);
        assert!(browser.find_strips.visible(Some(second)).is_some());
        assert!(browser.address.browse_find.is_some() && browser.address.browse_find_sub.is_some(),
            "the other tab still uses the input");
    }));
    vc.update(|window, cx| baaz.update(cx, |h, cx| {
        h.close_person_tab(second, window, cx);
        let browser = h.browser.read(cx);
        assert!(!browser.find_strips.any_open());
        assert!(browser.address.browse_find.is_none(), "the last closed strip releases the input");
        assert!(browser.address.browse_find_sub.is_none(), "the last closed strip releases the subscription");
    }));
    restore_state(state);
}

#[gpui::test]
fn a_crashed_page_clears_find_before_it_claims_the_whole_rect(cx: &mut gpui::TestAppContext) {
    use aui_webview::{FakeWebBackend, WebBackend, WebviewState};
    let state = hermetic_state("crashed-find-strip");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let baaz = boot_signed_in(vc, &state.2);
    let url = "https://example.com/find";
    let (id, page) = vc.update(|window, cx| baaz.update(cx, |h, cx| {
        h.set_mode(crate::layout::Mode::Browse, window, cx);
        h.step_tab_new(url, window, cx).expect("fixture tab opens");
        h.open_browse_find(window, cx);
        h.occlude_pages(window, cx);
        let browser = h.browser.read(cx);
        let id = browser.browse_centre_shown(cx).expect("fixture tab is shown");
        assert!(browser.find_strips.visible(Some(id)).is_some());
        assert_ne!(browser.centre_page_rect, Some(h.page_covers(window, cx).centre_rect),
            "an open find strip reserves part of the rect");
        let mut backend = FakeWebBackend::new();
        backend.navigate(url);
        backend.script_find("sample", 1, 2, true);
        backend.script_crashed("scripted renderer crash");
        let page = cx.new(|cx| WebviewState::new(Box::new(backend), cx));
        h.browser.update(cx, |browser, cx| browser.adopt_page(id, page.clone(), cx));
        (id, page)
    }));
    vc.run_until_parked();
    vc.update(|window, cx| baaz.update(cx, |h, cx| {
        assert!(page.read(cx).crashed().is_some(), "the scripted crash arrived");
        assert!(page.read(cx).find_state().is_some(), "the old find result still needs clearing");
        let full_rect = h.page_covers(window, cx).centre_rect;
        h.occlude_pages(window, cx);
        let browser = h.browser.read(cx);
        assert!(browser.find_strips.visible(Some(id)).is_none(), "the crash closes the strip");
        assert!(page.read(cx).find_state().is_none(), "the crash clears the old find result");
        assert_eq!(browser.centre_page_rect, Some(full_rect), "the same pass gives the crash page the full rect");
    }));
    restore_state(state);
}

/// A-017: a `target=_blank` link clicked on the session's Page made a
/// second tab the Page never showed — the popup drain asked only Browse's
/// centre what is on screen. In Sessions the Page's live tab is on screen:
/// its foreground link opens and shows there.
#[gpui::test]
fn a_new_tab_link_on_the_page_shows_on_the_page(cx: &mut gpui::TestAppContext) {
    use aui_webview::{FakeWebBackend, WebBackend, WebviewState};
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let state = hermetic_state("page-link-new-tab");
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    let opener = session_with_a_page(vc, &baaz, &state.2, "https://example.com/a.html");
    let fake = std::rc::Rc::new(std::cell::RefCell::new(FakeWebBackend::new()));
    fake.borrow_mut().navigate("https://example.com/a.html");
    vc.update(|window, cx| baaz.update(cx, |h, cx| {
        h.open_right_on(crate::layout::RightKind::Browser, cx);
        let page = cx.new(|cx| WebviewState::new(Box::new(crate::app::tests::SharedPage(fake.clone())), cx));
        h.browser.update(cx, |b, cx| b.adopt_page(opener, page, cx));
        h.occlude_pages(window, cx);
        assert_eq!(h.browser.read(cx).occlusion.shown().pane, Some(opener), "setup: the Page shows the opener");
    }));
    vc.run_until_parked();
    // The page's target=_blank click, as CEF reports it: a foreground open request.
    fake.borrow_mut().script_open_request("https://example.com/b.html", true);
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.browser.update(cx, |b, cx| b.reconcile_pages(cx))));
    vc.run_until_parked();
    vc.update(|_, cx| {
        let h = baaz.read(cx);
        assert_eq!(h.active_page_count(cx), 2, "the link made a second page");
        let shown = h.pane_tab(cx).expect("the Page shows a tab");
        assert_ne!(shown, opener, "the Page follows the link");
        assert_eq!(h.browser.read(cx).tabs.get(shown).expect("the new tab").url, "https://example.com/b.html");
    });
    restore_state(state);
}

/// A-017's guard: with the Page not on screen (the pane closed), the same
/// foreground link stays in the background — only the tab on screen may
/// bring a tab forward.
#[gpui::test]
fn a_new_tab_link_off_screen_stays_in_the_background(cx: &mut gpui::TestAppContext) {
    use aui_webview::{FakeWebBackend, WebBackend, WebviewState};
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let state = hermetic_state("page-link-off-screen");
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    let opener = session_with_a_page(vc, &baaz, &state.2, "https://example.com/a.html");
    let fake = std::rc::Rc::new(std::cell::RefCell::new(FakeWebBackend::new()));
    fake.borrow_mut().navigate("https://example.com/a.html");
    vc.update(|window, cx| baaz.update(cx, |h, cx| {
        crate::layout::Layout::stage(cx, |layout| layout.right_open = false);
        let page = cx.new(|cx| WebviewState::new(Box::new(crate::app::tests::SharedPage(fake.clone())), cx));
        h.browser.update(cx, |b, cx| b.adopt_page(opener, page, cx));
        h.occlude_pages(window, cx);
    }));
    fake.borrow_mut().script_open_request("https://example.com/b.html", true);
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.browser.update(cx, |b, cx| b.reconcile_pages(cx))));
    vc.run_until_parked();
    vc.update(|_, cx| {
        let h = baaz.read(cx);
        assert_eq!(h.active_page_count(cx), 2, "the tab is still made");
        assert_eq!(h.pane_tab(cx), Some(opener), "but the session's active tab stays the opener");
    });
    restore_state(state);
}

/// A-017's default decision: Recent pages lists the session's other pages
/// first, so the menu reaches every page "N pages" counts, and a row shows
/// that page on the Page.
#[gpui::test]
fn recent_pages_lists_the_sessions_other_pages(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let state = hermetic_state("recent-other-pages");
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    let first = session_with_a_page(vc, &baaz, &state.2, "https://example.com/a.html");
    let second = vc.update(|window, cx| baaz.update(cx, |h, cx| {
        let space = h.browser.read(cx).browse_space();
        let tab = h.browser.update(cx, |b, _| b.tabs.open(space, Owner::Session("s-1".into()), "https://example.com/b.html", None));
        h.browser.update(cx, |b, cx| b.tabs_changed(cx));
        h.ensure_tab_page("s-1", tab, window, cx);
        h.show_session_page(first, cx);
        tab
    }));
    vc.run_until_parked();
    let (count, others) = vc.update(|_, cx| baaz.update(cx, |h, cx| {
        (h.active_page_count(cx), h.with_right_pane(cx, |pane, _| pane.facts.other_pages.iter().map(|p| p.tab).collect::<Vec<_>>()))
    }));
    assert_eq!(count, 2);
    assert_eq!(others, vec![second], "the page not on screen is listed");
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.with_right_pane(cx, |pane, cx| pane.open_recent_page(0, cx))));
    vc.run_until_parked();
    assert_eq!(vc.update(|_, cx| baaz.read(cx).pane_tab(cx)), Some(second), "the row shows that page on the Page");
    restore_state(state);
}

/// A-052: a coding session done for the sweep's wait lost its pages, and
/// its Page said "No page yet". Its pages now sleep: the live page goes,
/// the tab stays, so the session still has its pages to show again.
#[gpui::test]
fn a_done_sessions_pages_sleep_and_stay(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let state = hermetic_state("done-pages-sleep");
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    let first = session_with_a_page(vc, &baaz, &state.2, "https://example.com/a.html");
    let second = vc.update(|window, cx| baaz.update(cx, |h, cx| {
        let space = h.browser.read(cx).browse_space();
        let tab = h.browser.update(cx, |b, _| b.tabs.open(space, Owner::Session("s-1".into()), "https://example.com/b.html", None));
        h.browser.update(cx, |b, cx| b.tabs_changed(cx));
        h.ensure_tab_page("s-1", tab, window, cx);
        // Seen working, done long ago: due now.
        h.browser.update(cx, |b, _| {
            b.agent.task_seen_working.insert("s-1".into());
            b.agent.task_done_at.insert("s-1".into(), 0);
        });
        tab
    }));
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.close_done_task_tabs(cx)));
    vc.run_until_parked();
    vc.update(|_, cx| {
        let browser = baaz.read(cx).browser.read(cx);
        assert!(browser.tabs.get(first).is_some() && browser.tabs.get(second).is_some(), "both pages stay the session's");
        assert!(!browser.pages.states.contains_key(&second), "the page not on screen went to sleep");
    });
    assert_eq!(vc.update(|_, cx| baaz.read(cx).active_page_count(cx)), 2, "\"2 pages\" still");
    restore_state(state);
}
