//! Baaz's own tools on Muse are answered by the host from the one table, the way the Codex pump answers them at the
//! elicitation (2.2).
//!
//! Muse asks the client (`approval/request`) for an MCP tool its policy
//! does not settle: in Ask every tool without `readOnlyHint` asks; in Auto
//! the LLM judge decides and only an escalation reaches the client; Full
//! access asks nothing (probe). For a Baaz tool the host
//! answers by its class × the session's mode
//! ([`mcp_bridge::classes::answer_call`], which judges `tool_run` and
//! `tool_search` by the tool they run): an allow or a refusal is decided at
//! once with no card and no tap; only an ask reaches the person. In
//! Read-only nothing reaches them: a Baaz tool that reads runs, a plain
//! command runs in Muse's read-only sandbox (no writes, no network; probed
//! 3 Dec 2026), and every other request is refused with words. In Auto the host never overrules Muse's judge:
//! what it escalated, and any act that got this far, is the person's
//!.

use aui_protocol::PermissionMode;
use mcp_bridge::classes::{answer_call, baaz_tool_named, entry_for_call, ToolAnswer, ToolClass};

use crate::client::new_command_id;
use crate::client::schema::{ApprovalChoiceScope, ApprovalDecideParams, ApprovalDecision, ApprovalRequestParams};

/// The decision the host sends for `request` under `mode`, when it is the
/// host's to make: a Baaz tool whose class allows or refuses the call in
/// that mode, with a matching once-only choice on offer; in Read-only, any
/// request. `None` leaves the request to the person's card (an ask, a tool
/// that is not Baaz's, or no such choice offered).
pub(crate) fn host_decision(request: &ApprovalRequestParams, mode: PermissionMode) -> Option<ApprovalDecideParams> {
    let args = serde_json::from_str(&request.raw_args).unwrap_or(serde_json::Value::Null);
    if mode == PermissionMode::DenyUnmatched {
        let own = baaz_tool_named(&request.tool_name).and_then(|tool| answer_call(tool, &args, mode));
        let runs = match own {
            Some(answer) => answer == ToolAnswer::Allow,
            None => sandboxed_command(request, &args),
        };
        let words = match request.tool_name.as_str() {
            "bash" => "This session is Read-only: a command runs only inside its sandbox, with no writes and no network.".to_owned(),
            "network" => "This session is Read-only: Muse's own fetch is off. Open the address with Baaz's browser_navigate.".to_owned(),
            tool => format!("This session is Read-only: {tool} may not run."),
        };
        return decided(request, runs, words);
    }
    let tool = baaz_tool_named(&request.tool_name)?;
    let answer = answer_call(tool, &args, mode)?;
    let judged = request.judge_escalated || entry_for_call(tool, &args).is_some_and(|entry| entry.class == ToolClass::Act);
    if mode == PermissionMode::OnRequest && answer == ToolAnswer::Allow && judged {
        return None;
    }
    match answer {
        ToolAnswer::Ask => None,
        ToolAnswer::Allow => decided(request, true, String::new()),
        ToolAnswer::Refuse => decided(
            request,
            false,
            format!("Baaz refused {tool} here: in this mode it may not run. Tools that only read run through tool_search; others through tool_run, which follows the session's mode."),
        ),
    }
}

/// Whether `request` is a shell command that stays in the session's sandbox:
/// none that asks to leave it (`sandbox_permissions`), to reach a socket
/// outside it, or anything else this does not know.
fn sandboxed_command(request: &ApprovalRequestParams, args: &serde_json::Value) -> bool {
    const PLAIN: [&str; 6] = ["command", "description", "yield_time_ms", "max_output_tokens", "timeout_ms", "workdir"];
    request.tool_name == "bash" && !request.protected_write && args.as_object().is_some_and(|args| args.keys().all(|key| PLAIN.contains(&key.as_str())))
}

