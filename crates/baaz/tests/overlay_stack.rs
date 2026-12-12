//! Plan 4.6 (R5 / F18): one overlay stack, its views, one picker.
//!
//! baaz is a binary, so the shape is pinned in source text: the page's
//! cover is the stack's answer, each dialog, sheet and palette is its own
//! view dismissed through the stack, and every list is picked through the
//! one `Picker` (the library's, `aui::picker`, since plan 95 5.6). The behaviour (Escape pops the
//! newest entry and gives the keyboard back, a covering entry covers the
//! page, a menu's button toggles it, a sheet's own Escape closes the menu
//! over it first, a picker redraws without the root) is pinned by gpui tests
//! in `src/overlay_stack.rs`, `src/overlays.rs` and `src/dialogs.rs`.

mod support;
use support::*;


/// The body of `fn <name>(` in `text`, from its opening brace to the brace
/// that closes it.
fn body<'a>(text: &'a str, signature: &str) -> &'a str {
    let at = text.find(signature).unwrap_or_else(|| panic!("`{signature}` is in the source"));
    let open = at + text[at..].find('{').expect("a body");
    let mut depth = 0usize;
    for (i, ch) in text[open..].char_indices() {
        match ch {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return &text[open..open + i + 1];
                }
            }
            _ => {}
        }
    }
    panic!("`{signature}`'s body closes");
}

/// The page's overlay cover is the stack's one answer: no overlay kind is
/// a hand-built input of its own any more.
#[test]
fn the_page_cover_is_the_stacks_answer() {
    let occlusion = source("browser/occlusion.rs");
    for input in ["palette_open", "menu_open", "plus_open", "dialog_open"] {
        assert!(!occlusion.contains(input), "`{input}` is a cover input again");
    }
    assert!(occlusion.contains("pub overlay_open: bool"), "one overlay input");
    let covers = body(&occlusion, "    pub(crate) fn page_covers(&self, window: &gpui::Window, cx: &gpui::App) -> Covers {");
    assert!(covers.contains("let overlay_open = self.overlays.read(cx).stack.covers_page(cx);"), "the stack answers for every overlay");
}

/// Plan 4.6b, plan 95 5.6: one picker, the library's. ⌘K and its lists,
/// the Projects palette, every composer chip menu, the `/` and `@` menus
/// and the hand-off picker each construct an `aui::picker::Picker<…>` over
/// their own delegate; the app keeps no picker of its own, and no menu
/// keeps a selection or a query beside it (the selection, the arrows, ↩
/// and the dismissal are the one view's).
#[test]
fn one_picker_type_serves_every_list() {
    assert!(!resolve("picker.rs").exists(), "the app keeps no picker of its own: it is `aui::picker`");
    let palette = source("palette.rs");
    assert!(palette.contains("pub(crate) type PaletteView = Picker<PaletteDelegate>;"), "the palette is a picker");
    assert!(palette.contains("use aui::picker::{"), "the palette's picker is the library's");
    let show = body(&palette, "    pub(crate) fn show_palette(");
    for (list, constructor) in [("⌘K (Commands) and Projects", "Picker::with_own_field("), ("search", "Picker::with_field("), ("resume and fork", "Picker::new(")] {
        assert!(show.contains(constructor), "{list} constructs a Picker through `{constructor}`");
    }
    let projects = body(&palette, "    pub(crate) fn open_projects(");
    assert!(projects.contains("self.show_palette(PaletteKind::Projects, cx)"), "the Projects palette is the palette picker");
    let pickers = source("session/pickers.rs");
    assert!(pickers.contains("use aui::picker::{"), "the composer's pickers are the library's");
    for (picker, ty) in [("every chip menu", "pub(crate) type ChipPicker = Picker<ChipDelegate>;"), ("the @ mention", "pub(crate) type MentionPicker = Picker<MentionDelegate>;"), ("the / menu", "pub(crate) type CommandPicker = Picker<CommandDelegate>;")] {
        assert!(pickers.contains(ty), "{picker} is a picker");
    }
    assert!(body(&pickers, "    fn open_chip(").contains("Picker::new(ChipDelegate { chip, facts }, cx)"), "a chip constructs a Picker");
    let caret = body(&pickers, "    pub(super) fn open_caret_picker(");
    assert!(caret.contains("Picker::new(MentionDelegate::default(), cx)") && caret.contains("Picker::new(CommandDelegate::default(), cx)"), "a `/` or an `@` constructs a Picker");
    let overlays = source("overlays.rs");
    let menu = body(&overlays, "pub struct Menu {");
    assert!(!menu.contains("selected") && !menu.contains("filter"), "a menu keeps no selection or query beside its picker");
    let handoff = source("app/browser_handoff.rs");
    assert!(handoff.contains("pub(crate) type HandoffPicker = aui::picker::Picker<HandoffDelegate>;"), "the hand-off picker is a picker");
    assert!(body(&handoff, "    pub(crate) fn toggle_handoff_picker(").contains("aui::picker::Picker::with_own_field("), "the card constructs a Picker");
    // Every delegate implements the one contract.
    for (file, delegate) in [
        ("palette.rs", "impl PickerDelegate for PaletteDelegate"),
        ("session/pickers.rs", "impl PickerDelegate for ChipDelegate"),
        ("session/pickers.rs", "impl PickerDelegate for MentionDelegate"),
        ("session/pickers.rs", "impl PickerDelegate for CommandDelegate"),
        ("app/browser_handoff.rs", "impl aui::picker::PickerDelegate for HandoffDelegate"),
    ] {
        assert!(source(file).contains(delegate), "{file}: `{delegate}`");
    }
}

