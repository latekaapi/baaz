//! The helpers Baaz starts as itself are checked against the seal of the
//! Baaz that is running, read at launch
//! ([`provider_runtime::helper_seal`]).
//!
//! `baaz-desktop` (the desktop driver) and `mcp-bridge` (a terminal tab's
//! trampoline, for the moment before it disclaims) run on the person's
//! grants for Baaz, from `Contents/MacOS` inside the app, a folder the
//! person's own user (an agent's commands among them) can write. The seal
//! Baaz read at launch is vouched for by the running code's own signature,
//! not by the files on disk: a helper whose code-directory hash is not the
//! one it recorded does not start, even when the bundle was re-signed around
//! it after launch.
//!
//! A run outside an app bundle (`cargo run`, the tests) has no seal: a build
//! with the probe skips the check there, one without refuses.

use std::path::Path;

/// Verifies `helper` before Baaz starts it as itself. `Err` says why it must
/// not start.
pub(crate) fn verify(helper: &Path) -> Result<(), String> {
    match provider_runtime::helper_seal::launch() {
        Ok(seal) => seal.check_file(helper),
        Err(_) if cfg!(feature = "probe") && !running_from_an_app() => Ok(()),
        Err(error) => Err(error),
    }
}

/// Whether this process's executable sits in an `.app` bundle.
fn running_from_an_app() -> bool {
    std::env::current_exe().ok().and_then(|exe| exe.canonicalize().ok()).is_some_and(|exe| exe.ancestors().any(|dir| dir.extension().is_some_and(|ext| ext == "app")))
}
