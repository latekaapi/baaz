//! The desktop-app-walk skill names only tools, params and step actions that
//! exist: an agent following it never calls something Baaz does not offer.

use desktop_core::tools::{Call, StepAction, TOOL_NAMES};

fn skill() -> String {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/desktop-app-walk/SKILL.md");
    std::fs::read_to_string(&path).unwrap_or_else(|err| panic!("{}: {err}", path.display()))
}

/// Every `word` in backticks.
fn quoted(text: &str) -> Vec<String> {
    text.split('`').skip(1).step_by(2).map(str::to_owned).collect()
}

#[test]
fn the_skill_names_its_folder_and_says_when_to_use_it() {
    let text = skill();
    let front = text.strip_prefix("---\n").and_then(|rest| rest.split_once("\n---\n")).expect("front matter").0;
    assert!(front.lines().any(|line| line == "name: desktop-app-walk"), "{front}");
    assert!(front.lines().any(|line| line.starts_with("description: ") && line.len() > 60), "{front}");
}

#[test]
fn every_desktop_tool_it_names_exists_and_it_walks_build_launch_walk_report() {
    let text = skill();
    let named: Vec<String> = quoted(&text).into_iter().filter(|word| word.starts_with("desktop_")).collect();
    for tool in &named {
        assert!(TOOL_NAMES.contains(&tool.as_str()), "the skill names {tool}, which Baaz does not offer");
    }
    for tool in ["desktop_launch", "desktop_windows", "desktop_read", "desktop_act", "desktop_wait", "desktop_screenshot", "desktop_release"] {
        assert!(named.iter().any(|have| have == tool), "the walk uses {tool}");
    }
    let headings: Vec<&str> = text.lines().filter(|line| line.starts_with("## ")).collect();
    assert_eq!(headings, ["## 1. Build", "## 2. Launch", "## 3. Walk", "## 4. Report"]);
}

#[test]
fn every_step_action_and_param_it_names_is_real() {
    let text = skill();
    let walk = text.split("## 3. Walk").nth(1).and_then(|rest| rest.split("## 4.").next()).expect("the walk");
    let act = walk.lines().skip_while(|line| !line.contains("`desktop_act`")).take(3).collect::<Vec<_>>().join(" ");
    let list = act.split("by ref:").nth(1).and_then(|rest| rest.split('.').next()).expect("the step actions, by ref");
    let actions = quoted(list);
    assert!(actions.len() >= 5, "{actions:?}");
    for action in &actions {
        assert!(serde_json::from_value::<StepAction>(serde_json::json!(action)).is_ok(), "{action} is not a step action");
    }
    // The params it tells the agent to pass parse as that tool's params.
    assert!(Call::parse("desktop_launch", serde_json::json!({"path": "/Applications/A.app"})).is_ok());
    assert!(Call::parse("desktop_read", serde_json::json!({"app": "com.example.a", "screenshot": true})).is_ok());
    assert!(text.contains("`path`") && text.contains("`screenshot: true`") && text.contains("`bundle_id`"));
}
