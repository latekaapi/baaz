//! One Ask, and nothing into a composer no one can see: ✦,
//! the Field's Ask and ⌘J open the agent card in place (the one chat) and start no session; a
//! hand-off, a screenshot or notes from Browse go to the session the person
//! picks — keyed by its id, never `active` — with a toast whose Open takes
//! them there; a cancelled pick attaches nothing; with the composer on
//! screen a screenshot attaches there, no picker.

use super::*;
use crate::app::agent_window::CardUi;
use crate::app::browser_handoff::HandoffTarget;
use crate::overlay_stack::LayerKind;

/// A 1-px PNG the composer decodes.
const PNG: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01,
    0x08, 0x06, 0x00, 0x00, 0x00, 0x1f, 0x15, 0xc4, 0x89, 0x00, 0x00, 0x00, 0x0b, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0x60, 0x00, 0x02, 0x00,
    0x00, 0x05, 0x00, 0x01, 0x7a, 0x5e, 0xab, 0x3f, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
];

/// A harness with "s-1" open (titled "Fix login") and "s-2" listed
/// ("Refund page"), then Browse on example.com.
fn browse_over_a_page(vc: &mut gpui::VisualTestContext, dir: &std::path::Path) -> Entity<Harness> {
    let baaz = boot_harness(vc, dir);
    vc.update(|window, cx| {
        baaz.update(cx, |h, cx| {
            let view = view_for(h, "s-1", dir, window, cx);
            h.active = Some(view);
            h.session_list.update(cx, |list, _| {
                list.sessions.push(chain_muse_entry("s-1", "Fix login", 2));
                list.sessions.push(chain_muse_entry("s-2", "Refund page", 1));
            });
            h.set_mode(crate::layout::Mode::Browse, window, cx);
            h.ensure_browse_tab(window, cx);
            let tab = h.browser.read(cx).browse_centre_shown(cx).expect("Browse shows a tab");
            h.navigate_browse_tab(tab, "https://example.com/", window, cx);
        })
    });
    vc.run_until_parked();
    baaz
}

fn card(baaz: &Entity<Harness>, vc: &mut gpui::VisualTestContext) -> CardUi {
    vc.update(|_, cx| baaz.read(cx).browser.read(cx).agent.agent_window.card_ui)
}

fn page_chip(baaz: &Entity<Harness>, vc: &mut gpui::VisualTestContext) -> bool {
    vc.update(|_, cx| baaz.read(cx).browser.read(cx).agent.agent_window.page_chip)
}

fn close_card(baaz: &Entity<Harness>, vc: &mut gpui::VisualTestContext) {
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.browser.update(cx, |b, cx| b.set_agent_card(CardUi::Closed, cx))));
}

/// Whether `ask` went to the browser chat: queued on its start or sent as
/// its newest user turn — or, with no provider to ask, the card says so.
fn asked_or_told(baaz: &Entity<Harness>, vc: &mut gpui::VisualTestContext, ask: &str) -> bool {
    vc.update(|_, cx| {
        let h = baaz.read(cx);
        let notice = h.browser.read(cx).agent.agent_window.notice.is_some();
        let sent = h.registry.browser_chat().is_some_and(|view| {
            let rt = view.read(cx).rt(cx);
            rt.queued_start_sends().iter().any(|text| text.ends_with(ask))
                || rt.transcript_session().is_some_and(|s| {
                    s.turns.iter().any(|turn| matches!(turn, aui_protocol::Turn::User { text, .. } if text.ends_with(ask)))
                })
        });
        sent || (notice && h.registry.browser_chat().is_none())
    })
}

/// What no Ask may change: still Browse, "s-1" still the session, its
/// draft empty, nothing waiting for a session, no new row.
fn assert_nothing_drafted(baaz: &Entity<Harness>, vc: &mut gpui::VisualTestContext, how: &str) {
    vc.update(|_, cx| {
        let h = baaz.read(cx);
        assert_eq!(crate::layout::Layout::get(cx).mode, crate::layout::Mode::Browse, "{how}: stays in Browse");
        assert_eq!(h.active_id(cx).as_deref(), Some("s-1"), "{how}: starts no session");
        assert_eq!(h.active.as_ref().expect("open").read(cx).draft_text(cx), "", "{how}: drafts nothing");
        assert!(h.browser.read(cx).agent.parcels.is_empty(), "{how}: nothing waits for a session");
        assert_eq!(h.session_list.read(cx).sessions.len(), 2, "{how}: no new row");
    });
}

/// The newest toast: its title and its action's id.
fn newest_toast(baaz: &Entity<Harness>, vc: &mut gpui::VisualTestContext) -> (String, Option<String>) {
    vc.update(|_, cx| {
        let toast = baaz.read(cx).overlays.read(cx).toasts.last().cloned().expect("a toast");
        (toast.title.to_string(), toast.actions.first().map(|a| a.id.to_string()))
    })
}

