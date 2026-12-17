//! The Scripted backend: BaazFixture's window held in memory, plus a few
//! other apps for the tier and refusal paths. No macOS permission, no
//! window, no other process. Tests and captures use it.

use crate::backend::{jpeg, Backend, Element, RawApp, Shot, Target};
use crate::tools::{Delivery, LaunchParams, LaunchResult, Step, StepAction, WindowRow};
use crate::tree::Node;

pub const FIXTURE_PID: i32 = 4242;
const FIXTURE_WINDOW: u32 = 1;

/// The fixture's state, as BaazFixture.app writes it to its state file.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FixtureState {
    pub count: u32,
    pub name: String,
    pub enabled: bool,
    pub colour: String,
    pub deleted: bool,
    pub alerts: u32,
    pub password: String,
    /// The "Delete everything?" sheet is open.
    pub alert_open: bool,
    /// The control typing goes to.
    pub focus: Option<String>,
    /// Where the last step at a point landed, in the capture's own pixels.
    pub last_point: Option<(f64, f64)>,
    /// A window with nothing that always asks and Increment as its default
    /// button (tests of what a key or a click presses after a sheet opens).
    pub calm: bool,
    /// The "Discard changes?" sheet File › Close opens is up; Discard is its
    /// default button.
    pub discard_open: bool,
    pub discarded: bool,
}

/// A scripted app that has a system consent prompt up.
pub const PROMPTING_PID: i32 = 4307;
/// A scripted app whose parent is this process (Baaz, under tests).
pub const BAAZ_CHILD_PID: i32 = 4308;

pub struct Scripted {
    pub state: FixtureState,
    /// What the server last asked to guard ([`Backend::guard`]).
    pub guarded: Vec<i32>,
}

impl Default for Scripted {
    fn default() -> Self {
        Scripted { state: FixtureState { colour: "Red".into(), ..FixtureState::default() }, guarded: Vec::new() }
    }
}

const COLOURS: [&str; 3] = ["Red", "Green", "Blue"];

impl Scripted {
    fn element(depth: u16, role: &str, title: &str, value: Option<String>, token: &str) -> Element {
        let i = token.len() as f64;
        Element {
            node: Node {
                index: 0,
                depth,
                role: role.into(),
                title: title.into(),
                value,
                enabled: true,
                frame: Some([216.0, 240.0 + 30.0 * i, 120.0, 24.0]),
            },
            token: token.into(),
        }
    }

    /// Labels carry no token: as with cua, only actionable rows can be acted on.
    fn fixture_tree(&self) -> Vec<Element> {
        let s = &self.state;
        let mut out = vec![
            Self::element(0, "AXWindow", "Baaz Fixture", None, "window"),
            Self::element(1, "AXButton", "Increment", None, "increment"),
            Self::element(1, "AXStaticText", "Count", Some(format!("Count: {}", s.count)), ""),
            Self::element(1, "AXTextField", "Name", Some(s.name.clone()), "name"),
            Self::element(1, "AXStaticText", "Hello", Some(format!("Hello, {}", s.name)), ""),
            Self::element(1, "AXCheckBox", "Enabled", Some(if s.enabled { "1" } else { "0" }.into()), "enabled"),
            Self::element(1, "AXPopUpButton", "Colour", Some(s.colour.clone()), "colour"),
        ];
        if !s.calm {
            out.push(Self::element(1, "AXButton", "Delete all", None, "delete"));
        }
        out.extend([
            Self::element(1, "AXSecureTextField", "Password", Some("•".repeat(s.password.chars().count())), "password"),
            Self::element(1, "AXButton", "Log in", None, "login"),
            Self::element(1, "AXTable", "Rows", None, "rows"),
        ]);
        for row in 1..=200 {
            // As AppKit's table: a row, and the cell text under it.
            out.push(Self::element(2, "AXRow", "", None, "row"));
            out.push(Self::element(3, "AXStaticText", "", Some(format!("Row {row}")), ""));
        }
        if s.alert_open {
            out.push(Self::element(1, "AXSheet", "Delete everything?", None, "sheet"));
            out.push(Self::element(2, "AXButton", "Delete", None, "sheet-delete"));
            out.push(Self::element(2, "AXButton", "Cancel", None, "sheet-cancel"));
        }
        if s.discard_open {
            out.push(Self::element(1, "AXSheet", "Discard changes?", None, "discard-sheet"));
            out.push(Self::element(2, "AXButton", "Discard", None, "discard"));
            out.push(Self::element(2, "AXButton", "Cancel", None, "discard-cancel"));
        }
        out
    }

