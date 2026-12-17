//! Whether this `serve` was started by Baaz, the way Baaz starts it.
//!
//! The driver acts on what the person granted Baaz, so nothing else may run
//! it as a server: not a shell, not an agent's command, not a copy of Baaz's
//! own children. Baaz spawns it directly, keeping it on Baaz's grants.
//! `serve` refuses unless its parent runs the Baaz executable beside this
//! binary and macOS counts this process as that parent's (its responsibility
//! was not disclaimed). Everything Baaz starts other than the driver runs
//! disclaimed, so a driver started from one of those would act on no grants
//! at all; one started by anything else has another parent.

use std::path::{Path, PathBuf};

/// The facts the check reads from the system, gathered by [`facts`].
pub struct Facts {
    pub parent: i32,
    pub parent_exe: Option<PathBuf>,
    pub own_exe: Option<PathBuf>,
    /// The pid macOS holds responsible for this process.
    pub responsible: Option<i32>,
}

/// The executable names Baaz goes by: the bundle's and the dev build's.
const BAAZ_NAMES: [&str; 2] = ["Baaz", "baaz"];

/// The spike app's executable (`scripts/desktop-spike.sh`): the driver as an
/// app of its own, on its own grants, for the live tests.
const SPIKE: &str = "BaazDesktopSpike";

/// Baaz's pid when the launch is Baaz's (`None` for the spike app, which
/// answers as itself); why not, otherwise.
pub fn check(facts: &Facts) -> Result<Option<i32>, String> {
    const NOT: &str = "baaz-desktop serves Baaz only, started by Baaz";
    let own_pid = std::process::id() as i32;
    let spike = facts.own_exe.as_deref().and_then(Path::file_name).is_some_and(|name| name == SPIKE);
    if spike && facts.responsible == Some(own_pid) {
        return Ok(None);
    }
    let (Some(parent_exe), Some(own_exe)) = (&facts.parent_exe, &facts.own_exe) else {
        return Err(format!("{NOT}: the parent's executable cannot be read"));
    };
    let beside = |name: &str| own_exe.parent().map(|dir| dir.join(name));
    if !BAAZ_NAMES.iter().filter_map(|name| beside(name)).any(|baaz| same_file(&baaz, parent_exe)) {
        return Err(format!("{NOT}: its parent is not the Baaz beside it"));
    }
    if facts.responsible != Some(facts.parent) {
        return Err(format!("{NOT}: macOS does not count it as Baaz's (it was started disclaimed)"));
    }
    Ok(Some(facts.parent))
}

fn same_file(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

extern "C" {
    // libSystem (macOS 10.14+), private: no header ships it.
    fn responsibility_get_pid_responsible_for_pid(pid: libc::pid_t) -> libc::pid_t;
}

/// The executable `pid` runs.
fn exe_of(pid: i32) -> Option<PathBuf> {
    let mut buf = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: `buf` is writable for the size passed.
    let n = unsafe { libc::proc_pidpath(pid, buf.as_mut_ptr().cast(), buf.len() as u32) };
    (n > 0).then(|| PathBuf::from(String::from_utf8_lossy(&buf[..n as usize]).into_owned()))
}

/// The parent, its executable, this executable and who macOS holds
/// responsible for this process.
pub fn facts() -> Facts {
    let parent = std::os::unix::process::parent_id() as i32;
    // SAFETY: plain queries by pid.
    let responsible = unsafe { responsibility_get_pid_responsible_for_pid(std::process::id() as libc::pid_t) };
    Facts { parent, parent_exe: exe_of(parent), own_exe: std::env::current_exe().ok(), responsible: (responsible > 0).then_some(responsible) }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A folder with a `Baaz` and a `baaz-desktop` side by side.
    fn bundle() -> (PathBuf, PathBuf, PathBuf) {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("baaz-launched-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (baaz, driver) = (dir.join("Baaz"), dir.join("baaz-desktop"));
        std::fs::write(&baaz, b"").unwrap();
        std::fs::write(&driver, b"").unwrap();
        (dir, baaz, driver)
    }

    fn facts(parent_exe: &Path, own_exe: &Path, responsible: i32) -> Facts {
        Facts { parent: 500, parent_exe: Some(parent_exe.into()), own_exe: Some(own_exe.into()), responsible: Some(responsible) }
    }

    #[test]
    fn baaz_starting_it_as_baaz_does_is_served() {
        let (_dir, baaz, driver) = bundle();
        assert_eq!(check(&facts(&baaz, &driver, 500)), Ok(Some(500)));
    }

    #[test]
    fn the_spike_app_answers_as_itself_and_needs_no_baaz() {
        let (dir, _baaz, _driver) = bundle();
        let launchd = dir.join("launchd");
        let spike = dir.join(SPIKE);
        let own = std::process::id() as i32;
        assert_eq!(check(&facts(&launchd, &spike, own)), Ok(None));
        // The same binary under the driver's own name gets no such pass.
        let driver = dir.join("baaz-desktop");
        assert!(check(&facts(&launchd, &driver, own)).is_err());
        // Nor does the spike while it would act on someone else's grants.
        assert!(check(&facts(&launchd, &spike, 500)).is_err());
    }

    #[test]
    fn anything_else_is_refused() {
        let (dir, baaz, driver) = bundle();
        let shell = dir.join("zsh");
        std::fs::write(&shell, b"").unwrap();
        let elsewhere = dir.join("other");
        std::fs::create_dir_all(&elsewhere).unwrap();
        let other_baaz = elsewhere.join("Baaz");
        std::fs::write(&other_baaz, b"").unwrap();
        let cases = [
            ("a shell for a parent", facts(&shell, &driver, 500)),
            ("a Baaz that is not the one beside it", facts(&other_baaz, &driver, 500)),
            ("disclaimed", facts(&baaz, &driver, 777)),
        ];
        for (case, facts) in cases {
            let refused = check(&facts).expect_err(case);
            assert!(refused.starts_with("baaz-desktop serves Baaz only"), "{case}: {refused}");
        }
    }

}