#[gpui::test]
fn star_the_fields_ask_and_cmd_j_open_the_card_and_start_no_session(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let state = hermetic_state("one-ask");
    let vc = cx.add_empty_window();
    let baaz = browse_over_a_page(vc, &state.2);
    // ✦: the card, ready to type, "This page" standing.
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.browse_ask_page(window, cx)));
    assert_eq!(card(&baaz, vc), CardUi::Card, "✦ opens the card");
    assert!(page_chip(&baaz, vc), "on the page shown");
    assert_nothing_drafted(&baaz, vc, "✦");
    // Owner 2026-11-28 ("why are both boxes shown?"): ✦ with the card
    // already open left the card and put the line's own ask under it. There
    // is one chat now: ✦ again keeps the one card, and the line has no
    // ask of its own to show (only the driving bar, with no agent driving).
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.browse_ask_page(window, cx)));
    assert_eq!(card(&baaz, vc), CardUi::Card, "✦ on the open card keeps the one card");
    assert!(vc.update(|_, cx| baaz.read(cx).line_view(cx).is_none()), "no second chat box under the card");
    // ⌘J on the open card closes it.
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.toggle_agent_card(window, cx)));
    assert_eq!(card(&baaz, vc), CardUi::Closed, "⌘J closes the open card");
    // ⌘J: the same card, the chip standing again after a ×.
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.browser.update(cx, |b, cx| b.set_page_chip(false, cx))));
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.toggle_agent_card(window, cx)));
    assert_eq!(card(&baaz, vc), CardUi::Card, "⌘J opens the card");
    assert!(page_chip(&baaz, vc), "each open puts \u{201C}This page\u{201D} back");
    assert_nothing_drafted(&baaz, vc, "⌘J");
    // A docked column stays docked when asked again.
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.toggle_agent_column(cx)));
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.browse_ask_page(window, cx)));
    assert_eq!(card(&baaz, vc), CardUi::Column, "an open column stays where it is");
    close_card(&baaz, vc);
    // The Field's Ask: the card, with the question asked there (or, with
    // no provider to ask, the card saying so) — never a session.
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.browse_ask("what is the refund window?", window, cx)));
    vc.run_until_parked();
    assert_eq!(card(&baaz, vc), CardUi::Card, "the Field's Ask opens the card");
    assert!(asked_or_told(&baaz, vc, "what is the refund window?"), "the Field's Ask asks in the card");
    vc.update(|_, cx| {
        let h = baaz.read(cx);
        assert_eq!(crate::layout::Layout::get(cx).mode, crate::layout::Mode::Browse, "the Field's Ask stays in Browse");
        assert_eq!(h.active_id(cx).as_deref(), Some("s-1"), "the Field's Ask opens no session");
        assert_eq!(h.active.as_ref().expect("open").read(cx).draft_text(cx), "", "the Field's Ask drafts nothing");
        assert!(h.browser.read(cx).agent.parcels.is_empty(), "nothing waits for a session");
    });
    restore_state(state);
}

/// The card's `+` (shown while no chip stands) puts "This page" back; its
/// quick action "Sum it up" asks the chat with the action's own ask.
#[gpui::test]
fn the_cards_plus_restores_the_page_and_sum_it_up_asks(cx: &mut gpui::TestAppContext) {
    use aui::browse::agent_window::CardIntent;
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let state = hermetic_state("one-ask-card");
    let vc = cx.add_empty_window();
    let baaz = browse_over_a_page(vc, &state.2);
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.browse_ask_page(window, cx)));
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.card_intent(CardIntent::ChipRemove("this-page".into()), window, cx)));
    assert!(!page_chip(&baaz, vc), "× removes the chip");
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.card_intent(CardIntent::Plus, window, cx)));
    assert!(page_chip(&baaz, vc), "+ puts \u{201C}This page\u{201D} back");
    let sum = crate::app::agent_window::site_action_ask("sum").expect("the Sum it up ask");
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.card_intent(CardIntent::Quick("sum".into()), window, cx)));
    vc.run_until_parked();
    assert!(asked_or_told(&baaz, vc, sum), "Sum it up asks the chat");
    vc.update(|_, cx| {
        let h = baaz.read(cx);
        assert!(h.registry.browser_chat().is_some(), "the scripted lane started the browser chat");
        assert_eq!(h.active_id(cx).as_deref(), Some("s-1"), "Sum it up opens no session");
        assert_eq!(crate::layout::Layout::get(cx).mode, crate::layout::Mode::Browse, "Sum it up stays in Browse");
    });
    restore_state(state);
}

