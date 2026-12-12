//! Browse mode's capture recipes and the remaining command, sidebar
//! and centre-page wiring pins. The app tests drive the mode window step.

mod support;
use support::*;


/// The action exists, is handled at the window root (so it fires while a
/// native page holds the keyboard), and sits in the View menu with ⌥⌘B
/// reading off the keymap.
#[test]
fn toggle_browse_mode_is_an_action_handled_and_menued() {
    let app = source("app.rs");
    let keys = source("browser/keys.rs");
    assert!(keys.contains("ToggleBrowseMode,"), "the action is declared");
    let bindings = fn_body(&keys, "window_actions");
    assert!(app.contains("BrowserView::window_actions(&self.browser, root, cx)"), "the root installs the handlers");
    assert!(
        bindings.contains("|_: &ToggleBrowseMode| BrowseIntent::ToggleMode")
            && fn_body(&keys, "on_browse_intent").contains("BrowseIntent::ToggleMode => self.toggle_browse_mode(window, cx)"),
        "the window root handles it"
    );
    assert!(
        app.contains("gpui::MenuItem::action(\"Browse\", ToggleBrowseMode)"),
        "the View menu carries it"
    );
}

/// The keymap row binds ⌥⌘B at the root in the pane category with the
/// approved label — and the claimed-key path picks up exactly such rows,
/// which is what lets it fire with a page focused.
#[test]
fn browse_toggle_row_is_bound_claimed_and_categorised() {
    let keymap = source("keymap.rs");
    assert!(
        keymap.contains(
            "KeymapEntry { action: \"ToggleBrowseMode\", keystroke: \"cmd-alt-b\", \
             context: Some(aui::keys::ROOT_CONTEXT), category: \"pane\", \
             label: \"Switch between Sessions and Browse\" }"
        ),
        "one row binds ⌥⌘B at the root"
    );
    assert!(
        keymap.contains("\"ToggleBrowseMode\" => Some(gpui::KeyBinding::new("),
        "the row builds a real binding"
    );
    assert!(
        keymap.contains("claims_at_root(&context, binding) || context == crate::app::BROWSE_CONTEXT")
            && keymap.contains("context == aui::keys::ROOT_CONTEXT\n        || (context == crate::app::SESSIONS_ROOT_CONTEXT"),
        "the claimed set picks up AuiRoot, Sessions-root and BaazBrowse rows automatically"
    );
}

/// The three probe entries with their exact steps.
#[test]
fn probe_entries_cover_both_modes() {
    assert_eq!(probe_steps("sessions-switch"), "right-width:400");
    assert_eq!(probe_steps("browse-empty"), "mode:browse");
    assert_eq!(probe_steps("browse-tabs"),
        "mode:browse;tab-new:https://www.wikipedia.org/;tab-new:https://docs.rs/");
}

/// The centre page is visible under the same covering rules in Browse,
/// with its own bounds; Sessions-mode visibility is unchanged.
#[test]
fn browse_centre_has_its_own_visibility_and_bounds() {
    let browser = browser_source();
    assert!(browser.contains("pub centre_browse: bool"), "the visibility input exists");
    assert!(
        browser.contains("(inputs.pane_open && inputs.kind_browser || inputs.centre_browse)"),
        "the centre shows without an open pane"
    );
    assert!(
        browser.contains("pub(crate) fn browser_centre_bounds("),
        "the centre page has its own rect"
    );
    assert!(
        browser.contains("let centre_shown = self.browse_centre_shown(cx);"),
        "the occlusion resolves the centre tab every frame"
    );
    assert!(
        browser.contains("self.apply_page_visibility(shown, frame_live, centre_shown, centre_live, cx);"),
        "both pages apply every frame"
    );
    let view = source("browser/presentation.rs");
    assert!(
        fn_body(&view, "render_browse_centre").contains("aui_webview::webview_pane(\"browse-centre-page\""),
        "the centre renders the tab's page"
    );
}
