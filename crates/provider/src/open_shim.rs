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
//! A shell that starts as a login shell undoes `PATH`: Codex runs every
//! command through `$SHELL -lc`, and macOS's `/etc/zprofile` (`path_helper`)
//! puts `/usr/bin` back in front, so the system's `open` won again (seen live
//! 10 Dec). For zsh, the Mac's shell, the child also gets a `ZDOTDIR` of
//! Baaz's ([`ZSH_FILES`]): each file sources the person's own file of the
//! same name, unchanged, then puts [`dir`] back first. A bash login shell
//! keeps the system's `open`; the session note still says to show pages with
//! Baaz's browser tool.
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
# Never another Baaz: a copy started from here would hold the person's grants.
for arg in \"$@\"; do
  case \"$arg\" in
    sh.baaz|sh.baaz.*|[Bb]aaz|[Bb]aaz.app|*/[Bb]aaz.app|*/[Bb]aaz.app/*)
      echo \"open: Baaz is not opened from a session\" >&2; exit 1 ;;
  esac
done
if [ -n \"$BAAZ_OPEN_SESSION\" ] && [ -x \"$BAAZ_OPEN_BRIDGE\" ]; then
  exec \"$BAAZ_OPEN_BRIDGE\" --open -- \"$@\"
fi
exec /usr/bin/open \"$@\"
";

/// The shim's folder, for [`ZSH_FILES`].
pub const DIR_ENV: &str = "BAAZ_OPEN_DIR";
/// The person's own `ZDOTDIR` (their `$ZDOTDIR`, or `$HOME`), which Baaz's
/// zsh files source from.
pub const USER_ZDOTDIR_ENV: &str = "BAAZ_USER_ZDOTDIR";

/// Puts [`DIR_ENV`] first on `PATH` unless it is first already.
const ZSH_OPEN_FIRST: &str = "[ -n \"$BAAZ_OPEN_DIR\" ] && case \"$PATH\" in \"$BAAZ_OPEN_DIR\":*) ;; *) export PATH=\"$BAAZ_OPEN_DIR:$PATH\" ;; esac\n";

/// Baaz's zsh startup files, by name. Each sources the person's file of the
/// same name from their own `ZDOTDIR` with that `ZDOTDIR` in place (so their
/// files behave as they always do, and one that sets `ZDOTDIR` is kept),
/// then points `ZDOTDIR` back here for the next file and puts the shim
/// first. The last file of a start hands the person's `ZDOTDIR` back:
/// `.zlogin` for a login shell, `.zshrc` for an interactive one; a plain
/// `zsh -c` reads only `.zshenv` and keeps Baaz's, which only routes a
/// nested zsh through these files again.
pub const ZSH_FILES: [(&str, &str); 4] = [
    (
        ".zshenv",
        "# Baaz (A-009): your own .zshenv, then Baaz's open first on PATH.\n\
         __baaz_zdot=\"$ZDOTDIR\"\n\
         ZDOTDIR=\"${BAAZ_USER_ZDOTDIR:-$HOME}\"\n\
         [ -f \"$ZDOTDIR/.zshenv\" ] && . \"$ZDOTDIR/.zshenv\"\n\
         __baaz_user_zdot=\"$ZDOTDIR\"\n\
         ZDOTDIR=\"$__baaz_zdot\"\n",
    ),
    (
        ".zprofile",
        "# Baaz (A-009): your own .zprofile, then Baaz's open first on PATH.\n\
         ZDOTDIR=\"$__baaz_user_zdot\"\n\
         [ -f \"$ZDOTDIR/.zprofile\" ] && . \"$ZDOTDIR/.zprofile\"\n\
         __baaz_user_zdot=\"$ZDOTDIR\"\n\
         ZDOTDIR=\"$__baaz_zdot\"\n",
    ),
    (
        ".zshrc",
        "# Baaz (A-009): your own .zshrc, then Baaz's open first on PATH.\n\
         ZDOTDIR=\"$__baaz_user_zdot\"\n\
         [ -f \"$ZDOTDIR/.zshrc\" ] && . \"$ZDOTDIR/.zshrc\"\n\
         __baaz_user_zdot=\"$ZDOTDIR\"\n\
         [[ -o login ]] && ZDOTDIR=\"$__baaz_zdot\"\n",
    ),
    (
        ".zlogin",
        "# Baaz (A-009): your own .zlogin, then Baaz's open first on PATH.\n\
         ZDOTDIR=\"$__baaz_user_zdot\"\n\
         [ -f \"$ZDOTDIR/.zlogin\" ] && . \"$ZDOTDIR/.zlogin\"\n",
    ),
];

/// Baaz's `ZDOTDIR`: `<state_dir>/zdot`.
pub fn zdot_dir(state_dir: &Path) -> PathBuf {
    state_dir.join("zdot")
}

/// Write [`ZSH_FILES`] (each followed by the put-first line) into
/// [`zdot_dir`] where they differ. Returns the folder.
pub fn ensure_zdot(state_dir: &Path) -> std::io::Result<PathBuf> {
    let dir = zdot_dir(state_dir);
    std::fs::create_dir_all(&dir)?;
    for (name, body) in ZSH_FILES {
        let text = format!("{body}{ZSH_OPEN_FIRST}");
        let path = dir.join(name);
        if std::fs::read_to_string(&path).ok().as_deref() == Some(text.as_str()) {
            continue;
        }
        let tmp = dir.join(format!("{name}.{}.tmp", std::process::id()));
        std::fs::write(&tmp, &text)?;
        std::fs::rename(&tmp, &path)?;
    }
    Ok(dir)
}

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
/// the session's Page: `PATH` ([`path_first`] of `path`), `BROWSER`, the
/// script's variables for bridge `session`, and Baaz's zsh `ZDOTDIR` so a
/// login shell keeps the shim first. Empty when the script cannot be
/// written: the child keeps the system's `open`; without the zsh files, the
/// rest still holds for a shell that is not a login shell.
pub fn child_env(state_dir: &Path, bridge: &Path, socket: &Path, session: &str, path: &OsStr) -> Vec<(String, String)> {
    let Ok(script) = ensure(state_dir) else { return Vec::new() };
    let text = |value: &OsStr| value.to_string_lossy().into_owned();
    let mut zsh = Vec::new();
    if let Ok(zdot) = ensure_zdot(state_dir) {
        let user = std::env::var_os("ZDOTDIR").filter(|v| !v.is_empty()).or_else(|| std::env::var_os("HOME")).unwrap_or_default();
        zsh = vec![
            ("ZDOTDIR".to_owned(), text(zdot.as_os_str())),
            (USER_ZDOTDIR_ENV.to_owned(), text(&user)),
            (DIR_ENV.to_owned(), text(dir(state_dir).as_os_str())),
        ];
    }
    let mut env = vec![
        ("PATH".to_owned(), text(&path_first(state_dir, path))),
        ("BROWSER".to_owned(), text(script.as_os_str())),
        (BRIDGE_ENV.to_owned(), text(bridge.as_os_str())),
        (SOCKET_ENV.to_owned(), text(socket.as_os_str())),
        (SESSION_ENV.to_owned(), session.to_owned()),
        (TICKET_ENV.to_owned(), crate::bridge_token::open_ticket_for(session)),
    ];
    env.extend(zsh);
    env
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
        assert_eq!(get("ZDOTDIR"), Some(state.join("zdot").display().to_string()));
        assert_eq!(get(DIR_ENV), Some(bin.display().to_string()));
        let _ = std::fs::remove_dir_all(&state);
    }

    /// A-009, seen live 10 Dec: Codex runs commands through `zsh -lc`, and
    /// the Mac's `/etc/zprofile` put `/usr/bin` back in front of the shim.
    /// A real login zsh, with a home whose own files also move `/usr/bin`
    /// first, still finds Baaz's `open` — and still ran every one of the
    /// person's files.
    #[test]
    fn a_login_zsh_keeps_the_shim_first_and_runs_the_persons_files() {
        if !Path::new("/bin/zsh").exists() {
            return;
        }
        let state = scratch("zsh");
        let home = state.join("home");
        std::fs::create_dir_all(&home).expect("home");
        std::fs::write(home.join(".zshenv"), "export SEEN_ZSHENV=1\n").expect("zshenv");
        std::fs::write(home.join(".zprofile"), "export SEEN_ZPROFILE=1\nexport PATH=/usr/bin:$PATH\n").expect("zprofile");
        std::fs::write(home.join(".zlogin"), "export SEEN_ZLOGIN=1\n").expect("zlogin");
        let env = child_env(&state, Path::new("/app/mcp-bridge"), Path::new("/s/run.sock"), "req-z", OsStr::new("/usr/bin:/bin"));
        let mut cmd = std::process::Command::new("/bin/zsh");
        cmd.args(["-lc", "command -v open; echo $SEEN_ZSHENV$SEEN_ZPROFILE$SEEN_ZLOGIN; echo $ZDOTDIR"]).env_clear().env("HOME", &home).env_remove("ZDOTDIR");
        for (key, value) in &env {
            cmd.env(key, value);
        }
        cmd.env(USER_ZDOTDIR_ENV, &home);
        let out = cmd.output().expect("zsh runs");
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.first().copied(), Some(state.join("bin").join("open").to_str().unwrap()), "the shim first: {text}");
        assert_eq!(lines.get(1).copied(), Some("111"), "the person's .zshenv, .zprofile and .zlogin all ran: {text}");
        assert_eq!(lines.get(2).copied(), Some(home.to_str().unwrap()), "their ZDOTDIR handed back: {text}");
        let _ = std::fs::remove_dir_all(&state);
    }
}