#[gpui::test]
fn the_fields_ask_on_a_new_tab_asks_with_no_page(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let state = hermetic_state("one-ask-blank");
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    vc.update(|window, cx| {
        baaz.update(cx, |h, cx| {
            let view = view_for(h, "s-1", &state.2, window, cx);
            h.active = Some(view);
            h.set_mode(crate::layout::Mode::Browse, window, cx);
            h.ensure_browse_tab(window, cx);
        })
    });
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.browse_ask("hello", window, cx)));
    assert_eq!(card(&baaz, vc), CardUi::Card, "the card opens on a new tab too");
    vc.update(|_, cx| {
        let h = baaz.read(cx);
        assert!(!h.browser.read(cx).agent.agent_window.page_chip, "a new tab is no page to ask about");
        assert_eq!(h.active_id(cx).as_deref(), Some("s-1"), "no session");
        assert_eq!(crate::layout::Layout::get(cx).mode, crate::layout::Mode::Browse);
    });
    // `+` on a new tab: still no page to add.
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.card_intent(aui::browse::agent_window::CardIntent::Plus, window, cx)));
    assert!(!page_chip(&baaz, vc), "+ adds no page where none is shown");
    restore_state(state);
}

#[gpui::test]
fn a_hand_off_stays_on_the_page_and_its_toasts_open_takes_you_there(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let state = hermetic_state("one-ask-handoff");
    let vc = cx.add_empty_window();
    let baaz = browse_over_a_page(vc, &state.2);
    vc.update(|window, cx| {
        baaz.update(cx, |h, cx| {
            let chat = view_for(h, "chat-1", &state.2, window, cx);
            h.set_browser_chat(chat, cx);
            // A page the chat opened itself, in Browse's sign-ins.
            h.set_override("chat-1", |meta| meta.browser_chat = true, cx);
            h.ensure_agent_page("chat-1", window, cx);
        })
    });
    // "s-2" has no view yet: the draft waits for it, keyed by its id.
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.hand_off_browser_chat(HandoffTarget::Session("s-2".into()), window, cx)));
    vc.update(|_, cx| {
        let h = baaz.read(cx);
        assert_eq!(crate::layout::Layout::get(cx).mode, crate::layout::Mode::Browse, "the hand-off leaves the person on the page");
        assert_eq!(h.active.as_ref().expect("open").read(cx).draft_text(cx), "", "the open session gets nothing");
        let waiting: Vec<_> = h.browser.read(cx).agent.parcels.iter().map(|p| p.target.clone()).collect();
        assert_eq!(waiting, vec![Some("s-2".to_owned())], "the draft waits for its own session");
        // Its page went with it, to load again with the sessions' sign-ins
        //
        let browser = h.browser.read(cx);
        let moved = browser.tabs.active_of(&crate::browser::Owner::Session("s-2".into()), None).expect("the chat's tab is s-2's");
        assert!(!browser.pages.states.contains_key(&moved), "the page in Browse's sign-ins is dropped");
        assert_eq!(h.tab_signins(moved, cx), baaz_browser_core::signins::SignIns::Sessions);
    });
    let (title, action) = newest_toast(&baaz, vc);
    assert_eq!(title, "Continued in Refund page");
    let target = action.as_deref().and_then(crate::overlays::toast_open_target).map(str::to_owned);
    assert_eq!(target.as_deref(), Some("s-2"), "the toast's action is Open on the target");
    // Open: that session, in Sessions, its draft landed there.
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.open_parcel_target(target.clone().expect("open"), window, cx)));
    vc.run_until_parked();
    vc.update(|_, cx| {
        let h = baaz.read(cx);
        assert_eq!(crate::layout::Layout::get(cx).mode, crate::layout::Mode::Sessions, "Open switches to Sessions");
        assert_eq!(h.active_id(cx).as_deref(), Some("s-2"), "Open opens the target");
        let draft = h.active.as_ref().expect("open").read(cx).draft_text(cx);
        assert!(draft.starts_with("From my browser chat"), "the hand-off draft landed in its target, got {draft:?}");
        assert!(h.browser.read(cx).agent.parcels.is_empty(), "taken on landing");
    });
    restore_state(state);
}

