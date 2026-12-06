//! Toast capture recipe, corner placement and queue presentation.
//! The recipe runs the toast window step, whose dispatch is exercised in
//! the app tests. The rendering and native-window placement are source pins.

mod support;
use support::*;

/// The `toast-header` entry shows a toast over a live Browse page: it
/// enters Browse, lands the scripted page (captures always run the fake
/// page, which the predicate counts like a real one), then raises the
/// toast through the `toast:` window verb — exact `--steps` payload, read
/// off the runtime table.
#[test]
fn probe_entry_shows_a_toast_over_the_browse_page() {
    let steps = probe_steps("toast-header");
    let items: Vec<&str> = steps.split(';').collect();
    assert!(items.contains(&"mode:browse"), "the toast lands in Browse: {steps}");
    assert!(
        items.iter().any(|step| step.starts_with("tab-new:https://")),
        "a scripted page is on screen first: {steps}"
    );
    let toast = items.iter().find(|step| step.starts_with("toast:")).expect("a toast: step raises it");
    let (title, body) = toast
        .strip_prefix("toast:")
        .and_then(|rest| rest.split_once('|'))
        .unwrap_or_else(|| panic!("toast: carries <title>|<body>: {toast}"));
    assert!(!title.trim().is_empty(), "the toast has a title: {toast}");
    assert!(!body.trim().is_empty(), "the toast has a body: {toast}");
}

/// D4 (docs/41 §2.11): the corner stack is the toasts' one home — the
/// newest toast, right-aligned. The top-right stack and the header chip
/// are gone.
#[test]
fn the_corner_stack_holds_the_toast() {
    let dialogs = source("dialogs.rs");
    let stack = fn_body(&dialogs, "render_corner_stack");
    assert!(stack.contains("render_toast_pill"), "the stack draws the toast");
    assert!(stack.contains("items_end()"), "right-aligned");
    assert!(!dialogs.contains("fn render_toasts("), "the top-right stack is gone");
    assert!(!dialogs.contains("fn render_toast_chip("), "the header chip is gone");
}

/// Sessions: the stack rides the composer band, its bottom 8 above the
/// composer and 12 from the sheet's right; Browse: its own window over the
/// page, 12 above the sheet's bottom.
#[test]
fn the_stack_sits_above_the_composer_and_over_the_page() {
    let dialogs = source("dialogs.rs");
    let band = fn_body(&dialogs, "corner_above_band");
    assert!(dialogs.contains("const CORNER_INSET: f32 = 12.0;"), "the corner inset is 12");
    assert!(band.contains("right(px(Self::CORNER_INSET))") && band.contains("pb(px(scale::SP_3))"), "8 above the composer, 12 in");
    let sheet = fn_body(&dialogs, "corner_at_sheet_bottom");
    assert!(sheet.contains("bottom(px(Self::CORNER_INSET))"), "12 above the sheet's bottom without a composer");
    let overlay = source("overlay.rs");
    let wanted = fn_body(&overlay, "wanted_corner");
    assert!(wanted.contains("corner_in_overlay"), "Browse hosts it in the corner window");
    assert!(wanted.contains("centre_page_rect"), "anchored on the sheet");
    let sync = fn_body(&overlay, "sync_page_overlays");
    assert!(sync.contains("self.sync_float(FloatWindow::Corner, self.wanted_corner("), "the corner uses its own focus policy");
    let focus = fn_body(&overlay, "takes_focus");
    assert!(focus.contains("Self::Corner | Self::Page | Self::Cursor => false"), "the corner window never takes the keyboard");
    let open = fn_body(&overlay, "sync_float");
    assert!(open.contains("let focus = float.takes_focus()") && open.contains("focus,") && open.contains("if focus {"),
        "window creation and keyboard focus both use the float's focus policy");
}

/// The toast's contract: newest only with `+N`, Undo as its one action,
/// a close, settled in a capture (`crate::runtime::captures`).
#[test]
fn the_toast_is_the_newest_with_its_queue() {
    let dialogs = source("dialogs.rs");
    let pill = fn_body(&dialogs, "render_toast_pill");
    assert!(pill.contains("toasts.last()"), "newest toast only");
    assert!(pill.contains(".queued(queued)"), "+N while several queue");
    assert!(pill.contains("undo_newest"), "the one action is Undo");
    assert!(pill.contains(".on_close("), "dismissable");
    assert!(pill.contains("at_rest(crate::runtime::captures())"), "captures draw it settled");
}
