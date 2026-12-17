//! `baaz-desktop serve --scripted` answers every desktop tool over its
//! stdin/stdout with no macOS permission involved.

use desktop_core::wire::{read_reply, write_request, Request, STOPPED};
use serde_json::{json, Value};
use std::io::BufReader;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

struct Driver {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next: u64,
    runs: std::path::PathBuf,
}

impl Driver {
    fn start() -> Driver {
        let runs = std::env::temp_dir().join(format!("baaz-desktop-runs-{}-{}", std::process::id(), rand_tag()));
        let mut child = Command::new(env!("CARGO_BIN_EXE_baaz-desktop"))
            .args(["serve", "--scripted", "--runs"])
            .arg(&runs)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("spawn baaz-desktop");
        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        Driver { child, stdin, stdout, next: 0, runs }
    }

    fn send(&mut self, tool: &str, params: Value) -> u64 {
        self.next += 1;
        let request = Request { id: self.next, session: "session-a".into(), tool: tool.into(), params, allow: Some(desktop_core::scripted::allow_all()) };
        write_request(&mut self.stdin, &request).expect("write");
        self.next
    }

    fn call(&mut self, tool: &str, params: Value) -> Result<Value, String> {
        let id = self.send(tool, params);
        read_reply(&mut self.stdout, id)
    }
}

impl Drop for Driver {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.runs);
    }
}

/// Unique among this process's drivers: tests run on parallel threads with
/// one pid, and the clock alone can repeat (macOS gives microseconds), so two
/// drivers could share a folder and one's drop delete the other's files.
fn rand_tag() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    format!("{nanos}-{}", NEXT.fetch_add(1, Ordering::Relaxed))
}

const FIXTURE: &str = "sh.baaz.fixture";

/// The ref of the first tree line containing `needle`, e.g. `s1:1`.
fn ref_of(read: &Value, needle: &str) -> String {
    let snapshot = read["snapshot"].as_str().unwrap();
    let line = read["tree"].as_str().unwrap().lines().find(|l| l.contains(needle)).unwrap_or_else(|| panic!("{needle} in {read}"));
    let index = line.trim_start().trim_start_matches('[').split(']').next().unwrap();
    format!("{snapshot}:{index}")
}