#[gpui::test]
fn a_browse_screenshot_asks_which_session_and_goes_to_the_pick_only(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let state = hermetic_state("one-ask-shot");
    let vc = cx.add_empty_window();
    let baaz = browse_over_a_page(vc, &state.2);
    // "s-2" is parked: loaded, not on screen.
    let parked = vc.update(|window, cx| {
        baaz.update(cx, |h, cx| {
            let view = view_for(h, "s-2", &state.2, window, cx);
            h.registry.park("s-2".to_owned(), view.clone(), cx);
            view
        })
    });
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.attach_browser_screenshot(PNG.to_vec(), window, cx)));
    vc.update(|_, cx| {
        let h = baaz.read(cx);
        assert!(h.overlays.read(cx).stack.is_open(LayerKind::AttachPicker), "Browse shows no composer: the picker asks");
        assert!(h.active.as_ref().expect("open").read(cx).draft_content_empty(cx), "nothing lands before a pick");
    });
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.attach_picked(HandoffTarget::Session("s-2".into()), window, cx)));
    vc.run_until_parked();
    vc.update(|_, cx| {
        let h = baaz.read(cx);
        assert!(!h.overlays.read(cx).stack.is_open(LayerKind::AttachPicker), "the pick closes the picker");
        assert!(!parked.read(cx).draft_content_empty(cx), "the picked session has the screenshot");
        assert!(h.active.as_ref().expect("open").read(cx).draft_content_empty(cx), "the active session is untouched");
        assert_eq!(crate::layout::Layout::get(cx).mode, crate::layout::Mode::Browse, "the person stays on the page");
    });
    let (title, action) = newest_toast(&baaz, vc);
    assert_eq!(title, "Screenshot added to Refund page");
    assert_eq!(action.as_deref().and_then(crate::overlays::toast_open_target), Some("s-2"));
    restore_state(state);
}

#[gpui::test]
fn a_cancelled_pick_attaches_nothing_anywhere(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let state = hermetic_state("one-ask-cancel");
    let vc = cx.add_empty_window();
    let baaz = browse_over_a_page(vc, &state.2);
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.attach_browser_screenshot(PNG.to_vec(), window, cx)));
    let toasts = vc.update(|_, cx| baaz.read(cx).overlays.read(cx).toasts.len());
    // Escape (or a click on the scrim): the stack drops the entry.
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.pop_overlay_entry(cx)));
    vc.run_until_parked();
    // A pick after the cancel finds no parcel.
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.attach_picked(HandoffTarget::Session("s-1".into()), window, cx)));
    vc.update(|_, cx| {
        let h = baaz.read(cx);
        assert!(!h.overlays.read(cx).stack.is_open(LayerKind::AttachPicker), "the picker closed");
        assert!(h.active.as_ref().expect("open").read(cx).draft_content_empty(cx), "nothing attached");
        assert!(h.browser.read(cx).agent.parcels.is_empty(), "nothing waits");
        assert_eq!(h.overlays.read(cx).toasts.len(), toasts, "no toast");
    });
    restore_state(state);
}

#[gpui::test]
fn with_the_composer_on_screen_a_screenshot_attaches_without_a_picker(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let state = hermetic_state("one-ask-visible");
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    vc.update(|window, cx| {
        baaz.update(cx, |h, cx| {
            let view = view_for(h, "s-1", &state.2, window, cx);
            h.active = Some(view);
            h.set_mode(crate::layout::Mode::Sessions, window, cx);
        })
    });
    assert!(vc.update(|_, cx| baaz.read(cx).composer_on_screen(cx)), "Sessions with a session open shows its composer");
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.attach_browser_screenshot(PNG.to_vec(), window, cx)));
    vc.run_until_parked();
    vc.update(|_, cx| {
        let h = baaz.read(cx);
        assert!(!h.overlays.read(cx).stack.is_open(LayerKind::AttachPicker), "no picker");
        assert!(!h.active.as_ref().expect("open").read(cx).draft_content_empty(cx), "the visible composer has it");
    });
    restore_state(state);
}

/// A maximised pane hides the composer: pinned notes bring the chat
/// back; a screenshot, which may be one of several, keeps the pane and says
/// in a toast where it went, whose Open shows the chat.
#[gpui::test]
fn what_is_added_behind_a_maximised_pane_is_seen(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let state = hermetic_state("one-ask-maximised");
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    vc.update(|window, cx| {
        baaz.update(cx, |h, cx| {
            let view = view_for(h, "s-1", &state.2, window, cx);
            h.active = Some(view);
            h.set_mode(crate::layout::Mode::Sessions, window, cx);
            h.select_right(crate::layout::RightKind::Browser, cx);
            h.toggle_right_maximised(window, cx);
            assert!(h.right_fills(cx));
            h.attach_browser_screenshot(PNG.to_vec(), window, cx);
            assert!(h.right_fills(cx), "a screenshot keeps the pane");
            assert!(h.overlays.read(cx).toasts.iter().any(|t| t.title.as_ref() == "Screenshot added to the message"));
            h.open_parcel_target("s-1".into(), window, cx);
            assert!(!h.right_fills(cx), "the toast's Open shows the chat");
            h.toggle_right_maximised(window, cx);
            let notes = crate::browser::NotesParcel { annotations: Vec::new(), screenshot: None, url: "https://example.com/".into(), pins: Vec::new(), page_size: (1.0, 1.0), page: None };
            h.send_parcel(crate::browser::Parcel::Annotations(Box::new(notes)), window, cx);
            assert!(!h.right_fills(cx), "sent notes bring the chat back");
        })
    });
    restore_state(state);
}

