//! Plan 95 5.6: keyboard, narrowing and the empty state, through the
//! composer's own menu keys, for each picker host the composer has — the
//! `/` and `@` menus at the caret and the chip menus.

use super::*;
use crate::test_support::*;

/// Type `text` into the composer the way a keystroke reaches it.
fn type_draft(view: &mut SessionView, text: &str, window: &mut Window, cx: &mut Context<SessionView>) {
    view.set_draft(text.to_owned(), window, cx);
    view.on_draft_changed(cx);
}

/// The open `/` menu's row ids, in order.
fn command_ids(view: &SessionView, cx: &gpui::App) -> Vec<String> {
    let picker = view.command_picker(cx).expect("the / menu is open");
    let delegate = &picker.read(cx).delegate;
    (0..delegate.match_count()).filter_map(|ix| delegate.match_id(ix)).map(|id| id.to_string()).collect()
}

#[gpui::test]
fn the_slash_menu_moves_narrows_runs_and_says_nothing_when_nothing_matches(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let view = lane_view(vc, "codex", "s-slash-picker");
    vc.update(|window, cx| {
        view.update(cx, |view, cx| {
            type_draft(view, "/", window, cx);
            let rows = view.menu_rows(cx);
            assert!(rows > 2, "every offered command lists: {rows}");
            assert_eq!(view.menu_selected(cx), Some(0), "the selection opens on the head");
            // The arrows move and wrap.
            view.move_menu(1, cx);
            assert_eq!(view.menu_selected(cx), Some(1));
            view.move_menu(-2, cx);
            assert_eq!(view.menu_selected(cx), Some(rows - 1), "↑ past the head wraps to the tail");
            // Typing narrows the rows, the selection back on the head.
            type_draft(view, "/mod", window, cx);
            let ids = command_ids(view, cx);
            assert!(!ids.is_empty() && ids.iter().all(|id| id.starts_with("/mod")), "{ids:?}");
            assert_eq!(view.menu_selected(cx), Some(0));
            // A query that leaves nothing draws no menu, and ↩ does nothing.
            type_draft(view, "/zzzz", window, cx);
            assert_eq!(view.menu_rows(cx), 0);
            assert!(view.push_caret_rows(None, cx).is_none(), "no rows, no menu");
            view.confirm_menu(window, cx);
            assert_eq!(view.draft_text(cx), "/zzzz", "↩ on no row leaves the draft alone");
            assert_eq!(view.own_menu(cx).map(|menu| menu.kind), Some(MenuKind::Command));
            // ↩ on a row runs it: `/model` opens the model chip's menu.
            type_draft(view, "/model", window, cx);
            assert_eq!(command_ids(view, cx).first().map(String::as_str), Some("/model"));
            view.confirm_menu(window, cx);
            assert_eq!(view.own_menu(cx).map(|menu| menu.kind), Some(MenuKind::Model), "the command ran");
        })
    });
}

#[gpui::test]
fn the_mention_menu_narrows_moves_and_closes_with_its_token(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let view = lane_view(vc, "codex", "s-mention-picker");
    vc.update(|window, cx| {
        view.update(cx, |view, cx| {
            type_draft(view, "see @rea", window, cx);
            let picker = view.mention_picker(cx).expect("the @ menu opens at the caret");
            assert_eq!(picker.read(cx).query(cx), "rea", "the picker's query is the token");
            // No files indexed for this workspace: the empty state is no
            // menu, and ↩ inserts nothing.
            assert_eq!(view.menu_rows(cx), 0);
            assert!(view.push_caret_rows(None, cx).is_none());
            view.move_menu(1, cx);
            assert_eq!(view.menu_selected(cx), Some(0), "nothing to move over");
            view.confirm_menu(window, cx);
            assert_eq!(view.draft_text(cx), "see @rea");
            // Rows pushed in: the arrows wrap over them and ↩ inserts the
            // highlighted path in place of the token.
            picker.update(cx, |picker, cx| picker.push_facts(cx, |delegate| delegate.paths = vec!["README.md".into(), "src/read.rs".into()]));
            view.move_menu(-1, cx);
            assert_eq!(view.menu_selected(cx), Some(1));
            view.confirm_menu(window, cx);
            assert_eq!(view.draft_text(cx), "see @src/read.rs ");
            // The token gone, the menu closes.
            type_draft(view, "see ", window, cx);
            assert!(view.own_menu(cx).is_none());
        })
    });
}

