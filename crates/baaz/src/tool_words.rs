//! Baaz's own tools in words: what a call of one did, as its row in the
//! chat says it. A person who opened a page's work read "baaz · browser_act
//! e1" and the page's raw JSON, once per field of a form.

use aui_protocol::{ToolBody, ToolCall, ToolKind, ToolStatus};

/// A call's parameters by name.
type Params<'a> = &'a [(String, String)];

fn param<'a>(params: Params<'a>, name: &str) -> &'a str {
    params.iter().find(|(key, _)| key == name).map(|(_, value)| value.trim()).unwrap_or("")
}

/// `call`'s verb and what it was done to, when it is one of Baaz's own
/// tools; `None` for any other tool, which keeps its own words.
pub(crate) fn own_tool_words(call: &ToolCall) -> Option<(String, String)> {
    let (ToolKind::Mcp { server, tool }, ToolBody::Mcp { params, result_json }) = (&call.kind, &call.body) else { return None };
    if server != "baaz" {
        return None;
    }
    let running = matches!(call.status, ToolStatus::Running | ToolStatus::Pending);
    let inner;
    let (tool, params) = match tool.as_str() {
        // A found tool runs through these two: the words are that tool's.
        "tool_run" | "tool_search" if !param(params, "call").is_empty() => {
            let arguments = serde_json::from_str(param(params, "arguments")).unwrap_or_default();
            inner = transcript_core::approval::call_params(&arguments);
            (param(params, "call"), inner.as_slice())
        }
        tool => (tool.rsplit("__").next().unwrap_or(tool), params.as_slice()),
    };
    let (now, done, what) = words(tool, params, result_json)?;
    let verb = if running { now } else { done };
    Some((verb.to_owned(), what.split_whitespace().collect::<Vec<_>>().join(" ")))
}

/// What a worker handed its lead, when `call` is its accepted `report`:
/// its answer, whatever it wrote beside it (docs/90 F-354).
pub(crate) fn reported_result(call: &ToolCall) -> Option<String> {
    let (ToolKind::Mcp { server, tool }, ToolBody::Mcp { params, .. }) = (&call.kind, &call.body) else { return None };
    if server != "baaz" || call.status != ToolStatus::Success {
        return None;
    }
    let result = match tool.rsplit("__").next().unwrap_or(tool) {
        "report" => param(params, "result").to_owned(),
        "tool_run" | "tool_search" if param(params, "call") == "report" => {
            let arguments: serde_json::Value = serde_json::from_str(param(params, "arguments")).ok()?;
            arguments.get("result")?.as_str()?.trim().to_owned()
        }
        _ => return None,
    };
    (!result.is_empty()).then_some(result)
}

