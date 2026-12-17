//! Start a child in a NEW SESSION without forking Baaz.
//!
//! `Command::pre_exec(setsid)` — the obvious way to give a child its own
//! session — makes std `fork()` instead of `posix_spawn`. Forking Baaz, which
//! runs dozens of threads (Chromium's among them), runs libSystem's at-fork
//! handlers in the child while another thread may hold one of their locks:
//! the login-`PATH` probe's child aborted in `_os_once_gate_corruption_abort`
//! (libnotify's one-time initialiser) before it could exec, and macOS put up
//! a crash report each time (4 on 9 Nov 2026). Here the kernel makes the
//! session (`POSIX_SPAWN_SETSID`, an Apple extension) and nothing runs
//! between fork and exec. `POSIX_SPAWN_CLOEXEC_DEFAULT` keeps every Baaz fd
//! out of the child except the ones [`FileAction`]s place.
//!
//! A session leader that opens a terminal device acquires it as its
//! controlling terminal on macOS, so a TUI child gets its pty that way —
//! no `TIOCSCTTY` (checked: `ps -o tty=` shows the pty).

use std::ffi::{CString, OsStr, OsString};
use std::os::unix::ffi::OsStrExt as _;

/// One step the child's fd table takes before exec, in order.
#[derive(Debug, Clone)]
pub enum FileAction {
    /// Open `path` with `flags` as `fd`.
    Open {
        /// The descriptor the opened file lands on.
        fd: libc::c_int,
        /// What to open.
        path: OsString,
        /// `open(2)` flags.
        flags: libc::c_int,
    },
    /// Duplicate `from` onto `to`.
    Dup2 {
        /// An fd already in the child (placed by an earlier action, or a
        /// parent fd — which survives only through this dup).
        from: libc::c_int,
        /// Where it lands.
        to: libc::c_int,
    },
    /// Change the child's working directory (`posix_spawn_file_actions_addchdir_np`,
    /// macOS 10.15+). Actions run in order: an `Open` after this resolves a
    /// relative path against the new directory.
    Chdir(OsString),
}

extern "C" {
    // <spawn.h>, macOS 10.15+; `libc` does not export it.
    fn posix_spawn_file_actions_addchdir_np(
        actions: *mut libc::posix_spawn_file_actions_t,
        path: *const libc::c_char,
    ) -> libc::c_int;
}

// libSystem (macOS 10.14+), private: no header ships them. Chromium and LLDB
// use the same pair to stop a child from inheriting the app's privacy grants.
extern "C" {
    fn responsibility_spawnattrs_setdisclaim(attrs: *mut libc::posix_spawnattr_t, disclaim: libc::c_int) -> libc::c_int;
    fn responsibility_get_pid_responsible_for_pid(pid: libc::pid_t) -> libc::pid_t;
}

/// The process macOS's privacy checks (Accessibility, Screen Recording,
/// Automation) treat `pid` as: its own pid when it is responsible for
/// itself, else the app it counts as. `None` when it cannot be asked.
pub fn responsible_for(pid: libc::pid_t) -> Option<libc::pid_t> {
    // SAFETY: a plain query by pid; no memory is handed over.
    let responsible = unsafe { responsibility_get_pid_responsible_for_pid(pid) };
    (responsible > 0).then_some(responsible)
}

// <spawn.h>, Apple extensions (macOS 10.15+); `libc` does not export them.
const POSIX_SPAWN_SETSID: libc::c_short = 0x0400;
const POSIX_SPAWN_CLOEXEC_DEFAULT: libc::c_short = 0x4000;
/// The child is made but does not run until it gets `SIGCONT` (an Apple
/// extension).
const POSIX_SPAWN_START_SUSPENDED: libc::c_short = 0x0080;

// Spawn routines return the error number. Signal-set operations can
// instead return -1 and set errno.
fn checked(rc: libc::c_int) -> std::io::Result<()> {
    match rc {
        0 => Ok(()),
        -1 => Err(std::io::Error::last_os_error()),
        error => Err(std::io::Error::from_raw_os_error(error)),
    }
}

struct Actions(libc::posix_spawn_file_actions_t);
struct Attributes(libc::posix_spawnattr_t);

