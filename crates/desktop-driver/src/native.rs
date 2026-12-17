//! The Native backend: cua-driver's runtime in this process, driving the
//! real Mac. It needs Accessibility and Screen Recording, which macOS
//! attributes to Baaz (this process is Baaz's direct child), so nothing here
//! runs in tests; the scripted backend answers them.
//!
//! cua's own cursor overlay stays off: Baaz's Desktop pane draws the agent's
//! cursor. Baaz owns every permission prompt, so cua only reads status.

use desktop_core::backend::{jpeg, Backend, Element, RawApp, Shot, Target};
use cua_driver_sdk::{CuaDriver, DriverHostOptions};
use desktop_core::tools::{Delivery, LaunchParams, LaunchResult, Step, StepAction, WindowRow};
use desktop_core::tree::Node;
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::process::Command;
use std::sync::Arc;

/// The host options Baaz starts cua with.
pub fn host_options() -> DriverHostOptions {
    DriverHostOptions {
        cursor: cursor_overlay::CursorConfig { enabled: false, ..cursor_overlay::CursorConfig::default() },
        host_owns_permission_ux: true,
        host_bundle_id: None,
        claude_code_compatibility: false,
        prepare_desktop_environment: false,
        register_host_tools: None,
        authorization_host: None,
        activity_observer: None,
    }
}

pub struct Native {
    runtime: tokio::runtime::Runtime,
    driver: Arc<CuaDriver>,
    /// Whether the app bundle at a path claims `http` URLs, read once.
    claims_http: HashMap<String, bool>,
    /// Write each cua call's milliseconds to stderr (`serve --timings`).
    trace: bool,
    /// Puts the person's app back when a held app brings itself forward.
    guard: crate::guard::Guard,
}

impl Native {
    pub fn start(trace: bool) -> Result<Native, String> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .map_err(|e| format!("start the driver's runtime: {e}"))?;
        let driver = {
            let _guard = runtime.enter();
            CuaDriver::try_create_for_host(host_options()).map_err(|e| format!("start cua-driver: {e}"))?
        };
        Ok(Native { runtime, driver, claims_http: HashMap::new(), trace, guard: crate::guard::Guard::default() })
    }

    /// One cua tool call; its structured result, or its text as the error.
    fn call(&self, tool: &str, args: Value) -> Result<CallResult, String> {
        let started = std::time::Instant::now();
        let result = self
            .runtime
            .block_on(self.driver.call_tool(tool.to_owned(), args.to_string()))
            .map_err(|e| format!("{tool}: {e}"))?;
        if result.is_error {
            return Err(if result.text.is_empty() { format!("{tool} failed") } else { result.text });
        }
        if self.trace {
            eprintln!("cua {tool} {} ms {} bytes", started.elapsed().as_millis(), result.structured_json.as_deref().map_or(0, str::len));
            if !matches!(tool, "list_apps" | "list_windows" | "get_window_state") {
                eprintln!("cua {tool} answer {}", result.structured_json.as_deref().unwrap_or_default());
            }
        }
        let structured = result.structured_json.as_deref().and_then(|s| serde_json::from_str(s).ok()).unwrap_or(Value::Null);
        let delivery = match result.action.as_ref().and_then(|a| a.delivery.as_ref()) {
            Some(d) if format!("{:?}", d.mode) == "Foreground" => Delivery::Foreground,
            _ => Delivery::Background,
        };
        let image = result.images.first().map(|i| i.data_base64.clone());
        Ok(CallResult { structured, delivery, image })
    }
}

struct CallResult {
    structured: Value,
    delivery: Delivery,
    image: Option<String>,
}

fn window_target(pid: i32, window: u32) -> Value {
    json!({"kind": "window", "pid": pid, "window_id": window})
}

/// cua's key names for a chord, from the spelling the safety check read
/// (so what is checked is what is pressed): modifiers first, then the key.
fn chord_keys(chord: &str) -> Result<Vec<String>, String> {
    let (mods, key) = desktop_core::safety::chord_parts(chord).map_err(|r| r.message().to_owned())?;
    let mut keys: Vec<String> = mods.iter().map(|m| if *m == "opt" { "option" } else { m }.to_owned()).collect();
    if !key.is_empty() {
        keys.push(if key == "esc" { "escape".to_owned() } else { key });
    }
    Ok(keys)
}

