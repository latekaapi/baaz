//! Terminal shells that answer to macOS's privacy checks as themselves.
//!
//! The pty library forks its child, and a forked child keeps what the person
//! granted Baaz (Accessibility, Screen Recording, Automation): every command
//! typed or run in a tab, an agent's among them, would count as Baaz. So
//! Baaz starts a tab's first process itself, through the pty's spawner
//! ([`aui_terminal::PtyConfig::with_spawner`]): `posix_spawn` with its
//! responsibility disclaimed, leading a new session with the pty's terminal
//! device on its stdin, stdout and stderr. That process is `mcp-bridge
//! --tty-shell`, which makes the pty the session's controlling terminal and
//! becomes the shell (zsh opens its terminal without taking it, and a spawn
//! opens the device before the new session exists). It runs as itself from
//! the start, never as Baaz, so a swapped copy gains nothing. Every shell
//! spawn goes through [`spawn`]: a ratchet test holds the code to it.

use std::ffi::OsString;
use std::io;
use std::os::unix::ffi::OsStringExt as _;
use std::path::Path;
use std::sync::Arc;

use aui_terminal::{Pty, PtyChild, PtyChildKiller, PtyConfig, PtyExitStatus, PtySpawn, PtySpawner};
use provider_runtime::session_spawn::{spawn_in_new_session, FileAction};

/// When no shell is named, the pty library's own default.
const DEFAULT_SHELL: &str = "/bin/zsh";

/// `TIOCPTYGNAME`: the name of a pty master's terminal device
/// (`_IOR('t', 83, char[128])`).
const TIOCPTYGNAME: libc::c_ulong = 0x4080_7453;

/// The person's login shell, as the pty library picks it.
fn login_shell() -> String {
    std::env::var("SHELL").ok().filter(|shell| !shell.is_empty()).unwrap_or_else(|| DEFAULT_SHELL.to_owned())
}

/// A login-shell config for `cwd`, started by Baaz itself and disclaimed.
pub(crate) fn login_config(cwd: &Path) -> io::Result<PtyConfig> {
    Ok(PtyConfig::new(login_shell(), cwd).with_spawner(spawner(baaz_core::terminal_relay::bridge_path())))
}

/// Starts `bridge --tty-shell` disclaimed, as the leader of a new session
/// that opens the pty's terminal device by name for its stdin, stdout and
/// stderr; it becomes the shell.
fn spawner(bridge: std::path::PathBuf) -> PtySpawner {
    Arc::new(move |spawn: &PtySpawn| {
        let tty = terminal_of(spawn.master_fd)?;
        let files = [
            FileAction::Open { fd: 0, path: tty, flags: libc::O_RDWR },
            FileAction::Dup2 { from: 0, to: 1 },
            FileAction::Dup2 { from: 0, to: 2 },
            FileAction::Chdir(spawn.cwd.clone().into_os_string()),
        ];
        let mut args = vec![OsString::from("--tty-shell"), OsString::from("--"), spawn.program.clone()];
        args.extend(spawn.args.iter().cloned());
        let pid = spawn_in_new_session(bridge.as_os_str(), &args, &spawn.env, &files)?;
        Ok(Box::new(Shell { pid }) as Box<dyn PtyChild + Send + Sync>)
    })
}

