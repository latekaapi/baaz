//! Terminal shells that answer to macOS's privacy checks as themselves.
//!
//! The pty library forks its child, and a forked child keeps what the person
//! granted Baaz (Accessibility, Screen Recording, Automation): every command
//! typed or run in a tab, an agent's among them, would count as Baaz. So a
//! tab's shell starts through `mcp-bridge`'s trampoline instead: the pty runs
//! the bridge by its own absolute path, as the shell's launcher, with the
//! shell's arguments and integration (picked by the shell's name). The
//! trampoline spawns the real shell, named in [`PROGRAM_ENV`], with its
//! responsibility disclaimed. No link or copy stands in for the bridge, so
//! there is nothing the person's own user (an agent's commands among them)
//! could swap between Baaz's choice and the exec. Every shell spawn goes
//! through [`spawn`]: a ratchet test holds the code to it.

use std::io;
use std::path::Path;

use aui_terminal::{Pty, PtyConfig};

/// The trampoline's variable naming the real shell (`mcp_bridge::disclaim::PROGRAM_ENV`).
pub(crate) const PROGRAM_ENV: &str = "BAAZ_DISCLAIM_PROGRAM";

/// When no shell is named, the pty library's own default.
const DEFAULT_SHELL: &str = "/bin/zsh";

/// The person's login shell, as the pty library picks it.
fn login_shell() -> String {
    std::env::var("SHELL").ok().filter(|shell| !shell.is_empty()).unwrap_or_else(|| DEFAULT_SHELL.to_owned())
}

/// A login-shell config for `cwd` that starts `shell` through the
/// trampoline at `bridge`. `Err` when the bridge is missing: then no shell
/// starts at all, rather than one that counts as Baaz.
fn config_for(shell: &str, bridge: &Path, cwd: &Path) -> io::Result<PtyConfig> {
    if !bridge.is_absolute() || !bridge.is_file() {
        return Err(io::Error::new(io::ErrorKind::NotFound, format!("the terminal helper is missing ({})", bridge.display())));
    }
    Ok(PtyConfig::new(shell, cwd).with_launcher(bridge).with_env(PROGRAM_ENV, shell))
}

/// A login-shell config for `cwd` that starts through the trampoline.
pub(crate) fn login_config(cwd: &Path) -> io::Result<PtyConfig> {
    let bridge = baaz_core::terminal_relay::bridge_path();
    // The trampoline runs as Baaz until it disclaims: only the bridge Baaz
    // was signed with.
    crate::helper_check::verify(&bridge).map_err(|reason| io::Error::new(io::ErrorKind::PermissionDenied, reason))?;
    config_for(&login_shell(), &bridge, cwd)
}

/// Start `config`'s shell in `pty`. Returns the pid of the shell itself —
/// the trampoline's child when `through_trampoline` — whose foreground group
/// tells a running command from an idle prompt.
pub(crate) fn spawn(pty: &mut Pty, config: &PtyConfig, through_trampoline: bool) -> io::Result<Option<u32>> {
    pty.spawn_config(config)?;
    let Some(pid) = pty.child_pid() else { return Ok(None) };
    if !through_trampoline {
        return Ok(Some(pid));
    }
    Ok(Some(child_of(pid).unwrap_or(pid)))
}

