use provider::note::{compose, NoteTools};

/// docs/88 C.5: every tool the note names is one the bridge serves (a
/// `name_*` family needs at least one tool with that prefix).
#[test]
fn every_tool_the_note_names_is_served_by_the_bridge() {
    use mcp_bridge::classes::TOOL_TABLE;

    let note = compose(NoteTools { bridge: true });
    let named: Vec<&str> = note
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '*'))
        .filter(|word| word.contains('_') && word.chars().next().is_some_and(|c| c.is_ascii_lowercase()))
        .collect();
    assert!(named.len() >= 5, "{named:?}");
    for name in named {
        let served = match name.strip_suffix('*') {
            Some(prefix) => TOOL_TABLE.iter().any(|tool| tool.name.starts_with(prefix)),
            None => TOOL_TABLE.iter().any(|tool| tool.name == name),
        };
        assert!(served, "the note names {name}, which the bridge does not serve");
    }
}
