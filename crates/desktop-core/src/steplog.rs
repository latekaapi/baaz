//! The replayable step log: each step an act ran, the element it landed
//! on named by its path of roles and titles from the window down (an index
//! means nothing once the window changes), and the image of the window
//! after the act. The server appends one JSON line per step to
//! `<runs>/<session>/run-NNN.jsonl`; [`resolve`] finds a logged element
//! again in a later read, after rows moved.

use crate::tools::{Delivery, Step, StepAction};
use crate::tree::Node;
use serde::{Deserialize, Serialize};

/// One element on the way down to a step's target.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PathPart {
    pub role: String,
    pub title: String,
}

/// One step as it ran.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LoggedStep {
    /// Unix time in milliseconds.
    pub at_ms: u64,
    pub bundle_id: String,
    /// The step as asked, without its ref (a ref names a snapshot that is
    /// gone by the time anyone replays it).
    pub step: Step,
    /// The target's path, window first; empty when the step named no
    /// element.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub path: Vec<PathPart>,
    pub delivery: Delivery,
    /// The window after the act, beside the log.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
    /// How many characters a `type` or `set` step entered. The text itself
    /// is never logged (it may be a message, a name, a code): the step's
    /// `text` is left out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub typed_chars: Option<usize>,
}

impl LoggedStep {
    /// `step` as the log keeps it: no ref, and typed text only as its length.
    pub fn redacted(step: &Step) -> (Step, Option<usize>) {
        let typed_chars = step.text.as_deref().map(|text| text.chars().count());
        (Step { target: None, text: None, ..step.clone() }, typed_chars)
    }
}

/// The path of roles and titles from the top of `nodes` down to the node
/// at `index` (document order, depth-indented).
pub fn path_of(nodes: &[Node], index: usize) -> Vec<PathPart> {
    let Some(target) = nodes.get(index) else { return Vec::new() };
    let mut path = vec![part(target)];
    let mut depth = target.depth;
    for node in nodes[..index].iter().rev() {
        if node.depth < depth {
            path.push(part(node));
            depth = node.depth;
            if depth == 0 {
                break;
            }
        }
    }
    path.reverse();
    path
}

fn part(node: &Node) -> PathPart {
    PathPart { role: node.role.clone(), title: node.title.clone() }
}

/// The index in `nodes` of the element `path` names: the first whose whole
/// path matches, else the only one whose own role and title match. `None`
/// when it is gone, or when only its role and title match and more than
/// one element has them.
pub fn resolve(path: &[PathPart], nodes: &[Node]) -> Option<usize> {
    let last = path.last()?;
    let candidates: Vec<usize> = (0..nodes.len()).filter(|&i| nodes[i].role == last.role && nodes[i].title == last.title).collect();
    let only = match candidates.as_slice() {
        [only] => Some(*only),
        _ => None,
    };
    candidates.iter().copied().find(|&i| path_of(nodes, i) == path).or(only)
}

/// One line for a person: `click "Increment"`, `type "Baaz"`, `key cmd+s`.
pub fn summary(logged: &LoggedStep) -> String {
    let step = &logged.step;
    let action = match step.action {
        StepAction::Click => "click",
        StepAction::DoubleClick => "double-click",
        StepAction::RightClick => "right-click",
        StepAction::Type => "type",
        StepAction::SetValue => "set",
        StepAction::Key => "key",
        StepAction::Scroll => "scroll",
        StepAction::Menu => "menu",
        StepAction::Wait => "wait",
    };
    let target = logged.path.last().map(|part| format!(" \"{}\"", part.title)).filter(|t| t != " \"\"").unwrap_or_default();
    let detail = match step.action {
        StepAction::Type | StepAction::SetValue => match (logged.typed_chars, step.text.as_deref()) {
            (Some(1), _) => " (1 character)".to_owned(),
            (Some(n), _) => format!(" ({n} characters)"),
            (None, Some(text)) => format!(" {:?}", short(text)),
            (None, None) => String::new(),
        },
        StepAction::Key => step.keys.as_deref().map(|keys| format!(" {keys}")).unwrap_or_default(),
        StepAction::Menu => step.menu.as_deref().map(|menu| format!(" {}", menu.join(" › "))).unwrap_or_default(),
        StepAction::Wait => format!(" {} ms", step.ms.unwrap_or(250)),
        _ => String::new(),
    };
    format!("{action}{target}{detail}")
}

