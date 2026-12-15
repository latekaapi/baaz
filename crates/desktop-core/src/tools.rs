//! The eight `desktop_*` tools: names, params and results, as JSON.
//!
//! The bridge describes them to agents, the `baaz-desktop` child answers
//! them, and the app routes them; all three read these types.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Every desktop tool, in the order agents see them.
pub const TOOL_NAMES: [&str; 8] = [
    "desktop_apps",
    "desktop_windows",
    "desktop_launch",
    "desktop_read",
    "desktop_act",
    "desktop_screenshot",
    "desktop_wait",
    "desktop_release",
];

/// Default page size of a `desktop_read`, in characters.
pub const READ_PAGE_CHARS: usize = 6000;
/// Most characters an act's diff may carry.
pub const DIFF_CHARS: usize = 2000;
/// Longest `desktop_wait`.
pub const WAIT_MAX_MS: u64 = 30_000;

/// An app named by bundle id or pid.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum AppRef {
    Pid(i32),
    Bundle(String),
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AppsParams {
    /// Running apps only (the default) or installed ones too.
    #[serde(default = "yes")]
    pub running: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WindowsParams {
    pub app: AppRef,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LaunchParams {
    /// A `.app` bundle path.
    pub path: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

/// `since: "last"` asks for only what changed since this session's last read.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Since {
    Last,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReadParams {
    pub app: AppRef,
    #[serde(default)]
    pub window: Option<u32>,
    /// Keep only lines containing this text (and their ancestors); frames are
    /// shown when a query is given.
    #[serde(default)]
    pub query: Option<String>,
    #[serde(default)]
    pub max_chars: Option<usize>,
    /// Where the previous page ended (`next_cursor`).
    #[serde(default)]
    pub cursor: Option<usize>,
    #[serde(default)]
    pub since: Option<Since>,
    #[serde(default)]
    pub screenshot: bool,
}

/// What one step does.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepAction {
    #[default]
    Click,
    DoubleClick,
    RightClick,
    Type,
    SetValue,
    Key,
    Scroll,
    Menu,
    Wait,
}

/// One step of a `desktop_act`. A target is a ref (`"s7:14"`) or a point
/// (`x`, `y`, only against the latest screenshot of the same window).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Step {
    pub action: StepAction,
    #[serde(default, rename = "ref", skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub x: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub y: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// A key chord such as `"cmd+s"`; on a click, the modifiers held.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keys: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dx: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dy: Option<f64>,
    /// A menu path from the menu bar, `["File", "Save"]`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub menu: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ms: Option<u64>,
}

/// How much of the window an act reports back.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Observe {
    #[default]
    Diff,
    None,
    Tree,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActParams {
    pub app: AppRef,
    #[serde(default)]
    pub window: Option<u32>,
    pub steps: Vec<Step>,
    #[serde(default)]
    pub observe: Observe,
    /// The agent asks to bring the app to the front if background delivery fails.
    #[serde(default)]
    pub foreground: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScreenshotParams {
    pub app: AppRef,
    #[serde(default)]
    pub window: Option<u32>,
    /// Crop to one element.
    #[serde(default, rename = "ref")]
    pub target: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WaitParams {
    pub app: AppRef,
    #[serde(default)]
    pub window: Option<u32>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default, rename = "ref")]
    pub target: Option<String>,
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub gone: bool,
    pub timeout_ms: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReleaseParams {
    #[serde(default)]
    pub app: Option<AppRef>,
}

/// One tool call with its params parsed.
#[derive(Clone, Debug, PartialEq)]
pub enum Call {
    Apps(AppsParams),
    Windows(WindowsParams),
    Launch(LaunchParams),
    Read(ReadParams),
    Act(ActParams),
    Screenshot(ScreenshotParams),
    Wait(WaitParams),
    Release(ReleaseParams),
}

impl Call {
    /// Parses a call by tool name (bare or `mcp__baaz__`-prefixed is the
    /// caller's business: this takes the bare name).
    pub fn parse(tool: &str, params: serde_json::Value) -> Result<Call, String> {
        let params = if params.is_null() { serde_json::json!({}) } else { params };
        fn de<T: serde::de::DeserializeOwned>(tool: &str, v: serde_json::Value) -> Result<T, String> {
            serde_json::from_value(v).map_err(|e| format!("{tool}: {e}"))
        }
        let call = match tool {
            "desktop_apps" => Call::Apps(de(tool, params)?),
            "desktop_windows" => Call::Windows(de(tool, params)?),
            "desktop_launch" => Call::Launch(de(tool, params)?),
            "desktop_read" => Call::Read(de(tool, params)?),
            "desktop_act" => Call::Act(de(tool, params)?),
            "desktop_screenshot" => Call::Screenshot(de(tool, params)?),
            "desktop_wait" => {
                let wait: WaitParams = de(tool, params)?;
                if wait.timeout_ms > WAIT_MAX_MS {
                    return Err(format!("{tool}: timeout_ms is at most {WAIT_MAX_MS}"));
                }
                Call::Wait(wait)
            }
            "desktop_release" => Call::Release(de(tool, params)?),
            other => return Err(format!("unknown desktop tool `{other}`")),
        };
        Ok(call)
    }

    /// The app the call targets, if any.
    pub fn app(&self) -> Option<&AppRef> {
        match self {
            Call::Apps(_) | Call::Launch(_) => None,
            Call::Windows(p) => Some(&p.app),
            Call::Read(p) => Some(&p.app),
            Call::Act(p) => Some(&p.app),
            Call::Screenshot(p) => Some(&p.app),
            Call::Wait(p) => Some(&p.app),
            Call::Release(p) => p.app.as_ref(),
        }
    }
}

fn yes() -> bool {
    true
}

/// One row of `desktop_apps`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AppRow {
    pub name: String,
    pub bundle_id: String,
    pub pid: i32,
    pub tier: crate::safety::Tier,
    pub granted: bool,
}

/// One row of `desktop_windows`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WindowRow {
    pub window: u32,
    pub title: String,
    pub frame: [f64; 4],
    pub on_screen: bool,
    pub minimized: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LaunchResult {
    pub pid: i32,
    pub bundle_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReadResult {
    /// The snapshot this read made (`"s7"`); refs into it are `"s7:<index>"`.
    pub snapshot: String,
    pub tree: String,
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<usize>,
}

/// How an act reached the app: what happened, not what was asked.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Delivery {
    Background,
    Foreground,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Stopped {
    /// Zero-based index of the step that did not run.
    pub step: usize,
    pub reason: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ActResult {
    pub done: usize,
    pub of: usize,
    pub delivery: Delivery,
    pub diff: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stopped: Option<Stopped>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WaitResult {
    pub met: bool,
    pub after_ms: u64,
    pub diff: String,
    /// Waiting re-reads the window, which replaces older snapshots: refs
    /// after a wait come from this one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ReleaseResult {
    pub released: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn every_tool_name_parses() {
        let params = |tool: &str| match tool {
            "desktop_apps" | "desktop_release" => json!({}),
            "desktop_launch" => json!({"path": "/tmp/A.app"}),
            "desktop_act" => json!({"app": "sh.baaz.fixture", "steps": [{"action": "click", "ref": "s1:3"}]}),
            "desktop_wait" => json!({"app": 4242, "text": "Count: 1", "timeout_ms": 1000}),
            _ => json!({"app": "sh.baaz.fixture"}),
        };
        for tool in TOOL_NAMES {
            Call::parse(tool, params(tool)).unwrap_or_else(|e| panic!("{tool}: {e}"));
        }
        assert!(Call::parse("desktop_nope", json!({})).unwrap_err().contains("unknown desktop tool"));
    }

    #[test]
    fn an_app_is_a_bundle_id_or_a_pid() {
        let Call::Windows(w) = Call::parse("desktop_windows", json!({"app": 4242})).unwrap() else { panic!() };
        assert_eq!(w.app, AppRef::Pid(4242));
        let Call::Windows(w) = Call::parse("desktop_windows", json!({"app": "com.example.A"})).unwrap() else {
            panic!()
        };
        assert_eq!(w.app, AppRef::Bundle("com.example.A".into()));
    }

    #[test]
    fn params_take_their_defaults_and_refuse_strangers() {
        let Call::Apps(a) = Call::parse("desktop_apps", serde_json::Value::Null).unwrap() else { panic!() };
        assert!(a.running);
        let Call::Act(act) = Call::parse("desktop_act", json!({"app": 1, "steps": []})).unwrap() else { panic!() };
        assert_eq!(act.observe, Observe::Diff);
        assert!(!act.foreground);
        assert!(Call::parse("desktop_read", json!({"app": 1, "colour": "red"})).is_err());
        assert!(Call::parse("desktop_wait", json!({"app": 1, "timeout_ms": 30_001})).is_err());
    }

    #[test]
    fn a_step_reads_its_ref_and_menu_path() {
        let step: Step =
            serde_json::from_value(json!({"action": "menu", "menu": ["Colour", "Blue"], "ref": "s2:9"})).unwrap();
        assert_eq!(step.action, StepAction::Menu);
        assert_eq!(step.target.as_deref(), Some("s2:9"));
        assert_eq!(step.menu.as_deref(), Some(&["Colour".to_string(), "Blue".to_string()][..]));
        assert_eq!(serde_json::to_value(&step).unwrap()["ref"], "s2:9");
    }
}
