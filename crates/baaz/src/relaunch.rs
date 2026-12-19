//! Start this Baaz again once it has quit: what "Bring it back" (A-069)
//! needs, because the merge must run before any store opens.
//!
//! Not gpui's `restart`: that reopens the bundle through LaunchServices,
//! which starts it with launchd's environment, so a run on another state
//! folder (`BAAZ_STATE_DIR`, the check build) would come back on the default
//! one. A small shell waits for this process to leave (one Baaz per state
//! folder: a second launch while this one holds the lock would only bring
//! it forward), then for its provider children to leave (bounded), and
//! then runs the same executable with the same arguments,
//! environment and working folder. `posix_spawn` only (no `pre_exec`).

use std::process::Command;

/// The longest a relaunch waits for the children to leave, in tenths of a
/// second: past it, the next launch's sweep ends what is left.
const CHILD_WAIT_TENTHS: u32 = 100;

/// Spawn the waiter. The caller quits right after; `Err` only when the
/// waiter could not start, and then nothing will relaunch.
///
/// It also waits, up to [`CHILD_WAIT_TENTHS`] tenths of a second in all, for
/// this Baaz's own provider children (the pid ledger's entries) to leave:
/// each ends itself once its input closes. Otherwise the next launch's ledger
/// sweep ends them, SIGKILL after a quarter second, and a Muse killed while
/// writing its session index leaves a hot journal that a read-only reader
/// cannot open (20 Dec 2026: sidebar titles blank for two launches).
pub(crate) fn relaunch() -> std::io::Result<()> {
    let exe = std::env::current_exe()?;
    let children = provider::runtime::ledger::installed()
        .map(|ledger| ledger.own_children().iter().map(|entry| entry.child.pid.to_string()).collect::<Vec<_>>().join(" "))
        .unwrap_or_default();
    let script = format!(
        "while kill -0 \"$0\" 2>/dev/null; do sleep 0.1; done; \
         n=0; for p in $1; do while kill -0 \"$p\" 2>/dev/null && [ $n -lt {CHILD_WAIT_TENTHS} ]; do sleep 0.1; n=$((n+1)); done; done; \
         shift; exec \"$@\""
    );
    let mut command = Command::new("/bin/sh");
    command
        .arg("-c")
        .arg(script)
        .arg(std::process::id().to_string())
        .arg(children)
        .arg(exe)
        .args(std::env::args_os().skip(1));
    // In a session of its own, disclaimed. Not reaped: it outlives this
    // process, and launchd adopts it.
    provider::runtime::run::spawn(&command, provider::runtime::run::Io::NULL).map(drop)
}
