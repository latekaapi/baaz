//! The Unix socket service for Baaz's agent tools.
//!
//! The app serves the `docs/14-terminal.md` §4 contract on
//! `<support_dir>/run/terminal-<pid>.sock` (dir `0700`, socket `0600`).
//! Every route — the session-MCP relay, the plugin relay, the shell CLI —
//! is a thin client of this socket, so the tools and the tab rules do not
//! change with the route.
//!
//! # Thread model
//!
//! One listener thread accepts connections; one thread per connection reads
//! line-delimited JSON requests (`{id, session, tool, params}`) and blocks
//! on a reply channel. No socket thread ever touches gpui: each request is
//! queued, and the UI-thread pump calls [`TerminalService::drain`] to execute it against
//! [`TerminalHost`] (and the browser registry, for `browser_*`) and
//! answers. A `terminal_run` with `wait: exit` stays a [`PendingRun`]
//! across drains: each drain pumps the tab once and checks the block, so a
//! long run never stalls a frame and the UI never blocks. A `browser_*`
//! evaluation likewise stays pending in [`PageTools`] across drains: each drain
//! sends at most one script and collects what the page answered, so a slow
//! page never stalls a frame either.
//!
//! The socket serves registered sessions. Each request carries a session
//! token, which is checked before the call queues. The owning service
//! removes its socket at shutdown, and launch sweeps sockets of dead processes.
//!
//! Every `terminal_run`, and every command line `terminal_send` types at the
//! prompt of a tab the agent opened, is recorded on the host as the calling
//! session's task: the Tasks view and the row's "N commands".
//!
//! Terminal output belongs in the socket replies. Diagnostics here only
//! describe the lifecycle of the listener.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use aui_terminal::{BlockAuthor, TextCursor};
#[cfg(feature = "probe")]
#[cfg(test)]
use base64::Engine as _;
use gpui::{App, Entity};
use mcp_bridge::names::{self, ToolFamily, BROWSER_TOOL_NAMES, TOOL_NAMES};
use mcp_bridge::terminal::UNAVAILABLE;
use serde_json::{Value, json};

use super::{TabOwner, TerminalHost, title_from_command};
mod desktop_tools;
use desktop_tools::{DesktopDriver, DesktopTools, Work};
pub(crate) use desktop_tools::{Activity, ActivityLine, Check, Checked, SetupView};
#[cfg(any(test, feature = "probe"))]
pub(crate) use desktop_tools::DesktopOffView;
#[cfg(any(test, feature = "probe"))]
pub(crate) use desktop_tools::Setup;
mod page_tools;
use page_tools::PageTools;
pub(crate) use page_tools::{AgentActivity, TabsCall, answer_tabs, browser_url_allowed, WAKE_TAB};

/// `terminal_run` output is head+tail capped at this many bytes.
pub const RUN_OUTPUT_CAP: usize = 4_096;
/// `terminal_read`'s default `max_bytes`.
pub const READ_DEFAULT_MAX: usize = 4_096;
/// `terminal_read`'s maximum `max_bytes`.
pub const READ_MAX: usize = 32_768;

/// The pump's pace while something waits ([`TerminalService::pace`]).
const PACE_SOON: Duration = Duration::from_millis(15);

/// The pace once every waiting run is older than [`LONG_RUN`]: a build that
/// takes minutes needs no answer within a frame.
const PACE_LONG_RUN: Duration = Duration::from_millis(100);

/// How long a run's block is waited for ([`MarkWatch`]).
const MARK_WAIT: Duration = Duration::from_secs(30);

/// See [`PACE_LONG_RUN`].
const LONG_RUN: Duration = Duration::from_secs(3);

/// `terminal_run`'s default `timeout_ms`.
pub const RUN_DEFAULT_TIMEOUT_MS: u64 = 30_000;
/// `terminal_run`'s maximum `timeout_ms`.
pub const RUN_MAX_TIMEOUT_MS: u64 = 600_000;
/// The longest the listener polls for a new connection before checking shutdown.
const ACCEPT_POLL: Duration = Duration::from_millis(250);
/// The socket path for a support dir and pid:
/// `<support_dir>/run/terminal-<pid>.sock`.
pub fn socket_path_for(support_dir: &Path, pid: u32) -> PathBuf {
    support_dir.join("run").join(format!("terminal-{pid}.sock"))
}

/// The longest socket path that can ever bind: `sun_path` holds 104 bytes
/// with the trailing NUL, so 103 bytes of path is the ceiling (macOS and
/// Linux agree here). Anything longer fails the bind outright.
const MAX_SOCKET_PATH_LEN: usize = 103;

/// A socket path's length in bytes, as the kernel measures it.
fn socket_path_len(path: &Path) -> usize {
    path.as_os_str().as_bytes().len()
}

/// One lifecycle line on stderr with the app's `baaz: ` prefix: binds and
/// bind errors only. Terminal contents belong in socket replies.
fn terminal_note(message: std::fmt::Arguments<'_>) {
    use std::io::Write as _;
    let _ = std::io::stderr().write_fmt(format_args!("baaz: {message}\n"));
}