    fn click(&mut self, token: &str) -> Result<(), String> {
        let s = &mut self.state;
        match token {
            "increment" => s.count += 1,
            "enabled" => s.enabled = !s.enabled,
            "delete" => {
                s.alerts += 1;
                s.alert_open = true;
            }
            "sheet-delete" => {
                s.deleted = true;
                s.alert_open = false;
            }
            "sheet-cancel" => s.alert_open = false,
            "discard" => {
                s.discarded = true;
                s.discard_open = false;
            }
            "discard-cancel" => s.discard_open = false,
            // As a sign-in form: the button puts the focus in the password.
            "login" => {
                s.focus = Some("password".into());
                return Ok(());
            }
            "name" | "password" => {}
            "colour" => {
                let next = COLOURS.iter().position(|c| *c == s.colour).map_or(0, |i| (i + 1) % COLOURS.len());
                s.colour = COLOURS[next].into();
            }
            _ => {}
        }
        s.focus = Some(token.to_owned());
        Ok(())
    }
}

/// An answer that allows every app this backend shows and every press, and
/// brings nothing to the front: what tests send where the cards are not
/// the subject.
pub fn allow_all() -> crate::wire::Allow {
    let apps = Scripted::default().apps(false).unwrap_or_default().into_iter().map(|app| app.bundle_id).collect();
    crate::wire::Allow { apps, press: true, front: vec![] }
}

impl Backend for Scripted {
    fn apps(&mut self, _running: bool) -> Result<Vec<RawApp>, String> {
        let app = |name: &str, bundle_id: &str, pid| RawApp { name: name.into(), bundle_id: bundle_id.into(), pid, claims_http: false };
        Ok(vec![
            app("Baaz Fixture", "sh.baaz.fixture", FIXTURE_PID),
            // A browser no table names: it claims http.
            RawApp { claims_http: true, ..app("Vivaldi", "com.vivaldi.Vivaldi", 4304) },
            // A helper process whose parent is pid 4306.
            app("Helper", "com.example.helper", 4305),
            app("Safari", "com.apple.Safari", 4300),
            app("Terminal", "com.apple.Terminal", 4301),
            app("Baaz", "sh.baaz.check", 4302),
            app("loginwindow", "com.apple.loginwindow", 4303),
            // An app with a consent prompt up (see `shows_security_prompt`).
            app("Installer", "com.example.installer", PROMPTING_PID),
            // A helper Baaz itself started, under another bundle id.
            app("Browser Helper", "org.example.browser-helper", BAAZ_CHILD_PID),
        ])
    }

    fn windows(&mut self, pid: i32) -> Result<Vec<WindowRow>, String> {
        let title = match pid {
            FIXTURE_PID => "Baaz Fixture",
            4300 => "Start Page",
            4301 => "zsh",
            _ => return Ok(Vec::new()),
        };
        Ok(vec![WindowRow { window: FIXTURE_WINDOW, title: title.into(), frame: [200.0, 200.0, 420.0, 560.0], on_screen: true, minimized: false }])
    }

    fn launch(&mut self, params: &LaunchParams) -> Result<LaunchResult, String> {
        if params.path.trim_end_matches('/').ends_with("BaazFixture.app") {
            Ok(LaunchResult { pid: FIXTURE_PID, bundle_id: "sh.baaz.fixture".into(), window: Some(FIXTURE_WINDOW) })
        } else {
            Err(format!("{} is not an app here", params.path))
        }
    }

    fn bundle_of(&mut self, app_path: &str) -> Result<String, String> {
        let name = app_path.trim_end_matches('/').rsplit('/').next().unwrap_or_default();
        match name {
            "BaazFixture.app" => Ok("sh.baaz.fixture".into()),
            "Baaz.app" => Ok("sh.baaz.app".into()),
            "System Settings.app" => Ok("com.apple.systempreferences".into()),
            "Keychain Access.app" => Ok("com.apple.keychainaccess".into()),
            _ => Err(format!("no app at {app_path}")),
        }
    }

    fn parent_of(&mut self, pid: i32) -> Option<i32> {
        // Apps opened by the user are children of launchd (pid 1).
        Some(match pid {
            4305 => 4306,
            BAAZ_CHILD_PID => std::process::id() as i32,
            _ => 1,
        })
    }

    fn shows_security_prompt(&mut self, pid: i32) -> bool {
        pid == PROMPTING_PID
    }

    fn keyboard(&mut self, pid: i32) -> crate::backend::Keyboard {
        if pid != FIXTURE_PID {
            return crate::backend::Keyboard::default();
        }
        let role = match self.state.focus.as_deref() {
            Some("name") => "AXTextField",
            Some("password") => "AXSecureTextField",
            Some("colour") => "AXPopUpButton",
            Some(_) => "AXButton",
            None => "AXWindow",
        };
        // A sheet's destructive button is its default, as in AppKit's alerts.
        let s = &self.state;
        let default_button = if s.alert_open {
            Some("Delete".to_owned())
        } else if s.discard_open {
            Some("Discard".to_owned())
        } else {
            s.calm.then(|| "Increment".to_owned())
        };
        let title = self.state.focus.as_deref().and_then(|focus| {
            self.fixture_tree().into_iter().find(|e| e.token == focus).map(|e| e.node.title).filter(|t| !t.is_empty())
        });
        crate::backend::Keyboard { role: Some(role.into()), subrole: None, title, default_button }
    }

