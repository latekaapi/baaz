use crate::test_support::*;
use super::find_docs_dir;
use crate::layout::LayoutGlobal as _;
use crate::sidebar::SessionRow as _;
use super::Harness;
// `cx.new` is `AppContext`'s, and the trait has to be in scope for it.
use gpui::AppContext as _;
use std::path::PathBuf;

/// A root-context shortcut's precondition survives an overlay
/// closing. The palette opens and closes over the model, then one draw
/// lets the window's focus logic run (the root's settle, and focus lost
/// at the end of the draw,): the open palette renders through
/// a deferred layer, and drawing that layer across two test draws
/// trips gpui's stale-arena panic, so the test draws once, after the
/// close — which is also the state the assertion is about. Adjusted
/// from the report's sketch, which never drew the view and so could
/// hold no focus either way.
#[gpui::test]
fn a_root_shortcut_still_fires_after_an_overlay_closes(cx: &mut gpui::TestAppContext) {
    use crate::overlays::PaletteKind;
    use gpui::prelude::*;
    let state = hermetic_state("shortcut-repro");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.toggle_right(cx)));
    assert!(vc.update(|_, cx| crate::layout::Layout::get(cx).right_open));
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.open_palette(PaletteKind::Commands, cx)));
    vc.update(|_, cx| baaz.update(cx, |h, cx| {
        h.overlays.update(cx, |o, cx| o.close_palette(cx));
    }));
    vc.draw(
        gpui::point(gpui::px(0.), gpui::px(0.)),
        gpui::size(gpui::px(1440.), gpui::px(900.)),
        |_, _| baaz.clone().into_any_element(),
    );
    let focused = vc.update(|window, cx| window.focused(cx).is_some());
    assert!(focused, "nothing holds focus after the overlay closed, so every root-context binding is dead");
    restore_state(state);
}

/// The dock hint names the agent that owns the running tab — or
/// no agent when none does. A Codex bridge id (the pre-ack request id
/// the durable record never names) resolves through the bridge map;
/// a minted id resolves through the durable record; an unknown tab
/// goes neutral rather than wearing Muse's name. Remove either map
/// and its arm reads wrong here.
#[gpui::test]
fn dock_hint_names_the_tab_owner_or_no_agent(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("dock-hint");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    let root = state.2.clone();
    vc.update(|_, cx| {
        baaz.update(cx, |h, cx| {
            h.session_list.update(cx, |list, _| {
                // The durable record names a minted session …
                list.provider_sessions.insert(
                    "minted-1".to_owned(),
                    crate::provider_sessions::ProviderSessionRecord {
                        provider: "codex".to_owned(),
                        session_id: "minted-1".to_owned(),
                        workspace: None,
                        created_ms: 0,
                        updated_ms: 0,
                        turns: 0,
                        origin: None,
                    },
                );
            });
            // … while the bridge map names the pre-ack request id.
            h.register_terminal_session("cmd-open", root.clone(), "codex", cx);
            h.register_terminal_session("cc-bridge", root.clone(), "claude-code", cx);
            h.register_terminal_session("m-bridge", root, "muse", cx);
        });
    });
    vc.update(|_, cx| {
        let hint = |h: &Harness, origin: Option<&str>| {
            let provider = h.terminal_tab_provider(origin, cx);
            crate::terminal::TerminalDock::hint_name(provider)
        };
        let h = baaz.read(cx);
        assert_eq!(hint(h, Some("minted-1")), "Codex can type here");
        assert_eq!(hint(h, Some("cmd-open")), "Codex can type here");
        assert_eq!(hint(h, Some("cc-bridge")), "Claude Code can type here");
        assert_eq!(hint(h, Some("m-bridge")), "Muse can type here");
        assert_eq!(hint(h, None), "The agent can type here");
        assert_eq!(hint(h, Some("no-such-tab")), "The agent can type here");
    });
    restore_state(state);
}

/// Owner 2026-11-28: a Muse session's terminal tab, opened earlier by a
/// Codex session, said "Codex can type here". Tabs belong to the
/// project: the hint names the session on screen's agent, and the tab's
/// opener only when no session is open.
#[gpui::test]
fn dock_hint_names_the_session_on_screen_over_the_tab_opener(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("dock-hint-active");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    let root = state.2.clone();
    vc.update(|_, cx| {
        baaz.update(cx, |h, cx| {
            h.register_terminal_session("codex-opener", root.clone(), "codex", cx);
            h.register_terminal_session("muse-here", root, "muse", cx);
        })
    });
    let name = |vc: &mut gpui::VisualTestContext, active: Option<&str>| {
        vc.update(|_, cx| {
            baaz.update(cx, |h, cx| {
                h.terminal_dock.update(cx, |dock, _| {
                    dock.facts.origin = active.map(str::to_owned);
                    crate::terminal::TerminalDock::hint_name(dock.hint_provider(Some("codex-opener")))
                })
            })
        })
    };
    assert_eq!(name(vc, Some("muse-here")), "Muse can type here", "the session on screen's agent");
    assert_eq!(name(vc, None), "Codex can type here", "no session open: the tab's opener");
    restore_state(state);
}

/// Z7a2: open a local session view the way the scripted chrome does —
/// what the browser tests activate without a provider child.
fn open_test_session(
    vc: &mut gpui::VisualTestContext,
    baaz: &gpui::Entity<Harness>,
    workspace: &std::path::Path,
) {
    vc.update(|window, cx| {
        baaz.update(cx, |h, cx| {
            let host = crate::session::SessionHost {
                provider_id: "echo".to_owned(),
                workspace: workspace.to_string_lossy().into_owned(),
                overlays: h.overlays.clone(),
                capture: crate::runtime::CaptureToken::default(),
                terminal_host: None,
            };
            let view = cx.new(|cx| {
                crate::session::SessionView::new("s-1".to_owned(), host, window, cx)
            });
            h.active = Some(view);
        })
    });
}

/// Z7a2: draw the signed-in shell once, the way the focus tests do.
fn draw_shell(vc: &mut gpui::VisualTestContext, baaz: &gpui::Entity<Harness>) {
    use gpui::IntoElement as _;
    vc.draw(
        gpui::point(gpui::px(0.), gpui::px(0.)),
        gpui::size(gpui::px(1440.), gpui::px(900.)),
        |_, _| baaz.clone().into_any_element(),
    );
}

/// Z7a2: no webview exists until the pane shows Browser — neither boot
/// nor a session switch with no Browser state creates one.
#[gpui::test]
fn browser_webviews_wait_for_their_pane(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("browser-lazy");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let baaz = boot_signed_in(vc, &state.2);
    draw_shell(&mut *vc, &baaz);
    assert!(
        vc.update(|_, cx| baaz.read(cx).browser.read(cx).pages.states.is_empty()),
        "boot draws no webview"
    );
    // A session switch with no Browser state: the activate tail —
    // focus the composer, restore the (absent) pane state.
    open_test_session(&mut *vc, &baaz, &state.2);
    vc.update(|_, cx| {
        baaz.update(cx, |h, cx| {
            h.window_sync.focus_composer = true;
            h.restore_right_for_session("s-1", cx);
        })
    });
    draw_shell(&mut *vc, &baaz);
    assert!(
        vc.update(|_, cx| baaz.read(cx).browser.read(cx).pages.states.is_empty()),
        "a switch with no Browser state creates no webview"
    );
    restore_state(state);
}

/// Owner 9 Nov: a person's tab closed by hand (⌘W, ✕) must release its
/// page — the agent tools' registry kept it alive, so the closed page
/// never parked its native view and stayed on screen over the next tab.
#[gpui::test]
fn closing_a_tab_by_hand_releases_its_page(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("browser-close-release");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    let (id, weak) = vc.update(|window, cx| {
        baaz.update(cx, |h, cx| {
            // Load the saved tabs first, as the app does before any tab
            // exists: `close_tab` loads them on first use otherwise,
            // replacing the tab opened here.
            h.ensure_tabs_loaded(cx);
            let space = h.browser.read(cx).browse_space();
            let id = h.browser.update(cx, |bv, _| bv.tabs.open(space, crate::browser::tabs::Owner::Person, "about:blank", None));
            let page = h.ensure_tab_page("home", id, window, cx);
            (id, page.downgrade())
        })
    });
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.close_tab("home", id, window, cx)));
    draw_shell(&mut *vc, &baaz);
    assert!(weak.upgrade().is_none(), "the closed tab's page is still held, so its view stays on screen");
    restore_state(state);
}

/// Z7a2: a restore onto Browser creates the webview (lazy, on show)
/// without moving focus off the composer.
#[gpui::test]
fn restoring_browser_keeps_the_composers_focus(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("browser-restore-focus");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let baaz = boot_signed_in(vc, &state.2);
    open_test_session(&mut *vc, &baaz, &state.2);
    vc.update(|_, cx| {
        baaz.update(cx, |h, cx| {
            h.ensure_tabs_loaded(cx);
            h.browser.update(cx, |browser, _| {
                browser.tabs.open(None, crate::browser::Owner::Session("s-1".into()), "http://localhost:5173/", None);
            });
            h.set_override(
                "s-1",
                |meta| {
                    meta.right = Some(crate::sessions::RightState {
                        open: true,
                        kind: crate::layout::RightKind::Browser,
                        ..Default::default()
                    });
                },
                cx,
            );
            // What `activate` sets before the restore below.
            h.window_sync.focus_composer = true;
            h.restore_right_for_session("s-1", cx);
        })
    });
    draw_shell(&mut *vc, &baaz);
    let url_focus = vc.update(|_, cx| {
        baaz.read(cx)
            .browser.read(cx).session_page("s-1")
            .expect("restore onto Browser creates the webview")
            .read(cx)
            .focus_handle()
            .clone()
    });
    let composer_focus = vc.update(|_, cx| {
        baaz.read(cx)
            .active
            .clone()
            .expect("a session is open")
            .update(cx, |view, cx| view.composer_focus_handle(cx))
    });
    let focused = vc.update(|window, cx| window.focused(cx));
    assert_eq!(
        focused,
        Some(composer_focus),
        "a restored Browser pane leaves focus where activation put it"
    );
    assert_ne!(focused, Some(url_focus), "restore must not steal into the URL field");
    restore_state(state);
}

/// Z7a2: the person opening Browser on a blank page lands in the URL
/// field — the one focus move the pane is allowed.
#[gpui::test]
fn opening_browser_by_hand_focuses_the_url(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("browser-person-focus");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let baaz = boot_signed_in(vc, &state.2);
    open_test_session(&mut *vc, &baaz, &state.2);
    draw_shell(&mut *vc, &baaz);
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.show_right(crate::layout::RightKind::Browser, cx)));
    draw_shell(&mut *vc, &baaz);
    let url_focus = vc.update(|_, cx| {
        baaz.read(cx)
            .browser.read(cx).session_page("s-1")
            .expect("opening Browser creates the webview")
            .read(cx)
            .focus_handle()
            .clone()
    });
    let focused = vc.update(|window, cx| window.focused(cx));
    assert_eq!(
        focused,
        Some(url_focus),
        "the person's own open onto a blank page focuses the URL field"
    );
    restore_state(state);
}

/// `toggle_right` twice returns the pane to its start.
#[gpui::test]
fn toggling_the_right_pane_twice_returns_to_its_start(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("toggle");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    let start = vc.update(|_, cx| crate::layout::Layout::get(cx).right_open);
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.toggle_right(cx)));
    assert_eq!(
        vc.update(|_, cx| crate::layout::Layout::get(cx).right_open),
        !start,
        "one toggle flips the pane"
    );
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.toggle_right(cx)));
    assert_eq!(
        vc.update(|_, cx| crate::layout::Layout::get(cx).right_open),
        start,
        "two toggles return to the start"
    );
    restore_state(state);
}

/// While the Settings page stands open, pane/terminal toggles
/// and pane-kind commands are ignored with no state change — and write
/// nothing, neither `layout.json` state nor a per-session record.
#[gpui::test]
fn pane_toggles_while_settings_open_change_nothing(cx: &mut gpui::TestAppContext) {
    use crate::overlays::PaletteKind;
    let state = hermetic_state("settings-pane-guard");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    open_test_session(&mut *vc, &baaz, &state.2);
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.open_settings_page("general", cx)));
    assert!(vc.update(|_, cx| baaz.read(cx).settings_open(cx)));
    let (right_open, terminal_open, overrides) = vc.update(|_, cx| {
        let h = baaz.read(cx);
        (crate::layout::Layout::get(cx).right_open, crate::layout::Layout::get(cx).terminal_open, h.session_list.read(cx).overrides.clone())
    });
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.toggle_terminal(window, cx)));
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.toggle_right(cx)));
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.show_right(crate::layout::RightKind::Changes, cx)));
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.new_terminal(window, cx)));
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.open_terminal_tab(None, window, cx)));
    let refused = vc.update(|_, cx| baaz.update(cx, |h, cx| h.step_right("git", cx)));
    assert!(refused.is_err(), "the right step fails while Settings stands open");
    vc.update(|_, cx| {
        let h = baaz.read(cx);
        assert_eq!(crate::layout::Layout::get(cx).right_open, right_open, "toggle_right changed hidden state");
        assert_eq!(crate::layout::Layout::get(cx).terminal_open, terminal_open, "a dock command changed hidden state");
        assert!(h.session_list.read(cx).overrides == overrides, "a per-session pane record was written");
        assert!(h.settings_open(cx), "a guarded command closed Settings");
    });
    // The matching palette action is ignored the same way: it neither
    // acts nor exits the page.
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.open_palette(PaletteKind::Commands, cx)));
    vc.update(|window, cx| {
        baaz.update(cx, |h, cx| {
            use crate::overlays::Command;
            let rows = h.palette_rows(PaletteKind::Commands, cx);
            let id = rows
                .iter()
                .find(|(id, _, _)| {
                    Command::parse(id).is_some_and(|command| command.is_pane_or_terminal())
                })
                .map(|(id, _, _)| id.clone())
                .expect("the palette lists a pane/terminal command");
            h.run_palette_row_for_test(PaletteKind::Commands, id, window, cx);
        })
    });
    vc.update(|_, cx| {
        let h = baaz.read(cx);
        assert_eq!(crate::layout::Layout::get(cx).terminal_open, terminal_open, "the palette action flipped the dock");
        assert!(h.settings_open(cx), "the ignored palette action exited Settings");
    });
    restore_state(state);
}

/// The terminal dock is its own region entity. Picking a tab
/// on its strip lands on the dock's host, which notifies (the dock draws
/// it) — the root is never notified. (No frame is drawn here: the grid's first
/// layout resizes its pty, which redraws inside the test draw and trips
/// gpui's stale-arena panic; the root composes the dock uncached, so a
/// notified dock re-renders on the next frame.)
#[gpui::test]
fn a_tab_pick_lands_on_the_dock_without_notifying_the_root(cx: &mut gpui::TestAppContext) {
    use std::cell::Cell;
    use std::rc::Rc;
    let state = hermetic_state("dock-entity");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    // Two scripted tabs on the project (FakePty: no shell runs).
    for title in ["one", "two"] {
        let opened = vc.update(|window, cx| baaz.update(cx, |h, cx| h.step_terminal_dock(title, window, cx)));
        assert!(opened.is_ok(), "the scripted dock opens: {opened:?}");
    }
    let dock = vc.update(|_, cx| baaz.read(cx).terminal_dock.clone());
    let root = vc.update(|_, cx| baaz.read(cx).current_project(cx).map(|project| project.root.clone())).expect("the hermetic workspace is the project");
    let tabs = vc.update(|_, cx| dock.read(cx).host().read(cx).tabs_for(&root).iter().map(|tab| tab.id.clone()).collect::<Vec<_>>());
    assert_eq!(tabs.len(), 2, "two tabs on the project");
    let active = |vc: &mut gpui::VisualTestContext| vc.update(|_, cx| dock.read(cx).host().read(cx).active_for(&root).map(|tab| tab.id.clone()));
    assert_eq!(active(vc).as_deref(), Some(tabs[1].as_str()), "the last open is active");
    vc.run_until_parked();
    // The host owns the tabs and notifies for the pick;
    // the dock, which draws the host, redraws with it.
    let host = vc.update(|_, cx| dock.read(cx).host().clone());
    let (dock_notes, root_notes) = (Rc::new(Cell::new(0usize)), Rc::new(Cell::new(0usize)));
    let _watch = vc.update(|_, cx| {
        let (d, r) = (dock_notes.clone(), root_notes.clone());
        (cx.observe(&host, move |_, _| d.set(d.get() + 1)), cx.observe(&baaz, move |_, _| r.set(r.get() + 1)))
    });
    vc.update(|_, cx| dock.update(cx, |dock, cx| dock.activate_tab(0, cx)));
    vc.run_until_parked();
    assert_eq!(active(vc).as_deref(), Some(tabs[0].as_str()), "the pick landed on the host");
    assert!(dock_notes.get() > 0, "the pick notifies the host the dock draws");
    assert_eq!(root_notes.get(), 0, "the root is not notified for the dock's own state");
    restore_state(state);
}

/// a window over the hermetic workspace with one scripted
/// terminal tab (FakePty: no shell runs, so nothing below spawns one).
type TestState = (std::sync::MutexGuard<'static, ()>, Option<std::ffi::OsString>, PathBuf);

fn terminal_window<'a>(cx: &'a mut gpui::TestAppContext, name: &str) -> (TestState, &'a mut gpui::VisualTestContext, gpui::Entity<Harness>, PathBuf) {
    let state = hermetic_state(name);
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    let opened = vc.update(|window, cx| baaz.update(cx, |h, cx| h.step_terminal_dock("zsh", window, cx)));
    assert!(opened.is_ok(), "the scripted tab opens: {opened:?}");
    let root = vc.update(|_, cx| baaz.read(cx).current_project(cx).map(|project| project.root.clone())).expect("the hermetic workspace is the project");
    (state, vc, baaz, root)
}

fn tab_ids(vc: &mut gpui::VisualTestContext, baaz: &gpui::Entity<Harness>, root: &std::path::Path) -> Vec<String> {
    vc.update(|_, cx| baaz.read(cx).terminal_host(cx).read(cx).tabs_for(root).iter().map(|tab| tab.id.clone()).collect())
}

/// ⌃` follows the terminal's place — the dock flips at the
/// bottom; in the pane the pane opens on the terminal, and closes when
/// the terminal is its top view.
#[gpui::test]
fn the_terminal_toggle_follows_its_place(cx: &mut gpui::TestAppContext) {
    let (state, vc, baaz, root) = terminal_window(cx, "terminal-toggle-place");
    let layout = |vc: &mut gpui::VisualTestContext| vc.update(|_, cx| crate::layout::Layout::get(cx).clone());
    assert!(layout(vc).dock_open(), "the scripted tab shows in the dock");
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.toggle_terminal(window, cx)));
    assert!(!layout(vc).terminal_shown(), "⌃` shuts the dock");
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.toggle_terminal(window, cx)));
    assert!(layout(vc).dock_open(), "and opens it");
    // In the pane.
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.move_terminal(crate::layout::TerminalPlace::Pane, window, cx)));
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.toggle_terminal(window, cx)));
    let now = layout(vc);
    assert!(!now.right_open && !now.terminal_shown() && !now.dock_open(), "⌃` closes the pane the terminal tops");
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.toggle_terminal(window, cx)));
    let now = layout(vc);
    assert!(now.right_open && crate::layout::right_kind(&now) == crate::layout::RightKind::Terminal, "and opens it on the terminal");
    assert!(!now.dock_open(), "never in two places");
    assert_eq!(tab_ids(vc, &baaz, &root).len(), 1, "no toggle opened another tab");
    restore_state(state);
}

///  the dock's × leaves its tab alive and its focus handle
/// with it; the keyboard goes to the root, or every shortcut is dead.
#[gpui::test]
fn closing_the_dock_gives_the_keyboard_back(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("dock-close-focus");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    cx.update(crate::app::bind_keys);
    let args = crate::Args::test(&state.2);
    let (baaz, vc) = cx.add_window_view(|window, cx| Harness::new(args, crate::runtime::CaptureToken::default(), window, cx));
    vc.run_until_parked();
    let opened = vc.update(|window, cx| baaz.update(cx, |h, cx| h.step_terminal_dock("zsh", window, cx)));
    assert!(opened.is_ok(), "the scripted tab opens: {opened:?}");
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.with_terminal_dock(cx, |dock, cx| dock.opened(window, cx))));
    vc.run_until_parked();
    let on_root = |vc: &mut gpui::VisualTestContext| vc.update(|window, cx| baaz.read(cx).window_sync.focus_root.contains_focused(window, cx));
    assert!(on_root(vc), "the terminal holds the keyboard, under the root");
    vc.update(|_, cx| crate::layout::Layout::update(cx, |layout| layout.terminal_open = false));
    for _ in 0..4 {
        vc.run_until_parked();
        std::thread::sleep(std::time::Duration::from_millis(250));
        vc.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
            window.simulate_next_frame(cx);
        });
    }
    assert!(on_root(vc), "nothing drawn holds the keyboard after the dock closed");
    restore_state(state);
}

/// moving the terminal — through the header control's own
/// event — keeps the same tab and pty, and one place at a time.
#[gpui::test]
fn moving_the_terminal_keeps_its_tab(cx: &mut gpui::TestAppContext) {
    let (state, vc, baaz, root) = terminal_window(cx, "terminal-move");
    let before = tab_ids(vc, &baaz, &root);
    assert_eq!(before.len(), 1);
    let session = |vc: &mut gpui::VisualTestContext| {
        vc.update(|_, cx| baaz.read(cx).terminal_host(cx).read(cx).tabs_for(&root).first().map(|tab| tab.session.entity_id()))
    };
    let pty = session(vc);
    let dock = vc.update(|_, cx| baaz.read(cx).terminal_dock.clone());
    // The dock header's "Move terminal to the right pane".
    vc.update(|_, cx| dock.update(cx, |_, cx| cx.emit(crate::terminal::TerminalDockEvent::Move(crate::layout::TerminalPlace::Pane))));
    vc.run_until_parked();
    let now = vc.update(|_, cx| crate::layout::Layout::get(cx).clone());
    assert_eq!(now.terminal_place, crate::layout::TerminalPlace::Pane);
    assert!(now.terminal_in_pane() && !now.dock_open(), "the pane shows it and the dock closed");
    assert_eq!(tab_ids(vc, &baaz, &root), before, "the same tab, no new one");
    assert_eq!(session(vc), pty, "the same pty, not restarted");
    // The pane's "Dock terminal at the bottom".
    vc.update(|_, cx| dock.update(cx, |_, cx| cx.emit(crate::terminal::TerminalDockEvent::Move(crate::layout::TerminalPlace::Bottom))));
    vc.run_until_parked();
    let now = vc.update(|_, cx| crate::layout::Layout::get(cx).clone());
    assert!(now.dock_open() && !now.terminal_in_pane(), "back in the dock, gone from the pane");
    assert_ne!(crate::layout::right_kind(&now), crate::layout::RightKind::Terminal, "the pane's terminal view went back");
    assert_eq!(tab_ids(vc, &baaz, &root), before);
    assert_eq!(session(vc), pty);
    // (No frame is drawn: the grid's first layout resizes its pty, which
    // trips gpui's stale-arena panic in a test draw — see the tab-pick
    // test above. The captures draw both places.)
    restore_state(state);
}

