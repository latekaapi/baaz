//! Baaz's own tools in words: what a call of one did, as its row in the
//! chat says it. A person who opened a page's work read "baaz · browser_act
//! e1" and the page's raw JSON, once per field of a form.

use mcp_bridge::names;
use aui_protocol::{ToolBody, ToolCall, ToolKind, ToolStatus};

/// A call's parameters by name.
type Params<'a> = &'a [(String, String)];

fn param<'a>(params: Params<'a>, name: &str) -> &'a str {
    params.iter().find(|(key, _)| key == name).map(|(_, value)| value.trim()).unwrap_or("")
}

/// The terminal input a provider shows as a shell card or a Baaz MCP call.
pub(crate) fn terminal_input(call: &ToolCall) -> Option<(&str, String)> {
    match (&call.kind, &call.body) {
        (ToolKind::Shell, _) if crate::transcript::is_terminal_card(call) => Some((names::TERMINAL_RUN, call.target.clone())),
        (ToolKind::Shell, _) if transcript_core::Verbs::terminal_other(names::TERMINAL_SEND).is_some_and(|v| call.verb == v.present) => {
            Some((names::TERMINAL_SEND, call.target.clone()))
        }
        (ToolKind::Mcp { server, tool }, ToolBody::Mcp { params, .. }) if server == "baaz" => {
            let wrapped = matches!(tool.as_str(), mcp_bridge::TOOL_RUN | mcp_bridge::TOOL_SEARCH);
            let name = mcp_bridge::bare_tool_name(if wrapped { param(params, "call") } else { tool });
            if !matches!(name, names::TERMINAL_RUN | names::TERMINAL_SEND) {
                return None;
            }
            let args = if wrapped {
                serde_json::from_str(param(params, "arguments")).ok()?
            } else {
                let keys = param(params, "keys");
                let keys = serde_json::from_str::<Vec<String>>(keys).unwrap_or_else(|_| vec![keys.to_owned()]);
                serde_json::json!({"command": param(params, "command"), "text": param(params, "text"), "keys": keys})
            };
            Some((name, transcript_core::tool::terminal_call(name, &args).1))
        }
        _ => None,
    }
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
        mcp_bridge::TOOL_RUN | mcp_bridge::TOOL_SEARCH if !param(params, "call").is_empty() => {
            let arguments = serde_json::from_str(param(params, "arguments")).unwrap_or_default();
            inner = transcript_core::approval::call_params(&arguments);
            (mcp_bridge::bare_tool_name(param(params, "call")), inner.as_slice())
        }
        tool => (tool.rsplit("__").next().unwrap_or(tool), params.as_slice()),
    };
    let (now, done, what) = words(tool, params, result_json)?;
    let verb = if running { now } else { done };
    Some((verb.to_owned(), what.split_whitespace().collect::<Vec<_>>().join(" ")))
}

const PAGE_READ: transcript_core::Verbs = transcript_core::Verbs { present: "Reading the page", past: "Read the page" };

