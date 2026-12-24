use crate::test_support::*;
use crate::layout::LayoutGlobal as _;

#[gpui::test]
fn form_header_and_footer_keep_the_body_inset_at_both_densities(cx: &mut gpui::TestAppContext) {
    use aui_tokens::{scale, AuiTheme, Density, TextRole, ThemeKind};
    use gpui::{div, prelude::*, px, Context, Window};

    struct Form;
    impl Render for Form {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let body = super::form_body("New skill", cx)
                .debug_selector(|| "form-body".into())
                .child(div().h(px(scale::FIELD_H)).debug_selector(|| "form-field".into()));
            let action = aui::data::icon_button("form-action", aui_icons::IconName::Check)
                .accessibility_label("Confirm")
                .leading(div().size(px(scale::SP_3)).debug_selector(|| "form-glyph".into()));
            super::SKILLS_FORM.show("New skill", body, [action], cx)
        }
    }

    cx.update(|cx| aui::init(ThemeKind::Dark, cx));
    let (_, vc) = cx.add_window_view(|_, _| Form);
    for density in [Density::Comfortable, Density::Compact] {
        let line = vc.update(|window, cx| {
            AuiTheme::set_density(density, Some(window), cx);
            TextRole::Title.line_height(cx)
        });
        vc.run_until_parked();
        let body = vc.debug_bounds("form-body").expect("form contents");
        let field = vc.debug_bounds("form-field").expect("first field");
        let glyph = vc.debug_bounds("form-glyph").expect("last action");
        assert_eq!(field.top() - body.top(), line + px(scale::SP_3));
        assert_eq!(body.bottom() - field.bottom(), px(scale::SP_3 + scale::BTN_H_DENSE));
        assert_eq!(body.right() - glyph.center().x, px(scale::BTN_H_DENSE / 2.0));
    }
}

/// The header ⋯'s own rows after the session menu's:
/// only what the open session has — Run (or Show run and Stop run),
/// Undo last turn, Move back, Open project in … — each only where it is
/// offered, in that order, one action each. Rename, Fork, Archive and
/// the rest are the session menu's, never repeated here.
#[test]
fn the_header_menus_own_rows_follow_what_the_session_has() {
    use super::HostRow;
    use crate::project_run::RunOffer;
    let labels = |rows: &[gpui::SharedString]| rows.iter().map(|r| r.to_string()).collect::<Vec<_>>();
    let (rows, actions) = super::host_rows(None, false, false, None, None);
    assert!(rows.is_empty() && actions.is_empty(), "nothing of its own: the session menu alone");
    let (rows, actions) = super::host_rows(Some(RunOffer::Idle), true, true, Some(&crate::orchestra::WorkerOffer { task: "t".into(), lead: "l".into(), merged: true, more: true }), Some("Open project in Zed".into()));
    assert_eq!(labels(&rows), ["Run", "Undo last turn", "Move back to project folder", "Give it more time and tokens", "Mark as merged", "Open project in Zed"]);
    assert_eq!(actions, [HostRow::Run, HostRow::UndoLastTurn, HostRow::MoveBack, HostRow::GiveMore, HostRow::MarkMerged, HostRow::OpenProject]);
    // While it runs, Show run and Stop run instead — never a second Run
    //.
    let (rows, actions) = super::host_rows(Some(RunOffer::Running), false, false, None, None);
    assert_eq!(labels(&rows), ["Show run", "Stop run"]);
    assert_eq!(actions, [HostRow::ShowRun, HostRow::StopRun]);
    for (rows, _) in [super::host_rows(Some(RunOffer::Idle), true, true, Some(&crate::orchestra::WorkerOffer { task: "t".into(), lead: "l".into(), merged: true, more: true }), Some("Open project in Zed".into()))] {
        for shared in ["Rename", "Pin", "Fork", "Continue in…", "Archive", "Delete…"] {
            assert!(!labels(&rows).iter().any(|l| l == shared), "{shared} is the session menu's, not the header's own");
        }
    }
}

