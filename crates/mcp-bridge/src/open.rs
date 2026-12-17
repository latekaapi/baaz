//! `mcp-bridge --open <args…>`: the `open` shim's decision (A-009).
//!
//! Baaz puts a `/bin/sh` script named `open` first on a session agent's
//! `PATH`, and names it as `BROWSER` (`provider::open_shim`). With the
//! session's variables set it runs this mode. One web page or html file
//! ([`crate::open::route`]) is sent to the session's Page over Baaz's socket ([`crate::open::show`]);
//! everything else — flags, several targets, other files and schemes — and
//! every failure to reach Baaz goes to `/usr/bin/open` with the arguments
//! exactly as given. The shim fails open: the agent's `open` never does less
//! than the system's would.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Value, json};

/// The socket verb the shim sends: show `params.url` in the session's Page.
/// The service checks the open ticket for it, not the bridge token, and
/// serves it as `browser_navigate`.
pub const VERB: &str = "page_open";

/// The bridge binary the script runs (`provider::open_shim::BRIDGE_ENV`).
pub const BRIDGE_ENV: &str = "BAAZ_OPEN_BRIDGE";
/// Baaz's socket (`provider::open_shim::SOCKET_ENV`).
pub const SOCKET_ENV: &str = "BAAZ_OPEN_SOCKET";
/// The bridge's session id (`provider::open_shim::SESSION_ENV`).
pub const SESSION_ENV: &str = "BAAZ_OPEN_SESSION";
/// The session's open ticket (`provider::open_shim::TICKET_ENV`).
pub const TICKET_ENV: &str = "BAAZ_OPEN_TICKET";

/// The system's `open`, where everything the Page does not take goes.
pub const SYSTEM_OPEN: &str = "/usr/bin/open";

/// How long the shim waits for Baaz to show the page before it gives the
/// arguments to [`SYSTEM_OPEN`] instead.
pub const REPLY_TIMEOUT: Duration = Duration::from_secs(10);

/// Where one `open` goes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Route {
    /// The session's Page, at this URL.
    Page(String),
    /// `/usr/bin/open`, with the arguments unchanged.
    System,
}

/// Where `open <args>` run in `cwd` goes: the Page for exactly one target
/// that is an `http`, `https` or `file` URL, or an existing `.html`/`.htm`
/// file (relative to `cwd`) as its `file://` URL; the system's `open` for
/// anything else — any flag (`-a`, `-b`, `-R`, `-e`, …), several targets, a
/// folder, another kind of file, a missing file, another scheme.
pub fn route(args: &[String], cwd: &Path) -> Route {
    let [target] = args else { return Route::System };
    if target.starts_with('-') || target.is_empty() {
        return Route::System;
    }
    let lower = target.to_ascii_lowercase();
    if ["http://", "https://", "file://"].iter().any(|scheme| lower.starts_with(scheme)) {
        return Route::Page(target.clone());
    }
    let html = Path::new(target)
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("html") || ext.eq_ignore_ascii_case("htm"));
    if !html {
        return Route::System;
    }
    let path = cwd.join(target);
    if !path.is_file() {
        return Route::System;
    }
    let path = std::fs::canonicalize(&path).unwrap_or(path);
    Route::Page(file_url(&path))
}

/// `path` (absolute) as a `file://` URL, every byte outside the unreserved
/// set and `/` percent-encoded.
pub fn file_url(path: &Path) -> String {
    use std::os::unix::ffi::OsStrExt as _;
    let mut url = String::from("file://");
    for &byte in path.as_os_str().as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'-' | b'.' | b'_' | b'~') {
            url.push(byte as char);
        } else {
            url.push_str(&format!("%{byte:02X}"));
        }
    }
    url
}

/// The session the shim speaks for, from the variables Baaz set.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenTarget {
    /// Baaz's socket.
    pub socket: PathBuf,
    /// The bridge's session id.
    pub session: String,
    /// The session's open ticket.
    pub ticket: String,
}