/// the top view taking the lower pane's kind closes the
/// lower pane, on the session's record too; the Page never sits below.
#[gpui::test]
fn the_top_taking_the_lower_kind_closes_it(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("right-lower-close");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    open_test_session(&mut *vc, &baaz, &state.2);
    use crate::layout::RightKind;
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.select_right(RightKind::Changes, cx)));
    let set = vc.update(|window, cx| baaz.update(cx, |h, cx| h.set_right_lower(Some(RightKind::Files), window, cx)));
    assert_eq!(set, Ok(()));
    let refused = vc.update(|window, cx| baaz.update(cx, |h, cx| h.set_right_lower(Some(RightKind::Browser), window, cx)));
    assert!(refused.is_err(), "the Page is top-only");
    let stored = |vc: &mut gpui::VisualTestContext| {
        vc.update(|_, cx| baaz.read(cx).session_list.read(cx).overrides.get("s-1").and_then(|meta| meta.right.clone()).map(|right| right.lower))
    };
    assert_eq!(stored(vc), Some(Some(RightKind::Files)), "the session's record holds the lower pane");
    assert_eq!(vc.update(|_, cx| crate::layout::Layout::get(cx).shown_lower()), Some(RightKind::Files));
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.select_right(RightKind::Files, cx)));
    assert_eq!(vc.update(|_, cx| crate::layout::Layout::get(cx).right_lower), None, "the top took Files: the lower pane closed");
    assert_eq!(stored(vc), Some(None), "and the record says so");
    restore_state(state);
}

/// the lower pane and its divider are per session — a
/// switch restores each session's own, and a session that stored none
/// shows none.
#[gpui::test]
fn the_lower_pane_restores_per_session(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("right-lower-restore");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    open_test_session(&mut *vc, &baaz, &state.2);
    use crate::layout::RightKind;
    vc.update(|window, cx| {
        baaz.update(cx, |h, cx| {
            h.select_right(RightKind::Changes, cx);
            h.set_right_lower(Some(RightKind::Tasks), window, cx).expect("Tasks sits below");
            h.set_right_split(0.9, cx);
            h.set_override(
                "s-2",
                |meta| meta.right = Some(crate::sessions::RightState { open: true, kind: RightKind::Files, ..Default::default() }),
                cx,
            );
        })
    });
    assert_eq!(vc.update(|_, cx| crate::layout::Layout::get(cx).split()), crate::layout::SPLIT_MAX, "the divider is held to its range");
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.restore_right_for_session("s-2", cx)));
    let other = vc.update(|_, cx| crate::layout::Layout::get(cx).clone());
    assert_eq!((crate::layout::right_kind(&other), other.right_lower, other.right_split), (RightKind::Files, None, None), "s-2 stored no lower pane");
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.restore_right_for_session("s-1", cx)));
    let back = vc.update(|_, cx| crate::layout::Layout::get(cx).clone());
    assert_eq!((crate::layout::right_kind(&back), back.shown_lower(), back.split()), (RightKind::Changes, Some(RightKind::Tasks), crate::layout::SPLIT_MAX));
    restore_state(state);
}

/// The Skills page is its own region entity. Its own keys —
/// Esc peeling the Add menu, Enter moving into the detail — land on the
/// page and notify the page alone; the root is never notified, and the
/// page still stands open (the root reads it each frame). Fixture
/// catalog only: no `muse skills` call runs.
#[gpui::test]
fn the_skills_page_peels_its_menu_without_notifying_the_root(cx: &mut gpui::TestAppContext) {
    use std::cell::Cell;
    use std::rc::Rc;
    let state = hermetic_state("skills-entity");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    let opened = vc.update(|window, cx| baaz.update(cx, |h, cx| h.step_skills("add-menu", window, cx)));
    assert!(opened.is_ok(), "the fixture page opens: {opened:?}");
    vc.run_until_parked();
    let page = vc.update(|_, cx| baaz.read(cx).skills_page.clone());
    assert!(vc.update(|_, cx| page.read(cx).add_menu_open(cx)), "the fixture opens the Add menu");
    let (page_notes, root_notes) = (Rc::new(Cell::new(0usize)), Rc::new(Cell::new(0usize)));
    let _watch = vc.update(|_, cx| {
        let (p, r) = (page_notes.clone(), root_notes.clone());
        (cx.observe(&page, move |_, _| p.set(p.get() + 1)), cx.observe(&baaz, move |_, _| r.set(r.get() + 1)))
    });
    vc.update(|_, cx| page.update(cx, |page, cx| page.close_skills(cx)));
    vc.update(|_, cx| page.update(cx, |page, cx| page.skills_focus_detail(cx)));
    vc.run_until_parked();
    vc.update(|_, cx| {
        let shown = page.read(cx);
        assert!(!shown.add_menu_open(cx), "Esc peeled the menu");
        assert!(shown.detail_focused, "Enter moved into the detail");
        assert!(baaz.read(cx).skills_open(cx), "the page itself stays open");
        assert!(crate::region::Region::covers_page(shown, cx), "an open page covers Browse's page");
    });
    assert!(page_notes.get() > 0, "the page is notified");
    assert_eq!(root_notes.get(), 0, "the root is not notified for the page's own state");
    restore_state(state);
}

/// The Settings page is its own region entity. Its own state
/// — a Shortcuts row armed then disarmed by Escape, a provider card's
/// Details, the move row's path list, the "New sessions" menu — lands
/// on the page and notifies the page alone; the root is never notified,
/// and the page still stands open (the root reads it each frame).
#[gpui::test]
fn the_settings_page_records_a_shortcut_without_notifying_the_root(cx: &mut gpui::TestAppContext) {
    use std::cell::Cell;
    use std::rc::Rc;
    let state = hermetic_state("settings-entity");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    let opened = vc.update(|_, cx| baaz.update(cx, |h, cx| h.step_settings("shortcuts", cx)));
    assert!(opened.is_ok(), "the page opens: {opened:?}");
    vc.run_until_parked();
    let page = vc.update(|_, cx| baaz.read(cx).settings_page.clone());
    let (page_notes, root_notes) = (Rc::new(Cell::new(0usize)), Rc::new(Cell::new(0usize)));
    let _watch = vc.update(|_, cx| {
        let (p, r) = (page_notes.clone(), root_notes.clone());
        (cx.observe(&page, move |_, _| p.set(p.get() + 1)), cx.observe(&baaz, move |_, _| r.set(r.get() + 1)))
    });
    let id = gpui::SharedString::from(crate::settings::shortcut_row_id("NewSession", Some("AuiRoot")));
    vc.update(|_, cx| page.update(cx, |page, cx| page.handle_shortcut(&id, &aui::overlay::ShortcutEdit::Record, cx)));
    assert_eq!(vc.update(|_, cx| page.read(cx).recording.clone()), Some(id.to_string()), "Record arms the row");
    // Escape's first layer is the page's own: it disarms the row.
    let escaped = vc.update(|_, cx| baaz.update(cx, |h, cx| h.settings_escape(cx)));
    assert!(escaped, "Escape went to the open page");
    vc.update(|_, cx| page.update(cx, |page, cx| page.open_details(crate::providers::ProviderId::Codex, cx)));
    vc.update(|_, cx| page.update(cx, |page, cx| page.open_default_menu(cx)));
    vc.run_until_parked();
    vc.update(|_, cx| {
        let shown = page.read(cx);
        assert!(shown.recording.is_none(), "Escape disarmed the row");
        assert!(shown.details_open.contains(&crate::providers::ProviderId::Codex), "Details opened on the page");
        assert!(shown.default_menu_open(cx), "the picker's menu opened on the page");
        assert!(baaz.read(cx).settings_open(cx), "the page itself stays open");
        assert!(crate::region::Region::covers_page(shown, cx), "an open page covers Browse's page");
        assert_eq!(crate::region::Region::title(shown, cx).as_ref(), "Shortcuts");
    });
    assert!(page_notes.get() > 0, "the page is notified");
    assert_eq!(root_notes.get(), 0, "the root is not notified for the page's own state");
    restore_state(state);
}

/// A page the test drives from outside, the way a link moves a real
/// one: what it reports is pushed into `events` and drained by the
/// page's own poll. Nothing in Baaz asks it to navigate.
struct LinkPage {
    events: std::rc::Rc<std::cell::RefCell<Vec<aui_webview::WebEvent>>>,
}

impl aui_webview::WebBackend for LinkPage {
    fn navigate(&mut self, _url: &str) {}
    fn back(&mut self) {}
    fn forward(&mut self) {}
    fn reload(&mut self) {}
    fn eval(&mut self, _js: &str) {}
    fn set_annotate(&mut self, _on: bool) {}
    fn poll_events(&mut self) -> Vec<aui_webview::WebEvent> {
        std::mem::take(&mut *self.events.borrow_mut())
    }
}

#[test]
fn annotator_bridge_accepts_hits_only_in_annotate_mode() {
    use aui_webview::WebEvent;
    let events = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let mut page = crate::browser::annotation_bridge(Box::new(LinkPage { events: events.clone() }));
    let hit = || WebEvent::Annotation(aui::workbench::Annotation::new(1, "p", "").pending(true));
    events.borrow_mut().push(hit());
    assert!(page.poll_events().is_empty(), "a pin arrived while Annotate was off");
    events.borrow_mut().extend([hit(), WebEvent::GotFocus]);
    page.set_annotate(true);
    assert!(matches!(page.poll_events().as_slice(), [WebEvent::GotFocus]), "enabling Annotate must not admit an earlier hit");
    events.borrow_mut().push(hit());
    assert!(matches!(page.poll_events().as_slice(), [WebEvent::Annotation(_)]));
    events.borrow_mut().push(hit());
    page.set_annotate(false);
    assert!(matches!(page.poll_events().as_slice(), [WebEvent::Annotation(_)]), "a queued user pin survives leaving Annotate");
    events.borrow_mut().push(hit());
    assert!(page.poll_events().is_empty());
}

/// A scripted page the test keeps a handle on: every call reaches the
/// shared fake, so the test can move it (a `pushState`) and read what
/// Baaz asked of it (zoom, permission answers).
pub(crate) struct SharedPage(pub(crate) std::rc::Rc<std::cell::RefCell<aui_webview::FakeWebBackend>>);

impl aui_webview::WebBackend for SharedPage {
    fn navigate(&mut self, url: &str) {
        self.0.borrow_mut().navigate(url);
    }
    fn back(&mut self) {
        self.0.borrow_mut().back();
    }
    fn forward(&mut self) {
        self.0.borrow_mut().forward();
    }
    fn reload(&mut self) {
        self.0.borrow_mut().reload();
    }
    fn eval(&mut self, js: &str) {
        self.0.borrow_mut().eval(js);
    }
    fn set_annotate(&mut self, on: bool) {
        self.0.borrow_mut().set_annotate(on);
    }
    fn poll_events(&mut self) -> Vec<aui_webview::WebEvent> {
        self.0.borrow_mut().poll_events()
    }
    fn can_go_back(&self) -> bool {
        self.0.borrow().can_go_back()
    }
    fn can_go_forward(&self) -> bool {
        self.0.borrow().can_go_forward()
    }
    fn set_zoom(&mut self, percent: u16) {
        self.0.borrow_mut().set_zoom(percent);
    }
    fn supports(&self, feature: aui_webview::BackendFeature) -> bool {
        self.0.borrow().supports(feature)
    }
    fn answer_permission(&mut self, id: u64, decision: aui_webview::PermissionDecision) {
        self.0.borrow_mut().answer_permission(id, decision);
    }
    fn take_open_requests(&mut self) -> Vec<(String, bool)> {
        self.0.borrow_mut().take_open_requests()
    }
}

/// A Browse tab on a [`SharedPage`] at `url`: the harness, the test
/// window, the tab and the fake behind its page.
pub(crate) fn browse_tab_on_shared_page(
    vc: &mut gpui::VisualTestContext,
    state_dir: &std::path::Path,
    url: &str,
) -> (gpui::Entity<Harness>, crate::browser::TabId, std::rc::Rc<std::cell::RefCell<aui_webview::FakeWebBackend>>) {
    let baaz = boot_harness(vc, state_dir);
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.set_mode(crate::layout::Mode::Browse, window, cx)));
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.step_tab_new(url, window, cx))).expect("the tab opens");
    vc.run_until_parked();
    let browser = vc.update(|_, cx| baaz.read(cx).browser.clone());
    let id = vc.update(|_, cx| browser.read(cx).browse_centre_shown(cx).expect("the new tab is the centre's"));
    let fake = std::rc::Rc::new(std::cell::RefCell::new(aui_webview::FakeWebBackend::new()));
    aui_webview::WebBackend::navigate(&mut *fake.borrow_mut(), url);
    vc.update(|_, cx| {
        let page = cx.new(|cx| aui_webview::WebviewState::new(Box::new(SharedPage(fake.clone())), cx));
        browser.update(cx, |browser, cx| browser.adopt_page(id, page, cx));
    });
    vc.run_until_parked();
    (baaz, id, fake)
}

/// Back and Forward are the engine's. A page that moved
/// itself (`pushState`: Baaz never navigated there) is one step back,
/// and Forward is offered because the engine says so — the URL replay
/// this replaced navigated afresh and lost the forward entry.
#[gpui::test]
fn back_and_forward_step_the_engines_own_history(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("browse-engine-history");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let (baaz, id, fake) = browse_tab_on_shared_page(vc, &state.2, "https://a.example/");
    fake.borrow_mut().script_push_state("https://a.example/#step-2");
    vc.executor().advance_clock(std::time::Duration::from_millis(200));
    vc.run_until_parked();
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.browse_go_back(cx)));
    vc.executor().advance_clock(std::time::Duration::from_millis(200));
    vc.run_until_parked();
    vc.update(|_, cx| {
        let h = baaz.read(cx);
        let page = h.browse_centre_state(cx).expect("the tab's page");
        assert_eq!(page.read(cx).url().as_ref(), "https://a.example/", "back is the page's own entry");
        assert!(page.read(cx).can_go_forward(), "forward comes from the engine");
        assert_eq!(h.browser.read(cx).tabs.get(id).map(|t| t.url.clone()).as_deref(), Some("https://a.example/"), "the tab follows its page");
    });
    assert_eq!(fake.borrow().url().as_ref(), "https://a.example/");
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.browse_go_forward(cx)));
    vc.executor().advance_clock(std::time::Duration::from_millis(200));
    vc.run_until_parked();
    assert_eq!(fake.borrow().url().as_ref(), "https://a.example/#step-2", "forward walked the engine's entry");
    restore_state(state);
}

/// "Always allow" keeps the answer for the site and kind,
/// so the next ask of that kind there answers itself with no strip;
/// "Always block" keeps a no the same way; a kind never answered still
/// asks. (The run-only "while visiting" grant this replaced asked again
/// every launch.)
#[gpui::test]
fn always_answers_are_kept_and_answer_the_next_ask(cx: &mut gpui::TestAppContext) {
    use aui_webview::{PermissionDecision, PermissionKind};
    let state = hermetic_state("browse-site-permissions");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let (baaz, _id, fake) = browse_tab_on_shared_page(vc, &state.2, "https://cam.example/call");
    // The test window draws no frame, so the page counts as hidden and
    // its asks notify nobody: run the reconcile a shown page's change
    // would run.
    let browser = vc.update(|_, cx| baaz.read(cx).browser.clone());
    let settle = |vc: &mut gpui::VisualTestContext| {
        vc.executor().advance_clock(std::time::Duration::from_millis(200));
        vc.run_until_parked();
        vc.update(|_, cx| browser.update(cx, |browser, cx| browser.reconcile_pages(cx)));
        vc.run_until_parked();
    };
    fake.borrow_mut().script_permission(1, "https://cam.example", vec![PermissionKind::Camera]);
    fake.borrow_mut().script_permission(2, "https://cam.example", vec![PermissionKind::Microphone]);
    settle(vc);
    assert!(fake.borrow().answers().is_empty(), "a first ask waits for the person");
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.browser.update(cx, |browser, cx| browser.answer_shown_permission(1, crate::browser::PermissionAnswer::AlwaysAllow, cx))));
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.browser.update(cx, |browser, cx| browser.answer_shown_permission(2, crate::browser::PermissionAnswer::AlwaysBlock, cx))));
    settle(vc);
    vc.update(|_, cx| {
        let sites = baaz.read(cx).browser.read(cx).data.read(cx).sites().clone();
        assert_eq!(sites.answer("https://cam.example", "camera"), Some(baaz_browser_core::sites::Answer::Allow));
        assert_eq!(sites.answer("https://cam.example", "microphone"), Some(baaz_browser_core::sites::Answer::Block));
    });
    // The site asks again: answered from what was kept, no strip.
    fake.borrow_mut().script_permission(3, "https://cam.example", vec![PermissionKind::Camera]);
    fake.borrow_mut().script_permission(4, "https://cam.example", vec![PermissionKind::Camera, PermissionKind::Microphone]);
    fake.borrow_mut().script_permission(5, "https://cam.example", vec![PermissionKind::Geolocation]);
    settle(vc);
    let answers = fake.borrow().answers().to_vec();
    assert!(answers.contains(&(3, PermissionDecision::Allow)), "the kept allow answered: {answers:?}");
    assert!(answers.contains(&(4, PermissionDecision::Deny)), "one kept block blocks the ask: {answers:?}");
    assert!(!answers.iter().any(|(id, _)| *id == 5), "a kind never answered still asks: {answers:?}");
    restore_state(state);
}

#[gpui::test]
fn browse_grant_leaves_an_agent_pages_ask_pending(cx: &mut gpui::TestAppContext) {
    use aui_webview::PermissionKind;
    let state = hermetic_state("agent-site-permissions");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let (baaz, id, fake) = browse_tab_on_shared_page(vc, &state.2, "https://cam.example/call");
    let browser = vc.update(|_, cx| baaz.read(cx).browser.clone());
    vc.update(|_, cx| browser.update(cx, |browser, cx| {
        browser.data.update(cx, |data, cx| data.set_site("https://cam.example", "camera", Some("allow"), cx));
        browser.tabs.move_to(id, crate::browser::tabs::Owner::Session("agent".into()), None);
    }));
    fake.borrow_mut().script_permission(7, "https://cam.example", vec![PermissionKind::Camera]);
    vc.executor().advance_clock(std::time::Duration::from_millis(200));
    vc.run_until_parked();
    vc.update(|_, cx| browser.update(cx, |browser, cx| {
        browser.reconcile_pages(cx);
        assert!(browser.pages.states[&id].read(cx).permissions().iter().any(|ask| ask.id == 7));
    }));
    assert!(fake.borrow().answers().is_empty());
    restore_state(state);
}

/// N-01: Clear History the file refuses says so in a warning toast, never
/// "History cleared", and the count comes back: the pages are still there.
#[gpui::test]
fn a_refused_clear_history_says_so_and_keeps_the_pages(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("clear-history-refused");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    let browser = vc.update(|_, cx| baaz.read(cx).browser.clone());
    let data = vc.update(|_, cx| cx.new(crate::browser::data::BrowserData::refusing));
    vc.update(|_, cx| browser.update(cx, |browser, _| browser.data = data.clone()));
    vc.run_until_parked();
    assert_eq!(vc.update(|_, cx| data.read(cx).history_len()), 1, "the store holds one page");

    vc.update(|_, cx| baaz.update(cx, |baaz, cx| baaz.clear_history_now(cx)));
    vc.run_until_parked();

    let toasts: Vec<(String, aui::feedback::ToastKind)> = vc.update(|_, cx| {
        baaz.read(cx).overlays.read(cx).toasts.iter().map(|t| (t.title.to_string(), t.kind)).collect()
    });
    assert!(
        toasts.iter().any(|(title, kind)| title == "History not cleared" && *kind == aui::feedback::ToastKind::Warn),
        "the refusal is said: {toasts:?}"
    );
    assert!(!toasts.iter().any(|(title, _)| title == "History cleared"), "never claims it cleared: {toasts:?}");
    assert_eq!(vc.update(|_, cx| data.read(cx).history_len()), 1, "the count comes back: the page is still there");
    restore_state(state);
}

/// zoom is kept per site. The shown page's zoom steps and
/// is stored for its site; another site's page opens at 100 %, and
/// coming back to the site puts its zoom back.
#[gpui::test]
fn zoom_is_kept_per_site_and_set_on_arrival(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("browse-site-zoom");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let (baaz, _id, fake) = browse_tab_on_shared_page(vc, &state.2, "https://a.example/one");
    // The test window draws no frame, so the page counts as hidden and
    // its asks notify nobody: run the reconcile a shown page's change
    // would run.
    let browser = vc.update(|_, cx| baaz.read(cx).browser.clone());
    let settle = |vc: &mut gpui::VisualTestContext| {
        vc.executor().advance_clock(std::time::Duration::from_millis(200));
        vc.run_until_parked();
        vc.update(|_, cx| browser.update(cx, |browser, cx| browser.reconcile_pages(cx)));
        vc.run_until_parked();
    };
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.zoom_shown_page(1, cx)));
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.zoom_shown_page(1, cx)));
    settle(vc);
    assert_eq!(fake.borrow().zoom_calls().last(), Some(&125));
    vc.update(|_, cx| {
        let h = baaz.read(cx);
        assert_eq!(h.browser.read(cx).data.read(cx).sites().zoom("https://a.example"), Some(125), "kept for the site");
        assert_eq!(h.shown_page_zoom(cx), Some(125), "the page menu's Zoom row reads it");
    });
    vc.update(|_, cx| baaz.update(cx, |h, cx| {
        if let Some(page) = h.browse_centre_state(cx) {
            page.update(cx, |page, _| page.navigate("https://b.example/"));
        }
    }));
    settle(vc);
    assert_eq!(fake.borrow().zoom_calls().last(), Some(&100), "another site opens at 100 %");
    vc.update(|_, cx| baaz.update(cx, |h, cx| {
        if let Some(page) = h.browse_centre_state(cx) {
            page.update(cx, |page, _| page.navigate("https://a.example/two"));
        }
    }));
    settle(vc);
    assert_eq!(fake.borrow().zoom_calls().last(), Some(&125), "the site's zoom comes back with it");
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.zoom_shown_page(0, cx)));
    settle(vc);
    vc.update(|_, cx| assert_eq!(baaz.read(cx).browser.read(cx).data.read(cx).sites().zoom("https://a.example"), None, "100 % keeps nothing"));
    restore_state(state);
}

/// the agent cursor sits where the session's page tool
/// last acted on the page shown — in the page's coordinates at its zoom
/// — named by the session, and goes when the person takes the wheel.
#[cfg(feature = "probe")]
#[gpui::test]
fn the_agent_cursor_follows_the_tools_last_point(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("browse-agent-cursor");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let (baaz, _id, fake) = browse_tab_on_shared_page(vc, &state.2, "https://shop.example/checkout");
    assert!(vc.update(|_, cx| baaz.read(cx).agent_cursor_spot(cx)).is_none(), "nobody acts: no cursor");
    fake.borrow_mut().script_zoom(125);
    vc.executor().advance_clock(std::time::Duration::from_millis(200));
    vc.run_until_parked();
    vc.update(|_, cx| {
        let page = baaz.read(cx).browse_centre_state(cx).expect("the tab's page");
        baaz.read(cx).terminal_service.page_tools.script_driving("cursor-session", &page, "clicking “Next”", (100.0, 40.0));
    });
    let spot = vc.update(|_, cx| baaz.read(cx).agent_cursor_spot(cx)).expect("a tool acts on the page shown");
    assert_eq!((f32::from(spot.0.x), f32::from(spot.0.y)), (125.0, 50.0), "the point, at the page's zoom");
    assert_eq!(spot.1, "An agent is acting here", "named by the session, never a provider");
    vc.update(|_, cx| baaz.read(cx).terminal_service.page_tools.take_over("cursor-session"));
    assert!(vc.update(|_, cx| baaz.read(cx).agent_cursor_spot(cx)).is_none(), "the person drives: no cursor");
    restore_state(state);
}