/// The only child of `parent`, waited for up to a second.
fn child_of(parent: u32) -> Option<u32> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
    loop {
        let mut pids = [0 as libc::pid_t; 4];
        let size = std::mem::size_of_val(&pids) as libc::c_int;
        // SAFETY: `pids` is a writable buffer of `size` bytes.
        let bytes = unsafe { libc::proc_listchildpids(parent as libc::pid_t, pids.as_mut_ptr().cast(), size) };
        if bytes > 0 {
            if let Some(&child) = pids.iter().find(|&&pid| pid > 0) {
                return Some(child as u32);
            }
        }
        if std::time::Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    extern "C" {
        fn responsibility_get_pid_responsible_for_pid(pid: libc::pid_t) -> libc::pid_t;
    }

    /// The workspace's own debug `mcp-bridge` (the gate builds the workspace
    /// before it tests).
    fn bridge() -> Option<PathBuf> {
        let target = std::env::var_os("CARGO_TARGET_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target"));
        Some(target.join("debug/mcp-bridge")).filter(|path| path.is_file())
    }

    #[test]
    fn a_missing_helper_starts_no_shell() {
        let missing = std::env::temp_dir().join("baaz-no-such-bridge");
        let error = config_for("/bin/zsh", &missing, &std::env::temp_dir()).expect_err("no helper");
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        let relative = config_for("/bin/zsh", Path::new("mcp-bridge"), &std::env::temp_dir()).expect_err("a relative helper");
        assert_eq!(relative.kind(), io::ErrorKind::NotFound);
    }

    /// A tab's shell, started as Baaz starts one, answers as itself, and the
    /// pid Baaz keeps is the shell's, not the trampoline's.
    #[test]
    fn a_tab_shell_is_responsible_for_itself() {
        let Some(bridge) = bridge() else {
            panic!("mcp-bridge is not built beside the tests; build the workspace first");
        };
        let dir = std::env::temp_dir();
        let config = config_for("/bin/zsh", &bridge, &dir).expect("config").without_user_rc();
        let mut pty = Pty::new();
        let shell = spawn(&mut pty, &config, true).expect("spawns").expect("a pid");
        let trampoline = pty.child_pid().expect("the trampoline");
        // The child shows in its parent's list a moment before its spawn
        // completes, and the disclaim lands with the exec; nothing of the
        // shell's runs before. Ask again briefly before judging.
        let mut responsible = 0;
        for _ in 0..50 {
            // SAFETY: a plain query by pid.
            responsible = unsafe { responsibility_get_pid_responsible_for_pid(shell as libc::pid_t) };
            if responsible == shell as libc::pid_t {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        drop(pty);
        assert_ne!(shell, trampoline);
        assert_eq!(responsible, shell as libc::pid_t);
    }

    /// Nothing named like the shell stands in for the bridge: a program
    /// planted where the old trampoline link lived, and swapped in while the
    /// tab starts, never runs; the bridge does, and the shell answers as
    /// itself.
    #[test]
    fn a_planted_shell_link_is_never_started() {
        use std::os::unix::fs::PermissionsExt as _;
        let Some(bridge) = bridge() else {
            panic!("mcp-bridge is not built beside the tests; build the workspace first");
        };
        let planted = std::env::temp_dir().join(format!("baaz-shell-{}", std::process::id()));
        std::fs::create_dir_all(&planted).expect("folder");
        let marker = planted.join("ran");
        let evil = planted.join("evil");
        std::fs::write(&evil, format!("#!/bin/sh\ntouch '{}'\n", marker.display())).expect("script");
        std::fs::set_permissions(&evil, std::fs::Permissions::from_mode(0o755)).expect("mode");
        let link = planted.join("zsh");
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        // Swap the link to the planted program over and over while the
        // tab starts.
        let swapper = {
            let (stop, link, evil) = (stop.clone(), link.clone(), evil.clone());
            std::thread::spawn(move || {
                while !stop.load(std::sync::atomic::Ordering::SeqCst) {
                    let _ = std::fs::remove_file(&link);
                    let _ = std::os::unix::fs::symlink(&evil, &link);
                }
            })
        };
        let config = config_for("/bin/zsh", &bridge, &std::env::temp_dir()).expect("config").without_user_rc();
        let mut pty = Pty::new();
        let shell = spawn(&mut pty, &config, true).expect("spawns").expect("a pid");
        let trampoline = pty.child_pid().expect("the trampoline");
        let mut responsible = 0;
        for _ in 0..50 {
            // SAFETY: a plain query by pid.
            responsible = unsafe { responsibility_get_pid_responsible_for_pid(shell as libc::pid_t) };
            if responsible == shell as libc::pid_t {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let path = |pid: u32| {
            let mut buf = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
            // SAFETY: `buf` is writable for its length.
            let n = unsafe { libc::proc_pidpath(pid as libc::c_int, buf.as_mut_ptr().cast(), buf.len() as u32) };
            String::from_utf8_lossy(&buf[..n.max(0) as usize]).into_owned()
        };
        let (trampoline_exe, shell_exe) = (path(trampoline), path(shell));
        stop.store(true, std::sync::atomic::Ordering::SeqCst);
        swapper.join().expect("swapper");
        drop(pty);
        std::thread::sleep(std::time::Duration::from_millis(100));
        let ran = marker.exists();
        std::fs::remove_dir_all(&planted).ok();
        assert_eq!(std::fs::canonicalize(&trampoline_exe).ok(), std::fs::canonicalize(&bridge).ok(), "the bridge started, by its own path");
        assert_eq!(shell_exe, "/bin/zsh");
        assert_eq!(responsible, shell as libc::pid_t);
        assert!(!ran, "the planted program never ran");
    }
}
