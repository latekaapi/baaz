//! Start this Baaz again once it has quit: what "Bring it back" (A-069)
//! needs, because the merge must run before any store opens.
//!
//! Not gpui's `restart`: that reopens the bundle through LaunchServices,
//! which starts it with launchd's environment, so a run on another state
//! folder (`BAAZ_STATE_DIR`, the check build) would come back on the default
//! one. A small shell waits for this process to leave (one Baaz per state
//! folder: a second launch while this one holds the lock would only bring
//! it forward) and then runs the same executable with the same arguments,
//! environment and working folder. `posix_spawn` only (no `pre_exec`).

use std::process::{Command, Stdio};

/// Spawn the waiter. The caller quits right after; `Err` only when the
/// waiter could not start, and then nothing will relaunch.
pub(crate) fn relaunch() -> std::io::Result<()> {
    let exe = std::env::current_exe()?;
    let script = "while kill -0 \"$0\" 2>/dev/null; do sleep 0.1; done; exec \"$@\"";
    let mut command = Command::new("/bin/sh");
    command
        .arg("-c")
        .arg(script)
        .arg(std::process::id().to_string())
        .arg(exe)
        .args(std::env::args_os().skip(1))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    // Not reaped: it outlives this process, and launchd adopts it.
    command.spawn().map(drop)
}
