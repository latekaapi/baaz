//! Tool cards: the verb table and its tense, the baaz terminal tools, and
//! wall-clock durations (docs/81 B F-1, F-2).

use std::time::Instant;

use aui_protocol::{Block, DiffStat, ToolBody, ToolKind, ToolStatus};
use mcp_bridge::names::{self, ToolFamily};
use serde_json::Value;

/// The running verb of a baaz terminal tool card (D51).
pub const TERMINAL_RUNNING_VERB: &str = "Running in terminal";

/// The settled verb of a baaz terminal tool card (D51).
pub const TERMINAL_RAN_VERB: &str = "Ran in terminal";

/// The verb a card that never ran reads, whatever its kind: the person or
/// the provider refused it.
pub const DENIED_VERB: &str = "Denied";

/// How Baaz's own tools tell an agent that the person pressed Deny on
/// Baaz's card. Every provider reports it as a failed call; its card reads
/// [`DENIED_VERB`], as a card the provider itself asked with does (F-197).
pub const PERSON_SAID_NO: &str = "the person said no to this: ";

/// What Baaz has a provider tell its agent when the person pressed Deny on
/// the provider's own card; their words, when they gave any, follow after
/// "They said: ". The provider keeps it as the call's failed result, so a
/// session read back from its history finds it there (F-206).
pub const PERSON_DENIED: &str = "The user denied this tool call.";

/// The person's words after [`PERSON_DENIED`] in a failed result: `None`
/// when the text is no denial, `Some(None)` when they gave none.
fn denial_words(body: &ToolBody) -> Option<Option<String>> {
    let text = match body {
        ToolBody::Shell { output_lines, .. } => output_lines.join("\n"),
        ToolBody::Mcp { result_json, .. } => result_json.clone(),
        _ => return None,
    };
    let words = text.trim().strip_prefix(PERSON_DENIED)?.trim();
    Some((!words.is_empty()).then(|| words.to_owned()))
}

/// Whether `tool` is one of the baaz terminal tools (`docs/14-terminal.md`
/// §4), by its bare name. A call to one folds to a shell card with
/// terminal verbs (D51) — the command in the header, the run's output as
/// the body — never the raw request/response JSON.
pub fn is_terminal_tool(tool: &str) -> bool {
    ToolFamily::of(tool) == Some(ToolFamily::Terminal)
}

/// Wall-clock milliseconds since `start`, saturating at `u64`: the clock a
/// card falls back to when the wire timed nothing.
pub fn wall_ms_since(start: Instant) -> u64 {
    u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// A card's two verbs: what it reads while it has not finished, and once it
/// has. A card that never ran reads [`DENIED_VERB`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Verbs {
    /// Pending or running: the call has not run yet ("Run", "Edit").
    pub present: &'static str,
    /// Finished, either way ("Ran", "Edited").
    pub past: &'static str,
}

impl Verbs {
    /// The one table: every provider's cards read the same verbs for the
    /// same kind of work.
    pub fn of(kind: &ToolKind) -> Self {
        let (present, past) = match kind {
            ToolKind::Shell | ToolKind::Mcp { .. } => ("Run", "Ran"),
            ToolKind::Read => ("Read", "Read"),
            ToolKind::Edit => ("Edit", "Edited"),
            ToolKind::Write => ("Write", "Wrote"),
            ToolKind::Search => ("Search", "Searched"),
            ToolKind::Web => ("Fetch", "Fetched"),
            ToolKind::Browser => ("Browse", "Browsed"),
            ToolKind::SubAgent => ("Delegate", "Delegated"),
        };
        Self { present, past }
    }

    /// A baaz terminal tool's verbs.
    pub const TERMINAL: Self = Self { present: TERMINAL_RUNNING_VERB, past: TERMINAL_RAN_VERB };

    /// The terminal tools that run no command of their own: typing into a
    /// tab, reading one, opening and closing one ([`terminal_call`]).
    pub const TERMINAL_OTHER: [Self; 6] = [
        Self { present: "Typing in the terminal", past: "Typed in the terminal" },
        Self { present: "Reading the terminal", past: "Read the terminal" },
        Self { present: "Opening a terminal tab", past: "Opened a terminal tab" },
        Self { present: "Closing a terminal tab", past: "Closed a terminal tab" },
        Self { present: "Stopping a command in the terminal", past: "Stopped a command in the terminal" },
        Self { present: "Looking at the terminal's tabs", past: "Looked at the terminal's tabs" },
    ];

