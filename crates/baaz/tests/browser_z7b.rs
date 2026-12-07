//! Z7b: the agent can drive the browser pane.
//!
//! Baaz is a binary, so this suite cannot call its functions: the
//! round-trips live in the `terminal/service/page_tools.rs` unit tests (each tool
//! through the socket against the scripted page, session isolation, URL
//! refusals, the timeout path) and in `mcp-bridge/tests/browser_tools.rs`
//! (forwarding, the screenshot image block, the tool list). What
//! remains here is the wiring contract plus pins, below.

mod support;
use support::*;

fn workspace_source(name: &str) -> String {
    let path = manifest().join("../../").join(name);
    std::fs::read_to_string(&path).unwrap_or_else(|_| panic!("source reads: {}", path.display()))
}

/// The engine tag carries the agent API: `eval_with_result`,
/// `take_eval_results` and `agent_js` arrive together on v0.3.8, and the
/// service drives pages through `PageAutomation`.
#[test]
fn engine_tag_carries_the_agent_api() {
    let root = workspace_source("Cargo.toml");
    let aui_line = root
        .lines()
        .find(|line| line.starts_with("aui = "))
        .expect("workspace pins aui to a tag");
    // At least v0.3.8 (the eval API); later tags keep it (additive).
    let tag = aui_line.split("tag = \"v").nth(1).and_then(|rest| rest.split('"').next()).expect("a vX.Y.Z tag");
    let parts: Vec<u32> = tag.split('.').map(|part| part.parse().expect("numeric tag")).collect();
    assert!(
        parts.as_slice() >= [0, 3, 8].as_slice(),
        "Z7b builds on a tag with the agent API (>= v0.3.8): {aui_line}"
    );
    let pages = source("terminal/service/page_tools.rs");
    for item in ["automation()", "page.call(", "take_answers", "take_events"] {
        assert!(pages.contains(item), "the page tools drive the page through {item}");
    }
}

/// The service routes every tool on the UI thread, keeps pending evals
/// across drains like `PendingRun`, refuses non-page URLs, and times out
/// with the contract sentence.
#[test]
fn service_routes_every_tool_with_refusals_and_timeout() {
    let service = source("terminal/service.rs");
    assert!(service.contains("let family = ToolFamily::of(&job.tool)") && service.contains("if family == Some(ToolFamily::Browser)"), "the bridge's family routes browser calls");
    assert!(service.contains("self.page_tools.browser_tool("), "the service hands off to the page tools");
    let pages = source("terminal/service/page_tools.rs");
    let dispatch = fn_body(&pages, "browser_tool");
    for tool in mcp_bridge::browser::BROWSER_TOOL_NAMES {
        let arm = format!("names::{} =>", tool.to_ascii_uppercase());
        assert!(dispatch.contains(&arm), "the service routes {tool}");
    }
    assert!(pages.contains("RunningJob"), "running tools survive across drains");
    assert!(pages.contains("browser_url_allowed"), "URLs are allow-listed");
    assert!(pages.contains("the page did not answer"), "the timeout names itself");
    assert!(
        pages.contains("register_browser"),
        "the harness registers each session's webview"
    );
}

/// Opening the pane from a tool updates the session's saved right-pane
/// state like a person's click would — without the toggle, without moving
/// the keyboard.
#[test]
fn agent_open_updates_the_saved_pane_state() {
    let right = source("right.rs");
    assert!(right.contains("show_browser_for_agent"), "the agent has its own open path");
    let app = source("app.rs");
    assert!(
        app.contains("this.terminal_service.attach(cx)"),
        "the window attaches the terminal service"
    );
    let boot = source("app/terminal_boot.rs");
    assert!(
        boot.contains("set_browser_open_hook"),
        "the terminal attachment wires the service to the browser registry"
    );
    assert!(boot.contains("open_browser_for_agent"), "the hook opens the pane deferred");
    // F-028: the hook's path builds the session's page for its tools
    // whether or not the session is on screen.
    let open = right.split("fn open_browser_for_agent").nth(1).expect("the agent open path").split("\n    }\n").next().unwrap_or_default();
    assert!(open.contains("show_browser_for_agent") && open.contains("ensure_agent_page"), "the open path shows the pane and builds the page");
}

/// The bridge lists its tools next to the terminal ones, and
/// the docs name the steering text.
#[test]
fn bridge_lists_the_tools_and_docs_steer() {
    // docs/90 2.1: the bridge binary registers every Baaz tool through
    // `register_baaz_tools`, which serves the browser and terminal tools.
    let main = workspace_source("crates/mcp-bridge/src/main.rs");
    assert!(main.contains("register_baaz_tools"), "the bridge serves Baaz's tools");
    let lib = workspace_source("crates/mcp-bridge/src/lib.rs");
    let all = lib.split("fn register_baaz_tools").nth(1).expect("register_baaz_tools").split("\n}\n").next().unwrap_or_default();
    assert!(all.contains("register_browser_tools"), "the bridge serves the browser tools");
    assert!(all.contains("register_terminal_tools"), "the terminal tools stay");
    let docs = workspace_source("docs/15-browser-tools.md");
    for tool in [
        "browser_tabs",
        "browser_navigate",
        "browser_snapshot",
        "browser_act",
        "browser_read",
        "browser_screenshot",
        "browser_console",
        "browser_network",
        "browser_errors",
        "browser_emulate",
        "browser_ask",
    ] {
        assert!(docs.contains(tool), "the docs table names {tool}");
    }
    assert!(
        docs.contains("person sees")
            && docs.contains("pages they should watch")
            && docs.contains("local dev servers"),
        "the docs carry the steering text"
    );
}
