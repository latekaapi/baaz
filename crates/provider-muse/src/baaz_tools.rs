//! Baaz's own tools on Muse are answered by the host from the one table
//! (docs/90 2.4, rule 33), the way the Codex pump answers them at the
//! elicitation (2.2).
//!
//! Muse asks the client (`approval/request`) for an MCP tool its policy
//! does not settle: in Ask every tool without `readOnlyHint` asks; in Auto
//! the LLM judge decides and only an escalation reaches the client; Full
//! access asks nothing; Read-only denies by policy before the client is
//! heard (probe, `docs/90-evidence/2.4/probe.md`). For a Baaz tool the host
//! answers by its class × the session's mode
//! ([`mcp_bridge::classes::answer_call`], which judges `tool_run` and
//! `tool_search` by the tool they run): an allow or a refusal is decided at
//! once with no card and no tap; only an ask reaches the person. Read-only
//! stays Muse's own answer. In Auto the host never overrules Muse's judge:
//! what it escalated, and any act that got this far, is the person's
//! (docs/90 12.1, A-01).

use aui_protocol::PermissionMode;
use mcp_bridge::classes::{answer_call, baaz_tool_named, entry_for_call, ToolAnswer, ToolClass};

use crate::client::new_command_id;
use crate::client::schema::{ApprovalChoiceScope, ApprovalDecideParams, ApprovalDecision, ApprovalRequestParams};

/// The decision the host sends for `request` under `mode`, when it is the
/// host's to make: a Baaz tool whose class allows or refuses the call in
/// that mode, with a matching once-only choice on offer. `None` leaves the
/// request to the person's card (an ask, a tool that is not Baaz's, a mode
/// Muse answers itself, or no such choice offered).
pub(crate) fn host_decision(request: &ApprovalRequestParams, mode: PermissionMode) -> Option<ApprovalDecideParams> {
    if mode == PermissionMode::DenyUnmatched {
        return None;
    }
    let tool = baaz_tool_named(&request.tool_name)?;
    let args = serde_json::from_str(&request.raw_args).unwrap_or(serde_json::Value::Null);
    let answer = answer_call(tool, &args, mode)?;
    let judged = request.judge_escalated || entry_for_call(tool, &args).is_some_and(|entry| entry.class == ToolClass::Act);
    if mode == PermissionMode::OnRequest && answer == ToolAnswer::Allow && judged {
        return None;
    }
    let once = |wanted: &[ApprovalDecision]| {
        request.available_choices.iter().find(|choice| choice.scope == ApprovalChoiceScope::Once && wanted.contains(&choice.decision))
    };
    let (choice, feedback) = match answer {
        ToolAnswer::Ask => return None,
        ToolAnswer::Allow => (once(&[ApprovalDecision::Approved])?, None),
        ToolAnswer::Refuse => {
            let choice = once(&[ApprovalDecision::Denied, ApprovalDecision::Abort])?;
            let words = format!("Baaz refused {tool} here: in this mode it may not run. Tools that only read run through tool_search; others through tool_run, which follows the session's mode.");
            (choice, choice.accepts_feedback.unwrap_or(false).then_some(words))
        }
    };
    Some(ApprovalDecideParams {
        approval_id: request.approval_id.clone(),
        choice_id: choice.choice_id.clone(),
        command_id: new_command_id(),
        feedback,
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

    /// F-235: Muse's "this session" and "always" free a tool whatever it is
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
        // Read-only is Muse's own answer; another server's tool is the person's.
        assert_eq!(choice("mcp__baaz__tool_run", json!({"call": "terminal_run"}), DenyUnmatched), None);
        assert_eq!(choice("mcp__other__report", json!({}), PromptUnmatched), None);
        assert_eq!(choice("bash", json!({"command": "ls"}), PromptUnmatched), None);
        // The decision echoes the request's stage guard.
        let decided = host_decision(&request("mcp__baaz__report", json!({})), PromptUnmatched).expect("allowed");
        assert_eq!((decided.approval_id.as_str(), decided.session_id.as_str(), decided.requirement_id.source_index), ("a-1", "s-1", 0));
    }
}