    /// The verbs shared by terminal cards and MCP rows for calls that run no command.
    pub fn terminal_other(tool: &str) -> Option<Self> {
        let [send, read, open, close, stop, list] = Self::TERMINAL_OTHER;
        Some(match tool {
            names::TERMINAL_SEND => send,
            names::TERMINAL_READ | names::TERMINAL_SCREEN => read,
            names::TERMINAL_OPEN => open,
            names::TERMINAL_CLOSE => close,
            names::TERMINAL_STOP => stop,
            names::TERMINAL_LIST => list,
            _ => return None,
        })
    }

    /// Whether `verb` is one of [`Self::TERMINAL_OTHER`]'s: a terminal call
    /// that ran nothing, so no summary counts it as a command.
    pub fn is_terminal_other(verb: &str) -> bool {
        Self::TERMINAL_OTHER.iter().any(|verbs| verbs.present == verb || verbs.past == verb)
    }

    /// A web search: a web card that searches rather than fetches.
    pub const WEB_SEARCH: Self = Self { present: "Search the web", past: "Searched the web" };

    /// Input written to a running process (an interactive shell).
    pub const SEND_INPUT: Self = Self { present: "Send input", past: "Sent input" };

    /// An agent's browser screenshot (docs/90 7.9): a Browser card.
    pub const SCREENSHOT: Self = Self { present: "Take a screenshot", past: "Took a screenshot" };

    /// A picture the model made: a Browser card with the picture in it.
    pub const PICTURE: Self = Self { present: "Make a picture", past: "Made a picture" };

    /// A verb that reads the same in every tense ("Loaded skill").
    pub const fn fixed(verb: &'static str) -> Self {
        Self { present: verb, past: verb }
    }

    /// The verb a card in `status` reads.
    pub fn verb(&self, status: ToolStatus) -> &'static str {
        match status {
            ToolStatus::Pending | ToolStatus::Running => self.present,
            ToolStatus::Cancelled => DENIED_VERB,
            ToolStatus::Success | ToolStatus::Error => self.past,
        }
    }
    /// The verb a `kind` card reading `verb` reads once it is `status`: the
    /// same pair in the other tense (a card settled by its turn's end, not
    /// by its own result). A verb no pair knows ("Loaded skill", "$") keeps
    /// its words.
    pub fn retense(kind: &ToolKind, verb: &str, status: ToolStatus) -> String {
        [Self::of(kind), Self::TERMINAL, Self::WEB_SEARCH, Self::SEND_INPUT, Self::SCREENSHOT, Self::PICTURE]
            .into_iter()
            .chain(Self::TERMINAL_OTHER)
            .find(|verbs| verbs.present == verb || verbs.past == verb || verb == DENIED_VERB && verbs == &Self::of(kind))
            .map_or(verb, |verbs| verbs.verb(status))
            .to_owned()
    }
}

/// One tool call as a fold reports it: what kind of work, on what, how it
/// stands. [`ToolEvent::block`] presents it — the verb comes from the
/// table, never from the fold.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolEvent {
    /// The call's stable id (the wire's item or tool-use id).
    pub id: String,
    /// What kind of work it is.
    pub kind: ToolKind,
    /// The verbs it reads; [`Verbs::of`] the kind unless a fold names a
    /// different pair (a terminal tool, a web search, a skill load).
    pub verbs: Verbs,
    /// What it works on: the command, the path, the query.
    pub target: String,
    /// How it stands.
    pub status: ToolStatus,
    /// How long it took, when known.
    pub duration_ms: Option<u64>,
    /// What it produced.
    pub body: ToolBody,
    /// The `+N/−N` chip of a file change.
    pub diff_stat: Option<DiffStat>,
}

impl ToolEvent {
    /// A call with no body, no duration and the kind's own verbs.
    pub fn new(id: impl Into<String>, kind: ToolKind, target: impl Into<String>, status: ToolStatus) -> Self {
        let verbs = Verbs::of(&kind);
        Self {
            id: id.into(),
            kind,
            verbs,
            target: target.into(),
            status,
            duration_ms: None,
            body: ToolBody::None,
            diff_stat: None,
        }
    }

    /// The same call reading `verbs`.
    pub fn verbs(mut self, verbs: Verbs) -> Self {
        self.verbs = verbs;
        self
    }

    /// The same call with `body`.
    pub fn body(mut self, body: ToolBody) -> Self {
        self.body = body;
        self
    }

    /// The same call timed at `duration_ms`.
    pub fn duration(mut self, duration_ms: Option<u64>) -> Self {
        self.duration_ms = duration_ms;
        self
    }

    /// The same call with a diff chip.
    pub fn diff_stat(mut self, stat: Option<DiffStat>) -> Self {
        self.diff_stat = stat;
        self
    }

