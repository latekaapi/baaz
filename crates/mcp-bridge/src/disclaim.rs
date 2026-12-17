//! The terminal shell's trampoline: start one program so it answers to
//! macOS's privacy checks as itself, not as Baaz.
//!
//! Baaz's terminal tabs spawn their shell through a pty library that forks
//! (it needs `setsid` and `TIOCSCTTY` before exec), and a forked child keeps
//! Baaz's Accessibility and Screen Recording grants. So Baaz starts this
//! binary instead, by its own absolute path as the pty's launcher (so no link
//! or copy can be swapped in), with the shell's arguments and the real shell
//! in `PROGRAM_ENV`. This process keeps the pty's session and
//! controlling terminal, and spawns the shell with the responsibility
//! disclaimed (`posix_spawn` cannot do it in place: an exec keeps the
//! responsibility the process already had). The shell stays in the same
//! session, so it takes the terminal's foreground as any login shell does.
//! Hang-ups and terminations sent here are passed on; this process ends as
//! the shell ended.

use std::ffi::{CString, OsString};
use std::os::unix::ffi::OsStrExt as _;
use std::sync::atomic::{AtomicI32, Ordering};

/// Names the program to start. Removed from the program's own environment.
pub const PROGRAM_ENV: &str = "BAAZ_DISCLAIM_PROGRAM";

extern "C" {
    // libSystem (macOS 10.14+), private: no header ships it.
    fn responsibility_spawnattrs_setdisclaim(attrs: *mut libc::posix_spawnattr_t, disclaim: libc::c_int) -> libc::c_int;
}

static CHILD: AtomicI32 = AtomicI32::new(0);

extern "C" fn pass_on(signal: libc::c_int) {
    let child = CHILD.load(Ordering::SeqCst);
    if child > 0 {
        // SAFETY: `kill` is async-signal-safe.
        unsafe { libc::kill(child, signal) };
    }
}

/// The bridge's own flags: a call that starts with one is the bridge, a
/// stray [`PROGRAM_ENV`] or not.
const BRIDGE_FLAGS: &[&str] = &["--terminal", "--socket", "--session", "--tool-search", "--open", "-h", "--help"];

/// The program to start when this process was started as the trampoline:
/// [`PROGRAM_ENV`] is set and `first` (the first argument) is a shell's, not
/// one of the bridge's own flags.
pub fn requested(first: Option<&std::ffi::OsStr>) -> Option<OsString> {
    if first.is_some_and(|arg| BRIDGE_FLAGS.iter().any(|flag| arg == *flag)) {
        return None;
    }
    std::env::var_os(PROGRAM_ENV).filter(|program| !program.is_empty())
}

/// Start `program` with `args`, disclaimed, wait for it, and exit as it did.
pub fn run(program: OsString, args: Vec<OsString>) -> ! {
    let invalid = |what: &str| -> ! {
        eprintln!("baaz: the shell could not start: {what}");
        std::process::exit(127);
    };
    let Ok(path) = CString::new(program.as_bytes()) else { invalid("a NUL in its path") };
    let mut owned = vec![path.clone()];
    for arg in &args {
        let Ok(arg) = CString::new(arg.as_bytes()) else { invalid("a NUL in an argument") };
        owned.push(arg);
    }
    let mut argv: Vec<*mut libc::c_char> = owned.iter().map(|arg| arg.as_ptr().cast_mut()).collect();
    argv.push(std::ptr::null_mut());
    let mut env_owned = Vec::new();
    for (key, value) in std::env::vars_os() {
        if key == PROGRAM_ENV {
            continue;
        }
        let mut entry = key.as_bytes().to_vec();
        entry.push(b'=');
        entry.extend_from_slice(value.as_bytes());
        if let Ok(entry) = CString::new(entry) {
            env_owned.push(entry);
        }
    }
    let mut envp: Vec<*mut libc::c_char> = env_owned.iter().map(|entry| entry.as_ptr().cast_mut()).collect();
    envp.push(std::ptr::null_mut());

    let mut pid: libc::pid_t = 0;
    // SAFETY: the attribute object is initialised before use; every pointer
    // handed over outlives the call; argv and envp are NULL-terminated.
    let rc = unsafe {
        let mut attr: libc::posix_spawnattr_t = std::mem::zeroed();
        libc::posix_spawnattr_init(&mut attr);
        let mut none: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut none);
        libc::posix_spawnattr_setsigmask(&mut attr, &none);
        let mut all: libc::sigset_t = std::mem::zeroed();
        libc::sigfillset(&mut all);
        libc::sigdelset(&mut all, libc::SIGKILL);
        libc::sigdelset(&mut all, libc::SIGSTOP);
        libc::posix_spawnattr_setsigdefault(&mut attr, &all);
        libc::posix_spawnattr_setflags(&mut attr, (libc::POSIX_SPAWN_SETSIGMASK | libc::POSIX_SPAWN_SETSIGDEF) as libc::c_short);
        let disclaimed = responsibility_spawnattrs_setdisclaim(&mut attr, 1);
        let rc = if disclaimed == 0 {
            libc::posix_spawn(&mut pid, path.as_ptr(), std::ptr::null(), &attr, argv.as_ptr(), envp.as_ptr())
        } else {
            disclaimed
        };
        libc::posix_spawnattr_destroy(&mut attr);
        rc
    };
    if rc != 0 {
        invalid(&std::io::Error::from_raw_os_error(rc).to_string());
    }
    CHILD.store(pid, Ordering::SeqCst);
    for signal in [libc::SIGHUP, libc::SIGTERM, libc::SIGINT, libc::SIGQUIT, libc::SIGCONT] {
        // SAFETY: installs an async-signal-safe handler.
        unsafe { libc::signal(signal, pass_on as extern "C" fn(libc::c_int) as libc::sighandler_t) };
    }
    // A background process that touches the terminal gets SIGTTOU/SIGTTIN;
    // this one never does, but must not stop if a signal says so.
    // SAFETY: plain disposition changes.
    unsafe {
        libc::signal(libc::SIGTTOU, libc::SIG_IGN);
        libc::signal(libc::SIGTTIN, libc::SIG_IGN);
        libc::signal(libc::SIGTSTP, libc::SIG_IGN);
    }
    let mut status = 0;
    loop {
        // SAFETY: waits on our own child.
        let rc = unsafe { libc::waitpid(pid, &mut status, 0) };
        if rc == pid {
            break;
        }
        if std::io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
            std::process::exit(127);
        }
    }
    if libc::WIFSIGNALED(status) {
        let signal = libc::WTERMSIG(status);
        // SAFETY: restores the default action, then dies of the same signal.
        unsafe {
            libc::signal(signal, libc::SIG_DFL);
            libc::raise(signal);
        }
    }
    std::process::exit(libc::WEXITSTATUS(status));
}
