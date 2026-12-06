use provider::note::{compose, NoteTools};

/// docs/88 C.5: every tool the note names is one the bridge serves (a
/// `name_*` family needs at least one tool with that prefix).
#[test]
fn every_tool_the_note_names_is_served_by_the_bridge() {
    use mcp_bridge::classes::TOOL_TABLE;

    let note = compose(NoteTools { bridge: true });
    let named: Vec<&str> = note
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '*'))
        .filter(|word| word.contains('_') && word.starts_with(|c: char| c.is_ascii_lowercase() || c == '_'))
        .collect();
    assert!(named.len() >= 5, "{named:?}");
    for name in named {
        // The note abbreviates the session commands that follow session_rename.
        let expanded;
        let wire_name = if name.starts_with('_') {
            expanded = format!("session{name}");
            expanded.as_str()
        } else {
            name
        };
        let served = match wire_name.strip_suffix('*') {
            Some(prefix) => TOOL_TABLE.iter().any(|tool| tool.name.starts_with(prefix)),
            None => TOOL_TABLE.iter().any(|tool| tool.name == wire_name),
        };
        assert!(served, "the note names {name} ({wire_name}), which the bridge does not serve");
    }
}
