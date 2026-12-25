//! One classification for every Baaz tool.
//!
//! Each bridge tool is a `read`, an `act` or a `consent`, with two marks:
//! `network` (a read that reaches a URL the agent names, D36) and
//! `destructive` (an act that may not be undone). Everything a provider is
//! told about Baaz's own tools is derived from [`crate::classes::TOOL_TABLE`]: the MCP
//! annotations `tools/list` advertises ([`crate::classes::ToolEntry::annotations`]), and
//! the answer each session mode gives a call ([`crate::classes::ToolEntry::answer`]) —
//! Claude Code's allow and deny rules, the Codex pump's answer at the
//! elicitation, the Muse/ACP host's answer — and the app's tool socket
//! refuses, by the same answer, what the calling session's mode refuses.
//! A tool the table does not name has no class, and a ratchet test fails
//! on it.

use aui_protocol::PermissionMode;
use serde_json::{Value, json};

/// What a Baaz tool does, as far as asking the person goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolClass {
    /// Only looks: search, read, list, status, snapshot, screenshot. A
    /// worker's own `report` and `escalate` count here too: they change
    /// nothing but the caller's own task, and a Read-only reviewer must be
    /// able to finish.
    Read,
    /// Changes something: the terminal, browser actions, memory notes, the
    /// pane's Changes actions, delegating and steering other sessions.
    /// Follows the session's mode.
    Act,
    /// Changes something Baaz already guards with its own card (a revert,
    /// an upload, a hand-over to the person): the provider never asks on
    /// top of it, except that Read-only refuses it.
    Consent,
}

/// How a session's mode answers one call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolAnswer {
    /// Runs with no card.
    Allow,
    /// The person decides on a card.
    Ask,
    /// Refused without asking.
    Refuse,
}

/// One row of [`TOOL_TABLE`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ToolEntry {
    /// The bare tool name the bridge registers.
    pub name: &'static str,
    /// Its class.
    pub class: ToolClass,
    /// A read that reaches a URL the agent names (D36): the way a
    /// prompt-injected page would send data out, so it asks in Ask, like
    /// Claude's own WebFetch. Free in Auto, Full access and Read-only (a
    /// Read-only reviewer must still open the app it reviews).
    pub network: bool,
    /// An act or consent that may not be undone (MCP `destructiveHint`).
    pub destructive: bool,
}

const fn read(name: &'static str) -> ToolEntry {
    ToolEntry { name, class: ToolClass::Read, network: false, destructive: false }
}

const fn network_read(name: &'static str) -> ToolEntry {
    ToolEntry { name, class: ToolClass::Read, network: true, destructive: false }
}

const fn act(name: &'static str) -> ToolEntry {
    ToolEntry { name, class: ToolClass::Act, network: false, destructive: false }
}

const fn destructive_act(name: &'static str) -> ToolEntry {
    ToolEntry { name, class: ToolClass::Act, network: false, destructive: true }
}

const fn consent(name: &'static str, destructive: bool) -> ToolEntry {
    ToolEntry { name, class: ToolClass::Consent, network: false, destructive }
}

// A family's public name array may have a historical order of its own.
macro_rules! ordered_names {
    ($default:expr) => { $default };
    ($default:expr, $order:expr) => { $order };
}

macro_rules! tool_catalog {
    ($( $family:ident, $list:ident [$size:literal] $(in $order:tt)? {
        $( $id:ident = $class:ident($name:literal $(, $destructive:literal)?) ),+ $(,)?
    } )+) => {
        /// Bare tool names and the socket families that serve them.
        pub mod names {
            $(
                $(pub const $id: &str = $name;)+
                pub const $list: [&str; $size] = ordered_names!([$($id),+] $(, $order)?);
            )+

            #[derive(Clone, Copy, Debug, PartialEq, Eq)]
            pub enum ToolFamily { $($family),+ }

            impl ToolFamily {
                /// Socket requests carry bare names. Adapters handle host prefixes.
                pub fn of(tool: &str) -> Option<Self> {
                    match tool {
                        $($($id)|+ => Some(Self::$family),)+
                        _ => None,
                    }
                }
            }
        }

        /// Every socket tool in permission-table order.
        pub const TOOL_TABLE: [ToolEntry; 65] = [
            $($($class(names::$id $(, $destructive)?),)+)+
        ];
    };
}