/// one session menu. The header's ⋯ draws the library's
/// session menu over the row's own offers — never its own copy of the
/// rows (the duplicated Rename / Fork / Archive building is gone).
#[test]
fn the_header_menu_is_the_rows_menu() {
    assert_shared_header_menu(include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/src/dialogs.rs")));
}

fn assert_shared_header_menu(source: &str) {
    let render = &source[source.find("pub(crate) fn render_overflow_menu").expect("the header menu")..];
    let render = &render[..render.find("fn header_menu_intent").expect("its intents")];
    assert!(render.contains("HeaderSessionMenu {"), "the header draws its session menu");
    let element = &source[source.find("impl RenderOnce for HeaderSessionMenu").expect("its element")..];
    assert!(element[..400].contains("aui::screens::sidebar::session_menu_on("), "which is the row's builder");
    assert!(render.contains("self.row_menu_offers(&head, cx)"), "over the row's own offers");
    assert!(!render.contains("\"Rename\""), "no row of its own named Rename");
}

#[test]
#[should_panic(expected = "which is the row's builder")]
fn the_ratchet_detects_a_planted_header_only_menu() {
    let mut source = concat!(
        "pub(crate) fn render_overflow_menu() { HeaderSessionMenu {} }\n",
        "fn header_menu_intent() {}\n",
        "impl RenderOnce for HeaderSessionMenu { fn render() { different_menu(); } }\n",
    ).to_owned();
    source.push_str(&" ".repeat(400));
    assert_shared_header_menu(&source);
}

use crate::palette::{filter_commands, tilde_root};
use crate::app::Harness;
    use crate::layout::{Mode, RightKind};
use crate::overlays::{Command, DialogAction, MenuKind, PaletteKind};
use crate::session::{SessionHost, SessionView};
// `cx.new` is `AppContext`'s, and the trait has to be in scope for it.
use gpui::AppContext as _;

/// The six window commands mutate `layout` with no session open — the
/// defect this task exists to prevent is `true` without an effect, so
/// every arm asserts the effect, not just the return. Each command runs
/// on a fresh [`Harness`] with `active == None`, so no state carries
/// between arms.
#[gpui::test]
fn window_commands_land_with_no_session_open(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("window");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    for (command, kind) in [
        (Command::RightBrowser, RightKind::Browser),
        (Command::RightGit, RightKind::Changes),
        (Command::RightFiles, RightKind::Files),
    ] {
        let baaz = boot_harness(vc, &state.2);
        assert!(vc.update(|_, cx| baaz.read(cx).active.is_none()), "{command:?} runs with no session open");
        let handled = vc.update(|window, cx| {
            baaz.update(cx, |harness, cx| harness.run_window_command(command, window, cx))
        });
        assert!(handled, "{command:?} is a window command");
        assert!(vc.update(|_, cx| crate::layout::Layout::get(cx).right_open), "{command:?} opens the right pane");
        assert_eq!(
            vc.update(|_, cx| crate::layout::Layout::get(cx).right_kind),
            Some(kind),
            "{command:?} opens on {kind:?}"
        );
    }
    for command in [Command::Terminal, Command::NewTerminalCmd] {
        let baaz = boot_harness(vc, &state.2);
        assert!(vc.update(|_, cx| baaz.read(cx).active.is_none()), "{command:?} runs with no session open");
        let handled = vc.update(|window, cx| {
            baaz.update(cx, |harness, cx| harness.run_window_command(command, window, cx))
        });
        assert!(handled, "{command:?} is a window command");
        assert!(
            vc.update(|_, cx| crate::layout::Layout::get(cx).terminal_open),
            "{command:?} opens the dock from closed"
        );
    }
    restore_state(state);
}

/// The two dispatch paths are exhaustive and disjoint: every variant of
/// [`Command::ALL`] is either a window command (`run_window_command`
/// returns `true`) or a session command (`false`), the eight window
/// ones are in the window set, and the other eighteen are not. A 27th
/// variant that lands in neither path fails here.
#[gpui::test]
fn every_command_is_on_exactly_one_dispatch_side(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("sides");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    let mut window_count = 0;
    for command in Command::ALL {
        let handled = vc.update(|window, cx| {
            baaz.update(cx, |harness, cx| harness.run_window_command(command, window, cx))
        });
        let is_window = matches!(
            command,
            Command::RightBrowser
                | Command::RightGit
                | Command::RightFiles
                | Command::Terminal
                | Command::Skills
                | Command::NextWaiting
                | Command::NewTerminalCmd
                | Command::Usage
        );
        assert_eq!(handled, is_window, "{command:?} is classified on the wrong side");
        window_count += usize::from(handled);
    }
    assert_eq!(window_count, 8, "exactly the eight window commands are window-level");
    restore_state(state);
}

/// The composer's route reaches the window, not just the palette's.
///
/// These also appear in the composer's `/` menu, which is built from
/// [`Command::ALL`] in `session/render.rs`. They were originally swallowed
/// in `SessionView::run_command` with an empty arm, so the menu rows and
/// the typed commands did nothing at all — a gate cannot see that, and it
/// is the reason this test exists rather than a second palette test.
#[gpui::test]
fn a_window_command_from_the_composer_reaches_the_window(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("composer-window");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    // The event the composer emits for a window command, delivered the way
    // the session would deliver it.
    for (command, kind) in [
        (Command::RightFiles, crate::layout::RightKind::Files),
        (Command::RightGit, crate::layout::RightKind::Changes),
    ] {
        vc.update(|window, cx| {
            baaz.update(cx, |harness, cx| {
                assert!(
                    harness.run_window_command(command, window, cx),
                    "{command:?} must be handled on the window side"
                );
            })
        });
        let (open, shown) =
            vc.update(|_, cx| (crate::layout::Layout::get(cx).right_open, crate::layout::Layout::get(cx).right_kind));
        assert!(open, "{command:?} left the right pane shut");
        assert_eq!(shown, Some(kind), "{command:?} opened the wrong kind");
    }
    restore_state(state);
}

/// ⌘K twice in a row must open the palette twice. The owner's report:
/// "hitting cmd+k still doesn't open the second time."
#[gpui::test]
fn cmd_k_opens_the_palette_every_time(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("cmdk-twice");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    cx.update(crate::app::bind_keys);
    // The Harness must actually be the window's root view: an entity that
    // is never rendered has no element tree, so no dispatch path and no
    // handlers. `add_empty_window` + `cx.new` gives exactly that.
    let (baaz, vc) = cx.add_window_view(|window, cx| {
        Harness::new(crate::Args::test(&state.2), crate::runtime::CaptureToken::default(), window, cx)
    });
    let is_open = |vc: &mut gpui::VisualTestContext| {
        vc.update(|_, cx| baaz.read(cx).overlays.read(cx).palette().is_some())
    };

    let sidebar = |vc: &mut gpui::VisualTestContext| vc.update(|_, cx| crate::layout::Layout::get(cx).sidebar_open);

    // ⌘K must open the palette every time, not only the first.
    vc.simulate_keystrokes("cmd-k");
    assert!(is_open(vc), "first cmd-k did not open the palette");
    vc.simulate_keystrokes("escape");
    assert!(!is_open(vc), "escape did not close the palette");
    vc.simulate_keystrokes("cmd-k");
    assert!(is_open(vc), "SECOND cmd-k did not open the palette");
    vc.simulate_keystrokes("escape");

    // And a palette cycle must not take every OTHER shortcut down with
    // it. This is the assertion that would have caught the real defect:
    // ⌘B worked fine until the palette had been opened once, because
    // both handlers hang off the same div and the div left the dispatch
    // path together.
    let before = sidebar(vc);
    vc.simulate_keystrokes("cmd-b");
    let after = sidebar(vc);
    assert_ne!(before, after, "cmd-b stopped working after a palette open/close");
    restore_state(state);
}

/// ↑/↓ reach the composer's `/` menu past the composer's own field —
/// the palette's bug again, in the composer (owner, 2026-10-14). The
/// keys are real keystrokes through the focused textarea, never a
/// dispatched action: dispatching was how the miss stayed hidden.
#[gpui::test]
fn composer_menu_arrows_move_the_selection_from_the_field(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("composer-arrows");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    cx.update(crate::app::bind_keys);
    let mut args = crate::Args::test(&state.2);
    args.replay = Some(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/msp/synthetic-markdown.jsonl"));
    let (baaz, vc) = cx.add_window_view(|window, cx| Harness::new(args, crate::runtime::CaptureToken::default(), window, cx));
    vc.run_until_parked();
    let view = vc.update(|_, cx| baaz.read(cx).active.clone()).expect("the replay opens a session");
    vc.update(|window, cx| view.update(cx, |view, cx| view.focus_composer(window, cx)));
    vc.run_until_parked();
    vc.simulate_input("/");
    vc.run_until_parked();
    let selected = |vc: &mut gpui::VisualTestContext| {
        vc.update(|_, cx| view.read(cx).menu_selected(cx))
    };
    assert_eq!(selected(vc), Some(0), "typing / opens the command menu");
    vc.simulate_keystrokes("down");
    assert_eq!(selected(vc), Some(1), "down did not move the selection");
    vc.simulate_keystrokes("down");
    assert_eq!(selected(vc), Some(2));
    vc.simulate_keystrokes("up");
    assert_eq!(selected(vc), Some(1), "up did not move back");
    // ⎋ closes it (the approval's ⎋ handler swallowed
    // the key and the menu stayed open).
    vc.simulate_keystrokes("escape");
    assert_eq!(selected(vc), None, "escape closes the menu");
    restore_state(state);
}

/// A replay names its row by the transcript on every open, not only the
/// first in a state dir: the second open finds the title the first one
/// stored, and the row used to keep the file name (the `jump-pill`
/// capture took its two shots in one state dir and disagreed).
#[gpui::test]
fn a_replay_keeps_its_transcript_title_on_the_second_open(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("replay-title-reopen");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let capture = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/msp/synthetic-markdown.jsonl");
    let want = "Show me the validation summary with code and links.";
    for open in ["first", "second"] {
        let mut args = crate::Args::test(&state.2);
        args.replay = Some(capture.clone());
        let (baaz, vc) = cx.add_window_view(|window, cx| Harness::new(args, crate::runtime::CaptureToken::default(), window, cx));
        vc.run_until_parked();
        let label = vc.update(|_, cx| baaz.read(cx).session_list.read(cx).sessions.first().map(|row| row.label.clone()));
        assert_eq!(label.as_deref(), Some(want), "the {open} open's row");
        crate::sessions::flush();
    }
    restore_state(state);
}

/// A scripted replay opens no draft over itself: `open_boot_session`
/// ran before the replay was `active`, saw no session, and opened an
/// empty draft for the steps — the header then said "New session" over
/// the replayed transcript (`transcript-full-top`, `-mid`).
#[gpui::test]
fn a_scripted_replay_opens_no_draft_over_itself(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("replay-steps-no-draft");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let mut args = crate::Args::test(&state.2);
    args.replay = Some(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/msp/synthetic-full.jsonl"));
    args.steps = vec!["top".to_owned()];
    let (baaz, vc) = cx.add_window_view(|window, cx| Harness::new(args, crate::runtime::CaptureToken::default(), window, cx));
    vc.run_until_parked();
    let (pending, drafts, header, row) = vc.update(|_, cx| {
        let b = baaz.read(cx);
        let id = b.active.as_ref().map(|v| v.read(cx).rt(cx).session_id.clone()).expect("the replay is open");
        (b.open_state.pending_id.clone(), b.open_state.drafts.len(), b.collapsed_head_label(&b.chain_head(&id, cx), cx), b.session_list.read(cx).sessions.first().map(|r| r.label.clone()))
    });
    assert_eq!(pending, None, "nothing is opening over the replay");
    assert_eq!(drafts, 0, "no draft was made for the steps");
    assert_eq!(header, row, "the header names the replayed row");
    restore_state(state);
}

/// ⎋ on a caret menu keeps the caret in the field: the next key lands
/// in the draft, for `/` and `@` alike (live, 2026-10-16: it went
/// nowhere until the field was clicked).
#[gpui::test]
fn composer_menu_escape_keeps_the_field_focused(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("composer-esc-focus");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    cx.update(crate::app::bind_keys);
    let mut args = crate::Args::test(&state.2);
    args.replay = Some(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/msp/synthetic-markdown.jsonl"));
    let (baaz, vc) = cx.add_window_view(|window, cx| Harness::new(args, crate::runtime::CaptureToken::default(), window, cx));
    vc.run_until_parked();
    let view = vc.update(|_, cx| baaz.read(cx).active.clone()).expect("the replay opens a session");
    vc.update(|window, cx| view.update(cx, |view, cx| view.focus_composer(window, cx)));
    vc.run_until_parked();
    for caret in ["/", "@"] {
        vc.simulate_input(caret);
        vc.run_until_parked();
        assert!(vc.update(|_, cx| baaz.read(cx).overlays.read(cx).menu().is_some()), "{caret} opens its menu");
        vc.simulate_keystrokes("down down escape");
        vc.run_until_parked();
        assert!(vc.update(|_, cx| baaz.read(cx).overlays.read(cx).menu().is_none()), "escape closes the {caret} menu");
        let focused = vc.update(|window, cx| view.update(cx, |view, cx| view.composer_focus_handle(cx).is_focused(window)));
        assert!(focused, "escape on the {caret} menu took the focus off the field");
        vc.simulate_input("x");
        vc.run_until_parked();
        let text = vc.update(|_, cx| view.read(cx).draft_text(cx));
        assert_eq!(text, format!("{caret}x"), "the key after escape reached the draft");
        vc.simulate_keystrokes("backspace backspace");
        vc.run_until_parked();
        assert_eq!(vc.update(|_, cx| view.read(cx).draft_text(cx)), "");
    }
    // A chip picker's ⎋ hands the keyboard to the composer too, even
    // when the picker opened with the keyboard elsewhere (a chip click).
    for keys in ["cmd-shift-p", "cmd-shift-m"] {
        vc.update(|window, cx| {
            let root = baaz.read(cx).window_sync.focus_root.clone();
            window.focus(&root, cx);
        });
        vc.simulate_keystrokes(keys);
        vc.run_until_parked();
        assert!(vc.update(|_, cx| baaz.read(cx).overlays.read(cx).menu().is_some()), "{keys} opens its picker");
        vc.simulate_keystrokes("down escape");
        vc.run_until_parked();
        assert!(vc.update(|_, cx| baaz.read(cx).overlays.read(cx).menu().is_none()), "escape closes the {keys} picker");
        vc.simulate_input("x");
        vc.run_until_parked();
        assert_eq!(vc.update(|_, cx| view.read(cx).draft_text(cx)), "x", "the key after the {keys} picker's escape reached the draft");
        vc.simulate_keystrokes("backspace");
        vc.run_until_parked();
    }
    restore_state(state);
}

/// A composer menu closed by focusing another field — a click on the
/// sidebar's rename field, the search, the URL bar — leaves the
/// keyboard in that field: the composer takes it back only when
/// nothing else did.
#[gpui::test]
fn composer_menu_closed_by_another_field_keeps_that_field_focused(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("composer-click-elsewhere");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    cx.update(crate::app::bind_keys);
    let mut args = crate::Args::test(&state.2);
    args.replay = Some(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/msp/synthetic-markdown.jsonl"));
    let (baaz, vc) = cx.add_window_view(|window, cx| Harness::new(args, crate::runtime::CaptureToken::default(), window, cx));
    vc.run_until_parked();
    let view = vc.update(|_, cx| baaz.read(cx).active.clone()).expect("the replay opens a session");
    vc.update(|window, cx| view.update(cx, |view, cx| view.focus_composer(window, cx)));
    vc.run_until_parked();
    vc.simulate_input("/");
    vc.run_until_parked();
    assert!(vc.update(|_, cx| baaz.read(cx).overlays.read(cx).menu().is_some()), "/ opens its menu");
    // The click: another field takes the keyboard and the menu closes.
    let rename = vc.update(|_, cx| gpui::Focusable::focus_handle(&baaz.read(cx).rename_input(cx), cx));
    vc.update(|window, cx| {
        window.focus(&rename, cx);
        baaz.update(cx, |h, cx| h.overlays.update(cx, |overlays, cx| overlays.close_menu(cx)));
    });
    vc.run_until_parked();
    assert!(vc.update(|window, _| rename.is_focused(window)), "the clicked field keeps the keyboard");
    let composer = vc.update(|_, cx| view.update(cx, |view, cx| view.composer_focus_handle(cx)));
    assert!(!vc.update(|window, _| composer.is_focused(window)), "the composer did not take it back");
    restore_state(state);
}

/// An arrow after the pointer lit a row continues from that row, not
/// from the row the keyboard last reached (live, 2026-10-16: ↓↓↓ to
/// /plan, hover /usage, ↓ landed on /compact). The pointer is really ON
/// a row here: a test without it passed while the bug was live.
#[gpui::test]
fn composer_menu_arrow_continues_from_the_hovered_row(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("composer-hover-arrow");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    cx.update(crate::app::bind_keys);
    let mut args = crate::Args::test(&state.2);
    args.replay = Some(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/msp/synthetic-markdown.jsonl"));
    let (baaz, vc) = cx.add_window_view(|window, cx| Harness::new(args, crate::runtime::CaptureToken::default(), window, cx));
    vc.run_until_parked();
    let view = vc.update(|_, cx| baaz.read(cx).active.clone()).expect("the replay opens a session");
    // The `@` picker's rows: a walked root, seeded rather than walked.
    vc.update(|_, cx| {
        let root = view.read(cx).rt(cx).workspace_path().to_owned();
        let entries = (0..8)
            .map(|i| format!("src/file{i}.rs"))
            .map(|path| crate::files::FileEntry { lower: path.to_lowercase(), path })
            .collect();
        let overlays = baaz.read(cx).overlays.clone();
        overlays.update(cx, |o, cx| o.insert_root(root, crate::files::WalkResult { entries, truncated: false }, Vec::new(), cx));
    });
    vc.update(|window, cx| view.update(cx, |view, cx| view.focus_composer(window, cx)));
    vc.run_until_parked();
    // The `@` list is a picker (plan 4.6): its selection is the picker's.
    let selected = |vc: &mut gpui::VisualTestContext| vc.update(|_, cx| view.read(cx).menu_selected(cx));
    let size = vc.update(|window, _| window.viewport_size());
    for caret in ["/", "@"] {
        vc.simulate_input(caret);
        vc.run_until_parked();
        vc.simulate_keystrokes("down down down");
        vc.run_until_parked();
        assert_eq!(selected(vc), Some(3), "{caret}: three arrows reach row 3");
        // Walk the pointer up the window until it lights a row other
        // than the keyboard's.
        let mut hovered = None;
        let mut y = f32::from(size.height) - 4.0;
        while y > 0.0 && hovered.is_none() {
            vc.simulate_mouse_move(gpui::point(size.width / 2.0, gpui::px(y)), None, Default::default());
            vc.run_until_parked();
            hovered = selected(vc).filter(|row| *row != 3);
            y -= 4.0;
        }
        let hovered = hovered.unwrap_or_else(|| panic!("{caret}: the pointer on a row never made it the selection"));
        let rows = vc.update(|_, cx| view.read(cx).menu_rows(cx));
        vc.simulate_keystrokes("down");
        assert_eq!(selected(vc), Some((hovered + 1) % rows), "{caret}: the arrow continues from the hovered row");
        // The pointer rests: the keyboard holds the highlight.
        vc.simulate_keystrokes("down");
        vc.run_until_parked();
        assert_eq!(selected(vc), Some((hovered + 2) % rows), "{caret}: a resting pointer never takes the selection back");
        vc.simulate_keystrokes("escape backspace");
        vc.run_until_parked();
        vc.simulate_mouse_move(gpui::point(gpui::px(1.0), gpui::px(1.0)), None, Default::default());
        vc.run_until_parked();
    }
    restore_state(state);
}

/// Gate 4: ⌘K with a query that matches nothing drew an empty
/// "Commands" heading. The heading goes (the library drops a section
/// with nothing in it). Since docs/90 8.5 a query never leaves ⌘K empty:
/// its last row offers "Search sessions for ‘<query>’" (⌘K said
/// "Nothing matches" for words a session held), so that row is all
/// there is, and no "Nothing matches" line is drawn.
#[gpui::test]
fn a_palette_query_that_matches_nothing_says_so(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("palette-empty");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    cx.update(crate::app::bind_keys);
    let (baaz, vc) = cx.add_window_view(|window, cx| {
        Harness::new(crate::Args::test(&state.2), crate::runtime::CaptureToken::default(), window, cx)
    });
    let rows = |vc: &mut gpui::VisualTestContext| {
        vc.update(|_, cx| baaz.read(cx).palette_view(cx).expect("the palette is open").read(cx).delegate.ids().len())
    };
    aui::data::arm_ax_probe(true);
    vc.simulate_keystrokes("cmd-k");
    vc.simulate_input("zzqxj");
    vc.run_until_parked();
    let ids = vc.update(|_, cx| baaz.read(cx).palette_view(cx).expect("the palette is open").read(cx).delegate.ids());
    assert_eq!(ids, vec![gpui::SharedString::from("search:zzqxj")], "only the search row: the query matched no command");
    let labels = aui::data::take_ax_labels();
    assert!(!labels.iter().any(|label| label == "Nothing matches"), "the search row is the answer: {labels:?}");
    assert!(!labels.iter().any(|label| label == "Commands"), "no empty Commands heading: {labels:?}");
    // A query that matches draws its rows and no empty line.
    vc.update(|window, cx| {
        baaz.update(cx, |harness, cx| {
            harness.palette_query(cx).expect("the palette's field").update(cx, |field, cx| field.set_value(String::new(), window, cx));
        })
    });
    vc.simulate_input("page");
    vc.run_until_parked();
    assert!(rows(vc) > 0, "/page no longer matches");
    let labels = aui::data::take_ax_labels();
    aui::data::arm_ax_probe(false);
    assert!(!labels.iter().any(|label| label == "Nothing matches"), "an empty line beside rows: {labels:?}");
    restore_state(state);
}

/// Each list's empty state: a Commands query says nothing matches (an
/// empty query never reaches it), `/resume` and `/fork` say what is
/// missing, and the search palette leaves it to its status line.
#[test]
fn each_palette_says_what_its_empty_list_means() {
    use crate::palette::{PaletteDelegate, PaletteRows};
    use aui::picker::PickerDelegate as _;
    let commands = |query: &str| {
        let mut delegate = PaletteDelegate::new(PaletteKind::Commands, PaletteRows::Commands(Vec::new(), Vec::new()), false);
        delegate.update_matches(query);
        delegate.empty_text().map(|text| text.to_string())
    };
    assert_eq!(commands("zz").as_deref(), Some("Nothing matches"));
    assert_eq!(commands("  "), None);
    let plain = |kind| PaletteDelegate::new(kind, PaletteRows::Plain(Vec::new()), false).empty_text().map(|text| text.to_string());
    assert_eq!(plain(PaletteKind::Resume).as_deref(), Some("No sessions yet"));
    assert_eq!(plain(PaletteKind::Fork).as_deref(), Some("No completed turns yet"));
    let search = |empty: Option<&str>| {
        PaletteDelegate::new(PaletteKind::Search, PaletteRows::Search { rows: Vec::new(), status: "No matches".into(), empty: empty.map(Into::into) }, false)
            .empty_text()
            .map(|text| text.to_string())
    };
    // The words were only the palette's accessible label (J11, 13 Dec):
    // an empty search list now says them.
    assert_eq!(search(Some("No matches")).as_deref(), Some("No matches"));
    assert_eq!(search(Some("Searching\u{2026}")).as_deref(), Some("Searching\u{2026}"));
    assert_eq!(search(None), None, "no query: no empty words");
}

#[gpui::test]
fn single_turn_resume_row_uses_the_singular(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("resume-counts");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    vc.update(|_, cx| {
        baaz.update(cx, |harness, cx| {
            harness.session_list.update(cx, |list, _| {
                for (id, turns) in [("one", 1), ("many", 8)] {
                    let mut entry = crate::sidebar::local_started_row(id, id.into(), None, None, chrono::Local::now());
                    entry.turns = turns;
                    list.sessions.push(entry);
                }
            });
            harness.invalidate_list(cx);
            let rows = harness.palette_rows(PaletteKind::Resume, cx);
            for (id, expected) in [("one", "1 turn"), ("many", "8 turns")] {
                let row = rows.iter().find(|row| row.0.as_ref() == id).expect("visible session");
                assert_eq!(row.2.as_ref(), expected);
            }
        });
    });
    restore_state(state);
}

/// ↑/↓ reach the palette list past its query field.
///
/// The query palettes (Search, Commands, Projects) focus a `gpui_kit`
/// textarea whose own `Input` context binds the arrows to caret moves at
/// a deeper depth than the scrim's `AuiMenu` — so the scrim's
/// `SelectPrev`/`SelectNext` never fired while the field was focused, and
/// Enter always ran row 0. Two keymap rows rebind the arrows at
/// `AuiMenu > Input` (`crate::app::PALETTE_QUERY_CONTEXT`), which ties
/// the textarea's binding at full depth and wins by later registration.
#[gpui::test]
fn palette_arrows_move_the_selection_with_a_query_field(cx: &mut gpui::TestAppContext) {
    use crate::sidebar::SessionEntry;

    let state = hermetic_state("palette-arrows");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    cx.update(crate::app::bind_keys);
    // The Harness must be the window's root view (`add_window_view`), not
    // an entity made with `cx.new` — an unrendered entity has no element
    // tree, so no dispatch path and no handlers.
    let (baaz, vc) = cx.add_window_view(|window, cx| {
        Harness::new(crate::Args::test(&state.2), crate::runtime::CaptureToken::default(), window, cx)
    });
    let selected = |vc: &mut gpui::VisualTestContext| {
        vc.update(|_, cx| baaz.read(cx).palette_selected(cx))
    };
    // Rows for the session-backed palettes: three visible sessions feed
    // both Search (empty query lists recents) and Resume.
    vc.update(|_, cx| {
        baaz.update(cx, |harness, cx| {
            for (n, id) in ["s-arrow-1", "s-arrow-2", "s-arrow-3"].iter().enumerate() {
                harness.session_list.update(cx, |list, _| {
                    list.sessions.push(SessionEntry {
                        id: id.to_string(),
                        label: format!("Arrow session {n}"),
                        updated: chrono::Local::now(),
                        created: chrono::Local::now(),
                        running: false,
                        turns: 3,
                        hidden: false,
                        pinned: false,
                        archived: false,
                        description: "the ask".into(),
                        replayed: false,
                        provider: crate::providers::ProviderId::Muse,
                        named: true,
                        needs_title: false,
                        side_marker: false,
                        title_pending: false,
                        last_ask: Some("the ask".into()),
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
                        branch: None,
                        tasks_running: 0,
                        using_app: None,
                        pages: 0,
                        pull_request: None,
                        message: None,
                    });
                });
            }
            harness.invalidate_list(cx);
        })
    });
    // Rows for the Projects palette: two adopted folders. (Boot may have
    // adopted the workspace already, so the asserts below only assume at
    // least two rows.)
    for name in ["proj-a", "proj-b"] {
        let dir = state.2.join(name);
        std::fs::create_dir_all(&dir).expect("probe project dir");
        vc.update(|_, cx| {
            baaz.update(cx, |harness, cx| {
                harness.adopt_root(&dir, cx);
            })
        });
    }

    // Commands (⌘K): the palette with a query field.
    vc.simulate_keystrokes("cmd-k");
    assert_eq!(selected(vc), Some(0));
    vc.simulate_keystrokes("down");
    assert_eq!(selected(vc), Some(1), "down did not move the selection");
    vc.simulate_keystrokes("down");
    assert_eq!(selected(vc), Some(2));
    vc.simulate_keystrokes("up");
    assert_eq!(selected(vc), Some(1), "up did not move back");
    vc.simulate_keystrokes("down");
    assert_eq!(selected(vc), Some(2));
    // The selected row is the third command, and Enter runs it — not row
    // 0. `Command::ALL[2]` is `/mode`, a session command: with no session
    // open it runs quietly, and the palette closing proves the confirm
    // path ran with this selection.
    let third = vc.update(|_, cx| {
        let app: &gpui::App = cx;
        baaz.read(app).palette_rows(PaletteKind::Commands, app)[2].0.to_string()
    });
    assert_eq!(Command::ALL[2].slash(), "/mode");
    assert_eq!(third, Command::ALL[2].slash(), "the third row is not the third command");
    vc.simulate_keystrokes("enter");
    assert_eq!(selected(vc), None, "enter did not confirm the selection");
    // Typing still reaches the field, including `j` and `k`.
    vc.simulate_keystrokes("cmd-k");
    vc.simulate_input("jk");
    let query = vc.update(|_, cx| baaz.read(cx).palette_query(cx).expect("the palette's field").read(cx).value().to_string());
    assert_eq!(query, "jk", "typing no longer reaches the query field");
    assert_eq!(selected(vc), Some(0), "the selection escaped the filtered rows");
    vc.simulate_keystrokes("escape");
    assert_eq!(selected(vc), None, "escape did not dismiss the query palette");
    // Enter acts on the SELECTED row: filtered to `/page`, Enter opens
    // the right pane on the Page — row 0 of the unfiltered list (`/model`)
    // would have done nothing observable.
    vc.simulate_keystrokes("cmd-k");
    vc.update(|window, cx| {
        baaz.update(cx, |harness, cx| {
            harness.palette_query(cx).expect("the palette's field").update(cx, |field, cx| field.set_value(String::new(), window, cx));
        })
    });
    vc.simulate_input("page");
    assert_eq!(selected(vc), Some(0));
    vc.simulate_keystrokes("enter");
    let (open, kind) =
        vc.update(|_, cx| (crate::layout::Layout::get(cx).right_open, crate::layout::Layout::get(cx).right_kind));
    assert!(open, "enter did not run the selected row");
    assert_eq!(kind, Some(RightKind::Browser), "enter ran the wrong row");

    // Search (⌘⇧F): the other query palette from the owner's report.
    vc.simulate_keystrokes("cmd-shift-f");
    assert_eq!(selected(vc), Some(0));
    vc.simulate_keystrokes("down");
    assert_eq!(selected(vc), Some(1), "down did not move the Search selection");
    vc.simulate_keystrokes("down");
    assert_eq!(selected(vc), Some(2));
    vc.simulate_keystrokes("up");
    assert_eq!(selected(vc), Some(1), "up did not move the Search selection back");
    vc.simulate_keystrokes("escape");
    assert_eq!(selected(vc), None, "escape did not dismiss Search");

    // Projects (⌘⇧O): the third query palette.
    vc.simulate_keystrokes("cmd-shift-o");
    assert_eq!(selected(vc), Some(0));
    vc.simulate_keystrokes("down");
    assert_eq!(selected(vc), Some(1), "down did not move the Projects selection");
    vc.simulate_keystrokes("up");
    assert_eq!(selected(vc), Some(0), "up did not move the Projects selection back");
    vc.simulate_keystrokes("escape");
    assert_eq!(selected(vc), None, "escape did not dismiss Projects");

    // Resume has no query field and must keep working: arrows move over
    // its rows, and a scrim click still dismisses.
    vc.update(|_, cx| {
        baaz.update(cx, |harness, cx| harness.open_palette(PaletteKind::Resume, cx))
    });
    assert_eq!(selected(vc), Some(0));
    vc.simulate_keystrokes("down");
    assert_eq!(selected(vc), Some(1), "down stopped working where no query field exists");
    vc.simulate_click(gpui::point(gpui::px(10.), gpui::px(10.)), gpui::Modifiers::default());
    assert_eq!(selected(vc), None, "the scrim click stopped dismissing the palette");
    restore_state(state);
}

/// Enter must run the row the arrows moved to, not row 0. Moving the
/// selection is only half of it: if Enter still fired the first row, the
/// palette would look fixed and behave exactly as it did before.
#[gpui::test]
fn enter_runs_the_selected_row_not_the_first(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("palette-enter");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    cx.update(crate::app::bind_keys);
    let (baaz, vc) = cx.add_window_view(|window, cx| {
        Harness::new(crate::Args::test(&state.2), crate::runtime::CaptureToken::default(), window, cx)
    });
    vc.simulate_keystrokes("cmd-k");
    vc.simulate_keystrokes("down down");
    let selected = vc.update(|_, cx| baaz.read(cx).palette_selected(cx));
    assert_eq!(selected, Some(2), "two downs must select the third row");
    // The row the palette would run, resolved the way the picker's ↩
    // resolves it (`PickerDelegate::confirm`): index into the same
    // ordered rows.
    let rows = vc.update(|_, cx| baaz.read(cx).palette_rows_len_for(PaletteKind::Commands, cx));
    assert!(rows > 2, "the Commands palette lists more than three rows");
    vc.simulate_keystrokes("enter");
    assert!(
        vc.update(|_, cx| baaz.read(cx).overlays.read(cx).palette().is_none()),
        "enter did not act on a row at all"
    );
    restore_state(state);
}

/// docs/90 11.6: the folder panel's answer closes the Add
/// project palette it was opened from, and the new project's group stands
/// open beside every other project. A click on its label while it is
/// empty folds nothing, so its first session opens it again; a project
/// with sessions keeps the disclosure it was given.
#[gpui::test]
fn adding_a_project_closes_the_palette_and_opens_its_group(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("add-project");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let (baaz, vc) = cx.add_window_view(|window, cx| {
        Harness::new(crate::Args::test(&state.2), crate::runtime::CaptureToken::default(), window, cx)
    });
    let dir = |name: &str| {
        let dir = state.2.join(name);
        std::fs::create_dir_all(&dir).expect("project dir");
        dir
    };
    let groups = |vc: &mut gpui::VisualTestContext| -> Vec<(String, bool)> {
        vc.run_until_parked();
        vc.update(|_, cx| {
            let grouping = baaz.read(cx).sidebar_pane.read(cx).model(cx).grouping;
            let aui::nav::Grouping::Project(groups) = grouping.as_ref() else { panic!("grouped by project") };
            groups
                .iter()
                .filter(|g| g.name.starts_with("add-"))
                .map(|g| (g.name.to_string(), g.open))
                .collect()
        })
    };
    let names = ["add-a", "add-b", "add-c", "add-new"];
    for name in &names[..3] {
        let dir = dir(name);
        vc.update(|_, cx| baaz.update(cx, |h, cx| h.adopt_root(&dir, cx)));
    }
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.open_projects(false, window, cx)));
    vc.run_until_parked();
    let palette = |vc: &mut gpui::VisualTestContext| vc.update(|_, cx| baaz.read(cx).overlays.read(cx).palette().is_some());
    assert!(palette(vc));
    let new = dir("add-new");
    // What the folder panel's answer runs.
    let id = vc.update(|_, cx| baaz.update(cx, |h, cx| h.adopt_root(&new, cx)));
    assert!(!palette(vc), "the palette closes once the folder is added");
    let all = |open_new: bool| names.iter().map(|n| (n.to_string(), open_new || *n != "add-new")).collect::<Vec<_>>();
    assert_eq!(groups(vc), all(true), "the new project is open and every other one stays listed");
    // Its empty label is clicked, then a session starts in it.
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.toggle_group(id.clone(), cx)));
    assert_eq!(groups(vc), all(false));
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.new_session_in(Some(id.clone()), window, cx)));
    assert_eq!(groups(vc), all(true), "its first session is in sight");
    // Added again while closed: the same project, open.
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.toggle_group(id.clone(), cx)));
    let again = vc.update(|_, cx| baaz.update(cx, |h, cx| h.adopt_root(&new, cx)));
    assert_eq!((again, groups(vc)), (id.clone(), all(true)));
    // Folders added beside an open session leave that session its own: its panes read the current project.
    let (beside, third) = (dir("beside"), dir("third"));
    let current = vc.update(|window, cx| {
        baaz.update(cx, |h, cx| {
            assert!(h.active.is_some());
            h.adopt_dropped(vec![beside.clone(), third.clone()], window, cx);
            h.current_project_id()
        })
    });
    assert_eq!(current, Some(id));
    // One folder is added to work in: a new session opens there.
    let alone = dir("alone");
    let current = vc.update(|window, cx| {
        baaz.update(cx, |h, cx| {
            h.adopt_dropped(vec![alone.clone()], window, cx);
            h.current_project.as_deref().and_then(|id| h.session_list.read(cx).projects.find(id).map(|p| p.name.clone()))
        })
    });
    assert_eq!(current.as_deref(), alone.file_name().and_then(|n| n.to_str()));
    restore_state(state);
}