/// Bookmarks and History open over the Browse centre
/// (the native page may not show under them), ⌘Y shuts the shelf it
/// opened, and a row opens its page in a new tab and leaves the page.
#[gpui::test]
fn the_history_page_covers_the_centre_and_opens_rows_in_a_tab(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("browse-library");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let (baaz, _id, _fake) = browse_tab_on_shared_page(vc, &state.2, "https://a.example/");
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.toggle_library(crate::browser::library::Shelf::History, window, cx)));
    vc.update(|window, cx| {
        let h = baaz.read(cx);
        assert!(h.library_open(cx), "the page stands open");
        assert!(!h.page_covers(window, cx).centre_allowed, "the native page hides under it");
    });
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.on_library_event(crate::browser::library::LibraryEvent::Open("https://b.example/".into()), window, cx)));
    vc.run_until_parked();
    vc.update(|_, cx| {
        let h = baaz.read(cx);
        assert!(!h.library_open(cx), "opening a row leaves the page");
        let shown = h.browser.read(cx).browse_centre_shown(cx).and_then(|id| h.browser.read(cx).tabs.get(id).map(|tab| tab.url.clone()));
        assert_eq!(shown.as_deref(), Some("https://b.example/"), "in a new tab, shown");
    });
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.toggle_library(crate::browser::library::Shelf::Bookmarks, window, cx)));
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.toggle_library(crate::browser::library::Shelf::Bookmarks, window, cx)));
    assert!(!vc.update(|_, cx| baaz.read(cx).library_open(cx)), "the same key shuts the shelf it opened");
    restore_state(state);
}

/// The Browse view follows its pages itself. A person tab's
/// page moves on its own (a link: nothing in Baaz asks), and with no
/// window frame drawn — the root never renders in this window, and the
/// frame's occlusion never ran — the tab takes the page's URL and
/// title, and the visit reaches history. The view is notified (it redraws); the root is not.
#[gpui::test]
fn a_page_change_reaches_the_tabs_and_history_with_no_frame(cx: &mut gpui::TestAppContext) {
    use aui_webview::WebEvent;
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;
    let state = hermetic_state("browser-view-reconcile");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.set_mode(crate::layout::Mode::Browse, window, cx)));
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.step_tab_new("https://a.example/", window, cx)))
        .expect("the tab opens");
    vc.run_until_parked();
    let browser = vc.update(|_, cx| baaz.read(cx).browser.clone());
    let id = vc.update(|_, cx| browser.read(cx).browse_centre_shown(cx).expect("the new tab is the centre's"));
    assert_eq!(
        vc.update(|_, cx| browser.read(cx).data.read(cx).history_len()),
        1,
        "a page built at its URL reaches history on adoption"
    );
    // The tab's page, driven from outside from here on.
    let events: Rc<RefCell<Vec<WebEvent>>> = Rc::default();
    vc.update(|_, cx| {
        let page = cx.new(|cx| aui_webview::WebviewState::new(Box::new(LinkPage { events: events.clone() }), cx));
        browser.update(cx, |browser, cx| browser.adopt_page(id, page, cx));
    });
    vc.run_until_parked();
    let (view_notes, root_notes) = (Rc::new(Cell::new(0usize)), Rc::new(Cell::new(0usize)));
    let _watch = vc.update(|_, cx| {
        let (v, r) = (view_notes.clone(), root_notes.clone());
        (cx.observe(&browser, move |_, _| v.set(v.get() + 1)), cx.observe(&baaz, move |_, _| r.set(r.get() + 1)))
    });
    events.borrow_mut().extend([
        WebEvent::Url("https://b.example/next".to_owned()),
        WebEvent::Title("Next".to_owned()),
    ]);
    vc.executor().advance_clock(std::time::Duration::from_millis(200));
    vc.run_until_parked();
    vc.update(|_, cx| {
        let view = browser.read(cx);
        let tab = view.tabs.get(id).expect("the tab stays");
        assert_eq!((tab.url.as_str(), tab.title.as_str()), ("https://b.example/next", "Next"), "the tab follows its page");
        assert_eq!(view.data.read(cx).history_len(), 2, "the visit reached history");
        assert!(view.centre_page_rect.is_none(), "no frame drew: the occlusion never ran");
        assert_eq!(view.occlusion.shown(), crate::browser::PageShow::default(), "nor decided anything");
    });
    assert!(view_notes.get() > 0, "the page change redraws the view");
    assert_eq!(root_notes.get(), 0, "the root is not notified for the view's own state");
    restore_state(state);
}

/// Owner 2026-11-28: a new space's name field stayed up after a click
/// elsewhere. Leaving it keeps a typed name (a new space) and drops an
/// empty one (no space); a leave for a field no longer up does nothing.
#[gpui::test]
fn leaving_a_space_name_field_keeps_a_typed_name_and_drops_an_empty_one(cx: &mut gpui::TestAppContext) {
    use aui::screens::sidebar::BrowseNaming;
    let state = hermetic_state("browse-space-leave");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.set_mode(crate::layout::Mode::Browse, window, cx)));
    vc.run_until_parked();
    let spaces = |vc: &mut gpui::VisualTestContext| vc.update(|_, cx| baaz.read(cx).browser.read(cx).tabs.spaces.iter().map(|s| s.name.clone()).collect::<Vec<_>>());
    let naming = |vc: &mut gpui::VisualTestContext| vc.update(|_, cx| baaz.read(cx).browser.read(cx).sidebar_drag.browse_naming.clone());
    let before = spaces(vc);
    // An empty field left: no space, the field gone.
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.start_browse_naming(BrowseNaming::Space(None), "", window, cx)));
    assert_eq!(naming(vc), Some(BrowseNaming::Space(None)));
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.leave_browse_name(BrowseNaming::Space(None), "  ", cx)));
    assert_eq!(naming(vc), None, "the field went away");
    assert_eq!(spaces(vc), before, "no space was made");
    // A typed name left: the space is made.
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.start_browse_naming(BrowseNaming::Space(None), "", window, cx)));
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.leave_browse_name(BrowseNaming::Space(None), "Reading", cx)));
    assert_eq!(naming(vc), None);
    let after = spaces(vc);
    assert_eq!(after.len(), before.len() + 1);
    assert!(after.iter().any(|n| n == "Reading"), "{after:?}");
    // A late leave for a field no longer up does nothing.
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.leave_browse_name(BrowseNaming::Space(None), "Again", cx)));
    assert_eq!(spaces(vc), after);
    restore_state(state);
}

/// Owner 2026-11-28: the Recent pages menu's ✕ takes an address off the
/// list and keeps the page; the ✕ on the address on screen closes the
/// page — the pane shows "No page yet" and the row's "1 page" goes.
#[gpui::test]
fn browser_tabs_on_the_persons_tab_says_what_to_do_instead(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("tabs-persons-tab");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    let theirs = vc.update(|_, cx| {
        baaz.update(cx, |h, cx| {
            h.ensure_tabs_loaded(cx);
            h.browser.update(cx, |b, _| b.tabs.open(None, crate::browser::Owner::Person, "https://news.ycombinator.com/", None))
        })
    });
    let call = |vc: &mut gpui::VisualTestContext, params: serde_json::Value| -> serde_json::Value {
        let (reply, answers) = std::sync::mpsc::channel();
        let call = crate::terminal::service::TabsCall { session: "chat-1".into(), params, id: serde_json::json!(1), reply };
        vc.update(|_, cx| baaz.update(cx, |h, cx| h.agent_tabs_call(call, cx)));
        serde_json::from_str(&answers.recv().expect("an answer")).expect("json")
    };
    // The person's tab: what to do instead, not "no such tab".
    let answer = call(&mut *vc, serde_json::json!({"op": "activate", "tab": theirs.0}));
    let text = answer.to_string();
    assert!(text.contains(&format!("tab {} is the person's", theirs.0)), "{text}");
    assert!(text.contains("op=open with the link's address"), "{text}");
    // A tab that is nowhere stays the plain refusal.
    let answer = call(&mut *vc, serde_json::json!({"op": "close", "tab": 99_999}));
    assert!(answer.to_string().contains("no such tab in this session"), "{answer}");
}

#[gpui::test]
fn recent_pages_remove_and_close_page(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("right-page-close");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let baaz = boot_signed_in(vc, &state.2);
    open_test_session(&mut *vc, &baaz, &state.2);
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.show_right(crate::layout::RightKind::Browser, cx)));
    draw_shell(&mut *vc, &baaz);
    let page = vc.update(|_, cx| baaz.read(cx).browser.read(cx).session_page("s-1").expect("the pane made the page"));
    assert_eq!(vc.update(|_, cx| baaz.read(cx).active_page_count(cx)), 0, "a blank page is no page");
    for url in ["https://a.example/", "https://b.example/"] {
        vc.update(|_, cx| page.update(cx, |p, _| p.navigate(url)));
        vc.executor().advance_clock(std::time::Duration::from_millis(200));
        vc.run_until_parked();
    }
    draw_shell(&mut *vc, &baaz);
    let urls = |vc: &mut gpui::VisualTestContext| -> Vec<String> {
        vc.update(|_, cx| page.read(cx).recent_pages().iter().map(|p| p.url.to_string()).collect())
    };
    // The scripted page's own first address sits after these two.
    assert_eq!(urls(vc)[..2], ["https://b.example/".to_owned(), "https://a.example/".to_owned()]);
    assert_eq!(vc.update(|_, cx| baaz.read(cx).active_page_count(cx)), 1);
    let pane = vc.update(|_, cx| baaz.read(cx).right_pane.clone());
    // The ✕ on a page not on screen: off the list, the page stays.
    vc.update(|_, cx| pane.update(cx, |p, cx| p.remove_recent_page(1, cx)));
    vc.run_until_parked();
    assert_eq!(urls(vc)[0], "https://b.example/");
    assert!(!urls(vc).iter().any(|u| u == "https://a.example/"), "a.example left the list");
    assert_eq!(vc.update(|_, cx| baaz.read(cx).active_page_count(cx)), 1, "the page is still open");
    // The ✕ on the page on screen closes it.
    vc.update(|_, cx| pane.update(cx, |p, cx| p.remove_recent_page(0, cx)));
    vc.run_until_parked();
    draw_shell(&mut *vc, &baaz);
    vc.update(|_, cx| {
        let h = baaz.read(cx);
        let now = h.browser.read(cx).session_page("s-1").expect("the pane opens a fresh page");
        assert_ne!(now.entity_id(), page.entity_id(), "the old page closed");
        let owner = crate::browser::Owner::Session("s-1".into());
        let tabs = h.browser.read(cx).tabs.tabs_of(&owner).iter().map(|t| t.url.clone()).collect::<Vec<_>>();
        assert!(tabs.iter().all(|u| crate::browser::tabs::is_blank_url(u)), "only the fresh blank tab: {tabs:?}");
        assert_eq!(h.active_page_count(cx), 0, "no page count for a blank page");
        assert!(!h.session_page_counts(cx).iter().any(|(id, _)| id == "s-1"), "the row's N pages goes");
    });
    restore_state(state);
}

/// Opening the palette — and cancelling it — keeps the Settings
/// page exactly where it was.
#[gpui::test]
fn palette_open_and_cancel_keeps_settings(cx: &mut gpui::TestAppContext) {
    use crate::overlays::PaletteKind;
    let state = hermetic_state("settings-palette-keep");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    open_test_session(&mut *vc, &baaz, &state.2);
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.open_settings_page("sidebar", cx)));
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.open_palette(PaletteKind::Commands, cx)));
    vc.update(|_, cx| {
        let h = baaz.read(cx);
        assert!(h.settings_open(cx), "opening the palette exited Settings");
        assert_eq!(h.settings_section(cx), "sidebar");
    });
    // Cancelling (Escape's path: pop the overlay stack) keeps it.
    vc.update(|window, cx| {
        baaz.update(cx, |h, cx| {
            h.pop_overlay(window, cx);
        })
    });
    vc.update(|_, cx| {
        let h = baaz.read(cx);
        assert!(h.settings_open(cx), "cancelling the palette exited Settings");
        assert_eq!(h.settings_section(cx), "sidebar");
    });
    restore_state(state);
}

/// A ⌘K pick of a session whose view is still kept lands in the
/// same cycle the palette closes in. The keyboard goes to its composer,
/// not back to the one the palette took it from.
#[gpui::test]
fn a_palette_pick_of_a_kept_session_types_into_its_composer(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("palette-kept-focus");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let baaz = boot_signed_in(vc, &state.2);
    open_test_session(&mut *vc, &baaz, &state.2);
    let first = vc.update(|_, cx| baaz.read(cx).active.clone().expect("a session is open"));
    vc.update(|window, cx| {
        baaz.update(cx, |h, cx| {
            let host = crate::session::SessionHost {
                provider_id: "echo".to_owned(),
                workspace: state.2.to_string_lossy().into_owned(),
                overlays: h.overlays.clone(),
                capture: crate::runtime::CaptureToken::default(),
                terminal_host: None,
            };
            let view = cx.new(|cx| crate::session::SessionView::new("s-2".to_owned(), host, window, cx));
            h.activate(view, false, window, cx);
        })
    });
    draw_shell(&mut *vc, &baaz);
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.open_palette(crate::overlays::PaletteKind::Resume, cx)));
    vc.run_until_parked();
    vc.update(|window, cx| {
        baaz.update(cx, |h, cx| {
            h.overlays.update(cx, |overlays, cx| overlays.close_palette(cx));
            h.activate(first.clone(), false, window, cx);
        })
    });
    draw_shell(&mut *vc, &baaz);
    let composer = vc.update(|_, cx| first.update(cx, |view, cx| view.composer_focus_handle(cx)));
    assert_eq!(vc.update(|window, cx| window.focused(cx)), Some(composer), "the picked session's composer has the keyboard");
    restore_state(state);
}

#[gpui::test]
fn switching_sessions_closes_the_pinned_context_meter(cx: &mut gpui::TestAppContext) {
    use crate::overlay_stack::LayerKind::Meter;
    use crate::session::{SessionHost, SessionView};
    let state = hermetic_state("meter-switch");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let baaz = boot_signed_in(vc, &state.2);
    open_test_session(vc, &baaz, &state.2);
    vc.update(|window, cx| baaz.update(cx, |h, cx| {
        let first = h.active.clone().expect("first session");
        let host = SessionHost {
            provider_id: "echo".into(),
            workspace: state.2.to_string_lossy().into_owned(),
            overlays: h.overlays.clone(),
            capture: crate::runtime::CaptureToken::default(),
            terminal_host: None,
        };
        let second = cx.new(|cx| SessionView::new("s-2".into(), host, window, cx));
        for (view, reading) in [(&first, "50/100"), (&second, "25/100")] {
            let rt = view.read(cx).runtime().clone();
            rt.update(cx, |rt, cx| rt.step_context(reading, cx)).expect("reading");
        }
        // Use the control's actual pin action without moving the pointer.
        assert!(first.update(cx, |view, cx| view.toggle_meter(cx)));
        assert_eq!(h.overlays.read(cx).stack.entry(Meter).unwrap().owner, Some(first.entity_id()));
        h.reselect_active("s-1", true, cx);
        assert!(h.overlays.read(cx).stack.is_open(Meter), "picking the same session keeps its pin");
        h.activate(second.clone(), true, window, cx);
        assert_eq!(h.active.as_ref(), Some(&second));
        assert!(!h.overlays.read(cx).stack.is_open(Meter), "the second session inherited a pinned meter");
        assert!(second.update(cx, |view, cx| view.toggle_meter(cx)), "the first click in the second session opens it");
        assert_eq!(h.overlays.read(cx).stack.entry(Meter).unwrap().owner, Some(second.entity_id()));
        h.activate(first, false, window, cx);
        assert!(!h.overlays.read(cx).stack.is_open(Meter), "switching back leaves the meter closed");
    }));
    restore_state(state);
}

/// A session switch exits Settings with no restore — and ⌘,
/// spelled as the empty target, reopens the last-visited section.
#[gpui::test]
fn a_session_switch_exits_settings_and_reopen_restores_last_section(
    cx: &mut gpui::TestAppContext,
) {
    let state = hermetic_state("settings-switch-exit");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    open_test_session(&mut *vc, &baaz, &state.2);
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.open_settings_page("sidebar", cx)));
    assert!(vc.update(|_, cx| baaz.read(cx).settings_open(cx)));
    // A second session landing is the switch: build it the way the
    // scripted chrome does, then run the real choke point.
    vc.update(|window, cx| {
        baaz.update(cx, |h, cx| {
            let host = crate::session::SessionHost {
                provider_id: "echo".to_owned(),
                workspace: state.2.to_string_lossy().into_owned(),
                overlays: h.overlays.clone(),
                capture: crate::runtime::CaptureToken::default(),
                terminal_host: None,
            };
            let view = cx.new(|cx| crate::session::SessionView::new("s-2".to_owned(), host, window, cx));
            h.activate(view, false, window, cx);
        })
    });
    vc.update(|_, cx| {
        let h = baaz.read(cx);
        assert!(!h.settings_open(cx), "a session switch left Settings open");
        assert_eq!(h.settings_page.read(cx).state.saved_active, None, "a navigation exit keeps a restore record");
    });
    // ⌘, reopens the last-visited section (Sidebar), not General.
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.open_settings_page("", cx)));
    vc.update(|_, cx| {
        let h = baaz.read(cx);
        assert!(h.settings_open(cx));
        assert_eq!(h.settings_section(cx), "sidebar", "⌘, did not reopen the last section");
    });
    restore_state(state);
}

/// Opening Settings moves the keyboard onto the surface (so ⌘F
/// and nav work at once); closing moves it back to the composer.
#[gpui::test]
fn settings_focus_moves_in_and_back_out(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("settings-focus");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let baaz = boot_signed_in(vc, &state.2);
    open_test_session(&mut *vc, &baaz, &state.2);
    draw_shell(&mut *vc, &baaz);
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.open_settings_page("general", cx)));
    draw_shell(&mut *vc, &baaz);
    let surface = vc.update(|_, cx| baaz.read(cx).settings_page.read(cx).focus.clone());
    assert_eq!(
        vc.update(|window, cx| window.focused(cx)),
        Some(surface),
        "opening Settings did not move focus onto the surface"
    );
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.close_settings(cx)));
    draw_shell(&mut *vc, &baaz);
    let composer = vc.update(|_, cx| {
        baaz.read(cx).active.clone().expect("a session is open").update(cx, |view, cx| {
            view.composer_focus_handle(cx)
        })
    });
    assert_eq!(
        vc.update(|window, cx| window.focused(cx)),
        Some(composer),
        "closing Settings did not refocus the composer"
    );
    restore_state(state);
}

/// Opening or closing the right pane does no session-list or search
/// work and no synchronous store write. Pane state is not
/// searchable, so the toggle persists through the cheap debounced
/// off-thread write only: the search-rebuild counter stays put and no
/// session facts are stored synchronously afterwards. Opening on Browser
/// also prepares the webview ahead of the animation, off the render
/// path: the state exists before any frame draws it.
#[gpui::test]
fn toggling_the_right_pane_does_no_search_or_sessions_write(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("toggle-cheap");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    open_test_session(&mut *vc, &baaz, &state.2);
    Harness::reset_search_rebuild_count();
    assert!(
        !crate::sessions::stored(),
        "the hermetic store starts with no session files"
    );
    // Open on Browser: the webview is prepared on the toggle, before
    // any frame — never as a render side effect.
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.show_right(crate::layout::RightKind::Browser, cx)));
    assert!(
        vc.update(|_, cx| baaz.read(cx).browser.read(cx).session_has_page("s-1")),
        "opening on Browser prepares the webview off the render path"
    );
    assert_eq!(
        Harness::search_rebuild_count(),
        0,
        "opening the pane must not rebuild the search index"
    );
    assert!(
        !crate::sessions::stored(),
        "opening the pane must not synchronously write the session's row"
    );
    // The in-memory state still lands at once: the cheap path defers
    // only the disk write, never the state itself.
    assert!(
        vc.update(|_, cx| baaz
            .read(cx)
            .session_list
            .read(cx)
            .overrides
            .get("s-1")
            .and_then(|meta| meta.right.clone())
            .is_some_and(|right| right.open && right.kind == crate::layout::RightKind::Browser)),
        "the pane state lands in memory on open"
    );
    // Close again: still no search work and still no synchronous write.
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.toggle_right(cx)));
    assert!(!vc.update(|_, cx| crate::layout::Layout::get(cx).right_open), "the toggle closes the pane");
    assert_eq!(
        Harness::search_rebuild_count(),
        0,
        "closing the pane must not rebuild the search index"
    );
    assert!(
        !crate::sessions::stored(),
        "closing the pane must not synchronously write the session's row"
    );
    restore_state(state);
}

/// B7fix: the debounced disk write eventually persists the per-session
/// pane state. The toggle lands it in memory at once with no synchronous
/// write; once the debounce elapses, the off-thread write
/// carries the same open/kind the restore path reads.
#[gpui::test]
fn debounced_right_save_eventually_persists_per_session_state(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("right-debounced-persist");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    open_test_session(&mut *vc, &baaz, &state.2);
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.show_right(crate::layout::RightKind::Changes, cx)));
    assert!(
        !crate::sessions::stored(),
        "the toggle itself still writes nothing synchronously"
    );
    // Past the store's 750 ms delay (real time: the store's writer is
    // a thread, not the test executor), then whatever is still queued
    // lands.
    std::thread::sleep(std::time::Duration::from_millis(850));
    crate::sessions::flush();
    let mut disk = crate::sessions::read();
    for _ in 0..10 {
        if disk.get("s-1").and_then(|meta| meta.right.clone()).is_some() {
            break;
        }
        vc.run_until_parked();
        disk = crate::sessions::read();
    }
    assert_eq!(
        disk.get("s-1").and_then(|meta| meta.right.clone()),
        Some(crate::sessions::RightState {
            open: true,
            kind: crate::layout::RightKind::Changes,
            files_preview: None,
            files_selected: None,
            files_expanded: Vec::new(),
            lower: None,
            split: None,
        }),
        "the debounced write persists what the toggle stored in memory"
    );
    restore_state(state);
}

