//! docs/90 2.1: every tool the bridge registers has a class in
//! the one table, and `tools/list` advertises the annotations derived from
//! it — pinned here as a snapshot, so a class change shows in review.

use std::io::Cursor;

use mcp_bridge::classes::{TOOL_TABLE, entry};
use mcp_bridge::terminal::TerminalTarget;
use mcp_bridge::{ToolRegistry, register_baaz_tools, serve_loop};
use serde_json::{Value, json};

/// The registry `mcp-bridge --terminal` serves (its socket is never dialled).
fn full_registry() -> ToolRegistry {
    let mut registry = ToolRegistry::new();
    let target = TerminalTarget { socket: "/nonexistent/baaz.sock".into(), session: "s".into(), token: None };
    register_baaz_tools(&mut registry, &target);
    registry
}

#[test]
fn every_registered_tool_has_a_class_and_every_class_a_tool() {
    let registry = full_registry();
    let registered: Vec<&str> = registry.tools().iter().map(|tool| tool.name.as_str()).collect();
    let unclassed: Vec<&&str> = registered.iter().filter(|name| entry(name).is_none()).collect();
    assert!(unclassed.is_empty(), "every Baaz tool needs a row in classes::TOOL_TABLE: {unclassed:?}");
    let unserved: Vec<&str> = TOOL_TABLE.iter().map(|row| row.name).filter(|name| !registered.contains(name)).collect();
    assert!(unserved.is_empty(), "a class for a tool the bridge does not serve: {unserved:?}");
}

#[test]
fn tools_list_advertises_the_tables_annotations() {
    let registry = full_registry();
    let mut out = Vec::new();
    serve_loop(Cursor::new(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/list\"}\n".to_vec()), &mut out, &registry).unwrap();
    let reply: Value = serde_json::from_slice(&out).unwrap();
    let listed: Vec<(String, Value)> = reply["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| (tool["name"].as_str().unwrap().to_owned(), tool["annotations"].clone()))
        .collect();
    let read = json!({"readOnlyHint": true});
    let act = json!({"destructiveHint": false});
    let destroys = json!({"destructiveHint": true});
    let expected: Vec<(&str, &Value)> = vec![
        ("terminal_list", &read),
        ("terminal_open", &act),
        ("terminal_run", &destroys),
        ("terminal_read", &read),
        ("terminal_screen", &read),
        ("terminal_send", &destroys),
        ("terminal_close", &destroys),
        ("terminal_stop", &destroys),
        ("browser_tabs", &read),
        ("browser_navigate", &read),
        ("browser_snapshot", &read),
        ("browser_act", &destroys),
        ("browser_read", &read),
        ("browser_screenshot", &read),
        ("browser_wait", &read),
        ("browser_run", &destroys),
        ("browser_fetch", &read),
        ("browser_console", &read),
        ("browser_network", &read),
        ("browser_errors", &read),
        ("browser_emulate", &read),
        ("browser_measure", &read),
        ("browser_upload", &destroys),
        ("browser_ask", &act),
        ("session_search", &read),
        ("session_read", &read),
        ("memory_save", &destroys),
        ("code_find", &read),
        ("memory_edit", &destroys),
        ("memory_read", &read),
        ("pane_show", &read),
        ("changes_read", &read),
        ("changes_revert", &destroys),
        ("changes_comment", &act),
        ("changes_commit", &destroys),
        ("pr_status", &read),
        ("skills_add", &act),
        ("agents_available", &read),
        ("delegate", &act),
        ("task_status", &read),
        ("task_send", &act),
        ("task_stop", &destroys),
        ("task_wait", &read),
        ("task_land", &destroys),
        ("task_merged", &act),
        ("screens_walk", &act),
        ("screens_open", &read),
        ("session_list", &read),
        ("session_send", &act),
        ("session_watch", &act),
        ("session_new", &act),
        ("report", &read),
        ("escalate", &read),
        ("session_rename", &act),
        ("session_compact", &act),
        ("session_archive", &act),
        ("session_continue_in", &act),
        ("desktop_apps", &read),
        ("desktop_windows", &read),
        ("desktop_launch", &destroys),
        ("desktop_read", &read),
        ("desktop_act", &destroys),
        ("desktop_screenshot", &read),
        ("desktop_wait", &read),
        ("desktop_release", &read),
    ];
    let listed: Vec<(&str, &Value)> = listed.iter().map(|(name, annotations)| (name.as_str(), annotations)).collect();
    assert_eq!(listed, expected);
}