/// One string from an Info.plist, read with `plutil` (it reads binary and
/// XML plists alike).
fn plist_value(app_path: &str, key_path: &str, format: &str) -> Option<String> {
    let plist = format!("{app_path}/Contents/Info.plist");
    let out = Command::new("/usr/bin/plutil").args(["-extract", key_path, format, "-o", "-", &plist]).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

/// The app at `app_path` lists `http` among its `CFBundleURLTypes` schemes.
fn bundle_claims_http(app_path: &str) -> bool {
    plist_value(app_path, "CFBundleURLTypes", "json")
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .is_some_and(|types| {
            types.as_array().into_iter().flatten().any(|t| {
                t["CFBundleURLSchemes"].as_array().into_iter().flatten().any(|s| s.as_str().is_some_and(|s| s.eq_ignore_ascii_case("http")))
            })
        })
}

/// cua's actionable `elements` (each with a token) and its text-only
/// `observations` (no token), as one list in reading order. cua gives a
/// text row the nearest indexed ancestor as parent, so a row without a
/// frame follows that parent, and a row with one waits until the first later
/// control of the parent's subtree that it reads before (above it, or left of
/// it on the same line). Rows still waiting when the subtree ends close it.
fn elements_of(structured: &Value) -> Vec<Element> {
    let mut under: HashMap<Option<u64>, VecDeque<&Value>> = HashMap::new();
    for o in structured["observations"].as_array().into_iter().flatten() {
        under.entry(o["parent_index"].as_u64()).or_default().push_back(o);
    }
    let mut out = Vec::new();
    // (depth of the parent, its framed rows not yet placed); the window's
    // own rows sit at depth -1.
    let mut open: Vec<(i64, VecDeque<&Value>)> = Vec::new();
    fn enter<'a>(
        under: &mut HashMap<Option<u64>, VecDeque<&'a Value>>,
        out: &mut Vec<Element>,
        open: &mut Vec<(i64, VecDeque<&'a Value>)>,
        depth: i64,
        parent: Option<u64>,
    ) {
        let rows = under.remove(&parent).unwrap_or_default();
        let (framed, bare): (VecDeque<&Value>, VecDeque<&Value>) = rows.into_iter().partition(|o| frame_of(o).is_some());
        out.extend(bare.into_iter().map(observation));
        open.push((depth, framed));
    }
    enter(&mut under, &mut out, &mut open, -1, None);
    for e in structured["elements"].as_array().into_iter().flatten() {
        let depth = e["depth"].as_i64().unwrap_or(0);
        while open.len() > 1 && open.last().is_some_and(|(d, _)| *d >= depth) {
            out.extend(open.pop().into_iter().flat_map(|(_, rows)| rows).map(observation));
        }
        if let Some(at) = frame_of(e) {
            for (_, rows) in open.iter_mut() {
                while rows.front().and_then(|o| frame_of(o)).is_some_and(|f| reads_before(f, at)) {
                    out.extend(rows.pop_front().map(observation));
                }
            }
        }
        out.push(element(e, e["element_token"].as_str().unwrap_or_default()));
        enter(&mut under, &mut out, &mut open, depth, e["element_index"].as_u64());
    }
    while let Some((_, rows)) = open.pop() {
        out.extend(rows.into_iter().map(observation));
    }
    out
}

/// The last path component of a `file://` URL, percent-decoded (a bundle's
/// URL ends in `/`).
fn file_name_of_url(url: &str) -> Option<String> {
    let path = url.strip_prefix("file://")?;
    let last = path.trim_end_matches('/').rsplit('/').next().filter(|s| !s.is_empty())?;
    let bytes = last.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(byte) = u8::from_str_radix(&last[i + 1..i + 3], 16) {
                out.push(byte);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    Some(String::from_utf8_lossy(&out).into_owned())
}

fn frame_of(e: &Value) -> Option<[f64; 4]> {
    let f = &e["frame"];
    Some([f["x"].as_f64()?, f["y"].as_f64()?, f["w"].as_f64()?, f["h"].as_f64()?])
}

/// `a` is read before `b`: its middle is above `b`'s top, or it is on
/// `b`'s line and ends left of `b`.
fn reads_before([ax, ay, aw, ah]: [f64; 4], [bx, by, _, bh]: [f64; 4]) -> bool {
    let middle = ay + ah / 2.0;
    middle < by || (middle <= by + bh && ax + aw <= bx + 1.0)
}

/// A text-only row. An unindexed text field may be a secure one cua could not
/// mark, and cua's label falls back to the value, so neither is kept.
fn observation(o: &Value) -> Element {
    let mut row = element(o, "");
    if matches!(o["role"].as_str(), Some("AXTextField" | "AXTextArea" | "AXComboBox" | "AXSecureTextField")) {
        if o["label"] == o["value"] {
            row.node.title.clear();
        }
        row.node.value = None;
    }
    row
}

fn element(e: &Value, token: &str) -> Element {
    // cua reports a password field as role AXTextField with subrole
    // AXSecureTextField; its label may fall back to the value.
    let password = e["is_password"].as_bool() == Some(true) || [&e["role"], &e["subrole"]].iter().any(|v| v.as_str() == Some("AXSecureTextField"));
    let f = &e["frame"];
    Element {
        node: Node {
            index: 0,
            depth: e["depth"].as_u64().unwrap_or(0) as u16,
            role: if password { "AXSecureTextField".into() } else { e["role"].as_str().unwrap_or_default().to_owned() },
            title: if password {
                e["title"].as_str().or(e["description"].as_str()).or(e["placeholder"].as_str()).unwrap_or_default().to_owned()
            } else {
                e["label"].as_str().unwrap_or_default().to_owned()
            },
            value: if password { None } else { e["value"].as_str().map(str::to_owned) },
            enabled: e["enabled"].as_bool().unwrap_or(true),
            frame: Some([f["x"].as_f64(), f["y"].as_f64(), f["w"].as_f64(), f["h"].as_f64()]).and_then(|[x, y, w, h]| Some([x?, y?, w?, h?])),
        },
        token: token.to_owned(),
    }
}

impl Backend for Native {
    fn apps(&mut self, running: bool) -> Result<Vec<RawApp>, String> {
        let r = self.call("list_apps", json!({}))?;
        Ok(r.structured["apps"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|a| !running || a["running"].as_bool().unwrap_or(false))
            .filter_map(|a| {
                let path = a["launch_path"].as_str().unwrap_or_default().to_owned();
                Some((
                    RawApp {
                        name: a["name"].as_str().unwrap_or_default().to_owned(),
                        bundle_id: a["bundle_id"].as_str()?.to_owned(),
                        pid: a["pid"].as_i64()? as i32,
                        claims_http: false,
                    },
                    path,
                ))
            })
            .collect::<Vec<_>>()
            .into_iter()
            .map(|(mut app, path)| {
                if path.ends_with(".app") || path.ends_with(".app/") {
                    app.claims_http = *self.claims_http.entry(path.clone()).or_insert_with(|| bundle_claims_http(&path));
                }
                app
            })
            .collect())
    }

    fn windows(&mut self, pid: i32) -> Result<Vec<WindowRow>, String> {
        let r = self.call("list_windows", json!({"pid": pid}))?;
        Ok(r.structured["windows"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|w| w.get("kind").is_none_or(Value::is_null))
            .filter_map(|w| {
                let b = &w["bounds"];
                Some(WindowRow {
                    window: w["window_id"].as_u64()? as u32,
                    title: w["title"].as_str().unwrap_or_default().to_owned(),
                    frame: [b["x"].as_f64()?, b["y"].as_f64()?, b["width"].as_f64()?, b["height"].as_f64()?],
                    on_screen: w["is_on_screen"].as_bool().unwrap_or(false),
                    minimized: w["minimized"].as_bool().unwrap_or(false),
                })
            })
            .collect())
    }

    fn launch(&mut self, params: &LaunchParams) -> Result<LaunchResult, String> {
        if !params.env.is_empty() {
            return Err("desktop_launch cannot set environment variables yet; leave env out".into());
        }
        let r = self.call("launch_app", json!({"name": params.path, "additional_arguments": params.args}))?;
        let s = &r.structured;
        Ok(LaunchResult {
            pid: s["pid"].as_i64().ok_or("launch_app gave no pid")? as i32,
            bundle_id: s["bundle_id"].as_str().unwrap_or_default().to_owned(),
            window: s["windows"][0]["window_id"].as_u64().map(|w| w as u32),
        })
    }

    fn bundle_of(&mut self, app_path: &str) -> Result<String, String> {
        plist_value(app_path, "CFBundleIdentifier", "raw").filter(|b| !b.is_empty()).ok_or_else(|| format!("no app bundle at {app_path}"))
    }

    fn shows_security_prompt(&mut self, pid: i32) -> bool {
        use cua_driver_core::security_prompt::PromptInput;
        platform_macos::security_prompt::refuse_pid(PromptInput::Refuse, pid).is_err()
    }

    fn parent_of(&mut self, pid: i32) -> Option<i32> {
        let out = Command::new("/bin/ps").args(["-o", "ppid=", "-p", &pid.to_string()]).output().ok()?;
        String::from_utf8_lossy(&out.stdout).trim().parse().ok()
    }

    fn tree(&mut self, session: &str, pid: i32, window: u32) -> Result<Vec<Element>, String> {
        // cua's default tree_format (markdown) leaves `elements` out.
        let r = self.call(
            "get_window_state",
            json!({"pid": pid, "window_id": window, "session": session, "include_screenshot": false, "max_elements": 4000, "tree_format": "elements"}),
        )?;
        if self.trace {
            let s = &r.structured;
            let count = |k: &str| s[k].as_array().map_or(0, Vec::len);
            eprintln!("cua tree element_count {} elements {} observations {}", s["element_count"], count("elements"), count("observations"));
        }
        Ok(elements_of(&r.structured))
    }

    fn act(&mut self, session: &str, pid: i32, window: u32, step: &Step, target: Target, front: bool) -> Result<Delivery, String> {
        let at = |args: &mut Value| match target {
            Target::Element(e) => args["element_token"] = json!(e.token),
            Target::Point(x, y) => {
                args["x"] = json!(x);
                args["y"] = json!(y);
            }
            Target::None => {}
        };
        let r = match step.action {
            StepAction::Click | StepAction::DoubleClick | StepAction::RightClick => {
                let mut args = json!({"target": window_target(pid, window), "delivery_mode": "background", "session": session});
                at(&mut args);
                match step.action {
                    StepAction::DoubleClick => args["count"] = json!(2),
                    StepAction::RightClick => args["button"] = json!("right"),
                    _ => {}
                }
                let r = self.call("click", args.clone())?;
                // cua says when a background click did not land and the app
                // must come forward: only with the person's foreground yes.
                if r.structured["escalation"]["recommended"] != "foreground" {
                    r
                } else if front {
                    args["delivery_mode"] = json!("foreground");
                    self.call("click", args)?
                } else {
                    return Err(desktop_core::backend::NEEDS_FRONT.into());
                }
            }
            StepAction::SetValue => {
                let Target::Element(e) = target else { return Err("set_value needs a ref".into()) };
                self.call("set_value", json!({"element_token": e.token, "value": step.text.clone().unwrap_or_default()}))?
            }
            StepAction::Type => {
                if !matches!(target, Target::None) {
                    let mut focus = json!({"target": window_target(pid, window), "delivery_mode": "background", "session": session});
                    at(&mut focus);
                    self.call("click", focus)?;
                }
                let args = json!({"text": step.text.clone().unwrap_or_default(), "target": window_target(pid, window), "session": session});
                self.call("type_text", args)?
            }
            StepAction::Key => {
                let keys = chord_keys(step.keys.as_deref().unwrap_or_default())?;
                if keys.len() > 1 {
                    self.call("hotkey", json!({"keys": keys, "target": window_target(pid, window), "session": session}))?
                } else {
                    let key = keys.into_iter().next().ok_or("key needs keys")?;
                    self.call("press_key", json!({"key": key, "target": window_target(pid, window), "session": session}))?
                }
            }
            StepAction::Scroll => {
                let (dx, dy) = (step.dx.unwrap_or(0.0), step.dy.unwrap_or(0.0));
                let direction = if dy.abs() >= dx.abs() {
                    if dy > 0.0 { "down" } else { "up" }
                } else if dx > 0.0 {
                    "right"
                } else {
                    "left"
                };
                let amount = dx.abs().max(dy.abs()).max(1.0).round() as u64;
                let mut args = json!({"pid": pid, "window_id": window, "direction": direction, "amount": amount, "session": session, "delivery_mode": "background"});
                match target {
                    Target::Element(e) => args["element_token"] = json!(e.token),
                    Target::Point(x, y) => {
                        args["x"] = json!(x);
                        args["y"] = json!(y);
                    }
                    Target::None => return Err("scroll needs a ref or x and y".into()),
                }
                self.call("scroll", args)?
            }
            StepAction::Menu => self.call(
                "invoke_menu",
                json!({"pid": pid, "window_id": window, "path": step.menu.clone().unwrap_or_default(), "session": session}),
            )?,
            StepAction::Wait => return Ok(Delivery::Background),
        };
        Ok(r.delivery)
    }

    fn screenshot(&mut self, session: &str, pid: i32, window: u32) -> Result<Shot, String> {
        use base64::Engine;
        let r = self.call(
            "get_window_state",
            // Screenshot only: a tree read here would replace the snapshot the
            // agent's refs came from.
            json!({"pid": pid, "window_id": window, "session": session, "include_screenshot": true, "include_accessibility_tree": false}),
        )?;
        let data = r.image.ok_or("the window gave no image (Screen Recording may be off)")?;
        let bytes = base64::engine::general_purpose::STANDARD.decode(data).map_err(|e| format!("screenshot: {e}"))?;
        let image = image::load_from_memory(&bytes).map_err(|e| format!("screenshot: {e}"))?;
        jpeg(image)
    }

    fn end_session(&mut self, session: &str) {
        let _ = self.call("end_session", json!({"session": session}));
    }

    fn guard(&mut self, pids: &[i32]) {
        self.guard.set(pids);
    }

    fn file_at(&mut self, pid: i32, x: f64, y: f64) -> Option<String> {
        use platform_macos::ax::bindings::{copy_element_attr, copy_string_attr, copy_url_attr, element_at_screen_position};
        extern "C" {
            fn CFRelease(cf: *const std::ffi::c_void);
        }
        // SAFETY: each element copied here is released once; reads on a
        // dead element answer None.
        unsafe {
            let mut element = element_at_screen_position(pid, x, y)?;
            // A row's icon or name cell, up to the item that carries it.
            for _ in 0..6 {
                let name = copy_url_attr(element).and_then(|url| file_name_of_url(&url)).or_else(|| copy_string_attr(element, "AXFilename").filter(|n| !n.is_empty()));
                if name.is_some() {
                    CFRelease(element as _);
                    return name;
                }
                let parent = copy_element_attr(element, "AXParent");
                CFRelease(element as _);
                element = parent?;
            }
            CFRelease(element as _);
            None
        }
    }

    fn keyboard(&mut self, pid: i32) -> desktop_core::backend::Keyboard {
        use platform_macos::ax::bindings::{copy_element_attr, copy_string_attr, AXUIElementCreateApplication};
        extern "C" {
            fn CFRelease(cf: *const std::ffi::c_void);
        }
        let mut keyboard = desktop_core::backend::Keyboard::default();
        // SAFETY: every element copied here is released once; reads on a
        // null or dead element answer None.
        unsafe {
            let app = AXUIElementCreateApplication(pid);
            if app.is_null() {
                return keyboard;
            }
            if let Some(focused) = copy_element_attr(app, "AXFocusedUIElement") {
                keyboard.role = copy_string_attr(focused, "AXRole");
                keyboard.subrole = copy_string_attr(focused, "AXSubrole");
                keyboard.title = copy_string_attr(focused, "AXTitle")
                    .filter(|title| !title.is_empty())
                    .or_else(|| copy_string_attr(focused, "AXDescription"))
                    .filter(|title| !title.is_empty());
                CFRelease(focused as _);
            }
            if let Some(window) = copy_element_attr(app, "AXFocusedWindow") {
                if let Some(button) = copy_element_attr(window, "AXDefaultButton") {
                    keyboard.default_button = copy_string_attr(button, "AXTitle").or_else(|| copy_string_attr(button, "AXDescription"));
                    CFRelease(button as _);
                }
                CFRelease(window as _);
            }
            CFRelease(app as _);
        }
        keyboard
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cuas_cursor_overlay_is_off_and_baaz_owns_permission_prompts() {
        let options = host_options();
        assert!(!options.cursor.enabled, "Baaz's Desktop pane draws the cursor");
        assert!(options.host_owns_permission_ux, "cua must never raise its own permission prompts");
        assert!(options.authorization_host.is_none() && options.register_host_tools.is_none());
    }

    #[test]
    fn the_tree_keeps_text_only_rows_under_their_parent() {
        // The shape of cua's get_window_state with tree_format "elements".
        let structured = json!({
            "elements": [
                {"element_index": 0, "element_token": "7:0", "role": "AXWindow", "depth": 0, "label": "Baaz Fixture"},
                {"element_index": 1, "element_token": "7:1", "role": "AXButton", "depth": 1, "label": "Increment",
                 "frame": {"x": 10.0, "y": 20.0, "w": 80.0, "h": 24.0}},
                {"element_index": 2, "element_token": "7:2", "role": "AXTextField", "subrole": "AXSecureTextField",
                 "depth": 1, "label": "hunter2", "description": "Password", "value": "hunter2"}
            ],
            "observations": [
                {"role": "AXStaticText", "depth": 1, "label": "Count", "value": "Count: 0", "parent_index": 0}
            ]
        });
        let tree = elements_of(&structured);
        let rows: Vec<_> = tree.iter().map(|e| (e.node.role.as_str(), e.node.title.as_str(), e.token.as_str())).collect();
        assert_eq!(
            rows,
            [("AXWindow", "Baaz Fixture", "7:0"), ("AXStaticText", "Count", ""), ("AXButton", "Increment", "7:1"), ("AXSecureTextField", "Password", "7:2")]
        );
        assert_eq!(tree[1].node.value.as_deref(), Some("Count: 0"));
        assert_eq!(tree[2].node.frame, Some([10.0, 20.0, 80.0, 24.0]));
        assert_eq!(tree[3].node.value, None, "a password's value never reaches the tree");
    }

    #[test]
    fn text_rows_sit_before_the_controls_they_label() {
        // cua gives both labels the window as parent: they sit in an
        // unindexed group beside their fields.
        let frame = |y: f64, x: f64| json!({"x": x, "y": y, "w": 60.0, "h": 20.0});
        let structured = json!({
            "elements": [
                {"element_index": 0, "element_token": "7:0", "role": "AXWindow", "depth": 0, "label": "Form",
                 "frame": {"x": 0.0, "y": 0.0, "w": 400.0, "h": 300.0}},
                {"element_index": 1, "element_token": "7:1", "role": "AXTextField", "depth": 2, "label": "", "frame": frame(10.0, 80.0)},
                {"element_index": 2, "element_token": "7:2", "role": "AXTextField", "depth": 2, "label": "", "frame": frame(40.0, 80.0)},
                {"element_index": 3, "element_token": "7:3", "role": "AXButton", "depth": 1, "label": "Send", "frame": frame(70.0, 10.0)}
            ],
            "observations": [
                {"role": "AXStaticText", "depth": 2, "label": "Name:", "parent_index": 0, "frame": frame(10.0, 10.0)},
                {"role": "AXStaticText", "depth": 2, "label": "Email:", "parent_index": 0, "frame": frame(40.0, 10.0)},
                {"role": "AXStaticText", "depth": 1, "label": "Footer", "parent_index": 0, "frame": frame(200.0, 10.0)},
                {"role": "AXTextField", "depth": 2, "label": "s3cret", "value": "s3cret", "parent_index": 0}
            ]
        });
        let titles: Vec<String> =
            elements_of(&structured).iter().map(|e| format!("{}:{}", e.node.title, e.node.value.as_deref().unwrap_or("-"))).collect();
        assert_eq!(titles, ["Form:-", ":-", "Name::-", ":-", "Email::-", ":-", "Send:-", "Footer:-"]);
    }

    #[test]
    fn a_files_real_name_comes_from_its_url() {
        assert_eq!(file_name_of_url("file:///Users/me/Desktop/build.command").as_deref(), Some("build.command"));
        assert_eq!(file_name_of_url("file:///Applications/Some%20Tool.app/").as_deref(), Some("Some Tool.app"));
        assert_eq!(file_name_of_url("file:///tmp/a%2").as_deref(), Some("a%2"));
        assert_eq!(file_name_of_url("https://example.com/x.sh"), None);
    }

    #[test]
    fn chords_use_cuas_key_names() {
        assert_eq!(chord_keys("cmd+opt+esc"), Ok(vec!["cmd".to_owned(), "option".into(), "escape".into()]));
        assert_eq!(chord_keys("Command+S"), Ok(vec!["cmd".to_owned(), "s".into()]));
        assert_eq!(chord_keys("Page_Down"), Ok(vec!["pagedown".to_owned()]));
        assert!(chord_keys("cmd+a+q").is_err(), "one key per chord");
    }
}