#[test]
fn every_desktop_tool_answers() {
    let mut d = Driver::start();

    let apps = d.call("desktop_apps", json!({})).unwrap();
    let fixture = apps.as_array().unwrap().iter().find(|a| a["bundle_id"] == FIXTURE).expect("fixture listed");
    assert_eq!(fixture["tier"], "full");
    let safari = apps.as_array().unwrap().iter().find(|a| a["bundle_id"] == "com.apple.Safari").unwrap();
    assert_eq!(safari["tier"], "read");

    let windows = d.call("desktop_windows", json!({"app": FIXTURE})).unwrap();
    assert_eq!(windows[0]["title"], "Baaz Fixture");
    // The bridge's schema sends a pid as digits.
    let pid = fixture["pid"].as_i64().unwrap();
    assert_eq!(d.call("desktop_windows", json!({"app": pid.to_string()})).unwrap(), windows);
    assert_eq!(d.call("desktop_windows", json!({"app": pid})).unwrap(), windows);

    let launched = d.call("desktop_launch", json!({"path": "/tmp/BaazFixture.app"})).unwrap();
    assert_eq!(launched["bundle_id"], FIXTURE);

    let read = d.call("desktop_read", json!({"app": FIXTURE})).unwrap();
    assert!(read["tree"].as_str().unwrap().contains(r#"AXButton "Increment""#), "{read}");
    assert!(read["tree"].as_str().unwrap().len() <= 6000);
    assert_eq!(read["truncated"], true, "200 rows need a second page");

    let increment = ref_of(&read, "Increment");
    let act = d.call("desktop_act", json!({"app": FIXTURE, "steps": [{"action": "click", "ref": increment}]})).unwrap();
    assert_eq!((act["done"].as_u64(), act["of"].as_u64()), (Some(1), Some(1)));
    assert_eq!(act["delivery"], "background");
    assert!(act["diff"].as_str().unwrap().contains(r#"~ [2] AXStaticText "Count" = "Count: 1""#), "{act}");

    let shot = d.call("desktop_screenshot", json!({"app": FIXTURE})).unwrap();
    let path = shot["path"].as_str().unwrap();
    let bytes = std::fs::read(path).expect("kept screenshot");
    assert_eq!(&bytes[..3], &[0xFF, 0xD8, 0xFF], "a JPEG");
    assert_eq!(shot["mime"], "image/jpeg");
    assert!(shot["width"].as_u64().unwrap().max(shot["height"].as_u64().unwrap()) <= 1280);

    let waited = d.call("desktop_wait", json!({"app": FIXTURE, "text": "Count: 1", "timeout_ms": 2000})).unwrap();
    assert_eq!(waited["met"], true);

    let released = d.call("desktop_release", json!({})).unwrap();
    assert_eq!(released["released"], json!([FIXTURE]));
}

#[test]
fn refs_go_stale_after_a_new_read() {
    let mut d = Driver::start();
    let first = d.call("desktop_read", json!({"app": FIXTURE})).unwrap();
    let old = ref_of(&first, "Increment");
    d.call("desktop_read", json!({"app": FIXTURE})).unwrap();
    let act = d.call("desktop_act", json!({"app": FIXTURE, "steps": [{"action": "click", "ref": old}]})).unwrap();
    assert_eq!(act["done"], 0);
    assert!(act["stopped"]["reason"].as_str().unwrap().contains("later read"), "{act}");
}

#[test]
fn a_multi_step_act_reaches_the_fixture_state() {
    let mut d = Driver::start();
    let read = d.call("desktop_read", json!({"app": FIXTURE})).unwrap();
    let (inc, name, enabled) = (ref_of(&read, "Increment"), ref_of(&read, r#"AXTextField "Name""#), ref_of(&read, "Enabled"));
    let act = d
        .call(
            "desktop_act",
            json!({"app": FIXTURE, "steps": [
                {"action": "click", "ref": inc}, {"action": "click", "ref": inc}, {"action": "click", "ref": inc},
                {"action": "type", "ref": name, "text": "Baaz"},
                {"action": "click", "ref": enabled},
                {"action": "menu", "menu": ["Colour", "Blue"]},
            ]}),
        )
        .unwrap();
    assert_eq!(act["done"], 6, "{act}");
    let diff = act["diff"].as_str().unwrap();
    for want in [r#""Count: 3""#, r#""Hello, Baaz""#, r#"AXPopUpButton "Colour" = "Blue""#] {
        assert!(diff.contains(want), "{want} in {diff}");
    }
}

#[test]
fn refusals_and_unknown_tools_are_errors() {
    let mut d = Driver::start();
    let err = d.call("desktop_nope", json!({})).unwrap_err();
    assert!(err.contains("unknown desktop tool"), "{err}");
    let err = d.call("desktop_read", json!({"app": "sh.baaz.check"})).unwrap_err();
    assert!(err.contains("Baaz"), "{err}");
    // Refusals are call errors and nothing runs, not a stop part-way.
    let read = d.call("desktop_read", json!({"app": FIXTURE})).unwrap();
    let inc = ref_of(&read, "Increment");
    let quit = d
        .call("desktop_act", json!({"app": FIXTURE, "steps": [{"action": "click", "ref": inc}, {"action": "key", "keys": "cmd+q"}]}))
        .unwrap_err();
    assert!(quit.contains("quits"), "{quit}");
    let password = ref_of(&read, "Password");
    let typed = d.call("desktop_act", json!({"app": FIXTURE, "steps": [{"action": "type", "ref": password, "text": "x"}]})).unwrap_err();
    assert!(typed.contains("password"), "{typed}");
    let browser = d.call("desktop_act", json!({"app": "com.apple.Safari", "steps": [{"action": "click", "x": 1, "y": 1}]})).unwrap_err();
    assert!(browser.contains("browser"), "{browser}");
    let terminal = d.call("desktop_act", json!({"app": "com.apple.Terminal", "steps": [{"action": "type", "text": "ls"}]})).unwrap_err();
    assert!(terminal.contains("terminal"), "{terminal}");
    // The click before the refused chord did not run either.
    let after = d.call("desktop_read", json!({"app": FIXTURE})).unwrap();
    assert!(after["tree"].as_str().unwrap().contains("Count: 0"), "{after}");
}

#[test]
fn a_child_that_exits_mid_call_answers_stopped() {
    let mut d = Driver::start();
    // A wait that cannot be met keeps the call open; then the child dies.
    let id = d.send("desktop_wait", json!({"app": FIXTURE, "text": "never there", "timeout_ms": 20000}));
    std::thread::sleep(std::time::Duration::from_millis(300));
    d.child.kill().unwrap();
    assert_eq!(read_reply(&mut d.stdout, id), Err(STOPPED.into()));
}

#[test]
fn end_session_drops_the_sessions_snapshots() {
    let mut d = Driver::start();
    let read = d.call("desktop_read", json!({"app": FIXTURE})).unwrap();
    let inc = ref_of(&read, "Increment");
    let ended = d.call("end_session", json!({})).unwrap();
    assert_eq!(ended["released"], json!([FIXTURE]));
    let act = d.call("desktop_act", json!({"app": FIXTURE, "steps": [{"action": "click", "ref": inc}]})).unwrap();
    assert_eq!(act["done"], 0, "the old ref is gone with the session: {act}");
}

#[test]
fn timings_go_to_stderr_one_line_per_call() {
    use std::io::Write;
    let mut child = Command::new(env!("CARGO_BIN_EXE_baaz-desktop"))
        .args(["serve", "--scripted", "--timings"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn baaz-desktop");
    let mut stdin = child.stdin.take().unwrap();
    for id in 1..=3 {
        let request = Request { id, session: "s".into(), tool: "desktop_read".into(), params: json!({"app": FIXTURE}), allow: Some(desktop_core::scripted::allow_all()) };
        write_request(&mut stdin, &request).unwrap();
    }
    stdin.flush().unwrap();
    drop(stdin);
    let out = child.wait_with_output().unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    let lines: Vec<&str> = err.lines().filter(|l| l.starts_with("timing ")).collect();
    assert_eq!(lines.len(), 3, "{err}");
    assert!(lines[0].starts_with("timing 1 desktop_read "), "{err}");
    assert!(lines[2].rsplit(' ').next().unwrap().parse::<u64>().is_ok(), "{err}");
}

#[test]
fn typing_reaches_only_a_named_field_and_never_a_password() {
    let mut d = Driver::start();
    let read = d.call("desktop_read", json!({"app": FIXTURE})).unwrap();
    let password = ref_of(&read, "Password");
    // A click on the password field, then a type with no ref: refused, nothing run.
    let err = d
        .call("desktop_act", json!({"app": FIXTURE, "steps": [{"action": "click", "ref": password}, {"action": "type", "text": "hunter2"}]}))
        .unwrap_err();
    assert!(err.contains("password"), "{err}");
    // A type with no ref and nothing aimed at before it: refused.
    let err = d.call("desktop_act", json!({"app": FIXTURE, "steps": [{"action": "type", "text": "x"}]})).unwrap_err();
    assert!(err.contains("ref"), "{err}");
    // A type at a point: refused even after a screenshot.
    d.call("desktop_screenshot", json!({"app": FIXTURE})).unwrap();
    let err = d.call("desktop_act", json!({"app": FIXTURE, "steps": [{"action": "type", "x": 10, "y": 10, "text": "x"}]})).unwrap_err();
    assert!(err.contains("ref"), "{err}");
    let read = d.call("desktop_read", json!({"app": FIXTURE})).unwrap();
    assert!(read["tree"].as_str().unwrap().contains(r#"AXSecureTextField "Password" = """#), "{read}");
    // Click a plain field by ref, then type: lands there.
    let name = ref_of(&read, r#"AXTextField "Name""#);
    let act = d
        .call("desktop_act", json!({"app": FIXTURE, "steps": [{"action": "click", "ref": name}, {"action": "type", "text": "ab"}]}))
        .unwrap();
    assert_eq!(act["done"], 2, "{act}");
    assert!(act["diff"].as_str().unwrap().contains(r#""Hello, ab""#), "{act}");
}

#[test]
fn refused_chords_stay_refused_however_they_are_spelled() {
    let mut d = Driver::start();
    for chord in ["cmd+q+win", "cmd+s_pace", "cmd+t-a-b", "cmd+opt+e-s-c", "win+q"] {
        let err = d.call("desktop_act", json!({"app": FIXTURE, "steps": [{"action": "key", "keys": chord}]})).unwrap_err();
        assert!(err.contains(chord), "{chord}: {err}");
    }
}

#[test]
fn launch_takes_a_built_app_path_and_never_a_refused_app() {
    let mut d = Driver::start();
    for path in ["Baaz", "System Settings", "/Applications/System Settings.app", "/Applications/Keychain Access.app", "/tmp/x/Baaz.app"] {
        assert!(d.call("desktop_launch", json!({"path": path})).is_err(), "{path}");
    }
    let launched = d.call("desktop_launch", json!({"path": "/tmp/build/BaazFixture.app/"})).unwrap();
    assert_eq!(launched["bundle_id"], FIXTURE);
}

#[test]
fn a_ref_from_another_window_is_refused_by_name() {
    let mut d = Driver::start();
    let fixture = d.call("desktop_read", json!({"app": FIXTURE})).unwrap();
    let safari = d.call("desktop_read", json!({"app": "com.apple.Safari"})).unwrap();
    assert_ne!(fixture["snapshot"], safari["snapshot"], "one name, one window");
    let foreign = format!("{}:0", safari["snapshot"].as_str().unwrap());
    let act = d.call("desktop_act", json!({"app": FIXTURE, "steps": [{"action": "click", "ref": foreign}]})).unwrap();
    assert_eq!(act["done"], 0, "{act}");
    assert!(act["stopped"]["reason"].as_str().unwrap().contains("another window"), "{act}");
}

#[test]
fn refs_after_a_wait_come_from_its_snapshot() {
    let mut d = Driver::start();
    let read = d.call("desktop_read", json!({"app": FIXTURE})).unwrap();
    let old = ref_of(&read, "Increment");
    let waited = d.call("desktop_wait", json!({"app": FIXTURE, "text": "never there", "timeout_ms": 300})).unwrap();
    assert_eq!(waited["met"], false);
    let snapshot = waited["snapshot"].as_str().expect("a wait names its snapshot").to_owned();
    assert_ne!(Some(snapshot.as_str()), read["snapshot"].as_str());
    let act = d.call("desktop_act", json!({"app": FIXTURE, "steps": [{"action": "click", "ref": old}]})).unwrap();
    assert_eq!(act["done"], 0, "the read's refs are stale after the wait, by name: {act}");
    let index = old.split(':').nth(1).unwrap();
    let fresh = format!("{snapshot}:{index}");
    let act = d.call("desktop_act", json!({"app": FIXTURE, "steps": [{"action": "click", "ref": fresh}]})).unwrap();
    assert_eq!(act["done"], 1, "{act}");
    let err = d.call("desktop_wait", json!({"app": FIXTURE, "enabled": true, "timeout_ms": 100})).unwrap_err();
    assert!(err.contains("enabled"), "{err}");
}

#[test]
fn release_takes_a_pid_as_digits_and_a_bundle_id_in_any_case() {
    let mut d = Driver::start();
    d.call("desktop_read", json!({"app": FIXTURE})).unwrap();
    assert_eq!(d.call("desktop_release", json!({"app": "4242"})).unwrap()["released"], json!([FIXTURE]));
    d.call("desktop_read", json!({"app": FIXTURE})).unwrap();
    assert_eq!(d.call("desktop_release", json!({"app": "SH.BAAZ.FIXTURE"})).unwrap()["released"], json!([FIXTURE]));
}

#[test]
fn a_screenshot_carries_its_jpeg_and_pixels_need_one() {
    use base64::Engine;
    let mut d = Driver::start();
    let err = d.call("desktop_act", json!({"app": FIXTURE, "steps": [{"action": "click", "x": 5, "y": 5}]})).unwrap_err();
    assert!(err.contains("screenshot"), "{err}");
    let shot = d.call("desktop_screenshot", json!({"app": FIXTURE})).unwrap();
    let bytes = base64::engine::general_purpose::STANDARD.decode(shot["image_base64"].as_str().unwrap()).unwrap();
    assert_eq!(bytes, std::fs::read(shot["path"].as_str().unwrap()).unwrap(), "the kept file is the image sent");
    let act = d.call("desktop_act", json!({"app": FIXTURE, "steps": [{"action": "click", "x": 5, "y": 5}]})).unwrap();
    assert_eq!(act["done"], 1, "{act}");
    let err = d.call("desktop_screenshot", json!({"app": FIXTURE, "ref": "s1:1"})).unwrap_err();
    assert!(err.contains("crop"), "{err}");
}

#[test]
fn an_app_that_claims_http_is_read_only() {
    let mut d = Driver::start();
    let apps = d.call("desktop_apps", json!({})).unwrap();
    let vivaldi = apps.as_array().unwrap().iter().find(|a| a["bundle_id"] == "com.vivaldi.Vivaldi").unwrap();
    assert_eq!(vivaldi["tier"], "read");
}

/// A stop line, written while an act runs, ends it at its next step: the
/// child reads its input on its own thread.
#[test]
fn a_stop_line_ends_a_running_act() {
    use std::io::Write;
    let mut d = Driver::start();
    let read = d.call("desktop_read", json!({"app": FIXTURE})).unwrap();
    let increment = ref_of(&read, "Increment");
    let mut steps = vec![json!({"action": "click", "ref": increment})];
    steps.extend((0..9).map(|_| json!({"action": "wait", "ms": 100})));
    let started = std::time::Instant::now();
    let id = d.send("desktop_act", json!({"app": FIXTURE, "steps": steps}));
    std::thread::sleep(std::time::Duration::from_millis(250));
    d.stdin.write_all(desktop_core::wire::stop_line("session-a").as_bytes()).unwrap();
    d.stdin.flush().unwrap();
    let act = read_reply(&mut d.stdout, id).unwrap();
    let done = act["done"].as_u64().unwrap();
    assert!((1..10).contains(&done), "{act}");
    assert_eq!(act["stopped"]["reason"], desktop_core::server::STOPPED_BY_PERSON);
    assert!(started.elapsed() < std::time::Duration::from_millis(800), "{:?}", started.elapsed());
    // The stop line answers nothing: the next reply is the next call's.
    d.call(desktop_core::wire::END_SESSION, json!({})).unwrap();
    let again = d.call("desktop_read", json!({"app": FIXTURE})).unwrap();
    assert!(again["tree"].as_str().unwrap().contains("Count: 1"), "{again}");
}

/// `baaz-desktop replay <run.jsonl>` acts a logged run again on a fresh
/// app and prints how far it got.
#[test]
fn a_logged_run_replays_from_the_command_line() {
    let mut d = Driver::start();
    let read = d.call("desktop_read", json!({"app": FIXTURE})).unwrap();
    let steps = json!([
        {"action": "click", "ref": ref_of(&read, "Increment")},
        {"action": "click", "ref": ref_of(&read, "Increment")},
        {"action": "menu", "menu": ["Colour", "Blue"]},
        {"action": "type", "ref": ref_of(&read, "Name"), "text": "Baaz"},
    ]);
    let act = d.call("desktop_act", json!({"app": FIXTURE, "steps": steps})).unwrap();
    let log = act["logged"]["log"].as_str().expect("a run log").to_owned();
    let out = Command::new(env!("CARGO_BIN_EXE_baaz-desktop")).args(["replay", "--scripted", &log]).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let replayed: Value = serde_json::from_slice(&out.stdout).unwrap();
    // The log keeps how much was typed, never what: the replay stops there.
    assert_eq!(replayed["done"], 3, "{replayed}");
    assert_eq!(replayed["of"], 4, "{replayed}");
    assert!(replayed["stopped"]["reason"].as_str().unwrap().contains("type it again by hand"), "{replayed}");
    assert!(!std::fs::read_to_string(&log).unwrap().contains("Baaz\""), "the typed text is not in the log");
}