/// The two parts of one page read in a browser chat. Only an exact,
/// successful single-tool lookup can be folded into the following call.
pub(crate) enum SnapshotStep {
    Lookup,
    Read(&'static str),
}

pub(crate) fn snapshot_step(kind: &ToolKind, body: &ToolBody, verb: &str, target: &str, status: ToolStatus) -> Option<SnapshotStep> {
    let read = || {
        let running = matches!(status, ToolStatus::Pending | ToolStatus::Running);
        Some(SnapshotStep::Read(if running { PAGE_READ.present } else { PAGE_READ.past }))
    };
    let lookup = || (status == ToolStatus::Success).then_some(SnapshotStep::Lookup);
    match kind {
        // The native tool search arrives as a Search with no structured body.
        ToolKind::Search if verb == "Looked up tools"
            && target.strip_suffix(" · 1 tool").unwrap_or(target) == names::BROWSER_SNAPSHOT => lookup(),
        ToolKind::Mcp { server, tool } if server == "baaz" => match mcp_bridge::bare_tool_name(tool) {
            names::BROWSER_SNAPSHOT => read(),
            mcp_bridge::TOOL_SEARCH => {
                let ToolBody::Mcp { params, .. } = body else { return None };
                match mcp_bridge::bare_tool_name(param(params, "call")) {
                    names::BROWSER_SNAPSHOT => read(),
                    "" if mcp_bridge::bare_tool_name(param(params, "query")) == names::BROWSER_SNAPSHOT => lookup(),
                    _ => None,
                }
            }
            _ => None,
        },
        _ => None,
    }
}

/// What a worker handed its lead, when `call` is its accepted `report`:
/// its answer, whatever it wrote beside it.
pub(crate) fn reported_result(call: &ToolCall) -> Option<String> {
    let (ToolKind::Mcp { server, tool }, ToolBody::Mcp { params, .. }) = (&call.kind, &call.body) else { return None };
    if server != "baaz" || call.status != ToolStatus::Success {
        return None;
    }
    let result = match tool.rsplit("__").next().unwrap_or(tool) {
        names::REPORT => param(params, "result").to_owned(),
        mcp_bridge::TOOL_RUN | mcp_bridge::TOOL_SEARCH if param(params, "call") == names::REPORT => {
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
    let opening = || ("Opening", "Opened", address());
    if let Some(verbs) = transcript_core::Verbs::terminal_other(tool) {
        let target = match tool {
            names::TERMINAL_OPEN => said("title"),
            names::TERMINAL_SEND => said("text"),
            _ => none(),
        };
        return Some((verbs.present, verbs.past, target));
    }
    Some(match tool {
        names::BROWSER_NAVIGATE => opening(),
        names::BROWSER_TABS => match param(params, "op") {
            "open" => opening(),
            "close" => ("Closing a page", "Closed a page", none()),
            "activate" => ("Switching pages", "Switched pages", none()),
            "name" => ("Naming a page", "Named a page", said("name")),
            _ => ("Looking at its pages", "Looked at its pages", none()),
        },
        names::BROWSER_SNAPSHOT | names::BROWSER_READ => (PAGE_READ.present, PAGE_READ.past, none()),
        names::BROWSER_SCREENSHOT => ("Taking a screenshot", transcript_core::Verbs::SCREENSHOT.past, none()),
        names::BROWSER_WAIT => ("Waiting for the page", "Waited for the page", none()),
        names::BROWSER_RUN => ("Running a script on the page", "Ran a script on the page", none()),
        names::BROWSER_FETCH => ("Fetching", transcript_core::Verbs::of(&ToolKind::Web).past, address()),
        names::BROWSER_CONSOLE => ("Reading the page's console", "Read the page's console", none()),
        names::BROWSER_NETWORK => ("Checking the page's requests", "Checked the page's requests", none()),
        names::BROWSER_ERRORS => ("Checking the page for errors", "Checked the page for errors", none()),
        names::BROWSER_EMULATE => ("Resizing the page", "Resized the page", page_size(params)),
        names::BROWSER_MEASURE => ("Measuring the page", "Measured the page", none()),
        names::BROWSER_UPLOAD => ("Uploading a file", "Uploaded a file", none()),
        names::BROWSER_ASK => ("Asking you", "Asked you", said("message")),
        names::BROWSER_ACT => {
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
        names::DESKTOP_APPS => ("Listing apps", "Listed apps", none()),
        names::DESKTOP_LAUNCH => {
            let path = param(params, "path").trim_end_matches('/');
            let name = path.rsplit('/').next().unwrap_or(path).trim_end_matches(".app");
            ("Opening", "Opened", if name.is_empty() { "an app".to_owned() } else { name.to_owned() })
        }
        names::DESKTOP_RELEASE if param(params, "app").is_empty() => ("Letting go of its apps", "Let go of its apps", none()),
        desktop if names::DESKTOP_TOOL_NAMES.contains(&desktop) => {
            let app = match param(params, "app") {
                "" => "an app".to_owned(),
                app => app.to_owned(),
            };
            let (present, past) = match desktop {
                names::DESKTOP_WINDOWS => ("Listing the windows of", "Listed the windows of"),
                names::DESKTOP_READ => ("Reading", "Read"),
                names::DESKTOP_SCREENSHOT => ("Taking a screenshot of", "Took a screenshot of"),
                names::DESKTOP_WAIT => ("Waiting for", "Waited for"),
                names::DESKTOP_RELEASE => ("Letting go of", "Let go of"),
                _ => ("Using", "Used"),
            };
            (present, past, app)
        }
        names::PANE_SHOW => {
            let target = match param(params, "path") {
                "" => view_name(param(params, "view")),
                path => path.to_owned(),
            };
            ("Showing you", "Showed you", target)
        }
        names::CHANGES_READ => ("Reading the changes", "Read the changes", said("file")),
        names::CHANGES_REVERT => ("Undoing changes to", "Undid changes to", said("path")),
        names::CHANGES_COMMENT => ("Commenting on", "Commented on", said("path")),
        names::CHANGES_COMMIT => ("Committing", "Committed", said("message")),
        names::PR_STATUS => ("Checking the pull request", "Checked the pull request", none()),
        names::SKILLS_ADD => ("Adding a skill", "Added a skill", said("source")),
        names::MEMORY_SAVE => ("Saving to memory", "Saved to memory", said("title")),
        names::MEMORY_EDIT => ("Changing memory", "Changed memory", said("title")),
        names::MEMORY_READ => ("Reading memory", "Read memory", said("title")),
        names::SESSION_SEARCH => ("Searching past sessions", "Searched past sessions", none()),
        names::SESSION_READ => ("Reading a past session", "Read a past session", none()),
        names::SESSION_LIST => ("Looking at your sessions", "Looked at your sessions", none()),
        names::SESSION_RENAME => ("Renaming this session", "Renamed this session", said("name")),
        names::SESSION_COMPACT => ("Shortening this session's history", "Shortened this session's history", none()),
        names::SESSION_ARCHIVE => ("Archiving this session", "Archived this session", none()),
        names::SESSION_SEND => ("Messaging another session", "Messaged another session", none()),
        names::SESSION_WATCH => ("Watching another session", "Watched another session", none()),
        names::SESSION_NEW => ("Opening a new session", "Opened a new session", none()),
        names::SESSION_CONTINUE_IN => ("Continuing in another provider", "Continued in another provider", none()),
        names::TERMINAL_RUN => ("Running in the terminal", "Ran in the terminal", said("command")),
        names::AGENTS_AVAILABLE => ("Looking at the agents it can ask", "Looked at the agents it can ask", none()),
        names::DELEGATE => ("Handing work to a worker", "Handed work to a worker", said("title")),
        names::TASK_STATUS => ("Checking its workers", "Checked its workers", none()),
        names::TASK_SEND => ("Messaging a worker", "Messaged a worker", none()),
        names::TASK_STOP => ("Stopping a worker", "Stopped a worker", none()),
        names::TASK_WAIT => ("Waiting for a worker", "Waited for a worker", none()),
        names::TASK_LAND => ("Landing a worker's changes", "Landed a worker's changes", none()),
        names::TASK_MERGED => ("Closing work merged by hand", "Closed work merged by hand", none()),
        names::SCREENS_WALK => ("Capturing the screens", "Captured the screens", none()),
        names::SCREENS_OPEN if param(params, "shot").is_empty() => ("Listing the captures", "Listed the captures", none()),
        names::SCREENS_OPEN => ("Looking at", "Looked at", said("shot")),
        names::REPORT => ("Reporting its result", "Reported its result", none()),
        names::ESCALATE => ("Asking the session that started it", "Asked the session that started it", said("question")),
        names::CODE_FIND => ("Searching the code", "Searched the code", said("query")),
        mcp_bridge::TOOL_SEARCH => ("Looking for a tool", "Looked for a tool", said("query")),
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
    fn terminal_approval_previews_wait_before_sending() {
        for (name, key) in [("terminal_run", "command"), ("terminal_send", "text")] {
            let pending = call(name, &[(key, "q")], "", ToolStatus::Pending);
            let (verb, target) = crate::transcript::run_verb_target(&pending);
            assert_eq!(target, "q");
            assert!(verb.starts_with("Waiting"), "{name}: {verb}");
        }
        let keys = call("terminal_send", &[("keys", r#"["down","enter"]"#)], "", ToolStatus::Running);
        assert_eq!(terminal_input(&keys), Some(("terminal_send", "down enter".into())));
        let wrapped = call(mcp_bridge::TOOL_RUN, &[("call", "terminal_run"), ("arguments", r#"{"command":"echo  hi"}"#)], "", ToolStatus::Running);
        assert_eq!(terminal_input(&wrapped), Some(("terminal_run", "echo  hi".into())));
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

    #[test]
    fn terminal_and_browser_rows_keep_their_words_and_targets() {
        let params = [("command", "echo hi"), ("title", "build"), ("text", "y"), ("url", "https://example.org/")];
        for (tool, now, done, target) in [
            ("terminal_list", "Looking at the terminal's tabs", "Looked at the terminal's tabs", ""),
            ("terminal_open", "Opening a terminal tab", "Opened a terminal tab", "build"),
            ("terminal_run", "Running in the terminal", "Ran in the terminal", "echo hi"),
            ("terminal_read", "Reading the terminal", "Read the terminal", ""),
            ("terminal_screen", "Reading the terminal", "Read the terminal", ""),
            ("terminal_send", "Typing in the terminal", "Typed in the terminal", "y"),
            ("terminal_close", "Closing a terminal tab", "Closed a terminal tab", ""),
            ("terminal_stop", "Stopping a command in the terminal", "Stopped a command in the terminal", ""),
            ("browser_screenshot", "Taking a screenshot", "Took a screenshot", ""),
            ("browser_fetch", "Fetching", "Fetched", "example.org"),
        ] {
            for (status, verb) in [(ToolStatus::Pending, now), (ToolStatus::Running, now), (ToolStatus::Success, done)] {
                assert_eq!(own_tool_words(&call(tool, &params, "", status)), Some((verb.into(), target.into())), "{tool}");
            }
        }
        assert_eq!(said("terminal_send", &[("keys", "enter")], ""), "Typed in the terminal");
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
        let names = mcp_bridge::classes::TOOL_TABLE.map(|entry| entry.name);
        assert!(names.len() > 40, "{names:?}");
        let without: Vec<&&str> = names.iter().filter(|name| words(name, &[], "").is_none()).collect();
        assert!(without.is_empty(), "{without:?}");
        for (wrapper, name) in [(mcp_bridge::TOOL_SEARCH, names::PR_STATUS), (mcp_bridge::TOOL_RUN, names::TERMINAL_RUN)] {
            for status in [ToolStatus::Running, ToolStatus::Success] {
                let expected = own_tool_words(&call(name, &[], "", status)).expect("the direct call has words");
                for prefix in ["", "mcp__baaz__", "mcp__baaz.", "baaz__", "baaz."] {
                    let inner = format!("{prefix}{name}");
                    let wrapped = call(wrapper, &[("call", &inner)], "", status);
                    assert_eq!(own_tool_words(&wrapped), Some(expected.clone()), "{wrapper} calling {inner}");
                }
            }
        }
    }

    #[test]
    fn desktop_rows_name_the_app() {
        assert_eq!(said("desktop_act", &[("app", "sh.baaz.fixture")], ""), "Used sh.baaz.fixture");
        assert_eq!(said("desktop_read", &[("app", "4242")], ""), "Read 4242");
        assert_eq!(said("desktop_launch", &[("path", "/tmp/build/Demo.app/")], ""), "Opened Demo");
        assert_eq!(said("desktop_release", &[], ""), "Let go of its apps");
        assert_eq!(said("desktop_apps", &[], ""), "Listed apps");
    }

    #[test]
    fn another_servers_tool_keeps_its_own_words() {
        let mut other = call("browser_navigate", &[("url", "https://a.example")], "", ToolStatus::Success);
        other.kind = ToolKind::Mcp { server: "playwright".into(), tool: "browser_navigate".into() };
        assert_eq!(own_tool_words(&other), None);
    }
}