tool_catalog! {
    Terminal, TOOL_NAMES [8] {
        TERMINAL_LIST = read("terminal_list"),
        TERMINAL_OPEN = act("terminal_open"),
        TERMINAL_RUN = destructive_act("terminal_run"),
        TERMINAL_READ = read("terminal_read"),
        TERMINAL_SCREEN = read("terminal_screen"),
        TERMINAL_SEND = destructive_act("terminal_send"),
        TERMINAL_CLOSE = destructive_act("terminal_close"),
        TERMINAL_STOP = destructive_act("terminal_stop"),
    }
    Browser, BROWSER_TOOL_NAMES [16] {
        // Opening a tab reaches a URL, just like navigating.
        BROWSER_TABS = network_read("browser_tabs"),
        BROWSER_NAVIGATE = network_read("browser_navigate"),
        BROWSER_SNAPSHOT = read("browser_snapshot"),
        BROWSER_ACT = destructive_act("browser_act"),
        BROWSER_READ = read("browser_read"),
        BROWSER_SCREENSHOT = read("browser_screenshot"),
        BROWSER_WAIT = read("browser_wait"),
        BROWSER_RUN = destructive_act("browser_run"),
        BROWSER_FETCH = network_read("browser_fetch"),
        BROWSER_CONSOLE = read("browser_console"),
        BROWSER_NETWORK = read("browser_network"),
        BROWSER_ERRORS = read("browser_errors"),
        // It changes how the page is drawn, or its network, for the tab the
        // agent works in, and nothing on the site.
        BROWSER_EMULATE = read("browser_emulate"),
        // Its script is Baaz's own and changes nothing.
        BROWSER_MEASURE = read("browser_measure"),
        BROWSER_UPLOAD = consent("browser_upload", true),
        BROWSER_ASK = consent("browser_ask", false),
    }
    // The public name array lists code_find before memory_read; permission rules list them in the opposite order.
    Memory, MEMORY_TOOL_NAMES [6] in [
        SESSION_SEARCH, SESSION_READ, MEMORY_SAVE, MEMORY_EDIT, CODE_FIND, MEMORY_READ,
    ] {
        SESSION_SEARCH = read("session_search"),
        SESSION_READ = read("session_read"),
        // A save replaces a note with the same title.
        MEMORY_SAVE = destructive_act("memory_save"),
        MEMORY_EDIT = destructive_act("memory_edit"),
        MEMORY_READ = read("memory_read"),
        CODE_FIND = read("code_find"),
    }
    Pane, PANE_TOOL_NAMES [7] {
        PANE_SHOW = read("pane_show"),
        CHANGES_READ = read("changes_read"),
        CHANGES_REVERT = consent("changes_revert", true),
        CHANGES_COMMENT = act("changes_comment"),
        CHANGES_COMMIT = destructive_act("changes_commit"),
        PR_STATUS = read("pr_status"),
        // The person chooses what is added on the install sheet.
        SKILLS_ADD = consent("skills_add", false),
    }
    Orchestra, ORCHESTRA_TOOL_NAMES [16] {
        AGENTS_AVAILABLE = read("agents_available"),
        DELEGATE = act("delegate"),
        TASK_STATUS = read("task_status"),
        TASK_SEND = act("task_send"),
        TASK_STOP = destructive_act("task_stop"),
        TASK_WAIT = read("task_wait"),
        TASK_LAND = destructive_act("task_land"),
        // Closes the row and archives the worktree; the branch stays and
        // uncommitted files go to a ref, so nothing is lost.
        TASK_MERGED = act("task_merged"),
        // Baaz runs the project's agreed preview and captures its screens.
        SCREENS_WALK = act("screens_walk"),
        SCREENS_OPEN = read("screens_open"),
        SESSION_LIST = read("session_list"),
        SESSION_SEND = act("session_send"),
        SESSION_WATCH = act("session_watch"),
        SESSION_NEW = act("session_new"),
        REPORT = read("report"),
        ESCALATE = read("escalate"),
    }
    OwnSession, OWN_SESSION_TOOL_NAMES [4] {
        SESSION_RENAME = act("session_rename"),
        SESSION_COMPACT = act("session_compact"),
        // Archive has Undo. Continuing in another provider has its own confirmation.
        SESSION_ARCHIVE = act("session_archive"),
        SESSION_CONTINUE_IN = consent("session_continue_in", false),
    }
    // Other apps' windows. Launching and acting may not be undone; reading,
    // screenshots, waiting and letting go only look (or give back).
    Desktop, DESKTOP_TOOL_NAMES [8] {
        DESKTOP_APPS = read("desktop_apps"),
        DESKTOP_WINDOWS = read("desktop_windows"),
        DESKTOP_LAUNCH = destructive_act("desktop_launch"),
        DESKTOP_READ = read("desktop_read"),
        DESKTOP_ACT = destructive_act("desktop_act"),
        DESKTOP_SCREENSHOT = read("desktop_screenshot"),
        DESKTOP_WAIT = read("desktop_wait"),
        DESKTOP_RELEASE = read("desktop_release"),
    }
}

