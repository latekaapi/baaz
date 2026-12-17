//! `scripts/sign-local.sh` signs every process of a local build with the
//! hardened runtime, so a launch with `DYLD_*` in its environment loads no
//! code into an app that holds the person's grants. Ad hoc here (no signing
//! identity), on a small app made of copies of system binaries; an ad hoc
//! build drops the desktop driver, since it must turn library validation off.

use std::path::Path;
use std::process::Command;

fn copy_binary(from: &str, to: &Path) {
    std::fs::copy(from, to).expect("copy a binary");
}

#[test]
fn a_local_build_is_signed_with_the_hardened_runtime() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let dir = std::env::temp_dir().join(format!("baaz-sign-local-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let app = dir.join("Fake.app");
    let macos = app.join("Contents/MacOS");
    let helper = app.join("Contents/Frameworks/Fake Helper (Renderer).app/Contents/MacOS");
    std::fs::create_dir_all(&macos).unwrap();
    std::fs::create_dir_all(&helper).unwrap();
    let plist = |id: &str, exe: &str| {
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\"><dict><key>CFBundleIdentifier</key><string>{id}</string><key>CFBundleExecutable</key><string>{exe}</string></dict></plist>\n"
        )
    };
    std::fs::write(app.join("Contents/Info.plist"), plist("sh.baaz.signtest", "Fake")).unwrap();
    std::fs::write(helper.parent().unwrap().join("Info.plist"), plist("sh.baaz.signtest.helper", "Fake Helper (Renderer)")).unwrap();
    copy_binary("/usr/bin/true", &macos.join("Fake"));
    copy_binary("/usr/bin/true", &macos.join("mcp-bridge"));
    copy_binary("/usr/bin/true", &macos.join("baaz-desktop"));
    copy_binary("/usr/bin/true", &helper.join("Fake Helper (Renderer)"));
    let out = Command::new("bash")
        .arg(root.join("scripts/sign-local.sh"))
        .arg(&app)
        .env_remove("BAAZ_SIGN_IDENTITY")
        .output()
        .expect("runs");
    assert!(out.status.success(), "sign-local failed: {}", String::from_utf8_lossy(&out.stderr));
    for binary in [macos.join("Fake"), macos.join("mcp-bridge"), helper.join("Fake Helper (Renderer)")] {
        let shown = Command::new("codesign").arg("-dv").arg(&binary).output().expect("codesign");
        let text = String::from_utf8_lossy(&shown.stderr);
        assert!(text.lines().any(|line| line.contains("flags=") && line.contains("runtime")), "{}: {text}", binary.display());
    }
    let grants = Command::new("codesign").args(["-d", "--entitlements", "-", "--xml"]).arg(helper.parent().unwrap().parent().unwrap()).output().expect("codesign");
    assert!(String::from_utf8_lossy(&grants.stdout).contains("com.apple.security.cs.allow-jit"), "the renderer keeps its JIT");
    // Ad hoc code has no team for the bundled browser to match, so an ad
    // hoc build loads it only with library validation off; such a build
    // must not carry the desktop driver, which runs on the person's grants.
    assert!(String::from_utf8_lossy(&grants.stdout).contains("com.apple.security.cs.disable-library-validation"), "the ad hoc exception");
    assert!(!macos.join("baaz-desktop").exists(), "an ad hoc build carries no desktop driver");
    assert!(String::from_utf8_lossy(&out.stderr).contains("BAAZ_SIGN_IDENTITY"), "and says how to keep it");
    std::fs::remove_dir_all(&dir).ok();
}