/// A new session's parcel (a pick of "New session in <project>") lands in
/// the session that open makes — never whatever is open — and a `new`
/// refused by a switch already in flight drops it.
#[gpui::test]
fn a_new_sessions_parcel_is_keyed_to_its_session(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let state = hermetic_state("one-ask-new");
    let vc = cx.add_empty_window();
    let baaz = browse_over_a_page(vc, &state.2);
    let unrelated = vc.update(|_, cx| baaz.read(cx).active.clone().expect("open"));
    let project = vc.update(|_, cx| {
        baaz.update(cx, |h, cx| {
            let id = h.session_list.update(cx, |list, _| list.projects.add(&state.2).id.clone());
            h.session_list.update(cx, |list, _| list.projects.current = Some(id.clone()));
            h.current_project = Some(id.clone());
            id
        })
    });
    let went = vc.update(|window, cx| {
        baaz.update(cx, |h, cx| h.deliver_parcel(HandoffTarget::Project(project.clone()), crate::browser::Parcel::Text("about this page".into()), window, cx))
    });
    vc.run_until_parked();
    vc.update(|_, cx| {
        let h = baaz.read(cx);
        let active = h.active.clone().expect("the new session is open");
        let id = active.read(cx).rt(cx).session_id.clone();
        assert_ne!(id, "s-1", "a new session");
        assert_eq!(went.as_deref(), Some(id.as_str()), "the parcel says where it went");
        assert_eq!(active.read(cx).draft_text(cx), "about this page");
        assert!(h.browser.read(cx).agent.parcels.is_empty(), "taken on landing");
        assert_eq!(unrelated.read(cx).draft_text(cx), "", "the unrelated session keeps no draft");
    });
    let (title, action) = newest_toast(&baaz, vc);
    assert!(title.starts_with("Draft") || title.starts_with("Sent to a new session in"), "a landing toast, got {title:?}");
    assert!(action.as_deref().and_then(crate::overlays::toast_open_target).is_some(), "with Open");
    // A `new` refused by a switch already in flight drops it.
    vc.update(|_, cx| baaz.update(cx, |h, _| h.open_state.switch_pending = true));
    let went = vc.update(|window, cx| {
        baaz.update(cx, |h, cx| h.deliver_parcel(HandoffTarget::Project(project.clone()), crate::browser::Parcel::Text("a second".into()), window, cx))
    });
    vc.update(|_, cx| {
        let h = baaz.read(cx);
        assert_eq!(went, None, "it went nowhere");
        assert!(h.browser.read(cx).agent.parcels.is_empty(), "the refused open leaves nothing waiting");
        assert_eq!(h.active.clone().expect("open").read(cx).draft_text(cx), "about this page", "appended nowhere");
    });
    restore_state(state);
}

/// A parcel waits for its keyed session: an unrelated landing takes
/// nothing; only its own session's landing takes it, once.
#[gpui::test]
fn a_parcel_waits_for_its_keyed_session(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let state = hermetic_state("one-ask-waits");
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    let (view_a, view_b) = vc.update(|window, cx| {
        baaz.update(cx, |h, cx| (view_for(h, "s-1", &state.2, window, cx), view_for(h, "s-2", &state.2, window, cx)))
    });
    vc.update(|_, cx| {
        baaz.update(cx, |h, cx| {
            h.browser.update(cx, |browser, _| {
                browser.agent.parcels.push(crate::browser::PendingParcel { target: Some("s-2".into()), parcel: crate::browser::Parcel::Text("keyed".into()), announce: None })
            });
        })
    });
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.activate(view_a.clone(), false, window, cx)));
    vc.update(|_, cx| {
        assert_eq!(view_a.read(cx).draft_text(cx), "", "the unrelated landing takes nothing");
        assert_eq!(baaz.read(cx).browser.read(cx).agent.parcels.len(), 1, "it still waits");
    });
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.activate(view_b.clone(), false, window, cx)));
    vc.update(|_, cx| {
        assert_eq!(view_b.read(cx).draft_text(cx), "keyed");
        assert!(baaz.read(cx).browser.read(cx).agent.parcels.is_empty(), "taken once");
        assert_eq!(view_a.read(cx).draft_text(cx), "");
    });
    restore_state(state);
}

