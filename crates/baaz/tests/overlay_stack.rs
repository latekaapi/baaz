//! Plan 4.6 (audit A R5 / F18): one overlay stack, its views, one picker.
//!
//! baaz is a binary, so the shape is pinned in source text: the page's
//! cover is the stack's answer, each dialog, sheet and palette is its own
//! view dismissed through the stack, and every list is picked through the
//! one `Picker`. The behaviour (Escape pops the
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

/// Plan 4.6b: one picker. ⌘K and its lists, the Projects palette, the model
/// picker, the hand-off picker and the `@` file mention each construct a
/// `Picker<…>` over their own delegate, and no second picker type stands
/// beside it (the selection, the arrows, ↩ and the dismissal are the one
/// view's).
#[test]
fn one_picker_type_serves_every_list() {
    let picker = source("picker.rs");
    assert!(picker.contains("pub(crate) struct Picker<D: PickerDelegate> {"), "the one picker");
    assert!(picker.contains("pub(crate) trait PickerDelegate"), "the one delegate contract");
    let palette = source("palette.rs");
    assert!(palette.contains("pub(crate) type PaletteView = Picker<PaletteDelegate>;"), "the palette is a picker");
    let show = body(&palette, "    pub(crate) fn show_palette(");
    for (list, constructor) in [("⌘K (Commands) and Projects", "Picker::with_own_field("), ("search", "Picker::with_field("), ("resume and fork", "Picker::new(")] {
        assert!(show.contains(constructor), "{list} constructs a Picker through `{constructor}`");
    }
    let projects = body(&palette, "    pub(crate) fn open_projects(");
    assert!(projects.contains("self.show_palette(PaletteKind::Projects, cx)"), "the Projects palette is the palette picker");
    let pickers = source("session/pickers.rs");
    assert!(pickers.contains("pub(crate) type ModelPicker = Picker<ModelDelegate>;"), "the model picker is a picker");
    assert!(pickers.contains("pub(crate) type MentionPicker = Picker<MentionDelegate>;"), "the @ mention is a picker");
    assert!(body(&pickers, "    pub(super) fn open_model_picker(").contains("Picker::new(delegate, cx)"), "the model chip constructs a Picker");
    assert!(body(&pickers, "    pub(super) fn open_mention_picker(").contains("Picker::new(delegate, cx)"), "an @ constructs a Picker");
    let handoff = source("app/browser_handoff.rs");
    assert!(handoff.contains("pub(crate) type HandoffPicker = crate::picker::Picker<HandoffDelegate>;"), "the hand-off picker is a picker");
    assert!(body(&handoff, "    pub(crate) fn toggle_handoff_picker(").contains("crate::picker::Picker::with_own_field("), "the card constructs a Picker");
    // Every delegate implements the one contract.
    for (file, delegate) in [
        ("palette.rs", "impl PickerDelegate for PaletteDelegate"),
        ("session/pickers.rs", "impl PickerDelegate for ModelDelegate"),
        ("session/pickers.rs", "impl PickerDelegate for MentionDelegate"),
        ("app/browser_handoff.rs", "impl crate::picker::PickerDelegate for HandoffDelegate"),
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
    let picker = source("picker.rs");
    assert!(picker.contains("impl<D: PickerDelegate> EventEmitter<DismissEvent> for Picker<D> {}"), "the picker emits DismissEvent");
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