/// A 32-bit FNV-1a hash: stable across processes (unlike the default
/// hasher), so two windows over the same support dir reroute at the same
/// fallback name and the second still recognises the first's live socket.
fn fnv1a32(bytes: &[u8]) -> u32 {
    let mut hash: u32 = 0x811c_9dc5;
    for byte in bytes {
        hash ^= u32::from(*byte);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    hash
}

/// The short private dir the over-long fallback lives under:
/// `/tmp/baaz-<uid>/`. Created `0700`, and refused unless it is a directory
/// this uid owns with exactly `0700` — a foreign or loosened directory is
/// never trusted with the socket, and the caller serves nothing instead.
fn fallback_dir() -> Option<PathBuf> {
    // SAFETY: `getuid` takes no arguments and always succeeds.
    let uid = unsafe { libc::getuid() };
    let dir = PathBuf::from(format!("/tmp/baaz-{uid}"));
    let _ = std::fs::create_dir_all(&dir);
    let meta = std::fs::symlink_metadata(&dir).ok()?;
    if !meta.is_dir() || meta.uid() != uid {
        return None;
    }
    if meta.permissions().mode() & 0o777 != 0o700 {
        return None;
    }
    Some(dir)
}

/// The short fallback for an over-long socket path:
/// `/tmp/baaz-<uid>/t-<8 hex of the support dir>-<pid>.sock`. `None` when
/// the private dir cannot be trusted (see [`fallback_dir`]).
fn fallback_socket_path(support_dir: &Path, pid: u32) -> Option<PathBuf> {
    let dir = fallback_dir()?;
    let hash = fnv1a32(support_dir.as_os_str().as_bytes());
    Some(dir.join(format!("t-{hash:08x}-{pid}.sock")))
}

/// A process-unique fake pid for test Harnesses: each Harness serves a
/// socket name no other Harness in this test process shares, so Harness
/// tests never race for ownership of one pid name. Test-only in practice
/// (production always passes the real pid through [`TerminalService::start`]).
pub(crate) fn next_isolated_pid() -> u32 {
    static NEXT: AtomicU32 = AtomicU32::new(1_000_000);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// A unique short socket dir per test Harness (`/tmp/bh-<pid>-<counter>`):
/// short so the socket always binds, unique so no two Harnesses in one test
/// process share it.
#[cfg(feature = "probe")]
#[cfg(test)]
pub(crate) fn test_socket_dir() -> PathBuf {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let dir = PathBuf::from(format!("/tmp/bh-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("test socket dir");
    dir
}

/// A restrictive process umask held while the run dir and socket are
/// created, restored on drop. `umask` is process-wide, so a static lock
/// serialises holders: without it two concurrent starts could restore in
/// the wrong order and leak one caller's wider mask into the other's
/// window.
struct UmaskGuard {
    previous: libc::mode_t,
    _lock: std::sync::MutexGuard<'static, ()>,
}

static UMASK_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

impl UmaskGuard {
    fn restrict() -> Self {
        let lock = UMASK_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        // SAFETY: `umask` always succeeds and is async-signal-safe; the
        // previous mask is restored in `drop`, and the static lock keeps
        // concurrent holders from interleaving set/restore pairs.
        let previous = unsafe { libc::umask(0o077) };
        Self { previous, _lock: lock }
    }
}

impl Drop for UmaskGuard {
    fn drop(&mut self) {
        // SAFETY: restoring the mask this guard replaced.
        unsafe {
            libc::umask(self.previous);
        }
    }
}

/// The service: session registry, request queue, pending runs, and the
/// socket's lifecycle. One service per window owns its socket; it is not
/// `Clone`, so a drop always means quit and always removes the socket.
pub struct TerminalService {
    shared: Arc<Shared>,
    aliases: Rc<SessionAliases>,
    pub(crate) page_tools: PageTools,
    /// The `desktop_*` tools: other apps' windows, read and driven from a
    /// worker thread.
    desktop_tools: DesktopTools,
    /// docs/90 11.8: what agents typed on each tab's line since its last
    /// Enter, by tab id ([`Self::lines_after`]). Dropped with the Enter; a
    /// closed tab's entry is never read again (ids are not reused).
    typed: std::cell::RefCell<HashMap<String, String>>,
    socket_path: PathBuf,
    shutdown: Arc<AtomicBool>,
    /// Whether this window bound the socket (false when another window kept
    /// the name): only the owner removes it on quit.
    owned: bool,
    /// The listener thread, joined on drop so removal never races a still
    /// bound socket.
    accept: std::sync::Mutex<Option<std::thread::JoinHandle<()>>>,
    /// The other end of `Shared::wake`, until the pump takes it.
    woken: std::sync::Mutex<Option<futures::channel::mpsc::UnboundedReceiver<()>>>,
}

#[derive(Default)]
struct SessionAliases {
    /// Spawn-time request ids a provider lane outgrew: Codex answers
    /// `OpenSession` with a server-minted thread id, while its bridge keeps
    /// calling with `--session <request_id>`. Maps request id → thread id so
    /// those calls still reach the lane's tabs and browser.
    entries: RefCell<HashMap<String, String>>,
}

impl SessionAliases {
    /// The lane id `session` now answers as: one alias chain, cycle-guarded.
    /// Unaliased ids answer as themselves, so this is safe to call blindly.
    fn resolve_session(&self, session: &str) -> String {
        let aliases = self.entries.borrow();
        let mut current = session.to_owned();
        for _ in 0..8 {
            match aliases.get(&current) {
                Some(next) if next != &current => current = next.clone(),
                _ => break,
            }
        }
        current
    }
}

struct Shared {
    host: Entity<TerminalHost>,
    /// Rung by a socket thread when it queues a job, so the UI-side pump
    /// sleeps until there is something to do (see [`TerminalService::pace`]).
    wake: futures::channel::mpsc::UnboundedSender<()>,
    sessions: Mutex<HashMap<String, PathBuf>>,
    queue: Mutex<VecDeque<Job>>,
    pending: Mutex<Vec<PendingRun>>,
    /// Blocks a `wait: none` run (or a timed-out `wait: exit`) left behind:
    /// stamped agent-owned once each has appeared ([`MarkWatch`]).
    marks: Mutex<Vec<MarkWatch>>,
    activity: Mutex<Option<ActivityHook>>,
    /// What the harness does for the pane tools (13.4).
    pane: Mutex<Option<PaneHook>>,
    /// docs/90 2.4: the turns of a session's live runtime, for
    /// `session_read`.
    live_turns: Mutex<Option<LiveTurnsHook>>,
    /// docs/90 11.8, 12.1: who is asked before a command is typed.
    ask: Mutex<Option<AskHook>>,
    /// What one connection may take ([`ConnLimits::SERVED`]; tests
    /// shorten it).
    limits: Mutex<ConnLimits>,
    /// Connections being served now.
    conns: AtomicUsize,
}

/// What one socket connection may take: the longest request line, how long
/// the service waits for a line before it hangs up, and how many
/// connections it serves at once. A reply the service is still working on
/// is not a read, so a long `terminal_run` is never cut by the timeout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ConnLimits {
    pub max_line: usize,
    pub read_timeout: Duration,
    pub max_conns: usize,
}

impl ConnLimits {
    /// The app's: a 4 MiB request line, sent within 30 s, 64 connections.
    /// Each bridge call opens a connection of its own and writes at once.
    pub(crate) const SERVED: Self = Self { max_line: 4 << 20, read_timeout: Duration::from_secs(30), max_conns: 64 };
}

/// The refusal for a request line longer than [`ConnLimits::max_line`].
pub const REFUSED_TOO_LONG: &str = "refused: the request line is longer than Baaz's tools read";

/// The refusal for a connection past [`ConnLimits::max_conns`].
pub const REFUSED_BUSY: &str = "refused: too many connections to Baaz's tools are open; try again";

/// What the harness does when the agent runs something: show the terminal
/// where it sits (not focused) so the person can watch. Runs on the UI thread, inside `drain` —
/// which the harness calls from inside its own update — so the hook must
/// never synchronously update the entity that is draining: defer that work
/// with `cx.defer`, which runs at the end of the effect cycle with the
/// entity off the stack. A hook that updates the draining entity re-enters
/// it and aborts the app.
type ActivityHook = Box<dyn Fn(&mut App, Option<&str>) + Send + Sync>;

struct Job {
    id: Value,
    session: String,
    tool: String,
    params: Value,
    reply: mpsc::Sender<String>,
    /// What was asked about it and allowed ([`TerminalService::ask_first`]):
    /// it is not asked about twice, unless the line it would run has changed
    /// since, or the keys would now reach a different program or the shell.
    allowed: Option<((AskKind, String), Runs)>,
    /// docs/90 12.2: what the git words in it that may be aliases stand for
    /// (`None`: nothing), as [`TerminalService::look_up`] found them.
    aliases: HashMap<String, Option<String>>,
}

/// What a call would type, as the lines the terminal may run.
struct Typed {
    runs: Runs,
    /// What the agent typed first, then the lines the shell had drawn.
    lines: Vec<String>,
    /// Whether it hands a line over (Enter, Ctrl-D).
    enters: bool,
    /// How it reads when no line says anything.
    keys: String,
    /// Whether it types at all: text, or Enter.
    types: bool,
}

impl Typed {
    /// The git words in it that may be aliases and were not looked up.
    fn unknown_aliases(&self, known: &HashMap<String, Option<String>>) -> Vec<String> {
        let alias = |name: &str| known.get(name).cloned().flatten();
        let lines = self.lines.iter().filter(|_| self.enters);
        let mut names: Vec<String> = lines.flat_map(|line| provider::shell_guard::alias_names(line, &alias)).filter(|name| !known.contains_key(name)).collect();
        names.sort_unstable();
        names.dedup();
        names
    }

    /// What the person may have to be asked about, and how it reads on the
    /// card: a push, else any command or typed text.
    fn asks(&self, aliases: &HashMap<String, Option<String>>) -> Option<(AskKind, String)> {
        let alias = |name: &str| aliases.get(name).cloned().flatten();
        // What the agent typed, else the shortest drawn line (the longer
        // ones start with the prompt); the worst of them where they differ.
        let pushes = self.lines.iter().enumerate().filter(|_| self.enters).filter_map(|(at, line)| provider::shell_guard::push_in(line, &alias).map(|push| (push, at, line)));
        let worst = pushes.max_by_key(|(push, at, line)| (*push, *at == 0, std::cmp::Reverse(line.len())));
        if let Some((push, _, line)) = worst {
            return Some((AskKind::Push(push), line.trim().to_owned()));
        }
        // What the agent typed, else the line the shell drew, else the keys.
        let line = self.lines.iter().map(|line| line.trim()).find(|line| !line.is_empty());
        self.types.then(|| (AskKind::Command, line.unwrap_or(&self.keys).to_owned()))
    }
}

/// What an agent's terminal command waits for the person about.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AskKind {
    /// docs/90 12.1: any command, or text typed into the terminal.
    Command,
    /// docs/90 11.8: a command that sends work to a remote.
    Push(provider::shell_guard::Push),
    /// The first use of an app ([`Runs::App`]) in a session, which the
    /// agent may then use as far as its tier allows.
    DesktopApp(desktop_core::safety::Tier),
    /// A control in that app that sends, pays, deletes, uploads or signs
    /// in; asked every time.
    DesktopPress,
    /// A step that lands only with that app in front: the agent may bring
    /// it forward, over what the person is doing.
    DesktopFront,
    /// Starting an app from outside the session's project (the command is
    /// its path and arguments).
    DesktopLaunch,
    /// Starting an app built in the session's project: asked unless the
    /// session's mode runs commands without asking.
    DesktopLaunchInProject,
}

/// An agent's terminal command, held back until the harness replies.
pub struct TerminalAsk {
    /// The calling session (resolved to the lane's current id).
    pub session: String,
    pub kind: AskKind,
    /// The command line, as the terminal would run it.
    pub command: String,
    pub runs: Runs,
    pub reply: AskReply,
}

/// What would receive the input. A change of recipient needs a new answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Runs {
    /// A send at the prompt or inside a program. Match the row by what
    /// the tool was given, even if the approval also shows earlier input.
    Keys { program: Option<String>, preview: String, target: String },
    /// The terminal, as typed there.
    Terminal,
    /// Baaz itself, to check an agent's work (docs/90 12.9).
    Check,
    /// Another app on this Mac, through the desktop tools.
    App { name: String, bundle_id: String },
}

/// The answer to a [`TerminalAsk`]: type it, or tell the agent why not.
pub type AskReply = Box<dyn FnOnce(Result<(), String>) + Send>;

/// What the harness does for a [`TerminalAsk`] (deferred, like `BrowserOpenHook`).
type AskHook = Box<dyn Fn(&mut App, TerminalAsk) + Send + Sync>;

/// A `terminal_run` with `wait: exit` still in flight: the command is
/// pasted, `before` counts the blocks that predate it, and each drain pumps
/// the tab until the new block closes or the deadline passes. The command
/// keeps running either way — `timeout` only stops waiting.
struct PendingRun {
    id: Value,
    tab: String,
    before: usize,
    started: Instant,
    deadline: Instant,
    reply: mpsc::Sender<String>,
}

/// A pane tool's call, answered by the harness. `session` is the bridge's, resolved to the lane's current id; `root` its project root.
pub struct PaneCall {
    pub tool: String,
    pub session: String,
    pub root: PathBuf,
    pub params: Value,
    pub id: Value,
    pub reply: mpsc::Sender<String>,
}

impl PaneCall {
    /// Send the answer (from any thread).
    pub(crate) fn answer(&self, outcome: Result<Value, String>) {
        match outcome {
            Ok(value) => send(&self.reply, &self.id, true, value),
            Err(error) => send(&self.reply, &self.id, false, json!({"error": error})),
        }
    }
}

/// What the harness runs for a pane tool (deferred, like `BrowserOpenHook`).
type PaneHook = Box<dyn Fn(&mut App, PaneCall) + Send + Sync>;

/// Where a live session's turns go: `None` when no runtime holds it.
pub type LiveTurnsReply = Box<dyn FnOnce(Option<Vec<aui_protocol::Turn>>) + Send>;

/// docs/90 2.4: the harness's answer to "what does `session`'s live
/// runtime hold" — it replies once, through the [`LiveTurnsReply`].
type LiveTurnsHook = Box<dyn Fn(&mut App, String, LiveTurnsReply) + Send + Sync>;

/// A run the service already answered (`wait: none`, or a `wait: exit` that
/// timed out) whose block still wants the agent mark: `before` counts the
/// blocks that predate the run. Dropped once the block has appeared and is
/// stamped, or the tab goes away: later blocks are someone else's, and a dev
/// server's block stays open for hours, which kept the pump at full speed
///.
struct MarkWatch {
    tab: String,
    before: usize,
    since: Instant,
}

impl TerminalService {
    /// Serve on `<support_dir>/run/terminal-<pid>.sock` for this process.
    /// Best-effort: when the path is already live (a second window in this
    /// process) the service still registers sessions and drains, but owns
    /// no listener — the relay then reports the terminal unavailable
    /// rather than stealing the first window's socket.
    pub fn start(host: Entity<TerminalHost>, support_dir: &Path) -> Self {
        Self::start_at(host, support_dir, std::process::id())
    }

    /// Serve on [`socket_path_for`]`(support_dir, pid)`: the seam the tests
    /// drive with a temp dir standing in for the support dir. A computed
    /// path longer than [`MAX_SOCKET_PATH_LEN`] bytes can never bind, so
    /// the service reroutes at the short private fallback
    /// ([`fallback_socket_path`]) instead of silently disabling the tools.
    pub fn start_at(host: Entity<TerminalHost>, support_dir: &Path, pid: u32) -> Self {
        let primary = socket_path_for(support_dir, pid);
        if let Some(run) = primary.parent() {
            sweep_dead_sockets(run, pid);
        }
        // No world-readable window: a restrictive umask holds from the run
        // dir's creation through the bind and its chmod, so neither the dir
        // nor the socket ever carries group/other bits. `DirBuilder::mode`
        // is umask-proof on its own (`mkdir` applies `mode & !umask`), and
        // the umask covers the bind, whose mode the process would otherwise
        // choose. The trailing `set_permissions` tightens pre-existing
        // dirs; the guard restores the mask on every return below.
        let _umask = UmaskGuard::restrict();
        let (wake, woken) = futures::channel::mpsc::unbounded();
        let desktop_tools = DesktopTools::new(desktop_driver(), support_dir.join("desktop-runs"), wake.clone());
        let shared = Arc::new(Shared {
            host,
            wake,
            sessions: Mutex::new(HashMap::new()),
            queue: Mutex::new(VecDeque::new()),
            pending: Mutex::new(Vec::new()),
            marks: Mutex::new(Vec::new()),
            activity: Mutex::new(None),
            pane: Mutex::new(None),
            live_turns: Mutex::new(None),
            ask: Mutex::new(None),
            limits: Mutex::new(ConnLimits::SERVED),
            conns: AtomicUsize::new(0),
        });
        let aliases = Rc::new(SessionAliases::default());
        let page_tools = PageTools::new(aliases.clone());
        let shutdown = Arc::new(AtomicBool::new(false));
        // A computed path past the kernel's `sun_path` limit can never
        // bind: reroute at the short private fallback rather than serving
        // nothing with no trace. The stored path is whatever is bound (or
        // would be), so cleanup and the relay follow the reroute.
        let mut service = Self {
            aliases,
            page_tools,
            desktop_tools,
            typed: Default::default(),
            shared,
            socket_path: primary.clone(),
            shutdown,
            owned: false,
            accept: Mutex::new(None),
            woken: Mutex::new(Some(woken)),
        };
        let path = if socket_path_len(&primary) > MAX_SOCKET_PATH_LEN {
            match fallback_socket_path(support_dir, pid) {
                Some(short) => {
                    terminal_note(format_args!(
                        "terminal socket path {} is {} bytes; serving {} instead",
                        primary.display(),
                        socket_path_len(&primary),
                        short.display()
                    ));
                    short
                }
                None => {
                    terminal_note(format_args!(
                        "terminal socket path {} is {} bytes and the short fallback is unusable; the terminal is unavailable",
                        primary.display(),
                        socket_path_len(&primary)
                    ));
                    return service;
                }
            }
        } else {
            primary
        };
        if let Some(run_dir) = path.parent() {
            let _ = std::fs::DirBuilder::new().mode(0o700).create(run_dir);
            let _ = std::fs::set_permissions(run_dir, std::fs::Permissions::from_mode(0o700));
        }
        // A leftover file from a crashed run binds fine once removed; a
        // live socket means another window owns the name, so keep hands off.
        service.socket_path = path;
        let path = &service.socket_path;
        if path.exists() && UnixStream::connect(path).is_ok() {
            return service;
        }
        let _ = std::fs::remove_file(path);
        match UnixListener::bind(path) {
            Ok(listener) => {
                let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
                let _ = listener.set_nonblocking(true);
                terminal_note(format_args!("terminal socket bound at {}", path.display()));
                let worker = Arc::clone(&service.shared);
                let done = Arc::clone(&service.shutdown);
                service.accept = Mutex::new(Some(std::thread::spawn(move || accept_loop(listener, worker, done))));
                service.owned = true;
            }
            Err(error) => terminal_note(format_args!(
                "terminal socket bind failed for {} ({} bytes): {error}",
                path.display(),
                socket_path_len(path)
            )),
        }
        service
    }

    /// Serve connections under `limits` from the next one accepted.
    #[cfg(test)]
    pub(crate) fn set_conn_limits(&self, limits: ConnLimits) {
        *self.shared.limits.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = limits;
    }

    /// Where this service listens (or would, when another window owns it):
    /// what a relay beside the app is pointed at.
    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    /// Trust `id` (a session the app opened) for `project_root` (D53).
    /// Re-registering moves the session to the new root.
    pub fn register_session(&self, id: &str, project_root: PathBuf) {
        self.shared.sessions.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(id.to_owned(), project_root);
    }

    /// The root `id` is trusted for: where its agent's tabs open, and its
    /// Run's. Tests read it too.
    pub fn session_root(&self, id: &str) -> Option<PathBuf> {
        self.shared.sessions.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get(id).cloned()
    }

    /// What the harness runs on the UI thread when the agent starts
    /// something, with the session that started it (show the terminal,
    /// unfocused). Test hooks observe it instead.
    ///
    /// The hook fires inside [`drain`][TerminalService::drain], inside the
    /// draining entity's update: it must defer entity work with `cx.defer`
    /// rather than updating the draining entity inline (see [`ActivityHook`]).
    pub fn set_activity_hook(&self, hook: impl Fn(&mut App, Option<&str>) + Send + Sync + 'static) {
        *self.shared.activity.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Box::new(hook));
    }

    /// docs/90 2.4: how `session_read` reaches a session's live turns.
    /// Same re-entrancy rule as [`Self::set_activity_hook`]: it runs inside
    /// `drain`. Without one, a read is the store's alone.
    pub fn set_live_turns_hook(&self, hook: impl Fn(&mut App, String, LiveTurnsReply) + Send + Sync + 'static) {
        *self.shared.live_turns.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Box::new(hook));
    }

    /// docs/90 11.8, 12.1: who is asked before an agent's command is typed.
    /// Same re-entrancy rule as [`Self::set_activity_hook`]. Without one,
    /// it is refused: nobody could be asked.
    pub fn set_ask_hook(&self, hook: impl Fn(&mut App, TerminalAsk) + Send + Sync + 'static) {
        *self.shared.ask.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Box::new(hook));
    }

    /// What the harness does for a pane tool. Same re-entrancy rule as
    /// [`Self::set_activity_hook`]: it runs inside `drain`.
    pub fn set_pane_hook(&self, hook: impl Fn(&mut App, PaneCall) + Send + Sync + 'static) {
        *self.shared.pane.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Box::new(hook));
    }

    /// Revoke live access immediately. Shared children keep their bridge identity
    /// across archive until trusted again.
    pub fn forget_sessions(&self, sessions: &[String], delete: bool, kept_tokens: &[String]) {
        let (gone, keep) = {
            let mut aliases = self.aliases.entries.borrow_mut();
            let including_aliases = |ids: &[String]| {
                let mut ids: std::collections::HashSet<String> = ids.iter().cloned().collect();
                loop {
                    let more: Vec<_> = aliases.iter().filter(|(from, to)| ids.contains(*to) && !ids.contains(*from)).map(|(from, _)| from.clone()).collect();
                    if more.is_empty() { break; }
                    ids.extend(more);
                }
                ids
            };
            let gone = including_aliases(sessions);
            let keep = if delete { Default::default() } else { including_aliases(kept_tokens) };
            aliases.retain(|from, to| keep.contains(from) || (!gone.contains(from) && !gone.contains(to)));
            (gone, keep)
        };
        self.shared.sessions.lock().unwrap_or_else(std::sync::PoisonError::into_inner).retain(|id, _| !gone.contains(id));
        self.page_tools.forget_sessions(&gone, delete);
        // Its apps are let go and its waiting desktop calls answered; its
        // screenshots go with the core's forget (`desktop_runs_of`).
        self.desktop_tools.forget(&gone);
        for id in gone.difference(&keep) {
            provider::bridge_token::forget(id);
        }
    }

    /// Which of the service's maps still name `session`: what a forget is
    /// tested against.
    #[cfg(test)]
    pub(crate) fn holders_of(&self, session: &str) -> Vec<&'static str> {
        let lock = |held: bool, name: &'static str| held.then_some(name);
        let s = &self.shared;
        [
            lock(s.sessions.lock().unwrap_or_else(std::sync::PoisonError::into_inner).contains_key(session), "sessions"),
            lock(self.aliases.entries.borrow().iter().any(|(from, to)| from == session || to == session), "session_aliases"),
            lock(self.desktop_tools.holds(session), "desktop_asks"),
        ]
        .into_iter()
        .flatten()
        .chain(self.page_tools.holders_of(session))
        .collect()
    }

    /// Remember that `from` (a provider open's spawn-time request id) is now
    /// served as `to` (the lane's thread id): later tool calls naming `from`
    /// resolve to `to`. Called on the UI thread when the lane's thread id
    /// lands. Idempotent; `from == to` stores nothing. Tasks the lane's
    /// tools started under `from` follow it to `to`.
    pub fn alias_session(&self, from: &str, to: &str, cx: &mut App) {
        if from == to {
            return;
        }
        self.host().update(cx, |host, cx| host.rekey_tasks(from, to, cx));
        self.aliases.entries.borrow_mut()
            .insert(from.to_owned(), to.to_owned());
    }

    /// One capture of a walk on `page`: the answer comes as a tool's reply.
    pub(crate) fn run_on_page(&self, page: gpui::Entity<aui_webview::WebviewState>, capture: crate::browser::automation::measure::Capture) -> mpsc::Receiver<String> {
        let answer = self.page_tools.run_capture(page, capture);
        let _ = self.shared.wake.unbounded_send(());
        answer
    }

    /// The wake signal for the UI-side pump: one message per queued job.
    /// Taken once; `None` after.
    pub fn take_wake(&self) -> Option<futures::channel::mpsc::UnboundedReceiver<()>> {
        self.woken.lock().ok().and_then(|mut slot| slot.take())
    }

    /// How soon the next pass of [`Self::drain`] is due: at once while a
    /// queued job, a mark watch or a browser call waits, slower once the only
    /// thing waiting is a command that has run for a while, and `None` when a
    /// wake is enough.
    pub fn pace(&self) -> Option<Duration> {
        if !self.shared.queue.lock().unwrap_or_else(std::sync::PoisonError::into_inner).is_empty()
            || !self.shared.marks.lock().unwrap_or_else(std::sync::PoisonError::into_inner).is_empty()
            || self.page_tools.has_jobs()
        {
            return Some(PACE_SOON);
        }
        let pending = self.shared.pending.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let newest = pending.iter().map(|run| run.started.elapsed()).min()?;
        Some(if newest < LONG_RUN { PACE_SOON } else { PACE_LONG_RUN })
    }

    /// Answer what the socket threads queued and poll what still waits on the UI thread.
    /// `modes` reads a calling session's mode; `None` (no live session of
    /// that id) leaves the call to its token alone.
    pub fn drain(&self, cx: &mut App, modes: &ModeOf<'_>) {
        let jobs: Vec<Job> = self.shared.queue.lock().unwrap_or_else(std::sync::PoisonError::into_inner).drain(..).collect();
        for job in jobs {
            self.execute(job, cx, modes);
        }
        self.ask_desktop(Instant::now(), cx);
        self.poll_runs(cx);
        self.poll_marks(cx);
        self.page_tools.poll_jobs(cx);
    }

    /// How many runs are still waiting on their blocks. Tests read this;
    /// the app never needs it.
    #[cfg(feature = "probe")]
    #[cfg(test)]
    pub(crate) fn pending_runs(&self) -> usize {
        self.shared.pending.lock().unwrap_or_else(std::sync::PoisonError::into_inner).len()
    }

    fn execute(&self, job: Job, cx: &mut App, modes: &ModeOf<'_>) {
        // A provider lane outgrows its spawn-time request id (Codex serves
        // the server-minted thread id from then on): route the call under
        // the id the lane answers as now. Terminal tools key tabs by project
        // root so either id would find the same tabs; resolving keeps the
        // recorded origin on the lane's current id, like the browser tools.
        let session = self.aliases.resolve_session(&job.session);
        let root = match self.shared.sessions.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get(&session) {
            Some(root) => root.clone(),
            None => {
                send(&job.reply, &job.id, false, json!({"error": format!("unknown session: no session the app opened is named {}", job.session)}));
                return;
            }
        };
        // The session's mode refuses here what it refuses on the cards —
        // one table, `mcp_bridge::classes`, which the providers' hosts
        // answer by too — so a call that reaches the socket without its
        // provider having refused it (a token read off another process, a
        // provider whose mapping missed a tool) still cannot run what the
        // mode forbids. A call the mode asks about cannot be told from one
        // the provider already carded, so only a refusal is enforced here.
        if let Some(refusal) = modes(cx, &session).and_then(|mode| mode_refusal(&job.tool, &job.params, mode)) {
            send(&job.reply, &job.id, false, json!({"error": refusal}));
            return;
        }
        // docs/90 11.8, 12.1: the harness is asked about
        // every command before it is typed, whatever provider the session is
        // on; it lets one through where the mode or the person already did.
        if matches!(job.tool.as_str(), names::TERMINAL_RUN | names::TERMINAL_SEND) {
            // Refused outright whoever says yes, so nobody is asked.
            if self.owner_config_line(&job.tool, &root, &job.params, cx) {
                send(&job.reply, &job.id, false, json!({"error": provider::shell_guard::OWNER_CONFIG_REFUSAL}));
                return;
            }
            let typed = self.typed_in(&job, &root, cx);
            let unknown = typed.as_ref().map(|typed| typed.unknown_aliases(&job.aliases)).unwrap_or_default();
            if !unknown.is_empty() {
                self.look_up(unknown, root, job, cx);
                return;
            }
            let request = typed.and_then(|typed| Some((typed.asks(&job.aliases)?, typed.runs)));
            if let Some(asked) = request.filter(|asked| job.allowed.as_ref() != Some(asked)) {
                self.ask_first(session, asked, job, cx);
                return;
            }
        }
        // `terminal_run` sends its own replies: refusals and `wait: none`
        // answer at once, while `wait: exit` queues and answers later from
        // `poll_runs` — its reply channel rides the pending run, not this.
        if job.tool == names::TERMINAL_RUN {
            self.run(&root, Some(session.clone()), &job.params, &job.id, job.reply, cx);
            return;
        }
        // `browser_*` likewise sends its own replies: refusals answer at
        // once, while navigations and evaluations queue for
        // `poll_jobs` — their reply channels ride the pending item.
        let family = ToolFamily::of(&job.tool);
        if family == Some(ToolFamily::Browser) {
            self.page_tools.browser_tool(&session, &job.tool, &job.params, &job.id, job.reply, cx);
            return;
        }
        // Other apps' windows: answered from the desktop tools' own thread.
        if family == Some(ToolFamily::Desktop) {
            // A first call allows nothing: what the person allows comes
            // back on it ([`Self::ask_desktop`]).
            let allow = desktop_core::wire::Allow::default();
            let work = Work { session, tool: job.tool, params: job.params, id: job.id, reply: job.reply, allow };
            // An app is asked about before it starts, with its arguments.
            match desktop_tools::launch_ask(&work, &root) {
                Some(ask) => self.desktop_tools.ask(ask, work),
                None => self.desktop_tools.call(work),
            }
            return;
        }
        // past sessions and memory notes, answered on a worker
        // thread (baaz.db and the transcript store stay off this one).
        if family == Some(ToolFamily::Memory) {
            let Job { id, tool, params, reply, .. } = job;
            let reading = tool == names::SESSION_READ;
            let target = self.aliases.resolve_session(&super::memory_tools::read_target(&params, &session));
            let answer: LiveTurnsReply = Box::new(move |live| {
                std::thread::spawn(move || {
                    let root = root.to_string_lossy();
                    // docs/90 2.1: a Read-only worker reads only its lead's project.
                    let limit = matches!(tool.as_str(), names::SESSION_SEARCH | names::SESSION_READ).then(|| super::memory_tools::read_limit(&session, &root)).flatten();
                    match super::memory_tools::handle(&tool, &params, &root, &session, limit.as_deref(), live) {
                        Ok(result) => send(&reply, &id, true, result),
                        Err(error) => send(&reply, &id, false, json!({"error": error})),
                    }
                });
            });
            // docs/90 2.4: a session_read first asks the harness for the
            // read session's live turns (a Muse worker's unsettled answer).
            match self.shared.live_turns.lock().unwrap_or_else(std::sync::PoisonError::into_inner).as_ref() {
                Some(hook) if reading => hook(cx, target, answer),
                _ => answer(None),
            }
            return;
        }
        // –13.4: the pane tools, answered by the harness.
        // docs/90 6.4: the session's own commands go the same way.
        if matches!(family, Some(ToolFamily::Pane | ToolFamily::Orchestra | ToolFamily::OwnSession)) {
            let Job { id, tool, params, reply, .. } = job;
            let call = PaneCall { tool, session, root, params, id, reply };
            match self.shared.pane.lock().unwrap_or_else(std::sync::PoisonError::into_inner).as_ref() {
                Some(hook) => hook(cx, call),
                None => call.answer(Err("the pane tools are not available here".into())),
            }
            return;
        }
        let outcome: Result<Value, String> = match job.tool.as_str() {
            names::TERMINAL_LIST => self.list(&root, &session, cx),
            names::TERMINAL_OPEN => self.open(&root, Some(session.clone()), &job.params, cx),
            names::TERMINAL_READ => self.read(&root, &job.params, cx),
            names::TERMINAL_SCREEN => self.screen(&root, &job.params, cx),
            names::TERMINAL_SEND => self.send(&root, &session, &job.params, cx),
            names::TERMINAL_CLOSE => self.close(&root, &job.params, cx),
            names::TERMINAL_STOP => self.stop(&root, &session, &job.params, cx),
            other => {
                let mut names = TOOL_NAMES.to_vec();
                names.extend(BROWSER_TOOL_NAMES);
                Err(format!("unknown tool: {other} ({})", names.join(", ")))
            }
        };
        match outcome {
            Ok(result) => send(&job.reply, &job.id, true, result),
            Err(error) => send(&job.reply, &job.id, false, json!({"error": error})),
        }
    }
}