/// B7fix2: the Browser webview is constructed by the open action, not
/// by render — and never twice for one session. The `browser_builds`
/// spy counts constructions, never reuses: one open action builds
/// before any frame, frames reuse, and closing plus reopening builds
/// nothing more. In the shipped app the same action builds the real
/// webview through the windowed prewarm; render only ever reuses.
#[gpui::test]
fn opening_browser_constructs_once_before_render(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("browser-construct-once");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let baaz = boot_signed_in(vc, &state.2);
    open_test_session(&mut *vc, &baaz, &state.2);
    // The open action builds, with no frame drawn yet.
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.show_right(crate::layout::RightKind::Browser, cx)));
    assert_eq!(
        vc.update(|_, cx| baaz.read(cx).browser.read(cx).pages.browser_builds),
        1,
        "the open action constructs the webview before any frame"
    );
    assert!(
        vc.update(|_, cx| baaz.read(cx).browser.read(cx).session_has_page("s-1")),
        "the webview exists before render runs"
    );
    // Frames reuse: render never constructs.
    draw_shell(&mut *vc, &baaz);
    draw_shell(&mut *vc, &baaz);
    assert_eq!(
        vc.update(|_, cx| baaz.read(cx).browser.read(cx).pages.browser_builds),
        1,
        "render must reuse the webview, never construct one"
    );
    // Close and reopen: still the same single webview.
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.toggle_right(cx)));
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.show_right(crate::layout::RightKind::Browser, cx)));
    draw_shell(&mut *vc, &baaz);
    assert_eq!(
        vc.update(|_, cx| baaz.read(cx).browser.read(cx).pages.browser_builds),
        1,
        "one session never earns a second webview"
    );
    restore_state(state);
}


/// A-054 (9 Dec audit, rest): ⌘L on a session's Page with no page yet
/// moved the keyboard nowhere; it reaches the "No page yet" address field.
#[gpui::test]
fn focus_address_with_no_page_reaches_the_empty_pages_field(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("focus-address-no-page");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let baaz = boot_signed_in(vc, &state.2);
    open_test_session(&mut *vc, &baaz, &state.2);
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.show_right(crate::layout::RightKind::Browser, cx)));
    draw_shell(&mut *vc, &baaz);
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.focus_browser_address(window, cx)));
    vc.run_until_parked();
    let focused = vc.update(|window, cx| {
        let field = baaz.read(cx).right_pane.read(cx).cache.page_address.clone().expect("the empty Page has its field");
        gpui::Focusable::focus_handle(field.read(cx), cx).is_focused(window)
    });
    assert!(focused, "⌘L puts the keyboard in the empty Page's address field");
    restore_state(state);
}

/// ⌘L from a page that holds the keyboard: the page lets go, so typing
/// reaches the Field (it landed nowhere).
#[gpui::test]
fn the_field_takes_the_keyboard_from_the_page(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let state = hermetic_state("field-keyboard");
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.set_mode(crate::layout::Mode::Browse, window, cx)));
    let page = vc.update(|window, cx| {
        baaz.update(cx, |h, cx| {
            h.ensure_tabs_loaded(cx);
            let space = h.browser.read(cx).browse_space();
            let id = h.browser.update(cx, |bv, _| bv.tabs.open(space, crate::browser::Owner::Person, "https://example.com/", None));
            h.browser.update(cx, |browser, _| browser.tabs.activate(id));
            h.browse_centre_page(window, cx).expect("the shown tab has a page")
        })
    });
    // A click into the page: it holds the keyboard.
    vc.update(|_, cx| page.update(cx, |page, _| page.seed_pins(&[((1.0, 1.0), "")])));
    assert!(vc.update(|_, cx| page.read(cx).holds_keyboard()), "the click gave the page the keyboard");
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.focus_browser_address(window, cx)));
    assert!(!vc.update(|_, cx| page.read(cx).holds_keyboard()), "⌘L takes the keyboard back");
    restore_state(state);
}

/// B2a-H4d(5): Tab remembers the completed ROW, not an index. Completing
/// a tab row then re-ranking the list (the completion's own write does)
/// still opens that row on Enter — and a stale highlight clamps to the
/// rows instead of missing into nothing.
#[gpui::test]
fn complete_remembers_the_row_not_the_index(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let state = hermetic_state("complete-row");
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.set_mode(crate::layout::Mode::Browse, window, cx)));
    // Two person tabs whose URLs match different queries.
    let (alpha, beta) = vc.update(|_, cx| {
        baaz.update(cx, |h, cx| {
            h.ensure_tabs_loaded(cx);
            let space = h.browser.read(cx).browse_space();
            let alpha = h.browser.update(cx, |browser, _| browser.tabs.open(space.clone(), crate::browser::Owner::Person, "https://alpha.example/1", None));
            let beta = h.browser.update(cx, |browser, _| browser.tabs.open(space, crate::browser::Owner::Person, "https://beta.example/2", None));
            h.browser.update(cx, |browser, cx| browser.tabs_changed(cx));
            (alpha, beta)
        })
    });
    // Type "alpha", highlight its tab row, Tab: the field takes the URL
    // and the ROW is remembered.
    vc.update(|window, cx| {
        baaz.update(cx, |h, cx| {
            h.focus_browse_address_with("alpha", window, cx);
            h.move_omnibox(1, cx);
            h.complete_omnibox(window, cx);
        })
    });
    // Typing on re-ranks to a different row at the same index — Enter
    // still opens the completed tab, not the row now sitting there.
    vc.update(|window, cx| {
        baaz.update(cx, |h, cx| {
            let input = h.browser.read(cx).address.browse_address.clone().expect("the field is open");
            input.update(cx, |input, cx| input.set_value("beta", window, cx));
            h.commit_browse_address(window, cx);
        })
    });
    vc.update(|_, cx| {
        let shown = baaz.read(cx).browser.read(cx).browse_centre_shown(cx).expect("a tab shows");
        assert_eq!(shown, alpha, "Enter opens the completed row, not the re-ranked index");
        assert_ne!(shown, beta, "the row now at that index does not open");
    });
    // A stale highlight clamps: with two rows and index 99, Enter opens
    // the last row (the search) instead of missing.
    vc.update(|window, cx| {
        baaz.update(cx, |h, cx| {
            h.focus_browse_address_with("zzz-no-match-xyz", window, cx);
            h.browser.update(cx, |browser, _| browser.address.browse_omnibox_selected = 99);
            h.browser.update(cx, |browser, _| browser.address.browse_omnibox_moved = true);
            h.browser.update(cx, |browser, _| browser.address.browse_completed = None);
            h.commit_browse_address(window, cx);
        })
    });
    vc.update(|_, cx| {
        let h = baaz.read(cx);
        let id = h.browser.read(cx).browse_centre_shown(cx).expect("a tab shows");
        let url = h.browser.read(cx).tabs.get(id).map(|tab| tab.url.clone()).unwrap_or_default();
        assert!(
            url.starts_with(crate::browser::toolbar::SearchEngine::Google.url_prefix()),
            "a clamped Enter searches instead of missing: {url}"
        );
    });
    restore_state(state);
}

/// One sidebar for both modes (owner, 2026-10-12; reverses B2a-H6): a
/// mode switch never opens or closes the column — the four combinations
/// the owner listed, in both directions, with the state persisted into
/// both slots so a relaunch into either mode agrees.
#[gpui::test]
fn sidebar_state_is_shared_across_modes(cx: &mut gpui::TestAppContext) {
    use crate::layout::Mode;
    let state = hermetic_state("sidebar-shared");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    macro_rules! open {
        () => {
            vc.update(|_, cx| crate::layout::Layout::get(cx).sidebar_open)
        };
    }
    macro_rules! set {
        ($mode:expr) => {
            vc.update(|window, cx| baaz.update(cx, |h, cx| h.set_mode($mode, window, cx)))
        };
    }
    macro_rules! toggle {
        () => {
            vc.update(|_, cx| baaz.update(cx, |h, cx| h.toggle_sidebar(cx)))
        };
    }
    assert!(open!(), "the sidebar starts open");
    // Sessions open → Browse: still open.
    set!(Mode::Browse);
    assert!(open!(), "switching to Browse keeps an open sidebar open");
    // Browse: close, then back to Sessions: still closed.
    toggle!();
    assert!(!open!(), "⌘B closes it in Browse");
    set!(Mode::Sessions);
    assert!(!open!(), "switching to Sessions keeps a closed sidebar closed");
    // Sessions closed → Browse: still closed; open there; back: open.
    set!(Mode::Browse);
    assert!(!open!(), "switching back to Browse keeps it closed");
    toggle!();
    assert!(open!(), "⌘B opens it in Browse");
    set!(Mode::Sessions);
    assert!(open!(), "switching to Sessions keeps an open sidebar open");
    // The stored state follows the live one after a toggle.
    toggle!();
    vc.update(|_, cx| assert!(!crate::layout::Layout::get(cx).sidebar_open));
    restore_state(state);
}

/// A-024: `/usage` promised usage and opened the `/status` sheet. It
/// opens Settings › Usage, where the numbers are, from the composer and
/// from ⌘K alike.
#[gpui::test]
fn usage_opens_settings_usage(cx: &mut gpui::TestAppContext) {
    use crate::overlays::Command;
    let state = hermetic_state("usage-command");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    let ran = vc.update(|window, cx| baaz.update(cx, |h, cx| h.run_window_command(Command::Usage, window, cx)));
    assert!(ran, "/usage is the window's to run");
    vc.update(|_, cx| {
        let h = baaz.read(cx);
        assert!(h.settings_open(cx), "Settings opens");
        assert_eq!(h.settings_section(cx), "usage");
    });
    assert!(!Command::Usage.description().contains("session usage"), "{}", Command::Usage.description());
    restore_state(state);
}

/// A round trip through Browse keeps the Sessions pane and the tab the
/// centre shows, and Browse's own pane stands closed. A person tab opened
/// in Browse takes the centre over a held session tab.
#[gpui::test]
fn a_mode_round_trip_keeps_the_pane_and_the_shown_tab(cx: &mut gpui::TestAppContext) {
    use crate::layout::{Mode, RightKind};
    let state = hermetic_state("mode-round-trip");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.select_right(RightKind::Files, cx)));
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.step_fixture_session("Fix ledger chart", window, cx)))
        .expect("the fixture session opens");
    let carried = vc.update(|_, cx| {
        let h = baaz.read(cx);
        assert_eq!(crate::layout::Layout::get(cx).mode, Mode::Browse, "the fixture lands in Browse");
        assert!(!crate::layout::Layout::get(cx).right_open, "Browse's pane stands closed");
        let shown = h.browser.read(cx).browse_centre_shown(cx).expect("the carried tab shows");
        assert_eq!(h.browser.read(cx).sidebar_drag.browse_session_tab, Some(shown));
        shown
    });
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.set_mode(Mode::Sessions, window, cx)));
    vc.update(|_, cx| {
        let h = baaz.read(cx);
        assert!(crate::layout::Layout::get(cx).right_open, "the Sessions pane comes back open");
        assert_eq!(crate::layout::Layout::get(cx).right_kind, Some(RightKind::Files), "on its kind");
        assert_eq!(h.browser.read(cx).browse_centre_shown(cx), None, "Sessions shows no centre page");
    });
    // The Skills page gives way to the page, and opening it from
    // Browse goes to Sessions.
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.open_skills(cx)));
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.set_mode(Mode::Browse, window, cx)));
    vc.update(|_, cx| {
        assert!(!baaz.read(cx).skills_open(cx), "Skills stands aside");
        assert_eq!(baaz.read(cx).browser.read(cx).browse_centre_shown(cx), Some(carried), "the shown tab survives the trip");
    });
    vc.update(|_, cx| cx.set_global(crate::skills_page::SkillsOffered { offered: true, managed_missing: false }));
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.run_window_command(crate::overlays::Command::Skills, window, cx)));
    vc.update(|_, cx| assert_eq!(crate::layout::Layout::get(cx).mode, Mode::Sessions));
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.set_mode(Mode::Browse, window, cx)));
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.step_tab_new("https://a.example/", window, cx)))
        .expect("the tab opens");
    vc.update(|_, cx| {
        let h = baaz.read(cx);
        assert_eq!(h.browser.read(cx).sidebar_drag.browse_session_tab, None);
        let shown = h.browser.read(cx).browse_centre_shown(cx).expect("the new tab shows");
        assert_ne!(shown, carried, "the person's new tab takes the centre");
    });
    restore_state(state);
}

/// `settings-set:` flips the search engine through the same
/// path the Settings rows use — and an
/// unknown key or value changes nothing.
#[gpui::test]
fn settings_set_step_flips_search_engine(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("settings-set-engine");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.step_settings_set("search-engine=kagi", cx)))
        .expect("the verb lands on Kagi");
    assert_eq!(
        vc.update(|_, cx| crate::layout::Layout::get(cx).search_engine),
        crate::browser::toolbar::SearchEngine::Kagi,
        "the verb lands on Kagi"
    );
    let refused = vc.update(|_, cx| baaz.update(cx, |h, cx| h.step_settings_set("search-engine=altavista", cx)));
    assert!(refused.is_err(), "an unknown value fails the step");
    assert_eq!(
        vc.update(|_, cx| crate::layout::Layout::get(cx).search_engine),
        crate::browser::toolbar::SearchEngine::Kagi,
        "an unknown value changes nothing"
    );
    let refused = vc.update(|_, cx| baaz.update(cx, |h, cx| h.step_settings_set("engine=google", cx)));
    assert!(refused.is_err(), "an unknown key fails the step");
    assert_eq!(
        vc.update(|_, cx| crate::layout::Layout::get(cx).search_engine),
        crate::browser::toolbar::SearchEngine::Kagi,
        "an unknown key changes nothing"
    );
    restore_state(state);
}




/// Vertical tabs list down the sidebar — no strip above the
/// page. Each drawn test boots its own window because a test draw
/// renders the cached sidebar pane at most once: the pane paints its
/// birth frame and the draw after that reuses it.
#[gpui::test]
fn vertical_tabs_list_in_the_sidebar(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("browse-vertical-tabs");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let baaz = boot_signed_in(vc, &state.2);
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.set_mode(crate::layout::Mode::Browse, window, cx)));
    for url in ["https://www.wikipedia.org/", "https://docs.rs/"] {
        vc.update(|window, cx| baaz.update(cx, |h, cx| h.step_tab_new(url, window, cx))).expect("the tab opens");
    }
    draw_shell(&mut *vc, &baaz);
    assert!(vc.debug_bounds("browse-strip").is_none(), "vertical keeps the tabs down the sidebar");
    let listed = vc.update(|_, cx| baaz.read(cx).browse_person_snaps(cx).len());
    assert!(listed >= 2, "vertical lists the opened tabs in the sidebar's model, got {listed}");
    restore_state(state);
}

/// Flat: the stored centre page is the centre column edge to
/// edge — from the window's top and left (closed) or the sidebar
/// column's edge (open) — the one rect behind placement and the
/// mouse-down hand-back.
#[gpui::test]
fn centre_page_rect_is_the_flat_column(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("browse-page-rect");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let baaz = boot_signed_in(vc, &state.2);
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.set_mode(crate::layout::Mode::Browse, window, cx)));
    vc.update(|window, cx| {
        baaz.update(cx, |h, cx| h.step_tab_new("https://www.wikipedia.org/", window, cx))
    })
    .expect("the tab opens");
    draw_shell(&mut *vc, &baaz);
    let (open_page, width) = vc.update(|_, cx| {
        let h = baaz.read(cx);
        (h.browser.read(cx).centre_page_rect.expect("the occlusion stores the rect"), h.sidebar_width(cx))
    });
    assert_eq!(open_page.origin, gpui::point(gpui::px(width), gpui::px(0.0)), "open: flush with the sidebar column");
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.toggle_sidebar(cx)));
    draw_shell(&mut *vc, &baaz);
    let closed_page =
        vc.update(|_, cx| baaz.read(cx).browser.read(cx).centre_page_rect.expect("the occlusion stores the rect"));
    assert_eq!(closed_page.origin, gpui::point(gpui::px(0.0), gpui::px(0.0)), "closed: the window's corner");
    assert_eq!(
        closed_page.size.width - open_page.size.width,
        gpui::px(width),
        "the page only grows by the column: closing removes the column and nothing else"
    );
    restore_state(state);
}


/// The toolbar address edits through the Field overlay, which carries
/// its rows over the page (canvas board "Field", 2026-10-11): no list
/// draws in the window.
#[gpui::test]
fn omnibox_edits_through_the_field_overlay(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("browse-omni-anchor");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let baaz = boot_signed_in(vc, &state.2);
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.set_mode(crate::layout::Mode::Browse, window, cx)));
    vc.update(|window, cx| {
        baaz.update(cx, |h, cx| h.step_tab_new("https://www.wikipedia.org/", window, cx))
    })
    .expect("the tab opens");
    vc.update(|window, cx| {
        baaz.update(cx, |h, cx| h.focus_browse_address_with("wiki", window, cx))
    });
    draw_shell(&mut *vc, &baaz);
    assert!(vc.debug_bounds("browse-omni-list").is_none(), "the Field overlay, not an in-window list");
    assert!(vc.update(|_, cx| baaz.read(cx).field_overlay_wanted(cx)), "the Field overlay is wanted");
    restore_state(state);
}

/// With the sidebar hidden there is no overlay window: the Field is the
/// same library panel in the main window, 640 wide, centred, its top at
/// 18 % of the window — never a full-width list.
#[gpui::test]
fn the_field_with_the_sidebar_hidden_is_the_centred_panel(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("browse-field-in-window");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    // A real window root (not `draw_shell`'s free element): the panel
    // rides a deferred draw, which needs the window's own frame.
    let (baaz, vc) = cx.add_window_view(|window, cx| Harness::new(crate::Args::test(&state.2), crate::runtime::CaptureToken::default(), window, cx));
    sign_in(vc, &baaz);
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.set_mode(crate::layout::Mode::Browse, window, cx)));
    vc.update(|window, cx| {
        baaz.update(cx, |h, cx| h.step_tab_new("https://www.wikipedia.org/", window, cx))
    })
    .expect("the tab opens");
    vc.update(|_, cx| {
        baaz.update(cx, |h, cx| {
            if crate::layout::Layout::get(cx).sidebar_open {
                h.toggle_sidebar(cx);
            }
        })
    });
    vc.update(|window, cx| {
        baaz.update(cx, |h, cx| h.focus_browse_address_with("wiki", window, cx))
    });
    vc.simulate_resize(gpui::size(gpui::px(1440.), gpui::px(900.)));
    vc.run_until_parked();
    assert!(!vc.update(|_, cx| baaz.read(cx).field_overlay_wanted(cx)), "no overlay window with the sidebar hidden");
    let panel = vc.debug_bounds("field-panel").expect("the Field panel draws in the window");
    let win = vc.update(|window, _| window.viewport_size());
    let width = aui::overlay::palette_width(win.width);
    assert!((panel.size.width - width).abs() < gpui::px(1.0), "the panel is {:?} wide, not {width:?}", panel.size.width);
    assert!((panel.origin.x - (win.width - width) / 2.0).abs() < gpui::px(1.0), "centred: left {:?}", panel.origin.x);
    assert!((panel.origin.y - aui::overlay::palette_top(win.height)).abs() < gpui::px(1.0), "top at 18 %: {:?}", panel.origin.y);
    assert!(vc.debug_bounds("browse-omni-list").is_none(), "no full-width list under the toolbar");
    restore_state(state);
}

/// The Skills page's own header ("Skills · project · Search · Add
/// skill") sits below the centre header's line, inset as the Settings
/// column's heading is: once it drew dimmed and half under the
/// window's top bar (2026-10-30).
#[gpui::test]
fn the_skills_header_clears_the_top_bar_and_its_fade(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("skills-header-top");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    vc.update(|window, cx| {
        baaz.update(cx, |h, cx| {
            h.args.login = crate::LoginSample::SignedIn;
            h.apply_login_sample(window, cx);
            h.step_skills("page", window, cx).expect("the Skills page opens");
        })
    });
    draw_shell(&mut *vc, &baaz);
    let header = vc.debug_bounds("skills-header").expect("the Skills header draws");
    let bar = vc.update(|_, cx| {
        use aui_tokens::ActiveAui as _;
        f32::from(cx.aui().metrics.bar)
    });
    assert!(
        f32::from(header.origin.y) >= bar - 0.5,
        "the header starts below the centre header and its line ({bar}): {header:?}"
    );
    assert_eq!(
        crate::skills_page::SKILLS_HEADER_TOP,
        crate::settings::SETTINGS_COLUMN_TOP,
        "the header's inset is the Settings column's"
    );
    restore_state(state);
}

/// A corner stack over a centre with no composer wraps the centre's
/// body. The wrapper was a block `div`, and the Skills page's root is
/// `flex_1` — it took no height there, so the page drew a blank body
/// A toast holds the stack up.
#[gpui::test]
fn the_skills_page_fills_the_centre_under_a_corner_toast(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("skills-corner-toast");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    vc.update(|window, cx| {
        baaz.update(cx, |h, cx| {
            h.args.login = crate::LoginSample::SignedIn;
            h.apply_login_sample(window, cx);
            h.step_skills("page", window, cx).expect("the Skills page opens");
        })
    });
    vc.update(|_, cx| baaz.update(cx, |h, cx| {
        h.overlays.update(cx, |o, cx| {
            o.toast("Saved", "A toast in the corner stack.", cx);
        });
    }));
    draw_shell(&mut *vc, &baaz);
    assert!(vc.update(|_, cx| baaz.update(cx, |h, cx| h.render_corner_stack(false, cx).is_some())), "the corner stack shows");
    let list = vc.debug_bounds("skills-header").expect("the Skills header draws");
    assert!(f32::from(list.size.height) > 0.0, "the header has height: {list:?}");
    let page = vc.debug_bounds("skills-page").expect("the Skills page draws");
    assert!(f32::from(page.size.height) > 200.0, "the page fills the centre, not a zero-height strip: {page:?}");
    restore_state(state);
}

/// The Skills page keeps Settings' column: at a wide window its rows
/// sit in a centred measure (Settings' column) instead of running edge to edge
/// ("looks too wide and ugly"); at a narrow one the
/// column is the page, never wider.
#[gpui::test]
fn the_skills_page_sits_in_the_settings_column(cx: &mut gpui::TestAppContext) {
    use gpui::IntoElement as _;
    assert_eq!(crate::skills_page::skills_column(false), (crate::settings::SETTINGS_COLUMN_MAX, 4.0));
    assert_eq!(crate::skills_page::skills_column(true).0, crate::settings::SETTINGS_COLUMN_MAX + 460.0);
    let state = hermetic_state("skills-column");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    vc.update(|window, cx| {
        baaz.update(cx, |h, cx| {
            h.args.login = crate::LoginSample::SignedIn;
            h.apply_login_sample(window, cx);
            h.step_skills("page", window, cx).expect("the Skills page opens");
            // No skill picked: the list alone, in Settings' column.
            h.skills_page.update(cx, |page, _| page.selected = None);
        })
    });
    draw_shell(&mut *vc, &baaz);
    let page = vc.debug_bounds("skills-page").expect("the Skills page draws");
    let column = vc.debug_bounds("skills-column").expect("the Skills column draws");
    assert!(f32::from(page.size.width) > crate::settings::SETTINGS_COLUMN_MAX + 100.0, "a wide window: {page:?}");
    assert!(f32::from(column.size.width) <= crate::settings::SETTINGS_COLUMN_MAX + 0.5, "{column:?} in {page:?}");
    let left = f32::from(column.origin.x - page.origin.x);
    let right = f32::from((page.origin.x + page.size.width) - (column.origin.x + column.size.width));
    assert!((left - right).abs() < 1.0, "centred: {left} vs {right}");
    // Narrow: the column is the page, never past it.
    vc.simulate_resize(gpui::size(gpui::px(760.), gpui::px(700.)));
    vc.draw(gpui::point(gpui::px(0.), gpui::px(0.)), gpui::size(gpui::px(760.), gpui::px(700.)), |_, _| {
        baaz.clone().into_any_element()
    });
    let page = vc.debug_bounds("skills-page").expect("the Skills page draws narrow");
    let column = vc.debug_bounds("skills-column").expect("the Skills column draws narrow");
    assert!(column.size.width <= page.size.width + gpui::px(0.5), "{column:?} in {page:?}");
    assert!(column.origin.x >= page.origin.x - gpui::px(0.5));
    restore_state(state);
}