impl OpenTarget {
    /// The target `var` describes, when every variable is set and non-empty.
    pub fn from_env(var: impl Fn(&str) -> Option<String>) -> Option<Self> {
        let get = |name: &str| var(name).filter(|value| !value.is_empty());
        Some(Self { socket: PathBuf::from(get(SOCKET_ENV)?), session: get(SESSION_ENV)?, ticket: get(TICKET_ENV)? })
    }
}

/// Ask Baaz to show `url` in `target`'s Page and wait up to `timeout` for
/// its answer. `Err` says why not: no socket, a refusal, no answer.
pub fn show(target: &OpenTarget, url: &str, timeout: Duration) -> Result<(), String> {
    let mut stream = UnixStream::connect(&target.socket).map_err(|e| format!("Baaz is not reachable: {e}"))?;
    stream.set_write_timeout(Some(timeout)).map_err(|e| e.to_string())?;
    stream.set_read_timeout(Some(timeout)).map_err(|e| e.to_string())?;
    let request = json!({
        "id": 1,
        "session": target.session,
        "token": target.ticket,
        "tool": VERB,
        "params": {"url": url},
    });
    stream
        .write_all(format!("{request}\n").as_bytes())
        .and_then(|()| stream.flush())
        .map_err(|e| format!("Baaz did not take the request: {e}"))?;
    let mut line = String::new();
    BufReader::new(&stream).read_line(&mut line).map_err(|e| format!("Baaz did not answer: {e}"))?;
    let reply: Value = serde_json::from_str(line.trim()).map_err(|e| format!("Baaz answered oddly: {e}"))?;
    if reply.get("ok") == Some(&Value::Bool(true)) {
        return Ok(());
    }
    Err(reply
        .pointer("/error/error")
        .and_then(Value::as_str)
        .or_else(|| reply.get("error").and_then(Value::as_str))
        .unwrap_or("Baaz refused the page")
        .to_owned())
}

/// The bundle ids `open` never starts from a session: any Baaz build's
/// (`sh.baaz.app`, `sh.baaz.check`, their helpers).
pub const BAAZ_ID_PREFIX: &str = "sh.baaz";

/// Whether `open <args>` would start a Baaz: `-b sh.baaz…`, `-a` naming Baaz
/// or a bundle that is one, or any argument inside an `.app` whose
/// `Info.plist` names a `sh.baaz` id (so a renamed copy is caught too). A
/// second Baaz started by an agent is its own responsible process and holds
/// the person's grants.
pub fn opens_baaz(args: &[std::ffi::OsString], cwd: &Path) -> bool {
    let is_baaz_id = |id: &str| id.to_ascii_lowercase().starts_with(BAAZ_ID_PREFIX);
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let text = arg.to_string_lossy();
        match text.as_ref() {
            "-b" => {
                if args.next().is_some_and(|id| is_baaz_id(&id.to_string_lossy())) {
                    return true;
                }
            }
            "-a" => {
                let Some(app) = args.next() else { continue };
                let name = app.to_string_lossy();
                let bare = name.trim_end_matches('/').rsplit('/').next().unwrap_or("").trim_end_matches(".app").to_ascii_lowercase();
                if bare.starts_with("baaz") || bundle_of(&cwd.join(app)).is_some_and(|id| is_baaz_id(&id)) {
                    return true;
                }
            }
            _ if text.starts_with("--env") || text.starts_with('-') => {}
            _ => {
                if is_baaz_id(&text) || bundle_of(&cwd.join(arg)).is_some_and(|id| is_baaz_id(&id)) {
                    return true;
                }
            }
        }
    }
    false
}

/// The bundle id of the `.app` at or above `path`, read from its
/// `Contents/Info.plist` (XML or binary: the id is plain text in both).
fn bundle_of(path: &Path) -> Option<String> {
    let app = path.ancestors().find(|dir| dir.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("app")))?;
    let plist = std::fs::read(app.join("Contents/Info.plist")).ok()?;
    let text = String::from_utf8_lossy(&plist);
    let at = text.to_ascii_lowercase().find(BAAZ_ID_PREFIX)?;
    let id: String = text[at..].chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '.' || *c == '-').collect();
    Some(id)
}