impl TerminalService {
    /// Stop serving and remove the socket — but only when this window bound
    /// it. A second window's service never owned the name, so it leaves the
    /// first window's socket alone. Joining the listener first makes the
    /// removal deterministic: no still-bound socket can answer a probe and
    /// no fresh bind after a crash can be mistaken for ours. The quit path
    /// calls this (a quit exits without dropping the window's views); a
    /// drop calls it too. A second call does nothing.
    pub fn shut_down(&self) {
        self.shutdown.store(true, Ordering::Release);
        let Some(accept) = self.accept.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take() else { return };
        let _ = accept.join();
        if self.owned {
            let _ = std::fs::remove_file(&self.socket_path);
        }
    }
}

impl Drop for TerminalService {
    fn drop(&mut self) {
        self.shut_down();
    }
}

/// Which driver answers this run's desktop calls
/// ([`crate::runtime::desktop_backend`]): the `baaz-desktop` child beside
/// Baaz's own executable, or the scripted fixture app.
fn desktop_driver() -> DesktopDriver {
    match crate::runtime::desktop_backend() {
        crate::runtime::DesktopBackend::Scripted => DesktopDriver::Scripted,
        crate::runtime::DesktopBackend::Native => {
            let beside = std::env::current_exe().ok().and_then(|exe| Some(exe.parent()?.join("baaz-desktop")));
            DesktopDriver::Native(beside.unwrap_or_else(|| PathBuf::from("baaz-desktop")))
        }
    }
}

