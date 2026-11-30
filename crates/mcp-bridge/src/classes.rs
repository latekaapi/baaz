//! One classification for every Baaz tool (docs/90 2.1, rule 33).
//!
//! Each bridge tool is a `read`, an `act` or a `consent`, with two marks:
//! `network` (a read that reaches a URL the agent names, D36) and
//! `destructive` (an act that may not be undone). Everything a provider is
//! told about Baaz's own tools is derived from [`TOOL_TABLE`]: the MCP
//! annotations `tools/list` advertises ([`ToolEntry::annotations`]), and
//! the answer each session mode gives a call ([`ToolEntry::answer`]) —
//! Claude Code's allow and deny rules, the Codex pump's answer at the
//! elicitation, the Muse/ACP host's answer. A tool the table does not name
//! has no class, and a ratchet test fails on it.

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

/// Every tool the bridge registers, by family in contract order. Named,
/// never defaulted: a new tool has no class until it is listed here.
pub const TOOL_TABLE: [ToolEntry; 46] = [
    // The terminal.
    read("terminal_list"),
    act("terminal_open"),
    destructive_act("terminal_run"),
    read("terminal_read"),
    read("terminal_screen"),
    destructive_act("terminal_send"),
    destructive_act("terminal_close"),
    // The browser. `browser_tabs` opens a URL too (`op: open`), so it is
    // marked like `browser_navigate`.
    network_read("browser_tabs"),
    network_read("browser_navigate"),
    read("browser_snapshot"),
    destructive_act("browser_act"),
    read("browser_read"),
    read("browser_screenshot"),
    read("browser_wait"),
    destructive_act("browser_run"),
    network_read("browser_fetch"),
    read("browser_console"),
    read("browser_network"),
    read("browser_errors"),
    act("browser_emulate"),
    // "Always asks the person first" / "Stop and ask the person".
    consent("browser_upload", true),
    consent("browser_ask", false),
    // Past sessions, memory notes, code search. A save replaces the note
    // of the same title.
    read("session_search"),
    read("session_read"),
    destructive_act("memory_save"),
    destructive_act("memory_edit"),
    read("code_find"),
    // The right pane and Changes. A revert is confirmed on Baaz's own card.
    read("pane_show"),
    read("changes_read"),
    consent("changes_revert", true),
    act("changes_comment"),
    destructive_act("changes_commit"),
    read("pr_status"),
    // Orchestration.
    read("agents_available"),
    act("delegate"),
    read("task_status"),
    act("task_send"),
    destructive_act("task_stop"),
    read("task_wait"),
    destructive_act("task_land"),
    act("session_send"),
    act("session_watch"),
    act("session_new"),
    read("report"),
    read("escalate"),
    // The bridge's own diagnostic.
    read("ping"),
];

/// The row for `name`, spelled bare or with a host's prefix
/// ([`crate::bare_tool_name`]). `None` for a tool Baaz does not serve.
pub fn entry(name: &str) -> Option<&'static ToolEntry> {
    let bare = crate::bare_tool_name(name);
    TOOL_TABLE.iter().find(|entry| entry.name == bare)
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
