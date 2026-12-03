//! Z7a: the browser pane runs a real engine (`aui-webview`) per session.
//!
//! Baaz is a binary, so this suite cannot call its functions: the behaviour
//! lives in `browser/` unit tests (`browser_visible` truth table over all
//! eleven inputs, `SendAnnotations` draft text, URL persistence round-trip,
//! per-session isolation, the pure tab model — all real calls, no window)
//! and in `right.rs` `gpui::test`s (the pane's state drives the nav row on
//! the scripted backend). What remains here is the source contract plus
//! pins, below.

use std::path::{Path, PathBuf};

fn manifest() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).to_path_buf()
}
/// `name` under `src/`; a module the core crates took over (docs/82 4.11)
/// is read where it lives now: `browser/x.rs` in `baaz-browser-core`,
/// anything else in `baaz-core`.
fn resolve(name: &str) -> PathBuf {
    let app = manifest().join("src").join(name);
    if app.exists() {
        return app;
    }
    match name.strip_prefix("browser/") {
        Some(rest) => manifest().join("../baaz-browser-core/src").join(rest),
        None => manifest().join("../baaz-core/src").join(name),
    }
}


fn source(name: &str) -> String {
    let path = resolve(name);
    std::fs::read_to_string(&path).unwrap_or_else(|_| panic!("source reads: {}", path.display()))
}

/// A file of the window-free core crate (`crates/baaz-core/src`, docs/82
/// 4.11), where the model halves of these modules moved.
fn core_source(name: &str) -> String {
    let path = manifest().join("../baaz-core/src").join(name);
    std::fs::read_to_string(&path).unwrap_or_else(|_| panic!("source reads: {}", path.display()))
}

/// Every file of the `browser` module (task 4.5 split `browser/mod.rs` by
/// seam): `mod.rs` first, then the rest by name, so a pin follows a
/// function into whichever file holds it now.
fn browser_source() -> String {
    let dir = manifest().join("src").join("browser");
    let mut names: Vec<_> = std::fs::read_dir(&dir)
        .expect("src/browser reads")
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with(".rs") && name != "mod.rs")
        .chain(core_browser_files())
        .collect();
    names.sort();
    std::iter::once("mod.rs".to_owned()).chain(names).map(|name| source(&format!("browser/{name}"))).collect::<Vec<_>>().join("\n")
}

/// The browser module's files that live in `baaz-browser-core` (docs/82
/// 4.11), as paths from `src/browser/` (a name both crates use, like
/// `adblock.rs`, is read from each).
fn core_browser_files() -> Vec<String> {
    std::fs::read_dir(manifest().join("../baaz-browser-core/src"))
        .expect("baaz-browser-core/src reads")
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with(".rs") && name != "lib.rs")
        .map(|name| format!("../../../baaz-browser-core/src/{name}"))
        .collect()
}

fn workspace_source(name: &str) -> String {
    let path = manifest().join("../../").join(name);
    std::fs::read_to_string(&path).unwrap_or_else(|_| panic!("source reads: {}", path.display()))
}

/// The engine dependency: `aui-webview` at the same git source/tag as `aui`,
/// with the `wry` (WKWebView) feature.
#[test]
fn webview_dependency_rides_with_aui() {
    let root = workspace_source("Cargo.toml");
    let aui_line = root
        .lines()
        .find(|line| line.starts_with("aui = "))
        .expect("workspace pins aui to a tag");
    let tag = aui_line
        .split("tag = \"")
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .expect("aui names its tag");
    let webview = root
        .lines()
        .find(|line| line.starts_with("aui-webview = "))
        .expect("workspace depends on aui-webview");
    assert!(
        webview.contains(&format!("tag = \"{tag}\"")),
        "aui-webview must track aui's tag ({tag}): {webview}"
    );
    assert!(
        webview.contains("wry"),
        "aui-webview needs the wry feature for WKWebView: {webview}"
    );
    let baaz = manifest().join("Cargo.toml");
    let baaz = std::fs::read_to_string(&baaz).expect("baaz manifest reads");
    assert!(
        baaz.contains("aui-webview.workspace = true"),
        "baaz uses the workspace aui-webview"
    );
}