/// Plan 4.6b: each dialog, sheet and palette is its own view that emits
/// `DismissEvent`, and the stack entry holds that view: the one close path
/// (Escape, ✕, a click away) is the view's dismissal, which the stack pops
/// newest-first.
#[test]
fn each_overlay_view_dismisses_through_the_stack() {
    for (file, view) in [
        ("dialogs.rs", "DialogView"),
        ("login.rs", "MuseSheetView"),
        ("setup.rs", "SetupHost"),
        ("import_ui.rs", "ImportSheetView"),
        ("chrome_import_ui.rs", "ChromeImportView"),
        ("overlay/bookmark.rs", "BookmarkView"),
    ] {
        let text = source(file);
        assert!(text.contains(&format!("impl gpui::EventEmitter<gpui::DismissEvent> for {view} {{}}")), "{file}: {view} emits DismissEvent");
        assert!(text.contains(&format!("impl Render for {view} {{")), "{file}: {view} renders itself");
    }
    // The picker (`aui::picker`) emits DismissEvent; the library's own
    // tests pin that.
    let app = source("app.rs");
    let push = body(&app, "    pub(crate) fn push_overlay_view<V: gpui::ManagedView>(");
    assert!(push.contains("this.dismiss_overlay_view(view.entity_id(), cx);"), "a view's DismissEvent pops its entry");
    let dismiss = body(&app, "    pub(crate) fn dismiss_overlay_view(");
    assert!(dismiss.contains("self.pop_overlay_entry(cx)"), "newest-first: the dismissal pops the top");
    // The sheets' own Escape and the panels' close go through it.
    for (file, sheet) in [("login.rs", "MuseSheetView"), ("setup.rs", "SetupHost"), ("import_ui.rs", "ImportSheetView"), ("chrome_import_ui.rs", "ChromeImportView")] {
        let text = source(file);
        let at = text.find("event.keystroke.key == \"escape\"").unwrap_or_else(|| panic!("{file}: {sheet} handles its own Escape"));
        let handler: String = text[at..].lines().take(3).collect();
        assert!(handler.contains("cx.emit(gpui::DismissEvent);"), "{file}: {sheet}'s Escape dismisses through the stack");
        assert!(!handler.contains("this."), "{file}: {sheet}'s Escape closes nothing itself");
    }
    let overlay = source("overlay.rs");
    let close = body(&overlay, "    pub(crate) fn close_overlay_content(");
    assert!(close.contains("view.update(cx, |_, cx| cx.emit(gpui::DismissEvent))"), "the bookmark panel's close is its view's dismissal");
    assert!(close.contains("self.dismiss_overlay_view(view.entity_id(), cx)"), "the hosted modal's close is its view's dismissal");
    // The dialog body left the root.
    let dialogs = source("dialogs.rs");
    assert!(!dialogs.contains("pub(crate) fn render_dialog("), "the dialog renders itself");
    assert!(!dialogs.contains("pub(crate) fn render_palette("), "the palette renders itself");
}
