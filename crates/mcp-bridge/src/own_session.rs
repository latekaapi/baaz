//! The session's own commands for its agent (docs/90 6.4, F-047, F-078):
//! rename, compact, archive and Continue in… — what the person does with
//! `/name`, `/compact`, `/archive` and `/continue` — as MCP tools forwarded
//! to the app's socket. They act on the caller's own session, or a session
//! it opened (`session_new`, `delegate`); who calls is the bridge's
//! session, never the agent's word.

use serde_json::{Value, json};

use crate::terminal::TerminalTarget;
use crate::ToolRegistry;

/// Steering for the model.
pub const INSTRUCTIONS: &str = "This session's own commands are tools: when the person asks to rename it, compact it, \
    archive it, or move it to another provider (\"switch this to Codex\", \"continue in Claude Code\"), call \
    session_rename, session_compact, session_archive or session_continue_in — Baaz's /name, /compact, /archive and \
    /continue. Never write your own summary in place of a compaction, and never start a fresh session or a worker \
    to change provider: session_continue_in asks the person to confirm Continue in….";

/// The tools, in contract order.
pub const OWN_SESSION_TOOL_NAMES: [&str; 4] = ["session_rename", "session_compact", "session_archive", "session_continue_in"];

/// One tool's advertisement: name, description, JSON Schema.
pub fn tool_defs() -> Vec<(String, String, Value)> {
    let def = |name: &str, description: &str, schema: Value| (name.to_owned(), description.to_owned(), schema);
    let session = json!({"type": "string", "description": "A session you opened (session_new, delegate); omit for this session."});
    vec![
        def(
            "session_rename",
            "Rename this session (Baaz's /name): \"rename this session to X\", \"call this chat X\". The sidebar shows the new name at once.",
            json!({"type": "object", "required": ["name"], "properties": {
                "name": {"type": "string", "description": "The new name, a few words."},
                "session": session.clone(),
            }}),
        ),
        def(
            "session_compact",
            "Compact this conversation (Baaz's /compact): the provider summarises it to free up context, and the session shows \
             \"Context compacted\". Use for \"compact this conversation\", \"free up context\". This session compacts when your \
             turn ends; end your turn after calling it.",
            json!({"type": "object", "properties": {
                "focus": {"type": "string", "description": "What the summary must keep (optional)."},
                "session": session.clone(),
            }}),
        ),
        def(
            "session_archive",
            "Archive this session (Baaz's /archive): it leaves the sidebar, stays on disk and comes back from Settings › Archived \
             (the person also gets Undo). Use for \"archive this session\", \"I'm done with this chat\". This session is archived \
             when your turn ends.",
            json!({"type": "object", "properties": {"session": session.clone()}}),
        ),
        def(
            "session_continue_in",
            "Move this conversation to another provider (Baaz's /continue, Continue in…): \"switch this session to Codex\", \
             \"continue this in Claude Code\". Opens the Continue in… confirm for the person; on Continue, a new session on that \
             provider picks up this one's context. Never open a fresh session or a worker for this.",
            json!({"type": "object", "required": ["provider"], "properties": {
                "provider": {"type": "string", "description": "claude-code, codex, muse, … (agents_available)."},
                "session": session,
            }}),
        ),
    ]
}

/// Register the tools, each forwarded over the terminal socket.
pub fn register_own_session_tools(registry: &mut ToolRegistry, target: &TerminalTarget) {
    for (name, description, schema) in tool_defs() {
        let target = target.clone();
        let tool = name.clone();
        registry
            .register(name, description, schema, move |args| {
                super::terminal::forward_call_with(&target.socket, &target.session, target.token.as_deref(), &tool, &args)
            })
            .expect("fresh registry takes the session's own tools");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// docs/90 6.4 (F-047, F-078): each tool is declared in order, names
    /// Baaz's command and the words a person says, and the hand-off says
    /// never to open a fresh session for it.
    #[test]
    fn the_tools_name_baazs_commands_and_the_persons_words() {
        let defs = tool_defs();
        let names: Vec<&str> = defs.iter().map(|(name, _, _)| name.as_str()).collect();
        assert_eq!(names, OWN_SESSION_TOOL_NAMES);
        for ((_, description, _), command) in defs.iter().zip(["/name", "/compact", "/archive", "/continue"]) {
            assert!(description.contains(command), "{description}");
        }
        assert!(defs[0].1.contains("rename this session to X"));
        assert!(defs[1].1.contains("compact this conversation"));
        assert!(defs[3].1.contains("switch this session to Codex") && defs[3].1.contains("Never open a fresh session"));
        assert_eq!(defs[3].2["required"], json!(["provider"]));
        for command in ["/name", "/compact", "/archive", "/continue"] {
            assert!(INSTRUCTIONS.contains(command), "{command}");
        }
    }
}