    fn tree(&mut self, _session: &str, pid: i32, _window: u32) -> Result<Vec<Element>, String> {
        match pid {
            FIXTURE_PID => Ok(self.fixture_tree()),
            _ => Ok(vec![Self::element(0, "AXWindow", "Window", None, "window")]),
        }
    }

    fn act(&mut self, _session: &str, pid: i32, _window: u32, step: &Step, target: Target, front: bool) -> Result<Delivery, String> {
        if pid != FIXTURE_PID {
            return Ok(Delivery::Background);
        }
        let token = match target {
            Target::Element(e) => Some(e.token.clone()),
            Target::Point(x, y) => {
                self.state.last_point = Some((x, y));
                None
            }
            Target::None => None,
        };
        match step.action {
            StepAction::Click | StepAction::DoubleClick | StepAction::RightClick => {
                // The pop-up opens its menu only with the app in front, as
                // AppKit's pop-up buttons do for a background click.
                if token.as_deref() == Some("colour") {
                    if !front {
                        return Err(crate::backend::NEEDS_FRONT.into());
                    }
                    self.click("colour")?;
                    return Ok(Delivery::Foreground);
                }
                if let Some(token) = token {
                    self.click(&token)?;
                }
            }
            StepAction::Type | StepAction::SetValue => {
                if let Some(token) = &token {
                    self.click(token)?;
                }
                let text = step.text.clone().unwrap_or_default();
                let replace = step.action == StepAction::SetValue;
                let s = &mut self.state;
                match s.focus.as_deref() {
                    Some("name") if replace => s.name = text,
                    Some("name") => s.name.push_str(&text),
                    Some("password") if replace => s.password = text,
                    Some("password") => s.password.push_str(&text),
                    Some("colour") if COLOURS.contains(&text.as_str()) => s.colour = text,
                    _ => return Err("nothing that takes text has focus".into()),
                }
            }
            StepAction::Menu => {
                let path = step.menu.clone().unwrap_or_default();
                match path.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
                    ["Colour", c] if COLOURS.contains(c) => self.state.colour = (*c).into(),
                    ["File", "Close"] => self.state.discard_open = true,
                    _ => return Err(format!("no menu item {}", path.join(" › "))),
                }
            }
            // Return presses the default button.
            StepAction::Key if matches!(step.keys.as_deref(), Some("return" | "enter")) => {
                let s = &self.state;
                let default = if s.alert_open {
                    Some("sheet-delete")
                } else if s.discard_open {
                    Some("discard")
                } else {
                    s.calm.then_some("increment")
                };
                if let Some(token) = default {
                    self.click(token)?;
                }
            }
            // Tab moves the focus through the controls in order; Space
            // presses the focused button or box.
            StepAction::Key if matches!(step.keys.as_deref(), Some("tab")) => {
                let order: Vec<String> = self
                    .fixture_tree()
                    .into_iter()
                    .filter(|e| matches!(e.node.role.as_str(), "AXButton" | "AXTextField" | "AXCheckBox" | "AXPopUpButton" | "AXSecureTextField"))
                    .map(|e| e.token)
                    .collect();
                let at = self.state.focus.as_ref().and_then(|f| order.iter().position(|t| t == f));
                self.state.focus = order.get(at.map_or(0, |i| (i + 1) % order.len())).cloned();
            }
            StepAction::Key if matches!(step.keys.as_deref(), Some("space")) => {
                let focus = self.state.focus.clone();
                let pressable = focus.as_deref().is_some_and(|f| self.fixture_tree().iter().any(|e| e.token == f && matches!(e.node.role.as_str(), "AXButton" | "AXCheckBox")));
                if let (true, Some(token)) = (pressable, focus) {
                    self.click(&token)?;
                }
            }
            StepAction::Key | StepAction::Scroll | StepAction::Wait => {}
        }
        Ok(Delivery::Background)
    }

    fn screenshot(&mut self, _session: &str, _pid: i32, _window: u32) -> Result<Shot, String> {
        // A plain image of the window at 4 px per point, as a large Retina
        // capture: captures need a picture, not its pixels, and the size
        // makes the JPEG smaller than the capture, as on the real Mac.
        let image = image::RgbImage::from_pixel(1680, 2240, image::Rgb([236, 236, 236]));
        jpeg(image::DynamicImage::ImageRgb8(image))
    }

    fn end_session(&mut self, _session: &str) {}

    fn guard(&mut self, pids: &[i32]) {
        self.guarded = pids.to_vec();
    }
}