/// Settings › Providers' "New sessions start in" picker writes the same
/// default the connect footer does: `provider.json`, and the window's
/// own pick (the tracker sent them to a control
/// Settings did not have).
#[gpui::test]
fn the_settings_default_provider_picker_writes_provider_json(cx: &mut gpui::TestAppContext) {
    use aui::screens::ConnectIntent;
    let state = hermetic_state("settings-default-provider");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    vc.update(|window, cx| {
        baaz.update(cx, |h, cx| {
            h.args.login = crate::LoginSample::SignedIn;
            h.apply_login_sample(window, cx);
            h.open_settings_page("providers", cx);
        })
    });
    // The picker's menu is the page's own; a pick reaches the root as
    // an event, delivered when the update that emitted it ends.
    let page = vc.update(|_, cx| baaz.read(cx).settings_page.clone());
    let menu_open = |vc: &mut gpui::VisualTestContext| vc.update(|_, cx| page.read(cx).default_menu_open(cx));
    vc.update(|_, cx| page.update(cx, |page, cx| page.default_provider_intent(ConnectIntent::ToggleDefaultMenu, cx)));
    assert!(menu_open(vc), "the chip opens its menu");
    vc.update(|_, cx| page.update(cx, |page, cx| page.default_provider_intent(ConnectIntent::SetDefault(aui_icons::Provider::Codex), cx)));
    assert!(!menu_open(vc), "a pick closes it");
    assert_eq!(vc.update(|_, cx| baaz.read(cx).new_provider(cx).to_owned()), "codex");
    vc.update(|_, cx| page.update(cx, |page, cx| page.default_provider_intent(ConnectIntent::ToggleDefaultMenu, cx)));
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.open_settings_page("general", cx)));
    assert!(!menu_open(vc), "leaving the page closes the menu");
    // The pick is written off the UI thread; the quit's flush lands it.
    crate::store::flush_all();
    let stored = std::fs::read_to_string(state.2.join("provider.json")).expect("provider.json written");
    assert!(stored.contains("\"codex\""), "{stored}");
    assert_eq!(crate::providers::read_last_provider(), Some(crate::providers::ProviderId::Codex));
    // The page draws with the group (the picker, or the
    // nothing-connected line when no provider is Connected here).
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.open_settings_page("providers", cx)));
    draw_shell(&mut *vc, &baaz);
    restore_state(state);
}

/// The P7 import scan behind Settings › Providers' card line never runs
/// on the UI thread: opening the page only starts it on the background
/// executor, drawing the page reads the cache and never scans, and the
/// plan lands when the executor runs (1.7 s cold over the owner's 3.6 GB
/// `~/.claude`; the 2026-10-31 hang was on Settings).
#[gpui::test]
fn the_import_scan_never_runs_on_the_ui_thread(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("import-scan-thread");
    let owner = state.2.join("owner-home");
    crate::import::write_fixture_home(&owner, 30, 3, 0);
    let old_owner = std::env::var_os("BAAZ_IMPORT_OWNER_HOME");
    std::env::set_var("BAAZ_IMPORT_OWNER_HOME", &owner);
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let baaz = boot_signed_in(vc, &state.2);
    vc.run_until_parked();
    vc.update(|_, cx| {
        baaz.update(cx, |h, cx| {
            h.import.cache = None;
            h.import.scanning = false;
            h.open_settings_page("providers/claude-code", cx);
            assert!(h.import.scanning, "opening the page starts the scan");
            assert!(h.import.cache.is_none(), "the scan did not run inline on the UI thread");
        })
    });
    draw_shell(&mut *vc, &baaz);
    assert!(vc.update(|_, cx| baaz.read(cx).import.cache.is_none()), "drawing the page never scans");
    vc.run_until_parked();
    let offered = vc.update(|_, cx| {
        baaz.read(cx).import.cache.as_ref().map(|cache| cache.plan.sessions.len())
    });
    assert!(offered.is_some_and(|n| n > 0), "the background scan landed a plan: {offered:?}");
    match old_owner {
        Some(value) => std::env::set_var("BAAZ_IMPORT_OWNER_HOME", value),
        None => std::env::remove_var("BAAZ_IMPORT_OWNER_HOME"),
    }
    restore_state(state);
}

/// The Settings nav's "← Back" row sits below the sidebar column's
/// chrome row and its line, the list inset down (once it drew half
/// under the top bar's shade, owner screenshot 2026-10-31; the flat shell
/// has no shade).
#[gpui::test]
fn the_settings_back_row_clears_the_top_bar(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("settings-back-top");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    vc.update(|window, cx| {
        baaz.update(cx, |h, cx| {
            h.args.login = crate::LoginSample::SignedIn;
            h.apply_login_sample(window, cx);
            h.open_settings_page("general", cx);
        })
    });
    draw_shell(&mut *vc, &baaz);
    let back = vc.debug_bounds("settings-back").expect("the Back row draws");
    let row_h = vc.update(|_, cx| {
        use aui_tokens::ActiveAui as _;
        f32::from(cx.aui().metrics.header)
    });
    let clear = row_h + crate::settings::SETTINGS_NAV_TOP;
    assert!(
        f32::from(back.origin.y) >= clear - 0.5,
        "Back starts the list inset ({}) below the chrome row and its line ({row_h}): {back:?}",
        crate::settings::SETTINGS_NAV_TOP
    );
    restore_state(state);
}

/// The Settings → Browser page draws — the dispatch lands on
/// the new page with its Tabs, Search, Downloads and Chromium rows.
#[gpui::test]
fn settings_browser_page_draws_its_rows(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("settings-browser-page");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let baaz = boot_signed_in(vc, &state.2);
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.open_settings_page("browser", cx)));
    assert_eq!(
        vc.update(|_, cx| baaz.read(cx).settings_section(cx)),
        "browser",
        "settings:browser normalises onto the Browser page"
    );
    draw_shell(&mut *vc, &baaz);
    assert!(vc.debug_bounds("settings-search-engine").is_some(), "the engine choice draws");
    assert!(vc.debug_bounds("settings-downloads-change").is_some(), "the Change row draws");
    // The Chromium row shows only where the engine loads `chrome://`
    // pages (the `cef` backend) — anywhere else it hides.
    if cfg!(feature = "cef") {
        assert!(vc.debug_bounds("settings-browser-chromium").is_some(), "the Chromium row draws");
    } else {
        assert!(vc.debug_bounds("settings-browser-chromium").is_none(), "no Chromium row without the engine");
    }
    restore_state(state);
}

/// B2a-H6b: the Chromium row leaves Settings for Browse and shows
/// `chrome://settings` in a person tab — selecting the existing tab
/// when one already shows it instead of opening another.
#[gpui::test]
fn chromium_row_opens_its_settings_tab(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("chromium-row-tab");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let baaz = boot_signed_in(vc, &state.2);
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.open_settings_page("browser", cx)));
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.open_chromium_settings(window, cx)));
    vc.update(|_, cx| {
        let harness = baaz.read(cx);
        assert!(!harness.settings_open(cx), "the row leaves Settings");
        assert_eq!(crate::layout::Layout::get(cx).mode, crate::layout::Mode::Browse, "the row lands in Browse");
        let id = harness.browser.read(cx).browse_centre_shown(cx).expect("a tab shows");
        let url = harness.browser.read(cx).tabs.get(id).map(|tab| tab.url.clone()).unwrap_or_default();
        assert_eq!(url, "chrome://settings", "the new tab loads Chromium's settings");
    });
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.open_chromium_settings(window, cx)));
    vc.update(|_, cx| {
        let harness = baaz.read(cx);
        let space = harness.browser.read(cx).browse_space();
        let settings_tabs: Vec<crate::browser::TabId> = harness
            .browser
            .read(cx)
            .tabs
            .person_tabs(space.as_deref())
            .iter()
            .filter(|tab| tab.url == crate::settings::CHROMIUM_SETTINGS_URL)
            .map(|tab| tab.id)
            .collect();
        assert_eq!(settings_tabs.len(), 1, "reopening selects the existing tab instead of opening another");
        assert_eq!(
            harness.browser.read(cx).browse_centre_shown(cx),
            Some(settings_tabs[0]),
            "the existing tab shows"
        );
    });
    restore_state(state);
}

/// B2a-H4d(6): blur only ends editing — never moves focus. With the
/// address open, moving focus elsewhere (which blurs the input) drops
/// the field and leaves focus where the user put it, instead of
/// handing it back to the page.
#[gpui::test]
fn blur_ends_editing_without_moving_focus(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let state = hermetic_state("blur-no-steal");
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.set_mode(crate::layout::Mode::Browse, window, cx)));
    vc.update(|window, cx| {
        baaz.update(cx, |h, cx| {
            h.ensure_browse_tab(window, cx);
            h.browse_centre_page(window, cx).expect("the centre builds its page");
            h.focus_browse_address_with("https://example.com", window, cx);
            // The page held the keyboard: a restore would hand focus
            // back to it — blur must not.
            h.browser.update(cx, |browser, _| browser.address.browse_address_page_focus = true);
        })
    });
    // A blur only ends the edit while the window is key (a blur from
    // the keyboard leaving for one of Baaz's own page windows does not).
    vc.update(|window, _| window.activate_window());
    vc.run_until_parked();
    // The input's own blur — exactly what a click on something
    // focusable delivers — through the real subscription arm.
    let held = vc.update(|window, cx| {
        baaz.update(cx, |h, cx| {
            let input = h.browser.read(cx).address.browse_address.clone().expect("the field is open");
            let held = window.focused(cx);
            input.update(cx, |_, cx| cx.emit(gpui_kit::base::input::InputEvent::Blur));
            held
        })
    });
    vc.run_until_parked();
    vc.update(|window, cx| {
        let h = baaz.read(cx);
        assert!(h.browser.read(cx).address.browse_address.is_none(), "blur ends the edit");
        assert_eq!(
            window.focused(cx),
            held,
            "blur never moves focus: whatever held it keeps it"
        );
    });
    restore_state(state);
}

/// B2a-H4d(7): selecting a sidebar tab moves the selection first, then
/// leaves the address — so focus lands on the newly shown page (or the
/// root), never the old page.
#[gpui::test]
fn select_leaves_the_address_onto_the_new_page(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let state = hermetic_state("select-new-page");
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.set_mode(crate::layout::Mode::Browse, window, cx)));
    let (first, second) = vc.update(|_, cx| {
        baaz.update(cx, |h, cx| {
            h.ensure_tabs_loaded(cx);
            let space = h.browser.read(cx).browse_space();
            let first = h.browser.update(cx, |browser, _| browser.tabs.open(space.clone(), crate::browser::Owner::Person, "https://first.example/", None));
            let second = h.browser.update(cx, |browser, _| browser.tabs.open(space, crate::browser::Owner::Person, "https://second.example/", None));
            h.browser.update(cx, |browser, cx| browser.tabs_changed(cx));
            (first, second)
        })
    });
    vc.update(|window, cx| {
        baaz.update(cx, |h, cx| {
            h.select_browse_sidebar_tab(first, window, cx);
            h.focus_browse_address_with("https://first.example/", window, cx);
            // The old page held the keyboard: leaving restores to a
            // page — which must be the newly shown one.
            h.browser.update(cx, |browser, _| browser.address.browse_address_page_focus = true);
        })
    });
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.select_browse_sidebar_tab(second, window, cx)));
    vc.update(|window, cx| {
        let h = baaz.read(cx);
        assert_eq!(h.browser.read(cx).browse_centre_shown(cx), Some(second), "the selection moved");
        assert!(h.browser.read(cx).address.browse_address.is_none(), "selecting leaves the address");
        let new_page = h.browse_centre_state(cx).expect("the new page exists");
        assert_eq!(
            window.focused(cx),
            Some(new_page.read(cx).focus_handle().clone()),
            "focus lands on the newly shown page, never the old one"
        );
        assert_ne!(first, second, "the test selected a different tab");
    });
    restore_state(state);
}


/// B7fix2: a rename inside the debounce window survives on disk.
/// Newest wins: the debounced write serialises the CURRENT overrides
/// at fire time, and the synchronous rename cancels the armed
/// generation — so no stale snapshot ever lands over it.
#[gpui::test]
fn rename_within_the_debounce_window_survives_on_disk(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("rename-beats-debounce");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    open_test_session(&mut *vc, &baaz, &state.2);
    // Arm the debounced pane save, then rename inside its window: the
    // rename writes synchronously and supersedes the armed write.
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.show_right(crate::layout::RightKind::Changes, cx)));
    vc.update(|_, cx| {
        baaz.update(cx, |h, cx| {
            h.set_override("s-1", |meta| meta.name = Some("Renamed".to_owned()), cx)
        })
    });
    // Past the store's 750 ms delay (real time: the store's writer is
    // a thread, not the test executor), then whatever is still queued
    // lands.
    std::thread::sleep(std::time::Duration::from_millis(850));
    crate::sessions::flush();
    for _ in 0..10 {
        vc.run_until_parked();
    }
    let disk = crate::sessions::read();
    assert_eq!(
        disk.get("s-1").and_then(|meta| meta.name.clone()),
        Some("Renamed".to_owned()),
        "the rename inside the debounce window survives on disk"
    );
    assert!(
        disk.get("s-1").and_then(|meta| meta.right.clone()).is_some_and(|right| right.open),
        "the debounced pane state still lands alongside the rename"
    );
    restore_state(state);
}

/// A session switch hands the outgoing session's pending pane state to
/// the database writer and goes on: it never waits on the writer (which
/// may be busy with a list snapshot or a checkpoint). The writer runs
/// jobs in order, so the state still lands before anything read after.
#[gpui::test]
fn a_switch_queues_the_pending_pane_state_without_waiting(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("switch-no-wait");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    open_test_session(&mut *vc, &baaz, &state.2);
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.show_right(crate::layout::RightKind::Changes, cx)));
    let waits = vc.update(|_, cx| {
        baaz.update(cx, |h, cx| {
            let before = baaz_core::db::waits_here();
            h.restore_right_for_session("s-1", cx);
            baaz_core::db::waits_here() - before
        })
    });
    assert_eq!(waits, 0, "the switch queued the pane state and went on");
    assert!(
        crate::db::read(crate::db::path(), |opened| {
            opened.conn.query_row(
                "SELECT json_extract(right_state, '$.open') FROM session WHERE provider_session_id = ?1 AND has_meta = 1",
                ["s-1"], |row| row.get::<_, bool>(0),
            ).unwrap_or(false)
        }).unwrap_or(false),
        "a read after the switch sees the pane state the switch queued"
    );
    restore_state(state);
}

#[gpui::test]
fn browse_tab_actions_select_move_close_and_reopen(cx: &mut gpui::TestAppContext) {
    use super::*;
    let state = hermetic_state("browse-tab-actions");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let (baaz, vc) = cx.add_window_view(|window, cx| {
        Harness::new(crate::Args::test(&state.2), crate::runtime::CaptureToken::default(), window, cx)
    });
    sign_in(vc, &baaz);
    vc.update(|window, cx| baaz.update(cx, |h, cx| {
        h.set_mode(crate::layout::Mode::Browse, window, cx);
        for n in 1..=9 {
            h.step_tab_new(&format!("https://example.com/{n}"), window, cx).expect("fixture tab opens");
        }
    }));
    vc.run_until_parked();

    let order = |vc: &mut gpui::VisualTestContext| {
        vc.update(|_, cx| {
            let browser = baaz.read(cx).browser.read(cx);
            browser.tabs.person_tabs(browser.browse_space().as_deref()).into_iter().map(|tab| tab.id).collect::<Vec<_>>()
        })
    };
    let shown = |vc: &mut gpui::VisualTestContext| {
        vc.update(|_, cx| baaz.read(cx).browser.read(cx).browse_centre_shown(cx))
    };
    let tabs = order(vc);
    let actions: [Box<dyn gpui::Action>; 9] = [
        Box::new(BrowseTab1), Box::new(BrowseTab2), Box::new(BrowseTab3),
        Box::new(BrowseTab4), Box::new(BrowseTab5), Box::new(BrowseTab6),
        Box::new(BrowseTab7), Box::new(BrowseTab8), Box::new(BrowseTabLast),
    ];
    let last = *tabs.last().expect("tabs are open");
    for (action, expected) in actions.into_iter().zip(tabs[..8].iter().copied().chain([last])) {
        vc.update(|window, cx| window.dispatch_action(action, cx));
        assert_eq!(shown(vc), Some(expected), "the window action selects its slot");
    }

    vc.dispatch_action(MoveBrowseTabUp);
    let mut moved = tabs.clone();
    let len = moved.len();
    moved.swap(len - 2, len - 1);
    assert_eq!(order(vc), moved, "move up changes the display order");
    assert_eq!(shown(vc), Some(last), "moving keeps the selected page");
    vc.dispatch_action(MoveBrowseTabDown);
    assert_eq!(order(vc), tabs, "move down puts the tab back");

    vc.dispatch_action(CloseBrowseTab);
    assert!(!order(vc).contains(&last), "close removes the selected tab");
    assert_ne!(shown(vc), Some(last));
    vc.dispatch_action(ReopenBrowseTab);
    assert_eq!(order(vc), tabs, "reopen restores the closed tab's identity");
    assert_eq!(shown(vc), Some(last));
    restore_state(state);
}

#[gpui::test]
fn menu_quit_leaves_shutdown_to_the_hook(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("menu-quit");
    cx.update(|cx| {
        aui::init(aui_tokens::ThemeKind::Dark, cx);
        super::set_menus(cx);
    });
    let (root, vc) = cx.add_window_view(|window, cx| {
        let baaz = cx.new(|cx| Harness::new(crate::Args::test(&state.2), crate::runtime::CaptureToken::default(), window, cx));
        gpui_kit::component::Root::new(baaz, window, cx)
    });
    let baaz = vc.update(|_, cx| root.read(cx).view().clone().downcast::<Harness>().expect("shell"));
    open_test_session(vc, &baaz, &state.2);
    let runtime = runtime_of(&baaz, vc);
    vc.update(|_, cx| runtime.update(cx, |rt, _| {
        let mut goal = baaz_core::goals::Goal::new(
            "s-1", "echo", "The README includes a setup guide", None, false,
            baaz_core::goals::limits_for(provider::BillingMode::Subscription),
            crate::clock::now_ms() as i64,
        );
        goal.count_turn(1200);
        rt.delegation.goal = Some(goal);
    }));

    // The test platform's quit is a no-op, so any cancellation here
    // came from the menu handler itself, before the shutdown hook.
    vc.dispatch_action(super::QuitApp);
    let shut_down_early = vc.update(|_, cx| {
        baaz.read(cx).open_state.provider_opens_cancelled.load(std::sync::atomic::Ordering::SeqCst)
    });
    assert!(!shut_down_early, "menu dispatch must leave lane shutdown to the app-quit hook");
    cx.update(|cx| cx.on_app_quit(|cx| {
        super::quit_sequence(cx);
        async {}
    }).detach());
    cx.quit();

    let goal = crate::db::call(crate::db::path(), |opened| {
        baaz_core::db::goals::load(&opened.conn, "s-1").expect("read active goal")
    }).flatten().expect("quit stored the goal");
    assert_eq!(goal.seen_tokens, 1200, "quit stores the tokens the active goal had counted");
    restore_state(state);
}

/// B7fix2: quitting flushes the pending pane save. The toggle arms the
/// debounced write and stores nothing synchronously; the quit and
/// window-close paths land it through `flush_stores`, so the pane
/// survives a Cmd-Q inside the 750 ms window.
#[gpui::test]
fn quit_flushes_the_pending_pane_save(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("quit-flush");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    open_test_session(&mut *vc, &baaz, &state.2);
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.show_right(crate::layout::RightKind::Changes, cx)));
    assert!(
        !crate::sessions::stored(),
        "the toggle itself still writes nothing synchronously"
    );
    super::flush_stores();
    assert_eq!(
        crate::sessions::read().get("s-1").and_then(|meta| meta.right.clone()),
        Some(crate::sessions::RightState {
            open: true,
            kind: crate::layout::RightKind::Changes,
            files_preview: None,
            files_selected: None,
            files_expanded: Vec::new(),
            lower: None,
            split: None,
        }),
        "quitting lands the pending pane state on disk"
    );
    restore_state(state);
}

/// The hero carries no provider control — the picker lives in the
/// composer's action row now (the hero switcher was an accident of an
/// underspecified brief, never the design). Draws both empty states (a
/// project with no session open, and no project at all) and asserts the
/// picker left no measured bounds in either.
///
/// The absence assert reads `debug_bounds("provider-picker")`, which only
/// ever holds entries for elements with an explicit `.debug_selector()`.
/// The deleted picker had one, so a reintroduction in this file's house
/// style would trip it. The hero buttons cannot serve as the "something
/// drew" guard the same way: aui's `button()` sets an element id, which
/// gpui does not record bounds for, so probing either hero button id
/// always misses even when the hero draws perfectly. The guard below
/// instead pins the live state to the signed-in empty state (where
/// `render` deterministically takes the `render_no_session` branch),
/// proves a frame painted, and proves the shell's own frame logic ran
/// against that state via the window title — a run that rendered nothing
/// at all fails here rather than passing the picker assert vacuously.
#[gpui::test]
fn hero_has_no_provider_picker(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("hero-no-provider-picker");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    for no_project in [false, true] {
        let (baaz, vc) = cx.add_window_view(|window, cx| {
            let mut args = crate::Args::test(&state.2);
            args.no_project = no_project;
            Harness::new(args, crate::runtime::CaptureToken::default(), window, cx)
        });
        // The boot lands on the login screen; the hero only renders in
        // the signed-in shell, so step past it with the sample identity
        // (no child runs behind it — the chrome draws, the wire idles).
        sign_in(vc, &baaz);
        vc.run_until_parked();
        // A resize forces a draw; without one no frame settles and the
        // bounds below would miss the picker trivially.
        vc.simulate_resize(gpui::size(gpui::px(900.), gpui::px(800.)));
        vc.run_until_parked();
        // Which hero variant drew is decided by the live project state:
        // `--no-project` boots with nothing adopted (`hero-new`), while
        // the explicit workspace is adopted at boot (`new-session`).
        // Pin the mapping so both arms provably cover their variant.
        let (signed_in, no_session, has_project, expected_title) = vc.update(|_, cx| {
            let h = baaz.read(cx);
            (matches!(h.auth, super::Auth::SignedIn(_)), h.active.is_none(), h.current_project(cx).is_some(), h.window_title(cx))
        });
        assert!(signed_in, "the shell never signed in (no_project={no_project})");
        assert!(no_session, "a session opened on its own (no_project={no_project})");
        assert_eq!(
            has_project, !no_project,
            "expected the {no_project} arm to land on the other hero variant"
        );
        // A frame painted since the resize: an empty quad list means the
        // window never drew and the picker assert below would be vacuous.
        let painted = vc.update(|window, _| window.painted_quads().len());
        assert!(painted > 0, "the window painted nothing (no_project={no_project})");
        // The shell's lifecycle ran against the live state: the title is
        // only written by the window's own sync (`sync_window_title`), so
        // a matching title proves the boot above settled.
        assert_eq!(
            vc.window_title().as_deref(),
            Some(expected_title.as_str()),
            "no frame settled on the signed-in empty state (no_project={no_project})"
        );
        assert!(
            vc.debug_bounds("provider-picker").is_none(),
            "the hero still draws a provider picker (no_project={no_project})"
        );
    }
    restore_state(state);
}