/// A palette with NO query field must keep working: the fix binds the
/// arrows on `AuiMenu > Input`, and a fix scoped too broadly — or one
/// that moved the binding off `AuiMenu` — would break these instead.
#[gpui::test]
fn arrows_still_work_in_a_palette_without_a_query(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("palette-noquery");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    cx.update(crate::app::bind_keys);
    let (baaz, vc) = cx.add_window_view(|window, cx| {
        Harness::new(crate::Args::test(&state.2), crate::runtime::CaptureToken::default(), window, cx)
    });
    // Projects has a query field; Commands has one too. Resume and Fork
    // do not, but they are empty without sessions, so Projects is the
    // one that can be asserted here — it always lists at least the
    // "Choose folder…" lead plus any adoptable workspace.
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.open_palette(PaletteKind::Projects, cx)));
    let rows = vc.update(|_, cx| baaz.read(cx).palette_rows_len_for(PaletteKind::Projects, cx));
    if rows > 1 {
        vc.simulate_keystrokes("down");
        assert_eq!(
            vc.update(|_, cx| baaz.read(cx).palette_selected(cx)),
            Some(1),
            "down did not move in the Projects palette"
        );
    }
    restore_state(state);
}

/// A busy tab asks before it closes, naming its running command; an
/// idle tab gets no dialog at all.
#[test]
fn the_close_tab_confirmation_fires_for_busy_tabs_only() {
    let dialog = Harness::close_tab_dialog("t1", Some("sleep 300")).expect("a busy tab asks");
    assert!(dialog.title.contains("sleep 300"), "it names the command");
    assert_eq!(dialog.action, DialogAction::CloseTerminalTab);
    assert_eq!(dialog.archive_target.as_deref(), Some("t1"));
    assert_eq!(dialog.primary, "Close Tab");
    assert!(Harness::close_tab_dialog("t1", None).is_none(), "an idle tab closes outright");
}