    /// The card.
    pub fn block(mut self) -> Block {
        let refused = self.status == ToolStatus::Error && serde_json::to_string(&self.body).is_ok_and(|body| body.contains(PERSON_SAID_NO));
        if refused {
            self.status = ToolStatus::Cancelled;
            self.body = ToolBody::None;
        } else if let Some(words) = (self.status == ToolStatus::Error).then(|| denial_words(&self.body)).flatten() {
            self.status = ToolStatus::Cancelled;
            self.body = match words {
                Some(words) => ToolBody::Shell { output_lines: split_lines(&words), exit_code: None, live: false },
                None => ToolBody::None,
            };
        }
        Block::ToolCall {
            id: self.id,
            verb: self.verbs.verb(self.status).to_owned(),
            kind: self.kind,
            target: self.target,
            status: self.status,
            duration_ms: self.duration_ms,
            body: self.body,
            diff_stat: self.diff_stat,
        }
    }
}

/// One terminal tool's JSON answer (`docs/14-terminal.md` §4): `{tab,
/// block, status, exit_code?, duration_ms, output, …}`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TerminalAnswer {
    /// The run's output, when the answer carries one (`terminal_run`,
    /// `terminal_read`); `None` for list, open, send and close.
    pub output_lines: Option<Vec<String>>,
    /// The run's exit code, when it reported one.
    pub exit_code: Option<i32>,
    /// The tab it ran in.
    pub tab: Option<String>,
    /// How long it ran.
    pub duration_ms: Option<u64>,
}

impl TerminalAnswer {
    /// Read the answer off a result's text. `None` when the text is not a
    /// JSON object — the card then bodies the text itself, never a forged
    /// parse.
    pub fn parse(text: &str) -> Option<Self> {
        let value = serde_json::from_str::<Value>(text.trim()).ok()?;
        let object = value.as_object()?;
        Some(Self {
            output_lines: object.get("output").and_then(Value::as_str).map(split_lines),
            exit_code: object.get("exit_code").and_then(Value::as_i64).and_then(|code| i32::try_from(code).ok()),
            tab: object
                .get("tab")
                .and_then(Value::as_str)
                .filter(|tab| !tab.trim().is_empty())
                .map(str::to_owned),
            duration_ms: object.get("duration_ms").and_then(Value::as_u64),
        })
    }
}

/// A terminal tool's verbs and what it was done to, before its answer: the
/// command a run ran, the text or keys typed, nothing for the rest. Answering
/// `npm init`'s prompts read "Ran in terminal terminal_send" thirty times
/// and counted as thirty commands (docs/90 F-309).
pub fn terminal_call(tool: &str, args: &Value) -> (Verbs, String) {
    let said = |name: &str| args.get(name).and_then(Value::as_str).map(str::trim).filter(|said| !said.is_empty()).map(str::to_owned);
    let Some(verbs) = Verbs::terminal_other(tool) else {
        return (Verbs::TERMINAL, said("command").unwrap_or_else(|| tool.to_owned()));
    };
    let target = match tool {
        names::TERMINAL_SEND => {
            let keys = match args.get("keys") {
                Some(Value::Array(keys)) => Some(keys.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(" ")),
                _ => said("keys"),
            };
            said("text").or(keys).unwrap_or_default()
        }
        names::TERMINAL_OPEN => said("title").unwrap_or_default(),
        _ => String::new(),
    };
    (verbs, target)
}

/// A terminal card's header: the command, then the tab it ran in when the
/// tab says something the command does not.
pub fn terminal_target(command: String, tab: Option<&str>) -> String {
    match tab {
        Some(tab) if tab.trim() != command.trim() => format!("{command} · {tab}"),
        _ => command,
    }
}

/// A terminal call's card: a shell card with the call's own verbs
/// ([`terminal_call`]), the command (and tab) as its header and the run's
/// output as its body.
pub fn terminal_event(
    id: impl Into<String>,
    verbs: Verbs,
    target: String,
    status: ToolStatus,
    output_lines: Vec<String>,
    exit_code: Option<i32>,
    duration_ms: Option<u64>,
) -> ToolEvent {
    ToolEvent::new(id, ToolKind::Shell, target, status)
        .verbs(verbs)
        .body(ToolBody::Shell { output_lines, exit_code, live: false })
        .duration(duration_ms)
}