/// The row for `name`, spelled bare or with a host's prefix
/// ([`crate::bare_tool_name`]). `None` for a tool Baaz does not serve.
pub fn entry(name: &str) -> Option<&'static ToolEntry> {
    let bare = crate::bare_tool_name(name);
    TOOL_TABLE.iter().find(|entry| entry.name == bare)
}

/// The two tools a tool-search bridge lists beside the always-on ones, classed like the rest (docs/90 2.4): `tool_search` is a
/// read — it finds tools and runs a read by name, so a Read-only session
/// (Muse's `denyUnmatched` refuses every tool without `readOnlyHint`) can
/// still reach `report`, `session_read` and the other reads — and
/// `tool_run` runs any tool, so it is an act that may destroy.
pub const META_TABLE: [ToolEntry; 2] = [read(crate::TOOL_SEARCH), destructive_act(crate::TOOL_RUN)];

/// The row a host judges a call by: for `tool_search` / `tool_run` with a
/// `call`, the row of the tool it runs (`tool_search` runs reads only, so
/// a call of anything else through it is refused); otherwise the tool's own
/// row ([`entry`], or [`META_TABLE`]'s for a bare search). `args` is the
/// call's arguments object.
pub fn entry_for_call(name: &str, args: &serde_json::Value) -> Option<&'static ToolEntry> {
    let bare = crate::bare_tool_name(name);
    let meta = META_TABLE.iter().find(|entry| entry.name == bare);
    match (meta, args.get("call").and_then(serde_json::Value::as_str)) {
        (Some(_), Some(target)) => entry(target),
        (Some(meta), None) => Some(meta),
        (None, _) => entry(bare),
    }
}

/// How `mode` answers one call as a host sees it ([`entry_for_call`]):
/// `None` for a tool Baaz does not serve, or a run of an unknown tool.
/// A `tool_search` call of a tool that is not a read is refused (the bridge
/// refuses it too: it goes through `tool_run`).
pub fn answer_call(name: &str, args: &serde_json::Value, mode: PermissionMode) -> Option<ToolAnswer> {
    let target = entry_for_call(name, args)?;
    let through_search = crate::bare_tool_name(name) == crate::TOOL_SEARCH && args.get("call").is_some();
    if through_search && target.class != ToolClass::Read {
        return Some(ToolAnswer::Refuse);
    }
    Some(target.answer(mode))
}