/// Owner 2026-11-29: one chat per tab, working where the person watches.
/// The card shows the chat of the tab in front and closes on a tab with no
/// chat; a tab the chat opens comes to the front among the person's tabs
/// and joins it; `browser_tabs list` shows its tabs; closing its last tab
/// ends it and closes the card.
#[gpui::test]
fn a_browser_chat_belongs_to_its_tabs_and_opens_new_ones_in_front(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let state = hermetic_state("chat-per-tab");
    let vc = cx.add_empty_window();
    let baaz = browse_over_a_page(vc, &state.2);
    let shown = |vc: &mut gpui::VisualTestContext| vc.update(|_, cx| baaz.read(cx).browser.read(cx).browse_centre_shown(cx).expect("a tab in front"));
    let card_chat = |vc: &mut gpui::VisualTestContext| vc.update(|_, cx| baaz.read(cx).browser_chat_id(cx));
    let tab_a = shown(vc);
    // The chat of tab A, as an ask there leaves it.
    vc.update(|window, cx| {
        baaz.update(cx, |h, cx| {
            // On the Assistant's provider, as a chat the ask started is.
            let provider = h.assistant_choice(cx).map(|choice| choice.provider.as_str().to_owned()).unwrap_or_else(|| "echo".to_owned());
            let host = crate::session::SessionHost {
                provider_id: provider,
                workspace: state.2.to_string_lossy().into_owned(),
                overlays: h.overlays.clone(),
                capture: crate::runtime::CaptureToken::default(),
                terminal_host: None,
            };
            let view = cx.new(|cx| SessionView::new("chat-a".to_owned(), host, window, cx));
            h.set_override("chat-a", |meta| { meta.hidden = true; meta.browser_chat = true; }, cx);
            h.set_browser_chat(view, cx);
            h.bind_chat_tab("chat-a", tab_a, true, cx);
            h.browser.update(cx, |b, cx| b.set_agent_card(CardUi::Card, cx));
        })
    });
    // A follow-up from the card names the page in front, as the first ask did.
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.card_intent(aui::browse::agent_window::CardIntent::Send("what does it say?".into()), window, cx)));
    vc.run_until_parked();
    // (The chat's pages it used record the page each message names.)
    let pages = vc.update(|_, cx| baaz.read(cx).browser.read(cx).agent.agent_window.browser_chat_pages.get("chat-a").cloned().unwrap_or_default());
    assert!(pages.iter().any(|(_, url)| url == "https://example.com/"), "the follow-up named the page to chat-a: {pages:?}");
    // A new tab of the person's has no chat: the card closes.
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.new_browse_sidebar_tab(window, cx)));
    let tab_b = shown(vc);
    assert_ne!(tab_b, tab_a);
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.follow_shown_tab_chat(cx)));
    assert_eq!(card(&baaz, vc), CardUi::Closed, "a tab with no chat closes the card");
    assert_eq!(card_chat(vc), None);
    // Back on A: its chat is the card's again.
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.select_browse_sidebar_tab(tab_a, window, cx)));
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.follow_shown_tab_chat(cx)));
    assert_eq!(card_chat(vc).as_deref(), Some("chat-a"));
    // Tab B gets its own (idle) chat; switching back and forth finds each
    // tab's chat again (seen live: an idle chat the card let go was dropped,
    // and its tab came back with no chat).
    vc.update(|window, cx| {
        baaz.update(cx, |h, cx| {
            let provider = h.assistant_choice(cx).map(|choice| choice.provider.as_str().to_owned()).unwrap_or_else(|| "echo".to_owned());
            let host = crate::session::SessionHost {
                provider_id: provider,
                workspace: state.2.to_string_lossy().into_owned(),
                overlays: h.overlays.clone(),
                capture: crate::runtime::CaptureToken::default(),
                terminal_host: None,
            };
            let view = cx.new(|cx| SessionView::new("chat-b".to_owned(), host, window, cx));
            h.set_override("chat-b", |meta| { meta.hidden = true; meta.browser_chat = true; }, cx);
            h.registry.park("chat-b".to_owned(), view, cx);
            h.bind_chat_tab("chat-b", tab_b, false, cx);
        })
    });
    for (tab, chat) in [(tab_b, "chat-b"), (tab_a, "chat-a"), (tab_b, "chat-b"), (tab_a, "chat-a")] {
        vc.update(|window, cx| baaz.update(cx, |h, cx| h.select_browse_sidebar_tab(tab, window, cx)));
        vc.update(|_, cx| baaz.update(cx, |h, cx| h.follow_shown_tab_chat(cx)));
        assert_eq!(card_chat(vc).as_deref(), Some(chat), "tab {tab:?} shows its own chat");
    }
    // The chat opens a tab: in front, the person's, the chat's.
    let tabs = |vc: &mut gpui::VisualTestContext, params: serde_json::Value| -> serde_json::Value {
        let (reply, answers) = std::sync::mpsc::channel();
        let call = crate::terminal::service::TabsCall { session: "chat-a".into(), params, id: serde_json::json!(1), reply };
        vc.update(|_, cx| baaz.update(cx, |h, cx| h.agent_tabs_call(call, cx)));
        vc.run_until_parked();
        serde_json::from_str(&answers.recv().expect("an answer")).expect("json")
    };
    let opened = tabs(vc, serde_json::json!({"op": "open", "url": "https://example.org/story"}));
    let tab_c = crate::browser::TabId(opened["result"]["tab"].as_u64().expect("a tab id"));
    assert_eq!(shown(vc), tab_c, "the chat's new tab is in front");
    vc.update(|_, cx| {
        let h = baaz.read(cx);
        assert_eq!(h.browser.read(cx).tabs.get(tab_c).map(|t| t.owner.clone()), Some(crate::browser::Owner::Person), "among the person's tabs");
        assert_eq!(h.chat_of_tab(tab_c, cx).as_deref(), Some("chat-a"), "it joins the chat");
        assert_eq!(h.browser.read(cx).agent.agent_tabs.get("chat-a"), Some(&tab_c), "and is its page");
    });
    let listed = tabs(vc, serde_json::json!({"op": "list"}));
    let ids: Vec<u64> = listed["result"]["tabs"].as_array().expect("tabs").iter().map(|t| t["tab"].as_u64().unwrap()).collect();
    assert_eq!(ids, vec![tab_a.0, tab_c.0], "{listed}");
    // Closing one tab keeps the chat; closing its last ends it.
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.close_tab(crate::browser::HOME_KEY, tab_a, window, cx)));
    assert_eq!(vc.update(|_, cx| baaz.read(cx).chat_of_tab(tab_c, cx)).as_deref(), Some("chat-a"));
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.browser.update(cx, |b, cx| b.set_agent_card(CardUi::Card, cx))));
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.close_tab(crate::browser::HOME_KEY, tab_c, window, cx)));
    vc.run_until_parked();
    assert_eq!(card(&baaz, vc), CardUi::Closed, "closing the chat's last tab closes its card");
    assert_eq!(card_chat(vc), None);
    let left: Vec<String> = vc.update(|_, cx| baaz.read(cx).browser.read(cx).agent.agent_window.tab_chats.values().cloned().collect());
    assert_eq!(left, vec!["chat-b".to_owned()], "chat A ended with its last tab; tab B keeps its own");
}