/// A 2,000-char first message titles the local row — and the header
/// title reads the same row — with at most one 80-char line each. The
/// first-send insert site clamps the prompt on the way in, and the
/// header clamps whatever the row carries.
#[gpui::test]
fn a_two_thousand_char_first_message_yields_short_row_and_header_titles(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("long-title");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let (baaz, vc) = cx.add_window_view(|window, cx| {
        Harness::new(crate::Args::test(&state.2), crate::runtime::CaptureToken::default(), window, cx)
    });
    let long = "w".repeat(2000);
    vc.update(|_, cx| {
        baaz.update(cx, |h, cx| {
            h.session_list.update(cx, |list, _| {
                list.sessions.push(crate::sidebar::local_started_row(
                    "s-long",
                    crate::sidebar::one_line(&long),
                    None,
                    None,
                    crate::clock::now_local(),
                ));
            });
            h.session_list.update(cx, |list, _| list.sessions_loaded = true);
            h.session_list.update(cx, |list, _| list.index_loaded = true);
            h.invalidate_list(cx);
        })
    });
    let (row_len, head_len) = vc.update(|_, cx| {
        let h = baaz.read(cx);
        let row = h.session_list.read(cx).sessions.iter().find(|e| e.id == "s-long").expect("the row");
        let head = h.collapsed_head_label("s-long", cx).expect("the header title");
        (row.label.chars().count(), head.chars().count())
    });
    assert!(row_len <= 80, "row title is {row_len} chars");
    assert!(head_len <= 80, "header title is {head_len} chars");
    restore_state(state);
}

/// `show_right` opens each of the four kinds, closes the pane when
/// called with the kind already showing, and switches kinds without
/// closing — all with no session open.
#[gpui::test]
fn show_right_opens_each_kind_and_closes_the_current_one(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("show");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    assert!(vc.update(|_, cx| baaz.read(cx).active.is_none()), "no session is open");
    for kind in crate::layout::RightKind::ALL {
        vc.update(|_, cx| baaz.update(cx, |h, cx| h.show_right(kind, cx)));
        assert!(
            vc.update(|_, cx| crate::layout::Layout::get(cx).right_open),
            "{kind:?} opens the pane"
        );
        assert_eq!(vc.update(|_, cx| crate::layout::Layout::get(cx).right_kind), Some(kind));
        // The same kind again closes the pane, keeping the kind so a
        // later reopen restores it.
        vc.update(|_, cx| baaz.update(cx, |h, cx| h.show_right(kind, cx)));
        assert!(
            !vc.update(|_, cx| crate::layout::Layout::get(cx).right_open),
            "{kind:?} again closes the pane"
        );
        assert_eq!(vc.update(|_, cx| crate::layout::Layout::get(cx).right_kind), Some(kind));
        assert!(vc.update(|_, cx| baaz.read(cx).active.is_none()), "show_right never opens a session");
    }
    // A different kind while open switches without closing.
    vc.update(|_, cx| {
        baaz.update(cx, |h, cx| h.show_right(crate::layout::RightKind::Files, cx))
    });
    vc.update(|_, cx| {
        baaz.update(cx, |h, cx| h.show_right(crate::layout::RightKind::Changes, cx))
    });
    assert!(vc.update(|_, cx| crate::layout::Layout::get(cx).right_open));
    assert_eq!(
        vc.update(|_, cx| crate::layout::Layout::get(cx).right_kind),
        Some(crate::layout::RightKind::Changes)
    );
    restore_state(state);
}

/// `select_right` opens the pane on each of the three kinds and
/// never closes it — not even when asked twice for the kind already
/// showing (what a header tab click does), and never opening a session.
#[gpui::test]
fn select_right_opens_each_kind_and_never_closes(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("select");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    assert!(vc.update(|_, cx| baaz.read(cx).active.is_none()), "no session is open");
    for kind in crate::layout::RightKind::ALL {
        vc.update(|_, cx| baaz.update(cx, |h, cx| h.select_right(kind, cx)));
        assert!(
            vc.update(|_, cx| crate::layout::Layout::get(cx).right_open),
            "{kind:?} opens the pane"
        );
        assert_eq!(vc.update(|_, cx| crate::layout::Layout::get(cx).right_kind), Some(kind));
        // The same kind again keeps the pane open on that kind.
        vc.update(|_, cx| baaz.update(cx, |h, cx| h.select_right(kind, cx)));
        assert!(
            vc.update(|_, cx| crate::layout::Layout::get(cx).right_open),
            "{kind:?} again must not close the pane"
        );
        assert_eq!(vc.update(|_, cx| crate::layout::Layout::get(cx).right_kind), Some(kind));
        assert!(vc.update(|_, cx| baaz.read(cx).active.is_none()), "select_right never opens a session");
    }
    restore_state(state);
}

/// An agent's screenshot clicked while the pane
/// shows the Page opens on its own screen: the pane leaves the Page for
/// Files and the image view is pushed there, never under the page.
#[gpui::test]
fn a_screenshot_opens_off_the_page(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("shot");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    let shot = state.2.join("shot-01.png");
    image::RgbaImage::new(4, 3).save(&shot).expect("a picture");
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.select_right(crate::layout::RightKind::Browser, cx)));
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.show_image(shot.clone(), cx)));
    assert_eq!(vc.update(|_, cx| crate::layout::Layout::get(cx).right_kind), Some(crate::layout::RightKind::Files), "off the Page");
    let files = crate::right::screen_index(crate::layout::RightKind::Files);
    let pushed = vc.update(|_, cx| {
        let pane = baaz.read(cx).right_pane.read(cx);
        (matches!(pane.cache.pushed.get(files), Some(crate::right_views::Pushed::Image(image)) if image.path == shot), pane.cache.pushed.contains(crate::right::screen_index(crate::layout::RightKind::Browser)))
    });
    assert_eq!(pushed, (true, false), "the image view on Files, nothing pushed under the Page");
    restore_state(state);
}

/// the tab row carries Changes · Files · Page · Terminal, each id
/// parsing back to its kind and sitting at its strip index, the active
/// one lit; Tasks joins them while it shows or the session has tasks, and
/// Desktop while it shows or the session's agent used another app.
/// Browse only: Sessions has no tab row.
#[test]
fn the_tab_row_maps_to_the_kinds() {
    use crate::layout::RightKind;
    let tabs = crate::right::pane_tab_list(RightKind::Files, false, false);
    assert_eq!(tabs.len(), 4, "Changes, Files, Page, Terminal — no more without an open file, tasks or another app");
    let with_tasks = crate::right::pane_tab_list(RightKind::Tasks, true, false);
    for (index, tab) in with_tasks.iter().enumerate() {
        let kind = RightKind::parse(&tab.id).unwrap_or_else(|| panic!("tab {:?} parses back to no kind", tab.id));
        assert_eq!(crate::right::screen_index(kind), index, "tab {:?} sits at its own index", tab.id);
        assert_eq!(kind.label(), tab.label.as_ref(), "tab {:?} is labelled as its kind", tab.id);
        assert_eq!(tab.active, kind == RightKind::Tasks);
    }
    assert_eq!(with_tasks.iter().map(|t| t.label.as_ref()).collect::<Vec<_>>(), ["Changes", "Files", "Page", "Terminal", "Tasks"]);
    assert_eq!(tabs.iter().map(|t| t.label.as_ref()).collect::<Vec<_>>(), ["Changes", "Files", "Page", "Terminal"]);
    assert!(!with_tasks.iter().any(|tab| tab.closable), "the views' tabs are fixed");
    let with_desktop = crate::right::pane_tab_list(RightKind::Desktop, false, true);
    assert_eq!(with_desktop.iter().map(|t| t.label.as_ref()).collect::<Vec<_>>(), ["Changes", "Files", "Page", "Terminal", "Desktop"]);
    assert!(with_desktop.last().is_some_and(|tab| tab.active && RightKind::parse(&tab.id) == Some(RightKind::Desktop)));
}

/// A true maximise: Maximise fills the window right
/// of the sidebar without touching the divider's width, Restore gives
/// the chat back, and every way out leaves it — ✕ / ⌘⌥B, ⌃` taking the
/// pane's terminal away, Browse, picking a session — so no state hides
/// the chat with no way back. Settings hides it and hands it back.
#[gpui::test]
fn maximise_fills_restores_and_every_exit_leaves_it(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("maximise");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    use crate::layout::{Layout, RightKind};
    let maximised = |vc: &mut gpui::VisualTestContext| vc.update(|_, cx| Layout::get(cx).right_maximised);
    let fills = |vc: &mut gpui::VisualTestContext| vc.update(|_, cx| baaz.read(cx).right_fills(cx));
    let toggle = |vc: &mut gpui::VisualTestContext| vc.update(|window, cx| baaz.update(cx, |h, cx| h.toggle_right_maximised(window, cx)));
    // Tests run side by side and swap `BAAZ_STATE_DIR`, so the layout
    // read at boot may be another test's: start from a known one.
    vc.update(|_, cx| Layout::stage(cx, |l| {
        l.mode = crate::layout::Mode::Sessions;
        l.right_open = false;
        l.sidebar_open = true;
    }));

    // With the pane closed there is nothing to maximise.
    toggle(vc);
    assert!(!maximised(vc), "a closed pane is never maximised");

    // Open, maximise, restore: the divider keeps its own width.
    vc.update(|_, cx| baaz.update(cx, |h, cx| {
        h.right_pane.update(cx, |pane, _| pane.resize.width = 515.0);
        h.select_right(RightKind::Changes, cx);
    }));
    toggle(vc);
    assert!(maximised(vc) && fills(vc), "Maximise fills");
    let shown = vc.update(|_, cx| baaz.read(cx).shown_right_width(1600.0, cx));
    let sidebar = vc.update(|_, cx| baaz.read(cx).sidebar_width(cx));
    assert_eq!(shown, 1600.0 - sidebar, "everything right of the open sidebar");
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.toggle_sidebar(cx)));
    assert!(fills(vc), "the sidebar keeps its own state; the pane still fills");
    assert_eq!(vc.update(|_, cx| baaz.read(cx).shown_right_width(1600.0, cx)), 1600.0, "the whole window, sidebar closed");
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.toggle_sidebar(cx)));
    // Picking another screen keeps it.
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.select_right(RightKind::Files, cx)));
    assert!(fills(vc), "another screen stays maximised");
    toggle(vc);
    assert!(!maximised(vc), "Restore");
    assert_eq!(vc.update(|_, cx| baaz.read(cx).right_width(cx)), 515.0, "the pane's own width back");
    assert_eq!(vc.update(|_, cx| baaz.read(cx).shown_right_width(1600.0, cx)), 515.0);

    // ✕ (and ⌘⌥B, the same toggle) leaves it; the next open is beside the chat.
    toggle(vc);
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.toggle_right(cx)));
    assert!(!maximised(vc), "✕ leaves it");
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.toggle_right(cx)));
    assert!(vc.update(|_, cx| Layout::get(cx).right_open) && !fills(vc), "reopened beside the chat");

    // Settings hides the pane without closing it: maximise waits under
    // the page and comes back on exit. No toggle while the page is up.
    toggle(vc);
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.open_settings(0, cx)));
    assert!(!fills(vc), "Settings shows its page, not the pane");
    toggle(vc);
    assert!(maximised(vc), "no maximise toggle under Settings");
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.close_settings(cx)));
    assert!(fills(vc), "back to the maximised pane");

    // Browse leaves it, and Sessions gets its pane back beside the chat.
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.set_mode(crate::layout::Mode::Browse, window, cx)));
    assert!(!maximised(vc), "Browse leaves it");
    toggle(vc);
    assert!(!maximised(vc), "no maximise in Browse");
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.set_mode(crate::layout::Mode::Sessions, window, cx)));
    assert!(vc.update(|_, cx| Layout::get(cx).right_open) && !fills(vc), "Sessions' pane back, beside the chat");

    // ⌃` taking a top Terminal out of the pane closes it, and leaves it.
    vc.update(|window, cx| baaz.update(cx, |h, cx| {
        Layout::stage(cx, |l| l.seat_terminal_in_pane());
        h.toggle_right_maximised(window, cx);
    }));
    assert!(fills(vc));
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.toggle_terminal(window, cx)));
    assert!(!vc.update(|_, cx| Layout::get(cx).right_open), "the terminal took the pane with it");
    assert!(!maximised(vc), "a pane that closed is not maximised");

    // Picking a session (any activation restores its pane) leaves it,
    // even when that session's pane stands open too.
    vc.update(|_, cx| baaz.update(cx, |h, cx| {
        h.select_right(RightKind::Changes, cx);
        h.set_override("s-1", |meta| meta.right = Some(crate::sessions::RightState { open: true, kind: RightKind::Changes, ..Default::default() }), cx);
    }));
    toggle(vc);
    assert!(fills(vc));
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.restore_right_for_session("s-1", cx)));
    assert!(vc.update(|_, cx| Layout::get(cx).right_open), "that session's pane stands open");
    assert!(!maximised(vc), "picking a session shows its chat");

    // Never written to layout.json (baaz-core's and `layout`'s round
    // trips pin the file itself; the live value serialises without it).
    toggle(vc);
    let text = vc.update(|_, cx| serde_json::to_string(Layout::get(cx)).unwrap());
    assert!(!text.to_lowercase().contains("maxim"), "a relaunch opens with the chat in view: {text}");
    restore_state(state);
}

/// The right pane belongs to each session and a switch restores it
/// without animating. A shows Changes while B shows Browser; every switch restores the shown
/// session's pane (B first shows it closed); a restart restores from
/// the store; the restore arms the pane's `snap` for exactly one frame while
/// user toggles never arm it; a new session starts closed; Files
/// previews are per session too.
#[gpui::test]
fn the_right_pane_is_per_session_and_restores_without_animating(cx: &mut gpui::TestAppContext) {
    use gpui::prelude::*;
    let state = hermetic_state("right-per-session");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    // The shell (and its snap-consuming frame) only renders signed in.
    sign_in(vc, &baaz);
    std::fs::write(state.2.join("Cargo.toml"), "[package]\n").expect("preview fixture");
    // Small helpers as macros: closures would all borrow `vc` mutably
    // and refuse to coexist.
    macro_rules! open_session {
        ($id:expr) => {
            vc.update(|window, cx| baaz.update(cx, |h, cx| h.resume($id.to_owned(), window, cx)))
        };
    }
    macro_rules! show {
        ($kind:expr) => {
            vc.update(|_, cx| baaz.update(cx, |h, cx| h.show_right($kind, cx)))
        };
    }
    macro_rules! pane {
        () => {
            vc.update(|_, cx| {
                let h = baaz.read(cx);
                (crate::layout::Layout::get(cx).right_open, crate::layout::Layout::get(cx).right_kind, h.right_pane.read(cx).snap)
            })
        };
    }
    macro_rules! draw {
        () => {
            vc.draw(
                gpui::point(gpui::px(0.), gpui::px(0.)),
                gpui::size(gpui::px(1440.), gpui::px(900.)),
                |_, _| baaz.clone().into_any_element(),
            )
        };
    }
    // Session A shows Changes; a user change never arms the snap.
    open_session!("sess-a");
    show!(crate::layout::RightKind::Changes);
    assert_eq!(pane!(), (true, Some(crate::layout::RightKind::Changes), false));
    // Switching to B (no stored state) closes the pane, snapped — and
    // one frame consumes the snap.
    open_session!("sess-b");
    assert_eq!(pane!(), (false, Some(crate::layout::RightKind::Changes), true));
    draw!();
    assert!(!vc.update(|_, cx| baaz.read(cx).right_pane.read(cx).snap), "one frame consumes the snap");
    // Browser in B; a user change still does not snap.
    show!(crate::layout::RightKind::Browser);
    assert_eq!(pane!(), (true, Some(crate::layout::RightKind::Browser), false));
    // Back to A: Changes again — open throughout, so no snap. Back to B:
    // Browser again, no snap either.
    open_session!("sess-a");
    assert_eq!(pane!(), (true, Some(crate::layout::RightKind::Changes), false));
    open_session!("sess-b");
    assert_eq!(pane!(), (true, Some(crate::layout::RightKind::Browser), false));
    draw!();
    // Closed to open snaps too: close in B, then return to A.
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.toggle_right(cx)));
    assert_eq!(pane!(), (false, Some(crate::layout::RightKind::Browser), false));
    open_session!("sess-a");
    assert_eq!(pane!(), (true, Some(crate::layout::RightKind::Changes), true));
    draw!();
    assert!(!vc.update(|_, cx| baaz.read(cx).right_pane.read(cx).snap), "one frame consumes the snap");
    // A user toggle after the snap is consumed never re-arms it.
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.toggle_right(cx)));
    assert!(!vc.update(|_, cx| baaz.read(cx).right_pane.read(cx).snap), "a user toggle must still animate");
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.toggle_right(cx)));
    assert_eq!(pane!(), (true, Some(crate::layout::RightKind::Changes), false));
    // A restore arms the snap; a user toggle BEFORE any frame consumes it
    // must still animate (review finding): the toggle disarms it.
    open_session!("sess-b");
    assert_eq!(pane!(), (false, Some(crate::layout::RightKind::Browser), true));
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.toggle_right(cx)));
    assert!(!vc.update(|_, cx| baaz.read(cx).right_pane.read(cx).snap), "a toggle before the frame still animates");
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.toggle_right(cx)));
    open_session!("sess-a");
    draw!();
    // The saved pane survives a restart.
    let disk = crate::sessions::read();
    assert_eq!(
        disk.get("sess-a").and_then(|meta| meta.right.clone()),
        Some(crate::sessions::RightState {
            open: true,
            kind: crate::layout::RightKind::Changes,
            files_preview: None,
            files_selected: None,
            files_expanded: Vec::new(),
            lower: None,
            split: None,
        })
    );
    let baaz2 = boot_harness(vc, &state.2);
    vc.update(|window, cx| baaz2.update(cx, |h, cx| h.resume("sess-a".to_owned(), window, cx)));
    assert!(vc.update(|_, cx| crate::layout::Layout::get(cx).right_open), "A restores Changes after restart");
    assert_eq!(
        vc.update(|_, cx| crate::layout::Layout::get(cx).right_kind),
        Some(crate::layout::RightKind::Changes)
    );
    // B stood open on the Page with no page. This run brings it
    // back as it was; after a restart it comes back closed, not empty.
    open_session!("sess-b");
    if !pane!().0 {
        vc.update(|_, cx| baaz.update(cx, |h, cx| h.toggle_right(cx)));
    }
    open_session!("sess-a");
    open_session!("sess-b");
    assert_eq!((pane!().0, pane!().1), (true, Some(crate::layout::RightKind::Browser)));
    let baaz3 = boot_harness(vc, &state.2);
    vc.update(|window, cx| baaz3.update(cx, |h, cx| h.resume("sess-b".to_owned(), window, cx)));
    assert!(!vc.update(|_, cx| crate::layout::Layout::get(cx).right_open), "an empty Page pane does not come back");
    open_session!("sess-a");
    open_session!("sess-b");
    if pane!().0 {
        vc.update(|_, cx| baaz.update(cx, |h, cx| h.toggle_right(cx)));
    }
    open_session!("sess-a");
    // A brand-new session starts closed.
    vc.update(|window, cx| baaz2.update(cx, |h, cx| h.resume("sess-c".to_owned(), window, cx)));
    assert!(!vc.update(|_, cx| crate::layout::Layout::get(cx).right_open), "a new session starts closed");
    // Files previews are per session: A previews Cargo.toml, B nothing.
    open_session!("sess-a");
    show!(crate::layout::RightKind::Files);
    let root =
        vc.update(|_, cx| baaz.read(cx).right_project(cx).map(|(root, _)| root).expect("a project"));
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.with_right_pane(cx, |pane, cx| pane.begin_file_preview_for(&root, "Cargo.toml", cx))));
    macro_rules! previewed {
        () => {
            vc.update(|_, cx| {
                baaz.read(cx).right_pane.read(cx).cache.preview_for(&root).map(|preview| preview.path.clone())
            })
        };
    }
    assert_eq!(previewed!().as_deref(), Some("Cargo.toml"));
    open_session!("sess-b");
    assert_eq!(previewed!(), None, "B previews nothing");
    assert_eq!(pane!(), (false, Some(crate::layout::RightKind::Browser), true));
    open_session!("sess-a");
    assert_eq!(previewed!().as_deref(), Some("Cargo.toml"), "A previews Cargo.toml again");
    restore_state(state);
}