/// At most 40 characters of typed text.
fn short(text: &str) -> String {
    let mut out: String = text.chars().take(40).collect();
    if text.chars().count() > 40 {
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(depth: u16, role: &str, title: &str) -> Node {
        Node { index: 0, depth, role: role.into(), title: title.into(), value: None, enabled: true, frame: None }
    }

    fn window(rows: &[&str]) -> Vec<Node> {
        let mut nodes = vec![node(0, "AXWindow", "Fixture"), node(1, "AXGroup", "Toolbar"), node(2, "AXButton", "Increment"), node(1, "AXTable", "Rows")];
        nodes.extend(rows.iter().map(|title| node(2, "AXRow", title)));
        nodes
    }

    #[test]
    fn a_path_names_the_chain_of_roles_and_titles_not_the_index() {
        let nodes = window(&["Alpha", "Beta"]);
        let path = path_of(&nodes, 5);
        let names: Vec<(&str, &str)> = path.iter().map(|p| (p.role.as_str(), p.title.as_str())).collect();
        assert_eq!(names, [("AXWindow", "Fixture"), ("AXTable", "Rows"), ("AXRow", "Beta")]);
        let increment: Vec<String> = path_of(&nodes, 2).into_iter().map(|p| p.title).collect();
        assert_eq!(increment, ["Fixture", "Toolbar", "Increment"]);
    }

    #[test]
    fn the_matcher_finds_the_element_again_after_rows_reorder() {
        let before = window(&["Alpha", "Beta", "Gamma"]);
        let path = path_of(&before, 6);
        let after = window(&["Gamma", "New", "Alpha", "Beta"]);
        let found = resolve(&path, &after).expect("found again");
        assert_eq!(after[found].title, "Gamma");
        assert_ne!(found, 6, "by path, not by index");
        // Gone: nothing.
        assert_eq!(resolve(&path, &window(&["Alpha"])), None);
        // Moved under another parent with a unique title: still found.
        let mut moved = window(&["Alpha"]);
        moved.push(node(1, "AXGroup", "Other"));
        moved.push(node(2, "AXRow", "Gamma"));
        assert_eq!(resolve(&path, &moved), Some(moved.len() - 1));
        // Moved, and two elements share the title: not guessed.
        moved.push(node(2, "AXRow", "Gamma"));
        assert_eq!(resolve(&path, &moved), None);
    }

    #[test]
    fn a_log_line_reads_as_what_was_done() {
        let logged = |action, path: &[(&str, &str)], text: Option<&str>| LoggedStep {
            at_ms: 0,
            bundle_id: "sh.baaz.fixture".into(),
            step: Step { action, text: text.map(str::to_owned), ..Step::default() },
            path: path.iter().map(|(role, title)| PathPart { role: (*role).into(), title: (*title).into() }).collect(),
            delivery: Delivery::Background,
            image: None,
            typed_chars: None,
        };
        assert_eq!(summary(&logged(StepAction::Click, &[("AXWindow", "W"), ("AXButton", "Increment")], None)), "click \"Increment\"");
        assert_eq!(summary(&logged(StepAction::Type, &[("AXTextField", "Name")], Some("Baaz"))), "type \"Name\" \"Baaz\"");
        let line = serde_json::to_string(&logged(StepAction::Click, &[("AXButton", "Increment")], None)).unwrap();
        assert!(!line.contains("\"ref\""), "{line}");
        let back: LoggedStep = serde_json::from_str(&line).unwrap();
        assert_eq!(back.path[0].title, "Increment");
    }

    /// Typed text never reaches the log: only how long it was.
    #[test]
    fn typed_text_is_logged_as_its_length() {
        let typed = Step { action: StepAction::Type, text: Some("my secret note".into()), target: Some("s1:4".into()), ..Step::default() };
        let (kept, typed_chars) = LoggedStep::redacted(&typed);
        assert_eq!((kept.text, kept.target, typed_chars), (None, None, Some(14)));
        let logged = LoggedStep { at_ms: 0, bundle_id: "b".into(), step: Step { action: StepAction::Type, ..Step::default() }, path: vec![PathPart { role: "AXTextField".into(), title: "Note".into() }], delivery: Delivery::Background, image: None, typed_chars: Some(14) };
        assert_eq!(summary(&logged), "type \"Note\" (14 characters)");
        let line = serde_json::to_string(&logged).unwrap();
        assert!(!line.contains("secret") && line.contains("\"typed_chars\":14"), "{line}");
    }
}