/// Plan 92 note: the site sheet (the shield) shows what the site may do,
/// kept from the person's answers — not only its connection — above its
/// link to the site's own page.
#[gpui::test]
fn the_site_sheet_reads_the_sites_kept_permissions(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let state = hermetic_state("site-sheet");
    let vc = cx.add_empty_window();
    let baaz = browse_over_a_page(vc, &state.2);
    let line = |vc: &mut gpui::VisualTestContext| vc.update(|_, cx| baaz.read(cx).site_sheet_permissions("https://example.com/", cx));
    assert_eq!(line(vc), None, "nothing kept yet");
    vc.update(|_, cx| {
        let data = baaz.read(cx).browser.read(cx).data.clone();
        data.update(cx, |data, cx| {
            data.set_site("https://example.com", "camera", Some("allow"), cx);
            data.set_site("https://example.com", "notifications", Some("block"), cx);
        });
    });
    assert_eq!(line(vc).as_deref(), Some("Camera allowed · Notifications blocked"));
    restore_state(state);
}

/// Plan 92 note: the new-tab page's "Pick up where you left off" lists a
/// session once — a continued chain is one session, under its head, as
/// the sidebar shows it.
#[gpui::test]
fn the_new_tab_page_lists_a_session_once(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let state = hermetic_state("pickup-once");
    let vc = cx.add_empty_window();
    let baaz = browse_over_a_page(vc, &state.2);
    vc.update(|_, cx| {
        baaz.update(cx, |h, cx| {
            // "s-0" was continued in "s-1": one chain, headed by "s-1".
            // Every row in the current project, where the page looks.
            let current = h.current_project_id();
            h.session_list.update(cx, |list, _| {
                list.sessions.push(chain_muse_entry("s-0", "Fix login", 1));
                for entry in &mut list.sessions {
                    entry.project = current.clone();
                }
            });
            h.set_override("s-0", |meta| meta.handoff_to = Some("s-1".to_owned()), cx);
        })
    });
    let rows = vc.update(|_, cx| baaz.read(cx).browse_pickup_full(cx));
    let chain: Vec<(String, String)> = rows
        .into_iter()
        .filter_map(|(row, target)| match target {
            crate::browser::PickupTarget::Session(id) if id == "s-0" || id == "s-1" => Some((row.title, id)),
            _ => None,
        })
        .collect();
    assert_eq!(chain.len(), 1, "one row for the chain: {chain:?}");
    assert_eq!(chain[0].1, "s-1", "it opens the chain's head, as the sidebar's row does");
    restore_state(state);
}

