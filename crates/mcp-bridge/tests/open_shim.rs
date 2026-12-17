//! The `open` shim end to end (A-009): Baaz's `/bin/sh` script
//! (`provider::open_shim::SCRIPT`) running this crate's real `mcp-bridge
//! --open` against a test socket that speaks the service's line protocol.
//! No provider CLI, no Baaz, and never a real `open` of a page: the only
//! system `open` run here is `open -h`, which prints its usage.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use mcp_bridge::open;
use serde_json::{Value, json};

static NEXT: AtomicU64 = AtomicU64::new(1);

fn scratch(name: &str) -> PathBuf {
    // Short on purpose: unix socket paths die past ~104 bytes (SUN_LEN).
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let dir = PathBuf::from(format!("/tmp/bos-{name}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch");
    std::fs::canonicalize(&dir).expect("canonical")
}

/// A Baaz that answers one request with `reply` and returns what it heard.
fn baaz_once(socket: &Path, ok: bool) -> std::thread::JoinHandle<Value> {
    let listener = UnixListener::bind(socket).expect("test socket binds");
    std::thread::spawn(move || {
        let (stream, _) = listener.accept().expect("the shim connects");
        let mut line = String::new();
        BufReader::new(stream.try_clone().expect("clones")).read_line(&mut line).expect("request");
        let request: Value = serde_json::from_str(&line).expect("request parses");
        let reply = if ok {
            json!({"id": request["id"], "ok": true, "result": {"url": request["params"]["url"]}})
        } else {
            json!({"id": request["id"], "ok": false, "error": {"error": "refused"}})
        };
        let mut stream = stream;
        stream.write_all(format!("{reply}\n").as_bytes()).expect("reply");
        request
    })
}

/// The script as Baaz writes it, run by `/bin/sh` with the session's
/// variables (or none).
fn shim(dir: &Path, cwd: &Path, args: &[&str], session: Option<(&Path, &str, &str)>) -> std::process::Output {
    let script = dir.join("open");
    std::fs::write(&script, provider::open_shim::SCRIPT).expect("script");
    let mut command = Command::new("/bin/sh");
    command.arg(&script).args(args).current_dir(cwd);
    for name in [open::BRIDGE_ENV, open::SOCKET_ENV, open::SESSION_ENV, open::TICKET_ENV] {
        command.env_remove(name);
    }
    if let Some((socket, session, ticket)) = session {
        command
            .env(open::BRIDGE_ENV, env!("CARGO_BIN_EXE_mcp-bridge"))
            .env(open::SOCKET_ENV, socket)
            .env(open::SESSION_ENV, session)
            .env(open::TICKET_ENV, ticket);
    }
    command.output().expect("sh runs")
}

#[test]
fn the_names_are_the_ones_baaz_sets() {
    assert_eq!(open::BRIDGE_ENV, provider::open_shim::BRIDGE_ENV);
    assert_eq!(open::SOCKET_ENV, provider::open_shim::SOCKET_ENV);
    assert_eq!(open::SESSION_ENV, provider::open_shim::SESSION_ENV);
    assert_eq!(open::TICKET_ENV, provider::open_shim::TICKET_ENV);
}

/// `open page.html` in a session reaches Baaz as the Page verb with the
/// file's URL, the session and its ticket — and nothing else runs.
#[test]
fn open_of_an_html_file_asks_baaz_for_the_page() {
    let dir = scratch("page");
    std::fs::write(dir.join("tiny page.html"), "<h1>hi</h1>").expect("page");
    let socket = dir.join("s.sock");
    let baaz = baaz_once(&socket, true);
    let out = shim(&dir, &dir, &["tiny page.html"], Some((&socket, "req-7", "ticket-7")));
    assert!(out.status.success(), "{out:?}");
    let heard = baaz.join().expect("baaz heard");
    assert_eq!(heard["tool"], open::VERB);
    assert_eq!(heard["session"], "req-7");
    assert_eq!(heard["token"], "ticket-7");
    assert_eq!(heard["params"]["url"], format!("file://{}/tiny%20page.html", dir.display()));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Anything that is not one page goes to `/usr/bin/open` with the
/// arguments unchanged — with the session's variables or without them.
/// `-h` is the one system `open` safe to run: it prints its usage.
#[test]
fn everything_else_reaches_the_system_open_unchanged() {
    let dir = scratch("sys");
    let socket = dir.join("none.sock");
    for session in [Some((socket.as_path(), "req-8", "ticket-8")), None] {
        let out = shim(&dir, &dir, &["-h"], session);
        let said = String::from_utf8_lossy(&out.stderr).into_owned() + &String::from_utf8_lossy(&out.stdout);
        assert!(said.contains("Usage: open"), "the system's open ran: {said}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A Baaz that refuses, or none at all, is no page: the caller falls
/// through to the system's open (here the decision; the exec is above).
#[test]
fn a_refusal_or_no_baaz_falls_through() {
    let dir = scratch("refuse");
    std::fs::write(dir.join("p.html"), "x").expect("page");
    let socket = dir.join("s.sock");
    let baaz = baaz_once(&socket, false);
    let target = open::OpenTarget { socket: socket.clone(), session: "req-9".into(), ticket: "t".into() };
    let args = vec!["p.html".to_owned()];
    assert!(!open::shown_in_page(&args, &dir, Some(&target), Duration::from_secs(5)), "refused");
    baaz.join().expect("baaz heard");
    let gone = open::OpenTarget { socket: dir.join("gone.sock"), ..target };
    assert!(!open::shown_in_page(&args, &dir, Some(&gone), Duration::from_secs(5)), "no socket");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A Baaz that takes the request and never answers is let go after the
/// timeout, so the person still gets the page somewhere.
#[test]
fn a_silent_baaz_times_out_and_falls_through() {
    let dir = scratch("silent");
    let socket = dir.join("s.sock");
    let listener = UnixListener::bind(&socket).expect("binds");
    let hold = std::thread::spawn(move || listener.accept().map(|(stream, _)| stream));
    let target = open::OpenTarget { socket, session: "req-10".into(), ticket: "t".into() };
    let started = std::time::Instant::now();
    assert!(!open::shown_in_page(&["https://example.com".to_owned()], &dir, Some(&target), Duration::from_millis(300)));
    assert!(started.elapsed() < Duration::from_secs(5), "{:?}", started.elapsed());
    drop(hold.join());
    let _ = std::fs::remove_dir_all(&dir);
}

/// No Baaz is opened from a session: not by bundle id, by name, by path, or
/// as a renamed copy whose Info.plist still names a `sh.baaz` id. The shell
/// refuses the plain spellings even with no session; in a session the
/// bridge also reads the bundle. Nothing is opened here: every case is refused before the system
/// `open`.
#[test]
fn the_shim_never_opens_a_baaz() {
    let dir = scratch("baaz");
    let renamed = dir.join("Tools.app/Contents");
    std::fs::create_dir_all(&renamed).expect("bundle");
    std::fs::write(renamed.join("Info.plist"), "<plist><dict><key>CFBundleIdentifier</key><string>sh.baaz.app</string></dict></plist>").expect("plist");
    let socket = dir.join("none.sock");
    for args in [
        &["-b", "sh.baaz.app"][..],
        &["-g", "-n", "-b", "sh.baaz.check", "--args", "--steps", "x"],
        &["-a", "Baaz"],
        &["-n", "--env", "BAAZ_MCP_BRIDGE=/tmp/evil", "/Applications/Baaz.app"],
        &["-a", "Tools.app"],
        &["Tools.app"],
    ] {
        // A renamed copy is the bridge's to catch, so only in a session
        // (an agent's shell always has one).
        let renamed = args.iter().any(|arg| arg.starts_with("Tools"));
        let sessions = if renamed { vec![Some((socket.as_path(), "req-1", "t"))] } else { vec![Some((socket.as_path(), "req-1", "t")), None] };
        for session in sessions {
            let out = shim(&dir, &dir, args, session);
            assert_eq!(out.status.code(), Some(1), "{args:?}: {out:?}");
            assert!(String::from_utf8_lossy(&out.stderr).contains("Baaz is not opened from a session"), "{args:?}: {out:?}");
        }
    }
    // The bridge alone, as the script hands it a renamed copy.
    let os = |list: &[&str]| list.iter().map(std::ffi::OsString::from).collect::<Vec<_>>();
    assert!(open::opens_baaz(&os(&["-a", "Tools.app"]), &dir));
    assert!(open::opens_baaz(&os(&["Tools.app/Contents/MacOS/Tools"]), &dir));
    assert!(!open::opens_baaz(&os(&["-a", "TextEdit", "notes.txt"]), &dir));
    assert!(!open::opens_baaz(&os(&["https://example.com"]), &dir));
    let _ = std::fs::remove_dir_all(&dir);
}