/// `text` as display lines.
pub fn split_lines(text: &str) -> Vec<String> {
    text.lines().map(str::to_owned).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_table_reads_every_kind_in_both_tenses_and_denied() {
        let shell = Verbs::of(&ToolKind::Shell);
        assert_eq!(shell.verb(ToolStatus::Running), "Run");
        assert_eq!(shell.verb(ToolStatus::Error), "Ran");
        assert_eq!(shell.verb(ToolStatus::Cancelled), "Denied");
        assert_eq!(Verbs::of(&ToolKind::Write).verb(ToolStatus::Success), "Wrote");
        assert_eq!(Verbs::TERMINAL.verb(ToolStatus::Pending), TERMINAL_RUNNING_VERB);
        assert_eq!(Verbs::fixed("Loaded skill").verb(ToolStatus::Success), "Loaded skill");
        assert_eq!(Verbs::retense(&ToolKind::Shell, "Run", ToolStatus::Success), "Ran");
        assert_eq!(Verbs::retense(&ToolKind::Read, "Read", ToolStatus::Cancelled), "Denied");
        assert_eq!(Verbs::retense(&ToolKind::Shell, TERMINAL_RUNNING_VERB, ToolStatus::Error), TERMINAL_RAN_VERB);
        assert_eq!(Verbs::retense(&ToolKind::Read, "Loaded skill", ToolStatus::Success), "Loaded skill");
    }

    #[test]
    fn a_terminal_call_that_runs_nothing_says_what_it_did() {
        let said = |tool: &str, args: Value| {
            let (verbs, target) = terminal_call(tool, &args);
            (verbs.past.to_owned(), target)
        };
        assert_eq!(said("terminal_run", serde_json::json!({"command": "npm init"})), (TERMINAL_RAN_VERB.into(), "npm init".into()));
        assert_eq!(said("terminal_send", serde_json::json!({"tab": "t2", "text": "0.1.0\n"})), ("Typed in the terminal".into(), "0.1.0".into()));
        assert_eq!(said("terminal_send", serde_json::json!({"tab": "t2", "keys": ["ctrl-c", "enter"]})), ("Typed in the terminal".into(), "ctrl-c enter".into()));
        assert_eq!(said("terminal_screen", serde_json::json!({"tab": "t2"})), ("Read the terminal".into(), String::new()));
        assert!(Verbs::is_terminal_other("Typing in the terminal") && !Verbs::is_terminal_other(TERMINAL_RAN_VERB));
        assert_eq!(Verbs::retense(&ToolKind::Shell, "Typing in the terminal", ToolStatus::Success), "Typed in the terminal");
        for tool in ["terminal_list", "terminal_open", "terminal_read", "terminal_close", "terminal_stop"] {
            assert!(is_terminal_tool(tool) && Verbs::is_terminal_other(terminal_call(tool, &Value::Null).0.past), "{tool}");
        }
    }

    /// F-197: the person's no to Baaz's own card reads as any other denial;
    /// another failure keeps its words.
    #[test]
    fn a_call_the_person_said_no_to_reads_denied() {
        let card = |said: &str| {
            let body = ToolBody::Mcp { params: Vec::new(), result_json: said.to_owned() };
            ToolEvent::new("t", ToolKind::Shell, "git push --force", ToolStatus::Error).verbs(Verbs::TERMINAL).body(body).block()
        };
        match card(&format!("tool failed: {PERSON_SAID_NO}nothing was typed.")) {
            Block::ToolCall { verb, status, body, .. } => assert_eq!((verb.as_str(), status, body), ("Denied", ToolStatus::Cancelled, ToolBody::None)),
            other => panic!("{other:?}"),
        }
        // F-206: a denial read back from a provider's history, with the
        // person's words and without.
        match card(&format!("{PERSON_DENIED} They said: No force pushes")) {
            Block::ToolCall { verb, status, body: ToolBody::Shell { output_lines, .. }, .. } => {
                assert_eq!((verb.as_str(), status, output_lines), ("Denied", ToolStatus::Cancelled, vec!["They said: No force pushes".to_owned()]));
            }
            other => panic!("{other:?}"),
        }
        assert!(matches!(card(PERSON_DENIED), Block::ToolCall { status: ToolStatus::Cancelled, body: ToolBody::None, .. }));
        assert!(matches!(card("no such tab"), Block::ToolCall { status: ToolStatus::Error, body: ToolBody::Mcp { .. }, .. }));
    }

    #[test]
    fn a_terminal_answer_parses_or_is_not_one() {
        let answer = TerminalAnswer::parse(r#"{"tab":"t1","exit_code":2,"duration_ms":40,"output":"a\nb"}"#).unwrap();
        assert_eq!(answer.output_lines, Some(vec!["a".into(), "b".into()]));
        assert_eq!((answer.exit_code, answer.tab.as_deref(), answer.duration_ms), (Some(2), Some("t1"), Some(40)));
        assert!(TerminalAnswer::parse("plain words").is_none());
        assert_eq!(terminal_target("ls".into(), Some("t1")), "ls · t1");
        assert_eq!(terminal_target("t1".into(), Some("t1")), "t1");
    }

    #[test]
    fn baaz_terminal_tools_are_one_list() {
        assert!(is_terminal_tool("terminal_run"));
        assert!(!is_terminal_tool("terminal_paint"));
    }
}