/// The terminal device of the pty whose master is `master_fd`.
fn terminal_of(master_fd: std::os::fd::RawFd) -> io::Result<OsString> {
    let mut name = [0u8; 128];
    // SAFETY: `name` holds the 128 bytes the ioctl writes.
    if unsafe { libc::ioctl(master_fd, TIOCPTYGNAME, name.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let len = name.iter().position(|&b| b == 0).unwrap_or(name.len());
    Ok(OsString::from_vec(name[..len].to_vec()))
}

/// A shell Baaz spawned, as the pty owns it.
#[derive(Debug)]
struct Shell {
    pid: libc::pid_t,
}

/// Signals a spawned shell.
#[derive(Debug)]
struct Killer {
    pid: libc::pid_t,
}

impl PtyChildKiller for Killer {
    fn kill(&mut self) -> io::Result<()> {
        // SAFETY: a signal to the shell Baaz started and has not reaped.
        match unsafe { libc::kill(self.pid, libc::SIGKILL) } {
            0 => Ok(()),
            _ => Err(io::Error::last_os_error()),
        }
    }

    fn clone_killer(&self) -> Box<dyn PtyChildKiller + Send + Sync> {
        Box::new(Killer { pid: self.pid })
    }
}

impl PtyChildKiller for Shell {
    fn kill(&mut self) -> io::Result<()> {
        Killer { pid: self.pid }.kill()
    }

    fn clone_killer(&self) -> Box<dyn PtyChildKiller + Send + Sync> {
        Box::new(Killer { pid: self.pid })
    }
}

impl PtyChild for Shell {
    fn try_wait(&mut self) -> io::Result<Option<PtyExitStatus>> {
        self.reap(libc::WNOHANG)
    }

    fn wait(&mut self) -> io::Result<PtyExitStatus> {
        loop {
            if let Some(status) = self.reap(0)? {
                return Ok(status);
            }
        }
    }

    fn process_id(&self) -> Option<u32> {
        Some(self.pid as u32)
    }
}

impl Shell {
    fn reap(&mut self, flags: libc::c_int) -> io::Result<Option<PtyExitStatus>> {
        let mut status = 0;
        // SAFETY: waits on the shell Baaz started.
        match unsafe { libc::waitpid(self.pid, &mut status, flags) } {
            0 => Ok(None),
            -1 => {
                let error = io::Error::last_os_error();
                if error.raw_os_error() == Some(libc::EINTR) { Ok(None) } else { Err(error) }
            }
            _ if libc::WIFSIGNALED(status) => Ok(Some(PtyExitStatus::with_signal(&format!("signal {}", libc::WTERMSIG(status))))),
            _ => Ok(Some(PtyExitStatus::with_exit_code(libc::WEXITSTATUS(status) as u32))),
        }
    }
}

/// Start `config`'s shell in `pty`. Returns the shell's pid, whose
/// foreground group tells a running command from an idle prompt.
pub(crate) fn spawn(pty: &mut Pty, config: &PtyConfig) -> io::Result<Option<u32>> {
    pty.spawn_config(config)?;
    Ok(pty.child_pid())
}

#[cfg(test)]
mod tests {
    use super::*;
    use aui_terminal::TerminalBackend as _;

    extern "C" {
        fn responsibility_get_pid_responsible_for_pid(pid: libc::pid_t) -> libc::pid_t;
    }

    fn responsible(pid: u32) -> libc::pid_t {
        // SAFETY: a plain query by pid.
        unsafe { responsibility_get_pid_responsible_for_pid(pid as libc::pid_t) }
    }

    fn exe(pid: u32) -> String {
        let mut buf = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
        // SAFETY: `buf` is writable for its length.
        let n = unsafe { libc::proc_pidpath(pid as libc::c_int, buf.as_mut_ptr().cast(), buf.len() as u32) };
        String::from_utf8_lossy(&buf[..n.max(0) as usize]).into_owned()
    }

    /// The workspace's own debug `mcp-bridge` (the gate builds the workspace
    /// before it tests).
    fn bridge() -> std::path::PathBuf {
        let target = std::env::var_os("CARGO_TARGET_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target"));
        let bridge = target.join("debug/mcp-bridge");
        assert!(bridge.is_file(), "mcp-bridge is not built beside the tests; build the workspace first");
        bridge
    }

    /// A tab's shell, started as Baaz starts one, is Baaz's own child and the
    /// shell itself (the bridge became it, same pid), answers as itself, and
    /// leads its own session with the pty as its controlling terminal, which
    /// its job control owns.
    #[test]
    fn a_tab_shell_is_started_by_baaz_and_answers_for_itself() {
        let dir = std::env::temp_dir().join(format!("baaz-tab-shell-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let report = dir.join("report");
        let config = PtyConfig::new("/bin/zsh", &dir).with_spawner(spawner(bridge())).without_user_rc();
        let mut pty = Pty::new();
        let shell = spawn(&mut pty, &config).expect("spawns").expect("a pid");
        // The bridge becomes the shell a moment after the spawn.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while exe(shell) != "/bin/zsh" && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(exe(shell), "/bin/zsh");
        // SAFETY: plain queries by pid.
        let (parent, session) = unsafe {
            let mut info: libc::proc_bsdinfo = std::mem::zeroed();
            let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
            libc::proc_pidinfo(shell as libc::c_int, libc::PROC_PIDTBSDINFO, 0, (&mut info as *mut libc::proc_bsdinfo).cast(), size);
            (info.pbi_ppid, libc::getsid(shell as libc::pid_t))
        };
        assert_eq!(parent, std::process::id());
        assert_eq!(session, shell as libc::pid_t);
        assert_eq!(responsible(shell), shell as libc::pid_t);
        // Its terminal is the pty: `tty` names a device, and the shell's job
        // control owns it.
        pty.write(format!("tty > '{0}'; ps -o tt= -p $$ >> '{0}'\n", report.display()).as_bytes());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let mut text = String::new();
        while std::time::Instant::now() < deadline {
            text = std::fs::read_to_string(&report).unwrap_or_default();
            if text.lines().count() >= 2 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        drop(pty);
        std::fs::remove_dir_all(&dir).ok();
        let mut lines = text.lines();
        let tty = lines.next().unwrap_or_default();
        assert!(tty.starts_with("/dev/ttys"), "{text}");
        // `ps` names the controlling terminal `s003` for `/dev/ttys003`;
        // `??` would mean none.
        assert_eq!(lines.next().map(str::trim), tty.strip_prefix("/dev/tty"), "{text}");
    }
}
