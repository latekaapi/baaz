//! The orchestration relay: a lead session hands
//! work to worker sessions on any provider, and workers report back, as MCP
//! tools forwarded to the app's socket — same routing, same token, same
//! absence rule. Who calls is the bridge's session, never the agent's word.

use crate::names;
use serde_json::{Value, json};

use crate::terminal::TerminalTarget;
use crate::ToolRegistry;

/// Steering for the model.
pub const INSTRUCTIONS: &str = "To split work across agents — \"write with Sonnet, review with Codex\", \"have \
    another agent do X\", \"run these in parallel\" — use delegate (agents_available says who can take a task); \
    give each task 2-5 acceptance criteria drawn from the person's words and show them in your message. You are \
    woken when your tasks settle; task_status shows them meanwhile, and task_wait waits for one (never poll in a loop, and never replace a worker that is still starting). If you were given a task, finish by \
    calling report, or escalate when blocked. A worker's change reaches this folder only through task_land: never \
    copy, apply or merge it by hand. When task_land stops on the person's uncommitted files, ask the person with the \
    choices it returns; to go on from work that stopped early, delegate with base; to have work reviewed, delegate with reviews; a reviewer's findings go back to the writer with task_send (or a fix-up task), never into \
    this folder by you. Never edit a file the person has uncommitted changes in while you have tasks open: that \
    work is theirs; have the writer change it on its branch and let task_land ask. To open a session that works on its own, nested under yours \
    (\"open a new session with X and have it…\"), use session_new: it runs the prompt now (draft leaves it unsent). \
    session_list names Baaz's sessions as the person sees them; to be told when one finishes, use session_watch with \
    notify (never poll it or read Baaz's database).";

/// The tools, in contract order.
pub use crate::names::ORCHESTRA_TOOL_NAMES;

/// The screens of a walk (baaz-core's `walks`), as `delegate` and
/// `screens_walk` take them.
fn walk_schema(description: &str) -> Value {
    json!({"type": "array", "description": description, "items": {"type": "object", "required": ["name", "path"], "properties": {
        "name": {"type": "string"},
        "path": {"type": "string", "description": "From the app's address: /trip."},
        "widths": {"type": "array", "items": {"type": "integer"}, "description": "Default 1280 and 390."},
        "steps": {"type": "array", "description": "How to reach the state, each {click: a control's name} or {wait: a text}.", "items": {"type": "object", "properties": {"click": {"type": "string"}, "wait": {"type": "string"}}}},
    }}})
}

