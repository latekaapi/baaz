//! The stdio bridge: a standalone diagnostic or the session tool relay.
//!
//! A smoke-test handle and a route, selected by flags:
//!
//! ```bash
//! mcp-bridge # one built-in `ping` tool on real stdin/stdout
//! mcp-bridge --terminal --socket <path> --session <id> # session tools
//! mcp-bridge --open -- <open args…> # the `open` shim's decision
//! mcp-bridge --tty-shell -- <shell> <args…> # a terminal tab's shell on its pty
//! ```
//!
//! Pipe NDJSON requests in, read NDJSON replies out. Session tools forward to Baaz's socket and
//! report when it is unavailable. `--open` is no server: it shows one page in
//! the session's Page, or runs `/usr/bin/open` with the arguments
//! ([`mcp_bridge::open`]).

use std::io::{BufReader, stdin, stdout};
use std::path::PathBuf;

use mcp_bridge::{ToolRegistry, serve_loop, terminal};
use mcp_bridge::terminal::TerminalTarget;

fn usage(error: &str) -> ! {
    if !error.is_empty() {
        eprintln!("error: {error}");
    }
    eprintln!("usage: mcp-bridge [--terminal --socket <path> --session <id> [--tool-search]] | --open -- <args…> | --tty-shell -- <shell> <args…>");
    std::process::exit(if error.is_empty() { 0 } else { 2 });
}

/// `--open`: show the page in the session's Page, else hand every argument,
/// unchanged, to the system's `open` (this process becomes it: an `exec`,
/// no child).
fn open(args: Vec<std::ffi::OsString>) -> ! {
    use mcp_bridge::open;
    use std::os::unix::process::CommandExt as _;
    let args = match args.first().and_then(|arg| arg.to_str()) {
        Some("--") => args[1..].to_vec(),
        _ => args,
    };
    // An argument that is not UTF-8 is no page: the system's, as given.
    let text: Option<Vec<String>> = args.iter().map(|arg| arg.to_str().map(str::to_owned)).collect();
    let target = open::OpenTarget::from_env(|name| std::env::var(name).ok());
    let cwd = std::env::current_dir().unwrap_or_default();
    if open::opens_baaz(&args, &cwd) {
        eprintln!("open: Baaz is not opened from a session");
        std::process::exit(1);
    }
    if text.is_some_and(|text| open::shown_in_page(&text, &cwd, target.as_ref(), open::REPLY_TIMEOUT)) {
        std::process::exit(0);
    }
    let error = std::process::Command::new(open::SYSTEM_OPEN).args(&args).exec();
    eprintln!("open: {error}");
    std::process::exit(1);
}

/// `TIOCSCTTY` on macOS (`_IO('t', 97)`), absent from `libc` there.
const TIOCSCTTY: libc::c_ulong = 0x2000_7461;

/// `--tty-shell`: a terminal tab's first process, which Baaz spawns
/// disclaimed as the leader of a new session with the pty on its stdin. The
/// pty becomes the session's controlling terminal (`TIOCSCTTY`), then this
/// process becomes the shell (an `exec`, the same pid): zsh opens its
/// terminal without taking it, so it must already be the session's. Nothing
/// here is trusted: it runs as itself, never as Baaz.
fn tty_shell(args: Vec<std::ffi::OsString>) -> ! {
    use std::os::unix::process::CommandExt as _;
    let args = match args.first().and_then(|arg| arg.to_str()) {
        Some("--") => &args[1..],
        _ => &args[..],
    };
    let Some((shell, rest)) = args.split_first() else { usage("--tty-shell needs a shell") };
    // SAFETY: an ioctl on stdin, the pty Baaz opened for this session.
    if unsafe { libc::ioctl(0, TIOCSCTTY, 0) } != 0 {
        eprintln!("mcp-bridge: the terminal could not be taken: {}", std::io::Error::last_os_error());
    }
    let error = std::process::Command::new(shell).args(rest).exec();
    eprintln!("mcp-bridge: {}: {error}", std::path::Path::new(shell).display());
    std::process::exit(127);
}

fn main() {
    if std::env::args_os().nth(1).is_some_and(|arg| arg == "--tty-shell") {
        tty_shell(std::env::args_os().skip(2).collect());
    }
    if std::env::args_os().nth(1).is_some_and(|arg| arg == "--open") {
        open(std::env::args_os().skip(2).collect());
    }
    let mut terminal = false;
    let mut tool_search = false;
    let mut socket: Option<PathBuf> = None;
    let mut session: Option<String> = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--terminal" => terminal = true,
            "--socket" => {
                socket = Some(PathBuf::from(args.next().unwrap_or_else(|| usage("--socket needs <path>"))));
            }
            "--session" => {
                session = Some(args.next().unwrap_or_else(|| usage("--session needs an id")));
            }
            // list five tools plus tool_search and tool_run (a provider
            // that loads every tool up front, over the 4k-token line).
            "--tool-search" => tool_search = true,
            "-h" | "--help" => usage(""),
            other => usage(&format!("unknown argument `{other}`")),
        }
    }
    let mut registry = ToolRegistry::new();
    if terminal {
        let (Some(socket), Some(session)) = (socket, session) else {
            usage("--terminal needs --socket <path> and --session <id>");
        };
        let token = std::env::var(terminal::TOKEN_ENV).ok().filter(|token| !token.is_empty());
        let target = TerminalTarget { socket, session, token };
        mcp_bridge::register_baaz_tools(&mut registry, &target);
        if tool_search {
            registry.set_tool_search(&mcp_bridge::ALWAYS_ON_TOOL_NAMES);
        }
    } else {
        mcp_bridge::register_ping(&mut registry).expect("fresh registry takes ping");
    }
    let stdin = stdin();
    let mut out = stdout();
    if let Err(e) = serve_loop(BufReader::new(stdin.lock()), &mut out, &registry) {
        eprintln!("mcp-bridge: {e}");
        std::process::exit(1);
    }
}