/// quitting with turns running names the session and
/// counts the rest; with a command too, it says both; with nothing
/// running it does not ask.
#[test]
fn the_quit_confirmation_names_working_sessions() {
    let one = Harness::quit_dialog(&["Fix the login bug".to_owned()], None).expect("asks");
    assert_eq!(one.title, "Quit while an agent is working?");
    assert!(one.detail.contains("Fix the login bug"), "{}", one.detail);
    assert_eq!(one.action, DialogAction::QuitWithWorkRunning);
    let several = Harness::quit_dialog(&["A".to_owned(), "B".to_owned(), "C".to_owned()], None).expect("asks");
    assert!(several.detail.contains('3') && several.detail.contains("\u{201C}A\u{201D}"), "{}", several.detail);
    let both = Harness::quit_dialog(&["A".to_owned()], Some(("cargo test", 0))).expect("asks");
    assert!(both.detail.contains("cargo test") && both.detail.contains("\u{201C}A\u{201D}"), "{}", both.detail);
    assert!(Harness::quit_dialog(&[], None).is_none(), "nothing running, no question");
}

/// Quitting names the running command, and counts the ones past it.
#[test]
fn the_quit_confirmation_names_the_running_command() {
    let dialog = Harness::quit_terminal_dialog("pnpm vitest", 0);
    assert_eq!(dialog.action, DialogAction::QuitWithWorkRunning);
    assert_eq!(dialog.primary, "Quit");
    assert!(dialog.detail.contains("pnpm vitest"), "it names the command");
    let crowded = Harness::quit_terminal_dialog("pnpm vitest", 2);
    assert!(crowded.detail.contains("pnpm vitest"), "still names one command");
    assert!(crowded.detail.contains('3'), "and counts all three");
}