/// A-064: a pointer click on a row of "Add to which session?" delivers
/// what the picker holds, as Return does. The click used to reach the
/// scrim under the picker too, whose dismissal dropped the entry — and
/// the parcel in it — before the pick could take it.
#[gpui::test]
fn a_click_on_an_attach_picker_row_delivers_its_parcel(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let state = hermetic_state("attach-click");
    let mut args = crate::Args::test(&state.2);
    args.login = crate::LoginSample::SignedIn;
    let (baaz, vc) = cx.add_window_view(|window, cx| Harness::new(args, crate::runtime::CaptureToken::default(), window, cx));
    vc.update(|_, cx| {
        crate::layout::Layout::update(cx, |layout| layout.mode = crate::layout::Mode::Sessions);
        baaz.update(cx, |h, cx| {
            h.session_list.update(cx, |list, _| list.sessions.push(chain_muse_entry("s-2", "Refund page", 1)));
            let parcel = crate::browser::Parcel::Page { title: "Example".into(), url: "https://example.com/".into(), selection: None };
            h.open_attach_picker(parcel, cx);
        });
    });
    vc.run_until_parked();
    let card = vc.debug_bounds("attach-picker-card").expect("the picker draws in the window");
    // The first session row: under the query row (38) and the section's
    // heading (26), half a row (34) down; mid-card across.
    let row = card.origin + gpui::point(card.size.width / 2.0, gpui::px(38.0 + 26.0 + 17.0));
    vc.simulate_click(row, gpui::Modifiers::default());
    vc.run_until_parked();
    vc.update(|_, cx| {
        let h = baaz.read(cx);
        assert!(!h.overlays.read(cx).stack.is_open(LayerKind::AttachPicker), "the pick closes the picker");
        assert_eq!(h.browser.read(cx).agent.parcels.len(), 1, "the page waits for the session it was sent to");
    });
    let (title, action) = newest_toast(&baaz, vc);
    assert_eq!(title, "Page added to Refund page");
    assert_eq!(action.as_deref().and_then(crate::overlays::toast_open_target), Some("s-2"));
    restore_state(state);
}

/// Defect 3 (docs/92, A-063 re-check): on a tab with no chat while the
/// card still held another tab's chat, the first ⌘J opened the card and
/// the floats sync that followed closed it again (the shown tab has no
/// chat) — nothing showed; the second ⌘J worked. The card ⌘J opens stays.
#[gpui::test]
fn the_first_cmd_j_on_a_chatless_tab_keeps_its_card(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let state = hermetic_state("first-cmd-j");
    let vc = cx.add_empty_window();
    let baaz = browse_over_a_page(vc, &state.2);
    let tab_a = vc.update(|_, cx| baaz.read(cx).browser.read(cx).browse_centre_shown(cx).expect("a tab in front"));
    vc.update(|window, cx| {
        baaz.update(cx, |h, cx| {
            let provider = h.assistant_choice(cx).map(|choice| choice.provider.as_str().to_owned()).unwrap_or_else(|| "echo".to_owned());
            let host = crate::session::SessionHost {
                provider_id: provider,
                workspace: state.2.to_string_lossy().into_owned(),
                overlays: h.overlays.clone(),
                capture: crate::runtime::CaptureToken::default(),
                terminal_host: None,
            };
            let view = cx.new(|cx| SessionView::new("chat-a".to_owned(), host, window, cx));
            h.set_override("chat-a", |meta| { meta.hidden = true; meta.browser_chat = true; }, cx);
            h.set_browser_chat(view, cx);
            h.bind_chat_tab("chat-a", tab_a, true, cx);
            // ⌘E closed the card on tab A; the chat is still the card's.
            h.browser.update(cx, |b, cx| b.set_agent_card(CardUi::Closed, cx));
        })
    });
    // A new tab of the person's, before any floats sync ran.
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.new_browse_sidebar_tab(window, cx)));
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.toggle_agent_card(window, cx)));
    // The sync that follows every switch and every ⌘J.
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.follow_shown_tab_chat(cx)));
    vc.run_until_parked();
    assert_eq!(card(&baaz, vc), CardUi::Card, "the first ⌘J's card stays open");
    restore_state(state);
}