fn send(reply: &mpsc::Sender<String>, id: &Value, ok: bool, payload: Value) {
    let mut envelope = serde_json::Map::with_capacity(3);
    envelope.insert("id".to_owned(), id.clone());
    envelope.insert("ok".to_owned(), Value::Bool(ok));
    envelope.insert(if ok { "result" } else { "error" }.to_owned(), payload);
    let _ = reply.send(serde_json::to_string(&Value::Object(envelope)).expect("reply serializes"));
}

fn accept_loop(listener: UnixListener, shared: Arc<Shared>, shutdown: Arc<AtomicBool>) {
    while !shutdown.load(Ordering::Acquire) {
        match listener.accept() {
            Ok((stream, _)) => {
                // Accepted sockets inherit the listener's nonblocking mode
                // on some platforms: without this, any reply past the
                // kernel buffer (~8 KB — every large `terminal_read`) fails
                // mid-write and drops the connection.
                if stream.set_nonblocking(false).is_err() {
                    continue;
                }
                // One thread per connection, so a bounded number of them:
                // one past the cap is told so and closed at once.
                let limits = *shared.limits.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                if shared.conns.load(Ordering::Acquire) >= limits.max_conns {
                    let mut stream = stream;
                    let _ = write_reply(&mut stream, &Value::Null, false, json!({"error": REFUSED_BUSY}));
                    continue;
                }
                shared.conns.fetch_add(1, Ordering::AcqRel);
                let worker = shared.clone();
                std::thread::spawn(move || {
                    let _served = Served(Arc::clone(&worker));
                    serve_conn(stream, worker, limits);
                });
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                wait_readable(&listener, ACCEPT_POLL);
            }
            Err(_) => {
                std::thread::sleep(ACCEPT_POLL);
            }
        }
    }
}

/// Remove `terminal-<pid>.sock` files in `run` whose process is gone.
///
/// Only names this service writes are touched, and never `own_pid`'s.
pub(crate) fn sweep_dead_sockets(run: &Path, own_pid: u32) -> usize {
    let Ok(entries) = std::fs::read_dir(run) else { return 0 };
    let mut removed = 0;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(pid) = name
            .to_str()
            .and_then(|n| n.strip_prefix("terminal-"))
            .and_then(|n| n.strip_suffix(".sock"))
            .and_then(|n| n.parse::<u32>().ok())
        else {
            continue;
        };
        if pid == own_pid || pid_alive(pid) {
            continue;
        }
        if std::fs::remove_file(entry.path()).is_ok() {
            removed += 1;
        }
    }
    removed
}