/// Whether `open <args>` was shown in the Page; `false` means: run the
/// system's `open` with `args`. `target` is `None` outside a session.
pub fn shown_in_page(args: &[String], cwd: &Path, target: Option<&OpenTarget>, timeout: Duration) -> bool {
    let (Route::Page(url), Some(target)) = (route(args, cwd), target) else { return false };
    show(target, &url, timeout).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|arg| (*arg).to_owned()).collect()
    }

    /// A folder of its own per test (`name`): two tests sharing one raced,
    /// each removing the other's files mid-assert (seen 11 Dec).
    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("bridge-open-route-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("site dir")).expect("scratch");
        for file in ["page.html", "OLD.HTM", "notes.txt", "site dir/index.html"] {
            std::fs::write(dir.join(file), "x").expect("file");
        }
        std::fs::canonicalize(&dir).expect("canonical")
    }

    /// The routing table: which `open` goes to the Page, and which is the
    /// system's, unchanged.
    #[test]
    fn one_page_goes_to_the_page_and_everything_else_to_the_system() {
        let cwd = scratch("one_page_goes_to_the_page_and_everything_else_to_the_system");
        let page = |list: &[&str]| route(&args(list), &cwd);
        let file = |name: &str| Route::Page(file_url(&cwd.join(name)));
        assert_eq!(page(&["https://example.com/a?b=1"]), Route::Page("https://example.com/a?b=1".into()));
        assert_eq!(page(&["http://localhost:3000"]), Route::Page("http://localhost:3000".into()));
        assert_eq!(page(&["HTTPS://EXAMPLE.COM"]), Route::Page("HTTPS://EXAMPLE.COM".into()));
        assert_eq!(page(&["file:///tmp/x.html"]), Route::Page("file:///tmp/x.html".into()));
        assert_eq!(page(&["page.html"]), file("page.html"), "relative to the cwd");
        assert_eq!(page(&["./OLD.HTM"]), file("OLD.HTM"), ".htm, any case");
        let absolute = cwd.join("site dir/index.html");
        assert_eq!(page(&[absolute.to_str().expect("utf-8")]), file("site dir/index.html"));
        assert!(file_url(&absolute).ends_with("/site%20dir/index.html"), "{}", file_url(&absolute));
        for system in [
            &[][..],
            &["."],
            &["notes.txt"],
            &["missing.html"],
            &["site dir"],
            &["-a", "TextEdit", "notes.txt"],
            &["-a", "Safari", "https://example.com"],
            &["-b", "com.apple.Safari", "page.html"],
            &["-R", "page.html"],
            &["-e", "page.html"],
            &["page.html", "OLD.HTM"],
            &["https://a.example", "https://b.example"],
            &["mailto:someone@example.com"],
            &["x-apple.systempreferences:"],
            &["--", "page.html"],
            &[""],
        ] {
            assert_eq!(page(system), Route::System, "{system:?}");
        }
        let _ = std::fs::remove_dir_all(&cwd);
    }

    #[test]
    fn a_target_needs_every_variable() {
        let full = |name: &str| Some(format!("v-{name}"));
        let target = OpenTarget::from_env(full).expect("all set");
        assert_eq!(target.socket, PathBuf::from(format!("v-{SOCKET_ENV}")));
        for missing in [SOCKET_ENV, SESSION_ENV, TICKET_ENV] {
            assert!(OpenTarget::from_env(|name: &str| (name != missing).then(|| format!("v-{name}"))).is_none(), "{missing}");
            assert!(OpenTarget::from_env(|name: &str| Some(if name == missing { String::new() } else { format!("v-{name}") })).is_none(), "{missing} empty");
        }
    }

    #[test]
    fn with_no_baaz_the_page_falls_through_to_the_system() {
        let cwd = scratch("with_no_baaz_the_page_falls_through_to_the_system");
        let gone = OpenTarget { socket: cwd.join("no.sock"), session: "s".into(), ticket: "t".into() };
        assert!(!shown_in_page(&args(&["https://example.com"]), &cwd, Some(&gone), Duration::from_millis(200)));
        assert!(!shown_in_page(&args(&["https://example.com"]), &cwd, None, Duration::from_millis(200)), "outside a session");
        let _ = std::fs::remove_dir_all(&cwd);
    }
}
