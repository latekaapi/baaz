//! The home folder of the account Baaz runs as.
//!
//! `HOME` is whatever the process was started with: `open -n --env
//! HOME=/tmp/x Baaz.app`, run from an agent's shell, would give a second
//! Baaz its own support folder and instance lock, and so a second app on the
//! person's grants. The account's home comes from the password database
//! instead, which the launching command cannot change.

use std::ffi::CStr;
use std::path::PathBuf;

/// The account's home folder: `HOME` when `honour_env` (builds with the
/// probe, whose tests and captures point it elsewhere), else the password
/// database's entry for this user, and `HOME` only when there is none.
pub fn home(honour_env: bool) -> PathBuf {
    let env = || std::env::var_os("HOME").filter(|home| !home.is_empty()).map(PathBuf::from);
    let found = if honour_env { env() } else { from_password_database().or_else(env) };
    found.unwrap_or_else(|| PathBuf::from("."))
}

/// `getpwuid_r(getuid())`'s home directory.
fn from_password_database() -> Option<PathBuf> {
    let mut buffer = vec![0 as libc::c_char; 4096];
    // SAFETY: `entry` and `buffer` outlive the call; the result points into
    // them; zeroed is a valid passwd to overwrite.
    unsafe {
        let mut entry: libc::passwd = std::mem::zeroed();
        let mut result: *mut libc::passwd = std::ptr::null_mut();
        let rc = libc::getpwuid_r(libc::getuid(), &mut entry, buffer.as_mut_ptr(), buffer.len(), &mut result);
        if rc != 0 || result.is_null() || entry.pw_dir.is_null() {
            return None;
        }
        let dir = CStr::from_ptr(entry.pw_dir).to_str().ok()?;
        (!dir.is_empty()).then(|| PathBuf::from(dir))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The password database's home is the account's, whatever `HOME` the
    /// process was given; only a build that honours the variable follows it.
    /// The variable is never changed here (tests share it): the account's
    /// home is checked against `dscl`, and an honouring call against `HOME`.
    #[test]
    fn the_accounts_home_comes_from_the_password_database() {
        let user = std::env::var("USER").or_else(|_| std::env::var("LOGNAME")).unwrap_or_default();
        let out = std::process::Command::new("/usr/bin/dscl").args([".", "-read", &format!("/Users/{user}"), "NFSHomeDirectory"]).output().expect("dscl");
        let listed = String::from_utf8_lossy(&out.stdout).split_whitespace().last().map(PathBuf::from).expect("a home in the directory");
        assert_eq!(from_password_database(), Some(listed.clone()));
        assert_eq!(home(false), listed);
        assert_eq!(home(true), std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(".")));
    }
}
