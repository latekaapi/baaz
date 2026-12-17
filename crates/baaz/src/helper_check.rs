//! The helpers Baaz starts as itself are checked against Baaz's own seal
//! first.
//!
//! `baaz-desktop` (the desktop driver) and `mcp-bridge` (a terminal tab's
//! trampoline, for the moment before it disclaims) run on the person's
//! grants for Baaz, from `Contents/MacOS` inside the app, a folder the
//! person's own user (an agent's commands among them) can write. Before
//! either starts, Baaz verifies its own bundle once (`codesign --verify
//! --strict`, which checks the seal against Baaz's running signature), reads
//! the requirement the seal recorded for the helper (the signing identity for
//! a signed build, the exact code hash for an ad hoc one) and verifies the
//! helper on disk against it. A swapped binary fails and does not start.
//!
//! A run outside an app bundle (`cargo run`, the tests) has no seal: a build
//! with the probe skips the check there, one without refuses.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

/// The helpers Baaz starts as itself, as the seal names them.
const HELPERS: &[&str] = &["MacOS/mcp-bridge", "MacOS/baaz-desktop"];

/// What a verified bundle's seal says about its helpers.
#[derive(Debug, Clone)]
struct Seal {
    contents: PathBuf,
    requirements: HashMap<&'static str, String>,
}

/// The `.app` this process runs from, when it runs from one.
fn own_app() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?.canonicalize().ok()?;
    let macos = exe.parent()?;
    let contents = macos.parent()?;
    let app = contents.parent()?;
    (macos.file_name()? == "MacOS" && contents.file_name()? == "Contents" && app.extension()? == "app").then(|| app.to_path_buf())
}

fn run(command: &mut Command) -> Result<std::process::Output, String> {
    provider_runtime::run::output(command).map_err(|e| format!("codesign could not run: {e}"))
}

/// Verifies `app` and reads its seal's requirement for each helper.
fn seal_of(app: &Path) -> Result<Seal, String> {
    let verified = run(Command::new("/usr/bin/codesign").args(["--verify", "--strict"]).arg(app))?;
    if !verified.status.success() {
        return Err(format!("Baaz's own signature does not verify: {}", String::from_utf8_lossy(&verified.stderr).trim()));
    }
    let resources = app.join("Contents/_CodeSignature/CodeResources");
    let mut requirements = HashMap::new();
    for helper in HELPERS {
        let read = run(Command::new("/usr/bin/plutil").args(["-extract", &format!("files2.{helper}.requirement"), "raw", "-o", "-"]).arg(&resources))?;
        if read.status.success() {
            requirements.insert(*helper, String::from_utf8_lossy(&read.stdout).trim().to_owned());
        }
    }
    Ok(Seal { contents: app.join("Contents"), requirements })
}

/// Whether `helper` is the one `seal` recorded, unchanged.
fn matches_seal(seal: &Seal, helper: &Path) -> Result<(), String> {
    let name = helper.display();
    let relative = helper.strip_prefix(&seal.contents).ok().and_then(|rel| rel.to_str()).ok_or_else(|| format!("{name} is not one of Baaz's own helpers"))?;
    let requirement = HELPERS.iter().find(|h| **h == relative).and_then(|h| seal.requirements.get(h)).ok_or_else(|| format!("Baaz's seal names no helper {relative}"))?;
    let checked = run(Command::new("/usr/bin/codesign").args(["--verify", "--strict", &format!("-R={requirement}")]).arg(helper))?;
    if checked.status.success() {
        Ok(())
    } else {
        Err(format!("{name} is not the helper Baaz was signed with, so it was not started"))
    }
}

/// Verifies `helper` before Baaz starts it as itself. `Err` says why it must
/// not start.
pub(crate) fn verify(helper: &Path) -> Result<(), String> {
    static SEAL: OnceLock<Option<Result<Seal, String>>> = OnceLock::new();
    let seal = SEAL.get_or_init(|| own_app().map(|app| seal_of(&app)));
    match seal {
        Some(Ok(seal)) => matches_seal(seal, &helper.canonicalize().map_err(|e| format!("{}: {e}", helper.display()))?),
        Some(Err(error)) => Err(error.clone()),
        None if cfg!(feature = "probe") => Ok(()),
        None => Err("Baaz is not running from its app, so it starts no helper as itself".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sign(path: &Path) {
        let out = Command::new("/usr/bin/codesign").args(["--force", "--sign", "-"]).arg(path).output().expect("codesign");
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    }

    /// An ad hoc app of system binary copies: its seal records each
    /// helper's code hash, so the helper as signed passes and a swapped one,
    /// signed or not, fails.
    #[test]
    fn a_swapped_helper_fails_the_seal() {
        let dir = std::env::temp_dir().join(format!("baaz-helper-check-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let app = dir.join("Fake.app");
        let macos = app.join("Contents/MacOS");
        std::fs::create_dir_all(&macos).unwrap();
        std::fs::write(
            app.join("Contents/Info.plist"),
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\"><dict><key>CFBundleIdentifier</key><string>sh.baaz.helpertest</string><key>CFBundleExecutable</key><string>Fake</string></dict></plist>\n",
        )
        .unwrap();
        for (name, from) in [("Fake", "/usr/bin/true"), ("mcp-bridge", "/usr/bin/true"), ("baaz-desktop", "/usr/bin/false")] {
            std::fs::copy(from, macos.join(name)).unwrap();
        }
        sign(&macos.join("mcp-bridge"));
        sign(&macos.join("baaz-desktop"));
        sign(&app);
        let app = app.canonicalize().unwrap();
        let seal = seal_of(&app).expect("the app verifies");
        let bridge = app.join("Contents/MacOS/mcp-bridge");
        let driver = app.join("Contents/MacOS/baaz-desktop");
        assert_eq!(matches_seal(&seal, &bridge), Ok(()));
        assert_eq!(matches_seal(&seal, &driver), Ok(()));
        // Not a helper the seal names.
        assert!(matches_seal(&seal, &app.join("Contents/MacOS/Fake")).is_err());
        assert!(matches_seal(&seal, Path::new("/usr/bin/true")).is_err());
        // Swapped for another binary, signed ad hoc like the original.
        std::fs::remove_file(&driver).unwrap();
        std::fs::copy("/usr/bin/true", &driver).unwrap();
        sign(&driver);
        assert!(matches_seal(&seal, &driver).unwrap_err().contains("not the helper Baaz was signed with"));
        // Swapped unsigned (a script).
        std::fs::remove_file(&bridge).unwrap();
        std::fs::write(&bridge, "#!/bin/sh\nexit 0\n").unwrap();
        assert!(matches_seal(&seal, &bridge).is_err());
        // The bundle itself no longer verifies once its helpers changed.
        assert!(seal_of(&app).is_err());
        std::fs::remove_dir_all(&dir).ok();
    }
}