/// The render path performs no I/O. Rendering every kind twice moves
/// neither the git nor the walk counter; the explicit read path moves it,
/// which is what proves the counter is wired to the reads and not dead.
/// This is the test that would have caught the defect: the old `render`
/// ran up to six git subprocesses and a directory walk per frame.
#[gpui::test]
fn right_render_performs_no_io(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("right-pure");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    let dir = std::env::temp_dir().join(format!("baaz-right-pure-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("purity probe dir");
    std::fs::write(dir.join("a.txt"), "a").unwrap();
    let project = Some((dir.clone(), "pure".to_string()));
    crate::right::reset_io_count();
    for kind in crate::layout::RightKind::ALL {
        for _ in 0..2 {
            vc.update(|window, cx| {
                let pane = baaz.read(cx).right_pane.clone();
                let terminal = baaz.read(cx).terminal_dock.clone();
                pane.update(cx, |pane, cx| {
                    let _ = crate::right::render_screen(
                        kind,
                        &pane.cache,
                        project.clone(),
                        &Default::default(),
                        crate::right::BrowserPane { state: None, window: &mut *window, offers: Default::default(), others: &[], asked: false },
                        &terminal,
                        true,
                        400.0,
                        "Muse",
                        &pane.focus,
                        &pane.screen_focus[crate::right::screen_index(kind)],
                        false,
                        false,
                        None,
                        cx,
                    );
                });
            });
        }
    }
    assert_eq!(
        crate::right::io_count(),
        0,
        "rendering the pane must not touch git or the filesystem"
    );
    let snapshot = crate::right::read_snapshot(&dir);
    assert!(
        crate::right::io_count() > 0,
        "the read path must move the counter, or the purity assert above is vacuous"
    );
    assert_eq!(snapshot.root, dir);
    let _ = std::fs::remove_dir_all(&dir);
    restore_state(state);
}

/// The file tree's Refresh action performs a real re-read. Opening the
/// pane on Files requests one through `show_right`, and `refresh_files`
/// — what the pane's Refresh action calls — requests another; both land
/// the listing in the cache after the background task drains.
#[gpui::test]
fn right_refresh_fills_the_cache_off_the_render_path(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("right-refresh");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    vc.update(|_, cx| {
        baaz.update(cx, |harness, cx| harness.show_right(crate::layout::RightKind::Files, cx))
    });
    vc.run_until_parked();
    let root = vc
        .update(|_, cx| baaz.read(cx).right_project(cx).map(|(root, _)| root))
        .expect("the hermetic workspace is adopted at boot");
    let files = vc.update(|_, cx| baaz.read(cx).right_pane.read(cx).cache.files_for(&root));
    assert!(files.is_some(), "the background re-read lands the file listing in the cache");
    crate::right::reset_io_count();
    // Outside any `Harness` update, exactly like the pane's own action
    // dispatch: nesting an entity update inside one panics.
    vc.update(|_, cx| {
        baaz.update(cx, |this, cx| this.refresh_right_now(cx));
    });
    vc.run_until_parked();
    assert!(
        crate::right::io_count() > 0,
        "Refresh re-reads the filesystem instead of toasting that it is not wired"
    );
    assert!(
        vc.update(|_, cx| baaz.read(cx).right_pane.read(cx).cache.files_for(&root)).is_some(),
        "the Refresh re-read lands in the cache too"
    );
    restore_state(state);
}

/// An open preview follows the file. Rewriting the previewed file on
/// disk and running the pane's refresh lands the new bytes — the same
/// background path the 2 s poll takes.
#[gpui::test]
fn right_refresh_reloads_a_previewed_file_rewritten_on_disk(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("right-preview-follows");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    vc.update(|_, cx| {
        baaz.update(cx, |harness, cx| harness.show_right(crate::layout::RightKind::Files, cx))
    });
    vc.run_until_parked();
    let root = vc
        .update(|_, cx| baaz.read(cx).right_project(cx).map(|(root, _)| root))
        .expect("the hermetic workspace is adopted at boot");
    std::fs::write(root.join("note.txt"), "version one\n").unwrap();
    vc.update(|_, cx| baaz.update(cx, |harness, cx| harness.with_right_pane(cx, |pane, cx| pane.begin_file_preview_for(&root, "note.txt", cx))));
    vc.run_until_parked();
    let shows = |vc: &mut gpui::VisualTestContext, baaz: &gpui::Entity<Harness>| {
        vc.update(|_, cx| {
            baaz.read(cx)
                .right_pane
                .read(cx)
                .cache
                .preview_for(&root)
                .and_then(|preview| crate::right::preview_text_shown(&preview).map(str::to_string))
        })
    };
    assert!(
        shows(vc, &baaz).is_some_and(|code| code.contains("version one")),
        "the preview opens on the file's bytes"
    );
    // Rewritten longer, so the size stamp moves even on a coarse-mtime
    // filesystem; the next refresh lands the new bytes.
    std::fs::write(root.join("note.txt"), "version two, rewritten at length\n").unwrap();
    vc.update(|_, cx| baaz.update(cx, |harness, cx| harness.refresh_right_now(cx)));
    vc.run_until_parked();
    assert!(
        shows(vc, &baaz).is_some_and(|code| code.contains("version two")),
        "the refresh reloads the rewritten file into the open preview"
    );
    restore_state(state);
}

/// A link's URL opens the pane on Browser and navigates the fake
/// backend at once — no frame, no window needed for the scripted page.
#[gpui::test]
fn url_links_open_the_browser_pane_and_navigate(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("url-link-browser");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    open_test_session(&mut *vc, &baaz, &state.2);
    let view = vc.update(|_, cx| baaz.read(cx).active.clone().expect("a session"));
    vc.update(|_, cx| {
        baaz.update(cx, |harness, cx| {
            harness.on_session_event(
                view.read(cx).runtime().clone(),
                &crate::session::SessionEvent::OpenUrl {
                    url: "https://example.com/page".to_owned(),
                    external: false,
                },
                cx,
            );
        })
    });
    vc.run_until_parked();
    vc.update(|_, cx| {
        let harness = baaz.read(cx);
        assert!(crate::layout::Layout::get(cx).right_open, "the link opens the pane");
        assert_eq!(
            crate::layout::right_kind(crate::layout::Layout::get(cx)),
            crate::layout::RightKind::Browser,
            "the link opens the pane on Browser"
        );
        let url =
            harness.browser.read(cx).session_page("s-1").map(|state| state.read(cx).url().to_string());
        assert_eq!(url.as_deref(), Some("https://example.com/page"), "the fake page navigates");
        assert!(
            !harness.browser.read(cx).address.browser_url_focus_armed,
            "a link never earns URL-field focus"
        );
    });
    restore_state(state);
}

/// A link to a folder selects it with every ancestor expanded and
/// no preview — through the event's own background existence check.
#[gpui::test]
fn folder_links_reveal_with_expanded_ancestors(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("folder-link-reveal");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    let root = vc
        .update(|_, cx| baaz.read(cx).right_project(cx).map(|(root, _)| root))
        .expect("the hermetic workspace is adopted at boot");
    std::fs::create_dir_all(root.join("crates/baaz/src")).unwrap();
    let view = vc.update(|window, cx| {
        baaz.update(cx, |harness, cx| {
            let host = crate::session::SessionHost {
                provider_id: "echo".to_owned(),
                workspace: root.to_string_lossy().into_owned(),
                overlays: harness.overlays.clone(),
                capture: crate::runtime::CaptureToken::default(),
                terminal_host: None,
            };
            let view = cx.new(|cx| {
                crate::session::SessionView::new("s-1".to_owned(), host, window, cx)
            });
            harness.active = Some(view.clone());
            view
        })
    });
    let abs = root.join("crates/baaz/src");
    vc.update(|_, cx| {
        baaz.update(cx, |harness, cx| {
            harness.on_session_event(
                view.read(cx).runtime().clone(),
                &crate::session::SessionEvent::RevealPath { abs: abs.clone(), highlight: None },
                cx,
            );
        })
    });
    vc.run_until_parked();
    vc.run_until_parked();
    vc.update(|_, cx| {
        let harness = baaz.read(cx);
        assert!(crate::layout::Layout::get(cx).right_open, "the link opens the pane");
        assert_eq!(
            crate::layout::right_kind(crate::layout::Layout::get(cx)),
            crate::layout::RightKind::Files,
            "a folder link opens the pane on Files"
        );
        let open = harness.right_pane.read(cx).cache.expanded_for(&root);
        assert!(
            open.contains("crates") && open.contains("crates/baaz") && open.contains("crates/baaz/src"),
            "every ancestor stands open, got: {open:?}"
        );
        assert_eq!(
            harness.right_pane.read(cx).cache.selected_for(&root).as_deref(),
            Some("crates/baaz/src"),
            "the folder is selected"
        );
        assert!(
            harness.right_pane.read(cx).cache.preview_for(&root).is_none(),
            "a folder reveal previews nothing"
        );
    });
    restore_state(state);
}

#[gpui::test]
fn project_links_to_outside_text_reveal_in_finder(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("outside-link");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let baaz = boot_signed_in(vc, &state.2);
    vc.update(|_, cx| baaz.update(cx, |h, cx| {
        let (root, _) = h.right_project(cx).unwrap();
        for extension in ["txt", "png", "html", "command"] {
            let outside = std::env::temp_dir().join(format!("outside-{}.{extension}", uuid::Uuid::new_v4()));
            std::fs::write(&outside, "fixture").unwrap();
            let name = format!("outside-link.{extension}");
            let link = root.join(&name);
            std::os::unix::fs::symlink(&outside, &link).unwrap();
            h.step_files_reveal(&name, cx).unwrap();
            let revealed = crate::right::FINDER_REVEAL.with(|record| record.take());
            assert_eq!(revealed, Some(outside.canonicalize().unwrap()));
            std::fs::remove_file(link).unwrap();
            std::fs::remove_file(outside).unwrap();
        }
        // An absolute transcript link can spell the project through an
        // additional directory alias, independently of the selected root.
        let alias = root.with_file_name(format!("alias-{}", uuid::Uuid::new_v4()));
        let outside = alias.with_extension("txt");
        std::fs::write(&outside, "outside").unwrap();
        std::os::unix::fs::symlink(&root, &alias).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("linked.txt")).unwrap();
        h.step_files_reveal(alias.join("linked.txt").to_str().unwrap(), cx).unwrap();
        let revealed = crate::right::FINDER_REVEAL.with(|record| record.take());
        let expected = outside.canonicalize().unwrap();
        std::fs::remove_file(alias).unwrap();
        std::fs::remove_file(outside).unwrap();
        assert_eq!(revealed, Some(expected));
        assert!(h.overlays.read(cx).toasts.iter().any(|toast| toast.body.contains("Finder")));
    }));
    restore_state(state);
}

/// A link to a file previews it banded on the linked lines.
#[gpui::test]
fn file_links_preview_with_their_lines(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("file-link-preview");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    let root = vc
        .update(|_, cx| baaz.read(cx).right_project(cx).map(|(root, _)| root))
        .expect("the hermetic workspace is adopted at boot");
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(root.join("src/main.rs"), "fn main() {\n    println!(\"hi\");\n}\n").unwrap();
    let view = vc.update(|window, cx| {
        baaz.update(cx, |harness, cx| {
            let host = crate::session::SessionHost {
                provider_id: "echo".to_owned(),
                workspace: root.to_string_lossy().into_owned(),
                overlays: harness.overlays.clone(),
                capture: crate::runtime::CaptureToken::default(),
                terminal_host: None,
            };
            let view = cx.new(|cx| {
                crate::session::SessionView::new("s-1".to_owned(), host, window, cx)
            });
            harness.active = Some(view.clone());
            view
        })
    });
    let abs = root.join("src/main.rs");
    vc.update(|_, cx| {
        baaz.update(cx, |harness, cx| {
            harness.on_session_event(
                view.read(cx).runtime().clone(),
                &crate::session::SessionEvent::RevealPath {
                    abs: abs.clone(),
                    highlight: Some(2..3),
                },
                cx,
            );
        })
    });
    vc.run_until_parked();
    vc.run_until_parked();
    vc.update(|_, cx| {
        let harness = baaz.read(cx);
        assert_eq!(
            crate::layout::right_kind(crate::layout::Layout::get(cx)),
            crate::layout::RightKind::Files,
            "a file link opens the pane on Files"
        );
        let preview = harness.right_pane.read(cx).cache.preview_for(&root).expect("a preview");
        assert_eq!(preview.path, "src/main.rs");
        assert_eq!(preview.highlight, Some(2..3), "the preview bands the linked lines");
        assert!(
            harness.right_pane.read(cx).cache.expanded_for(&root).contains("src"),
            "the file's parent stands open"
        );
    });
    // An agent links a whole file as its first line; that opens
    // the file as it is, from its top.
    vc.update(|_, cx| {
        let runtime = view.read(cx).runtime().clone();
        baaz.update(cx, |harness, cx| harness.on_session_event(runtime, &crate::session::SessionEvent::RevealPath { abs: abs.clone(), highlight: Some(1..2) }, cx))
    });
    vc.run_until_parked();
    vc.update(|_, cx| assert_eq!(baaz.read(cx).right_pane.read(cx).cache.preview_for(&root).expect("a preview").highlight, None));
    restore_state(state);
}

/// Owner 2026-10-21: an HTML file linked from the transcript opened
/// as code in Files. It renders in the Page now.
#[gpui::test]
fn an_html_link_opens_in_the_page(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("html-in-page");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    let root = vc
        .update(|_, cx| baaz.read(cx).right_project(cx).map(|(root, _)| root))
        .expect("the hermetic workspace is adopted at boot");
    std::fs::create_dir_all(root.join("site")).unwrap();
    std::fs::write(root.join("site/kitchen sink.html"), "<h1>hi</h1>").unwrap();
    let view = vc.update(|window, cx| {
        baaz.update(cx, |harness, cx| {
            let host = crate::session::SessionHost {
                provider_id: "echo".to_owned(),
                workspace: root.to_string_lossy().into_owned(),
                overlays: harness.overlays.clone(),
                capture: crate::runtime::CaptureToken::default(),
                terminal_host: None,
            };
            let view = cx.new(|cx| crate::session::SessionView::new("s-1".to_owned(), host, window, cx));
            harness.active = Some(view.clone());
            view
        })
    });
    let page_shows = |vc: &mut gpui::VisualTestContext, url: &str| {
        vc.update(|_, cx| {
            let harness = baaz.read(cx);
            harness.browser.read(cx).address.browser_pending_url.as_deref() == Some(url)
                || harness.browser.read(cx).pages.states.values().any(|state| state.read(cx).url().as_ref() == url)
        })
    };
    let abs = root.join("site/kitchen sink.html");
    let url = crate::right::file_url(&abs);
    assert!(url.ends_with("/site/kitchen%20sink.html"), "{url}");
    vc.update(|_, cx| {
        baaz.update(cx, |harness, cx| {
            harness.on_session_event(view.read(cx).runtime().clone(), &crate::session::SessionEvent::RevealPath { abs: abs.clone(), highlight: None }, cx);
        })
    });
    vc.run_until_parked();
    vc.update(|_, cx| {
        assert_eq!(crate::layout::right_kind(crate::layout::Layout::get(cx)), crate::layout::RightKind::Browser, "an HTML link opens the Page");
    });
    assert!(page_shows(vc, &url), "the Page navigates to the file");
    assert!(vc.update(|_, cx| baaz.read(cx).right_pane.read(cx).cache.preview_for(&root).is_none()), "no code preview opened");
    restore_state(state);
}

/// Owner 2026-10-21: clicking kitchen-sink.html in Files opened its
/// code. A Files click on HTML opens the Page; "View source" on a
/// Markdown file previews its text, not the rendering.
#[gpui::test]
fn a_files_click_on_html_opens_the_page_and_view_source_shows_text(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("files-html");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    let root = vc
        .update(|_, cx| baaz.read(cx).right_project(cx).map(|(root, _)| root))
        .expect("the hermetic workspace is adopted at boot");
    std::fs::write(root.join("index.html"), "<h1>hi</h1>").unwrap();
    std::fs::write(root.join("notes.md"), "# Notes\n").unwrap();
    vc.update(|_, cx| baaz.update(cx, |harness, cx| harness.select_right(crate::layout::RightKind::Files, cx)));
    vc.update(|_, cx| baaz.update(cx, |harness, cx| harness.with_right_pane(cx, |pane, cx| pane.open_file_entry(&root, "index.html", cx))));
    vc.update(|_, cx| {
        let harness = baaz.read(cx);
        assert_eq!(crate::layout::right_kind(crate::layout::Layout::get(cx)), crate::layout::RightKind::Browser, "a Files click on HTML opens the Page");
        assert!(harness.right_pane.read(cx).cache.preview_for(&root).is_none(), "no code preview");
    });
    vc.update(|_, cx| baaz.update(cx, |harness, cx| harness.with_right_pane(cx, |pane, cx| pane.begin_file_source_for(&root, "notes.md", cx))));
    vc.run_until_parked();
    vc.update(|_, cx| {
        let preview = baaz.read(cx).right_pane.read(cx).cache.preview_for(&root).expect("a source preview");
        assert!(matches!(preview.content, crate::right::PreviewContent::Text { .. }), "View source shows text, drew {:?}", preview.content);
    });
    // Without "View source" the same file renders.
    vc.update(|_, cx| baaz.update(cx, |harness, cx| harness.with_right_pane(cx, |pane, cx| pane.open_file_entry(&root, "notes.md", cx))));
    vc.run_until_parked();
    vc.update(|_, cx| {
        let preview = baaz.read(cx).right_pane.read(cx).cache.preview_for(&root).expect("a preview");
        assert!(matches!(preview.content, crate::right::PreviewContent::Markdown { .. }), "a plain open renders, drew {:?}", preview.content);
    });
    restore_state(state);
}

/// Words selected in a rendered Markdown preview
/// make a comment chip carrying the path, the words and the source lines
/// of their block; the step verb fails on an empty selection and on
/// words the preview does not draw; with no session open nothing goes.
#[gpui::test]
fn a_selection_in_a_rendered_markdown_file_names_its_path_words_and_lines(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("md-comment");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    let root = vc
        .update(|_, cx| baaz.read(cx).right_project(cx).map(|(root, _)| root))
        .expect("the hermetic workspace is adopted at boot");
    std::fs::write(root.join("brief.md"), "# Brief\n\nShip the importer\nbefore Friday.\n\n- Owner: nobody yet\n").unwrap();
    vc.update(|_, cx| baaz.update(cx, |harness, cx| harness.select_right(crate::layout::RightKind::Files, cx)));
    vc.update(|_, cx| baaz.update(cx, |harness, cx| harness.with_right_pane(cx, |pane, cx| pane.open_file_entry(&root, "brief.md", cx))));
    vc.run_until_parked();
    let step = |rest: &'static str, vc: &mut gpui::VisualTestContext| vc.update(|_, cx| baaz.update(cx, |harness, cx| harness.with_right_pane(cx, |pane, cx| pane.step_select_md(rest, cx))));
    assert!(step("brief.md:", vc).is_err(), "an empty selection is refused");
    assert!(step("brief.md:not in the file", vc).is_err(), "words the preview does not draw are refused");
    step("brief.md:importer before", vc).expect("words drawn in one block select");
    let quote = vc.update(|_, cx| baaz.read(cx).right_pane.read(cx).cache.held_quote()).expect("a held selection quotes");
    assert_eq!(quote.text, "importer before", "the words as drawn (a soft break reads as a space)");
    assert_eq!((quote.location.path.as_str(), quote.location.first, quote.location.last), ("brief.md", 3, 4), "the paragraph's source lines");
    assert_eq!(quote.location.label(), "brief.md:3–4");
    // With no session open the comment has nowhere to go: refused.
    let sent = vc.update(|_, cx| baaz.update(cx, |harness, cx| harness.with_right_pane(cx, |pane, cx| pane.quote_held(Some("who owns it?".into()), cx))));
    assert!(sent.is_err(), "no session, no comment");
    restore_state(state);
}

/// A rendered Markdown preview follows its file
/// on the pane's re-read, and a source view stays source; words
/// selected in it hold the re-read until they are gone.
#[gpui::test]
fn a_markdown_preview_follows_its_file_but_waits_for_a_selection(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("md-follow");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    let root = vc
        .update(|_, cx| baaz.read(cx).right_project(cx).map(|(root, _)| root))
        .expect("the hermetic workspace is adopted at boot");
    std::fs::write(root.join("notes.md"), "# Notes\n\nFirst words.\n").unwrap();
    vc.update(|_, cx| baaz.update(cx, |harness, cx| harness.select_right(crate::layout::RightKind::Files, cx)));
    vc.update(|_, cx| baaz.update(cx, |harness, cx| harness.with_right_pane(cx, |pane, cx| pane.open_file_entry(&root, "notes.md", cx))));
    vc.run_until_parked();
    let drawn = |vc: &mut gpui::VisualTestContext| {
        vc.update(|_, cx| match baaz.read(cx).right_pane.read(cx).cache.preview_for(&root).map(|p| p.content) {
            Some(crate::right::PreviewContent::Markdown { text }) => format!("md:{text}"),
            Some(crate::right::PreviewContent::Text { code, .. }) => format!("src:{code}"),
            other => format!("{other:?}"),
        })
    };
    // An edit on disk (a different length: the stat says it changed).
    let reread = |vc: &mut gpui::VisualTestContext| {
        vc.update(|_, cx| baaz.update(cx, |harness, cx| harness.with_right_pane(cx, |pane, cx| pane.refresh_now(cx))));
        vc.run_until_parked();
    };
    std::fs::write(root.join("notes.md"), "# Notes\n\nFirst words, edited.\n").unwrap();
    reread(vc);
    assert!(drawn(vc).starts_with("md:") && drawn(vc).contains("edited"), "the rendered preview follows: {}", drawn(vc));
    // Words held: the re-read waits.
    let held = vc.update(|_, cx| baaz.update(cx, |harness, cx| harness.with_right_pane(cx, |pane, cx| pane.step_select_md("notes.md:First words", cx))));
    held.expect("the words select");
    std::fs::write(root.join("notes.md"), "# Notes\n\nFirst words, edited twice over.\n").unwrap();
    reread(vc);
    assert!(!drawn(vc).contains("twice"), "a held selection holds the re-read: {}", drawn(vc));
    vc.update(|_, cx| baaz.update(cx, |harness, cx| harness.with_right_pane(cx, |pane, cx| pane.clear_md_selection(cx))));
    reread(vc);
    assert!(drawn(vc).contains("twice"), "once it is gone the preview follows: {}", drawn(vc));
    // A source view re-reads as source.
    vc.update(|_, cx| baaz.update(cx, |harness, cx| harness.with_right_pane(cx, |pane, cx| pane.begin_file_source_for(&root, "notes.md", cx))));
    vc.run_until_parked();
    std::fs::write(root.join("notes.md"), "# Notes\n\nSource, then edited.\n").unwrap();
    reread(vc);
    assert!(drawn(vc).starts_with("src:") && drawn(vc).contains("Source, then"), "the source view stays source: {}", drawn(vc));
    restore_state(state);
}

/// Beginning one divider's drag while the other runs is a no-op: both
/// drags are never active at once.
#[gpui::test]
fn the_two_resize_drags_never_run_together(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("drags");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    vc.update(|_, cx| {
        baaz.update(cx, |h, cx| {
            h.begin_resize(100.0, cx);
            assert!(h.sidebar_resizing(cx));
            h.begin_right_resize(100.0, cx);
            assert!(!h.right_pane.read(cx).resize.active, "a right press mid-sidebar-drag is a no-op");
            h.end_resize(cx);
            assert!(!h.sidebar_resizing(cx));
            h.begin_right_resize(100.0, cx);
            assert!(h.right_pane.read(cx).resize.active);
            h.begin_resize(100.0, cx);
            assert!(!h.sidebar_resizing(cx), "a sidebar press mid-right-drag is a no-op");
            h.end_right_resize(cx);
            assert!(!h.right_pane.read(cx).resize.active);
        })
    });
    restore_state(state);
}

/// A scratch root with an optional `docs/` child, removed on drop.
struct Scratch {
    root: PathBuf,
}

impl Scratch {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!(
            "baaz-docs-test-{}-{}",
            std::process::id(),
            name
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        Self { root }
    }

    fn with_docs(&self) -> &Self {
        std::fs::create_dir_all(self.root.join("docs")).unwrap();
        self
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

#[test]
fn docs_prefers_cwd_then_exe_ancestors_then_none() {
    let home = Scratch::new("home");
    home.with_docs();
    // An exe two levels below a root carrying `docs/`.
    let exe_root = Scratch::new("exeroot");
    exe_root.with_docs();
    let exe = exe_root.root.join("target").join("debug").join("baaz");
    let elsewhere = Scratch::new("elsewhere");

    assert_eq!(
        find_docs_dir(Some(&home.root), Some(&exe)),
        Some(home.root.join("docs")),
        "a docs folder beside the cwd wins over the exe ancestors",
    );
    assert_eq!(
        find_docs_dir(Some(&elsewhere.root), Some(&exe)),
        Some(exe_root.root.join("docs")),
        "without docs beside the cwd, the exe ancestors are the fallback",
    );
    assert_eq!(
        find_docs_dir(Some(&elsewhere.root), None),
        None,
        "no docs anywhere and no exe to search from is None",
    );
}

/// The live action behind one `(keystroke, context)`: the last installed
/// row wins the tie, so the tail is what the key fires.
fn live_action_for(cx: &mut gpui::App, keystroke: &str, context: &str) -> Option<String> {
    let map = cx.key_bindings();
    let borrowed = map.borrow();
    let action = borrowed
        .bindings()
        .rfind(|binding| {
            let id = binding
                .keystrokes()
                .iter()
                .map(|stroke| {
                    let modifiers = stroke.modifiers();
                    format!(
                        "{}{}{}{}{}",
                        if modifiers.control { "ctrl-" } else { "" },
                        if modifiers.alt { "alt-" } else { "" },
                        if modifiers.platform { "cmd-" } else { "" },
                        if modifiers.shift { "shift-" } else { "" },
                        stroke.key(),
                    )
                })
                .collect::<Vec<_>>()
                .join(" ");
            let binding_context = binding.predicate().map(|predicate| predicate.to_string());
            id == keystroke && binding_context.as_deref() == Some(context)
        })
        .map(|binding| binding.action().name().rsplit("::").next().unwrap_or("").to_string());
    action
}

/// Point `BAAZ_STATE_DIR` at a fresh temp dir for a Shortcuts handler
/// test, with the deterministic flag off so the user file reads. The
/// caller restores both through `restore_state`'s return contract.
fn shortcut_state(name: &str) -> (std::sync::MutexGuard<'static, ()>, Option<std::ffi::OsString>, PathBuf) {
    let state = hermetic_state(name);
    let old_det = std::env::var_os("BAAZ_DETERMINISTIC");
    std::env::remove_var("BAAZ_DETERMINISTIC");
    if let Some(value) = old_det {
        std::env::set_var("BAAZ_SHORTCUTS_SAVED_DETERMINISTIC", value);
    } else {
        std::env::remove_var("BAAZ_SHORTCUTS_SAVED_DETERMINISTIC");
    }
    state
}

/// Undo [`shortcut_state`]: put the deterministic flag back, then the
/// state dir and the lock through [`restore_state`].
fn restore_shortcut_state(
    state: (std::sync::MutexGuard<'static, ()>, Option<std::ffi::OsString>, PathBuf),
) {
    match std::env::var_os("BAAZ_SHORTCUTS_SAVED_DETERMINISTIC") {
        Some(value) => std::env::set_var("BAAZ_DETERMINISTIC", value),
        None => std::env::remove_var("BAAZ_DETERMINISTIC"),
    }
    std::env::remove_var("BAAZ_SHORTCUTS_SAVED_DETERMINISTIC");
    restore_state(state);
}

/// A [`Harness`] on a hermetic state dir, through the same boot the
/// overlay tests use.
fn shortcut_harness<'a>(
    cx: &'a mut gpui::TestAppContext,
    dir: &std::path::Path,
) -> (&'a mut gpui::VisualTestContext, gpui::Entity<Harness>) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, dir);
    (vc, baaz)
}

#[gpui::test]
fn shortcuts_edit_keeps_the_malformed_file_and_names_it_in_a_toast(cx: &mut gpui::TestAppContext) {
    let state = shortcut_state("shortcut-corrupt");
    let (vc, baaz) = shortcut_harness(cx, &state.2);
    let bytes = b"[{\"bindings\":{\"cmd-t\":\"NewSession\",}}]";
    let path = state.2.join("keymap.json");
    std::fs::write(&path, bytes).unwrap();
    let id = gpui::SharedString::from(crate::settings::shortcut_row_id("NewSession", Some("AuiRoot")));
    vc.update(|_, cx| baaz.update(cx, |h, cx| {
        h.settings_page.update(cx, |page, cx| {
            page.reinstall_keymap(cx);
            assert_eq!(std::fs::read(&path).ok().as_deref(), Some(bytes.as_slice()), "focus reload leaves the editor's file in place");
            page.reinstall_keymap(cx);
            assert_eq!(std::fs::read(&path).ok().as_deref(), Some(bytes.as_slice()));
            page.handle_shortcut(&id, &aui::overlay::ShortcutEdit::Set("ctrl-alt-y".into()), cx);
        });
    }));
    let aside = std::fs::read_dir(&state.2).unwrap().flatten()
        .find(|entry| entry.file_name().to_string_lossy().starts_with("keymap.json.corrupt-"))
        .expect("the original keymap is set aside");
    assert_eq!(std::fs::read(aside.path()).unwrap(), bytes);
    let name = aside.file_name().into_string().unwrap();
    assert!(vc.update(|_, cx| baaz.read(cx).overlays.read(cx).toasts.iter()
        .any(|toast| toast.body.contains(&name))), "the toast names the saved file");
    assert!(std::fs::read_to_string(path).unwrap().contains("ctrl-alt-y"));
    restore_shortcut_state(state);
}

#[gpui::test]
fn shortcuts_edit_in_a_read_only_directory_shows_the_save_error(cx: &mut gpui::TestAppContext) {
    use std::os::unix::fs::PermissionsExt;
    let state = shortcut_state("shortcut-save-error");
    let (vc, baaz) = shortcut_harness(cx, &state.2);
    let id = gpui::SharedString::from(crate::settings::shortcut_row_id("NewSession", Some("AuiRoot")));
    let before = std::fs::metadata(&state.2).unwrap().permissions();
    std::fs::set_permissions(&state.2, std::fs::Permissions::from_mode(0o555)).unwrap();
    let error = vc.update(|_, cx| baaz.read(cx).settings_page.clone().update(cx, |page, cx| {
        page.handle_shortcut(&id, &aui::overlay::ShortcutEdit::Set("ctrl-alt-y".into()), cx);
        page.shortcut_errors.get(id.as_ref()).cloned()
    }));
    std::fs::set_permissions(&state.2, before).unwrap();
    assert!(error.is_some_and(|message| message.contains("keymap.json")), "the Shortcuts row reports the failed save");
    assert!(!state.2.join("keymap.json").exists());
    restore_shortcut_state(state);
}

/// Setting a binding through the handler path writes the temp keymap
/// file, moves the effective binding, and reloads the live bindings so
/// the new key fires without a restart.
#[gpui::test]
fn settings_shortcut_set_rebinds_through_the_file_and_reloads(cx: &mut gpui::TestAppContext) {
    let state = shortcut_state("shortcut-set");
    let (vc, baaz) = shortcut_harness(cx, &state.2);
    let id = gpui::SharedString::from(crate::settings::shortcut_row_id("NewSession", Some("AuiRoot")));
    vc.update(|_, cx| {
        baaz.update(cx, |harness, cx| {
            harness.settings_page.update(cx, |page, cx| page.handle_shortcut(&id, &aui::overlay::ShortcutEdit::Set("ctrl-alt-t".into()), cx));
        });
    });
    let file = std::fs::read_to_string(state.2.join("keymap.json")).expect("the handler writes the file");
    assert!(
        file.contains("ctrl-alt-t") && file.contains("NewSession"),
        "the file holds the rebind: {file}"
    );
    let current = crate::keymap::effective_binding("NewSession", Some("AuiRoot")).expect("rebound");
    assert_eq!(current.keystroke, "ctrl-alt-t", "the effective binding moved");
    assert!(
        vc.update(|_, cx| baaz.read(cx).settings_page.read(cx).shortcut_errors.is_empty()),
        "a good write hangs no error on the row"
    );
    assert_eq!(
        cx.update(|cx| live_action_for(cx, "ctrl-alt-t", "AuiRoot")),
        Some("NewSession".to_string()),
        "the reloaded bindings fire the new key at once"
    );
    restore_shortcut_state(state);
}

/// A reserved keystroke is refused through the handler path with its
/// reason on the row, and the file and the effective binding keep the old
/// key.
#[gpui::test]
fn settings_shortcut_reserved_set_is_refused_with_its_reason(cx: &mut gpui::TestAppContext) {
    let state = shortcut_state("shortcut-reserved");
    let (vc, baaz) = shortcut_harness(cx, &state.2);
    let id = gpui::SharedString::from(crate::settings::shortcut_row_id("NewSession", Some("AuiRoot")));
    vc.update(|_, cx| {
        baaz.update(cx, |harness, cx| {
            harness.settings_page.update(cx, |page, cx| page.handle_shortcut(&id, &aui::overlay::ShortcutEdit::Set("cmd-q".into()), cx));
        });
    });
    let error = vc.update(|_, cx| baaz.read(cx).settings_page.read(cx).shortcut_errors.get(id.as_ref()).cloned());
    let error = error.expect("the refusal hangs on the row");
    assert!(
        error.contains("reserved") && error.contains("Quits the app"),
        "the reserved reason travels to the row: {error}"
    );
    let file = std::fs::read_to_string(state.2.join("keymap.json")).unwrap_or_default();
    assert!(!file.contains("cmd-q"), "the refused write lands nowhere: {file}");
    let current = crate::keymap::effective_binding("NewSession", Some("AuiRoot")).expect("still bound");
    assert_eq!(current.keystroke, "cmd-n", "the old binding stands");
    restore_shortcut_state(state);
}

/// Clear through the handler path drops the rebind from the file and
/// the default fires again; Record arms the row and Cancel disarms it.
#[gpui::test]
fn settings_shortcut_clear_restores_the_default(cx: &mut gpui::TestAppContext) {
    let state = shortcut_state("shortcut-clear");
    let (vc, baaz) = shortcut_harness(cx, &state.2);
    let id = gpui::SharedString::from(crate::settings::shortcut_row_id("NewSession", Some("AuiRoot")));
    vc.update(|_, cx| {
        baaz.update(cx, |harness, cx| {
            harness.settings_page.update(cx, |page, cx| page.handle_shortcut(&id, &aui::overlay::ShortcutEdit::Record, cx));
        });
    });
    assert_eq!(
        vc.update(|_, cx| baaz.read(cx).settings_page.read(cx).recording.clone()),
        Some(id.to_string()),
        "Record arms the row"
    );
    vc.update(|_, cx| {
        baaz.update(cx, |harness, cx| {
            harness.settings_page.update(cx, |page, cx| page.handle_shortcut(&id, &aui::overlay::ShortcutEdit::Cancel, cx));
        });
    });
    assert!(
        vc.update(|_, cx| baaz.read(cx).settings_page.read(cx).recording.clone()).is_none(),
        "Cancel disarms it"
    );
    vc.update(|_, cx| {
        baaz.update(cx, |harness, cx| {
            harness.settings_page.update(cx, |page, cx| page.handle_shortcut(&id, &aui::overlay::ShortcutEdit::Set("ctrl-alt-t".into()), cx));
        });
    });
    let rebound = crate::keymap::effective_binding("NewSession", Some("AuiRoot")).expect("rebound");
    assert_eq!(rebound.keystroke, "ctrl-alt-t");
    vc.update(|_, cx| {
        baaz.update(cx, |harness, cx| {
            harness.settings_page.update(cx, |page, cx| page.handle_shortcut(&id, &aui::overlay::ShortcutEdit::Clear, cx));
        });
    });
    let file = std::fs::read_to_string(state.2.join("keymap.json")).unwrap_or_default();
    assert!(!file.contains("ctrl-alt-t"), "Clear drops the rebind from the file: {file}");
    let current = crate::keymap::effective_binding("NewSession", Some("AuiRoot")).expect("still bound");
    assert_eq!(current.keystroke, "cmd-n", "Clear restores the default");
    restore_shortcut_state(state);
}

#[gpui::test]
fn memory_includes_an_unfiled_folders_notes_once(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("unfiled-notes");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    let root = state.2.join("Quince");
    let hidden = state.2.join("Hidden");
    let empty = state.2.join("Empty");
    for folder in [&root, &hidden, &empty] {
        std::fs::create_dir_all(folder.join(".git")).unwrap();
    }
    let dir = baaz_core::memory::project_dir(&root);
    let hidden_dir = baaz_core::memory::project_dir(&hidden);
    let note = baaz_core::memory::Note { title: "Release checklist".into(), description: "Steps".into(), kind: "project".into(), body: "Check notes".into() };
    baaz_core::memory::save(&dir, &note).unwrap();
    baaz_core::memory::save(&hidden_dir, &note).unwrap();
    let groups = vc.update(|_, cx| baaz.update(cx, |h, cx| {
        h.open_settings_page("memory", cx);
        assert!(!h.settings_facts(cx).memory.iter().any(|group| group.dir == dir));
        h.session_list.update(cx, |list, _| {
            for (id, folder) in [("one", &root), ("two", &root), ("hidden", &hidden), ("empty", &empty)] {
                let mut row = crate::sidebar::local_started_row(id, "Notes".into(), None, Some(folder.to_string_lossy().into_owned()), chrono::Local::now());
                row.turns = 1;
                row.running = false;
                row.hidden = id == "hidden";
                list.sessions.push(row);
            }
        });
        h.invalidate_list(cx);
        assert!(h.visible_sessions(cx).iter().any(|row| row.id == "one" && row.project.is_none()));
        h.settings_facts(cx).memory
    }));
    let empty_dir = baaz_core::memory::project_dir(&empty);
    std::fs::remove_dir_all(&dir).unwrap();
    std::fs::remove_dir_all(&hidden_dir).unwrap();
    crate::store::flush_all();
    restore_state(state);
    let listed: Vec<_> = groups.iter().filter(|group| group.dir == dir).collect();
    assert_eq!(listed.len(), 1, "expected one unfiled folder group for Quince");
    assert!(listed[0].name.contains("Quince"));
    assert_eq!(listed[0].notes.len(), 1);
    assert_eq!(listed[0].notes[0].title, note.title);
    assert!(!groups.iter().any(|group| group.dir == hidden_dir || group.dir == empty_dir));
    assert_eq!(groups.last().unwrap().name, "Personal");
}

/// A Muse row follows the hub's connection stream, open or not —
/// a running turn arms it, a status broadcast's attention marks it
/// needing approval, a failed settle records the failure, and the idle
/// broadcast stands it down.
#[gpui::test]
fn the_hubs_connection_events_drive_muse_rows(cx: &mut gpui::TestAppContext) {
    use chrono::Local;
    let state = hermetic_state("hub-rows");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    let row = |baaz: &gpui::Entity<Harness>, vc: &mut gpui::VisualTestContext| {
        vc.update(|_, cx| baaz.read(cx).session_list.read(cx).sessions.iter().find(|e| e.id == "s-bg").cloned().expect("the row"))
    };
    vc.update(|_, cx| {
        baaz.update(cx, |h, cx| {
            let mut entry = crate::sidebar::local_started_row("s-bg", "Chart it".into(), None, None, Local::now());
            entry.running = false;
            entry.turns = 1;
            h.session_list.update(cx, |list, _| list.sessions.push(entry));
            h.on_hub_event(provider::ProviderEvent::TurnRunning { session_id: "s-bg".into(), turn_id: "t-1".into() }, cx);
        })
    });
    assert!(row(&baaz, vc).running, "a running turn arms the row");
    vc.update(|_, cx| {
        baaz.update(cx, |h, cx| {
            h.on_hub_event(
                provider::ProviderEvent::StatusChanged {
                    session_id: "s-bg".into(),
                    running: true,
                    attention: vec![provider::facts::Attention::ApprovalPending],
                },
                cx,
            );
        })
    });
    assert!(row(&baaz, vc).needs_approval(), "the broadcast's attention reaches the row");
    vc.update(|_, cx| {
        baaz.update(cx, |h, cx| {
            h.on_hub_event(
                provider::ProviderEvent::TurnSettled {
                    session_id: "s-bg".into(),
                    turn_id: "t-1".into(),
                    outcome: provider::facts::TurnOutcome::Failed {
                        message: Some("rate limited".into()),
                        signed_out: false,
                    },
                },
                cx,
            );
        })
    });
    assert_eq!(row(&baaz, vc).last_error.as_deref(), Some("rate limited"), "the settle records why it failed");
    // The idle broadcast that follows stands the row down.
    vc.update(|_, cx| {
        baaz.update(cx, |h, cx| {
            h.on_hub_event(
                provider::ProviderEvent::StatusChanged { session_id: "s-bg".into(), running: false, attention: Vec::new() },
                cx,
            );
        })
    });
    let idle = row(&baaz, vc);
    assert!(!idle.running && !idle.needs_approval(), "idle, nothing waiting");
    restore_state(state);
}

/// A `session/list` reply that still says idle never stands a live
/// turn down. The reply's wholesale replace clears the open row's
/// running bit; the merge tail lays every live view back over its row,
/// so the row keeps `Working` instead of flipping to `Settled` until
/// the turn's next event.
#[gpui::test]
fn list_reply_after_a_live_turn_keeps_the_row_working(cx: &mut gpui::TestAppContext) {
    use chrono::Local;
    let state = hermetic_state("list-live-row");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    open_test_session(&mut *vc, &baaz, &state.2);
    fn idle_row(id: &str) -> crate::sidebar::SessionEntry {
        crate::sidebar::SessionEntry {
            id: id.to_owned(),
            label: "x".into(),
            updated: Local::now(),
            created: Local::now(),
            running: false,
            turns: 1,
            hidden: false,
            pinned: false,
            archived: false,
            description: String::new(),
            replayed: false,
            provider: crate::providers::ProviderId::Muse,
            named: false,
            needs_title: false,
            side_marker: false,
            title_pending: false,
            last_ask: None,
            branch: None,
            tasks_running: 0,
            using_app: None,
            pages: 0,
            pull_request: None,
            message: None,
            local: false,
            provisional: false,
            turns_unknown: false,
            workspace: None,
            project: None,
            project_name: None,
            attention: Vec::new(),
            approval_command: None,
            pending_question: None,
            turn_started: None,
            last_error: None,
            unread: false,
        }
    }
    // The live turn, the way `turn/started` leaves it: the view holds
    // the turn and the row reads running from it.
    vc.update(|_, cx| {
        baaz.update(cx, |h, cx| {
            h.session_list.update(cx, |list, _| list.sessions.push(idle_row("s-1")));
            let view = h.active.clone().expect("a session is open");
            h.registry.resubscribe(Some(&view), cx);
            view.update(cx, |view, cx| {
                view.runtime().clone().update(cx, |rt, cx| rt.apply(crate::session::wire_note("turn/started", "s-1", serde_json::json!({"turnId": "t-1"})), cx));
            });
        })
    });
    // Nothing was sent here: the turn's own start moves the row.
    assert!(
        vc.update(|_, cx| baaz.read(cx).session_list.read(cx).sessions.iter().any(|e| e.id == "s-1" && e.running)),
        "the started turn arms the row"
    );
    // The list reply still says idle: the wholesale replace stands the
    // row down, then the merge tail lays the live view back over it —
    // exactly the order `load_sessions` applies.
    vc.update(|_, cx| {
        baaz.update(cx, |h, cx| {
            let wire = vec![idle_row("s-1")];
            h.session_list.update(cx, |list, _| list.sessions = crate::sidebar::merge_session_list(wire, &list.sessions));
            h.merge_provider_rows(cx);
            h.sync_all_live_rows(cx);
        })
    });
    let (running, kind) = vc.update(|_, cx| {
        let h = baaz.read(cx);
        let entry = h.session_list.read(cx).sessions.iter().find(|e| e.id == "s-1").expect("the row survives the merge");
        let status = entry.row_status(Local::now());
        (entry.running, status.kind)
    });
    assert!(running, "the live view re-arms the row after the list reply");
    assert_eq!(kind, aui::nav::RowStatusKind::Working, "a busy view never reads Settled");
    restore_state(state);
}


/// Regression run 8 Dec: text dragged out in the transcript and ⌘C put
/// nothing on the clipboard. A press in the transcript leaves the
/// keyboard with the window root, and from there neither the binding
/// (it needed `BaazTranscript` on the focused path) nor the handler (it
/// sat on the composer column) was reachable. With the root holding the
/// keyboard and a session on screen, ⌘C is bound and handled.
#[gpui::test]
fn transcript_copy_is_reachable_with_the_root_holding_the_keyboard(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("transcript-copy");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    cx.update(crate::app::bind_keys);
    let args = crate::Args::test(&state.2);
    let (baaz, vc) = cx.add_window_view(|window, cx| Harness::new(args, crate::runtime::CaptureToken::default(), window, cx));
    vc.run_until_parked();
    open_test_session(vc, &baaz, &state.2);
    vc.update(|window, cx| {
        let root = baaz.read(cx).window_sync.focus_root.clone();
        window.focus(&root, cx);
        window.refresh();
        window.draw(cx).clear(cx);
    });
    vc.update(|window, cx| {
        assert!(baaz.read(cx).window_sync.focus_root.is_focused(window), "the root holds the keyboard");
        assert!(
            !window.bindings_for_action(&crate::app::CopySelection).is_empty(),
            "⌘C binds with the root holding the keyboard"
        );
        assert!(
            window.is_action_available(&crate::app::CopySelection, cx),
            "a handler for the copy sits on the focused path"
        );
    });
    restore_state(state);
}

/// A-004: a first run launched from a shell inside a checkout adopted that
/// folder as a project beside the one the person chose. The launch folder
/// is adopted only when `--workspace` names it (or a scripted capture runs).
#[gpui::test]
fn a_first_run_never_adopts_the_launch_folder_unasked(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("launch-unasked");
    let launch = state.2.join("checkout");
    std::fs::create_dir_all(launch.join(".git")).expect("a checkout");
    let vc = cx.add_empty_window();
    let mut args = crate::Args::test(&launch);
    args.workspace_explicit = false;
    args.offline = false;
    let baaz = harness_with(vc, args);
    vc.update(|_, cx| baaz.update(cx, |h, cx| {
        h.session_list.update(cx, |list, _| list.projects = Default::default());
        h.boot_projects(cx);
    }));
    let (adopted, current) = vc.update(|_, cx| {
        let list = baaz.read(cx).session_list.read(cx);
        (list.projects.projects.len(), list.projects.current.clone())
    });
    assert_eq!((adopted, current), (0, None), "nothing adopted unasked");
    restore_state(state);
}

/// A-070 (9 Dec audit; KB-02): Tab from the composer cycled the window's
/// chrome only — the composer's chips and the session rows were no tab
/// stops (9 stops in all, here). With the app's Root over the shell, Tab
/// now goes round through them and back to the composer (13). Which stop
/// a key presses is the library's to test (aui `tab_reaches_*`).
#[gpui::test]
fn tab_goes_round_the_main_screen_and_back_to_the_composer(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("tab-walk");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let baaz = boot_signed_in(vc, &state.2);
    open_test_session(&mut *vc, &baaz, &state.2);
    let shown = baaz.clone();
    let (_root, rc) = cx.add_window_view(move |window, cx| gpui_kit::component::Root::new(shown, window, cx));
    rc.simulate_resize(gpui::size(gpui::px(1440.), gpui::px(900.)));
    rc.run_until_parked();
    let view = rc.update(|_, cx| baaz.read(cx).active.clone().expect("open"));
    let composer = rc.update(|_, cx| view.update(cx, |v, cx| v.composer_focus_handle(cx)));
    rc.update(|window, cx| composer.focus(window, cx));
    rc.run_until_parked();
    let mut seen = Vec::new();
    for _ in 0..80 {
        rc.simulate_keystrokes("tab");
        rc.run_until_parked();
        let back = rc.update(|window, _| composer.is_focused(window));
        seen.push(back);
        if back {
            break;
        }
    }
    assert_eq!(seen.last(), Some(&true), "Tab comes back to the composer");
    assert!(seen.len() >= 12, "the chips and the session row are stops: {} stops", seen.len());
    restore_state(state);
}