/// The present, the past and the object of one call.
fn words(tool: &str, params: Params, result: &str) -> Option<(&'static str, &'static str, String)> {
    let address = || param(params, "url").trim_start_matches("https://").trim_start_matches("http://").trim_end_matches('/').to_owned();
    let said = |name: &str| param(params, name).to_owned();
    let none = String::new;
    Some(match tool {
        "browser_navigate" => ("Opening", "Opened", address()),
        "browser_tabs" => match param(params, "op") {
            "open" => ("Opening", "Opened", address()),
            "close" => ("Closing a page", "Closed a page", none()),
            "activate" => ("Switching pages", "Switched pages", none()),
            "name" => ("Naming a page", "Named a page", said("name")),
            _ => ("Looking at its pages", "Looked at its pages", none()),
        },
        "browser_snapshot" | "browser_read" => ("Reading the page", "Read the page", none()),
        "browser_screenshot" => ("Taking a screenshot", "Took a screenshot", none()),
        "browser_wait" => ("Waiting for the page", "Waited for the page", none()),
        "browser_run" => ("Running a script on the page", "Ran a script on the page", none()),
        "browser_fetch" => ("Fetching", "Fetched", address()),
        "browser_console" => ("Reading the page's console", "Read the page's console", none()),
        "browser_network" => ("Checking the page's requests", "Checked the page's requests", none()),
        "browser_errors" => ("Checking the page for errors", "Checked the page for errors", none()),
        "browser_emulate" => ("Resizing the page", "Resized the page", page_size(params)),
        "browser_upload" => ("Uploading a file", "Uploaded a file", none()),
        "browser_ask" => ("Asking you", "Asked you", said("message")),
        "browser_act" => {
            let on = acted_on(result);
            match param(params, "action") {
                "type" | "fill" => ("Filling in", "Filled in", if on.is_empty() { "a field".to_owned() } else { on }),
                "press" => ("Pressing", "Pressed", said("key")),
                "hover" => ("Pointing at", "Pointed at", if on.is_empty() { "the page".to_owned() } else { on }),
                "select" => ("Choosing", "Chose", said("value")),
                "scroll" => ("Scrolling the page", "Scrolled the page", none()),
                "drag" => ("Dragging on the page", "Dragged on the page", on),
                _ => ("Clicking", "Clicked", if on.is_empty() { "the page".to_owned() } else { on }),
            }
        }
        "pane_show" => match param(params, "path") {
            "" => ("Showing you", "Showed you", view_name(param(params, "view"))),
            path => ("Showing you", "Showed you", path.to_owned()),
        },
        "changes_read" => ("Reading the changes", "Read the changes", said("file")),
        "changes_revert" => ("Undoing changes to", "Undid changes to", said("path")),
        "changes_comment" => ("Commenting on", "Commented on", said("path")),
        "changes_commit" => ("Committing", "Committed", said("message")),
        "pr_status" => ("Checking the pull request", "Checked the pull request", none()),
        "skills_add" => ("Adding a skill", "Added a skill", said("source")),
        "memory_save" => ("Saving to memory", "Saved to memory", said("title")),
        "memory_edit" => ("Changing memory", "Changed memory", said("title")),
        "memory_read" => ("Reading memory", "Read memory", said("title")),
        "session_search" => ("Searching past sessions", "Searched past sessions", none()),
        "session_read" => ("Reading a past session", "Read a past session", none()),
        "session_list" => ("Looking at your sessions", "Looked at your sessions", none()),
        "session_rename" => ("Renaming this session", "Renamed this session", said("name")),
        "session_compact" => ("Shortening this session's history", "Shortened this session's history", none()),
        "session_archive" => ("Archiving this session", "Archived this session", none()),
        "session_send" => ("Messaging another session", "Messaged another session", none()),
        "session_watch" => ("Watching another session", "Watched another session", none()),
        "session_new" => ("Opening a new session", "Opened a new session", none()),
        "session_continue_in" => ("Continuing in another provider", "Continued in another provider", none()),
        "terminal_list" => ("Looking at the terminal's tabs", "Looked at the terminal's tabs", none()),
        "terminal_open" => ("Opening a terminal tab", "Opened a terminal tab", said("title")),
        "terminal_run" => ("Running in the terminal", "Ran in the terminal", said("command")),
        "terminal_read" | "terminal_screen" => ("Reading the terminal", "Read the terminal", none()),
        "terminal_send" => ("Typing in the terminal", "Typed in the terminal", said("text")),
        "terminal_close" => ("Closing a terminal tab", "Closed a terminal tab", none()),
        "terminal_stop" => ("Stopping a command in the terminal", "Stopped a command in the terminal", none()),
        "agents_available" => ("Looking at the agents it can ask", "Looked at the agents it can ask", none()),
        "delegate" => ("Handing work to a worker", "Handed work to a worker", said("title")),
        "task_status" => ("Checking its workers", "Checked its workers", none()),
        "task_send" => ("Messaging a worker", "Messaged a worker", none()),
        "task_stop" => ("Stopping a worker", "Stopped a worker", none()),
        "task_wait" => ("Waiting for a worker", "Waited for a worker", none()),
        "task_land" => ("Landing a worker's changes", "Landed a worker's changes", none()),
        "report" => ("Reporting its result", "Reported its result", none()),
        "escalate" => ("Asking the session that started it", "Asked the session that started it", said("question")),
        "code_find" => ("Searching the code", "Searched the code", said("query")),
        "tool_search" => ("Looking for a tool", "Looked for a tool", said("query")),
        _ => return None,
    })
}

/// The element a page action landed on, from the `on …` line the answer's
/// changes begin with ("Full name" of `on textbox "Full name"`).
fn acted_on(result: &str) -> String {
    let answer: serde_json::Value = serde_json::from_str(result).unwrap_or_default();
    let changes = answer.get("changes").and_then(serde_json::Value::as_str).unwrap_or_default();
    let line = changes.lines().nth(1).and_then(|line| line.strip_prefix("on ")).unwrap_or_default();
    line.split('"').nth(1).unwrap_or(line).to_owned()
}