/// The Baaz tool a host's tool name or title names, bare — only when it
/// carries Baaz's server name (`mcp__baaz__x`, `mcp__baaz.x`, `baaz__x`,
/// `baaz.x`, `baaz/x`, or Gemini's `x (baaz MCP Server)`) and the table (or
/// [`META_TABLE`]) has the tool. A bare `report` could be any agent's own
/// tool, so it is never taken for Baaz's.
pub fn baaz_tool_named(text: &str) -> Option<&'static str> {
    let text = text.trim();
    let bare = if let Some(rest) = text.strip_prefix("baaz/") {
        rest
    } else if let Some(rest) = text.strip_suffix(" (baaz MCP Server)") {
        rest.trim()
    } else {
        let bare = crate::bare_tool_name(text);
        if bare == text {
            return None;
        }
        bare
    };
    TOOL_TABLE.iter().chain(META_TABLE.iter()).find(|entry| entry.name == bare).map(|entry| entry.name)
}

/// How `mode` answers a call of `name`; `None` for a tool Baaz does not
/// serve (the caller keeps its own rule for those).
pub fn answer(name: &str, mode: PermissionMode) -> Option<ToolAnswer> {
    entry(name).map(|entry| entry.answer(mode))
}

/// The tools `mode` answers with `wanted`, in table order.
pub fn names_answering(mode: PermissionMode, wanted: ToolAnswer) -> impl Iterator<Item = &'static str> {
    TOOL_TABLE.iter().filter(move |entry| entry.answer(mode) == wanted).map(|entry| entry.name)
}

impl ToolEntry {
    /// How `mode` answers a call (D3, D36):
    ///
    /// | class | Full access | Auto | Ask | Read-only |
    /// |---|---|---|---|---|
    /// | read | allow | allow | allow | allow |
    /// | network read | allow | allow | ask | allow |
    /// | act | allow | allow | ask | refuse |
    /// | consent | allow | allow | allow | refuse |
    ///
    /// A consent tool is allowed because Baaz's own card asks the person;
    /// a provider card on top would ask twice.
    ///
    /// "Allow" here means the provider does not ask. In Auto Baaz still asks
    /// in two places of its own: the first `terminal_run` or typed
    /// `terminal_send` of a session, and every push to a remote until the
    /// person allows the session's (docs/90 11.8, 12.1) — the terminal is the
    /// person's own shell, outside every provider's sandbox and judge. On
    /// Muse an act its judge escalated stays the person's too.
    pub fn answer(&self, mode: PermissionMode) -> ToolAnswer {
        use PermissionMode::*;
        match (self.class, mode) {
            (ToolClass::Read, PromptUnmatched) if self.network => ToolAnswer::Ask,
            (ToolClass::Read, _) => ToolAnswer::Allow,
            (ToolClass::Act | ToolClass::Consent, DenyUnmatched) => ToolAnswer::Refuse,
            (ToolClass::Act, PromptUnmatched) => ToolAnswer::Ask,
            (ToolClass::Act | ToolClass::Consent, _) => ToolAnswer::Allow,
        }
    }