/// The pane renders the library's `webview_pane` for the session's state —
/// never the old chrome-only placeholder — and its intents reach the harness.
#[test]
fn browser_pane_renders_the_session_webview() {
    let right = source("right_page.rs");
    assert!(right.contains("aui_webview::webview_pane(\"right-browser\""), "pane renders webview_pane");
    assert!(right.contains("RightPaneEvent::BrowserIntent"), "intents go to the harness");
    assert!(source("right_pane.rs").contains("handle_browser_intent"), "and it handles them");
    assert!(
        !right.contains("no web engine"),
        "the chrome-only placeholder is gone"
    );
}

/// The fake backend never reaches production render: the registry picks it
/// only behind the boot flag (captures) or in tests. Grep-level pin; the
/// real proof is `browser/` (flag-gated construction) plus the capture
/// entries below.
#[test]
fn fake_backend_only_behind_the_boot_flag() {
    let browser = browser_source();
    assert!(browser.contains("self.browser.read(cx).fake || cfg!(all(test, feature = \"probe\"))"), "fake is flag- or test-gated");
    assert!(browser.contains("WryBackend::new_at"), "production path builds WKWebView");
    assert!(browser.contains("set_obscured"), "the host hides the native view under overlays");
    assert!(browser.contains("browser_visible"), "visibility runs through the pure predicate");
}

/// Tab memory (B2a-H1): live pages are keyed by tab, the tab model owns
/// tabs per session and per project, the session's active tab keeps
/// writing its URL onto `RightState`, and the tab verbs drive the strip.
#[test]
fn per_session_state_and_verbs_are_wired() {
    let browser = browser_source();
    let state = source("browser/view.rs");
    assert!(state.contains("states: HashMap<TabId"), "live pages are keyed by tab");
    assert!(browser.contains("register_tab_page"), "agent tools follow the active tab");
    let tabs = source("browser/tabs.rs");
    assert!(tabs.contains("pub struct Tabs"), "the tab model owns tabs per session and per project");
    assert!(tabs.contains("should_discard"), "hidden pages are discarded by the pure decision");
    let sessions = core_source("sessions.rs");
    assert!(sessions.contains("pub browser_url: Option<String>"), "RightState remembers the URL");
    let steps = source("steps.rs");
    assert!(steps.contains("verb: \"browse\""), "`browse:<url>` is a window verb");
    assert!(steps.contains("step_browse"), "the verb navigates the active/home browser");
    assert!(steps.contains("verb: \"tab-new\""), "`tab-new:<url>` is a window verb");
    assert!(steps.contains("verb: \"tab-select\""), "`tab-select:<n>` is a window verb");
    assert!(steps.contains("verb: \"tab-close\""), "`tab-close:<n>` is a window verb");
    assert!(steps.contains("verb: \"tab-discard-now\""), "`tab-discard-now` is a window verb");
}

/// Intents land in the draft, never auto-send: screenshots attach as images,
/// annotations append text; no Console intent is left that only toasts
/// (docs/82 8.9, rule 13).
#[test]
fn intents_land_in_the_draft() {
    let browser = browser_source();
    assert!(browser.contains("attach_screenshot"), "Screenshot attaches the PNG to the draft");
    assert!(browser.contains("append_draft_block"), "SendAnnotations appends pin text to the draft");
    assert!(!browser.contains("Console is not available yet"), "no dead Console toast");
    assert!(browser.contains("annotations_draft_block"), "pin text is built by the pure helper");
    let composer = source("session/composer.rs");
    assert!(composer.contains("fn attach_screenshot"), "image-attach entry point exists");
    assert!(composer.contains("fn append_draft_block"), "text-append entry point exists");
}

/// The visual surface: `right-browser` still captures deterministically,
/// and `right-browser-page` drives the fake backend through `browse:`.
/// `right-tabs` is retired: D6's pane has no tab strip (owner, 2026-10-18).
#[test]
fn probe_entries_cover_blank_and_loaded_browser() {
    let probe = workspace_source("scripts/uiprobe.py");
    assert!(probe.contains("\"right-browser\""), "blank browser entry stays");
    assert!(
        probe.contains("\"right-browser-page\""),
        "loaded-page browser entry exists"
    );
    assert!(
        probe.contains("browse:https://example.com"),
        "the loaded entry navigates the fake backend to example.com"
    );
    assert!(!probe.contains("\"right-tabs\""), "the pane's tab-strip entry stays retired");
}
