//! The fixture app's own test: it builds, clicks its own controls in-process
//! (no TCC, no window shown, never activates) and writes the state it reached.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().expect("repo root")
}

/// Builds `BaazFixture.app` with the repo script (once per test binary: the
/// tests run in parallel) and returns its executable.
fn built_fixture() -> PathBuf {
    static BUILT: OnceLock<PathBuf> = OnceLock::new();
    BUILT.get_or_init(build_fixture).clone()
}

fn build_fixture() -> PathBuf {
    let root = repo_root();
    let out = Command::new("/bin/bash")
        .arg(root.join("scripts/desktop-fixture.sh"))
        .current_dir(&root)
        .output()
        .expect("run scripts/desktop-fixture.sh");
    assert!(
        out.status.success(),
        "desktop-fixture.sh failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let app = String::from_utf8_lossy(&out.stdout).trim().lines().last().unwrap_or_default().to_owned();
    let exe = Path::new(&app).join("Contents/MacOS/BaazFixture");
    assert!(exe.is_file(), "the script printed {app:?}, which holds no executable");
    exe
}

#[test]
fn self_test_writes_the_state_it_reached() {
    let exe = built_fixture();
    let state = std::env::temp_dir().join(format!("baaz-fixture-{}.json", std::process::id()));
    let _ = std::fs::remove_file(&state);
    let out = Command::new(&exe)
        .arg("--self-test")
        .arg("--state")
        .arg(&state)
        .output()
        .expect("run the fixture");
    assert!(
        out.status.success(),
        "self-test failed: {}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&state).expect("state file written")).expect("state is JSON");
    let _ = std::fs::remove_file(&state);
    assert_eq!(
        json,
        serde_json::json!({
            "count": 3,
            "name": "Baaz",
            "enabled": true,
            "colour": "Blue",
            "deleted": true,
            "alerts": 1,
            "password_len": 4,
        })
    );
}

#[test]
fn the_bundle_names_the_fixture_and_is_a_normal_app() {
    let exe = built_fixture();
    let plist = exe.parent().and_then(Path::parent).expect("Contents").join("Info.plist");
    let text = std::fs::read_to_string(&plist).expect("Info.plist");
    assert!(text.contains("<string>sh.baaz.fixture</string>"), "bundle id");
    assert!(!text.contains("LSUIElement"), "a windowed app, not an agent app");
}