impl Drop for Actions {
    fn drop(&mut self) {
        // SAFETY: constructed only after successful init, owned until drop.
        let rc = unsafe { libc::posix_spawn_file_actions_destroy(&mut self.0) };
        if let Err(error) = checked(rc) {
            eprintln!("could not destroy spawn file actions: {error}");
        }
    }
}

impl Drop for Attributes {
    fn drop(&mut self) {
        // SAFETY: constructed only after successful init, owned until drop.
        let rc = unsafe { libc::posix_spawnattr_destroy(&mut self.0) };
        if let Err(error) = checked(rc) {
            eprintln!("could not destroy spawn attributes: {error}");
        }
    }
}

/// Whom macOS's privacy checks hold a child to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Responsibility {
    /// The child answers for itself: what the person granted Baaz
    /// (Accessibility, Screen Recording, Automation) does not reach it, nor
    /// anything it starts. Every child but the desktop driver.
    Disclaimed,
    /// The child counts as Baaz. Only the desktop driver, which acts on the
    /// person's grants for Baaz behind Baaz's own cards.
    Baaz,
}

/// `posix_spawnp` `program` with `args` (not including `argv[0]`) and exactly
/// `env`, in a new session, its fds set up by `files`. The child is
/// [`Responsibility::Disclaimed`]. Returns the pid, which is also the session
/// and process-group id. The caller reaps it.
pub fn spawn_in_new_session(
    program: &OsStr,
    args: &[OsString],
    env: &[(OsString, OsString)],
    files: &[FileAction],
) -> std::io::Result<libc::pid_t> {
    spawn_in_new_session_as(program, args, env, files, Responsibility::Disclaimed)
}

/// [`spawn_in_new_session`] with the child's [`Responsibility`] chosen. A
/// child that answers as Baaz must be a helper the seal Baaz read at launch
/// recorded ([`crate::helper_seal`]); with no seal, or another program, none
/// starts.
pub fn spawn_in_new_session_as(
    program: &OsStr,
    args: &[OsString],
    env: &[(OsString, OsString)],
    files: &[FileAction],
    responsibility: Responsibility,
) -> std::io::Result<libc::pid_t> {
    match responsibility {
        Responsibility::Disclaimed => spawn(program, args, env, files, Responsibility::Disclaimed, false),
        Responsibility::Baaz => {
            let seal = crate::helper_seal::launch().map_err(denied)?;
            // Nothing runs as Baaz while the app's browser helpers are not
            // as signed or the app can be changed under it.
            crate::helper_seal::desktop_ready().map_err(|off| denied(off.to_string()))?;
            spawn_sealed(seal, program, args, env, files)
        }
    }
}

/// The one way a child starts as Baaz. `program` is checked against `seal`
/// on disk first (a plain refusal for a swapped file), then started
/// suspended, and what the kernel loaded is checked before it runs
/// ([`spawn_suspended_and_check`]).
fn spawn_sealed(
    seal: &crate::helper_seal::Seal,
    program: &OsStr,
    args: &[OsString],
    env: &[(OsString, OsString)],
    files: &[FileAction],
) -> std::io::Result<libc::pid_t> {
    seal.check_file(std::path::Path::new(program)).map_err(denied)?;
    spawn_suspended_and_check(seal, program, args, env, files)
}

/// Starts `program` as Baaz, suspended, and lets it run only when the code
/// the kernel loaded for it is the helper `seal` recorded; otherwise it is
/// killed and reaped before it ran an instruction. A file renamed over the
/// helper after any check on disk is caught here: the check is of the
/// process, not the path.
fn spawn_suspended_and_check(
    seal: &crate::helper_seal::Seal,
    program: &OsStr,
    args: &[OsString],
    env: &[(OsString, OsString)],
    files: &[FileAction],
) -> std::io::Result<libc::pid_t> {
    let pid = spawn(program, args, env, files, Responsibility::Baaz, true)?;
    match seal.check_running(std::path::Path::new(program), pid) {
        Ok(()) => {
            // SAFETY: a signal to our own unreaped child.
            unsafe { libc::kill(pid, libc::SIGCONT) };
            Ok(pid)
        }
        Err(reason) => {
            let mut status = 0;
            // SAFETY: our own unreaped child, killed and reaped here.
            unsafe {
                libc::kill(pid, libc::SIGKILL);
                libc::waitpid(pid, &mut status, 0);
            }
            Err(denied(reason))
        }
    }
}