fn page_size(params: Params) -> String {
    match (param(params, "width"), param(params, "height"), param(params, "device")) {
        ("", _, device) => device.to_owned(),
        (width, "", _) => format!("to {width} px wide"),
        (width, height, _) => format!("to {width} \u{d7} {height}"),
    }
}

fn view_name(view: &str) -> String {
    match view {
        "changes" | "diff" => "the changes",
        "browser" => "the page",
        "terminal" => "the terminal",
        "tasks" => "the tasks",
        "pr" => "the pull request",
        _ => "the files",
    }
    .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(tool: &str, params: &[(&str, &str)], result: &str, status: ToolStatus) -> ToolCall {
        let params = params.iter().map(|(key, value)| ((*key).to_owned(), (*value).to_owned())).collect();
        transcript_core::tool::ToolEvent::new("c", ToolKind::Mcp { server: "baaz".into(), tool: tool.into() }, "", status)
            .body(ToolBody::Mcp { params, result_json: result.to_owned() })
            .block()
            .as_tool_call()
            .expect("a call")
    }

    fn said(tool: &str, params: &[(&str, &str)], result: &str) -> String {
        let (verb, what) = own_tool_words(&call(tool, params, result, ToolStatus::Success)).expect("one of Baaz's own");
        format!("{verb} {what}").trim().to_owned()
    }

    #[test]
    fn a_page_tool_says_what_it_did() {
        assert_eq!(said("browser_navigate", &[("url", "http://localhost:8914/contact.html")], ""), "Opened localhost:8914/contact.html");
        assert_eq!(said("browser_ask", &[("kind", "login"), ("message", "Sign in to GitHub")], ""), "Asked you Sign in to GitHub");
        let filled = serde_json::json!({"changes": "<page-content 1>\non textbox \"Full name\"\n+ x\n</page-content 1>"}).to_string();
        assert_eq!(said("browser_act", &[("action", "fill"), ("ref", "e1")], &filled), "Filled in Full name");
        assert_eq!(said("browser_act", &[("action", "press"), ("key", "PageDown")], ""), "Pressed PageDown");
        assert_eq!(said("browser_emulate", &[("width", "390"), ("height", "844")], ""), "Resized the page to 390 \u{d7} 844");
        let running = own_tool_words(&call("browser_snapshot", &[], "", ToolStatus::Running)).expect("words");
        assert_eq!(running.0, "Reading the page");
    }

    /// With tool search on, most of Baaz's tools run through `tool_run`.
    #[test]
    fn a_tool_run_by_name_has_that_tools_words() {
        assert_eq!(said("tool_run", &[("call", "browser_act"), ("arguments", r#"{"action":"press","key":"End"}"#)], ""), "Pressed End");
        assert_eq!(said("tool_search", &[("query", "screenshots")], ""), "Looked for a tool screenshots");
    }

    /// Every tool Baaz gives an agent has words: a worker's lead read
    /// "Using baaz \u{b7} task_wait" while it waited.
    #[test]
    fn every_tool_baaz_gives_an_agent_has_words() {
        let classes = include_str!("../../mcp-bridge/src/classes.rs");
        let table = classes.split("pub const TOOL_TABLE").nth(1).and_then(|rest| rest.split("\n];").next()).expect("the table");
        let names: Vec<&str> = table.lines().filter(|line| !line.trim_start().starts_with("//")).filter_map(|line| line.split('"').nth(1)).collect();
        assert!(names.len() > 40, "{names:?}");
        let without: Vec<&&str> = names.iter().filter(|name| **name != "ping" && words(name, &[], "").is_none()).collect();
        assert!(without.is_empty(), "{without:?}");
    }

    #[test]
    fn another_servers_tool_keeps_its_own_words() {
        let mut other = call("browser_navigate", &[("url", "https://a.example")], "", ToolStatus::Success);
        other.kind = ToolKind::Mcp { server: "playwright".into(), tool: "browser_navigate".into() };
        assert_eq!(own_tool_words(&other), None);
    }
}