/// One tool's advertisement: name, description, JSON Schema.
pub fn tool_defs() -> Vec<(String, String, Value)> {
    let def = |name: &str, description: &str, schema: Value| (name.to_owned(), description.to_owned(), schema);
    let task = json!({"type": "object", "required": ["task"], "properties": {"task": {"type": "string", "description": "A task id from delegate."}}});
    vec![
        def(
            names::AGENTS_AVAILABLE,
            "Which agents can take a task now: each provider (Claude Code, Codex, Muse, …), whether it is signed in, its models and effort levels, how it bills and whether it can be steered mid-turn; and the limits. Read-only.",
            json!({"type": "object", "properties": {}}),
        ),
        def(
            names::DELEGATE,
            "Hand a task to another agent, which works in its own session the person can watch: \"write this with Sonnet\", \"have Codex review it\", \"use Muse to import them\", \"do these in parallel\". A writer gets its own worktree, cut from this folder as it is now (your uncommitted work included); a reviewer reads, changing nothing and writing no file: its findings come back in its report, which a task chained after it receives. Give 2-5 acceptance criteria from the person's words; Baaz checks the work before it counts as done. Use after to chain tasks (the next starts when the previous passes, with its report and branch). You are woken once when your tasks settle. A brief over ~1 KB goes in a file you write first (brief_file), never inline.",
            json!({"type": "object", "required": ["provider"], "properties": {
                "task": {"type": "string", "description": "What the worker should do, complete enough to act on alone. Over ~1 KB, write it to a file and pass brief_file instead (a long inline brief can fail to parse)."},
                "brief_file": {"type": "string", "description": "A file you wrote holding the brief, in this folder or /tmp: Baaz reads it as the task (after task, when both are given). Use it for any brief over ~1 KB."},
                "title": {"type": "string", "description": "A few words for the sidebar."},
                "provider": {"type": "string", "description": "claude-code, codex, muse, … (agents_available)."},
                "model": {"type": "string", "description": "A model the provider knows; omit for its default."},
                "effort": {"type": "string", "description": "Reasoning effort the person asked for (low, medium, high, xhigh, …; agents_available lists each provider's); omit for the provider's default."},
                "role": {"type": "string", "enum": ["writer", "reviewer", "helper"], "description": "Default writer."},
                "criteria": {"type": "array", "items": {"anyOf": [{"type": "string"}, {"type": "object", "required": ["text"], "properties": {"text": {"type": "string"}, "proof": {"type": "string", "enum": ["check", "reviewer", "screen", "person"]}}}]}, "minItems": 1, "maxItems": 5, "description": "2-5 acceptance criteria; the worker meets them as given, and only you revise them (task_send with amend). Each is its text, or {text, proof} to say who proves it: check (the command), reviewer, screen (a reviewer looking at a capture Baaz gave it; use it for anything about how a page looks) or person. Without proof Baaz guesses from the words, and what nothing proves needs accept_unreviewed to land."},
                "check": {"type": "string", "description": "A command that must exit 0 (default: the project's tests, found by Baaz)."},
                "after": {"type": "array", "items": {"type": "string"}, "description": "Task ids that must pass first."},
                "reviews": {"type": "string", "description": "A writer's task to review: the reviewer opens in that worktree with its diff in the brief, at once (add after to wait until it passes). Makes the role reviewer."},
                "proofs": {"type": "array", "items": {"type": "string"}, "description": "With reviews: commands Baaz runs in the reviewed worktree first; the reviewer, which can run none itself, gets their output."},
                "walk": walk_schema("A writer whose work shows on screen: the screens Baaz captures itself before it starts and after it reports, for the reviewer and the person (default: the project's own, [[walk.screen]] in .baaz/project.toml)."),
                "base": {"type": "string", "description": "Go on from earlier work instead of starting over: a task of yours that stopped or did not pass (its id), or a branch. The new writer's branch starts at that work's tip, and it is told where any uncommitted files were saved. Writers only."},
                "inputs": {"type": "array", "items": {"type": "string"}, "description": "Files, notes or facts the worker needs."},
                "scope": {"type": "array", "items": {"type": "string"}, "description": "A writer: the paths its change may touch. A reviewer or helper: the files to look at (it reads them and writes nothing; name only files that exist)."},
                "budget": {"type": "object", "properties": {"tokens": {"type": "integer"}, "minutes": {"type": "integer"}}, "description": "Its ceiling: tokens (new input and output; input re-read from the provider's cache is not counted) and minutes. You and the worker are told at 50% and 80%; at the limit it gets about five minutes to commit and report, and then its work is judged as it stands."},
            }}),
        ),
        def(
            names::TASK_STATUS,
            "Your tasks (or one): state, worker, minutes, what it is doing now, its report and Baaz's verdict. A worker reads \"starting\" until its first output (a lane can take a minute to open): that is not a stall. To wait for a task, call task_wait (or end your turn: you are woken when your tasks settle); never poll task_status in a loop. Read-only.",
            json!({"type": "object", "properties": {"task": {"type": "string"}}}),
        ),
        def(
            names::TASK_SEND,
            "Steer your task's worker: a message steered into its running turn where the provider allows, else queued for its next. It reads as from its lead (you), and the worker follows it as a revision of its task. When the person changes what the task must do, pass amend: its criteria (and scope) in the task are replaced, so Baaz checks the worker against the revised ones.",
            json!({"type": "object", "required": ["task"], "properties": {
                "task": {"type": "string"},
                "text": {"type": "string", "description": "The message. Over ~1 KB, use brief_file instead."},
                "brief_file": {"type": "string", "description": "A file you wrote holding the message, in this folder or /tmp; read after text when both are given."},
                "amend": {"type": "object", "description": "Revise the task: criteria replaces its acceptance criteria (1-5), scope the paths its change may touch, budget its ceiling in all (a task that stopped at its budget goes on).", "properties": {
                    "criteria": {"type": "array", "items": {"anyOf": [{"type": "string"}, {"type": "object", "required": ["text"], "properties": {"text": {"type": "string"}, "proof": {"type": "string", "enum": ["check", "reviewer", "screen", "person"]}}}]}, "minItems": 1, "maxItems": 5, "description": "Each its text, or {text, proof} as in delegate."},
                    "scope": {"type": "array", "items": {"type": "string"}, "description": "The whole list (it replaces the old one; [] is any file). Work that failed only on its scope is judged again at once, with no worker turn."},
                    "budget": {"type": "object", "properties": {"tokens": {"type": "integer"}, "minutes": {"type": "integer"}}},
                }},
            }}),
        ),
        def(names::TASK_STOP, "Stop a task: its worker's turn ends and the task is stopped.", task.clone()),
        def(
            names::TASK_WAIT,
            "Wait briefly (at most 60 seconds) for a task to settle; prefer ending your turn — you are woken when your tasks settle. Read-only.",
            json!({"type": "object", "required": ["task"], "properties": {"task": {"type": "string"}, "seconds": {"type": "integer"}}}),
        ),
        def(
            names::TASK_LAND,
            "The only way a worker's change reaches this folder: never copy, apply or merge it by hand. Lands passed tasks into this folder's branch one at a time, one commit each holding only that task's own change, running the check after each. Uncommitted work here stays as it is; a task that changed one of those files stops with the files and two choices to put to the person: they commit or stash their edits and you land again, or you land again with skip_paths (the rest lands, the worker's change to those files stays on its branch). A conflict stops with the files named (never resolved). Each worktree is saved to a ref before it is removed. When the person wants work that came back without passing its check, land it here too: Baaz asks them on a card first.",
            json!({"type": "object", "required": ["tasks"], "properties": {
                "tasks": {"type": "array", "items": {"type": "string"}},
                "skip_paths": {"type": "array", "items": {"type": "string"}, "description": "Only files a land stopped on because the person has uncommitted edits there, when the person chose to land without them; any other path is refused."},
                "accept_unreviewed": {"type": "string", "description": "Why you land work with criteria nobody passed (task_land names them). Kept on the task, where the person reads it; prefer having them reviewed."},
            }}),
        ),
        def(
            names::TASK_MERGED,
            "Close a task whose work is in this folder's branch already, because it was merged or squashed outside task_land. Baaz compares its branch with HEAD first: when anything is missing it names the files and closes nothing. Its worktree is put away, its branch stays, and tasks waiting on it start.",
            task.clone(),
        ),
        def(
            names::SCREENS_WALK,
            "Have Baaz open this folder's own running app and capture its screens itself (nothing is asked of a model): each named screen at each width, with its page errors and layout facts. Baaz does this by itself before a writer starts and after it reports; use this to look again after a land. Answers which screens it captured and why it could not the others; open one with screens_open.",
            json!({"type": "object", "required": ["task"], "properties": {
                "task": {"type": "string", "description": "The writer's task whose screens these are."},
                "walk": walk_schema("The screens, when not the task's own."),
            }}),
        ),
        def(
            names::SCREENS_OPEN,
            "See one capture Baaz made of a task's screens, as an image with what was measured there. Baaz records that you opened it: a criterion about a screen counts as met only by a reviewer that opened its capture and names the shot in its evidence. Without shot it lists the captures.",
            json!({"type": "object", "required": ["task"], "properties": {
                "task": {"type": "string", "description": "The writer's task."},
                "shot": {"type": "string", "description": "The capture, by its name (\"trip-sheet-390\")."},
                "side": {"type": "string", "enum": ["before", "after", "landed"], "description": "Before the work, after it (default), or in your folder once landed (after screens_walk)."},
            }}),
        ),
        def(
            names::SESSION_LIST,
            "Baaz's sessions by the names the person sees in the sidebar (their rename first): each one's id, link (written as a markdown link, [title](baaz://session/<id>), a click opens it in Baaz), title, provider, project, state, whether a turn is running and whether it is open in Baaz; yours is marked. Newest first; this project unless scope is all. Use it to find \"the deploy session\" before session_send or session_watch. Read-only.",
            json!({"type": "object", "properties": {"scope": {"type": "string", "enum": ["project", "all"], "description": "Default project."}}}),
        ),
        def(
            names::SESSION_SEND,
            "Send another Baaz session a message (by session id from session_list, session_search or task_status): steered where its provider allows, else queued; an idle session starts a turn. It reads as from your session (an agent), not the person; to your own task's worker use task_send. At most 10 an hour to one session; the person is asked first when it is another project's or may do more than this one.",
            json!({"type": "object", "required": ["session", "text"], "properties": {"session": {"type": "string"}, "text": {"type": "string"}}}),
        ),
        def(
            names::SESSION_WATCH,
            "Be told when other sessions finish, on any provider (\"tell me when the codex session finishes\"): with notify true you get one message when each next finishes a turn or is closed, and are woken by it; nothing is spent in the watched session, and a watch expires after 12 hours. Never poll, run ps or read Baaz's files to find out. Without notify, the sessions become your tasks (\"these three sessions, then land and push\"): Baaz checks and lands them like delegated work. Session ids come from session_list.",
            json!({"type": "object", "required": ["sessions"], "properties": {
                "sessions": {"type": "array", "items": {"type": "string"}},
                "notify": {"type": "boolean", "description": "Only tell you when each finishes (default false: they become your tasks)."},
                "check": {"type": "string", "description": "As tasks only: a command that must exit 0."},
            }}),
        ),
        def(
            names::SESSION_NEW,
            "Open a new session that runs your prompt now, nested under this one in the sidebar: \"open a new session with Codex and have it…\", \"start a session that…\", \"spin up a session to do X\". The person watches it there; you stay here. Its result does not come back to you (for work you need back, checked, use delegate). At most 5 an hour; a session an agent opened opens more only when the person asks there. Set draft only when the person wants to review the prompt first (\"draft\", \"let me check it\"): it then waits in its composer, unsent. Answers the new session's id and link; to point the person at it, write the link as a markdown link, [its title](baaz://session/<id>): a click opens it in Baaz.",
            json!({"type": "object", "required": ["prompt"], "properties": {
                "prompt": {"type": "string", "description": "The prompt, complete enough for the new session to act on alone."},
                "title": {"type": "string", "description": "A few words for the sidebar."},
                "provider": {"type": "string", "description": "claude-code, codex, muse, … (agents_available); omit for your own."},
                "model": {"type": "string", "description": "A model id from agents_available; omit for the provider's default."},
                "effort": {"type": "string", "description": "Reasoning effort (low, medium, high, xhigh, …; agents_available lists each provider's); omit for the provider's default."},
                "draft": {"type": "boolean", "description": "Leave the prompt unsent for the person to review (default false: it runs now)."},
            }}),
        ),
        def(
            names::REPORT,
            "Finish the task you were given: your result and, for each acceptance criterion, how you met it. A reviewer also gives its outcome and findings. Baaz then checks the work. Only for a session that was given a task.",
            json!({"type": "object", "required": ["result"], "properties": {
                "result": {"type": "string"},
                "criteria": {"type": "array", "items": {"type": "object", "properties": {"criterion": {"type": "string"}, "met": {"type": "boolean"}, "evidence": {"type": "string"}}}},
                "outcome": {"type": "string", "enum": ["accept", "hold"], "description": "A reviewer's: hold when the work must not land as it is."},
                "findings": {"type": "array", "items": {"type": "object", "required": ["severity", "evidence"], "properties": {"severity": {"type": "string", "enum": ["P0", "P1", "P2", "P3"]}, "criterion": {"type": "string", "description": "The criterion it is about: its number or label in your brief (1, W2), or its text."}, "where": {"type": "string"}, "evidence": {"type": "string", "description": "What you saw."}}}, "description": "A reviewer's: one entry for each defect."},
                "not_checked": {"type": "array", "items": {"type": "string"}, "description": "A reviewer's: what you did not look at; a criterion by its number, label or text."},
            }}),
        ),
        def(
            names::ESCALATE,
            "Ask for a decision you cannot make on the task you were given: your lead answers it (or passes it to the person), and your task pauses until then. Use to: \"person\" only for what is the person's alone to decide.",
            json!({"type": "object", "required": ["question"], "properties": {"question": {"type": "string"}, "options": {"type": "array", "items": {"type": "string"}}, "to": {"type": "string", "enum": ["lead", "person"], "description": "Who decides; your lead when omitted."}}}),
        ),
    ]
}

