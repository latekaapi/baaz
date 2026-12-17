//! Terminal shells that answer to macOS's privacy checks as themselves.
//!
//! The pty library forks its child, and a forked child keeps what the person
//! granted Baaz (Accessibility, Screen Recording, Automation): every command
//! typed or run in a tab, an agent's among them, would count as Baaz. So a
//! tab's shell starts through `mcp-bridge`'s trampoline instead, reached by
//! a link named like the shell (the pty library picks the shell's startup
//! files by that name). The trampoline spawns the real shell, named in
//! [`PROGRAM_ENV`], with its responsibility disclaimed. Every shell spawn
//! goes through [`spawn`]: a ratchet test holds the code to it.

use std::io;
use std::path::{Path, PathBuf};

use aui_terminal::{Pty, PtyConfig};

/// The trampoline's variable naming the real shell (`mcp_bridge::disclaim::PROGRAM_ENV`).
pub(crate) const PROGRAM_ENV: &str = "BAAZ_DISCLAIM_PROGRAM";

/// When no shell is named, the pty library's own default.
const DEFAULT_SHELL: &str = "/bin/zsh";

/// The person's login shell, as the pty library picks it.
fn login_shell() -> String {
    std::env::var("SHELL").ok().filter(|shell| !shell.is_empty()).unwrap_or_else(|| DEFAULT_SHELL.to_owned())
}

/// A link named like `shell` to the bridge, in a folder only this user can
/// open (the per-user temp folder, then one of this process's own).
fn trampoline_for(shell: &str, bridge: &Path) -> io::Result<PathBuf> {
    use std::os::unix::fs::PermissionsExt as _;
    if !bridge.is_file() {
        return Err(io::Error::new(io::ErrorKind::NotFound, format!("the terminal helper is missing ({})", bridge.display())));
    }
    let name = Path::new(shell).file_name().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "the shell has no name"))?;
    let dir = std::env::temp_dir().join(format!("baaz-shell-{}", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
    let link = dir.join(name);
    if std::fs::read_link(&link).ok().as_deref() != Some(bridge) {
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink(bridge, &link)?;
    }
    Ok(link)
}

/// A login-shell config for `cwd` that starts through the trampoline. `Err`
/// when the trampoline is missing: then no shell starts at all, rather than
/// one that counts as Baaz.
pub(crate) fn login_config(cwd: &Path) -> io::Result<PtyConfig> {
    let shell = login_shell();
    let link = trampoline_for(&shell, &baaz_core::terminal_relay::bridge_path())?;
    Ok(PtyConfig::new(link.to_string_lossy().into_owned(), cwd).with_env(PROGRAM_ENV, shell))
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
        let error = trampoline_for("/bin/zsh", &missing).expect_err("a link to nothing");
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn the_link_is_named_like_the_shell_in_a_private_folder() {
        use std::os::unix::fs::PermissionsExt as _;
        let Some(bridge) = bridge() else { return };
        let link = trampoline_for("/opt/homebrew/bin/fish", &bridge).expect("link");
        assert_eq!(link.file_name().and_then(|n| n.to_str()), Some("fish"));
        assert_eq!(std::fs::read_link(&link).expect("a link"), bridge);
        let mode = std::fs::metadata(link.parent().expect("dir")).expect("dir").permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
    }

    /// A tab's shell, started as Baaz starts one, answers as itself, and the
    /// pid Baaz keeps is the shell's, not the trampoline's.
    #[test]
    fn a_tab_shell_is_responsible_for_itself() {
        let Some(bridge) = bridge() else {
            panic!("mcp-bridge is not built beside the tests; build the workspace first");
        };
        let link = trampoline_for("/bin/zsh", &bridge).expect("link");
        let dir = std::env::temp_dir();
        let config = PtyConfig::new(link.to_string_lossy().into_owned(), &dir).with_env(PROGRAM_ENV, "/bin/zsh").without_user_rc();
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
}