    /// The MCP annotations `tools/list` advertises: `readOnlyHint` on a
    /// read (Codex runs one without an elicitation in every mode, Read-only
    /// included, and Muse allows it by policy, `allow:mcp_read_only_hint`),
    /// `destructiveHint` on every other tool, true or false.
    pub fn annotations(&self) -> Value {
        match self.class {
            ToolClass::Read => json!({"readOnlyHint": true}),
            ToolClass::Act | ToolClass::Consent => json!({"destructiveHint": self.destructive}),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// D36: a network read asks in Ask, like Claude's own WebFetch, and is
    /// free in Auto, Full access and Read-only; a plain read never asks;
    /// an act follows the mode; a consent tool never asks on top of Baaz's
    /// own card but is refused in Read-only.
    #[test]
    fn each_class_answers_each_mode() {
        use PermissionMode::*;
        let row = |name: &str| [AllowAll, OnRequest, PromptUnmatched, DenyUnmatched].map(|mode| answer(name, mode).unwrap());
        use ToolAnswer::{Allow as A, Ask as Q, Refuse as R};
        assert_eq!(row("browser_navigate"), [A, A, Q, A], "asks in Ask and not in Auto");
        assert_eq!(row("browser_fetch"), [A, A, Q, A]);
        assert_eq!(row("session_search"), [A, A, A, A]);
        assert_eq!(row("report"), [A, A, A, A], "a Read-only worker can finish");
        assert_eq!(row("terminal_run"), [A, A, Q, R]);
        assert_eq!(row("changes_revert"), [A, A, A, R]);
        assert_eq!(answer("mcp__baaz__browser_navigate", PromptUnmatched), Some(Q), "a prefixed name is the same tool");
        assert_eq!(answer("some_owner_tool", OnRequest), None, "not Baaz's");
    }

    /// docs/90 2.4: a host judges a tool-search call by the tool it runs —
    /// a search or a read through `tool_search` is a read in every mode
    /// (Read-only included), an act through `tool_run` follows the mode,
    /// and an act through `tool_search` is refused.
    /// Plan 101 F10: a reviewer in Read-only looks at a page at another
    /// size; everything that acts on it stays refused.
    #[test]
    fn browser_emulate_is_allowed_read_only() {
        let read_only = |tool| answer(tool, PermissionMode::DenyUnmatched);
        assert_eq!(read_only("browser_emulate"), Some(ToolAnswer::Allow));
        for act in ["browser_act", "browser_run", "browser_upload"] {
            assert_eq!(read_only(act), Some(ToolAnswer::Refuse), "{act}");
        }
    }

    #[test]
    fn a_tool_search_call_is_judged_by_the_tool_it_runs() {
        use serde_json::json;
        use PermissionMode::*;
        use ToolAnswer::{Allow as A, Ask as Q, Refuse as R};
        let row = |name: &str, args: serde_json::Value| [AllowAll, OnRequest, PromptUnmatched, DenyUnmatched].map(|mode| answer_call(name, &args, mode));
        assert_eq!(row("mcp__baaz__tool_search", json!({"query": "report"})), [Some(A); 4]);
        assert_eq!(row("mcp__baaz__tool_search", json!({"call": "report", "arguments": {}})), [Some(A); 4], "a Read-only worker can report");
        assert_eq!(row("tool_search", json!({"call": "terminal_send"})), [Some(R); 4], "an act never runs through tool_search");
        assert_eq!(row("mcp__baaz__tool_run", json!({"call": "terminal_send"})), [Some(A), Some(A), Some(Q), Some(R)]);
        assert_eq!(row("mcp__baaz__tool_run", json!({"call": "changes_revert"})), [Some(A), Some(A), Some(A), Some(R)], "consent: Baaz's own card asks");
        assert_eq!(row("mcp__baaz__tool_run", json!({})), [Some(A), Some(A), Some(Q), Some(R)], "no target: judged as tool_run");
        assert_eq!(row("mcp__baaz__tool_run", json!({"call": "teleport"})), [None; 4]);
        assert_eq!(row("mcp__baaz__session_read", json!({})), [Some(A); 4]);
        assert_eq!(row("Bash", json!({})), [None; 4]);
    }

    #[test]
    fn only_a_name_that_carries_baaz_is_baazs() {
        for (text, named) in [
            ("mcp__baaz__report", Some("report")),
            ("baaz/session_read", Some("session_read")),
            ("report (baaz MCP Server)", Some("report")),
            ("mcp__baaz__tool_run", Some("tool_run")),
            ("report", None),
            ("mcp__other__report", None),
            ("mcp__baaz__teleport", None),
        ] {
            assert_eq!(baaz_tool_named(text), named, "{text}");
        }
    }

    #[test]
    fn the_table_names_each_tool_once() {
        let mut names: Vec<&str> = TOOL_TABLE.iter().map(|entry| entry.name).collect();
        names.sort_unstable();
        let before = names.len();
        names.dedup();
        assert_eq!(names.len(), before, "a tool is classed once");
        for entry in TOOL_TABLE {
            assert!(!entry.network || entry.class == ToolClass::Read, "{}: only a read is a network read", entry.name);
            assert!(!entry.destructive || entry.class != ToolClass::Read, "{}: a read destroys nothing", entry.name);
        }
    }
}
