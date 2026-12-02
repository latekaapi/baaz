//! Approval cards and their choices, with every field a fold does not
//! decide at its neutral default.

use aui_protocol::{
    ApprovalBadges, ApprovalBodyKind, ApprovalChoice, ApprovalDecision, ApprovalScope, ApprovalState,
    Block,
};

/// One answer a card offers: `id` rides `DecideApproval` back to the
/// adapter verbatim, so a fold offers only ids its wire can carry.
pub fn choice(id: impl Into<String>, label: &str, decision: ApprovalDecision, scope: ApprovalScope) -> ApprovalChoice {
    ApprovalChoice { id: id.into(), label: label.into(), decision, scope, rule_preview: None, accepts_feedback: false }
}

/// A call's arguments as (name, value) pairs: text as it is, anything else
/// as JSON, nulls left out.
pub fn call_params(input: &serde_json::Value) -> Vec<(String, String)> {
    let pairs = input.as_object().into_iter().flatten().filter_map(|(key, value)| {
        let shown = match value {
            serde_json::Value::Null => return None,
            serde_json::Value::String(text) => text.clone(),
            other => other.to_string(),
        };
        Some((key.clone(), shown))
    });
    pairs.collect()
}

/// An MCP tool's wire name (`mcp__server__tool`, or Codex's `server/tool`)
/// as its server and tool; any other name has no server.
pub fn mcp_name(tool: &str) -> (&str, &str) {
    tool.strip_prefix("mcp__").and_then(|rest| rest.split_once("__")).or_else(|| tool.split_once('/')).unwrap_or(("", tool))
}

/// What an MCP tool's approval card asks about: the tool on the first line,
/// then what it was called with, so a yes is never given to a bare name.
pub fn call_subject(server: &str, tool: &str, input: &serde_json::Value) -> String {
    const VALUE_CHARS: usize = 400;
    let mut subject = [server, tool].iter().filter(|part| !part.is_empty()).copied().collect::<Vec<_>>().join(" \u{b7} ");
    for (name, value) in call_params(input) {
        let cut: String = value.chars().take(VALUE_CHARS).collect();
        let more = if cut.len() < value.len() { "\u{2026}" } else { "" };
        subject.push_str(&format!("\n{name}: {cut}{more}"));
    }
    subject
}

/// A pending approval card scoped to this command, with no rule, stages,
/// badges or capabilities.
pub fn card(
    id: &str,
    tool: &str,
    command: impl Into<String>,
    reason: impl Into<String>,
    cwd: impl Into<String>,
    body_kind: ApprovalBodyKind,
    choices: Vec<ApprovalChoice>,
) -> Block {
    Block::Approval {
        id: id.to_owned(),
        tool: tool.to_owned(),
        command: command.into(),
        reason: reason.into(),
        cwd: cwd.into(),
        capabilities: Vec::new(),
        scope: ApprovalScope::ThisCommand,
        body_kind,
        state: ApprovalState::Pending,
        rule: None,
        choices,
        stages: Vec::new(),
        current_stage: None,
        badges: ApprovalBadges::default(),
        feedback: None,
        resolved_by: None,
        changes: Vec::new(),
    }
}

/// `card` with what it would change (none keeps it as it is).
pub fn with_changes(mut card: Block, shown: Vec<aui_protocol::Diff>) -> Block {
    if let Block::Approval { changes, .. } = &mut card {
        *changes = shown;
    }
    card
}

/// How a card nobody can answer any more settles: [`ApprovalState::Denied`]
/// when the person refused it, else cancelled with `reason` — the ask was
/// abandoned, never refused on the person's behalf.
pub fn abandoned(denied_by_person: bool, reason: &str) -> ApprovalState {
    if denied_by_person {
        ApprovalState::Denied
    } else {
        ApprovalState::Cancelled { reason: Some(reason.to_owned()) }
    }
}

#[cfg(test)]
mod subject_tests {
    #[test]
    fn a_tool_calls_card_says_what_it_was_called_with() {
        let input = serde_json::json!({"action": "type", "text": "agent-one", "count": 2, "none": null});
        assert_eq!(super::call_subject("baaz", "browser_act", &input), "baaz \u{b7} browser_act\naction: type\ntext: agent-one\ncount: 2");
        assert_eq!(super::call_subject("", "Ping", &serde_json::Value::Null), "Ping");
        assert!(super::call_subject("s", "t", &serde_json::json!({"a": "x".repeat(500)})).ends_with("x\u{2026}"));
    }
}