/// The once-only yes or no to `request`; the no carries `words` where Muse
/// takes any. `None` when no such choice is on offer.
fn decided(request: &ApprovalRequestParams, yes: bool, words: String) -> Option<ApprovalDecideParams> {
    let wanted: &[ApprovalDecision] = if yes { &[ApprovalDecision::Approved] } else { &[ApprovalDecision::Denied, ApprovalDecision::Abort] };
    let choice = request.available_choices.iter().find(|choice| choice.scope == ApprovalChoiceScope::Once && wanted.contains(&choice.decision))?;
    Some(ApprovalDecideParams {
        approval_id: request.approval_id.clone(),
        choice_id: choice.choice_id.clone(),
        command_id: new_command_id(),
        feedback: (!yes && choice.accepts_feedback.unwrap_or(false)).then_some(words),
        requirement_id: request.current_requirement_id.clone(),
        session_id: request.session_id.clone(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The choices Muse 1.4.25 offers on an MCP tool (probe frames).
    fn request(tool: &str, raw_args: serde_json::Value) -> ApprovalRequestParams {
        serde_json::from_value(json!({
            "approvalId": "a-1", "sessionId": "s-1", "itemId": "i-1", "taskId": "t-1", "turnId": "u-1",
            "toolCallId": "c-1", "toolName": tool, "rawArgs": raw_args.to_string(), "judgeEscalated": false,
            "protectedWrite": false, "viewCursor": "v", "subject": {"kind": "toolAction"},
            "sourceRange": {"stream": {"kind": "session", "id": "s-1"}, "first": {"id": "r", "sequence": 1}, "last": {"id": "r", "sequence": 1}},
            "currentRequirementId": {"approvalId": "a-1", "sourceIndex": 0},
            "availableChoices": [
                {"choiceId": "allow_once", "label": "Allow once", "decision": "approved", "scope": "once"},
                {"choiceId": "allow_session", "label": "Allow for this session", "decision": "approvedForSession", "scope": "session"},
                {"choiceId": "allow_local_mcp_tool", "label": "Always allow this MCP tool", "decision": "approvedPolicyAmendment", "scope": "localPersistent"},
                {"choiceId": "abort", "label": "Reject", "decision": "abort", "scope": "once", "acceptsFeedback": true}
            ]
        }))
        .expect("an approval/request")
    }

    fn choice(tool: &str, args: serde_json::Value, mode: PermissionMode) -> Option<String> {
        host_decision(&request(tool, args), mode).map(|decided| decided.choice_id)
    }

    /// Muse's "this session" and "always" free a tool whatever it is
    /// called with, so the card of one of Baaz's that acts offers neither.
    #[test]
    fn a_card_for_a_baaz_tool_that_acts_offers_no_standing_yes() {
        let labels = |tool: &str, args: serde_json::Value| {
            crate::fold::approval_choices(&request(tool, args)).into_iter().map(|choice| choice.label).collect::<Vec<_>>()
        };
        for (tool, args) in [
            ("mcp__baaz__terminal_run", json!({"command": "ls"})),
            ("mcp__baaz__tool_run", json!({"call": "terminal_send", "arguments": {"text": "x"}})),
            ("mcp__baaz__tool_run", json!({})),
            ("mcp__baaz__memory_save", json!({})),
        ] {
            assert_eq!(labels(tool, args), ["Once", "Deny"], "{tool}");
        }
        for tool in ["mcp__other__terminal_run", "mcp__baaz__session_read"] {
            assert_eq!(labels(tool, json!({})), ["Once", "This session", "Always here", "Deny"], "{tool}");
        }
    }

    /// docs/90 2.4 (a): the host answers a Baaz tool by class × mode.
    #[test]
    fn the_host_answers_baaz_tools_by_class_and_mode() {
        use PermissionMode::*;
        let allow = Some("allow_once".to_owned());
        let abort = Some("abort".to_owned());
        // Ask: a read through tool_search and a report run with no card; an
        // act asks; a consent tool runs (Baaz's own card asks).
        assert_eq!(choice("mcp__baaz__tool_search", json!({"query": "report"}), PromptUnmatched), allow);
        assert_eq!(choice("mcp__baaz__tool_search", json!({"call": "report", "arguments": {}}), PromptUnmatched), allow);
        assert_eq!(choice("mcp__baaz__session_read", json!({}), PromptUnmatched), allow);
        assert_eq!(choice("mcp__baaz__tool_run", json!({"call": "terminal_run"}), PromptUnmatched), None, "an act asks the person");
        assert_eq!(choice("mcp__baaz__memory_save", json!({"title": "x"}), PromptUnmatched), None);
        assert_eq!(choice("mcp__baaz__tool_run", json!({"call": "browser_upload"}), PromptUnmatched), allow);
        // An act through tool_search is refused, with words for the model.
        let refused = host_decision(&request("mcp__baaz__tool_search", json!({"call": "terminal_send"})), PromptUnmatched).expect("refused");
        assert_eq!(refused.choice_id, "abort");
        assert!(refused.feedback.as_deref().is_some_and(|words| words.contains("tool_run")));
        assert_eq!(choice("mcp__baaz__tool_search", json!({"call": "terminal_send"}), OnRequest), abort);
        // Auto: an act here was escalated by Muse's judge, so the person
        // sees it; a read runs unless the judge escalated that too.
        assert_eq!(choice("mcp__baaz__tool_run", json!({"call": "terminal_run"}), OnRequest), None, "never approved for the person");
        assert_eq!(choice("mcp__baaz__memory_save", json!({}), OnRequest), None);
        assert_eq!(choice("mcp__baaz__session_read", json!({}), OnRequest), allow);
        for tool in ["mcp__baaz__session_read", "mcp__baaz__browser_upload"] {
            let mut escalated = request(tool, json!({}));
            escalated.judge_escalated = true;
            assert!(host_decision(&escalated, OnRequest).is_none(), "{tool}: escalated");
        }
        // Full access: an act runs.
        assert_eq!(choice("mcp__baaz__memory_save", json!({}), AllowAll), allow);
        // Another server's tool is the person's.
        assert_eq!(choice("mcp__other__report", json!({}), PromptUnmatched), None);
        assert_eq!(choice("bash", json!({"command": "ls"}), PromptUnmatched), None);
        // The decision echoes the request's stage guard.
        let decided = host_decision(&request("mcp__baaz__report", json!({})), PromptUnmatched).expect("allowed");
        assert_eq!((decided.approval_id.as_str(), decided.session_id.as_str(), decided.requirement_id.source_index), ("a-1", "s-1", 0));
    }

    /// Muse reaches the desktop tools through tool_search and tool_run and
    /// the host judges them by the tool they run: a read runs, an act asks
    /// the person with no standing yes, an act through tool_search is
    /// refused, and a Read-only session only reads.
    #[test]
    fn muse_reaches_the_desktop_tools_judged_by_the_tool_they_run() {
        use PermissionMode::*;
        let allow = Some("allow_once".to_owned());
        let abort = Some("abort".to_owned());
        let read = json!({"call": "desktop_read", "arguments": {"app": "sh.baaz.fixture"}});
        let act = json!({"call": "desktop_act", "arguments": {"app": "sh.baaz.fixture", "steps": []}});
        assert_eq!(choice("mcp__baaz__tool_search", json!({"query": "desktop"}), PromptUnmatched), allow);
        assert_eq!(choice("mcp__baaz__tool_search", read.clone(), PromptUnmatched), allow);
        assert_eq!(choice("mcp__baaz__tool_run", act.clone(), PromptUnmatched), None, "an act asks the person");
        assert_eq!(choice("mcp__baaz__tool_search", act.clone(), PromptUnmatched), abort);
        let labels: Vec<_> = crate::fold::approval_choices(&request("mcp__baaz__tool_run", act.clone())).into_iter().map(|choice| choice.label).collect();
        assert_eq!(labels, ["Once", "Deny"]);
        assert_eq!(choice("mcp__baaz__tool_search", read, DenyUnmatched), allow);
        assert_eq!(choice("mcp__baaz__tool_run", act, DenyUnmatched), abort);
    }

    /// A Muse reviewer opens the app, reads the diff and reports, and
    /// nothing it asks for reaches the person.
    #[test]
    fn read_only_reads_reports_and_runs_only_inside_its_sandbox() {
        let said = |tool: &str, args: serde_json::Value| choice(tool, args, PermissionMode::DenyUnmatched).expect("always answered");
        for (tool, args) in [
            ("mcp__baaz__tool_search", json!({"query": "report"})),
            ("mcp__baaz__tool_search", json!({"call": "report", "arguments": {"result": "x"}})),
            ("mcp__baaz__tool_run", json!({"call": "report", "arguments": {"result": "x"}})),
            ("mcp__baaz__browser_navigate", json!({"url": "http://127.0.0.1:5173/"})),
            ("bash", json!({"command": "git diff", "description": "Read the diff"})),
        ] {
            assert_eq!(said(tool, args), "allow_once", "{tool}");
        }
        for (tool, args) in [
            ("mcp__baaz__terminal_run", json!({"command": "rm x"})),
            ("mcp__baaz__tool_run", json!({"call": "terminal_send"})),
            ("mcp__baaz__memory_save", json!({})),
            ("mcp__other__report", json!({})),
            ("network", json!({"url": "https://example.com"})),
            ("bash", json!({"command": "ls", "sandbox_permissions": "require_escalated"})),
            ("bash", json!({"command": "ls", "unix_socket_paths": ["/var/run/docker.sock"]})),
            ("bash", json!("ls")),
            ("monitor", json!({"command": "ls"})),
        ] {
            assert_eq!(said(tool, args), "abort", "{tool}");
        }
        let mut protected = request("bash", json!({"command": "ls"}));
        protected.protected_write = true;
        let no = host_decision(&protected, PermissionMode::DenyUnmatched).expect("refused");
        assert!(no.feedback.is_some_and(|words| words.contains("Read-only")));
    }
}