#[gpui::test]
fn the_chip_menus_move_wrap_and_pick_by_keyboard(cx: &mut gpui::TestAppContext) {
    use aui_protocol::PermissionMode;
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let (view, _lane) = open_lane_view_as(vc, "s-chip-picker", "claude-code");
    vc.run_until_parked();
    let asked: std::rc::Rc<std::cell::RefCell<Vec<PermissionMode>>> = Default::default();
    let sink = asked.clone();
    let _heard = vc.update(|_, cx| {
        cx.subscribe(&view, move |_, event: &SessionEvent, _| {
            if let SessionEvent::ModeSelected { mode } = event {
                sink.borrow_mut().push(*mode);
            }
        })
    });
    let picked = vc.update(|window, cx| {
        view.update(cx, |view, cx| {
            // Mode: opens on the mode in force, wraps, and ↩ switches.
            view.toggle_picker(MenuKind::Mode, cx);
            let modes = view.rt(cx).modes();
            let current = modes.iter().position(|mode| *mode == view.rt(cx).mode());
            assert_eq!(view.menu_rows(cx), modes.len());
            assert_eq!(view.menu_selected(cx), current, "the check is the selection");
            view.move_menu(modes.len() as isize, cx);
            assert_eq!(view.menu_selected(cx), current, "a whole turn comes back round");
            let target = modes
                .iter()
                .position(|mode| Some(*mode) != view.rt(cx).modes().get(current.unwrap_or(0)).copied() && view.rt(cx).mode_unavailable(*mode).is_none() && *mode != PermissionMode::OnRequest)
                .expect("another mode to pick");
            view.move_menu(target as isize - current.unwrap_or(0) as isize, cx);
            view.confirm_menu(window, cx);
            assert!(view.own_menu(cx).is_none(), "↩ closed the menu");
            modes[target]
        })
    });
    assert_eq!(asked.borrow().clone(), vec![picked], "↩ picked the highlighted mode");
    vc.update(|window, cx| {
        view.update(cx, |view, cx| {

            // Provider: opens on the session's own provider; ↩ on it only
            // closes (a same-provider pick is no swap).
            view.toggle_picker(MenuKind::Provider, cx);
            let rows = view.provider_choices(cx);
            let own = rows.iter().position(|row| row.id == view.rt(cx).provider_choice_id());
            assert_eq!(view.menu_rows(cx), rows.len());
            assert_eq!(view.menu_selected(cx), own);
            view.move_menu(1, cx);
            view.move_menu(-1, cx);
            view.confirm_menu(window, cx);
            assert!(view.own_menu(cx).is_none(), "↩ on the own provider closes");

            // Model with no catalog: the empty state is the reason row,
            // never zero rows; ↩ on it restates the reason and closes.
            view.toggle_picker(MenuKind::Model, cx);
            if view.rt(cx).picks.models.is_empty() && view.rt(cx).picks.models_error.is_some() {
                assert_eq!(view.menu_rows(cx), 1, "the reason row");
                view.confirm_menu(window, cx);
                assert!(view.own_menu(cx).is_none());
            } else {
                view.close_menu(cx);
            }

            // Effort before a catalog: the rows (Default alone), not the
            // slider; ↩ keeps Default and closes.
            view.toggle_picker(MenuKind::Effort, cx);
            assert_eq!(view.chip_picker(cx).map(|picker| picker.read(cx).delegate.chip), Some(Chip::Effort));
            assert_eq!(view.menu_rows(cx), 1);
            view.move_menu(1, cx);
            assert_eq!(view.menu_selected(cx), Some(0), "one row wraps onto itself");
            view.confirm_menu(window, cx);
            assert_eq!(crate::overlays::effort_label(view.rt(cx).picks.effort), "Default");
            assert!(view.own_menu(cx).is_none());
        })
    });
}

#[gpui::test]
fn the_effort_slider_steps_by_arrow_and_return_only_closes(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let view = lane_view(vc, "muse", "s-effort-slider");
    vc.update(|window, cx| {
        view.update(cx, |view, cx| {
            let levels = view.rt(cx).effort_levels();
            assert!(!levels.is_empty(), "muse lists its levels");
            view.toggle_picker(MenuKind::Effort, cx);
            assert_eq!(view.chip_picker(cx).map(|picker| picker.read(cx).delegate.chip), Some(Chip::EffortSlider));
            assert_eq!(view.menu_rows(cx), levels.len() + 1, "every level and Default");
            let before = view.rt(cx).picks.effort;
            view.move_menu(1, cx);
            view.confirm_menu(window, cx);
            assert_eq!(view.rt(cx).picks.effort, before, "↩ sets nothing: the slider sets the level live");
            assert!(view.own_menu(cx).is_none(), "↩ closes the slider");
            // A stop picked by id sets the level live and keeps it open.
            view.toggle_picker(MenuKind::Effort, cx);
            view.on_chip_pick(Chip::EffortSlider, &crate::overlays::effort_row_id(Some(levels[0])).into(), cx);
            assert_eq!(view.rt(cx).picks.effort, Some(levels[0]));
            assert_eq!(view.own_menu(cx).map(|menu| menu.kind), Some(MenuKind::Effort));
        })
    });
}
