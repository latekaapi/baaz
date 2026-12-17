//! Live checks of the real driver against BaazFixture.app. All ignored:
//! they need the signed spike app (`scripts/desktop-spike.sh`) and, for
//! all but the first, its Accessibility and Screen Recording grant.
//!
//! The spike is launched with `open -g -n -W` on its explicit path and
//! driven over files (`--stdin`/`--stdout`), so macOS asks about the
//! spike .app and never about the shell running these tests.
//!
//! ```text
//! DESKTOP_SPIKE_APP=<path>/BaazDesktopSpike.app \
//!   cargo test --test spike_live -- --ignored --test-threads=1 <name>
//! ```
//!
//! Run `spike_starts_untrusted` once before the grant: if it fails, the
//! launch chain hands the spike someone else's permission. Check that
//! HIDIdleTime is over 120 s before the input test.

use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

const FIXTURE: &str = "sh.baaz.fixture";

fn spike() -> PathBuf {
    let path = PathBuf::from(std::env::var("DESKTOP_SPIKE_APP").expect("DESKTOP_SPIKE_APP names the spike .app"));
    assert!(path.join("Contents/MacOS/BaazDesktopSpike").exists(), "no spike at {}", path.display());
    path
}

fn scratch(name: &str) -> PathBuf {
    let tag = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let dir = std::env::temp_dir().join(format!("baaz-spike-{name}-{}-{tag}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Runs the spike once with `args`, feeding it `stdin` and returning
/// (stdout, stderr).
fn run_spike(dir: &Path, stdin: &str, args: &[&str]) -> (String, String) {
    let (input, out, err) = (dir.join("in.ndjson"), dir.join("out.ndjson"), dir.join("err.txt"));
    std::fs::write(&input, stdin).unwrap();
    // `open --stdout/--stderr` append to an existing file.
    let _ = (std::fs::remove_file(&out), std::fs::remove_file(&err));
    let status = Command::new("/usr/bin/open")
        .args(["-g", "-n", "-W", "--stdin"])
        .arg(&input)
        .arg("--stdout")
        .arg(&out)
        .arg("--stderr")
        .arg(&err)
        .arg(spike())
        .arg("--args")
        .args(args)
        .status()
        .expect("open");
    assert!(status.success(), "open failed");
    (std::fs::read_to_string(out).unwrap_or_default(), std::fs::read_to_string(err).unwrap_or_default())
}

/// Sends `calls` (tool, params) in one spike run; returns each reply's
/// `ok` value (or panics on an `err`) and each call's milliseconds.
fn drive(dir: &Path, calls: &[(&str, Value)]) -> (Vec<Value>, Vec<u64>) {
    let mut input = String::new();
    for (i, (tool, params)) in calls.iter().enumerate() {
        input.push_str(&json!({"id": i + 1, "session": "spike", "tool": tool, "params": params, "allow": {"apps": [FIXTURE], "press": true}}).to_string());
        input.push('\n');
    }
    let runs = dir.join("runs");
    let (out, err) = run_spike(dir, &input, &["serve", "--timings", "--runs", runs.to_str().unwrap()]);
    let replies: Vec<Value> = out
        .lines()
        .map(|l| {
            let reply: Value = serde_json::from_str(l).unwrap();
            assert!(reply.get("err").is_none(), "{reply}\n{err}");
            reply["ok"].clone()
        })
        .collect();
    assert_eq!(replies.len(), calls.len(), "replies\n{out}\n{err}");
    let ms = err.lines().filter_map(|l| l.strip_prefix("timing ")).filter_map(|l| l.rsplit(' ').next()?.parse().ok()).collect();
    (replies, ms)
}

struct Fixture {
    exe: PathBuf,
    state: PathBuf,
}

impl Fixture {
    fn start(dir: &Path) -> Fixture {
        Fixture::start_with(dir, &[])
    }

    fn start_with(dir: &Path, extra: &[&str]) -> Fixture {
        let built = Command::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../scripts/desktop-fixture.sh")).output().unwrap();
        assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
        let app = PathBuf::from(String::from_utf8(built.stdout).unwrap().trim());
        let state = dir.join("state.json");
        let status =
            Command::new("/usr/bin/open").args(["-g", "-n"]).arg(&app).arg("--args").arg("--state").arg(&state).args(extra).status().unwrap();
        assert!(status.success());
        for _ in 0..50 {
            if state.exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        assert!(state.exists(), "fixture never wrote its state");
        Fixture { exe: app.join("Contents/MacOS/BaazFixture"), state }
    }

    fn state(&self) -> Value {
        serde_json::from_str(&std::fs::read_to_string(&self.state).unwrap()).unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = Command::new("/usr/bin/pkill").arg("-f").arg(&self.exe).status();
    }
}

fn ref_of(read: &Value, needle: &str) -> String {
    let snapshot = read["snapshot"].as_str().unwrap();
    let line = read["tree"].as_str().unwrap().lines().find(|l| l.contains(needle)).unwrap_or_else(|| panic!("{needle} in {read}"));
    let index = line.trim_start().trim_start_matches('[').split(']').next().unwrap();
    format!("{snapshot}:{index}")
}

fn median(mut v: Vec<u64>) -> u64 {
    v.sort_unstable();
    v[v.len() / 2]
}

fn frontmost() -> String {
    let front = Command::new("/usr/bin/lsappinfo").arg("front").output().unwrap();
    let asn = String::from_utf8_lossy(&front.stdout).trim().to_string();
    let info = Command::new("/usr/bin/lsappinfo").args(["info", "-only", "bundleid", &asn]).output().unwrap();
    String::from_utf8_lossy(&info.stdout).trim().to_string()
}

fn pointer() -> String {
    let out = Command::new("/usr/bin/swift")
        .args(["-e", "import CoreGraphics; let p = CGEvent(source: nil)!.location; print(p.x, p.y)"])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[test]
#[ignore = "needs the signed spike app; run once BEFORE its grant"]
fn spike_starts_untrusted() {
    let dir = scratch("untrusted");
    let (out, err) = run_spike(&dir, "", &["permissions"]);
    let status: Value = serde_json::from_str(out.trim()).unwrap_or_else(|_| panic!("{out}\n{err}"));
    assert_eq!(status, json!({"accessibility": false, "screen_recording": false}), "launch chain lends the spike a grant");
}

#[test]
#[ignore = "needs the spike app's Accessibility and Screen Recording grant"]
fn spike_reads_fixture() {
    let dir = scratch("reads");
    println!("scratch {}", dir.display());
    let fixture = Fixture::start(&dir);
    let mut calls: Vec<(&str, Value)> = (0..20).map(|_| ("desktop_read", json!({"app": FIXTURE}))).collect();
    calls.push(("desktop_windows", json!({"app": FIXTURE})));
    calls.push(("desktop_screenshot", json!({"app": FIXTURE})));
    let (replies, ms) = drive(&dir, &calls);

    let tree = replies[19]["tree"].as_str().unwrap();
    for control in ["Increment", "Count", "Name", "Hello", "Enabled", "Colour", "Delete all", "Password", "Rows"] {
        assert!(tree.contains(control), "{control} missing from\n{tree}");
    }
    let reads = ms[..20].to_vec();

    let window = &replies[20][0];
    let shot = &replies[21];
    let (w, h) = (window["frame"][2].as_f64().unwrap(), window["frame"][3].as_f64().unwrap());
    let (sw, sh) = (shot["width"].as_f64().unwrap(), shot["height"].as_f64().unwrap());
    // Same shape as the window (a capture is resized to 1280 on its long edge at most).
    assert!(((sw / sh) - (w / h)).abs() < 0.02, "shot {sw}x{sh} vs window {w}x{h}");
    assert!(Path::new(shot["path"].as_str().unwrap()).exists());
    let _ = fixture.state();
    println!("read ms {reads:?} median {}; shot {}", median(reads.clone()), shot["path"]);
    // Last, so a slow run still reports the checks above.
    assert!(median(reads.clone()) <= 300, "read median over 300 ms: {reads:?}");
}

#[test]
#[ignore = "needs the spike app's grant and HIDIdleTime over 120 s"]
fn spike_background_input() {
    let dir = scratch("input");
    println!("scratch {}", dir.display());
    let fixture = Fixture::start(&dir);
    let (first, _) = drive(&dir, &[("desktop_read", json!({"app": FIXTURE}))]);
    let read = &first[0];
    let (increment, name) = (ref_of(read, "\"Increment\""), ref_of(read, "\"Name\""));
    // A new spike run starts a new session; reads again before acting.
    let mut steps: Vec<Value> = (0..20).map(|_| json!({"action": "click", "ref": "INC"})).collect();
    steps.push(json!({"action": "type", "ref": "NAME", "text": "abc"}));
    let steps = serde_json::to_string(&steps).unwrap().replace("INC", &increment).replace("NAME", &name);

    let (front, at) = (frontmost(), pointer());
    let (replies, _) = drive(
        &dir,
        &[("desktop_read", json!({"app": FIXTURE})), ("desktop_act", json!({"app": FIXTURE, "steps": serde_json::from_str::<Value>(&steps).unwrap()}))],
    );
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(frontmost(), front, "the frontmost app changed");
    assert_eq!(pointer(), at, "the pointer moved");
    assert_eq!(replies[1]["delivery"], "background", "{}", replies[1]);
    let state = fixture.state();
    assert_eq!(state["count"], 20, "{state}");
    assert_eq!(state["name"], "abc", "{state}");
}

/// A held app that brings itself to the front is put back at once: the
/// fixture activates itself during an act's wait, and the app that was in
/// front is in front again within 500 ms. (That a switch the person makes
/// is never undone is checked by hand: it needs real input.)
#[test]
#[ignore = "needs the spike app's grant and HIDIdleTime over 120 s"]
fn spike_focus_guard_puts_the_front_app_back() {
    let dir = scratch("guard");
    let fixture = Fixture::start_with(&dir, &["--self-activate", "3"]);
    let front = frontmost();
    assert_ne!(front, FIXTURE, "start with another app in front");
    let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let sampler = std::thread::spawn({
        let done = done.clone();
        move || {
            let (mut longest, mut since) = (Duration::ZERO, None::<std::time::Instant>);
            while !done.load(std::sync::atomic::Ordering::Relaxed) {
                let ahead = frontmost() == FIXTURE;
                match (ahead, since) {
                    (true, None) => since = Some(std::time::Instant::now()),
                    (false, Some(at)) => {
                        longest = longest.max(at.elapsed());
                        since = None;
                    }
                    _ => {}
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            since.map_or(longest, |at| longest.max(at.elapsed()))
        }
    });
    let (replies, _) = drive(
        &dir,
        &[("desktop_read", json!({"app": FIXTURE})), ("desktop_act", json!({"app": FIXTURE, "steps": [{"action": "wait", "ms": 5000}]}))],
    );
    done.store(true, std::sync::atomic::Ordering::Relaxed);
    let longest = sampler.join().unwrap();
    assert_eq!(replies[1]["done"], 1, "{}", replies[1]);
    assert_eq!(frontmost(), front, "the person's app is in front again");
    assert!(longest <= Duration::from_millis(500), "the fixture stayed in front {longest:?}");
    drop(fixture);
}

/// A recorded run replays to the same end state: six steps on the fixture,
/// the fixture relaunched, `replay` on the run log, and the state the
/// fixture writes is the same.
#[test]
#[ignore = "needs the spike app's grant and HIDIdleTime over 120 s"]
fn spike_run_replays_to_the_same_end_state() {
    let dir = scratch("replay");
    let first = Fixture::start(&dir);
    let (read, _) = drive(&dir, &[("desktop_read", json!({"app": FIXTURE}))]);
    let read = &read[0];
    let steps = json!([
        {"action": "click", "ref": ref_of(read, "\"Increment\"")},
        {"action": "click", "ref": ref_of(read, "\"Increment\"")},
        {"action": "click", "ref": ref_of(read, "\"Increment\"")},
        {"action": "type", "ref": ref_of(read, "\"Name\""), "text": "Baaz"},
        {"action": "click", "ref": ref_of(read, "\"Enabled\"")},
        {"action": "menu", "menu": ["Colour", "Blue"]},
    ]);
    // A new spike run is a new session: read again, then act on its refs.
    let steps = serde_json::to_string(&steps).unwrap();
    let (replies, _) = drive(
        &dir,
        &[("desktop_read", json!({"app": FIXTURE})), ("desktop_act", json!({"app": FIXTURE, "steps": serde_json::from_str::<Value>(&steps).unwrap()}))],
    );
    assert_eq!(replies[1]["done"], 6, "{}", replies[1]);
    let log = replies[1]["logged"]["log"].as_str().expect("a run log").to_owned();
    std::thread::sleep(Duration::from_millis(300));
    let recorded = first.state();
    drop(first);
    std::thread::sleep(Duration::from_millis(500));

    let replay_dir = scratch("replay-again");
    let second = Fixture::start(&replay_dir);
    let runs = replay_dir.join("runs");
    let (out, err) = run_spike(&replay_dir, "", &["replay", "--runs", runs.to_str().unwrap(), &log]);
    let replayed: Value = serde_json::from_str(out.trim()).unwrap_or_else(|_| panic!("{out}\n{err}"));
    assert_eq!(replayed["done"], 6, "{replayed}\n{err}");
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(second.state(), recorded, "the same end state");
}