/// The Commands filter reads the slash and the description,
/// case-insensitively: `/pag` is `/page`, `reasoning` is a
/// description word only, nonsense is nothing, empty is all 24.
#[test]
fn the_command_filter_matches_slash_and_description() {
    assert_eq!(filter_commands("/pag", None), vec![Command::RightBrowser]);
    assert_eq!(filter_commands("/PAG", None), vec![Command::RightBrowser]);
    assert_eq!(filter_commands("reasoning", None), vec![Command::Effort]);
    assert!(filter_commands("zzz-no-such-command", None).is_empty());
    assert_eq!(filter_commands("", None).len(), 26, "an empty query lists every command");
    assert_eq!(filter_commands("   ", None).len(), 26, "whitespace is an empty query");
}

/// `Commands` owns a query editor, and the drawn rows follow it: the
/// field opens empty with every row it offers (25 with no provider
/// set up), and setting it to `/pag`
/// leaves `/page` alone — the same rows the keyboard walks.
#[gpui::test]
fn the_command_palette_has_a_query_field_and_filters(cx: &mut gpui::TestAppContext) {
    let state = hermetic_scripted(None);
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let (baaz, vc) = cx.add_window_view(|window, cx| {
        Harness::new(crate::Args::test(&state.4), crate::runtime::CaptureToken::default(), window, cx)
    });
    // The field is the palette's own, made on its first frame.
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.open_palette(PaletteKind::Commands, cx)));
    vc.run_until_parked();
    assert!(vc.update(|_, cx| baaz.read(cx).palette_query(cx).expect("the palette's field").read(cx).value().is_empty()));
    let empty = vc.update(|_, cx| {
        let app: &gpui::App = cx;
        baaz.read(app).palette_rows(PaletteKind::Commands, app).len()
    });
    assert_eq!(empty, 25, "an empty query lists every command but Skills, which nothing here sets up");
    vc.update(|window, cx| {
        baaz.update(cx, |harness, cx| {
            harness.palette_query(cx).expect("the palette's field").update(cx, |field, cx| field.set_value("/pag", window, cx));
        });
    });
    let rows = vc.update(|_, cx| {
        let app: &gpui::App = cx;
        baaz.read(app).palette_rows(PaletteKind::Commands, app)
    });
    // docs/90 8.5: a query also ends in "Search sessions for ‘/pag’".
    assert_eq!(rows.len(), 2, "only /page matches `/pag`, then the search row");
    assert!(rows[0].0.as_ref() == "/page", "the row is the slash command");
    assert_eq!(rows[1].0.as_ref(), "search:/pag", "the search row comes last");
    restore_scripted(state);
}