fn denied(reason: String) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::PermissionDenied, reason)
}

fn spawn(
    program: &OsStr,
    args: &[OsString],
    env: &[(OsString, OsString)],
    files: &[FileAction],
    responsibility: Responsibility,
    suspended: bool,
) -> std::io::Result<libc::pid_t> {
    let invalid = || std::io::Error::new(std::io::ErrorKind::InvalidInput, "a NUL byte in a spawn argument");
    let program = CString::new(program.as_bytes()).map_err(|_| invalid())?;
    let mut owned_args = vec![program.clone()];
    for arg in args {
        owned_args.push(CString::new(arg.as_bytes()).map_err(|_| invalid())?);
    }
    let mut argv: Vec<*mut libc::c_char> = owned_args.iter().map(|arg| arg.as_ptr().cast_mut()).collect();
    argv.push(std::ptr::null_mut());
    let mut owned_env = Vec::with_capacity(env.len());
    for (key, value) in env {
        let mut entry = key.as_bytes().to_vec();
        entry.push(b'=');
        entry.extend_from_slice(value.as_bytes());
        owned_env.push(CString::new(entry).map_err(|_| invalid())?);
    }
    let mut envp: Vec<*mut libc::c_char> = owned_env.iter().map(|entry| entry.as_ptr().cast_mut()).collect();
    envp.push(std::ptr::null_mut());
    let mut paths = Vec::new();
    for action in files {
        if let FileAction::Open { path, .. } | FileAction::Chdir(path) = action {
            paths.push(CString::new(path.as_bytes()).map_err(|_| invalid())?);
        }
    }

    let mut pid: libc::pid_t = 0;
    // SAFETY: the attr and file-action objects are initialised before use and
    // destroyed after; every pointer handed over (program, argv, envp, open
    // and chdir paths) outlives the call; argv and envp are NULL-terminated.
    unsafe {
        let mut actions: libc::posix_spawn_file_actions_t = std::mem::zeroed();
        checked(libc::posix_spawn_file_actions_init(&mut actions))?;
        let mut actions = Actions(actions);
        let mut attr: libc::posix_spawnattr_t = std::mem::zeroed();
        checked(libc::posix_spawnattr_init(&mut attr))?;
        let mut attr = Attributes(attr);
        let mut next_path = paths.iter();
        for action in files {
            match action {
                FileAction::Open { fd, flags, .. } => {
                    let path = next_path.next().expect("one CString per Open or Chdir");
                    checked(libc::posix_spawn_file_actions_addopen(&mut actions.0, *fd, path.as_ptr(), *flags, 0o644))?;
                }
                FileAction::Dup2 { from, to } => {
                    checked(libc::posix_spawn_file_actions_adddup2(&mut actions.0, *from, *to))?;
                }
                FileAction::Chdir(_) => {
                    let path = next_path.next().expect("one CString per Open or Chdir");
                    checked(posix_spawn_file_actions_addchdir_np(&mut actions.0, path.as_ptr()))?;
                }
            }
        }
        // A child starts with no signal blocked and none ignored, as
        // `Command`'s do. It would otherwise inherit the calling thread's
        // mask — a system worker thread has every signal blocked, so a CLI
        // never heard that its own commands ended — and the Rust runtime's
        // ignored SIGPIPE, which every shell under it would keep.
        let mut none: libc::sigset_t = std::mem::zeroed();
        checked(libc::sigemptyset(&mut none))?;
        checked(libc::posix_spawnattr_setsigmask(&mut attr.0, &none))?;
        let mut all: libc::sigset_t = std::mem::zeroed();
        checked(libc::sigfillset(&mut all))?;
        checked(libc::sigdelset(&mut all, libc::SIGKILL))?;
        checked(libc::sigdelset(&mut all, libc::SIGSTOP))?;
        checked(libc::posix_spawnattr_setsigdefault(&mut attr.0, &all))?;
        let signals = (libc::POSIX_SPAWN_SETSIGMASK | libc::POSIX_SPAWN_SETSIGDEF) as libc::c_short;
        let start = if suspended { POSIX_SPAWN_START_SUSPENDED } else { 0 };
        checked(libc::posix_spawnattr_setflags(&mut attr.0, POSIX_SPAWN_SETSID | POSIX_SPAWN_CLOEXEC_DEFAULT | signals | start))?;
        if responsibility == Responsibility::Disclaimed {
            checked(responsibility_spawnattrs_setdisclaim(&mut attr.0, 1))?;
        }
        checked(libc::posix_spawnp(&mut pid, program.as_ptr(), &actions.0, &attr.0, argv.as_ptr(), envp.as_ptr()))?;
    }
    Ok(pid)
}