/// Register the tools, each forwarded over the terminal socket.
pub fn register_orchestra_tools(registry: &mut ToolRegistry, target: &TerminalTarget) {
    for (name, description, schema) in tool_defs() {
        let target = target.clone();
        let tool = name.clone();
        registry
            .register(name, description, schema, move |args| {
                let outcome = super::terminal::forward_call_with(&target.socket, &target.session, target.token.as_deref(), &tool, &args)?;
                Ok(if tool == names::SCREENS_OPEN { super::browser::as_picture(outcome) } else { outcome })
            })
            .expect("fresh registry takes the orchestration tools");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tools_are_declared_in_order_with_their_phrases() {
        let defs = tool_defs();
        let names: Vec<&str> = defs.iter().map(|(name, _, _)| name.as_str()).collect();
        assert_eq!(names, ORCHESTRA_TOOL_NAMES);
        assert!(defs[1].1.contains("have Codex review it") && defs[1].1.contains("in parallel"));
        assert_eq!(defs[1].2["properties"]["criteria"]["maxItems"], 5);
    }

    /// docs/90 6.7: a long brief travels as a file on delegate and
    /// task_send, and the text says when to use one.
    #[test]
    fn a_long_brief_goes_as_a_file() {
        let defs = tool_defs();
        for name in ["delegate", "task_send"] {
            let (_, description, schema) = defs.iter().find(|(n, _, _)| n == name).expect(name);
            assert_eq!(schema["properties"]["brief_file"]["type"], "string", "{name}");
            let required: Vec<&str> = schema["required"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
            assert!(!required.contains(&"text") && (name != "delegate" || !required.contains(&"task")), "{name}: {required:?}");
            let _ = description;
        }
        let delegate = &defs.iter().find(|(n, _, _)| n == "delegate").unwrap().1;
        assert!(delegate.contains("over ~1 KB") && delegate.contains("brief_file"), "{delegate}");
    }

    /// docs/90 6.3: session_watch takes notify, and the text says
    /// to watch rather than poll.
    #[test]
    fn session_watch_notifies_instead_of_polling() {
        let defs = tool_defs();
        let (_, description, schema) = defs.iter().find(|(name, _, _)| name == "session_watch").expect("session_watch");
        assert_eq!(schema["properties"]["notify"]["type"], "boolean");
        assert!(description.contains("notify true") && description.contains("12 hours") && description.contains("Never poll"), "{description}");
        assert!(INSTRUCTIONS.contains("session_watch with") && INSTRUCTIONS.contains("never poll"), "{INSTRUCTIONS}");
    }

    /// docs/90 5.12: the lead lands only with task_land, never by
    /// hand, and can land without the person's files when they choose so.
    #[test]
    fn task_land_is_the_only_way_and_can_skip_the_persons_files() {
        let defs = tool_defs();
        let (_, description, schema) = defs.iter().find(|(name, _, _)| name == "task_land").expect("task_land");
        assert_eq!(schema["properties"]["skip_paths"]["type"], "array");
        assert!(description.contains("never copy, apply or merge it by hand"), "{description}");
        assert!(description.contains("skip_paths"));
        assert!(INSTRUCTIONS.contains("only through task_land: never copy, apply or merge it by hand"), "{INSTRUCTIONS}");
        // docs/90 5.12: the lead's own edits stay out of the person's uncommitted files.
        assert!(INSTRUCTIONS.contains("Never edit a file the person has uncommitted changes in"), "{INSTRUCTIONS}");
        assert!(INSTRUCTIONS.contains("go back to the writer with task_send"));
    }
}