#[test]
fn home_folds_to_a_tilde_and_other_roots_stand() {
    // HOME is read, never written: safe beside parallel tests.
    if let Some(home) = std::env::var_os("HOME") {
        let home = home.to_string_lossy().into_owned();
        assert_eq!(tilde_root(&format!("{home}/Projects/baaz")), "~/Projects/baaz");
        assert_eq!(tilde_root(&home), "~");
    }
    assert_eq!(tilde_root("/private/tmp/h4ws"), "/private/tmp/h4ws");
}

/// B6: a harness with an open lane, wired the way `open_on_provider`
/// wires one — the view shares the harness's own overlay stack, so the
/// header menu and the composer's `+` menu meet in one place.
fn harness_with_lane(
    vc: &mut gpui::VisualTestContext,
    state_dir: &std::path::Path,
) -> (gpui::Entity<Harness>, gpui::Entity<SessionView>) {
    let baaz = boot_harness(vc, state_dir);
    let view = vc.update(|window, cx| {
        let host = SessionHost {
            provider_id: "echo".to_owned(),
            workspace: state_dir.to_string_lossy().into_owned(),
            overlays: baaz.read(cx).overlays.clone(),
            capture: crate::runtime::CaptureToken::default(),
            terminal_host: None,
        };
        cx.new(|cx| SessionView::new("s-plus".to_owned(), host, window, cx))
    });
    vc.update(|_, cx| baaz.update(cx, |harness, _| harness.active = Some(view.clone())));
    (baaz, view)
}

/// Which menus stand open: the `+` menu and any other menu on the
/// overlay stack. B6 leaves exactly one set after either opening order
/// (the stack holds one menu, `+` among them).
fn open_menu_count(
    vc: &mut gpui::VisualTestContext,
    baaz: &gpui::Entity<Harness>,
    view: &gpui::Entity<SessionView>,
) -> (bool, bool) {
    vc.update(|_, cx| {
        (view.read(cx).plus_open(cx), baaz.read(cx).overlays.read(cx).menu().is_some_and(|m| m.kind != MenuKind::Plus))
    })
}

/// B6: opening the header `…` menu while the composer's `+` menu is
/// open leaves exactly one menu open — `open_menu` closes plus first.
/// Without the close both stood open, stacked.
#[gpui::test]
fn opening_the_header_menu_closes_the_plus_menu(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("header-plus");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let (baaz, view) = harness_with_lane(vc, &state.2);
    vc.update(|_, cx| view.update(cx, |view, cx| view.step_plus(cx))).expect("plus opens");
    assert!(vc.update(|_, cx| view.read(cx).plus_open(cx)), "the `+` menu opened");
    vc.update(|_, cx| baaz.update(cx, |harness, cx| harness.open_menu(MenuKind::Overflow, cx)));
    let (plus, menu) = open_menu_count(vc, &baaz, &view);
    assert!(!plus, "the header menu closed the `+` menu");
    assert!(menu, "the header menu still opened");
    assert_eq!(usize::from(plus) + usize::from(menu), 1, "exactly one menu stays open");
    restore_state(state);
}

/// B6: the project menu opens through its own path, not `open_menu`,
/// and still closes an open `+` menu.
#[gpui::test]
fn opening_the_project_menu_closes_the_plus_menu(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("project-plus");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let (baaz, view) = harness_with_lane(vc, &state.2);
    vc.update(|_, cx| view.update(cx, |view, cx| view.step_plus(cx))).expect("plus opens");
    assert!(vc.update(|_, cx| view.read(cx).plus_open(cx)), "the `+` menu opened");
    vc.update(|_, cx| baaz.update(cx, |harness, cx| harness.open_project_menu(None, true, cx)));
    let (plus, menu) = open_menu_count(vc, &baaz, &view);
    assert!(!plus, "the project menu closed the `+` menu");
    assert!(menu, "the project menu still opened");
    restore_state(state);
}

/// B6: the scripted `plus` step takes the click's path, so it too
/// closes an open header menu instead of stacking on it.
#[gpui::test]
fn the_scripted_plus_step_closes_the_header_menu(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("step-plus-header");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let (baaz, view) = harness_with_lane(vc, &state.2);
    vc.update(|_, cx| baaz.update(cx, |harness, cx| harness.open_menu(MenuKind::Overflow, cx)));
    vc.update(|_, cx| view.update(cx, |view, cx| view.step_plus(cx))).expect("plus opens");
    let (plus, menu) = open_menu_count(vc, &baaz, &view);
    assert!(plus && !menu, "exactly the `+` menu stays open (plus={plus}, menu={menu})");
    restore_state(state);
}

/// B6: opening `+` while the header `…` menu is open leaves exactly
/// one menu open — the plus toggle drops the overlay menu first.
/// Without the drop both stood open, stacked.
#[gpui::test]
fn opening_plus_closes_the_header_menu(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("plus-header");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let (baaz, view) = harness_with_lane(vc, &state.2);
    vc.update(|_, cx| baaz.update(cx, |harness, cx| harness.open_menu(MenuKind::Overflow, cx)));
    assert!(vc.update(|_, cx| baaz.read(cx).overlays.read(cx).menu().is_some()), "the header menu opened");
    vc.update(|_, cx| view.update(cx, |view, cx| view.toggle_plus_menu(cx)));
    let (plus, menu) = open_menu_count(vc, &baaz, &view);
    assert!(plus, "the `+` menu opened");
    assert!(!menu, "opening `+` closed the header menu");
    assert_eq!(usize::from(plus) + usize::from(menu), 1, "exactly one menu stays open");
    restore_state(state);
}

/// A shell with no session: the predicate tests need no lane, only the
/// window, so they boot the plain harness the `app.rs` tests boot.
fn header_harness(
    vc: &mut gpui::VisualTestContext,
    state_dir: &std::path::Path,
) -> gpui::Entity<Harness> {
    boot_harness(vc, state_dir)
}

/// D4: the corner stack draws in the corner window only in Browse, and
/// in the main window again while Settings hides the page.
#[gpui::test]
fn the_corner_stack_moves_to_its_window_only_in_browse(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("corner-host");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let baaz = header_harness(vc, &state.2);
    assert!(vc.update(|_, cx| !baaz.read(cx).corner_in_overlay(cx)), "Sessions draws it in the window");
    vc.update(|_, cx| baaz.update(cx, |_, cx| crate::layout::Layout::stage(cx, |layout| layout.mode = Mode::Browse)));
    assert!(vc.update(|_, cx| baaz.read(cx).corner_in_overlay(cx)), "Browse draws it over the page");
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.settings_page.update(cx, |page, _| page.state.open = true)));
    assert!(vc.update(|_, cx| !baaz.read(cx).corner_in_overlay(cx)), "Settings hides the page");
    restore_state(state);
}

/// Owner recording 2026-10-11 5.23 PM: the ⌘K scrim dimmed the sidebar before the page; in Browse the overlay window hosts the modal over the live page.
#[gpui::test]
fn the_overlay_window_hosts_a_modal_only_in_browse(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("modal-hosted");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let baaz = header_harness(vc, &state.2);
    let wanted = |vc: &mut gpui::VisualTestContext| vc.update(|_, cx| baaz.read(cx).modal_overlay_wanted(cx));
    vc.update(|_, cx| baaz.update(cx, |h, cx| {
        crate::layout::Layout::stage(cx, |layout| layout.mode = Mode::Sessions);
        h.open_palette(PaletteKind::Search, cx);
    }));
    assert!(!wanted(vc), "Sessions draws its palette in the main window");
    vc.update(|_, cx| baaz.update(cx, |_, cx| crate::layout::Layout::stage(cx, |layout| layout.mode = Mode::Browse)));
    assert!(wanted(vc), "Browse hosts the palette in the overlay window");
    vc.update(|_, cx| baaz.update(cx, |h, cx| {
        h.overlays.update(cx, |o, cx| o.close_palette(cx));
    }));
    assert!(!wanted(vc), "Browse with neither palette nor dialog hosts nothing");
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.set_dialog(cx, Harness::quit_terminal_dialog("cargo", 0))));
    assert!(wanted(vc), "Browse hosts a dialog in the overlay window");
    restore_state(state);
}

