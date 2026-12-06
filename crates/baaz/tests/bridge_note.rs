use provider::note::{compose, NoteTools};

/// docs/88 C.5: every tool the note names is one the bridge serves (a
/// `name_*` family needs at least one tool with that prefix). The
/// bridge is a binary no crate links, so its tool-definition sources
/// are read as text: each tool is a quoted name there.
#[test]
fn every_tool_the_note_names_is_served_by_the_bridge() {
    let sources = [
        include_str!("../../mcp-bridge/src/terminal.rs"),
        include_str!("../../mcp-bridge/src/browser.rs"),
        include_str!("../../mcp-bridge/src/memory.rs"),
        include_str!("../../mcp-bridge/src/pane.rs"),
        include_str!("../../mcp-bridge/src/orchestra.rs"),
        include_str!("../../mcp-bridge/src/own_session.rs"),
    ]
    .concat();
    let note = compose(NoteTools { bridge: true });
    let named: Vec<&str> = note
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '*'))
        .filter(|word| word.contains('_') && word.chars().next().is_some_and(|c| c.is_ascii_lowercase()))
        .collect();
    assert!(named.len() >= 5, "{named:?}");
    for name in named {
        let served = match name.strip_suffix('*') {
            Some(prefix) => sources.contains(&format!("\"{prefix}")),
            None => sources.contains(&format!("\"{name}\"")),
        };
        assert!(served, "the note names {name}, which the bridge does not serve");
    }
}