pub use crate::process::command_env;

#[cfg(test)]
mod tests {
    use super::*;

    fn run(script: &str, files: &[FileAction]) -> libc::pid_t {
        spawn_in_new_session(
            OsStr::new("/bin/sh"),
            &[OsString::from("-c"), OsString::from(script)],
            &std::env::vars_os().collect::<Vec<_>>(),
            files,
        )
        .expect("spawn /bin/sh")
    }

    fn reap(pid: libc::pid_t) -> i32 {
        let mut status = 0;
        // SAFETY: waits on our own child.
        unsafe { libc::waitpid(pid, &mut status, 0) };
        libc::WEXITSTATUS(status)
    }

    #[test]
    fn an_invalid_dup_stops_before_the_child_can_run() {
        let dir = std::env::temp_dir().join(format!("baaz-invalid-dup-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let marker = dir.join("child-ran");
        let result = spawn_in_new_session(
            OsStr::new("/usr/bin/touch"),
            &[marker.clone().into_os_string()],
            &[],
            &[FileAction::Dup2 { from: -1, to: 1 }],
        );
        if let Ok(pid) = result.as_ref() {
            reap(*pid);
        }
        let ran = marker.exists();
        std::fs::remove_dir_all(dir).unwrap();
        assert!(!ran, "the child ran despite an invalid duplicate descriptor");
        assert_eq!(result.unwrap_err().raw_os_error(), Some(libc::EBADF));
    }

    /// The child leads its own session and group, gets the env it was given,
    /// and its stdout lands where the file actions put it.
    /// a spawn from a thread with its signals blocked, in a process
    /// that ignores SIGPIPE: the child has neither.
    #[test]
    fn a_child_starts_with_its_signals_as_a_shell_expects() {
        let status_of = |signal: &str| {
            let script = format!("kill -{signal} $$; exit 7");
            std::thread::spawn(move || {
                // SAFETY: this thread's own mask, set from a filled set.
                unsafe {
                    let mut all: libc::sigset_t = std::mem::zeroed();
                    libc::sigfillset(&mut all);
                    libc::pthread_sigmask(libc::SIG_BLOCK, &all, std::ptr::null_mut());
                }
                let pid = run(&script, &[]);
                let mut status = 0;
                // SAFETY: reaps the child just spawned.
                unsafe { libc::waitpid(pid, &mut status, 0) };
                status
            })
            .join()
            .unwrap()
        };
        for (name, signal) in [("TERM", libc::SIGTERM), ("PIPE", libc::SIGPIPE)] {
            let status = status_of(name);
            assert!(libc::WIFSIGNALED(status) && libc::WTERMSIG(status) == signal, "{name}: {status:#x}");
        }
    }

    #[test]
    fn the_child_leads_a_new_session_with_its_own_fds() {
        let dir = std::env::temp_dir().join(format!("baaz-session-spawn-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let out = dir.join("out");
        let pid = run(
            "printf '%s %s %s' \"$$\" \"$(ps -o pgid= -p $$ | tr -d ' ')\" \"$(ps -o tty= -p $$ | tr -d ' ')\"",
            &[
                FileAction::Open { fd: 0, path: "/dev/null".into(), flags: libc::O_RDONLY },
                FileAction::Open { fd: 1, path: out.clone().into(), flags: libc::O_WRONLY | libc::O_CREAT | libc::O_TRUNC },
                FileAction::Open { fd: 2, path: "/dev/null".into(), flags: libc::O_WRONLY },
            ],
        );
        assert_eq!(reap(pid), 0);
        let text = std::fs::read_to_string(&out).expect("output");
        let parts: Vec<&str> = text.split(' ').collect();
        assert_eq!(parts[0], pid.to_string(), "{text}");
        assert_eq!(parts[1], pid.to_string(), "the child leads its own group: {text}");
        assert_eq!(parts[2], "??", "no controlling terminal: {text}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Opening a pty slave makes it the session leader's controlling terminal.
    #[test]
    fn a_pty_opened_by_the_leader_becomes_its_terminal() {
        let (mut master, mut slave) = (-1, -1);
        // SAFETY: out-parameters only.
        let rc = unsafe { libc::openpty(&mut master, &mut slave, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut()) };
        assert_eq!(rc, 0);
        // SAFETY: `slave` is open; `ttyname` returns a static C string.
        let name = unsafe { std::ffi::CStr::from_ptr(libc::ttyname(slave)) }.to_owned();
        let tty = OsStr::from_bytes(name.to_bytes()).to_owned();
        let pid = run(
            "[ \"$(ps -o tty= -p $$ | tr -d ' ')\" = \"$(basename \"$(tty)\")\" ] && [ \"$(ps -o tty= -p $$ | tr -d ' ')\" != '??' ]",
            &[
                FileAction::Open { fd: 0, path: tty, flags: libc::O_RDWR },
                FileAction::Dup2 { from: 0, to: 1 },
                FileAction::Dup2 { from: 0, to: 2 },
            ],
        );
        // SAFETY: both fds are ours.
        unsafe { libc::close(slave) };
        assert_eq!(reap(pid), 0, "the pty is the child's controlling terminal");
        // SAFETY: ours.
        unsafe { libc::close(master) };
    }

    /// A child answers to macOS's privacy checks as itself, not as Baaz:
    /// Accessibility and Screen Recording granted to Baaz do not reach it.
    #[test]
    fn a_spawned_child_is_responsible_for_itself() {
        let pid = run("sleep 2", &[]);
        let responsible = responsible_for(pid);
        // SAFETY: the child is still ours to signal.
        unsafe { libc::kill(pid, libc::SIGKILL) };
        reap(pid);
        assert_eq!(responsible, Some(pid), "the child counts as its parent's app for privacy checks");
    }

    /// The desktop driver's spawn keeps the child answering as its parent.
    #[test]
    fn a_child_spawned_as_baaz_answers_as_its_parent() {
        let dir = std::env::temp_dir().join(format!("baaz-as-baaz-{}", std::process::id()));
        let app = crate::helper_seal::tests::fake_app(&dir, "/bin/sleep");
        let seal = crate::helper_seal::tests::seal_of(&app).expect("the seal");
        let driver = app.join("Contents/MacOS/baaz-desktop");
        let pid = spawn_sealed(&seal, driver.as_os_str(), &[OsString::from("2")], &std::env::vars_os().collect::<Vec<_>>(), &[]).expect("spawn the driver");
        let responsible = responsible_for(pid);
        // SAFETY: the child is still ours to signal.
        unsafe { libc::kill(pid, libc::SIGKILL) };
        reap(pid);
        std::fs::remove_dir_all(&dir).ok();
        // SAFETY: plain getter.
        let ours = responsible_for(unsafe { libc::getpid() });
        assert_ne!(responsible, Some(pid));
        assert_eq!(responsible, ours, "the child answers as whatever this process answers as");
    }

    /// A driver swapped after the check on disk is refused by the check of
    /// the process: killed before it ran, never resumed.
    #[test]
    fn a_driver_swapped_after_the_file_check_is_killed_before_it_runs() {
        let dir = std::env::temp_dir().join(format!("baaz-suspended-{}", std::process::id()));
        let app = crate::helper_seal::tests::fake_app(&dir, "/usr/bin/true");
        let seal = crate::helper_seal::tests::seal_of(&app).expect("the seal");
        let driver = app.join("Contents/MacOS/baaz-desktop");
        assert_eq!(seal.check_file(&driver), Ok(()));
        let swapped = dir.join("swapped");
        std::fs::copy("/usr/bin/false", &swapped).unwrap();
        crate::helper_seal::tests::sign(&swapped);
        std::fs::rename(&swapped, &driver).unwrap();
        let error = spawn_suspended_and_check(&seal, driver.as_os_str(), &[], &[], &[]).expect_err("the swapped driver");
        assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// While another thread renames another signed binary over the driver
    /// and back, as fast as it can, every start either runs the sealed
    /// driver (`true`, exit 0) or is refused: the swapped one (`false`,
    /// exit 1) never runs.
    #[test]
    fn a_rename_loop_during_spawn_never_runs_the_swapped_driver() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let dir = std::env::temp_dir().join(format!("baaz-rename-loop-{}", std::process::id()));
        let app = crate::helper_seal::tests::fake_app(&dir, "/usr/bin/true");
        let seal = crate::helper_seal::tests::seal_of(&app).expect("the seal");
        let driver = app.join("Contents/MacOS/baaz-desktop");
        let genuine = dir.join("genuine");
        std::fs::copy(&driver, &genuine).unwrap();
        let evil = dir.join("evil");
        std::fs::copy("/usr/bin/false", &evil).unwrap();
        crate::helper_seal::tests::sign(&evil);
        let stop = std::sync::Arc::new(AtomicBool::new(false));
        let swapper = {
            let (stop, driver, genuine, evil, temp) = (stop.clone(), driver.clone(), genuine.clone(), evil.clone(), dir.join("next"));
            std::thread::spawn(move || {
                while !stop.load(Ordering::SeqCst) {
                    for source in [&evil, &genuine] {
                        let _ = std::fs::remove_file(&temp);
                        if std::fs::hard_link(source, &temp).is_ok() {
                            let _ = std::fs::rename(&temp, &driver);
                        }
                    }
                }
            })
        };
        let (mut ran, mut refused) = (0, 0);
        for _ in 0..60 {
            match spawn_sealed(&seal, driver.as_os_str(), &[], &[], &[]) {
                Ok(pid) => {
                    assert_eq!(reap(pid), 0, "only the sealed driver runs");
                    ran += 1;
                }
                Err(error) => {
                    assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied, "{error}");
                    refused += 1;
                }
            }
        }
        stop.store(true, Ordering::SeqCst);
        swapper.join().unwrap();
        std::fs::remove_dir_all(&dir).ok();
        assert_eq!(ran + refused, 60);
        assert!(refused > 0, "the loop raced the spawns");
    }

    /// No as-Baaz child starts without the seal read at launch (the tests
    /// have none), nor any program the seal does not name.
    #[test]
    fn nothing_starts_as_baaz_unchecked() {
        let error = spawn_in_new_session_as(OsStr::new("/bin/sleep"), &[OsString::from("2")], &[], &[], Responsibility::Baaz).expect_err("no seal");
        assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
        let dir = std::env::temp_dir().join(format!("baaz-as-baaz-other-{}", std::process::id()));
        let app = crate::helper_seal::tests::fake_app(&dir, "/bin/sleep");
        let seal = crate::helper_seal::tests::seal_of(&app).expect("the seal");
        let other = spawn_sealed(&seal, OsStr::new("/bin/sleep"), &[OsString::from("2")], &[], &[]).expect_err("not a sealed helper");
        assert_eq!(other.kind(), std::io::ErrorKind::PermissionDenied);
        std::fs::remove_dir_all(&dir).ok();
    }


    /// `env` and `env_remove` on the command shape the child's environment.
    #[test]
    fn command_env_applies_overrides_and_removals() {
        let mut command = std::process::Command::new("/bin/true");
        command.env("BAAZ_SPAWN_TEST", "1").env_remove("HOME");
        let env = command_env(&command);
        assert!(env.iter().any(|(k, v)| k == "BAAZ_SPAWN_TEST" && v == "1"));
        assert!(!env.iter().any(|(k, _)| k == "HOME"));
    }
}