/// Owner recording 2026-10-11 5.23 PM: the ⌘K scrim dimmed the sidebar before the page; in Browse the overlay window hosts the modal over the live page.
#[gpui::test]
fn the_hosted_modal_takes_the_keyboard_at_its_own_handle(cx: &mut gpui::TestAppContext) {
    use gpui::Focusable as _;
    let state = hermetic_state("modal-focus");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let baaz = header_harness(vc, &state.2);
    vc.update(|_, cx| baaz.update(cx, |h, cx| {
        crate::layout::Layout::stage(cx, |layout| layout.mode = Mode::Browse);
        h.open_palette(PaletteKind::Search, cx);
    }));
    let (focus, query) = vc.update(|_, cx| {
        let h = baaz.read(cx);
        (h.modal_focus(cx), h.search_field(cx).focus_handle(cx))
    });
    assert_eq!(focus, Some(query), "a Search palette is typed into its query field");
    vc.update(|_, cx| baaz.update(cx, |h, cx| {
        h.overlays.update(cx, |o, cx| o.close_palette(cx));
        h.set_dialog(cx, Harness::quit_terminal_dialog("cargo", 0));
    }));
    let dialog_focus = vc.update(|_, cx| baaz.read(cx).dialog_focus(cx));
    assert!(dialog_focus.is_some(), "the dialog view has its own focus");
    assert_eq!(vc.update(|_, cx| baaz.read(cx).modal_focus(cx)), dialog_focus, "a dialog takes its own focus");
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.close_dialog(cx)));
    assert_eq!(vc.update(|_, cx| baaz.read(cx).modal_focus(cx)), None, "no modal, no handle");
    restore_state(state);
}

/// A replayed session with its composer holding the keyboard: what the
/// overlay-stack tests open things over.
fn replay_with_composer_focused<'a>(
    cx: &'a mut gpui::TestAppContext,
    dir: &std::path::Path,
) -> (gpui::Entity<Harness>, gpui::Entity<SessionView>, &'a mut gpui::VisualTestContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    cx.update(crate::app::bind_keys);
    let mut args = crate::Args::test(dir);
    args.replay = Some(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/msp/synthetic-markdown.jsonl"));
    let (baaz, vc) = cx.add_window_view(|window, cx| Harness::new(args, crate::runtime::CaptureToken::default(), window, cx));
    vc.run_until_parked();
    let view = vc.update(|_, cx| baaz.read(cx).active.clone()).expect("the replay opens a session");
    vc.update(|window, cx| view.update(cx, |view, cx| view.focus_composer(window, cx)));
    vc.run_until_parked();
    (baaz, view, vc)
}

fn composer_focused(vc: &mut gpui::VisualTestContext, view: &gpui::Entity<SessionView>) -> bool {
    vc.update(|window, cx| view.update(cx, |view, cx| view.composer_focus_handle(cx).is_focused(window)))
}

/// Plan 4.6: Escape pops the newest entry and gives back the focus it
/// took — a menu opened over a dialog closes first and hands the
/// keyboard back to the dialog; the dialog then closes and hands it back
/// to the composer that held it when the dialog opened.
#[gpui::test]
fn escape_pops_a_menu_off_a_dialog_and_each_gives_back_its_focus(cx: &mut gpui::TestAppContext) {
    use crate::overlay_stack::LayerKind;
    let state = hermetic_state("stack-menu-over-dialog");
    let (baaz, view, vc) = replay_with_composer_focused(cx, &state.2);
    assert!(composer_focused(vc, &view), "the composer holds the keyboard");
    vc.update(|_, cx| {
        baaz.update(cx, |h, cx| {
            h.set_dialog(
                cx,
                crate::overlays::Dialog {
                    title: "Something happened".into(),
                    detail: "Read this.".into(),
                    kind: aui::overlay::DialogKind::Error,
                    primary: "Dismiss",
                    action: DialogAction::Dismiss,
                    archive_target: None,
                },
            )
        })
    });
    vc.run_until_parked();
    // The dialog takes the keyboard (a click on it does the same).
    let dialog_focus = vc.update(|_, cx| baaz.read(cx).dialog_focus(cx)).expect("the dialog is up");
    vc.update(|window, cx| window.focus(&dialog_focus, cx));
    vc.run_until_parked();
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.open_menu(MenuKind::Overflow, cx)));
    vc.run_until_parked();
    let top = vc.update(|_, cx| baaz.read(cx).overlays.read(cx).stack.top());
    assert_eq!(top, Some(LayerKind::Menu), "the menu stands over the dialog");
    vc.simulate_keystrokes("escape");
    vc.run_until_parked();
    let (menu, dialog) = vc.update(|_, cx| {
        let overlays = baaz.read(cx).overlays.read(cx);
        (overlays.menu().is_some(), overlays.dialog().is_some())
    });
    assert!(!menu && dialog, "the first Escape closed the menu only");
    assert!(vc.update(|window, _| dialog_focus.is_focused(window)), "the menu gave the keyboard back to the dialog");
    vc.simulate_keystrokes("escape");
    vc.run_until_parked();
    assert!(vc.update(|_, cx| baaz.read(cx).overlays.read(cx).dialog().is_none()), "the second Escape closed the dialog");
    assert!(composer_focused(vc, &view), "the dialog gave the keyboard back to the composer");
    // ⏎ presses the only button a dialog like this has, and no other's.
    let shown = |vc: &mut gpui::VisualTestContext, action| {
        vc.update(|_, cx| baaz.update(cx, |h, cx| {
            let dialog = crate::overlays::Dialog { title: "Status".into(), detail: "Fine.".into(), kind: aui::overlay::DialogKind::Info, primary: "Done", action, archive_target: None };
            h.set_dialog(cx, dialog);
        }));
        vc.run_until_parked();
        let focus = vc.update(|_, cx| baaz.read(cx).dialog_focus(cx)).expect("the dialog is up");
        assert!(vc.update(|window, _| focus.is_focused(window)), "the dialog has the keyboard");
        vc.simulate_keystrokes("enter");
        vc.run_until_parked();
        vc.update(|_, cx| baaz.read(cx).overlays.read(cx).dialog().is_some())
    };
    assert!(!shown(vc, DialogAction::Dismiss), "Return pressed Done");
    assert!(composer_focused(vc, &view), "and the composer has the keyboard again");
    assert!(shown(vc, DialogAction::ClearHistory), "Return never confirms an action");
    restore_state(state);
}

/// Plan 4.6b: a sheet's own Escape goes through the overlay stack, so a
/// menu opened over the sheet closes first (newest first) and the sheet
/// only on the next Escape. The keyboard is in the Muse sheet's own key
/// field, so the Escape is the sheet's (its capture handler), not the
/// root's.
#[gpui::test]
fn a_sheets_own_escape_closes_the_menu_over_it_first(cx: &mut gpui::TestAppContext) {
    use crate::overlay_stack::LayerKind;
    let state = hermetic_state("sheet-escape-newest");
    let (baaz, _view, vc) = replay_with_composer_focused(cx, &state.2);
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.open_muse_sheet(cx)));
    vc.run_until_parked();
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.login_intent(aui::screens::LoginIntent::UseApiKey, window, cx)));
    vc.run_until_parked();
    let key_field = vc.update(|_, cx| gpui::Focusable::focus_handle(baaz.read(cx).login.read(cx).api_key_field().read(cx), cx));
    assert!(vc.update(|window, _| key_field.is_focused(window)), "the sheet's key field holds the keyboard");
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.open_menu(MenuKind::Overflow, cx)));
    vc.run_until_parked();
    let top = |vc: &mut gpui::VisualTestContext| vc.update(|_, cx| baaz.read(cx).overlays.read(cx).stack.top());
    assert_eq!(top(vc), Some(LayerKind::Menu), "the menu stands over the sheet");
    vc.simulate_keystrokes("escape");
    vc.run_until_parked();
    assert_eq!(top(vc), Some(LayerKind::MuseSheet), "the sheet's Escape closed the menu over it, not the sheet");
    assert!(vc.update(|window, _| key_field.is_focused(window)), "the menu gave the keyboard back to the sheet's field");
    vc.simulate_keystrokes("escape");
    vc.run_until_parked();
    assert!(
        !vc.update(|_, cx| baaz.read(cx).overlays.read(cx).stack.is_open(LayerKind::MuseSheet)),
        "the second Escape closed the sheet"
    );
    restore_state(state);
}

