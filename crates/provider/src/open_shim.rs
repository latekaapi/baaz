//! The `open` shim on an agent's `PATH` (A-009).
//!
//! An agent that makes a page and runs `open page.html` (or `open
//! https://…`, or a tool that runs `$BROWSER`) reached LaunchServices and the
//! person's default browser, not the session's Page in Baaz. So a session
//! child with the bridge gets:
//!
//! * `<state dir>/bin/open` ([`SCRIPT`]) first on its `PATH`, and as
//!   `BROWSER`;
//! * the variables that script needs ([`child_env`]): the bridge binary, the
//!   socket, the bridge's session id and the session's open ticket
//!   ([`crate::bridge_token::open_ticket_for`] — never the bridge token,
//!   which stays out of the agent's shell).
//!
//! The script hands its arguments to `mcp-bridge --open`, which decides
//! (`mcp_bridge::open::route`): one web page or html file goes to the Page;
//! anything else, and everything when Baaz cannot be reached, goes to
//! `/usr/bin/open` unchanged. Without the variables (a shell that is not a
//! session's, a missing bridge) the script is `/usr/bin/open`.
//!
//! The names below are `mcp_bridge::open`'s (this crate does not depend on
//! the bridge; a bridge test holds them equal).

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

/// The bridge binary the script runs.
pub const BRIDGE_ENV: &str = "BAAZ_OPEN_BRIDGE";
/// Baaz's socket.
pub const SOCKET_ENV: &str = "BAAZ_OPEN_SOCKET";
/// The bridge's session id: the `--session` its MCP server was given.
pub const SESSION_ENV: &str = "BAAZ_OPEN_SESSION";
/// The session's open ticket. Not named `*TOKEN*`: Codex drops variables
/// named so from the shells it starts.
pub const TICKET_ENV: &str = "BAAZ_OPEN_TICKET";

/// The script, `/bin/sh` so it runs with no Baaz at all.
pub const SCRIPT: &str = "#!/bin/sh
# Baaz's open: a web page or html file goes to this session's Page in Baaz;
# everything else, and anything when Baaz cannot be reached, to /usr/bin/open.
if [ -n \"$BAAZ_OPEN_SESSION\" ] && [ -x \"$BAAZ_OPEN_BRIDGE\" ]; then
  exec \"$BAAZ_OPEN_BRIDGE\" --open -- \"$@\"
fi
exec /usr/bin/open \"$@\"
";

/// The folder the script lives in: `<state_dir>/bin`.
pub fn dir(state_dir: &Path) -> PathBuf {
    state_dir.join("bin")
}

/// Write the script into [`dir`] unless it is there already, executable.
/// Returns its path.
pub fn ensure(state_dir: &Path) -> std::io::Result<PathBuf> {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = dir(state_dir);
    let path = dir.join("open");
    let current = std::fs::read_to_string(&path).ok();
    let executable = std::fs::metadata(&path).is_ok_and(|meta| meta.permissions().mode() & 0o111 == 0o111);
    if current.as_deref() == Some(SCRIPT) && executable {
        return Ok(path);
    }
    std::fs::create_dir_all(&dir)?;
    let tmp = dir.join(format!(".open.{}.tmp", std::process::id()));
    std::fs::write(&tmp, SCRIPT)?;
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755))?;
    std::fs::rename(&tmp, &path)?;
    Ok(path)
}

/// `path` with [`dir`] in front, so the script is found before
/// `/usr/bin/open`.
pub fn path_first(state_dir: &Path, path: &OsStr) -> OsString {
    let mut out = dir(state_dir).into_os_string();
    if !path.is_empty() {
        out.push(":");
        out.push(path);
    }
    out
}

/// What a session child with the bridge starts with so its `open` reaches
/// the session's Page: `PATH` ([`path_first`] of `path`), `BROWSER` and the
/// script's variables for bridge `session`. Empty when the script cannot be
/// written: the child keeps the system's `open`.
pub fn child_env(state_dir: &Path, bridge: &Path, socket: &Path, session: &str, path: &OsStr) -> Vec<(String, String)> {
    let Ok(script) = ensure(state_dir) else { return Vec::new() };
    let text = |value: &OsStr| value.to_string_lossy().into_owned();
    vec![
        ("PATH".to_owned(), text(&path_first(state_dir, path))),
        ("BROWSER".to_owned(), text(script.as_os_str())),
        (BRIDGE_ENV.to_owned(), text(bridge.as_os_str())),
        (SOCKET_ENV.to_owned(), text(socket.as_os_str())),
        (SESSION_ENV.to_owned(), session.to_owned()),
        (TICKET_ENV.to_owned(), crate::bridge_token::open_ticket_for(session)),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("baaz-open-shim-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn the_script_is_written_once_and_executable() {
        use std::os::unix::fs::PermissionsExt as _;
        let state = scratch("write");
        let path = ensure(&state).expect("written");
        assert_eq!(path, state.join("bin").join("open"));
        assert_eq!(std::fs::read_to_string(&path).expect("reads"), SCRIPT);
        assert_eq!(std::fs::metadata(&path).expect("meta").permissions().mode() & 0o777, 0o755);
        std::fs::write(&path, "stale").expect("overwrite");
        ensure(&state).expect("rewritten");
        assert_eq!(std::fs::read_to_string(&path).expect("reads"), SCRIPT, "a stale script is replaced");
        let _ = std::fs::remove_dir_all(&state);
    }

    #[test]
    fn the_script_falls_through_without_a_session_and_hands_over_with_one() {
        assert!(SCRIPT.starts_with("#!/bin/sh\n"));
        assert!(SCRIPT.contains("exec \"$BAAZ_OPEN_BRIDGE\" --open -- \"$@\""), "{SCRIPT}");
        assert!(SCRIPT.trim_end().ends_with("exec /usr/bin/open \"$@\""), "the last word is the system's open");
        for name in [BRIDGE_ENV, SESSION_ENV] {
            assert!(SCRIPT.contains(name), "{name}");
        }
    }

    #[test]
    fn a_session_child_gets_the_shim_first_on_path_and_as_browser() {
        let state = scratch("env");
        let env = child_env(&state, Path::new("/app/mcp-bridge"), Path::new("/s/run.sock"), "req-1", OsStr::new("/opt/homebrew/bin:/usr/bin:/bin"));
        let get = |key: &str| env.iter().find(|(name, _)| name == key).map(|(_, value)| value.clone());
        let bin = state.join("bin");
        assert_eq!(get("PATH"), Some(format!("{}:/opt/homebrew/bin:/usr/bin:/bin", bin.display())));
        assert_eq!(get("BROWSER"), Some(bin.join("open").display().to_string()));
        assert_eq!(get(BRIDGE_ENV).as_deref(), Some("/app/mcp-bridge"));
        assert_eq!(get(SOCKET_ENV).as_deref(), Some("/s/run.sock"));
        assert_eq!(get(SESSION_ENV).as_deref(), Some("req-1"));
        assert_eq!(get(TICKET_ENV), Some(crate::bridge_token::open_ticket_for("req-1")));
        assert!(!env.iter().any(|(name, value)| name == crate::bridge_token::ENV || *value == crate::bridge_token::token_for("req-1")), "never the bridge token");
        let _ = std::fs::remove_dir_all(&state);
    }
}