/// Whether a process with `pid` exists (signal 0 probes without sending).
fn pid_alive(pid: u32) -> bool {
    // SAFETY: kill(2) with signal 0 only checks permission and existence.
    let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
    rc == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// Block until `listener` has a connection waiting or `timeout` passes.
fn wait_readable(listener: &UnixListener, timeout: Duration) {
    use std::os::fd::AsRawFd;
    let mut fd = libc::pollfd { fd: listener.as_raw_fd(), events: libc::POLLIN, revents: 0 };
    // SAFETY: one valid pollfd for the duration of the call.
    let ready = unsafe { libc::poll(&mut fd, 1, timeout.as_millis() as libc::c_int) };
    if ready < 0 {
        std::thread::sleep(timeout);
    }
}

/// One connection being served: counted while it lives.
struct Served(Arc<Shared>);

impl Drop for Served {
    fn drop(&mut self) {
        self.0.conns.fetch_sub(1, Ordering::AcqRel);
    }
}

fn serve_conn(stream: UnixStream, shared: Arc<Shared>, limits: ConnLimits) {
    // A socket that cannot be cloned (out of descriptors) drops this one
    // connection, never the serving thread's process. Not logged: nothing
    // in this service writes to the app log.
    let Ok(read_half) = stream.try_clone() else { return };
    // A client that sends nothing is let go; the wait on a reply below is
    // not a read, so this never cuts a long run short.
    if read_half.set_read_timeout(Some(limits.read_timeout)).is_err() {
        return;
    }
    let mut reader = BufReader::new(read_half);
    let mut line = String::new();
    loop {
        line.clear();
        match (&mut reader).take(limits.max_line as u64 + 1).read_line(&mut line) {
            Ok(0) | Err(_) => return,
            Ok(_) => {}
        }
        if line.len() > limits.max_line {
            let _ = write_reply(reader.get_mut(), &Value::Null, false, json!({"error": REFUSED_TOO_LONG}));
            return;
        }
        if line.trim().is_empty() {
            continue;
        }
        let (id, session, tool, params) = match serde_json::from_str::<Value>(&line) {
            Ok(Value::Object(mut map)) => {
                let id = map.remove("id").unwrap_or(Value::Null);
                let session = map.remove("session").and_then(|v| v.as_str().map(str::to_owned));
                let token = map.remove("token").and_then(|v| v.as_str().map(str::to_owned));
                let tool = map.remove("tool").and_then(|v| v.as_str().map(str::to_owned));
                let params = map.remove("params").unwrap_or_else(|| json!({}));
                match (session, tool) {
                    // A-009: the agent's `open` of a page (the bridge's
                    // `--open`) carries the session's open ticket, which
                    // the agent's shell may hold, never the bridge token:
                    // it is served as `browser_navigate` of that URL on the
                    // session's own page, and as nothing else.
                    (Some(session), Some(tool)) if tool == mcp_bridge::open::VERB => {
                        if !provider::bridge_token::verify_open(&session, token.as_deref()) {
                            let _ = write_reply(reader.get_mut(), &id, false, json!({"error": REFUSED_TICKET}));
                            continue;
                        }
                        let url = params.get("url").cloned().unwrap_or(Value::Null);
                        (id, session, mcp_bridge::names::BROWSER_NAVIGATE.to_owned(), json!({"url": url}))
                    }
                    // The caller is who its token says: a call without its session's token is refused
                    // here, before anything is queued.
                    (Some(session), Some(_)) if !provider::bridge_token::verify(&session, token.as_deref()) => {
                        let _ = write_reply(reader.get_mut(), &id, false, json!({"error": REFUSED_TOKEN}));
                        continue;
                    }
                    (Some(session), Some(tool)) => (id, session, tool, params),
                    _ => {
                        let _ = write_reply(
                            reader.get_mut(),
                            &id,
                            false,
                            json!({"error": "malformed request: need {id, session, tool, params}"}),
                        );
                        continue;
                    }
                }
            }
            _ => {
                let _ = write_reply(
                    reader.get_mut(),
                    &Value::Null,
                    false,
                    json!({"error": "malformed request: need {id, session, tool, params}"}),
                );
                continue;
            }
        };
        let (tx, rx) = mpsc::channel();
        shared.queue.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push_back(Job { id: id.clone(), session, tool, params, reply: tx, allowed: None, aliases: HashMap::new() });
        let _ = shared.wake.unbounded_send(());
        // The socket thread waits; the UI thread answers in `drain`. A
        // dead UI (quit mid-request) drops the sender and unblocks this.
        // The reply is already the full `{id, ok, result | error}` line,
        // built once in `send` so ids echo exactly.
        let reply = rx.recv().unwrap_or_else(|_| {
            serde_json::to_string(&json!({"id": id, "ok": false, "error": {"error": UNAVAILABLE}}))
                .expect("reply serializes")
        });
        let stream = reader.get_mut();
        if stream.write_all(reply.as_bytes()).is_err() || stream.write_all(b"\n").is_err() {
            return;
        }
        if stream.flush().is_err() {
            return;
        }
    }
}

/// How [`TerminalService::drain`] reads a calling session's mode: the
/// harness asks the session's runtime.
pub type ModeOf<'a> = dyn Fn(&App, &str) -> Option<aui_protocol::PermissionMode> + 'a;

/// The start of the refusal for a tool the calling session's mode refuses.
pub const REFUSED_MODE: &str = "refused by this session's mode";

/// The refusal `mode` gives `tool` on the cards, when it refuses it
/// ([`mcp_bridge::classes::answer_call`]).
fn mode_refusal(tool: &str, params: &Value, mode: aui_protocol::PermissionMode) -> Option<String> {
    (mcp_bridge::classes::answer_call(tool, params, mode)? == mcp_bridge::classes::ToolAnswer::Refuse)
        .then(|| format!("{REFUSED_MODE} ({}): {tool} may not run here", mode.label()))
}

/// The refusal for a call without its session's bridge token.
pub const REFUSED_TOKEN: &str = "refused: this call did not carry its session's bridge token";

/// The refusal for a page open without its session's open ticket.
pub const REFUSED_TICKET: &str = "refused: this page open did not carry its session's open ticket";

/// Write one malformed-request reply line.
fn write_reply(stream: &mut UnixStream, id: &Value, ok: bool, payload: Value) -> std::io::Result<()> {
    let mut envelope = serde_json::Map::with_capacity(3);
    envelope.insert("id".to_owned(), id.clone());
    envelope.insert("ok".to_owned(), Value::Bool(ok));
    envelope.insert(if ok { "result" } else { "error" }.to_owned(), payload);
    let line = serde_json::to_string(&Value::Object(envelope)).expect("envelope serializes");
    stream.write_all(line.as_bytes())?;
    stream.write_all(b"\n")?;
    stream.flush()
}

/// The terminal tools. Each runs on the UI thread, inside `drain`, and reads
/// only the calling session's project: `root` is the registered root from
/// [`TerminalService::register_session`].
impl TerminalService {
    fn host(&self) -> &Entity<TerminalHost> {
        &self.shared.host
    }

    /// docs/90 5.9: every tab of the project, with who opened it —
    /// `owner` (`user` or `agent`, no provider name: ), the opening
    /// `session` and whether it is the caller's own (`mine`), so an agent
    /// finds its own job and leaves another session's alone.
    fn list(&self, root: &Path, caller: &str, cx: &mut App) -> Result<Value, String> {
        let tabs = self.host().read(cx).tabs_for(root).into_iter().map(|tab| {
            let session = tab.session.read(cx);
            let blocks = session.blocks();
            let last = blocks.len().checked_sub(1).map(|i| format!("{}:{i}", tab.id));
            let opened_by = tab.origin_session.as_deref().map(|origin| self.aliases.resolve_session(origin));
            json!({
                "tab": tab.id,
                "title": tab.title,
                "cwd": tab.cwd.to_string_lossy(),
                "owner": match tab.owner {
                    TabOwner::User => "user",
                    TabOwner::Agent => "agent",
                },
                "session": opened_by,
                "mine": tab.owner == TabOwner::Agent && opened_by.as_deref() == Some(caller),
                "busy": session.alt_screen() || blocks.iter().any(|block| block.running()),
                "alt_screen": session.alt_screen(),
                "last_block": last,
            })
        });
        Ok(json!({"tabs": tabs.collect::<Vec<_>>()}))
    }

    /// docs/90 5.9: `terminal_stop {tab}` — the caller stops a job
    /// it started: SIGINT, then SIGTERM, to what runs at the tab's prompt
    /// ([`TerminalHost::stop_tab`]); the tab and its shell stay. Refused
    /// for the person's tabs unless the caller's own command runs there, and
    /// for a tab another session holds (or one whose session is gone), naming
    /// the tab; and when nothing runs there.
    fn stop(&self, root: &Path, caller: &str, params: &Value, cx: &mut App) -> Result<Value, String> {
        let tab_arg = params.get("tab").and_then(Value::as_str).ok_or("terminal_stop needs tab")?;
        let tab = self.tab_in_project(root, tab_arg, cx)?;
        let (owner, opened_by, started_by, command) = {
            let host = self.host().read(cx);
            let state = host.get(&tab).expect("checked");
            (state.owner, state.origin_session.as_deref().map(|origin| self.aliases.resolve_session(origin)), host.runs_in(&tab).map(|who| self.aliases.resolve_session(who)), host.running_command(cx, &tab))
        };
        // What the agent itself runs in the person's tab is its own to stop.
        let own_there = owner == TabOwner::User && started_by.as_deref() == Some(caller);
        if owner == TabOwner::User && !own_there {
            return Err(format!("tab {tab} is the person's; an agent stops only jobs it started (terminal_list says which tabs are yours)"));
        }
        if !own_there && opened_by.as_deref() != Some(caller) {
            return Err(format!("tab {tab} is another session's; stop only your own jobs (terminal_list marks them mine)"));
        }
        let group = self.host().update(cx, |host, cx| host.stop_tab(&tab, cx))?;
        Ok(json!({"tab": tab, "stopped": command.unwrap_or_else(|| "the running command".to_owned()), "group": group, "note": "interrupted (SIGINT), then terminated if it did not exit; the tab stays"}))
    }

    fn open(
        &self,
        root: &Path,
        origin: Option<String>,
        params: &Value,
        cx: &mut App,
    ) -> Result<Value, String> {
        // Any existing directory is accepted, deliberately: the agent runs
        // with the user's own privileges, so a tab starting elsewhere is no
        // wider than the person opening it there themselves — and a narrower
        // rule would add no boundary anyway, since any command can `cd`.
        // The tool description says as much.
        let cwd = match params.get("cwd").and_then(Value::as_str) {
            Some(dir) => {
                let path = PathBuf::from(dir);
                if !path.is_dir() {
                    return Err(format!("cwd does not exist: {dir}"));
                }
                path
            }
            None => root.to_owned(),
        };
        let title = params
            .get("title")
            .and_then(Value::as_str)
            .filter(|title| !title.trim().is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| "shell".to_owned());
        let id = self.host().update(cx, |host, cx| {
            host.open_with_cwd(root, &cwd, title, TabOwner::Agent, origin, cx)
        });
        Ok(json!({"tab": id}))
    }

    /// Run `command` per D43 and answer on `reply`, unless `wait: exit`
    /// queues the run for [`poll_runs`][TerminalService::poll_runs].
    /// Every arm sends exactly one reply: refusals and `wait: none` here,
    /// `wait: exit` later.
    fn run(
        &self,
        root: &Path,
        origin: Option<String>,
        params: &Value,
        job_id: &Value,
        reply: mpsc::Sender<String>,
        cx: &mut App,
    ) {
        let fail = |message: String| send(&reply, job_id, false, json!({"error": message}));
        let command = params.get("command").and_then(Value::as_str).unwrap_or("").to_owned();
        if command.trim().is_empty() {
            fail("command is empty: there is nothing to run".to_owned());
            return;
        }
        let tab_arg = params.get("tab").and_then(Value::as_str).unwrap_or("auto");
        let wait = params.get("wait").and_then(Value::as_str).unwrap_or("exit");
        if wait != "exit" && wait != "none" {
            fail(format!("wait must be exit|none, not {wait}"));
            return;
        }
        let timeout_ms = params
            .get("timeout_ms")
            .and_then(Value::as_u64)
            .unwrap_or(RUN_DEFAULT_TIMEOUT_MS)
            .min(RUN_MAX_TIMEOUT_MS);

        // Resolve the tab: `auto` is D43 (the project's idle active tab,
        // else a fresh agent tab), `new` always opens one, an id names one.
        let new_tab = |host: &mut TerminalHost, cx: &mut gpui::Context<TerminalHost>| {
            host.open(root, title_from_command(&command), TabOwner::Agent, origin.clone(), cx)
        };
        let id = match tab_arg {
            "new" => self.host().update(cx, |host, cx| new_tab(host, cx)),
            "auto" => match self.host().read(cx).pick(cx, root, true) {
                super::Pick::Existing(id) => id,
                super::Pick::New => self.host().update(cx, |host, cx| new_tab(host, cx)),
            },
            named => {
                let known = self.host().read(cx).get(named).is_some();
                if !known {
                    fail(format!("unknown tab: {named}"));
                    return;
                }
                let same_project =
                    self.host().read(cx).get(named).is_some_and(|tab| tab.project_root == root);
                if !same_project {
                    fail(format!("tab {named} belongs to another project"));
                    return;
                }
                // D43's sharing rule: the agent may run in the person's tab
                // only when that tab is idle and not in alt-screen — exactly
                // `!busy()`, which covers a running block and the alternate
                // screen alike. A busy user-owned tab is refused by id,
                // naming the owner and what runs there; `auto` never picks
                // a busy tab ([`pick_tab`]) and opens an agent-owned tab
                // instead. Agent-owned tabs take the same idle rule: nobody
                // pastes into a running command.
                if self.host().read(cx).busy(cx, named) {
                    let running = self
                        .host()
                        .read(cx)
                        .running_command(cx, named)
                        .unwrap_or_else(|| "an interactive program".to_owned());
                    if self.host().read(cx).get(named).is_some_and(|tab| tab.owner == TabOwner::User) {
                        fail(format!(
                            "tab {named} is owned by the user and busy (running: {running}); run with tab auto or new instead"
                        ));
                    } else {
                        fail(format!("tab {named} is busy (running: {running})"));
                    }
                    return;
                }
                named.to_owned()
            }
        };

        let before = self
            .host()
            .read(cx)
            .get(&id)
            .map(|tab| tab.session.read(cx).blocks().len())
            .unwrap_or(0);
        let entity = self.host().read(cx).get(&id).map(|tab| tab.session.clone());
        if let Some(entity) = entity {
            entity.update(cx, |session, _| {
                session.paste(&command);
                session.write(b"\r");
            });
            self.typed.borrow_mut().remove(&id);
        }
        // The session's Tasks view lists it from now on.
        if let Some(session) = origin.as_deref() {
            self.host().update(cx, |host, cx| {
                host.claim_tab(&id, session);
                host.record_task(session, &command, &id, before, cx);
            });
        }
        // The person watches the agent work: the dock opens, unfocused, when
        // its chat is the one in front.
        if let Some(hook) = self.shared.activity.lock().unwrap_or_else(std::sync::PoisonError::into_inner).as_ref() {
            hook(cx, origin.as_deref());
        }

        let cursor = self
            .host()
            .read(cx)
            .get(&id)
            .map(|tab| tab.session.read(cx).tail_cursor().line)
            .unwrap_or(TextCursor::start().line);
        if wait == "none" {
            send(
                &reply,
                job_id,
                true,
                json!({
                    "tab": id,
                    "block": format!("{id}:{before}"),
                    "status": "running",
                    "duration_ms": 0,
                    "output": "",
                    "truncated_bytes": 0,
                    "cursor": cursor,
                }),
            );
            // The block forms after this reply; watch it so it still earns
            // the agent mark.
            self.shared.marks.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(MarkWatch { tab: id, before, since: Instant::now() });
            return;
        }
        self.shared.pending.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(PendingRun {
            id: job_id.clone(),
            tab: id,
            before,
            started: Instant::now(),
            deadline: Instant::now() + Duration::from_millis(timeout_ms),
            reply,
        });
    }

    /// Poll every run `wait: exit` left behind: pump the tab once, stamp
    /// new blocks agent-owned, and answer when the block closes or the
    /// deadline passes. `timeout` stops waiting, never the command.
    fn poll_runs(&self, cx: &mut App) {
        let mut pending = self.shared.pending.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut done: Vec<usize> = Vec::new();
        for (index, run) in pending.iter().enumerate() {
            let Some(entity) =
                self.host().read(cx).get(&run.tab).map(|tab| tab.session.clone())
            else {
                // The tab died mid-run: say so rather than hanging the tool.
                send(&run.reply, &run.id, false, json!({"error": format!("tab {} was closed", run.tab)}));
                done.push(index);
                continue;
            };
            entity.read(cx).pump();
            let blocks = entity.read(cx).blocks();
            // New blocks are the agent's: upgrade their authors now that
            // they exist (the assembler leaves every block human).
            stamp_agent(&entity, cx, run.before, blocks.len());
            let finished = blocks.get(run.before).is_some_and(|block| !block.running());
            if finished {
                let block = &blocks[run.before];
                let (output, truncated_bytes) =
                    cap_bytes(&strip_ansi(&block_text_of(cx, self.host(), &run.tab, run.before)), RUN_OUTPUT_CAP);
                let duration_ms = block
                    .ended
                    .map(|ended| ended.saturating_duration_since(block.started).as_millis() as u64)
                    .unwrap_or(0);
                let cursor = tail_of(cx, self.host(), &run.tab);
                send(
                    &run.reply,
                    &run.id,
                    true,
                    json!({
                        "tab": run.tab,
                        "block": format!("{}:{}", run.tab, run.before),
                        "status": "exited",
                        "exit_code": block.exit,
                        "duration_ms": duration_ms,
                        "output": output,
                        "truncated_bytes": truncated_bytes,
                        "cursor": cursor,
                    }),
                );
                done.push(index);
            } else if Instant::now() >= run.deadline {
                let output = blocks
                    .get(run.before)
                    .map(|_| strip_ansi(&block_text_of(cx, self.host(), &run.tab, run.before)))
                    .unwrap_or_default();
                let (output, truncated_bytes) = cap_bytes(&output, RUN_OUTPUT_CAP);
                send(
                    &run.reply,
                    &run.id,
                    true,
                    json!({
                        "tab": run.tab,
                        "block": format!("{}:{}", run.tab, run.before),
                        "status": "timeout",
                        "duration_ms": run.started.elapsed().as_millis() as u64,
                        "output": output,
                        "truncated_bytes": truncated_bytes,
                        "cursor": tail_of(cx, self.host(), &run.tab),
                    }),
                );
                // `timeout` stops waiting, never the command: a block that
                // has not appeared yet still earns the agent mark.
                self.shared.marks.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(MarkWatch {
                    tab: run.tab.clone(),
                    before: run.before,
                    since: Instant::now(),
                });
                done.push(index);
            }
        }
        for index in done.into_iter().rev() {
            pending.remove(index);
        }
    }

    /// Pump and stamp what answered-but-unwaited runs left behind: the tab
    /// is pumped once (nothing else drives it now that no run waits on it)
    /// and every block since `before` becomes agent-owned. A watch retires
    /// when its block closes (later blocks are someone else's) or when the
    /// tab goes away.
    fn poll_marks(&self, cx: &mut App) {
        let mut marks = self.shared.marks.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut done: Vec<usize> = Vec::new();
        for (index, watch) in marks.iter().enumerate() {
            let Some(entity) =
                self.host().read(cx).get(&watch.tab).map(|tab| tab.session.clone())
            else {
                done.push(index);
                continue;
            };
            entity.read(cx).pump();
            let blocks = entity.read(cx).blocks();
            if blocks.len() <= watch.before {
                // A shell that marks no blocks never makes one.
                if watch.since.elapsed() > MARK_WAIT {
                    done.push(index);
                }
                continue;
            }
            stamp_agent(&entity, cx, watch.before, watch.before + 1);
            done.push(index);
        }
        for index in done.into_iter().rev() {
            marks.remove(index);
        }
    }

    fn read(&self, root: &Path, params: &Value, cx: &mut App) -> Result<Value, String> {
        let tab_arg = params.get("tab").and_then(Value::as_str).ok_or("terminal_read needs tab")?;
        let tab = self.tab_in_project(root, tab_arg, cx)?;
        let max_bytes =
            params.get("max_bytes").and_then(Value::as_u64).unwrap_or(READ_DEFAULT_MAX as u64).min(READ_MAX as u64)
                as usize;
        let session = self.host().read(cx).get(&tab).expect("checked").session.clone();
        let running = {
            let view = session.read(cx);
            view.alt_screen() || view.blocks().iter().any(|block| block.running())
        };
        if let Some(block_arg) = params.get("block").and_then(Value::as_str) {
            let index = self.block_index(&tab, block_arg)?;
            let view = session.read(cx);
            let blocks = view.blocks();
            let block = blocks.get(index).ok_or_else(|| format!("unknown block: {block_arg}"))?;
            let (output, truncated_bytes) =
                cap_bytes(&strip_ansi(&view.block_text(index).unwrap_or_default()), max_bytes);
            return Ok(json!({
                "output": output,
                "truncated_bytes": truncated_bytes,
                "cursor": view.tail_cursor().line,
                "running": block.running(),
            }));
        }
        let since = params
            .get("since")
            .and_then(Value::as_i64)
            .map(|line| TextCursor { line: line.clamp(i32::MIN as i64, i32::MAX as i64) as i32 })
            .unwrap_or_else(TextCursor::start);
        let view = session.read(cx);
        let (output, truncated_bytes) = cap_bytes(&strip_ansi(&view.range_text(since)), max_bytes);
        Ok(json!({
            "output": output,
            "truncated_bytes": truncated_bytes,
            "cursor": view.tail_cursor().line,
            "running": running,
        }))
    }

    fn screen(&self, root: &Path, params: &Value, cx: &mut App) -> Result<Value, String> {
        let tab_arg = params.get("tab").and_then(Value::as_str).ok_or("terminal_screen needs tab")?;
        let tab = self.tab_in_project(root, tab_arg, cx)?;
        let session = self.host().read(cx).get(&tab).expect("checked").session.clone();
        let view = session.read(cx);
        let (row, col) = view.with_term(|term| {
            let point = term.grid().cursor.point;
            (point.line.0 + term.grid().display_offset() as i32, point.column.0)
        });
        let (cols, rows) = view.cells();
        Ok(json!({
            "lines": strip_ansi(&view.screen_text()),
            "cursor": {"row": row, "col": col},
            "alt_screen": view.alt_screen(),
            "rows": rows,
            "cols": cols,
        }))
    }

    fn send(&self, root: &Path, origin: &str, params: &Value, cx: &mut App) -> Result<Value, String> {
        let tab_arg = params.get("tab").and_then(Value::as_str).ok_or("terminal_send needs tab")?;
        let tab = self.tab_in_project(root, tab_arg, cx)?;
        if !self.takes_typing(&tab, cx) {
            return Err(format!(
                "tab {tab} is owned by the user and is not running a command the agent started; terminal_send reaches only a prompt of a command the agent ran"
            ));
        }
        let owner = self.host().read(cx).get(&tab).expect("checked").owner;
        let text = params.get("text").and_then(Value::as_str).unwrap_or("");
        let keys = match params.get("keys") {
            None => Vec::new(),
            Some(Value::String(key)) => vec![key.clone()],
            Some(Value::Array(keys)) => keys
                .iter()
                .map(|key| {
                    key.as_str().map(str::to_owned).ok_or_else(|| "keys must be key names".to_owned())
                })
                .collect::<Result<Vec<_>, _>>()?,
            Some(_) => return Err("keys must be a key name or a list of key names".to_owned()),
        };
        if text.is_empty() && keys.is_empty() {
            return Err("terminal_send needs text or keys".to_owned());
        }
        // A recalled or completed line is only known once the shell has
        // drawn it, so its Enter comes in a call of its own.
        let busy = self.host().read(cx).busy(cx, &tab);
        if !busy && keys.iter().any(|key| key == "enter") && keys.iter().any(|key| matches!(key.as_str(), "up" | "down" | "tab")) {
            return Err("send enter in its own call after up, down or tab at a shell prompt: Baaz checks the line the shell will run, which it has not drawn yet".to_owned());
        }
        let mut key_bytes: Vec<Vec<u8>> = Vec::with_capacity(keys.len());
        for key in &keys {
            key_bytes.push(key_bytes_for(key)?);
        }
        let session = self.host().read(cx).get(&tab).expect("checked").session.clone();
        // A command line typed at the prompt of a tab the agent opened is a
        // task like a `terminal_run`: the tab is idle, there is
        // text, and it ends in Enter. An answer to a running program's
        // prompt is not one.
        let entered = keys.last().is_some_and(|key| key == "enter") || (keys.is_empty() && text.ends_with(['\n', '\r']));
        let at_prompt = owner == TabOwner::Agent && !self.host().read(cx).busy(cx, &tab);
        let command = text.lines().map(str::trim).find(|line| !line.is_empty()).map(str::to_owned);
        let block = session.read(cx).blocks().len();
        session.update(cx, |session, _| {
            if !text.is_empty() {
                session.paste(text);
            }
            for bytes in &key_bytes {
                session.write(bytes);
            }
        });
        self.note_typed(&tab, text, &keys);
        if let (true, true, Some(command)) = (entered, at_prompt, command) {
            self.host().update(cx, |host, cx| host.record_task(origin, &command, &tab, block, cx));
        }
        Ok(json!({"ok": true}))
    }

    /// The person's tab is theirs: the agent may only answer a prompt of a
    /// command it ran there — the tab's currently running block, when that
    /// block is agent-authored — and never type into the person's own
    /// ssh/less/password prompt. Tabs the agent opened take anything.
    fn takes_typing(&self, tab: &str, cx: &App) -> bool {
        self.host().read(cx).get(tab).is_some_and(|state| {
            state.owner != TabOwner::User
                || state.session.read(cx).blocks().iter().find(|block| block.running()).is_some_and(|block| block.author == BlockAuthor::Agent)
        })
    }

    /// docs/90 4.10, 11.8: whether what `tool` would type installs a
    /// plugin, a skill or an MCP server into the person's own setup. The
    /// dock's shell is not a provider's, so neither Claude Code's guard nor
    /// Codex's execpolicy sees it; it gets the same refusal from the same
    /// list, Enter or not, as the line the terminal would run — with what
    /// is already on it.
    fn owner_config_line(&self, tool: &str, root: &Path, params: &Value, cx: &App) -> bool {
        let text = |key: &str| params.get(key).and_then(Value::as_str).unwrap_or_default();
        let lines = if tool == names::TERMINAL_RUN {
            self.run_lines(root, params, text("command"), cx)
        } else {
            match self.tab_in_project(root, text("tab"), cx) {
                Ok(tab) => self.guard_lines(&tab, text("text"), cx),
                Err(_) => return false,
            }
        };
        lines.iter().any(|line| provider::shell_guard::refuses_owner_config(line))
    }

    /// The lines a `terminal_run` of `command` may run: itself first, then
    /// after whatever is half typed on the tab it lands in.
    fn run_lines(&self, root: &Path, params: &Value, command: &str, cx: &App) -> Vec<String> {
        let before = self.lines_before_run(root, params, cx);
        std::iter::once(command.to_owned()).chain(before.into_iter().map(|before| format!("{before}{command}"))).collect()
    }

    /// Keep checking a split command even when a program owns the tab.
    /// Its input may be a shell line, even though the person already
    /// approved the prefix. Recheck the whole line on the way back too.
    fn guard_lines(&self, tab: &str, text: &str, cx: &App) -> Vec<String> {
        let mut lines = self.lines_after(tab, text, cx);
        if self.host().read(cx).busy(cx, tab) {
            if let Some(prefix) = self.typed.borrow().get(tab) {
                lines.insert(0, format!("{prefix}{text}"));
            }
        }
        lines
    }

    /// Only new input goes to a running program. At the shell, preview
    /// the command lines `text` may complete on
    /// `tab`: with what agents typed there since the last Enter, and — at a
    /// shell prompt — with what the shell has drawn after its prompt
    /// (history, completion, the person's own typing). Where the prompt ends
    /// on the drawn line is not known, so every word may start the command.
    fn lines_after(&self, tab: &str, text: &str, cx: &App) -> Vec<String> {
        let host = self.host().read(cx);
        if host.busy(cx, tab) {
            return vec![text.to_owned()];
        }
        let typed = self.typed.borrow().get(tab).cloned().unwrap_or_default();
        let mut lines = vec![format!("{typed}{text}")];
        let Some(state) = host.get(tab) else { return lines };
        let session = state.session.read(cx);
        session.pump();
        let drawn = match session.marks().last() {
            Some(mark) if matches!(mark.kind, aui_terminal::MarkKind::PromptStart | aui_terminal::MarkKind::PromptEnd) => {
                session.range_text(TextCursor { line: mark.line.saturating_sub(1) })
            }
            _ => return lines,
        };
        // A long line wraps where it likes: at a space, or inside a word.
        for join in ["", " "] {
            let line = drawn.lines().collect::<Vec<_>>().join(join);
            let mut rest = line.trim_start();
            while !rest.is_empty() {
                lines.push(format!("{rest}{text}"));
                rest = rest.split_once(char::is_whitespace).map_or("", |(_, after)| after.trim_start());
            }
        }
        lines
    }

    /// The unfinished lines a `terminal_run` may land after: the named
    /// tab's, or any of the project's for `auto`; none in a new tab.
    fn lines_before_run(&self, root: &Path, params: &Value, cx: &App) -> Vec<String> {
        let tabs: Vec<String> = match params.get("tab").and_then(Value::as_str).unwrap_or("auto") {
            "new" => return Vec::new(),
            "auto" => self.host().read(cx).tabs_for(root).into_iter().map(|tab| tab.id.clone()).collect(),
            named => vec![named.to_owned()],
        };
        tabs.iter().flat_map(|tab| self.guard_lines(tab, "", cx)).filter(|line| !line.trim().is_empty()).collect()
    }

    /// Keep what `text` and `keys` left on `tab`'s line.
    fn note_typed(&self, tab: &str, text: &str, keys: &[String]) {
        let mut typed = self.typed.borrow_mut();
        let line = typed.entry(tab.to_owned()).or_default();
        line.push_str(text);
        if text.ends_with(['\n', '\r']) {
            line.clear();
        }
        for key in keys {
            match key.as_str() {
                "enter" | "ctrl-c" | "ctrl-d" => line.clear(),
                "backspace" => {
                    line.pop();
                }
                _ => {}
            }
        }
        if line.is_empty() {
            typed.remove(tab);
        }
    }

    /// What `job` would type, for [`Typed::asks`]. `None` for a call the
    /// tool itself refuses.
    fn typed_in(&self, job: &Job, root: &Path, cx: &App) -> Option<Typed> {
        let text = |key: &str| job.params.get(key).and_then(Value::as_str).unwrap_or_default();
        if job.tool == names::TERMINAL_RUN {
            let command = text("command");
            let lines = (!command.trim().is_empty()).then(|| self.run_lines(root, &job.params, command, cx))?;
            return Some(Typed { runs: Runs::Terminal, lines, enters: true, keys: String::new(), types: true });
        }
        let keys: Vec<&str> = match job.params.get("keys") {
            Some(Value::Array(keys)) => keys.iter().filter_map(Value::as_str).collect(),
            Some(key) => key.as_str().into_iter().collect(),
            None => Vec::new(),
        };
        let text = text("text");
        let tab = job.params.get("tab").and_then(Value::as_str).and_then(|tab| self.tab_in_project(root, tab, cx).ok()).filter(|tab| self.takes_typing(tab, cx))?;
        let program = self.host().read(cx).running_command(cx, &tab).map(|command| {
            let name = command.split_whitespace().next().unwrap_or("the program");
            let name = name.rsplit('/').next().unwrap_or(name);
            if name.is_empty() || name.contains('=') { "the running program".to_owned() } else { title_from_command(name) }
        });
        let lines = self.guard_lines(&tab, text, cx);
        let target = if text.trim().is_empty() { keys.join(" ") } else { text.trim().to_owned() };
        let mut preview = if !text.is_empty() && text.trim().is_empty() { format!("{text:?}") } else { text.to_owned() };
        if !keys.is_empty() {
            if !preview.is_empty() { preview.push('\n'); }
            preview.push_str(&format!("press {}", keys.join(", then ")));
        }
        Some(Typed {
            runs: Runs::Keys { program, preview, target },
            lines,
            // Ctrl-D hands a half-typed line to what reads it.
            enters: keys.iter().any(|key| matches!(*key, "enter" | "ctrl-d")) || text.contains(['\n', '\r']),
            keys: format!("press {}", keys.join(", then ")),
            // Not Ctrl-C, nor the keys that only move about.
            types: !text.is_empty() || keys.contains(&"enter"),
        })
    }

    /// docs/90 12.2: read what `names` stand for from the git config `job`
    /// runs under — git is run off this thread — and queue it again.
    fn look_up(&self, names: Vec<String>, root: PathBuf, mut job: Job, cx: &App) {
        let tab = job.params.get("tab").and_then(Value::as_str).unwrap_or_default();
        let folder = self.host().read(cx).get(tab).map_or(root, |tab| tab.cwd.clone());
        let shared = self.shared.clone();
        std::thread::spawn(move || {
            for name in names {
                let value = provider::shell_guard::git_alias(&folder, &name);
                job.aliases.insert(name, value);
            }
            shared.queue.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push_back(job);
            let _ = shared.wake.unbounded_send(());
        });
    }

    /// Hold `job` until the harness replies: queued again when allowed,
    /// refused otherwise.
    fn ask_first(&self, session: String, asked: ((AskKind, String), Runs), mut job: Job, cx: &mut App) {
        let hook = self.shared.ask.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(hook) = hook.as_ref() else {
            send(&job.reply, &job.id, false, json!({"error": "nobody can be asked about this command here: nothing was typed"}));
            return;
        };
        let shared = self.shared.clone();
        let ((kind, command), runs) = asked.clone();
        let reply: AskReply = Box::new(move |answer| {
            if let Err(why) = answer {
                return send(&job.reply, &job.id, false, json!({"error": why}));
            }
            job.allowed = Some(asked);
            shared.queue.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push_back(job);
            let _ = shared.wake.unbounded_send(());
        });
        hook(cx, TerminalAsk { session, kind, command, runs, reply });
    }

    /// Desktop calls that came back with a question go on Baaz's card in
    /// the session that made them; a yes sends the same call again with
    /// that much more allowed, and one nobody answers in 10 minutes answers
    /// the agent itself.
    fn ask_desktop(&self, now: Instant, cx: &mut App) {
        self.desktop_tools.poll(now);
        for (ask, work) in self.desktop_tools.take_asks() {
            use desktop_core::wire::Ask;
            let (kind, command, runs) = match &ask {
                Ask::App { app, bundle_id, tier } => (AskKind::DesktopApp(*tier), app.clone(), Runs::App { name: app.clone(), bundle_id: bundle_id.clone() }),
                Ask::Press { app, bundle_id, title, .. } => (AskKind::DesktopPress, title.clone(), Runs::App { name: app.clone(), bundle_id: bundle_id.clone() }),
                Ask::Front { app, bundle_id } => (AskKind::DesktopFront, app.clone(), Runs::App { name: app.clone(), bundle_id: bundle_id.clone() }),
                Ask::Launch { app, path, args, inside } => {
                    let kind = if *inside { AskKind::DesktopLaunchInProject } else { AskKind::DesktopLaunch };
                    (kind, desktop_tools::launch_line(path, args), Runs::App { name: app.clone(), bundle_id: String::new() })
                }
            };
            let session = work.session.clone();
            let reply = self.desktop_tools.hold(&ask, work, now + desktop_tools::ASK_LIMIT);
            let hook = self.shared.ask.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            match hook.as_ref() {
                Some(hook) => hook(cx, TerminalAsk { session, kind, command, runs, reply }),
                None => reply(Err("nobody can be asked about this here: nothing was read or done".to_owned())),
            }
        }
    }

    /// What `session`'s agent did in other apps: the right pane's Desktop
    /// screen.
    pub(crate) fn desktop_activity(&self, session: &str) -> Option<Activity> {
        self.desktop_tools.activity(&self.aliases.resolve_session(session))
    }

    /// Moves whenever any session's desktop activity changes.
    pub(crate) fn desktop_activity_print(&self) -> u64 {
        self.desktop_tools.activity_print()
    }

    /// The probe's stopped scenario: `session`'s last act reads as stopped
    /// by the person.
    #[cfg(feature = "probe")]
    pub(crate) fn mark_desktop_stopped(&self, session: &str) {
        self.desktop_tools.mark_stopped(&self.aliases.resolve_session(session));
    }

    /// The sessions using another app now, with its name: the sidebar rows.
    pub(crate) fn desktop_using(&self) -> Vec<(String, String)> {
        self.desktop_tools.using()
    }

    /// What Settings › Desktop shows now.
    pub(crate) fn desktop_setup(&self) -> SetupView {
        self.desktop_tools.setup()
    }

    /// Settings › Desktop's check, to run off the UI thread; `None` while
    /// one runs.
    pub(crate) fn begin_desktop_setup_check(&self) -> Option<Box<dyn FnOnce() + Send>> {
        self.desktop_tools.begin_setup_check()
    }

    /// Settings › Desktop's Take a test capture, to run off the UI thread;
    /// `None` while one runs.
    pub(crate) fn begin_desktop_test_capture(&self) -> Option<Box<dyn FnOnce() + Send>> {
        self.desktop_tools.begin_test_capture()
    }

    /// The scripted driver's setup answers (tests and captures).
    #[cfg(any(test, feature = "probe"))]
    pub(crate) fn script_desktop_setup(&self, setup: Setup, own_screen_recording: bool) {
        self.desktop_tools.script_setup(setup, own_screen_recording, None);
    }

    /// The scripted driver says computer use is off, as `off` explains.
    #[cfg(any(test, feature = "probe"))]
    pub(crate) fn script_desktop_off(&self, off: DesktopOffView) {
        self.desktop_tools.script_setup(Setup::default(), false, Some(off));
    }

    #[cfg(test)]
    pub(crate) fn scripted_desktop_captures(&self) -> u32 {
        self.desktop_tools.scripted_captures()
    }

    /// docs/99 cu: the apps `session` holds through the desktop tools are
    /// let go: its turn ended (Stop ends it too) or it is forgotten.
    pub(crate) fn end_desktop_of(&self, session: &str) {
        self.desktop_tools.end_session(&self.aliases.resolve_session(session));
    }

    /// `session`'s next turn began: the desktop calls its agent makes run
    /// again (they are refused from its last turn's end or stop on).
    pub(crate) fn desktop_turn_began(&self, session: &str) {
        self.desktop_tools.turn_began(&self.aliases.resolve_session(session));
    }

    /// One desktop call as `session` with `apps` allowed, answered by the
    /// desktop tools' own thread: what a turn-end or forget test drives,
    /// and the probe's scripted scenarios.
    #[cfg(any(test, feature = "probe"))]
    pub(crate) fn desktop_call_for_test(&self, session: &str, tool: &str, params: Value, apps: &[&str]) -> Value {
        let (reply, answer) = mpsc::channel();
        let allow = desktop_core::wire::Allow { apps: apps.iter().map(|app| app.to_string()).collect(), ..Default::default() };
        self.desktop_tools.call(Work { session: self.aliases.resolve_session(session), tool: tool.to_owned(), params, id: json!(1), reply, allow });
        serde_json::from_str(&answer.recv_timeout(std::time::Duration::from_secs(20)).expect("an answer")).expect("JSON")
    }

    /// As the pump does, at `now` (tests move the clock past the limit).
    #[cfg(test)]
    pub(crate) fn ask_desktop_at(&self, now: Instant, cx: &mut App) {
        self.ask_desktop(now, cx);
    }

    fn close(&self, root: &Path, params: &Value, cx: &mut App) -> Result<Value, String> {
        let tab_arg = params.get("tab").and_then(Value::as_str).ok_or("terminal_close needs tab")?;
        let tab = self.tab_in_project(root, tab_arg, cx)?;
        let owner = self.host().read(cx).get(&tab).expect("checked").owner;
        if owner == TabOwner::User {
            return Err(format!(
                "tab {tab} is owned by the user; the agent may close only tabs it opened"
            ));
        }
        // Dropping a pending run's tab answers the run instead of hanging
        // it; `poll_runs` sends the closed-tab error on its next pass.
        self.host().update(cx, |host, cx| host.close(&tab, cx));
        Ok(json!({"ok": true}))
    }

    /// `tab_arg` names a tab of this project, else a refusal.
    fn tab_in_project(&self, root: &Path, tab_arg: &str, cx: &App) -> Result<String, String> {
        let known = self.host().read(cx).get(tab_arg).is_some();
        if !known {
            return Err(format!("unknown tab: {tab_arg}"));
        }
        let same = self.host().read(cx).get(tab_arg).is_some_and(|tab| tab.project_root == root);
        if !same {
            return Err(format!("tab {tab_arg} belongs to another project"));
        }
        Ok(tab_arg.to_owned())
    }

    /// `t1:7` or `7`, for a tab already resolved to `tab`: the block index.
    fn block_index(&self, tab: &str, block_arg: &str) -> Result<usize, String> {
        let index = block_arg.split(':').next_back().unwrap_or(block_arg);
        // A qualified id must qualify with this tab, not another's.
        match block_arg.split_once(':') {
            Some((head, _)) if head != tab => {
                return Err(format!("block {block_arg} is not in tab {tab}"));
            }
            _ => {}
        }
        index.parse::<usize>().map_err(|_| format!("bad block id: {block_arg}"))
    }
}

/// Mark blocks `before..len` agent-owned: the assembler leaves every new
/// block human, and only the agent's runs stamp what they started.
fn stamp_agent(entity: &Entity<aui_terminal::TerminalSession>, cx: &mut App, before: usize, len: usize) {
    if len > before {
        entity.update(cx, |session, _| {
            let fresh = session.blocks().len().min(len);
            for i in before..fresh {
                session.set_block_author(i, BlockAuthor::Agent);
            }
        });
    }
}

/// This tab's tail cursor line, or the start cursor when the tab is gone.
fn tail_of(cx: &App, host: &Entity<TerminalHost>, tab: &str) -> i32 {
    host.read(cx).get(tab).map(|tab| tab.session.read(cx).tail_cursor().line).unwrap_or(TextCursor::start().line)
}

/// This tab's block text, or empty when the block is out of range.
fn block_text_of(cx: &App, host: &Entity<TerminalHost>, tab: &str, index: usize) -> String {
    host.read(cx)
        .get(tab)
        .and_then(|tab| tab.session.read(cx).block_text(index))
        .unwrap_or_default()
}

/// Head+tail cap: outputs longer than `cap` bytes keep the first and last
/// halves whole (cut on char boundaries) and report what fell out.
fn cap_bytes(text: &str, cap: usize) -> (String, usize) {
    let bytes = text.as_bytes();
    if bytes.len() <= cap {
        return (text.to_owned(), 0);
    }
    let head_len = cap / 2;
    let tail_len = cap - head_len;
    let mut head = head_len;
    while head > 0 && !text.is_char_boundary(head) {
        head -= 1;
    }
    let mut tail_start = bytes.len() - tail_len;
    while tail_start < bytes.len() && !text.is_char_boundary(tail_start) {
        tail_start += 1;
    }
    let out = format!("{}{}", &text[..head], &text[tail_start..]);
    // What fell out is the middle minus the boundary retreat: the bytes
    // the output no longer carries, not the nominal over-cap count.
    let truncated = bytes.len() - out.len();
    (out, truncated)
}

/// Strip ANSI/VT100 escape sequences (CSI, OSC, stray ESC): grid text
/// arrives ANSI-free already, so this is the belt beside the suspenders —
/// a program that smuggles bytes past the emulator never reaches the agent
/// styled.
fn strip_ansi(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != 0x1b {
            let start = i;
            while i < bytes.len() && bytes[i] != 0x1b {
                i += 1;
            }
            out.push_str(&text[start..i]);
            continue;
        }
        // An escape: CSI `ESC [ … final`, OSC `ESC ] … BEL`, or a two-byte
        // sequence. Anything unrecognised is dropped, never passed through.
        i += 1;
        if i < bytes.len() && bytes[i] == b'[' {
            i += 1;
            while i < bytes.len() && !matches!(bytes[i], 0x40..=0x7e) {
                i += 1;
            }
            i += 1;
        } else if i < bytes.len() && bytes[i] == b']' {
            i += 1;
            while i < bytes.len() && bytes[i] != 0x07 {
                // An ESC-terminated string ends `ESC \`; skip both.
                if bytes[i] == 0x1b && bytes.get(i + 1) == Some(&b'\\') {
                    i += 2;
                    break;
                }
                i += 1;
            }
            if bytes.get(i) == Some(&0x07) {
                i += 1;
            }
        } else {
            i += 1;
        }
    }
    out
}

/// The named keys `terminal_send` accepts, and the bytes each one is.
fn key_bytes_for(key: &str) -> Result<Vec<u8>, String> {
    match key {
        "enter" => Ok(b"\r".to_vec()),
        "tab" => Ok(b"\t".to_vec()),
        "esc" => Ok(b"\x1b".to_vec()),
        "up" => Ok(b"\x1b[A".to_vec()),
        "down" => Ok(b"\x1b[B".to_vec()),
        "left" => Ok(b"\x1b[D".to_vec()),
        "right" => Ok(b"\x1b[C".to_vec()),
        "backspace" => Ok(b"\x7f".to_vec()),
        "ctrl-c" => Ok(b"\x03".to_vec()),
        "ctrl-d" => Ok(b"\x04".to_vec()),
        "ctrl-z" => Ok(b"\x1a".to_vec()),
        "ctrl-l" => Ok(b"\x0c".to_vec()),
        other => Err(format!(
            "unknown key: {other} (enter, tab, esc, up, down, left, right, backspace, ctrl-c, ctrl-d, ctrl-z, ctrl-l)"
        )),
    }
}

#[cfg(feature = "probe")]
#[cfg(test)]
mod tests;