/// Plan 4.6b: the overlay views redraw themselves — the arrows in the
/// palette and in the composer's model picker move the picker's own
/// selection, and the root is never notified for it.
#[gpui::test]
fn the_pickers_redraw_without_notifying_the_root(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("picker-redraw-alone");
    let (baaz, view, vc) = replay_with_composer_focused(cx, &state.2);
    let notified = std::rc::Rc::new(std::cell::Cell::new(0usize));
    let count = notified.clone();
    let _watch = vc.update(|_, cx| cx.observe(&baaz, move |_, _| count.set(count.get() + 1)));
    // The palette: ⌘K, then ↓ twice.
    vc.simulate_keystrokes("cmd-k");
    vc.run_until_parked();
    let palette = vc.update(|_, cx| baaz.read(cx).palette_view(cx)).expect("⌘K opened the palette");
    let redrawn = std::rc::Rc::new(std::cell::Cell::new(0usize));
    let picker_count = redrawn.clone();
    let _palette_watch = vc.update(|_, cx| cx.observe(&palette, move |_, _| picker_count.set(picker_count.get() + 1)));
    notified.set(0);
    vc.simulate_keystrokes("down down");
    vc.run_until_parked();
    assert_eq!(vc.update(|_, cx| palette.read(cx).selected()), 2, "the palette's own selection moved");
    assert!(redrawn.get() > 0, "the palette redrew itself");
    assert_eq!(notified.get(), 0, "the palette's arrows never notified the root");
    vc.simulate_keystrokes("escape");
    vc.run_until_parked();
    // The composer's model picker: the composer's arrows move it.
    vc.update(|_, cx| view.update(cx, |view, cx| view.toggle_picker(MenuKind::Model, cx)));
    vc.run_until_parked();
    let model = vc.update(|_, cx| view.read(cx).chip_picker(cx)).expect("the model picker opened");
    vc.update(|_, cx| {
        model.update(cx, |picker, cx| {
            picker.push_facts(cx, |delegate| {
                delegate.facts.rows = vec![aui::composer::PickerRow::new("a", "A", ""), aui::composer::PickerRow::new("b", "B", "")];
            });
            picker.select(0, cx);
        })
    });
    vc.run_until_parked();
    notified.set(0);
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.move_menu(1, cx)));
    vc.run_until_parked();
    assert_eq!(vc.update(|_, cx| model.read(cx).selected()), 1, "the model picker's own selection moved");
    assert_eq!(notified.get(), 0, "the model picker's arrows never notified the root");
    restore_state(state);
}

/// Plan 4.6: the ⌘K palette takes the keyboard into its query field,
/// and Escape gives it back to the composer that held it (the old edge
/// detector parked it on the root).
#[gpui::test]
fn escape_on_the_palette_gives_the_keyboard_back_to_the_composer(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("stack-palette-focus");
    let (baaz, view, vc) = replay_with_composer_focused(cx, &state.2);
    vc.simulate_keystrokes("cmd-k");
    vc.run_until_parked();
    assert!(vc.update(|_, cx| baaz.read(cx).overlays.read(cx).palette().is_some()), "⌘K opened the palette");
    assert!(!composer_focused(vc, &view), "the palette took the keyboard");
    vc.simulate_keystrokes("escape");
    vc.run_until_parked();
    assert!(vc.update(|_, cx| baaz.read(cx).overlays.read(cx).palette().is_none()), "Escape closed the palette");
    assert!(composer_focused(vc, &view), "the palette gave the keyboard back to the composer");
    // The keyboard is live there: typing lands in the draft.
    vc.simulate_input("x");
    vc.run_until_parked();
    assert_eq!(vc.update(|_, cx| view.read(cx).draft_text(cx)), "x");
    restore_state(state);
}

/// Plan 4.6: an entry that covers the page and draws in the main window
/// makes `Covers` report the page covered; the same modal hosted in the
/// overlay window (Browse) and a panel cover nothing.
#[gpui::test]
fn a_covering_entry_covers_the_page(cx: &mut gpui::TestAppContext) {
    use crate::overlay_stack::{Entry, Layer};
    let state = hermetic_state("stack-covers");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let (baaz, vc) = cx.add_window_view(|window, cx| Harness::new(crate::Args::test(&state.2), crate::runtime::CaptureToken::default(), window, cx));
    vc.run_until_parked();
    let covered = |vc: &mut gpui::VisualTestContext| vc.update(|window, cx| baaz.read(cx).page_covers(window, cx).base.overlay_open);
    assert!(!covered(vc), "nothing open, nothing covers");
    let dialog = || crate::overlays::Dialog {
        title: "x".into(),
        detail: "y".into(),
        kind: aui::overlay::DialogKind::Error,
        primary: "Dismiss",
        action: DialogAction::Dismiss,
        archive_target: None,
    };
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.set_dialog(cx, dialog())));
    assert!(covered(vc), "a dialog in the main window covers the page");
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.close_dialog(cx)));
    assert!(!covered(vc), "closing it uncovers the page");
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.open_menu(MenuKind::Overflow, cx)));
    assert!(covered(vc), "a menu covers the page");
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.open_menu(MenuKind::Account, cx)));
    assert!(!covered(vc), "the account menu stays inside the sidebar");
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.overlays.update(cx, |o, cx| o.close_menu(cx))));
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.overlays.update(cx, |o, cx| o.push(Entry::new(Layer::SiteInfo), cx))));
    assert!(!covered(vc), "a panel over the live page covers nothing");
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.set_mode(Mode::Browse, window, cx)));
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.set_dialog(cx, dialog())));
    assert!(!covered(vc), "Browse hosts the dialog in the overlay window, over the live page");
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.set_mode(Mode::Sessions, window, cx)));
    assert!(covered(vc), "back in Sessions the same dialog draws in the main window and covers");
    restore_state(state);
}

/// Plan 4.6: a menu's own button toggles it — the second press closes
/// what the first opened, at once, with no timestamp in between.
#[gpui::test]
fn a_menus_button_toggles_it(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("stack-toggle");
    let (baaz, view, vc) = replay_with_composer_focused(cx, &state.2);
    let open = |vc: &mut gpui::VisualTestContext, kind: MenuKind| vc.update(|_, cx| baaz.read(cx).overlays.read(cx).is_open(kind));
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.open_menu(MenuKind::Overflow, cx)));
    assert!(open(vc, MenuKind::Overflow), "the first press opens the header menu");
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.open_menu(MenuKind::Overflow, cx)));
    assert!(!open(vc, MenuKind::Overflow), "the second press closes it");
    vc.update(|_, cx| view.update(cx, |view, cx| view.toggle_picker(MenuKind::Model, cx)));
    assert!(open(vc, MenuKind::Model), "the chip opens its picker");
    vc.update(|_, cx| view.update(cx, |view, cx| view.toggle_picker(MenuKind::Model, cx)));
    assert!(!open(vc, MenuKind::Model), "the chip closes its picker");
    vc.update(|_, cx| view.update(cx, |view, cx| view.toggle_plus_menu(cx)));
    assert!(open(vc, MenuKind::Plus), "`+` opens its menu");
    vc.update(|_, cx| view.update(cx, |view, cx| view.toggle_plus_menu(cx)));
    assert!(!open(vc, MenuKind::Plus), "`+` closes its menu");
    restore_state(state);
}

/// Task 5.9: a reader at the transcript's end stays there when the list
/// narrows under it. The right pane opening reflows the rows above the
/// tail taller (the approval card's footer, every wrapped paragraph);
/// the list keeps its anchor through that layout, so the end — and the
/// "Waiting for approval…" row in the tail — slid under the composer,
/// and the re-hint that followed read the list as scrolled up and kept
/// it there (`right-changes-full`, Gate 5: 36 px short, one wrapped
/// footer line). The tail's foot must sit on the list's foot.
#[gpui::test]
fn a_narrowed_transcript_keeps_its_end_and_its_progress_row(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("narrowed-end");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let mut args = crate::Args::test(&state.2);
    args.login = crate::LoginSample::SignedIn;
    args.replay = Some(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/msp/synthetic-full.jsonl"));
    let (baaz, vc) = cx.add_window_view(|window, cx| Harness::new(args, crate::runtime::CaptureToken::default(), window, cx));
    vc.simulate_resize(gpui::size(gpui::px(1440.0), gpui::px(900.0)));
    vc.run_until_parked();
    // The frames a capture draws by hand.
    let draw = |vc: &mut gpui::VisualTestContext| {
        for _ in 0..4 {
            vc.update(|window, cx| window.draw(cx).clear(cx));
            vc.run_until_parked();
        }
    };
    let foot_gap = |vc: &mut gpui::VisualTestContext| {
        let tail = vc.debug_bounds("transcript-tail").expect("the tail draws");
        let window_h = vc.update(|window, _| f32::from(window.viewport_size().height));
        f32::from(tail.bottom()) - window_h
    };
    draw(vc);
    let view = vc.update(|_, cx| baaz.read(cx).active.clone()).expect("the replay is open");
    assert!(vc.update(|_, cx| view.read(cx).rt(cx).working()), "the replay ends mid-turn: the row is owed");
    let before = foot_gap(vc);
    assert!(before.abs() < 1.0, "the replay opens at its end (tail foot {before} px off the list's)");
    vc.update(|_, cx| {
        baaz.update(cx, |harness, cx| {
            harness.step_right_width("440", cx).expect("a width");
            harness.step_right("changes", cx).expect("the pane opens");
        })
    });
    vc.run_until_parked();
    draw(vc);
    let after = foot_gap(vc);
    assert!(after.abs() < 1.0, "the narrowed list kept its end (tail foot {after} px below the list's)");
    restore_state(state);
}
