//! The service for the agent's tools over a unix socket (D46, Z7b).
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
//! queued, and [`TerminalService::drain`] — called on the UI thread, every
//! 15 ms by the harness's pump task — executes the queue against
//! [`TerminalHost`] (and the browser registry, for `browser_*`) and
//! answers. A `terminal_run` with `wait: exit` stays a [`PendingRun`]
//! across drains: each drain pumps the tab once and checks the block, so a
//! long run never stalls a frame and the UI never blocks. A `browser_*`
//! evaluation likewise stays a [`PendingBrowser`] across drains: each drain
//! sends at most one script and collects what the page answered, so a slow
//! page never stalls a frame either.
//!
//! Only session ids the app registered ([`register_session`][TerminalService::register_session],
//! D53) are served; anything else is refused. Every request also carries
//! the session's token (`{id, session, token, tool, params}`, minted by
//! `provider::bridge_token` and handed to the bridge by environment); a
//! wrong or missing one is refused before the call is queued (docs/85 10.0). The socket file is removed
//! at quit ([`shut_down`][TerminalService::shut_down], which the app's quit
//! hook calls because a quit exits without dropping the window) and when
//! the service drops (its window's Harness is freed).
//!
//! Every `terminal_run`, and every command line `terminal_send` types at the
//! prompt of a tab the agent opened, is recorded on the host as the calling
//! session's task (docs/82 6.5): the Tasks view and the row's "N running".
//!
//! Terminal output belongs in the socket replies. Diagnostics here only
//! describe the lifecycle of the listener.

use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use aui_terminal::{BlockAuthor, TextCursor};
use aui_webview::WebviewState;
#[cfg(feature = "probe")]
#[cfg(test)]
use base64::Engine as _;
use gpui::{App, Entity};
use mcp_bridge::names::{self, ToolFamily, BROWSER_TOOL_NAMES, TOOL_NAMES};
use mcp_bridge::terminal::UNAVAILABLE;
use serde_json::{Value, json};

use super::{TabOwner, TerminalHost, title_from_command};
use crate::browser::automation::{tools, Job as PageJob, JobStep, PersonAsk, TabHandle};

/// How long a `browser_*` evaluation waits for the page's answer before
/// the tool reports [`BROWSER_NO_ANSWER`].
pub const BROWSER_TIMEOUT: Duration = Duration::from_secs(15);
/// What a `browser_*` tool reports when the page never answered.
pub const BROWSER_NO_ANSWER: &str = "the page did not answer";

/// `terminal_run` output is head+tail capped at this many bytes.
pub const RUN_OUTPUT_CAP: usize = 4_096;
/// `terminal_read`'s default `max_bytes`.
pub const READ_DEFAULT_MAX: usize = 4_096;
/// `terminal_read`'s maximum `max_bytes`.
pub const READ_MAX: usize = 32_768;

/// At most this many early/late browser answers wait in the stash.
const EVAL_STASH_MAX: usize = 64;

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
/// How often the listener notices the shutdown flag. A connection never
/// waits for it: the listener blocks in `poll(2)` and wakes the moment one
/// arrives (it used to sleep 50 ms between non-blocking accepts, ~25 ms on
/// every agent terminal call).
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
    /// The agent's running page tools. Jobs hold `Rc`s, so they stay on the UI
    /// thread, outside [`Shared`].
    jobs: std::cell::RefCell<Vec<RunningJob>>,
    /// What each page's tools remember (refs, console, network), by page.
    tab_agents: std::cell::RefCell<HashMap<gpui::EntityId, TabHandle>>,
    /// Sessions the person took the wheel from: their jobs wait.
    held: std::cell::RefCell<std::collections::HashSet<String>>,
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

struct Shared {
    host: Entity<TerminalHost>,
    /// Rung by a socket thread when it queues a job, so the UI-side pump
    /// sleeps until there is something to do (see [`TerminalService::busy`]).
    wake: futures::channel::mpsc::UnboundedSender<()>,
    sessions: Mutex<HashMap<String, PathBuf>>,
    queue: Mutex<VecDeque<Job>>,
    pending: Mutex<Vec<PendingRun>>,
    /// Blocks a `wait: none` run (or a timed-out `wait: exit`) left behind:
    /// stamped agent-owned once each has appeared ([`MarkWatch`]).
    marks: Mutex<Vec<MarkWatch>>,
    activity: Mutex<Option<ActivityHook>>,
    /// Every page of a session's tabs, by tab id, for the tools' `tab` argument.
    /// A tab belongs to the session stored with it; another session's id is
    /// refused.
    tab_pages: Mutex<HashMap<u64, (String, Entity<WebviewState>)>>,
    /// When each of those pages was last used, so the oldest sleep first
    /// (F-273).
    tab_used: Mutex<HashMap<u64, Instant>>,
    /// Tabs a session may use although it does not own them (docs/27 §6.2,
    /// R3): the person's page a browser chat was asked about. By tab id:
    /// `(session, page, read_only)`. A read-only grant reads and never acts.
    tab_grants: Mutex<HashMap<u64, Vec<TabGrant>>>,
    /// What the harness does for `browser_tabs`.
    browser_tabs: Mutex<Option<BrowserTabsHook>>,
    /// What the harness does for the pane tools (docs/85 13.1–13.4).
    pane: Mutex<Option<PaneHook>>,
    /// docs/90 2.4: the turns of a session's live runtime, for
    /// `session_read`.
    live_turns: Mutex<Option<LiveTurnsHook>>,
    /// docs/90 11.8, 12.1: who is asked before a command is typed.
    ask: Mutex<Option<AskHook>>,
    /// docs/90 2.8: each live worker's lead (worker session → lead
    /// session), set by the harness as it starts a worker and cleared as it
    /// lets one go: a worker with no page of its own reads its lead's.
    worker_leads: Mutex<HashMap<String, String>>,
    /// One live webview per session id, registered by the harness when the
    /// pane creates it. A `browser_*` tool acts only on its calling
    /// session's entry here — never another session's — which is what
    /// keeps sessions' pages apart.
    browsers: Mutex<HashMap<String, Entity<WebviewState>>>,
    /// Evaluation answers that arrived for a request still queued: the
    /// page answers every outstanding script at once, so a drain that
    /// collects for one pending evaluation stashes the others' here.
    eval_stash: Mutex<HashMap<(String, u64), Result<String, String>>>,
    /// The next evaluation request id. Unique per service, so concurrent
    /// evaluations from one session never share an answer.
    next_request: AtomicU64,
    /// How long a `browser_*` evaluation waits for the page. Production is
    /// [`BROWSER_TIMEOUT`]; tests shorten it.
    browser_timeout: Mutex<Duration>,
    /// What the harness does when the agent opens a URL: open the Browser
    /// pane, which the harness defers like [`ActivityHook`] (same
    /// re-entrancy rule — `drain` runs inside a Harness update).
    browser_open: Mutex<Option<BrowserOpenHook>>,
    /// Spawn-time request ids a provider lane outgrew: Codex answers
    /// `OpenSession` with a server-minted thread id, while its bridge keeps
    /// calling with `--session <request_id>`. Maps request id → thread id so
    /// those calls still reach the lane's tabs and browser.
    session_aliases: Mutex<HashMap<String, String>>,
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

/// What the harness does when the agent opens a URL: open the right pane
/// on the Browser kind for that session. Same re-entrancy rule as
/// [`ActivityHook`]: runs inside `drain`, so the harness defers its own
/// update with `cx.defer`.
type BrowserOpenHook = Box<dyn Fn(&mut App, String) + Send + Sync>;

struct Job {
    id: Value,
    session: String,
    tool: String,
    params: Value,
    reply: mpsc::Sender<String>,
    /// What was asked about it and allowed ([`TerminalService::ask_first`]):
    /// it is not asked about twice, unless the line it would run has changed
    /// since.
    allowed: Option<(AskKind, String)>,
    /// docs/90 12.2: what the git words in it that may be aliases stand for
    /// (`None`: nothing), as [`TerminalService::look_up`] found them.
    aliases: HashMap<String, Option<String>>,
}

/// What a call would type, as the lines the terminal may run.
struct Typed {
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
    /// docs/90 12.1 (A-01): any command, or text typed into the terminal.
    Command,
    /// docs/90 11.8 (F-125): a command that sends work to a remote.
    Push(provider::shell_guard::Push),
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

/// What would run the command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Runs {
    /// The terminal, as typed there.
    Terminal,
    /// Baaz itself, to check an agent's work (docs/90 12.9).
    Check,
}

/// The answer to a [`TerminalAsk`]: type it, or tell the agent why not.
pub type AskReply = Box<dyn FnOnce(Result<(), String>) + Send>;

/// What the harness does for a [`TerminalAsk`] (deferred, like [`BrowserOpenHook`]).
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

/// A `browser_*` call still waiting on its page: the script is sent once,
/// and each drain collects what arrived until the matching answer lands or
/// the deadline passes. The page keeps loading either way — the deadline
/// only stops waiting, and reports [`BROWSER_NO_ANSWER`].
/// One agent tool at work on a page.
struct RunningJob {
    id: Value,
    session: String,
    /// The tab the call named; `None` follows the session's current tab.
    tab: Option<u64>,
    label: String,
    deadline: Instant,
    reply: mpsc::Sender<String>,
    /// What to run, until the page exists.
    start: Option<JobStart>,
    job: Option<PageJob>,
    /// The page it runs on, and the call in flight.
    view: Option<Entity<WebviewState>>,
    in_flight: Option<u64>,
    /// What the person is being asked, while they are.
    asking: Option<PersonAsk>,
    /// The named tab's page was asleep: the harness's answer to the wake,
    /// and when its page came up (F-273).
    waking: Option<(mpsc::Receiver<String>, Option<Instant>)>,
    /// It opens a page: it waits for the session's own, and never runs on
    /// the lead's one a worker without a page reads (F-392).
    opens: bool,
}

/// How long a woken page gets before its first call when it says it is not
/// loading, and at most when it still is.
const WAKE_SETTLE: Duration = Duration::from_millis(800);
const WAKE_LOAD: Duration = Duration::from_secs(15);

/// Builds a [`PageJob`] once its page exists.
type JobStart = Box<dyn FnOnce(TabHandle) -> PageJob>;

/// What an agent is doing where the person can see it.
#[derive(Debug, Clone, PartialEq)]
pub struct AgentActivity {
    pub label: String,
    /// Waiting on the person.
    pub asking: Option<PersonAsk>,
    /// The person took the wheel.
    pub held: bool,
}

/// How long a question waits before it reads as "no". The bridge's socket gives
/// up at 660 s.
const ASK_TIMEOUT: Duration = Duration::from_secs(600);

/// A call to `browser_tabs`, answered by the harness, which owns the registry.
pub struct TabsCall {
    pub session: String,
    pub params: Value,
    pub id: Value,
    pub reply: mpsc::Sender<String>,
}

/// Answers a [`TabsCall`] (or anything else the harness answers for the service).
pub(crate) fn answer_tabs(call: &TabsCall, outcome: Result<Value, String>) {
    match outcome {
        Ok(value) => send(&call.reply, &call.id, true, value),
        Err(error) => send(&call.reply, &call.id, false, json!({"error": error})),
    }
}

/// What the harness runs for `browser_tabs` (deferred, like [`BrowserOpenHook`]).
type BrowserTabsHook = Box<dyn Fn(&mut App, TabsCall) + Send + Sync>;

/// A pane tool's call, answered by the harness. `session` is the bridge's
/// (rule 20), resolved to the lane's current id; `root` its project root.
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

/// What the harness runs for a pane tool (deferred, like [`BrowserOpenHook`]).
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
/// (F-380).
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
        let shared = Arc::new(Shared {
            host,
            wake,
            sessions: Mutex::new(HashMap::new()),
            queue: Mutex::new(VecDeque::new()),
            pending: Mutex::new(Vec::new()),
            marks: Mutex::new(Vec::new()),
            activity: Mutex::new(None),
            browsers: Mutex::new(HashMap::new()),
            eval_stash: Mutex::new(HashMap::new()),
            next_request: AtomicU64::new(1),
            browser_timeout: Mutex::new(BROWSER_TIMEOUT),
            browser_open: Mutex::new(None),
            tab_pages: Mutex::new(HashMap::new()),
            tab_used: Mutex::new(HashMap::new()),
            tab_grants: Mutex::new(HashMap::new()),
            browser_tabs: Mutex::new(None),
            pane: Mutex::new(None),
            live_turns: Mutex::new(None),
            ask: Mutex::new(None),
            worker_leads: Mutex::new(HashMap::new()),
            session_aliases: Mutex::new(HashMap::new()),
            limits: Mutex::new(ConnLimits::SERVED),
            conns: AtomicUsize::new(0),
        });
        let shutdown = Arc::new(AtomicBool::new(false));
        // A computed path past the kernel's `sun_path` limit can never
        // bind: reroute at the short private fallback rather than serving
        // nothing with no trace. The stored path is whatever is bound (or
        // would be), so cleanup and the relay follow the reroute.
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
                    return Self { jobs: Default::default(), tab_agents: Default::default(), held: Default::default(), typed: Default::default(), shared, socket_path: primary, shutdown, owned: false, accept: Mutex::new(None), woken: Mutex::new(Some(woken)) };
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
        if path.exists() && UnixStream::connect(&path).is_ok() {
            return Self { jobs: Default::default(), tab_agents: Default::default(), held: Default::default(), typed: Default::default(), shared, socket_path: path, shutdown, owned: false, accept: Mutex::new(None), woken: Mutex::new(Some(woken)) };
        }
        let _ = std::fs::remove_file(&path);
        match UnixListener::bind(&path) {
            Ok(listener) => {
                let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
                let _ = listener.set_nonblocking(true);
                terminal_note(format_args!("terminal socket bound at {}", path.display()));
                let worker = shared.clone();
                let done = shutdown.clone();
                let accept =
                    std::thread::spawn(move || accept_loop(listener, worker, done));
                Self {
                    shared,
                    socket_path: path,
                    shutdown,
                    owned: true,
                    jobs: Default::default(),
                    tab_agents: Default::default(),
                    held: Default::default(),
                    typed: Default::default(),
                    accept: Mutex::new(Some(accept)),
                    woken: Mutex::new(Some(woken)),
                }
            }
            Err(error) => {
                // No listener (permissions, a path the kernel refuses, a
                // second window that raced us): loud, with the path and its
                // length — the relay answers against this same stored path,
                // so silence here would misroute every agent tool with no
                // trace. The object still works; the socket just is not ours.
                terminal_note(format_args!(
                    "terminal socket bind failed for {} ({} bytes): {error}",
                    path.display(),
                    socket_path_len(&path)
                ));
                Self { jobs: Default::default(), tab_agents: Default::default(), held: Default::default(), typed: Default::default(), shared, socket_path: path, shutdown, owned: false, accept: Mutex::new(None), woken: Mutex::new(Some(woken)) }
            }
        }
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
    /// Run's (docs/82 7.4). Tests read it too.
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

    /// Trust `state` as `session`'s webview for `browser_*` tools. Called
    /// on the UI thread when the pane creates (or reuses) the session's
    /// webview; re-registering moves the session to the new state.
    pub fn register_browser(&self, session: &str, state: Entity<WebviewState>) {
        self.shared.browsers.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(session.to_owned(), state);
    }

    /// Remembers the page of `session`'s tab `tab`, for the tools' `tab` argument.
    pub fn register_tab_page(&self, session: &str, tab: u64, state: Entity<WebviewState>) {
        self.shared.tab_pages.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(tab, (session.to_owned(), state));
        self.shared.tab_used.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(tab, Instant::now());
    }

    /// When tab `tab`'s page was last used by a tool, or made.
    pub fn tab_used(&self, tab: u64) -> Option<Instant> {
        self.shared.tab_used.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get(&tab).copied()
    }

    /// Whether a tool is at work on tab `tab`.
    pub fn tab_busy(&self, tab: u64) -> bool {
        self.jobs.borrow().iter().any(|job| job.tab == Some(tab))
    }

    /// Release the page and every grant on it. Remove current-page
    /// registrations by entity so another tab a session switched to stays.
    pub fn unregister_tab_page(&self, tab: u64, page: Option<&Entity<WebviewState>>) {
        let registered = self.shared.tab_pages.lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(&tab);
        self.shared.tab_used.lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(&tab);
        self.shared.tab_grants.lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(&tab);
        let released = [page.map(Entity::entity_id), registered.as_ref().map(|(_, page)| page.entity_id())];
        let is_released = |page: &Entity<WebviewState>| released.contains(&Some(page.entity_id()));
        if released.iter().any(Option::is_some) {
            self.shared.browsers.lock().unwrap_or_else(std::sync::PoisonError::into_inner).retain(|_, page| !is_released(page));
            let mut agents = self.tab_agents.borrow_mut();
            for id in released.into_iter().flatten() {
                agents.remove(&id);
            }
            self.jobs.borrow_mut().retain(|job| {
                if job.view.as_ref().is_some_and(is_released) {
                    send(&job.reply, &job.id, false, json!({"error": "the tab's page was released"}));
                    return false;
                }
                true
            });
        }
    }

    /// Lets `session` use the person's tab `tab` (its page `state`) through
    /// the `browser_*` tools' `tab` argument (R3: the line's "This page").
    /// `read_only` lets it read and never act. A second grant replaces the
    /// first for the same session.
    pub fn grant_tab(&self, session: &str, tab: u64, state: Entity<WebviewState>, read_only: bool) {
        let key = self.resolve_session(session);
        let mut grants = self.shared.tab_grants.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let list = grants.entry(tab).or_default();
        list.retain(|(who, _, _)| *who != key);
        list.push((key, state, read_only));
    }

    /// Takes back every grant `session` holds (its chat closed or handed off).
    pub fn revoke_grants(&self, session: &str) {
        let key = self.resolve_session(session);
        let mut grants = self.shared.tab_grants.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        for list in grants.values_mut() {
            list.retain(|(who, _, _)| *who != key);
        }
        grants.retain(|_, list| !list.is_empty());
    }

    /// Whether `session`'s current page (the one its tools use when they
    /// name no tab) is a tab of the person's it may only read.
    fn current_page_read_only(&self, session: &str) -> bool {
        let key = self.resolve_session(session);
        let Some(current) = self.shared.browsers.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get(&key).map(|state| state.entity_id()) else {
            return false;
        };
        let grants = self.shared.tab_grants.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        grants.values().flatten().any(|(who, state, read_only)| *who == key && *read_only && state.entity_id() == current)
    }

    /// The page and read-only flag of `session`'s grant on `tab`, if any.
    fn granted(&self, session_key: &str, tab: u64) -> Option<(Entity<WebviewState>, bool)> {
        let grants = self.shared.tab_grants.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        grants.get(&tab)?.iter().find(|(who, _, _)| who == session_key).map(|(_, state, read_only)| (state.clone(), *read_only))
    }

    /// What the harness does for `browser_tabs`. Same re-entrancy rule as
    /// [`Self::set_activity_hook`]: it runs inside `drain`.
    pub fn set_browser_tabs_hook(&self, hook: impl Fn(&mut App, TabsCall) + Send + Sync + 'static) {
        *self.shared.browser_tabs.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Box::new(hook));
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

    /// docs/90 2.8: `worker` works for `lead` (`None`: no longer). A
    /// worker with no page of its own reads its lead's page and tabs, and
    /// never acts on them.
    pub fn set_worker_lead(&self, worker: &str, lead: Option<&str>) {
        let mut leads = self.shared.worker_leads.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        match lead {
            Some(lead) => leads.insert(worker.to_owned(), lead.to_owned()),
            None => leads.remove(worker),
        };
    }

    /// The lead `worker` works for, as [`Self::set_worker_lead`] last said.
    pub fn worker_lead(&self, worker: &str) -> Option<String> {
        let key = self.resolve_session(worker);
        let lead = self.shared.worker_leads.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get(&key).cloned()?;
        Some(self.resolve_session(&lead))
    }

    /// docs/90 2.8: the lead's page `session` borrows for a call naming
    /// `tab` (its lead's tab) or no tab (the lead's current page) — only
    /// when `session` is a worker with no page of its own there.
    fn borrowed_page(&self, session: &str, tab: Option<u64>) -> Option<Entity<WebviewState>> {
        let key = self.resolve_session(session);
        let lead = self.worker_lead(&key)?;
        match tab {
            Some(tab) => {
                let pages = self.shared.tab_pages.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                pages.get(&tab).filter(|(owner, _)| *owner == lead).map(|(_, state)| state.clone())
            }
            None => {
                let browsers = self.shared.browsers.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                if browsers.contains_key(&key) {
                    return None;
                }
                browsers.get(&lead).cloned()
            }
        }
    }

    /// Drop just the current-page registration for service tests.
    #[cfg(all(test, feature = "probe"))]
    pub fn unregister_browser(&self, session: &str) {
        self.shared.browsers.lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(session);
    }

    /// Revoke live access immediately. Shared children keep their bridge identity
    /// across archive until trusted again. Delete also removes durable worker links.
    pub fn forget_sessions(&self, sessions: &[String], delete: bool, kept_tokens: &[String]) {
        let (gone, keep) = {
            let mut aliases = self.shared.session_aliases.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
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
        self.shared.browsers.lock().unwrap_or_else(std::sync::PoisonError::into_inner).retain(|id, _| !gone.contains(id));
        if delete {
            self.shared.worker_leads.lock().unwrap_or_else(std::sync::PoisonError::into_inner).retain(|worker, lead| !gone.contains(worker) && !gone.contains(lead));
        }
        self.jobs.borrow_mut().retain(|job| {
            if gone.contains(&job.session) {
                send(&job.reply, &job.id, false, json!({"error": "session closed"}));
                return false;
            }
            true
        });
        self.shared.eval_stash.lock().unwrap_or_else(std::sync::PoisonError::into_inner).retain(|(id, _), _| !gone.contains(id));
        let tabs: Vec<u64> = {
            let mut pages = self.shared.tab_pages.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let tabs = pages.iter().filter(|(_, (owner, _))| gone.contains(owner)).map(|(tab, _)| *tab).collect::<Vec<_>>();
            pages.retain(|tab, _| !tabs.contains(tab));
            tabs
        };
        self.shared.tab_used.lock().unwrap_or_else(std::sync::PoisonError::into_inner).retain(|tab, _| !tabs.contains(tab));
        {
            let mut grants = self.shared.tab_grants.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            grants.retain(|tab, _| !tabs.contains(tab));
            for list in grants.values_mut() {
                list.retain(|(who, _, _)| !gone.contains(who));
            }
            grants.retain(|_, list| !list.is_empty());
        }
        self.held.borrow_mut().retain(|id| !gone.contains(id));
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
            lock(s.session_aliases.lock().unwrap_or_else(std::sync::PoisonError::into_inner).iter().any(|(from, to)| from == session || to == session), "session_aliases"),
            lock(s.browsers.lock().unwrap_or_else(std::sync::PoisonError::into_inner).contains_key(session), "browsers"),
            lock(s.worker_leads.lock().unwrap_or_else(std::sync::PoisonError::into_inner).iter().any(|(worker, lead)| worker == session || lead == session), "worker_leads"),
            lock(s.eval_stash.lock().unwrap_or_else(std::sync::PoisonError::into_inner).keys().any(|(id, _)| id == session), "eval_stash"),
            lock(s.tab_pages.lock().unwrap_or_else(std::sync::PoisonError::into_inner).values().any(|(owner, _)| owner == session), "tab_pages"),
            lock(s.tab_grants.lock().unwrap_or_else(std::sync::PoisonError::into_inner).values().flatten().any(|(who, _, _)| who == session), "tab_grants"),
            lock(self.jobs.borrow().iter().any(|job| job.session == session), "jobs"),
            lock(self.held.borrow().contains(session), "held"),
        ]
        .into_iter()
        .flatten()
        .collect()
    }

    /// The webview `browser_*` tools currently act on for `session`, if
    /// one is registered. Test-only: the tab switch test pins that the
    /// agent registration follows the active tab.
    #[cfg(feature = "probe")]
    #[cfg(test)]
    pub(crate) fn test_browser_state(&self, session: &str) -> Option<Entity<WebviewState>> {
        self.shared.browsers.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get(session).cloned()
    }

    /// Remember that `from` (a provider open's spawn-time request id) is now
    /// served as `to` (the lane's thread id): later tool calls naming `from`
    /// resolve to `to`. Called on the UI thread when the lane's thread id
    /// lands. Idempotent; `from == to` stores nothing. Tasks the lane's
    /// tools started under `from` follow it to `to` (docs/82 6.5).
    pub fn alias_session(&self, from: &str, to: &str, cx: &mut App) {
        if from == to {
            return;
        }
        self.host().update(cx, |host, cx| host.rekey_tasks(from, to, cx));
        self.shared
            .session_aliases
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(from.to_owned(), to.to_owned());
    }

    pub(crate) fn rekey_pages(&self, from: &str, to: &str) {
        let mut browsers = self.shared.browsers.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(page) = browsers.remove(from) { browsers.entry(to.to_owned()).or_insert(page); }
        drop(browsers);
        let mut pages = self.shared.tab_pages.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        for (owner, _) in pages.values_mut() {
            if owner == from { *owner = to.to_owned(); }
        }
    }

    /// The lane id `session` now answers as: one alias chain, cycle-guarded.
    /// Unaliased ids answer as themselves, so this is safe to call blindly.
    fn resolve_session(&self, session: &str) -> String {
        let aliases = self.shared.session_aliases.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut current = session.to_owned();
        for _ in 0..8 {
            match aliases.get(&current) {
                Some(next) if next != &current => current = next.clone(),
                _ => break,
            }
        }
        current
    }

    /// What the harness runs on the UI thread when the agent opens a URL
    /// (open the Browser pane for that session). Test hooks observe it
    /// instead. Same re-entrancy rule as
    /// [`set_activity_hook`][TerminalService::set_activity_hook]: the hook
    /// fires inside [`drain`][TerminalService::drain], so it must defer
    /// entity work with `cx.defer`.
    pub fn set_browser_open_hook(&self, hook: impl Fn(&mut App, String) + Send + Sync + 'static) {
        *self.shared.browser_open.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Box::new(hook));
    }

    /// How long a `browser_*` evaluation waits for the page. Tests shorten
    /// it so the timeout path does not take [`BROWSER_TIMEOUT`].
    #[cfg(feature = "probe")]
    #[cfg(test)]
    pub(crate) fn set_browser_timeout(&self, timeout: Duration) {
        *self.shared.browser_timeout.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = timeout;
    }

    /// Run every queued request and poll every pending run. Call on the UI
    /// thread only — everything here touches [`TerminalHost`] or a
    /// [`WebviewState`].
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
            || !self.jobs.borrow().is_empty()
        {
            return Some(PACE_SOON);
        }
        let pending = self.shared.pending.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let newest = pending.iter().map(|run| run.started.elapsed()).min()?;
        Some(if newest < LONG_RUN { PACE_SOON } else { PACE_LONG_RUN })
    }

    /// Answer what the socket threads queued and poll what still waits.
    /// `modes` reads a calling session's mode; `None` (no live session of
    /// that id) leaves the call to its token alone.
    pub fn drain(&self, cx: &mut App, modes: &ModeOf<'_>) {
        let jobs: Vec<Job> = self.shared.queue.lock().unwrap_or_else(std::sync::PoisonError::into_inner).drain(..).collect();
        for job in jobs {
            self.execute(job, cx, modes);
        }
        self.poll_runs(cx);
        self.poll_marks(cx);
        self.poll_jobs(cx);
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
        let session = self.resolve_session(&job.session);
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
        // docs/90 11.8 (F-125), 12.1 (A-01): the harness is asked about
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
            if let Some(asked) = typed.and_then(|typed| typed.asks(&job.aliases)).filter(|asked| job.allowed.as_ref() != Some(asked)) {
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
            self.browser_tool(&session, &job.tool, &job.params, &job.id, job.reply, cx);
            return;
        }
        // docs/85 12.3: past sessions and memory notes, answered on a worker
        // thread (baaz.db and the transcript store stay off this one).
        if family == Some(ToolFamily::Memory) {
            let Job { id, tool, params, reply, .. } = job;
            let reading = tool == names::SESSION_READ;
            let target = self.resolve_session(&super::memory_tools::read_target(&params, &session));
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
        // docs/85 13.1–13.4: the pane tools, answered by the harness.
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

/// docs/90 8.9 (F-057): a page tool's answer carries the downloads that
/// ended in the session's page since its agent last heard
/// ([`crate::download_notes`]): where each landed, or why it did not. An
/// answer that is not an object keeps the notes for the next one.
fn with_download_notes(session: &str, value: Value) -> Value {
    let Value::Object(mut map) = value else { return value };
    let notes = crate::download_notes::take(session);
    if !notes.is_empty() {
        map.insert("downloads".to_owned(), json!(notes));
    }
    Value::Object(map)
}

#[cfg(test)]
#[test]
fn a_page_tool_answer_carries_the_sessions_ended_downloads_once() {
    crate::download_notes::push("s-tool-dl", "A download from your page finished: a.csv landed at /tmp/a.csv (3 bytes).".to_owned());
    let answer = with_download_notes("s-tool-dl", json!({"clicked": "Download CSV"}));
    assert_eq!(answer["downloads"][0].as_str().map(|s| s.contains("/tmp/a.csv")), Some(true), "{answer}");
    assert_eq!(answer["clicked"], "Download CSV", "the tool's own answer is kept");
    let again = with_download_notes("s-tool-dl", json!({"clicked": "x"}));
    assert!(again.get("downloads").is_none(), "told once: {again}");
    crate::download_notes::push("s-tool-dl", "later".to_owned());
    assert_eq!(with_download_notes("s-tool-dl", json!("text")), json!("text"), "a bare answer keeps the note for the next");
    assert_eq!(crate::download_notes::take("s-tool-dl"), ["later"]);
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
/// A quit removes its own socket, but a crash or a force-quit never does:
/// 3,419 dead ones had piled up in one support dir (perf audit 2026-10-16).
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
                    // The caller is who its token says (docs/85 10.0, rule
                    // 20): a call without its session's token is refused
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

/// The refusal for a call without its session's bridge token (docs/85 10.0).
pub const REFUSED_TOKEN: &str = "refused: this call did not carry its session's bridge token";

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

    /// docs/90 5.9 (F-060): every tab of the project, with who opened it —
    /// `owner` (`user` or `agent`, no provider name: rule 14), the opening
    /// `session` and whether it is the caller's own (`mine`), so an agent
    /// finds its own job and leaves another session's alone.
    fn list(&self, root: &Path, caller: &str, cx: &mut App) -> Result<Value, String> {
        let tabs = self.host().read(cx).tabs_for(root).into_iter().map(|tab| {
            let session = tab.session.read(cx);
            let blocks = session.blocks();
            let last = blocks.len().checked_sub(1).map(|i| format!("{}:{i}", tab.id));
            let opened_by = tab.origin_session.as_deref().map(|origin| self.resolve_session(origin));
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

    /// docs/90 5.9 (F-060): `terminal_stop {tab}` — the caller stops a job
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
            (state.owner, state.origin_session.as_deref().map(|origin| self.resolve_session(origin)), host.runs_in(&tab).map(|who| self.resolve_session(who)), host.running_command(cx, &tab))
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
        // The session's Tasks view lists it from now on (docs/82 6.5).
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
        // task like a `terminal_run` (docs/82 6.5): the tab is idle, there is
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

    /// docs/90 4.10 (F-120), 11.8: whether what `tool` would type installs a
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
                Ok(tab) => self.lines_after(&tab, text("text"), cx),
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

    /// docs/90 11.8 (F-120): the command lines `text` may complete on
    /// `tab`: with what agents typed there since the last Enter, and — at a
    /// shell prompt — with what the shell has drawn after its prompt
    /// (history, completion, the person's own typing). Where the prompt ends
    /// on the drawn line is not known, so every word may start the command.
    fn lines_after(&self, tab: &str, text: &str, cx: &App) -> Vec<String> {
        let typed = self.typed.borrow().get(tab).cloned().unwrap_or_default();
        let mut lines = vec![format!("{typed}{text}")];
        let host = self.host().read(cx);
        let Some(state) = host.get(tab).filter(|_| !host.busy(cx, tab)) else { return lines };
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
        tabs.iter().flat_map(|tab| self.lines_after(tab, "", cx)).filter(|line| !line.trim().is_empty()).collect()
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
            return Some(Typed { lines, enters: true, keys: String::new(), types: true });
        }
        let keys: Vec<&str> = match job.params.get("keys") {
            Some(Value::Array(keys)) => keys.iter().filter_map(Value::as_str).collect(),
            Some(key) => key.as_str().into_iter().collect(),
            None => Vec::new(),
        };
        let text = text("text");
        let tab = job.params.get("tab").and_then(Value::as_str).and_then(|tab| self.tab_in_project(root, tab, cx).ok()).filter(|tab| self.takes_typing(tab, cx))?;
        Some(Typed {
            lines: self.lines_after(&tab, text, cx),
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
    fn ask_first(&self, session: String, asked: (AskKind, String), mut job: Job, cx: &mut App) {
        let hook = self.shared.ask.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(hook) = hook.as_ref() else {
            send(&job.reply, &job.id, false, json!({"error": "nobody can be asked about this command here: nothing was typed"}));
            return;
        };
        let shared = self.shared.clone();
        let (kind, command) = asked.clone();
        let reply: AskReply = Box::new(move |answer| {
            if let Err(why) = answer {
                return send(&job.reply, &job.id, false, json!({"error": why}));
            }
            job.allowed = Some(asked);
            shared.queue.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push_back(job);
            let _ = shared.wake.unbounded_send(());
        });
        hook(cx, TerminalAsk { session, kind, command, runs: Runs::Terminal, reply });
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

/// One session's use of a tab it does not own: who, the page, read-only.
type TabGrant = (String, Entity<WebviewState>, bool);

/// The browser tools (Z7b). Each runs on the UI thread, inside `drain`,
/// and acts only on the calling session's own webview: `session` is the
/// registered id from [`TerminalService::register_session`], and the
/// webview is the harness's [`register_browser`][TerminalService::register_browser]
/// entry for that same id — never another session's.
/// The pill's words for a browser tool (D6, docs/43 §2.7).
pub(crate) fn browser_activity_label(tool: &str, params: &Value) -> String {
    let arg = |k: &str| params.get(k).and_then(Value::as_str).unwrap_or("").trim().to_string();
    let quoted = |s: String| {
        let s = s.strip_prefix("text=").unwrap_or(&s).trim_matches(['"', '\'']).to_string();
        let s: String = if s.chars().count() > 32 { format!("{}…", s.chars().take(31).collect::<String>()) } else { s };
        format!("\u{201C}{s}\u{201D}")
    };
    match tool {
        names::BROWSER_NAVIGATE => {
            let url = arg("url");
            let host = url.split_once("://").map(|(_, r)| r).unwrap_or(&url).split('/').next().unwrap_or("").to_owned();
            format!("opening {host}")
        }
        names::BROWSER_SNAPSHOT | names::BROWSER_READ => "reading the page".into(),
        names::BROWSER_ACT => {
            let target = quoted(arg("ref"));
            match arg("action").as_str() {
                "type" | "fill" => format!("typing into {target}"),
                "press" => format!("pressing {}", arg("key")),
                "scroll" => "scrolling".into(),
                "hover" => "pointing at the page".into(),
                _ => format!("clicking {target}"),
            }
        }
        names::BROWSER_SCREENSHOT => "taking a screenshot".into(),
        names::BROWSER_CONSOLE | names::BROWSER_ERRORS => "reading the console".into(),
        names::BROWSER_NETWORK => "reading the network log".into(),
        names::BROWSER_EMULATE => "setting up the viewport".into(),
        names::BROWSER_WAIT => "waiting for the page".into(),
        names::BROWSER_RUN => "running a script".into(),
        names::BROWSER_FETCH => "fetching a page".into(),
        names::BROWSER_UPLOAD => "uploading files".into(),
        names::BROWSER_ASK => "waiting for you".into(),
        _ => "working on the page".into(),
    }
}

impl TerminalService {
    /// What the agent is doing on `session`'s pages right now, for the line.
    /// The job asking the person comes first: it is what they must see.
    pub fn agent_activity(&self, session: &str) -> Option<AgentActivity> {
        let session = self.resolve_session(session);
        let held = self.held.borrow().contains(&session);
        let jobs = self.jobs.borrow();
        let mine = || jobs.iter().filter(|job| job.session == session);
        let job = mine().find(|job| job.asking.is_some()).or_else(|| mine().next());
        match job {
            Some(job) => Some(AgentActivity { label: job.label.clone(), asking: job.asking.clone(), held }),
            None => held.then(|| AgentActivity { label: String::new(), asking: None, held }),
        }
    }

    /// The session whose page tool is acting on `view` now (not held by the
    /// person), and where its last action landed on that page, in the
    /// page's CSS pixels (docs/82 8.6): what the agent cursor draws.
    pub fn driving(&self, view: &Entity<WebviewState>) -> Option<(String, (f64, f64))> {
        let held = self.held.borrow();
        let jobs = self.jobs.borrow();
        let job = jobs.iter().find(|job| job.view.as_ref().is_some_and(|v| v.entity_id() == view.entity_id()) && !held.contains(&job.session))?;
        let point = self.tab_agents.borrow().get(&view.entity_id())?.borrow().last_point?;
        Some((job.session.clone(), point))
    }

    /// A page tool that `session` runs on `view` and that never finishes,
    /// having last acted at `point`: the agent cursor and the driving bar's
    /// capture fixture (`agent-drive:`), on the real activity path. It
    /// sends nothing anywhere; its deadline is a day away.
    #[cfg(feature = "probe")]
    pub fn script_driving(&self, session: &str, view: &Entity<WebviewState>, label: &str, point: (f64, f64)) {
        self.tab_handle(view).borrow_mut().last_point = Some(point);
        let (reply, _) = mpsc::channel();
        self.jobs.borrow_mut().push(RunningJob {
            id: Value::Null,
            session: session.to_owned(),
            tab: None,
            label: label.to_owned(),
            deadline: Instant::now() + Duration::from_secs(86_400),
            reply,
            start: Some(Box::new(|tab: TabHandle| PageJob::new(tab, |_| std::future::pending::<Result<Value, String>>()))),
            job: None,
            view: Some(view.clone()),
            in_flight: None,
            asking: None,
            waking: None,
            opens: false,
        });
    }

    /// The host of `session`'s current page.
    pub fn page_host(&self, session: &str, cx: &App) -> Option<String> {
        let key = self.resolve_session(session);
        let view = self.shared.browsers.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get(&key).cloned()?;
        let url = view.read(cx).url().to_string();
        let rest = url.split_once("://").map(|(_, rest)| rest).unwrap_or(&url);
        Some(rest.split('/').next().unwrap_or("").to_owned())
    }

    /// A fingerprint of every session's page work: who works, who asks, who is
    /// held. What a cached view keys on to follow it.
    pub fn activity_print(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        for job in self.jobs.borrow().iter() {
            (&job.session, &job.label, job.asking.is_some()).hash(&mut hasher);
            // Where it last acted: the agent cursor moves with it.
            let point = job.view.as_ref().and_then(|view| self.tab_agents.borrow().get(&view.entity_id()).and_then(|tab| tab.borrow().last_point));
            point.map(|(x, y)| (x.to_bits(), y.to_bits())).hash(&mut hasher);
        }
        let mut held: Vec<String> = self.held.borrow().iter().cloned().collect();
        held.sort();
        held.hash(&mut hasher);
        hasher.finish()
    }

    /// The first session waiting on the person, wherever its page is.
    pub fn session_asking(&self) -> Option<String> {
        self.jobs.borrow().iter().find(|job| job.asking.is_some()).map(|job| job.session.clone())
    }

    /// Every session waiting on the person at a page, in order.
    pub fn sessions_asking(&self) -> Vec<String> {
        let mut asking: Vec<String> = self.jobs.borrow().iter().filter(|job| job.asking.is_some()).map(|job| job.session.clone()).collect();
        asking.sort();
        asking.dedup();
        asking
    }

    /// Make `session`'s running page tool wait on the person.
    #[cfg(test)]
    pub fn test_ask(&self, session: &str, ask: PersonAsk) {
        let mut jobs = self.jobs.borrow_mut();
        jobs.iter_mut().find(|job| job.session == session).expect("a page tool runs").asking = Some(ask);
    }

    /// The person's answer to what `session` is asking.
    pub fn answer_person(&self, session: &str, allowed: bool) {
        let session = self.resolve_session(session);
        for job in self.jobs.borrow_mut().iter_mut().filter(|job| job.session == session) {
            if job.asking.take().is_some() {
                if let Some(running) = job.job.as_mut() {
                    running.decide(allowed);
                }
                job.deadline = Instant::now() + self.job_timeout();
                return;
            }
        }
    }

    /// docs/90 6.11 (F-143): `session`'s turn ended, so nothing it asked the
    /// person can still be answered: each question it holds settles as "no"
    /// (the tool answers to a call nobody waits on) and the hand-over bar
    /// goes with it. Whether one was waiting.
    pub fn end_asks_of(&self, session: &str) -> bool {
        let session = self.resolve_session(session);
        let mut ended = false;
        for job in self.jobs.borrow_mut().iter_mut().filter(|job| job.session == session) {
            if job.asking.take().is_some() {
                if let Some(running) = job.job.as_mut() {
                    running.decide(false);
                }
                job.deadline = Instant::now() + self.job_timeout();
                ended = true;
            }
        }
        ended
    }

    /// `session`'s turn ended: a page its agent made wider than the place it
    /// is drawn in goes back to that place's own size. The person was left
    /// with the left half of a 1280 px page and no way back (seen live
    /// 2026-12-03). A phone-sized page fits, and stays as the agent left it.
    pub fn end_wide_pages_of(&self, session: &str, cx: &mut App) {
        let session = self.resolve_session(session);
        let pages: Vec<Entity<WebviewState>> = {
            let pages = self.shared.tab_pages.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            pages.values().filter(|(owner, _)| *owner == session).map(|(_, page)| page.clone()).collect()
        };
        for page in pages {
            let agent = self.tab_handle(&page);
            let place = f32::from(page.read(cx).page_size().width);
            if !agent.borrow().viewport_width.is_some_and(|width| place > 0.0 && width as f32 > place) {
                continue;
            }
            agent.borrow_mut().viewport_width = None;
            let request = self.shared.next_request.fetch_add(1, Ordering::Relaxed);
            page.update(cx, |state, _| {
                if let Some(page) = state.automation() {
                    page.call(request, "Emulation.clearDeviceMetricsOverride", "{}");
                }
            });
        }
    }

    /// The person takes the wheel: `session`'s jobs wait until they hand it back.
    pub fn take_over(&self, session: &str) {
        self.held.borrow_mut().insert(self.resolve_session(session));
    }

    /// The person hands the wheel back.
    pub fn hand_back(&self, session: &str) {
        let session = self.resolve_session(session);
        self.held.borrow_mut().remove(&session);
        for job in self.jobs.borrow_mut().iter_mut().filter(|job| job.session == session) {
            job.deadline = Instant::now() + self.job_timeout();
        }
    }

    /// `params` with `ref` swapped for the element's name from the last snapshot,
    /// so the line says "clicking “Pay 97”" rather than "clicking “e5”".
    fn with_ref_name(&self, session: &str, tab: Option<u64>, params: &Value) -> Value {
        let mut out = params.clone();
        let Some(reference) = params.get("ref").and_then(Value::as_str) else { return out };
        let Ok(Some(view)) = self.page_for(session, tab) else { return out };
        let agent = self.tab_handle(&view);
        let marker = format!("[ref={reference}]");
        let name = agent.borrow().last_snapshot.iter().find(|line| line.contains(&marker)).and_then(|line| {
            let start = line.find('"')?;
            let end = line[start + 1..].find('"')? + start + 1;
            Some(line[start + 1..end].to_owned())
        });
        if let Some(name) = name {
            out["ref"] = Value::String(name);
        }
        out
    }

    /// How long a job may run, not counting time waiting on the person: a navigation
    /// and a settle fit inside it.
    fn job_timeout(&self) -> Duration {
        *self.shared.browser_timeout.lock().unwrap_or_else(std::sync::PoisonError::into_inner) * 4
    }

    /// Starts `start` on the tab the call names.
    fn start_job(&self, session: &str, tab: Option<u64>, label: String, id: &Value, reply: mpsc::Sender<String>, start: JobStart) {
        self.jobs.borrow_mut().push(RunningJob {
            id: id.clone(),
            session: session.to_owned(),
            tab,
            label,
            deadline: Instant::now() + self.job_timeout(),
            reply,
            start: Some(start),
            job: None,
            view: None,
            in_flight: None,
            asking: None,
            waking: None,
            opens: false,
        });
    }

    /// The page a job acts on: its named tab (only if this session owns it, a
    /// grant gives it, or — a worker — its lead owns it), else the session's
    /// current page, else — a worker with none — its lead's (docs/90 2.8;
    /// `browser_tool` refuses acting on a borrowed page).
    pub(crate) fn page_for(&self, session: &str, tab: Option<u64>) -> Result<Option<Entity<WebviewState>>, String> {
        let key = self.resolve_session(session);
        if let Some(tab) = tab {
            let pages = self.shared.tab_pages.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some((owner, state)) = pages.get(&tab) {
                if *owner == key {
                    self.shared.tab_used.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(tab, Instant::now());
                    return Ok(Some(state.clone()));
                }
            }
            drop(pages);
            if let Some((state, _)) = self.granted(&key, tab) {
                return Ok(Some(state));
            }
            if let Some(state) = self.borrowed_page(&key, Some(tab)) {
                return Ok(Some(state));
            }
            return Err(format!("no tab {tab} in this session: browser_tabs lists them"));
        }
        let own = self.shared.browsers.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get(&key).cloned();
        Ok(own.or_else(|| self.borrowed_page(&key, None)))
    }

    fn tab_handle(&self, view: &Entity<WebviewState>) -> TabHandle {
        self.tab_agents.borrow_mut().entry(view.entity_id()).or_default().clone()
    }

    /// Reads what `view` has said into its tab's log. A main-frame navigation ends
    /// the document's refs.
    fn pump_events(&self, view: &Entity<WebviewState>, tab: &TabHandle, cx: &mut App) {
        let events = view.update(cx, |state, _| match state.automation() {
            Some(page) => {
                page.keep_events(true);
                page.take_events()
            }
            None => Vec::new(),
        });
        let mut agent = tab.borrow_mut();
        for event in events {
            let params = serde_json::from_str::<Value>(&event.params).unwrap_or(Value::Null);
            agent.log.absorb(&event.method, &params);
        }
        let documents = agent.log.documents();
        if documents != agent.refs_document {
            agent.refs_document = documents;
            agent.refs.clear();
            agent.last_snapshot.clear();
        }
    }

    /// One pass over the running jobs. Never blocks: a job sends at most one call
    /// per pass and answers arrive on later ones.
    fn poll_jobs(&self, cx: &mut App) {
        let now = Instant::now();
        let mut jobs = std::mem::take(&mut *self.jobs.borrow_mut());
        let mut keep = Vec::with_capacity(jobs.len());
        for mut running in jobs.drain(..) {
            let finished = self.poll_job(&mut running, now, cx);
            if !finished {
                keep.push(running);
            }
        }
        let mut slot = self.jobs.borrow_mut();
        // Jobs started during this pass landed in the slot behind these.
        keep.append(&mut slot);
        *slot = keep;
    }

    /// Advances one job; `true` when it has answered.
    fn poll_job(&self, running: &mut RunningJob, now: Instant, cx: &mut App) -> bool {
        let respond = |running: &RunningJob, outcome: Result<Value, String>| match outcome {
            Ok(value) => send(&running.reply, &running.id, true, with_download_notes(&running.session, value)),
            Err(error) => send(&running.reply, &running.id, false, json!({"error": error})),
        };
        if running.view.is_none() {
            let page = if running.opens && self.borrowed_page(&running.session, running.tab).is_some() {
                Ok(None)
            } else {
                self.page_for(&running.session, running.tab)
            };
            match page {
                // A page that was just woken loads before it is read.
                Ok(Some(view)) if running.waking.is_some() => {
                    let since = running.waking.as_mut().map(|(_, up)| up.get_or_insert(now).elapsed()).unwrap_or_default();
                    if since < WAKE_SETTLE || (since < WAKE_LOAD && view.read(cx).loading()) {
                        return false;
                    }
                    running.deadline = now + self.job_timeout();
                    running.waking = None;
                    running.view = Some(view);
                }
                Ok(Some(view)) => running.view = Some(view),
                Ok(None) => {
                    if now >= running.deadline {
                        respond(running, Err(BROWSER_NO_ANSWER.to_owned()));
                        return true;
                    }
                    return false;
                }
                Err(error) => {
                    // Asleep: the harness is building it, unless it said the
                    // tab is not this session's.
                    if let Some((answer, _)) = &running.waking {
                        let refused = answer.try_recv().is_ok_and(|text| text.contains("\"error\""));
                        if !refused && now < running.deadline {
                            return false;
                        }
                    }
                    respond(running, Err(error));
                    return true;
                }
            }
        }
        let Some(view) = running.view.clone() else { return false };
        let tab = self.tab_handle(&view);
        self.pump_events(&view, &tab, cx);
        if view.update(cx, |state, _| state.automation().is_none()) {
            respond(running, Err(String::from("this page has no DevTools channel (it is not a Chromium page)")));
            return true;
        }
        if let Some(start) = running.start.take() {
            running.job = Some(start(tab));
        }
        // The person driving pauses the tool between calls; the deadline waits too.
        if self.held.borrow().contains(&running.session) && running.in_flight.is_none() {
            running.deadline = now + self.job_timeout();
            return false;
        }
        if running.asking.is_some() {
            if now >= running.deadline {
                running.asking = None;
                if let Some(job) = running.job.as_mut() {
                    job.decide(false);
                }
                running.deadline = now + self.job_timeout();
            }
            return false;
        }
        if let Some(request) = running.in_flight {
            let answers = view.update(cx, |state, _| state.automation().map(|page| page.take_answers()).unwrap_or_default());
            let mut ours = None;
            for (id, answer) in answers {
                if id == request {
                    ours = Some(answer);
                } else {
                    let mut stash = self.shared.eval_stash.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                    if stash.len() >= EVAL_STASH_MAX {
                        stash.clear();
                    }
                    stash.insert((running.session.clone(), id), answer);
                }
            }
            if ours.is_none() {
                ours = self.shared.eval_stash.lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(&(running.session.clone(), request));
            }
            let Some(answer) = ours else {
                if now >= running.deadline {
                    respond(running, Err(BROWSER_NO_ANSWER.to_owned()));
                    return true;
                }
                return false;
            };
            running.in_flight = None;
            let answer = answer.and_then(|text| serde_json::from_str::<Value>(&text).map_err(|error| error.to_string()));
            if let Some(job) = running.job.as_mut() {
                job.answer(answer);
            }
        }
        let Some(job) = running.job.as_mut() else { return false };
        match job.poll(now) {
            JobStep::Send(method, params) => {
                let request = self.shared.next_request.fetch_add(1, Ordering::Relaxed);
                let params = params.to_string();
                view.update(cx, |state, _| {
                    if let Some(page) = state.automation() {
                        page.call(request, &method, &params);
                    }
                });
                running.in_flight = Some(request);
                false
            }
            JobStep::Ask(ask) => {
                running.asking = Some(ask);
                running.deadline = now + ASK_TIMEOUT;
                // The person must be able to see it: the foreground session's pane
                // opens on its page, as it does for an agent's navigation.
                if let Some(hook) = self.shared.browser_open.lock().unwrap_or_else(std::sync::PoisonError::into_inner).as_ref() {
                    hook(cx, running.session.clone());
                }
                false
            }
            JobStep::Waiting => {
                if now >= running.deadline {
                    respond(running, Err(BROWSER_NO_ANSWER.to_owned()));
                    return true;
                }
                false
            }
            JobStep::Done(outcome) => {
                respond(running, outcome);
                true
            }
        }
    }

    /// Dispatch one `browser_*` job. Refusals answer at once; everything else
    /// becomes a [`RunningJob`] for [`Self::poll_jobs`]. Every arm ends in exactly
    /// one reply.
    fn browser_tool(
        &self,
        session: &str,
        tool: &str,
        params: &Value,
        job_id: &Value,
        reply: mpsc::Sender<String>,
        cx: &mut App,
    ) {
        // `execute` already resolved once; resolve again so a lane whose
        // thread id landed between queueing and this drain still reaches its
        // browser — and so the pane hook below sees the lane's current id.
        let session = self.resolve_session(session);
        let session = session.as_str();
        let tab = params.get("tab").and_then(Value::as_u64);
        let label = browser_activity_label(tool, &self.with_ref_name(session, tab, params));
        let args = params.clone();
        let start: JobStart = match tool {
            names::BROWSER_TABS => {
                let call = TabsCall { session: session.to_owned(), params: args, id: job_id.clone(), reply };
                match self.shared.browser_tabs.lock().unwrap_or_else(std::sync::PoisonError::into_inner).as_ref() {
                    Some(hook) => hook(cx, call),
                    None => answer_tabs(&call, Err(String::from("tabs are not available here"))),
                }
                return;
            }
            names::BROWSER_NAVIGATE => {
                let url = params.get("url").and_then(Value::as_str).unwrap_or("").to_owned();
                if url.trim().is_empty() {
                    send(&reply, job_id, false, json!({"error": "browser_navigate needs url"}));
                    return;
                }
                if !browser_url_allowed(&url) {
                    send(
                        &reply,
                        job_id,
                        false,
                        json!({"error": format!(
                            "refused URL: {url} (browser_navigate takes http, https, file, or about:blank)"
                        )}),
                    );
                    return;
                }
                // The person watches the agent browse: the pane opens on
                // Browser, unfocused. Deferred like the dock hook — `drain`
                // runs inside a Harness update.
                if tab.is_none() {
                    if let Some(hook) = self.shared.browser_open.lock().unwrap_or_else(std::sync::PoisonError::into_inner).as_ref() {
                        hook(cx, session.to_owned());
                    }
                }
                Box::new(move |handle| PageJob::new(handle, move |ctx| tools::navigate(ctx, url)))
            }
            names::BROWSER_SNAPSHOT => Box::new(move |handle| PageJob::new(handle, move |ctx| tools::snapshot(ctx, args))),
            names::BROWSER_ACT => Box::new(move |handle| PageJob::new(handle, move |ctx| tools::act(ctx, args))),
            names::BROWSER_READ => Box::new(move |handle| PageJob::new(handle, move |ctx| tools::read(ctx, args))),
            names::BROWSER_SCREENSHOT => Box::new(move |handle| PageJob::new(handle, move |ctx| tools::screenshot(ctx, args))),
            names::BROWSER_WAIT => Box::new(move |handle| PageJob::new(handle, move |ctx| tools::wait(ctx, args))),
            names::BROWSER_RUN => Box::new(move |handle| PageJob::new(handle, move |ctx| tools::run(ctx, args))),
            names::BROWSER_FETCH => Box::new(move |handle| PageJob::new(handle, move |ctx| tools::fetch(ctx, args))),
            names::BROWSER_CONSOLE => Box::new(move |handle| PageJob::new(handle, move |ctx| tools::console(ctx, args))),
            names::BROWSER_NETWORK => Box::new(move |handle| PageJob::new(handle, move |ctx| tools::network(ctx, args))),
            names::BROWSER_ERRORS => Box::new(move |handle| PageJob::new(handle, move |ctx| tools::errors(ctx, args))),
            names::BROWSER_EMULATE => Box::new(move |handle| PageJob::new(handle, move |ctx| tools::emulate(ctx, args))),
            names::BROWSER_UPLOAD => Box::new(move |handle| PageJob::new(handle, move |ctx| tools::upload(ctx, args))),
            names::BROWSER_ASK => Box::new(move |handle| PageJob::new(handle, move |ctx| tools::ask_tool(ctx, args))),
            // `execute` only routes the browser family here.
            _ => {
                send(&reply, job_id, false, json!({"error": format!("unknown tool: {tool}")}));
                return;
            }
        };
        // docs/90 2.8: a worker reads its lead's page; acting there is the
        // lead's (and the person's) — refused before anything runs.
        // Opening a page without naming a tab gives it one of its own.
        let opens = tool == names::BROWSER_NAVIGATE && tab.is_none();
        let borrowed = self.borrowed_page(session, tab).is_some();
        if !opens && !read_only_tool(tool) && borrowed {
            let whose = match tab {
                Some(tab) => format!("tab {tab} is your lead's"),
                None => "the page you see is your lead's (you have none of your own)".to_owned(),
            };
            send(&reply, job_id, false, json!({"error": format!("{whose}: read it with browser_snapshot, browser_read or browser_screenshot, but do not act on it. To act, open your own page with browser_navigate.")}));
            return;
        }
        if let Some(tab) = tab {
            let key = self.resolve_session(session);
            let owned = self.shared.tab_pages.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get(&tab).is_some_and(|(owner, _)| *owner == key);
            let grant = (!owned).then(|| self.granted(&key, tab)).flatten();
            if grant.as_ref().is_some_and(|(_, read_only)| *read_only) && !read_only_tool(tool) {
                send(&reply, job_id, false, json!({"error": format!("tab {tab} is the person's and read-only for you: read it, or open your own tab with browser_tabs")}));
                return;
            }
        } else if !read_only_tool(tool) && self.current_page_read_only(session) {
            // A browser chat's default page is the person's tab in front
            // (owner 2026-11-29); Read only holds there too.
            send(&reply, job_id, false, json!({"error": "the page in front is the person's and read-only for you (Settings › Browser › Agents): read it, never act on it"}));
            return;
        }
        // A tab of the session's whose page sleeps (F-273) is woken, and the
        // call waits for it.
        let mut waking = None;
        if let Some(named) = tab.filter(|_| self.page_for(session, tab).is_err()) {
            if let Some(hook) = self.shared.browser_tabs.lock().unwrap_or_else(std::sync::PoisonError::into_inner).as_ref() {
                let (answer, woken) = mpsc::channel();
                hook(cx, TabsCall { session: session.to_owned(), params: json!({"op": WAKE_TAB, "tab": named}), id: job_id.clone(), reply: answer });
                waking = Some((woken, None));
            }
        }
        if tool != names::BROWSER_NAVIGATE && waking.is_none() {
            match self.page_for(session, tab) {
                Ok(Some(_)) => {}
                Ok(None) => {
                    send(&reply, job_id, false, json!({"error": "no browser for this session yet; browser_navigate opens it"}));
                    return;
                }
                Err(error) => {
                    send(&reply, job_id, false, json!({"error": error}));
                    return;
                }
            }
        }
        if !read_only_tool(tool) && !borrowed {
            if let Ok(Some(page)) = self.page_for(session, tab) {
                page.update(cx, |page, cx| page.end_annotate(cx));
            }
        }
        self.start_job(session, tab, label, job_id, reply, start);
        if let Some(job) = self.jobs.borrow_mut().last_mut() {
            job.waking = waking;
            job.opens = opens;
        }
    }
}

/// The `browser_tabs` op the service itself sends: build the page of a
/// sleeping tab.
pub(crate) const WAKE_TAB: &str = "wake";

/// Whether `tool` only reads a page: what a read-only tab grant allows.
pub(crate) fn read_only_tool(tool: &str) -> bool {
    matches!(
        tool,
        names::BROWSER_SNAPSHOT | names::BROWSER_READ | names::BROWSER_SCREENSHOT | names::BROWSER_WAIT | names::BROWSER_CONSOLE | names::BROWSER_NETWORK | names::BROWSER_ERRORS
    )
}

/// Whether `browser_navigate` takes `url`: `http`, `https`, `file`, or
/// `about:blank` — anything else (`javascript:`, `data:`, custom schemes)
/// is refused before any webview ever sees it.
pub(crate) fn browser_url_allowed(url: &str) -> bool {
    if url == "about:blank" {
        return true;
    }
    let lower = url.to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://") || lower.starts_with("file://")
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
mod tests {
    use super::*;
    use crate::layout::LayoutGlobal as _;
    use std::sync::atomic::{AtomicU32, AtomicU64};
    use std::time::Duration;

    use aui_terminal::{ScriptChunk, TermEvent, TerminalBackend, TerminalSession};
    use aui_webview::FakeWebBackend;
    use gpui::AppContext as _;

    static NEXT_PID: AtomicU32 = AtomicU32::new(1_000_000);
    static NEXT_ID: AtomicU64 = AtomicU64::new(1);

    /// A fresh support-dir stand-in per test: parallel tests never share a
    /// socket path, and the tree is removed afterwards.
    struct TmpDir {
        path: PathBuf,
    }

    impl TmpDir {
        fn new() -> Self {
            // Short on purpose: unix socket paths die past ~104 bytes
            // (SUN_LEN), and the default temp dir on this machine is already
            // most of that.
            let n = NEXT_PID.fetch_add(1, Ordering::Relaxed);
            let path = PathBuf::from(format!("/tmp/bt-{}-{n}", std::process::id()));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).expect("tmp dir");
            Self { path }
        }
    }

    impl Drop for TmpDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    struct Fixture {
        service: TerminalService,
        host: Entity<TerminalHost>,
        tmp: TmpDir,
        root: PathBuf,
        session: String,
    }

    /// A service whose person says yes to every command.
    fn fixture(cx: &mut gpui::TestAppContext, session: &str) -> Fixture {
        let fx = fixture_unasked(cx, session);
        fx.service.set_ask_hook(|_, ask| (ask.reply)(Ok(())));
        fx
    }

    fn fixture_unasked(cx: &mut gpui::TestAppContext, session: &str) -> Fixture {
        let tmp = TmpDir::new();
        let root = tmp.path.clone();
        let host = cx.new(|_| TerminalHost::new());
        let pid = NEXT_PID.fetch_add(1, Ordering::Relaxed);
        let service = TerminalService::start_at(host.clone(), &tmp.path, pid);
        service.register_session(session, root.clone());
        Fixture { service, host, tmp, root, session: session.into() }
    }

    /// One line-delimited request over a real socket, draining the service
    /// on the UI thread until the reply arrives. The socket thread waits;
    /// the test pumps — the same division the app's 15 ms task performs.
    fn call_as(
        cx: &mut gpui::TestAppContext,
        fx: &Fixture,
        session: &str,
        tool: &str,
        params: Value,
    ) -> Value {
        call_judged(cx, fx, session, tool, params, None)
    }

    /// No mode is known for any session: calls are judged by their token.
    fn unjudged(_: &App, _: &str) -> Option<aui_protocol::PermissionMode> {
        None
    }

    /// [`call_as`] with the calling session in `mode`.
    fn call_judged(
        cx: &mut gpui::TestAppContext,
        fx: &Fixture,
        session: &str,
        tool: &str,
        params: Value,
        mode: Option<aui_protocol::PermissionMode>,
    ) -> Value {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let request = serde_json::to_string(&json!({
            "id": id,
            "session": session,
            "token": provider::bridge_token::token_for(session),
            "tool": tool,
            "params": params,
        }))
        .expect("request serializes");
        let mut stream = UnixStream::connect(fx.service.socket_path()).expect("socket answers");
        stream.set_read_timeout(Some(Duration::from_millis(300))).expect("read timeout");
        stream.write_all(request.as_bytes()).expect("request writes");
        stream.write_all(b"\n").expect("request ends");
        stream.flush().expect("request flushes");
        let mut reader = BufReader::new(stream);
        for _ in 0..400 {
            cx.update(|cx| fx.service.drain(cx, &|_, _| mode));
            if let Some(reply) = try_recv(&mut reader, id) {
                return reply;
            }
        }
        panic!("{tool}: no reply after draining");
    }

    fn call(cx: &mut gpui::TestAppContext, fx: &Fixture, tool: &str, params: Value) -> Value {
        call_as(cx, fx, &fx.session.clone(), tool, params)
    }

    fn result(reply: &Value) -> Value {
        assert_eq!(reply.get("ok"), Some(&Value::Bool(true)), "tool succeeded: {reply}");
        reply.get("result").cloned().expect("success carries a result")
    }

    fn err_text(reply: &Value) -> String {
        assert_eq!(reply.get("ok"), Some(&Value::Bool(false)), "tool refused: {reply}");
        reply
            .pointer("/error/error")
            .and_then(Value::as_str)
            .expect("refusal names itself")
            .to_owned()
    }

    /// The service refuses what the calling session's mode refuses on the
    /// cards — one table, `mcp_bridge::classes`, for both — before anything
    /// runs, though the call carries its valid token; what the mode lets
    /// through is not refused here. Every tool, every mode.
    #[gpui::test]
    fn each_mode_refuses_on_the_socket_what_it_refuses_on_the_cards(cx: &mut gpui::TestAppContext) {
        use aui_protocol::PermissionMode::{AllowAll, DenyUnmatched, OnRequest, PromptUnmatched};
        use mcp_bridge::classes::{answer_call, ToolAnswer, TOOL_TABLE};
        for mode in [AllowAll, OnRequest, PromptUnmatched, DenyUnmatched] {
            let session = format!("mode-{}", NEXT_ID.fetch_add(1, Ordering::Relaxed));
            let fx = fixture(cx, &session);
            fx.service.set_pane_hook(|_, call| {
                let tool = call.tool.clone();
                call.answer(Ok(json!({"hooked": tool})));
            });
            for entry in TOOL_TABLE {
                let card = answer_call(entry.name, &json!({}), mode).expect("every tool has a class");
                // Past sessions and notes are read on a worker thread from
                // the database: where the mode lets one through, the
                // table's own tests cover it, and nothing is read here.
                if card != ToolAnswer::Refuse && names::MEMORY_TOOL_NAMES.contains(&entry.name) {
                    continue;
                }
                let reply = call_judged(cx, &fx, &session, entry.name, json!({}), Some(mode));
                let refused = reply["ok"] == json!(false)
                    && reply.pointer("/error/error").and_then(Value::as_str).is_some_and(|error| error.starts_with(REFUSED_MODE));
                assert_eq!(refused, card == ToolAnswer::Refuse, "{} in {mode:?}: the card says {card:?}, the socket said {reply}", entry.name);
            }
        }
    }

    /// A request line past the cap is refused and the connection closed,
    /// before any of it is parsed.
    #[gpui::test]
    fn an_oversized_request_line_is_refused(cx: &mut gpui::TestAppContext) {
        let fx = fixture(cx, "cap-1");
        fx.service.set_conn_limits(ConnLimits { max_line: 1024, ..ConnLimits::SERVED });
        let mut stream = UnixStream::connect(fx.service.socket_path()).expect("socket answers");
        stream.set_read_timeout(Some(Duration::from_secs(5))).expect("read timeout");
        let request = json!({"id": 1, "session": "cap-1", "token": provider::bridge_token::token_for("cap-1"), "tool": "terminal_list", "params": {"pad": "x".repeat(4096)}});
        // The service may hang up before it has read all of it.
        let _ = stream.write_all(format!("{request}\n").as_bytes());
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        reader.read_line(&mut line).expect("a reply, not a silence");
        assert!(line.contains(REFUSED_TOO_LONG), "{line}");
        line.clear();
        assert_eq!(reader.read_line(&mut line).ok(), Some(0), "then the connection is closed: {line}");
    }

    /// A client that connects and never writes is dropped once the read
    /// timeout passes, not held open on a thread forever.
    #[gpui::test]
    fn a_silent_connection_is_dropped_after_the_read_timeout(cx: &mut gpui::TestAppContext) {
        let fx = fixture(cx, "slow-1");
        fx.service.set_conn_limits(ConnLimits { read_timeout: Duration::from_millis(200), ..ConnLimits::SERVED });
        let stream = UnixStream::connect(fx.service.socket_path()).expect("socket answers");
        stream.set_read_timeout(Some(Duration::from_secs(5))).expect("read timeout");
        let started = Instant::now();
        let mut byte = [0u8; 1];
        let read = std::io::Read::read(&mut &stream, &mut byte).expect("the service hangs up before the client gives up");
        assert_eq!(read, 0, "an end of file");
        assert!(started.elapsed() < Duration::from_secs(3), "{:?}", started.elapsed());
    }

    /// Connections past the cap are refused at once; when the held ones
    /// go, there is room again.
    #[gpui::test]
    fn connections_past_the_cap_are_refused(cx: &mut gpui::TestAppContext) {
        let fx = fixture(cx, "many-1");
        fx.service.set_conn_limits(ConnLimits { max_conns: 2, ..ConnLimits::SERVED });
        let held: Vec<UnixStream> = (0..2).map(|_| UnixStream::connect(fx.service.socket_path()).expect("socket answers")).collect();
        let third = UnixStream::connect(fx.service.socket_path()).expect("the kernel accepts it");
        third.set_read_timeout(Some(Duration::from_secs(5))).expect("read timeout");
        let mut line = String::new();
        BufReader::new(&third).read_line(&mut line).expect("a refusal, not a silence");
        assert!(line.contains(REFUSED_BUSY), "{line}");
        drop(held);
        let deadline = Instant::now() + Duration::from_secs(5);
        while fx.service.shared.conns.load(Ordering::Acquire) > 0 {
            assert!(Instant::now() < deadline, "the held connections were let go");
            std::thread::sleep(Duration::from_millis(10));
        }
        let ok = call(cx, &fx, "terminal_list", json!({}));
        assert_eq!(ok["ok"], json!(true), "room again: {ok}");
    }

    /// A Read-only session's `terminal_run` that reaches the socket is
    /// refused there, and nothing is typed: it used to run with no card,
    /// trusting the provider to have refused it.
    #[gpui::test]
    fn a_read_only_terminal_run_is_refused_and_types_nothing(cx: &mut gpui::TestAppContext) {
        let fx = fixture(cx, "ro-run");
        let reply = call_judged(cx, &fx, "ro-run", "terminal_run", json!({"command": "echo read-only"}), Some(aui_protocol::PermissionMode::DenyUnmatched));
        assert!(err_text(&reply).starts_with(REFUSED_MODE), "refused by the mode: {reply}");
        assert!(cx.update(|cx| fx.host.read(cx).tabs_for(&fx.root).is_empty()), "no tab opened, nothing typed");
    }

    /// docs/85 13.1: a pane tool reaches the harness's hook with the
    /// bridge's own session and root (rule 20) and answers from there; with
    /// no hook it says the tools are not available.
    #[gpui::test]
    fn a_pane_tool_reaches_the_hook_with_the_bridges_session_and_root(cx: &mut gpui::TestAppContext) {
        let fx = fixture(cx, "sp-1");
        let message = err_text(&call(cx, &fx, "pane_show", json!({"view": "terminal"})));
        assert!(message.contains("not available"), "{message}");
        let seen = Arc::new(Mutex::new(Vec::new()));
        {
            let seen = seen.clone();
            fx.service.set_pane_hook(move |_, call: PaneCall| {
                seen.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push((call.tool.clone(), call.session.clone(), call.root.clone(), call.params.clone()));
                call.answer(Ok(json!({"shown": "the terminal"})));
            });
        }
        let out = result(&call(cx, &fx, "pane_show", json!({"view": "terminal", "session": "someone-else"})));
        assert_eq!(out["shown"], "the terminal");
        let seen = seen.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].0, "pane_show");
        assert_eq!(seen[0].1, "sp-1", "the bridge's session, never the agent's word");
        assert_eq!(seen[0].2, fx.root);
        for tool in names::PANE_TOOL_NAMES {
            assert!(!TOOL_NAMES.contains(&tool) && !BROWSER_TOOL_NAMES.contains(&tool), "{tool} routes once");
        }
    }

    /// A scripted pty that answers writes: once the session pastes a command
    /// and sends Enter, later polls replay a full OSC 133 block — a running
    /// one first, the `D` close after `finish_after` running polls (never,
    /// when that is `usize::MAX`). Each running poll also replays `trickle`.
    #[derive(Clone, Copy)]
    enum Stage {
        Idle,
        Running { polls: usize },
        Done,
    }

    struct RespondBackend {
        nonce: String,
        seen: Vec<u8>,
        used: usize,
        stage: Stage,
        exit: i32,
        first_output: Vec<u8>,
        trickle: Vec<u8>,
        finish_after: usize,
    }

    impl RespondBackend {
        fn new(nonce: &str, exit: i32, first_output: Vec<u8>) -> Self {
            Self {
                nonce: nonce.into(),
                seen: Vec::new(),
                used: 0,
                stage: Stage::Idle,
                exit,
                first_output,
                trickle: Vec::new(),
                finish_after: 1,
            }
        }

        fn trickling(nonce: &str, first_output: Vec<u8>, trickle: Vec<u8>) -> Self {
            Self {
                nonce: nonce.into(),
                seen: Vec::new(),
                used: 0,
                stage: Stage::Idle,
                exit: 0,
                first_output,
                trickle,
                finish_after: usize::MAX,
            }
        }

        /// The command line the session just submitted: bytes since the last
        /// Enter, without bracketed-paste wrapping.
        fn take_command(&mut self) -> String {
            let end = self.seen[self.used..]
                .iter()
                .position(|b| *b == b'\r')
                .map(|i| self.used + i)
                .unwrap_or(self.seen.len());
            let raw = String::from_utf8_lossy(&self.seen[self.used..end]).into_owned();
            self.used = if end < self.seen.len() { end + 1 } else { end };
            raw.replace("\u{1b}[200~", "").replace("\u{1b}[201~", "").trim().to_owned()
        }

        fn open_chunk(&self, command: &str) -> Vec<u8> {
            let cmd = base64::engine::general_purpose::STANDARD.encode(command);
            // No prompt text: the block's output range then holds exactly
            // the program's bytes, which is what the cap tests compare.
            format!(
                "\x1b]133;A;k={n}\x07\x1b]133;C;k={n};cmd={cmd};enc=b64\x07\r\n{out}",
                n = self.nonce,
                out = String::from_utf8_lossy(&self.first_output),
            )
            .into_bytes()
        }

        fn done_chunk(&self) -> Vec<u8> {
            format!("\x1b]133;D;{e};k={n}\x07", e = self.exit, n = self.nonce).into_bytes()
        }
    }

    impl TerminalBackend for RespondBackend {
        fn spawn(&mut self, _shell: &str, _cwd: &Path) -> std::io::Result<()> {
            Ok(())
        }

        fn write(&mut self, bytes: &[u8]) {
            self.seen.extend_from_slice(bytes);
        }

        fn resize(&mut self, _cols: u16, _rows: u16) {}

        fn poll(&mut self) -> Vec<TermEvent> {
            match self.stage {
                Stage::Idle => {
                    if self.seen[self.used..].contains(&b'\r') {
                        let command = self.take_command();
                        self.stage = Stage::Running { polls: 0 };
                        vec![TermEvent::Output(self.open_chunk(&command))]
                    } else {
                        vec![]
                    }
                }
                Stage::Running { polls } => {
                    if polls >= self.finish_after {
                        self.stage = Stage::Done;
                        vec![TermEvent::Output(self.done_chunk())]
                    } else {
                        self.stage = Stage::Running { polls: polls + 1 };
                        if self.trickle.is_empty() {
                            vec![]
                        } else {
                            vec![TermEvent::Output(self.trickle.clone())]
                        }
                    }
                }
                Stage::Done => vec![],
            }
        }
    }

    /// A tab over a responding backend. The owner is the caller's: most
    /// service tabs are agent-owned, and the user-tab sharing tests need a
    /// user-owned one running an agent-started block.
    fn open_responding(
        cx: &mut gpui::TestAppContext,
        fx: &Fixture,
        title: &str,
        owner: TabOwner,
        backend: RespondBackend,
    ) -> String {
        let nonce = backend.nonce.clone();
        let root = fx.root.clone();
        let origin = Some(fx.session.clone());
        cx.update(|cx| {
            fx.host.update(cx, |host, cx| {
                let session =
                    TerminalSession::new(Box::new(backend), 100, 32).with_nonce(&nonce);
                host.open_session(&root, title.into(), owner, origin, session, cx)
            })
        })
    }

    /// A tab over a recording: writes vanish, so runs never complete — the
    /// timeout and refusal paths' route.
    fn open_recording(
        cx: &mut gpui::TestAppContext,
        fx: &Fixture,
        title: &str,
        owner: TabOwner,
        bytes: Vec<u8>,
        nonce: &str,
    ) -> String {
        let root = fx.root.clone();
        let origin = Some(fx.session.clone());
        cx.update(|cx| {
            fx.host.update(cx, |host, cx| {
                let script = vec![ScriptChunk { at: Duration::from_millis(0), bytes }];
                let id = host.open_fake(&root, title.into(), owner, origin, script, nonce, cx);
                host.drain(&id, cx);
                id
            })
        })
    }

    /// One scripted chunk whose block is still running: `C` arrived, `D`
    /// never did, the command riding the `C` payload.
    fn running_script(nonce: &str, command: &str) -> Vec<u8> {
        let cmd = base64::engine::general_purpose::STANDARD.encode(command);
        format!(
            "\x1b]133;A;k={nonce}\x07test % \x1b]133;C;k={nonce};cmd={cmd};enc=b64\x07\r\npartial output"
        )
        .into_bytes()
    }

    /// One request written, reply not yet read: for tests that drain by
    /// hand between the two (a `wait: exit` observed mid-flight).
    fn send_json(fx: &Fixture, session: &str, id: u64, tool: &str, params: Value) -> BufReader<UnixStream> {
        let request = serde_json::to_string(&json!({
            "id": id, "session": session, "token": provider::bridge_token::token_for(session), "tool": tool, "params": params,
        }))
        .expect("request serializes");
        let mut stream = UnixStream::connect(fx.service.socket_path()).expect("socket answers");
        stream.set_read_timeout(Some(Duration::from_millis(300))).expect("read timeout");
        stream.write_all(request.as_bytes()).expect("request writes");
        stream.write_all(b"\n").expect("request ends");
        stream.flush().expect("request flushes");
        BufReader::new(stream)
    }

    /// One non-blocking reply attempt: `None` when the service has not
    /// answered yet (it answers from `drain`, on the UI thread).
    fn try_recv(reader: &mut BufReader<UnixStream>, id: u64) -> Option<Value> {
        let mut line = String::new();
        match reader.read_line(&mut line) {
            Ok(0) => panic!("server closed the connection"),
            Ok(_) => {
                if line.trim().is_empty() {
                    return None;
                }
                let reply: Value = serde_json::from_str(&line)
                    .unwrap_or_else(|e| panic!("reply parses ({} bytes): {e}", line.len()));
                assert_eq!(reply.get("id"), Some(&json!(id)), "ids echo");
                Some(reply)
            }
            Err(e)
                if e.kind() == std::io::ErrorKind::TimedOut
                    || e.kind() == std::io::ErrorKind::WouldBlock =>
            {
                None
            }
            Err(e) => panic!("socket read failed: {e}"),
        }
    }

    #[gpui::test]
    fn the_socket_is_owner_only_and_dies_with_the_service(cx: &mut gpui::TestAppContext) {
        let tmp = TmpDir::new();
        // A crash-leftover file binds fine once removed.
        let pid = NEXT_PID.fetch_add(1, Ordering::Relaxed);
        let stale = socket_path_for(&tmp.path, pid);
        std::fs::create_dir_all(stale.parent().expect("run dir")).expect("run dir");
        // A pre-existing run dir with loose modes is tightened, not kept.
        std::fs::set_permissions(
            stale.parent().expect("run dir"),
            std::fs::Permissions::from_mode(0o777),
        )
        .expect("loose run dir");
        std::fs::write(&stale, b"stale").expect("stale file");
        let host = cx.new(|_| TerminalHost::new());
        let service = TerminalService::start_at(host, &tmp.path, pid);
        assert_eq!(service.socket_path(), stale);
        let dir_mode = std::fs::metadata(stale.parent().expect("run dir"))
            .expect("run dir reads")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(dir_mode, 0o700, "the run dir is owner-only");
        let sock_mode =
            std::fs::metadata(&stale).expect("socket reads").permissions().mode() & 0o777;
        assert_eq!(sock_mode, 0o600, "the socket is owner-only");
        assert!(UnixStream::connect(&stale).is_ok(), "the service answers");
        // A second window keeps its hands off the first window's name.
        let host2 = cx.new(|_| TerminalHost::new());
        let second = TerminalService::start_at(host2, &tmp.path, pid);
        drop(second);
        assert!(stale.exists(), "a guest drop removes nothing");
        drop(service);
        assert!(!stale.exists(), "quit removes the socket");
    }

    #[gpui::test]
    fn unknown_sessions_are_refused(cx: &mut gpui::TestAppContext) {
        let fx = fixture(cx, "s1");
        let reply = call_as(cx, &fx, "ghost", "terminal_list", json!({}));
        assert!(err_text(&reply).contains("unknown session"), "refusal names it: {reply}");
    }

    /// A session that left the list is let go: a bridge still holding its
    /// token (or the request id's it opened under) is refused at the
    /// socket, nothing the service keeps names either id, and a fresh
    /// token finds no session to run for.
    #[gpui::test]
    fn a_forgotten_sessions_token_is_refused(cx: &mut gpui::TestAppContext) {
        let fx = fixture(cx, "fg-s1");
        cx.update(|cx| fx.service.alias_session("fg-req", "fg-s1", cx));
        fx.service.set_worker_lead("fg-s1", Some("fg-lead"));
        let (old, alias) = (provider::bridge_token::token_for("fg-s1"), provider::bridge_token::token_for("fg-req"));
        assert_eq!(result(&call(cx, &fx, "terminal_list", json!({}))), json!({"tabs": []}), "served before");
        fx.service.forget_sessions(&["fg-s1".to_owned()], true, &[]);
        for (session, token) in [("fg-s1", &old), ("fg-req", &alias)] {
            let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
            let request = json!({"id": id, "session": session, "token": token, "tool": "terminal_list", "params": {}});
            let mut stream = UnixStream::connect(fx.service.socket_path()).expect("socket answers");
            stream.set_read_timeout(Some(Duration::from_millis(300))).expect("read timeout");
            stream.write_all(format!("{request}\n").as_bytes()).expect("request writes");
            let mut reader = BufReader::new(stream);
            let reply = (0..100)
                .find_map(|_| {
                    cx.update(|cx| fx.service.drain(cx, &unjudged));
                    try_recv(&mut reader, id)
                })
                .expect("a reply");
            assert!(err_text(&reply).contains("bridge token"), "{session}'s old token is refused: {reply}");
            assert_eq!(fx.service.holders_of(session), Vec::<&str>::new(), "nothing names {session}");
        }
        assert!(err_text(&call(cx, &fx, "terminal_list", json!({}))).contains("unknown session"), "a fresh token finds no session");
    }

    /// docs/85 10.0: a registered session id alone is not enough — a call
    /// with a missing, wrong or another session's token is refused before
    /// it is queued, and the right token is served.
    #[gpui::test]
    fn a_call_without_its_sessions_token_is_refused(cx: &mut gpui::TestAppContext) {
        let fx = fixture(cx, "tok-s1");
        fx.service.register_session("tok-s2", fx.root.clone());
        let other = provider::bridge_token::token_for("tok-s2");
        let raw = |token: Option<&str>| {
            let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
            let mut request = json!({"id": id, "session": "tok-s1", "tool": "terminal_list", "params": {}});
            if let Some(token) = token {
                request["token"] = json!(token);
            }
            let mut stream = UnixStream::connect(fx.service.socket_path()).expect("socket answers");
            stream.set_read_timeout(Some(Duration::from_millis(300))).expect("read timeout");
            stream.write_all(format!("{request}\n").as_bytes()).expect("request writes");
            let mut reader = BufReader::new(stream);
            for _ in 0..100 {
                cx.update(|cx| fx.service.drain(cx, &unjudged));
                if let Some(reply) = try_recv(&mut reader, id) {
                    return reply;
                }
            }
            panic!("no reply");
        };
        for token in [None, Some("not-the-token"), Some(other.as_str())] {
            let reply = raw(token);
            assert_eq!(reply["ok"], json!(false), "{token:?} refused: {reply}");
            assert!(err_text(&reply).contains("bridge token"), "refusal names the token: {reply}");
        }
        let ok = call(cx, &fx, "terminal_list", json!({}));
        assert_eq!(ok["ok"], json!(true), "the session's own token is served: {ok}");
    }

    #[gpui::test]
    fn open_and_list_report_the_contract_shape(cx: &mut gpui::TestAppContext) {
        let fx = fixture(cx, "s1");
        assert_eq!(result(&call(cx, &fx, "terminal_list", json!({}))), json!({"tabs": []}));
        let subdir = fx.tmp.path.join("sub");
        std::fs::create_dir_all(&subdir).expect("subdir");
        let t1 = result(&call(cx, &fx, "terminal_open", json!({"title": "agent shell"})));
        assert_eq!(t1.get("tab"), Some(&json!("t1")));
        let t2 = result(
            &call(cx, &fx, "terminal_open", json!({"cwd": subdir.to_string_lossy(), "title": "down"})),
        );
        assert_eq!(t2.get("tab"), Some(&json!("t2")));
        let bad = call(cx, &fx, "terminal_open", json!({"cwd": "/no/such/dir-anywhere"}));
        assert!(err_text(&bad).contains("cwd does not exist"), "refusal: {bad}");
        let tabs = result(&call(cx, &fx, "terminal_list", json!({})));
        let tabs = tabs.get("tabs").and_then(Value::as_array).expect("tabs array");
        assert_eq!(tabs.len(), 2);
        assert_eq!(tabs[0].get("owner"), Some(&json!("agent")));
        assert_eq!(tabs[0].get("cwd"), Some(&json!(fx.root.to_string_lossy())));
        assert_eq!(tabs[0].get("last_block"), Some(&Value::Null));
        assert_eq!(tabs[0].get("busy"), Some(&Value::Bool(false)));
        assert_eq!(tabs[1].get("cwd"), Some(&json!(subdir.to_string_lossy())));
        assert_eq!(tabs[1].get("owner"), Some(&json!("agent")));
    }

    #[gpui::test]
    fn run_wait_exit_returns_code_and_output(cx: &mut gpui::TestAppContext) {
        let fx = fixture(cx, "s1");
        let hooks = Arc::new(AtomicU64::new(0));
        let seen = hooks.clone();
        fx.service.set_activity_hook(move |_, session| {
            assert_eq!(session, Some("s1"), "the hook names whose run it is");
            seen.fetch_add(1, Ordering::Relaxed);
        });
        open_responding(
            cx,
            &fx,
            "agent",
            TabOwner::Agent,
            RespondBackend::new("exit-nonce", 3, b"hello from agent\r\nsecond line\r\n".to_vec()),
        );
        let out = result(
            &call(cx, &fx, "terminal_run", json!({"command": "echo hi", "tab": "t1", "wait": "exit"})),
        );
        assert_eq!(out.get("tab"), Some(&json!("t1")));
        assert_eq!(out.get("block"), Some(&json!("t1:0")));
        assert_eq!(out.get("status"), Some(&json!("exited")));
        assert_eq!(out.get("exit_code"), Some(&json!(3)));
        assert!(out.get("duration_ms").and_then(Value::as_u64).is_some(), "duration: {out}");
        let output = out.get("output").and_then(Value::as_str).expect("output text");
        assert!(output.contains("hello from agent") && output.contains("second line"), "output: {output}");
        assert_eq!(out.get("truncated_bytes"), Some(&json!(0)));
        assert!(out.get("cursor").and_then(Value::as_i64).is_some(), "cursor: {out}");
        assert_eq!(fx.service.pending_runs(), 0, "the run answered and retired");
        assert_eq!(hooks.load(Ordering::Relaxed), 1, "the dock opens for a run");
        cx.read(|cx| {
            let blocks = fx.host.read(cx).get("t1").expect("tab").session.read(cx).blocks();
            assert_eq!(blocks.len(), 1);
            assert!(!blocks[0].running());
            assert_eq!(blocks[0].author, BlockAuthor::Agent, "the run's block carries the agent mark");
            assert_eq!(blocks[0].command, "echo hi", "the command rides the C payload");
        });
        let tabs = result(&call(cx, &fx, "terminal_list", json!({})));
        let tabs = tabs.get("tabs").and_then(Value::as_array).expect("tabs array");
        assert_eq!(tabs[0].get("last_block"), Some(&json!("t1:0")));
    }

    #[gpui::test]
    fn exit_waits_across_drains(cx: &mut gpui::TestAppContext) {
        let fx = fixture(cx, "s1");
        open_responding(cx, &fx, "agent", TabOwner::Agent, RespondBackend::new("mid-nonce", 0, b"hi\r\n".to_vec()));
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let mut reader =
            send_json(&fx, &fx.session.clone(), id, "terminal_run", json!({"command": "echo hi", "tab": "t1"}));
        // The accept thread queues asynchronously (it polls every 50 ms):
        // drain until the run is in flight, then observe it mid-flight.
        for _ in 0..400 {
            cx.update(|cx| fx.service.drain(cx, &unjudged));
            if fx.service.pending_runs() == 1 {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(fx.service.pending_runs(), 1, "the C arrived, the D has not");
        let mut reply = try_recv(&mut reader, id);
        for _ in 0..400 {
            if reply.is_some() {
                break;
            }
            cx.update(|cx| fx.service.drain(cx, &unjudged));
            reply = try_recv(&mut reader, id);
        }
        let reply = reply.expect("the D closes the run");
        assert_eq!(result(&reply).get("status"), Some(&json!("exited")));
        assert_eq!(fx.service.pending_runs(), 0);
    }

    #[gpui::test]
    fn wait_none_answers_running_and_marks_late(cx: &mut gpui::TestAppContext) {
        let fx = fixture(cx, "s1");
        open_responding(cx, &fx, "agent", TabOwner::Agent, RespondBackend::new("late-nonce", 0, b"late output\r\n".to_vec()));
        let out = result(
            &call(cx, &fx, "terminal_run", json!({"command": "echo late", "tab": "t1", "wait": "none"})),
        );
        assert_eq!(out.get("status"), Some(&json!("running")));
        assert_eq!(out.get("block"), Some(&json!("t1:0")));
        assert_eq!(out.get("duration_ms"), Some(&json!(0)));
        assert_eq!(fx.service.pending_runs(), 0, "wait:none never pends");
        for _ in 0..6 {
            cx.update(|cx| fx.service.drain(cx, &unjudged));
            cx.read(|cx| fx.host.read(cx).get("t1").expect("tab").session.read(cx).pump());
        }
        cx.read(|cx| {
            let blocks = fx.host.read(cx).get("t1").expect("tab").session.read(cx).blocks();
            assert_eq!(blocks.len(), 1);
            assert!(!blocks[0].running(), "drains pumped the close");
            assert_eq!(blocks[0].author, BlockAuthor::Agent, "the late block is still marked");
        });
    }

    #[gpui::test]
    fn timeout_leaves_it_running_and_read_continues(cx: &mut gpui::TestAppContext) {
        let fx = fixture(cx, "s1");
        open_responding(
            cx,
            &fx,
            "agent",
            TabOwner::Agent,
            RespondBackend::trickling("tick-nonce", b"partial\r\n".to_vec(), b"tick\r\n".to_vec()),
        );
        let out = result(
            &call(
                cx,
                &fx,
                "terminal_run",
                json!({"command": "sleep 300", "tab": "t1", "timeout_ms": 50}),
            ),
        );
        assert_eq!(out.get("status"), Some(&json!("timeout")));
        assert!(out.get("duration_ms").and_then(Value::as_u64).is_some(), "duration: {out}");
        let output = out.get("output").and_then(Value::as_str).expect("output text");
        assert!(output.contains("partial"), "what arrived so far: {output}");
        let cursor = out.get("cursor").and_then(Value::as_i64).expect("cursor");
        assert_eq!(fx.service.pending_runs(), 0, "timeout stops waiting");
        // A scripted tab has no reader thread of its own.
        for _ in 0..5 {
            cx.read(|cx| fx.host.read(cx).get("t1").expect("tab").session.read(cx).pump());
        }
        let read = result(&call(cx, &fx, "terminal_read", json!({"tab": "t1", "since": cursor})));
        assert_eq!(read.get("running"), Some(&Value::Bool(true)), "the command runs on");
        let output = read.get("output").and_then(Value::as_str).expect("delta text");
        assert!(output.contains("tick"), "what arrived since: {output}");
        assert!(
            read.get("cursor").and_then(Value::as_i64).expect("cursor") > cursor,
            "the cursor advanced: {read}"
        );
        let block = result(&call(cx, &fx, "terminal_read", json!({"tab": "t1", "block": "t1:0"})));
        assert_eq!(block.get("running"), Some(&Value::Bool(true)));
        assert!(
            block.get("output").and_then(Value::as_str).expect("block text").contains("partial"),
            "block reads see the running block: {block}"
        );
    }

    #[gpui::test]
    fn auto_reuses_idle_and_opens_new_when_busy(cx: &mut gpui::TestAppContext) {
        let fx = fixture(cx, "s1");
        open_recording(cx, &fx, "user shell", TabOwner::User, b"test % ".to_vec(), "idle-nonce");
        let out = result(
            &call(cx, &fx, "terminal_run", json!({"command": "true", "tab": "auto", "wait": "none"})),
        );
        assert_eq!(out.get("tab"), Some(&json!("t1")), "D43: the idle active tab takes it");
        let busy =
            open_recording(cx, &fx, "busy shell", TabOwner::User, running_script("busy-nonce", "sleep 300"), "busy-nonce");
        assert_eq!(busy, "t2");
        let out = result(
            &call(cx, &fx, "terminal_run", json!({"command": "true", "tab": "auto", "wait": "none"})),
        );
        assert_eq!(out.get("tab"), Some(&json!("t3")), "D43: a busy tab never takes a command");
        let tabs = result(&call(cx, &fx, "terminal_list", json!({})));
        let tabs = tabs.get("tabs").and_then(Value::as_array).expect("tabs array");
        assert_eq!(tabs[2].get("owner"), Some(&json!("agent")), "the fallback tab is the agent's");
        let refused = call(cx, &fx, "terminal_run", json!({"command": "echo hi", "tab": "t2"}));
        let message = err_text(&refused);
        assert!(
            message.contains("owned by the user") && message.contains("sleep 300"),
            "names it: {message}"
        );
    }

    #[gpui::test]
    fn run_into_an_idle_user_tab_succeeds(cx: &mut gpui::TestAppContext) {
        let fx = fixture(cx, "s1");
        open_recording(cx, &fx, "user shell", TabOwner::User, b"test % ".to_vec(), "idle-run-nonce");
        let out = result(
            &call(cx, &fx, "terminal_run", json!({"command": "true", "tab": "t1", "wait": "none"})),
        );
        assert_eq!(out.get("tab"), Some(&json!("t1")), "D43: an idle user tab takes the run");
    }

    #[gpui::test]
    fn run_refuses_an_altscreen_user_tab_and_auto_opens_an_agent_one(cx: &mut gpui::TestAppContext) {
        let fx = fixture(cx, "s1");
        open_recording(
            cx,
            &fx,
            "person pager",
            TabOwner::User,
            b"\x1b[?1049hless\rlines\r\n:".to_vec(),
            "less-nonce",
        );
        cx.read(|cx| {
            assert!(
                fx.host.read(cx).get("t1").expect("tab").session.read(cx).alt_screen(),
                "the script entered the alternate screen"
            );
        });
        let refused = call(cx, &fx, "terminal_run", json!({"command": "echo hi", "tab": "t1"}));
        let message = err_text(&refused);
        assert!(
            message.contains("owned by the user") && message.contains("busy"),
            "names it: {message}"
        );
        let out = result(
            &call(cx, &fx, "terminal_run", json!({"command": "true", "tab": "auto", "wait": "none"})),
        );
        assert_eq!(out.get("tab"), Some(&json!("t2")), "auto never takes an alt-screen tab");
        let tabs = result(&call(cx, &fx, "terminal_list", json!({})));
        let tabs = tabs.get("tabs").and_then(Value::as_array).expect("tabs array");
        assert_eq!(tabs[1].get("owner"), Some(&json!("agent")), "the fallback tab is the agent's");
    }

    #[gpui::test]
    fn send_into_user_tabs_reaches_only_agent_started_prompts(cx: &mut gpui::TestAppContext) {
        let fx = fixture(cx, "s1");
        // Idle: the person's own prompt — hands off.
        open_recording(cx, &fx, "idle shell", TabOwner::User, b"test % ".to_vec(), "idle-nonce");
        let refused = call(cx, &fx, "terminal_send", json!({"tab": "t1", "text": "x"}));
        assert!(err_text(&refused).contains("owned by the user"), "refusal: {refused}");
        // Busy with the person's own command: a human-authored running
        // block the agent must never type into.
        open_recording(
            cx,
            &fx,
            "person shell",
            TabOwner::User,
            running_script("person-nonce", "ssh prod"),
            "person-nonce",
        );
        let refused = call(cx, &fx, "terminal_send", json!({"tab": "t2", "text": "x"}));
        assert!(err_text(&refused).contains("owned by the user"), "refusal: {refused}");
        // Busy with a command the agent ran there: answering its prompt is
        // the one send a user tab takes.
        open_responding(
            cx,
            &fx,
            "shared shell",
            TabOwner::User,
            RespondBackend::trickling(
                "shared-nonce",
                b"partial\r\n".to_vec(),
                b"tick\r\n".to_vec(),
            ),
        );
        let started = result(
            &call(cx, &fx, "terminal_run", json!({"command": "sleep 300", "tab": "t3", "wait": "none"})),
        );
        assert_eq!(started.get("tab"), Some(&json!("t3")));
        assert_eq!(
            result(&call(cx, &fx, "terminal_send", json!({"tab": "t3", "text": "y", "keys": "enter"}))),
            json!({"ok": true})
        );
        // Agent-owned tabs stay unrestricted, even mid-command.
        open_responding(
            cx,
            &fx,
            "agent shell",
            TabOwner::Agent,
            RespondBackend::trickling("own-nonce", b"partial\r\n".to_vec(), Vec::new()),
        );
        let started = result(
            &call(cx, &fx, "terminal_run", json!({"command": "sleep 300", "tab": "t4", "wait": "none"})),
        );
        assert_eq!(started.get("tab"), Some(&json!("t4")));
        assert_eq!(
            result(&call(cx, &fx, "terminal_send", json!({"tab": "t4", "text": "z"}))),
            json!({"ok": true})
        );
    }

    #[gpui::test]
    fn close_is_refused_for_user_tabs(cx: &mut gpui::TestAppContext) {
        let fx = fixture(cx, "s1");
        open_recording(cx, &fx, "user shell", TabOwner::User, b"test % ".to_vec(), "close-nonce");
        let open = result(&call(cx, &fx, "terminal_open", json!({})));
        assert_eq!(open.get("tab"), Some(&json!("t2")));
        let refused = call(cx, &fx, "terminal_close", json!({"tab": "t1"}));
        assert!(err_text(&refused).contains("owned by the user"), "refusal: {refused}");
        let missing = call(cx, &fx, "terminal_close", json!({"tab": "t404"}));
        assert!(err_text(&missing).contains("unknown tab"), "refusal: {missing}");
        assert_eq!(result(&call(cx, &fx, "terminal_close", json!({"tab": "t2"}))), json!({"ok": true}));
        let tabs = result(&call(cx, &fx, "terminal_list", json!({})));
        let tabs = tabs.get("tabs").and_then(Value::as_array).expect("tabs array");
        assert_eq!(tabs.len(), 1, "only the agent tab closed: {tabs:?}");
        assert_eq!(tabs[0].get("tab"), Some(&json!("t1")));
    }

    #[gpui::test]
    fn tabs_belong_to_the_registered_project(cx: &mut gpui::TestAppContext) {
        let fx = fixture(cx, "s1");
        let other = fx.tmp.path.join("other");
        std::fs::create_dir_all(&other).expect("other root");
        fx.service.register_session("s2", other.clone());
        assert_eq!(
            result(&call_as(cx, &fx, "s2", "terminal_list", json!({}))),
            json!({"tabs": []}),
            "a session sees only its own project's tabs"
        );
        let open = result(&call_as(cx, &fx, "s2", "terminal_open", json!({})));
        assert_eq!(open.get("tab"), Some(&json!("t1")));
        let tabs = result(&call_as(cx, &fx, "s2", "terminal_list", json!({})));
        let tabs = tabs.get("tabs").and_then(Value::as_array).expect("tabs array");
        assert_eq!(tabs[0].get("cwd"), Some(&json!(other.to_string_lossy())));
        let refused = call_as(cx, &fx, "s2", "terminal_read", json!({"tab": "t9"}));
        assert!(err_text(&refused).contains("unknown tab"), "refusal: {refused}");
        let mine = result(&call(cx, &fx, "terminal_list", json!({})));
        assert_eq!(mine.get("tabs").and_then(Value::as_array).expect("tabs").len(), 0);
        let others = call(cx, &fx, "terminal_read", json!({"tab": "t1"}));
        assert!(
            err_text(&others).contains("belongs to another project"),
            "s1 cannot touch s2's tab: {others}"
        );
    }

    #[gpui::test]
    fn run_validates_its_inputs(cx: &mut gpui::TestAppContext) {
        let fx = fixture(cx, "s1");
        let empty = call(cx, &fx, "terminal_run", json!({"command": "   "}));
        assert!(err_text(&empty).contains("command is empty"), "refusal: {empty}");
        let wait = call(cx, &fx, "terminal_run", json!({"command": "echo hi", "wait": "whenever"}));
        assert!(err_text(&wait).contains("wait must be"), "refusal: {wait}");
        let tab = call(cx, &fx, "terminal_run", json!({"command": "echo hi", "tab": "t404"}));
        assert!(err_text(&tab).contains("unknown tab"), "refusal: {tab}");
    }

    #[gpui::test]
    fn send_types_text_and_named_keys(cx: &mut gpui::TestAppContext) {
        let fx = fixture(cx, "s1");
        open_recording(cx, &fx, "agent shell", TabOwner::Agent, b"test % ".to_vec(), "send-nonce");
        assert_eq!(
            result(&call(cx, &fx, "terminal_send", json!({"tab": "t1", "text": "hello"}))),
            json!({"ok": true})
        );
        assert_eq!(
            result(&call(cx, &fx, "terminal_send", json!({"tab": "t1", "keys": "enter"}))),
            json!({"ok": true})
        );
        assert_eq!(
            result(&call(cx, &fx, "terminal_send", json!({"tab": "t1", "keys": ["ctrl-c", "ctrl-d"]}))),
            json!({"ok": true})
        );
        let neither = call(cx, &fx, "terminal_send", json!({"tab": "t1"}));
        assert!(err_text(&neither).contains("needs text or keys"), "refusal: {neither}");
        let bogus = call(cx, &fx, "terminal_send", json!({"tab": "t1", "keys": "bogus"}));
        assert!(err_text(&bogus).contains("unknown key"), "refusal: {bogus}");
        let missing = call(cx, &fx, "terminal_send", json!({"tab": "t404", "text": "hi"}));
        assert!(err_text(&missing).contains("unknown tab"), "refusal: {missing}");
    }

    #[gpui::test]
    fn screen_and_read_report_the_grid(cx: &mut gpui::TestAppContext) {
        let fx = fixture(cx, "s1");
        open_recording(
            cx,
            &fx,
            "user shell",
            TabOwner::User,
            b"visible line\r\nsecond\r\ntest % ".to_vec(),
            "screen-nonce",
        );
        let screen = result(&call(cx, &fx, "terminal_screen", json!({"tab": "t1"})));
        assert!(
            screen.get("lines").and_then(Value::as_str).expect("lines").contains("visible line"),
            "screen: {screen}"
        );
        assert_eq!(screen.get("rows"), Some(&json!(32)));
        assert_eq!(screen.get("cols"), Some(&json!(100)));
        assert_eq!(screen.get("alt_screen"), Some(&Value::Bool(false)));
        assert!(screen.get("cursor").and_then(Value::as_object).is_some(), "cursor: {screen}");
        let missing = call(cx, &fx, "terminal_screen", json!({"tab": "t404"}));
        assert!(err_text(&missing).contains("unknown tab"), "refusal: {missing}");
        let read = result(&call(cx, &fx, "terminal_read", json!({"tab": "t1"})));
        assert!(
            read.get("output").and_then(Value::as_str).expect("output").contains("visible line"),
            "read: {read}"
        );
        assert_eq!(read.get("running"), Some(&Value::Bool(false)));
        assert!(read.get("cursor").and_then(Value::as_i64).is_some(), "cursor: {read}");
        let bad_block = call(cx, &fx, "terminal_read", json!({"tab": "t1", "block": "zzz"}));
        assert!(err_text(&bad_block).contains("bad block id"), "refusal: {bad_block}");
        let foreign = call(cx, &fx, "terminal_read", json!({"tab": "t1", "block": "t2:0"}));
        assert!(err_text(&foreign).contains("not in tab"), "refusal: {foreign}");
    }

    #[gpui::test]
    fn terminal_read_dispatch_reads_and_leaves_the_agent_tab_open(cx: &mut gpui::TestAppContext) {
        let fx = fixture(cx, "read-agent-tab");
        open_recording(cx, &fx, "agent shell", TabOwner::Agent, b"kept open\r\ntest % ".to_vec(), "read-nonce");

        let reply = result(&call(cx, &fx, names::TERMINAL_READ, json!({"tab": "t1"})));
        assert!(reply["output"].as_str().is_some_and(|output| output.contains("kept open")), "{reply}");
        assert!(cx.read(|cx| fx.host.read(cx).get("t1").is_some()), "reading keeps the tab open");
    }

    #[gpui::test]
    fn terminal_output_reaches_the_socket_without_being_logged(cx: &mut gpui::TestAppContext) {
        const CHILD: &str = "BAAZ_TEST_TERMINAL_LOG_CHILD";
        const OUTPUT: &str = "terminal-output-test-marker";
        if std::env::var_os(CHILD).is_some() {
            let fx = fixture(cx, "terminal-log-test");
            let bytes = format!("{OUTPUT}\r\ntest % ").into_bytes();
            open_recording(cx, &fx, "agent shell", TabOwner::Agent, bytes, "terminal-log-nonce");
            let reply = result(&call(cx, &fx, names::TERMINAL_READ, json!({"tab": "t1"})));
            assert!(reply["output"].as_str().is_some_and(|text| text.contains(OUTPUT)), "{reply}");
            let reply = result(&call(cx, &fx, names::TERMINAL_SCREEN, json!({"tab": "t1"})));
            assert!(reply["lines"].as_str().is_some_and(|text| text.contains(OUTPUT)), "{reply}");
            return;
        }

        // Capture both streams, including direct writes that bypass libtest's capture.
        let module = module_path!().split_once("::").expect("test module path").1;
        let child = std::process::Command::new(std::env::current_exe().expect("test binary"))
            .args(["--exact", &format!("{module}::terminal_output_reaches_the_socket_without_being_logged"), "--nocapture"])
            .env(CHILD, "1")
            .output()
            .expect("run the socket scenario in a test subprocess");
        let stdout = String::from_utf8_lossy(&child.stdout);
        let stderr = String::from_utf8_lossy(&child.stderr);
        assert!(child.status.success() && stdout.contains("1 passed"), "{stdout}\n{stderr}");
        assert!(!stdout.contains(OUTPUT) && !stderr.contains(OUTPUT), "terminal bytes reached a log: {stdout}\n{stderr}");
    }

    #[gpui::test]
    fn output_is_head_and_tail_capped(cx: &mut gpui::TestAppContext) {
        let fx = fixture(cx, "s1");
        // Trailing newline so the `D` close lands on a fresh line, outside
        // the output range.
        let big = format!("{}{}\r\n", "Q".repeat(20_000), "Z".repeat(20_000));
        open_responding(cx, &fx, "agent", TabOwner::Agent, RespondBackend::new("cap-nonce", 0, big.into_bytes()));
        let out = result(
            &call(cx, &fx, "terminal_run", json!({"command": "firehose", "tab": "t1", "wait": "exit"})),
        );
        let output = out.get("output").and_then(Value::as_str).expect("output text");
        assert_eq!(output.len(), RUN_OUTPUT_CAP, "runs cap at 4 KB");
        // The grid wraps long lines, so wrap newlines fall out of the
        // comparison; what remains must be one Q run then one Z run, both
        // substantial — head+tail, not head-only.
        assert_head_tail(output, 1500, "runs cap head+tail");
        assert!(out.get("truncated_bytes").and_then(Value::as_u64).expect("count") > 0, "count: {out}");
        let read = result(
            &call(cx, &fx, "terminal_read", json!({"tab": "t1", "block": "t1:0", "max_bytes": 1_000_000})),
        );
        let output = read.get("output").and_then(Value::as_str).expect("output text");
        assert_eq!(output.len(), READ_MAX, "reads clamp at 32 KB");
        assert_head_tail(output, 12_000, "reads clamp head+tail");
        let small = result(
            &call(cx, &fx, "terminal_read", json!({"tab": "t1", "block": "t1:0", "max_bytes": 8})),
        );
        let output = small.get("output").and_then(Value::as_str).expect("output text");
        assert!(output.len() <= 8, "small caps hold: {small}");
        assert!(small.get("truncated_bytes").and_then(Value::as_u64).expect("count") > 0, "count: {small}");
    }

    #[gpui::test]
    fn malformed_requests_error_and_unknown_tools_name_themselves(cx: &mut gpui::TestAppContext) {
        let fx = fixture(cx, "s1");
        let mut stream = UnixStream::connect(fx.service.socket_path()).expect("socket answers");
        stream.set_read_timeout(Some(Duration::from_secs(5))).expect("read timeout");
        stream.write_all(br#"{"id": 501}"#).expect("malformed writes");
        stream.write_all(b"\n").expect("malformed ends");
        stream.flush().expect("malformed flushes");
        let mut reader = BufReader::new(stream.try_clone().expect("socket clones"));
        let mut line = String::new();
        reader.read_line(&mut line).expect("malformed answered");
        let reply: Value = serde_json::from_str(&line).expect("reply parses");
        assert_eq!(reply.get("id"), Some(&json!(501)));
        assert_eq!(reply.get("ok"), Some(&Value::Bool(false)));
        drop(reader);
        drop(stream);
        // The server outlives a bad line: the next connection works.
        assert_eq!(result(&call(cx, &fx, "terminal_list", json!({}))), json!({"tabs": []}));
        let unknown = call(cx, &fx, "frobnicate", json!({}));
        let message = err_text(&unknown);
        assert!(message.contains("unknown tool") && message.contains("terminal_run"), "names: {message}");
    }

    /// Wrap newlines out, then one Q run into one Z run, both at least
    /// `each` long: the shape a head+tail cap leaves behind.
    fn assert_head_tail(output: &str, each: usize, what: &str) {
        let flat: String = output.chars().filter(|c| *c != '\n' && *c != '\r').collect();
        let tail = flat.trim_start_matches('Q');
        let head_len = flat.len() - tail.len();
        assert!(head_len >= each && tail.len() >= each, "{what}: {head_len} Q then {} Z", tail.len());
        assert!(tail.chars().all(|c| c == 'Z'), "{what}: the tail is all Z");
    }

    #[test]
    fn cap_bytes_keeps_head_and_tail() {
        let (out, trunc) = cap_bytes("abc", 4096);
        assert_eq!((out.as_str(), trunc), ("abc", 0));
        let text = format!("{}{}", "H".repeat(5000), "T".repeat(5000));
        let (out, trunc) = cap_bytes(&text, 4096);
        assert_eq!(out.len(), 4096);
        assert_eq!(trunc, 10_000 - 4096);
        assert!(out.starts_with("HHH") && out.ends_with("TTT"));
        // A cut landing mid-emoji retreats to the char boundary, and the
        // retreated byte counts as truncated too.
        let text = format!("{}◉{}", "a".repeat(2047), "b".repeat(3000));
        let (out, trunc) = cap_bytes(&text, 4096);
        assert_eq!(out.len(), 4095, "the split head byte falls out");
        assert_eq!(trunc, text.len() - out.len());
        assert!(out.starts_with("aaa") && out.ends_with("bbb"));
    }

    #[test]
    fn strip_ansi_drops_escapes_and_keeps_text() {
        assert_eq!(strip_ansi("\x1b[31mred\x1b[0m plain"), "red plain");
        assert_eq!(strip_ansi("\x1b]8;;https://example.com\x07link"), "link");
        assert_eq!(strip_ansi("a\x1bbc"), "ac");
        assert_eq!(strip_ansi("plain"), "plain");
    }

    #[test]
    fn socket_path_for_names_the_run_socket() {
        assert_eq!(
            socket_path_for(Path::new("/sup"), 42),
            PathBuf::from("/sup/run/terminal-42.sock")
        );
    }

    #[test]
    fn the_contract_lists_eight_tools() {
        assert_eq!(
            TOOL_NAMES,
            [
                "terminal_list",
                "terminal_open",
                "terminal_run",
                "terminal_read",
                "terminal_screen",
                "terminal_send",
                "terminal_close",
                "terminal_stop"
            ]
        );
        assert_eq!((RUN_DEFAULT_TIMEOUT_MS, RUN_MAX_TIMEOUT_MS), (30_000, 600_000));
        assert_eq!((READ_DEFAULT_MAX, READ_MAX), (4_096, 32_768));
        assert_eq!(RUN_OUTPUT_CAP, 4_096);
    }

    #[test]
    fn send_keys_cover_the_contract_set() {
        for key in [
            "enter", "tab", "esc", "up", "down", "left", "right", "backspace", "ctrl-c", "ctrl-d",
            "ctrl-z", "ctrl-l",
        ] {
            assert!(key_bytes_for(key).is_ok(), "{key} has bytes");
        }
        assert!(key_bytes_for("bogus").is_err());
    }

    /// A real Harness with its own isolated socket: the test args carry a
    /// unique short dir and the Harness serves it under a unique fake pid,
    /// so this Harness always owns its socket — no ownership loop, no wait
    /// on a parallel Harness test holding one pid-wide name.
    fn harness_with_socket(
        vc: &mut gpui::VisualTestContext,
        dir: &Path,
    ) -> gpui::Entity<crate::app::Harness> {
        let harness = vc.update(|window, cx| {
            cx.new(|cx| {
                crate::app::Harness::new(
                    crate::Args::test(dir),
                    crate::runtime::CaptureToken::default(),
                    window,
                    cx,
                )
            })
        });
        let owned = vc.update(|_, cx| harness.read(cx).terminal_service.owned);
        assert!(owned, "the isolated Harness owns its terminal socket");
        harness
    }

    /// A window's Harness, once nothing else holds it, is freed — the
    /// service's hooks hold it weakly, so they keep no cycle through the
    /// service it owns — and the service's drop removes the socket file.
    #[gpui::test]
    fn a_released_harness_is_freed_and_its_socket_goes(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let tmp = TmpDir::new();
        let vc = cx.add_empty_window();
        let harness = harness_with_socket(vc, &tmp.path);
        let socket = vc.update(|_, cx| harness.read(cx).terminal_service.socket_path().to_path_buf());
        assert!(socket.exists(), "the Harness bound its socket");
        let weak = harness.downgrade();
        drop(harness);
        vc.run_until_parked();
        assert!(weak.upgrade().is_none(), "the Harness entity is freed");
        assert!(!socket.exists(), "its socket file is removed");
    }

    /// The quit path: a quit exits without dropping the window, so the quit
    /// hook shuts the service down, which removes the socket; a second
    /// shut-down and the later drop remove nothing else.
    #[gpui::test]
    fn shutting_down_at_quit_removes_the_socket(cx: &mut gpui::TestAppContext) {
        let fx = fixture(cx, "quit-1");
        let socket = fx.service.socket_path().to_path_buf();
        assert!(UnixStream::connect(&socket).is_ok(), "the service answers");
        fx.service.shut_down();
        assert!(!socket.exists(), "quit removes the socket");
        std::fs::write(&socket, b"another process's file").expect("a file at the name");
        fx.service.shut_down();
        drop(fx.service);
        assert!(socket.exists(), "a second shut-down and the drop leave the name alone");
    }

    /// `terminal_run` through the real Harness wiring: the Harness `new`
    /// builds, its own activity hook installed, the request over its real
    /// socket, and the drain inside a Harness update — exactly the pump
    /// task's shape. Before the hook deferred, this died re-entering the
    /// Harness (`cannot update baaz::app::Harness while it is already being
    /// updated`); the service tests never saw it because their hosts were
    /// standalone and their hooks never touched an entity.
    #[gpui::test]
    fn run_through_the_harness_pump_never_reenters(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let tmp = TmpDir::new();
        let root = tmp.path.clone();
        let vc = cx.add_empty_window();
        let harness = harness_with_socket(vc, &root);
        vc.update(|_, cx| {
            harness.update(cx, |harness, cx| {
                harness.register_terminal_session("t1c", root.clone(), "muse", cx);
                // No session is open behind it to be asked (12.1).
                harness.terminal_service.set_ask_hook(|_, ask| (ask.reply)(Ok(())));
            });
        });
        let host = vc.update(|_, cx| harness.read(cx).terminal_host(cx));
        let tab = vc.update(|_, cx| {
            host.update(cx, |host, cx| {
                host.open_fake(&root, "agent".into(), TabOwner::Agent, Some("t1c".into()), Vec::new(), "t1c-nonce", cx)
            })
        });
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let request = serde_json::to_string(&json!({
            "id": id, "session": "t1c", "token": provider::bridge_token::token_for("t1c"), "tool": "terminal_run",
            "params": {"command": "echo hi-from-harness", "tab": tab, "wait": "none"},
        }))
        .expect("request serializes");
        let socket = vc.update(|_, cx| harness.read(cx).terminal_service.socket_path().to_owned());
        let mut stream = UnixStream::connect(&socket).expect("socket answers");
        stream.set_read_timeout(Some(Duration::from_millis(300))).expect("read timeout");
        stream.write_all(request.as_bytes()).expect("request writes");
        stream.write_all(b"\n").expect("request ends");
        stream.flush().expect("request flushes");
        let mut reader = BufReader::new(stream);
        let mut reply = None;
        for _ in 0..400 {
            // The pump task's exact shape: the service drains inside a
            // Harness update, so a hook that touches the Harness re-enters.
            vc.update(|_, cx| {
                harness.update(cx, |harness, cx| harness.drain_agent_tools(cx));
            });
            reply = try_recv(&mut reader, id);
            if reply.is_some() {
                break;
            }
        }
        let out = result(&reply.expect("terminal_run answered through the Harness pump"));
        assert_eq!(out.get("tab"), Some(&json!(tab)), "the run landed: {out}");
        assert_eq!(out.get("status"), Some(&json!("running")));
        vc.update(|_, cx| {
            assert!(
                crate::layout::Layout::get(cx).terminal_open,
                "the run opens the dock for the person to watch"
            );
        });
    }

    /// A support dir whose computed socket path runs past the kernel's
    /// `sun_path` limit still serves: the service reroutes at a short
    /// private path, owns it, and answers a client there.
    #[gpui::test]
    fn overlong_support_dir_serves_a_short_owned_socket(cx: &mut gpui::TestAppContext) {
        let base = PathBuf::from(format!("/tmp/bt-long-{}", std::process::id()));
        let long = base.join("d".repeat(160));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&long).expect("long dir");
        let pid = NEXT_PID.fetch_add(1, Ordering::Relaxed);
        let primary = socket_path_for(&long, pid);
        assert!(
            socket_path_len(&primary) > 104,
            "the primary path must really be over the limit, or this proves nothing"
        );
        let host = cx.new(|_| TerminalHost::new());
        let service = TerminalService::start_at(host, &long, pid);
        assert!(service.owned, "the rerouted socket binds");
        let bound = service.socket_path().to_path_buf();
        assert_ne!(bound, primary, "the bound path is the fallback, not the primary");
        assert!(
            socket_path_len(&bound) <= 103,
            "the fallback fits the bind: {}",
            bound.display()
        );
        let name = bound.file_name().and_then(|name| name.to_str()).unwrap_or("");
        assert!(
            name.starts_with("t-") && name.ends_with(".sock"),
            "the fallback is the short private name: {name}"
        );
        assert!(UnixStream::connect(&bound).is_ok(), "a client reaches the fallback socket");
        drop(service);
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Two Harnesses built in one test both own distinct sockets: the
    /// per-Harness isolation holds, so parallel Harness tests never race
    /// for one pid-wide name.
    #[gpui::test]
    fn two_harnesses_in_one_test_both_own_distinct_sockets(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let tmp_a = TmpDir::new();
        let tmp_b = TmpDir::new();
        let vc = cx.add_empty_window();
        let first = harness_with_socket(vc, &tmp_a.path);
        let second = harness_with_socket(vc, &tmp_b.path);
        let (path_a, path_b) = vc.update(|_, cx| {
            (
                first.read(cx).terminal_service.socket_path().to_path_buf(),
                second.read(cx).terminal_service.socket_path().to_path_buf(),
            )
        });
        assert_ne!(path_a, path_b, "each Harness serves its own socket");
        for path in [&path_a, &path_b] {
            assert!(UnixStream::connect(path).is_ok(), "both sockets answer: {}", path.display());
        }
    }

    /// The Claude Code and Codex relays point at the socket the service
    /// actually bound — not a recomputed support-dir path.
    #[gpui::test]
    fn relay_sockets_equal_the_bound_service_socket(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let tmp = TmpDir::new();
        let vc = cx.add_empty_window();
        let harness = harness_with_socket(vc, &tmp.path);
        let socket = vc.update(|_, cx| harness.read(cx).terminal_service.socket_path().to_path_buf());
        let stale = socket_path_for(&crate::store::support_dir(), std::process::id());
        assert_ne!(
            socket, stale,
            "the isolated Harness does not serve the recomputed production name"
        );
        assert_eq!(
            crate::providers::terminal_relay(&socket).socket,
            socket,
            "every lane's relay (each adapter's, through its spawn) points at the bound socket"
        );
    }

    /// One browser request over a real socket, draining until the reply
    /// arrives. Evaluations ride the webview's own poll timer (50 ms)
    /// before the service can collect them, and the test executor is
    /// deterministic — wall-clock never fires its timers — so each pass
    /// advances the virtual clock past one poll, then parks: the app's
    /// 15 ms pump, at test speed. A breath of real time per pass lets
    /// `Instant` deadlines expire for the timeout path.
    fn bcall(
        cx: &mut gpui::TestAppContext,
        fx: &Fixture,
        session: &str,
        tool: &str,
        params: Value,
    ) -> Value {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let request = serde_json::to_string(&json!({
            "id": id,
            "session": session,
            "token": provider::bridge_token::token_for(session),
            "tool": tool,
            "params": params,
        }))
        .expect("request serializes");
        let mut stream = UnixStream::connect(fx.service.socket_path()).expect("socket answers");
        stream.set_read_timeout(Some(Duration::from_millis(10))).expect("read timeout");
        stream.write_all(request.as_bytes()).expect("request writes");
        stream.write_all(b"\n").expect("request ends");
        stream.flush().expect("request flushes");
        let mut reader = BufReader::new(stream);
        for _ in 0..300 {
            cx.update(|cx| fx.service.drain(cx, &unjudged));
            cx.dispatcher.advance_clock(Duration::from_millis(60));
            cx.run_until_parked();
            if let Some(reply) = try_recv(&mut reader, id) {
                return reply;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("{tool}: no reply after draining");
    }

    /// A fixture with the scripted page registered as `session`'s webview.
    fn browser_fixture(
        cx: &mut gpui::TestAppContext,
        session: &str,
    ) -> (Fixture, Entity<WebviewState>) {
        let fx = fixture(cx, session);
        let state = cx.new(|cx| WebviewState::new(Box::new(FakeWebBackend::new()), cx));
        fx.service.register_browser(session, state.clone());
        (fx, state)
    }

    /// Only page URLs reach a webview: `javascript:`, `data:` and unknown
    /// schemes are refused before any navigation.
    #[test]
    fn only_page_urls_reach_the_webview() {
        assert!(browser_url_allowed("https://example.com/x?q=1"));
        assert!(browser_url_allowed("http://localhost:3000/pricing"));
        assert!(browser_url_allowed("HTTP://UPPERCASE-SCHEME.EXAMPLE/"));
        assert!(browser_url_allowed("file:///tmp/page.html"));
        assert!(browser_url_allowed("about:blank"));
        for bad in [
            "javascript:alert(1)",
            "JaVaScRiPt:alert(1)",
            "data:text/html,<h1>hi</h1>",
            "about:config",
            "chrome://settings",
            "ftp://files.example/x",
            "https",
            "",
        ] {
            assert!(!browser_url_allowed(bad), "refused: {bad}");
        }
    }

    /// `unregister_browser` forgets the session's page, so a closed tab
    /// stays dead through the agent tools. Idempotent: unknown sessions
    /// remove nothing, and other sessions keep their pages.
    #[gpui::test]
    fn unregister_browser_forgets_only_that_session(cx: &mut gpui::TestAppContext) {
        let (fx, state) = browser_fixture(cx, "sb-unreg");
        let other = cx.new(|cx| WebviewState::new(Box::new(FakeWebBackend::new()), cx));
        fx.service.register_browser("sb-unreg-other", other.clone());
        assert_eq!(fx.service.test_browser_state("sb-unreg"), Some(state.clone()));
        fx.service.unregister_browser("sb-unreg");
        assert!(fx.service.test_browser_state("sb-unreg").is_none());
        assert_eq!(
            fx.service.test_browser_state("sb-unreg-other"),
            Some(other.clone()),
            "other sessions keep their pages"
        );
        fx.service.unregister_browser("sb-unreg");
        fx.service.unregister_browser("sb-never-registered");
    }

    /// A page that answers every DevTools call an agent makes on a checkout page.
    fn scripted_page(url: &str) -> FakeWebBackend {
        let mut page = FakeWebBackend::new();
        for domain in ["Page", "Runtime", "Network", "Log", "DOM", "Accessibility"] {
            page.answer_call(&format!("{domain}.enable"), "{}");
        }
        page.answer_call("Page.navigate", "{}");
        page.answer_call("Page.getFrameTree", r#"{"frameTree":{"frame":{"id":"main"}}}"#);
        page.answer_call(
            "Accessibility.getFullAXTree",
            r#"{"nodes":[
                {"nodeId":"1","role":{"value":"RootWebArea"},"name":{"value":""},"childIds":["2"],"backendDOMNodeId":1},
                {"nodeId":"2","parentId":"1","role":{"value":"button"},"name":{"value":"Pay €97"},"childIds":[],"backendDOMNodeId":2}
            ]}"#,
        );
        page.answer_call("DOM.resolveNode", r#"{"object":{"objectId":"pay"}}"#);
        page.answer_call("Runtime.callFunctionOn", r#"{"result":{"value":{"name":"Pay €97"}}}"#);
        page.answer_call(
            "Runtime.evaluate",
            &json!({"result": {"value": {"url": url, "title": "T"}}}).to_string(),
        );
        page
    }

    fn scripted_fixture(cx: &mut gpui::TestAppContext, session: &str, url: &str) -> (Fixture, Entity<WebviewState>) {
        let (fx, _) = browser_fixture(cx, session);
        let page = scripted_page(url);
        let state = cx.new(|cx| WebviewState::new(Box::new(page), cx));
        fx.service.register_browser(session, state.clone());
        (fx, state)
    }

    /// The pane opens for the session and the answer comes from the page itself.
    #[gpui::test]
    fn browser_navigate_answers_the_pages_own_url_and_opens_the_pane(cx: &mut gpui::TestAppContext) {
        let (fx, _) = scripted_fixture(cx, "sb-open", "https://example.com/");
        let seen = Arc::new(Mutex::new(Vec::new()));
        {
            let seen = seen.clone();
            fx.service.set_browser_open_hook(move |_, session: String| {
                seen.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(session);
            });
        }
        let out = result(&bcall(cx, &fx, "sb-open", "browser_navigate", json!({"url": "https://example.com"})));
        assert_eq!(out["url"], "https://example.com/");
        assert_eq!(&*seen.lock().unwrap_or_else(std::sync::PoisonError::into_inner), &["sb-open".to_owned()]);
    }

    /// `javascript:` and friends never reach the page.
    #[gpui::test]
    fn browser_navigate_refuses_non_page_schemes(cx: &mut gpui::TestAppContext) {
        let (fx, _) = scripted_fixture(cx, "sb-scheme", "about:blank");
        for url in ["javascript:alert(1)", "data:text/html,hi", ""] {
            let message = err_text(&bcall(cx, &fx, "sb-scheme", "browser_navigate", json!({"url": url})));
            assert!(message.contains("browser_navigate"), "{url}: {message}");
        }
    }

    /// Tools need a page, and say how to get one.
    #[gpui::test]
    fn a_tool_with_no_page_says_navigate_first(cx: &mut gpui::TestAppContext) {
        let (fx, _) = browser_fixture(cx, "sb-none");
        fx.service.unregister_browser("sb-none");
        let message = err_text(&bcall(cx, &fx, "sb-none", "browser_snapshot", json!({})));
        assert!(message.contains("browser_navigate"), "{message}");
    }

    /// A navigation with no page yet waits for one, then gives up by name.
    #[gpui::test]
    fn a_navigation_that_never_gets_a_page_times_out(cx: &mut gpui::TestAppContext) {
        let (fx, _) = browser_fixture(cx, "sb-wait");
        fx.service.unregister_browser("sb-wait");
        fx.service.set_browser_timeout(Duration::from_millis(30));
        let message = err_text(&bcall(cx, &fx, "sb-wait", "browser_navigate", json!({"url": "https://example.com"})));
        assert_eq!(message, BROWSER_NO_ANSWER);
    }

    /// A snapshot walks the page's tree and mints the refs an action will name.
    #[gpui::test]
    fn the_real_snapshot_runs_through_a_page_and_mints_refs(cx: &mut gpui::TestAppContext) {
        let (fx, _) = scripted_fixture(cx, "sb-snap", "http://localhost:5173/");
        let out = result(&bcall(cx, &fx, "sb-snap", "browser_snapshot", json!({})));
        assert!(out["snapshot"].as_str().unwrap().contains("button \"Pay €97\" [ref=e1]"), "{out}");
    }

    /// One session's page is never reached through another: its own current page
    /// answers, and naming the other's tab is refused.
    #[gpui::test]
    fn browser_sessions_cannot_touch_each_others_pages(cx: &mut gpui::TestAppContext) {
        let (fx, state_a) = scripted_fixture(cx, "sb-a", "https://a.example/");
        fx.service.register_session("sb-b", fx.root.clone());
        let state_b = cx.new(|cx| WebviewState::new(Box::new(scripted_page("https://b.example/")), cx));
        fx.service.register_browser("sb-b", state_b.clone());
        fx.service.register_tab_page("sb-a", 1, state_a);
        fx.service.register_tab_page("sb-b", 2, state_b);
        assert_eq!(result(&bcall(cx, &fx, "sb-a", "browser_read", json!({})))["url"], "https://a.example/");
        assert_eq!(result(&bcall(cx, &fx, "sb-b", "browser_read", json!({})))["url"], "https://b.example/");
        assert_eq!(result(&bcall(cx, &fx, "sb-a", "browser_read", json!({"tab": 1})))["url"], "https://a.example/");
        let refused = err_text(&bcall(cx, &fx, "sb-a", "browser_read", json!({"tab": 2})));
        assert!(refused.contains("no tab 2"), "{refused}");
    }

    /// A browser chat reaches the person's tab only through a grant (R3: the
    /// line's "This page"): read-only grants read and refuse acting, a full
    /// grant acts, and revoking takes it back.
    #[gpui::test]
    fn a_granted_person_tab_is_reachable_and_read_only_refuses_acting(cx: &mut gpui::TestAppContext) {
        let (fx, person) = scripted_fixture(cx, "person-key", "https://shop.example/returns");
        fx.service.register_tab_page("person-key", 7, person.clone());
        fx.service.register_session("chat", fx.root.clone());
        let refused = err_text(&bcall(cx, &fx, "chat", "browser_read", json!({"tab": 7})));
        assert!(refused.contains("no tab 7"), "{refused}");
        fx.service.grant_tab("chat", 7, person.clone(), true);
        assert_eq!(result(&bcall(cx, &fx, "chat", "browser_read", json!({"tab": 7})))["url"], "https://shop.example/returns");
        let acting = err_text(&bcall(cx, &fx, "chat", "browser_act", json!({"tab": 7, "action": "click", "ref": "e1"})));
        assert!(acting.contains("read-only"), "{acting}");
        fx.service.revoke_grants("chat");
        let gone = err_text(&bcall(cx, &fx, "chat", "browser_read", json!({"tab": 7})));
        assert!(gone.contains("no tab 7"), "{gone}");
    }

    /// docs/90 2.8 (F-054): a worker with no page of its own reads its
    /// lead's current page and tabs; acting there is refused; once it has
    /// its own page it reads that; another session's page stays out of
    /// reach, and a worker let go reads nothing.
    #[gpui::test]
    fn a_worker_reads_its_leads_page_and_never_acts_on_it(cx: &mut gpui::TestAppContext) {
        let (fx, lead_page) = scripted_fixture(cx, "lead", "http://localhost:5173/");
        fx.service.register_tab_page("lead", 4, lead_page.clone());
        fx.service.register_session("worker", fx.root.clone());
        fx.service.register_session("stranger", fx.root.clone());
        let before = err_text(&bcall(cx, &fx, "worker", "browser_read", json!({})));
        assert!(before.contains("no browser for this session yet"), "not a worker yet: {before}");
        fx.service.set_worker_lead("worker", Some("lead"));
        assert_eq!(result(&bcall(cx, &fx, "worker", "browser_read", json!({})))["url"], "http://localhost:5173/");
        assert_eq!(result(&bcall(cx, &fx, "worker", "browser_read", json!({"tab": 4})))["url"], "http://localhost:5173/");
        for (tool, params) in [("browser_act", json!({"action": "click", "ref": "e1"})), ("browser_act", json!({"tab": 4, "action": "click", "ref": "e1"})), ("browser_run", json!({"script": "1"}))] {
            let refused = err_text(&bcall(cx, &fx, "worker", tool, params.clone()));
            assert!(refused.contains("your lead's") && refused.contains("do not act"), "{tool} {params}: {refused}");
        }
        let stranger = err_text(&bcall(cx, &fx, "stranger", "browser_read", json!({})));
        assert!(stranger.contains("no browser for this session yet"), "only its own lead's: {stranger}");
        // F-392: the page it opens is its own, never its lead's.
        let refused = err_text(&bcall(cx, &fx, "worker", "browser_navigate", json!({"tab": 4, "url": "https://own.example/"})));
        assert!(refused.contains("your lead's"), "{refused}");
        let own = cx.new(|cx| WebviewState::new(Box::new(scripted_page("https://own.example/")), cx));
        let asked = Arc::new(AtomicBool::new(false));
        {
            let asked = asked.clone();
            fx.service.set_browser_open_hook(move |_, _: String| asked.store(true, Ordering::Relaxed));
        }
        let _opening = bsend(&fx, "worker", "browser_navigate", json!({"url": "https://own.example/"}));
        for _ in 0..200 {
            cx.update(|cx| fx.service.drain(cx, &unjudged));
            if asked.load(Ordering::Relaxed) {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        for _ in 0..5 {
            cx.update(|cx| fx.service.drain(cx, &unjudged));
        }
        assert!(fx.service.jobs.borrow().iter().any(|job| job.opens && job.view.is_none()), "it waits for a page of its own");
        fx.service.register_browser("worker", own.clone());
        cx.update(|cx| fx.service.drain(cx, &unjudged));
        assert!(
            !fx.service.jobs.borrow().iter().any(|job| job.view.as_ref() == Some(&lead_page)),
            "and never runs on its lead's"
        );
        assert!(fx.service.jobs.borrow().iter().all(|job| job.view.as_ref() == Some(&own)), "but on that one");
        assert_eq!(result(&bcall(cx, &fx, "worker", "browser_read", json!({})))["url"], "https://own.example/", "its own page wins");
        fx.service.unregister_browser("worker");
        fx.service.set_worker_lead("worker", None);
        let gone = err_text(&bcall(cx, &fx, "worker", "browser_read", json!({})));
        assert!(gone.contains("no browser for this session yet"), "{gone}");
    }

    /// The alias a Codex lane keeps calling with reaches the lane's page.
    #[gpui::test]
    fn browser_calls_through_a_codex_request_id_alias(cx: &mut gpui::TestAppContext) {
        let (fx, _) = scripted_fixture(cx, "thread-id", "https://t.example/");
        fx.service.register_session("request-id", fx.root.clone());
        cx.update(|cx| fx.service.alias_session("request-id", "thread-id", cx));
        assert_eq!(result(&bcall(cx, &fx, "request-id", "browser_read", json!({})))["url"], "https://t.example/");
    }

    /// Sends a tool call without waiting for its reply.
    fn bsend(fx: &Fixture, session: &str, tool: &str, params: Value) -> (BufReader<UnixStream>, u64) {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let request = json!({"id": id, "session": session, "token": provider::bridge_token::token_for(session), "tool": tool, "params": params}).to_string();
        let mut stream = UnixStream::connect(fx.service.socket_path()).expect("socket answers");
        stream.set_read_timeout(Some(Duration::from_millis(5))).expect("read timeout");
        stream.write_all(request.as_bytes()).expect("request writes");
        stream.write_all(b"\n").expect("request ends");
        stream.flush().expect("request flushes");
        (BufReader::new(stream), id)
    }

    /// Drains until the reply to `id` lands.
    fn breceive(cx: &mut gpui::TestAppContext, fx: &Fixture, reader: &mut BufReader<UnixStream>, id: u64) -> Value {
        for _ in 0..2000 {
            cx.update(|cx| fx.service.drain(cx, &unjudged));
            if let Some(reply) = try_recv(reader, id) {
                return reply;
            }
        }
        panic!("no reply after draining");
    }

    /// Drains until `check` passes.
    fn drain_until(cx: &mut gpui::TestAppContext, fx: &Fixture, mut check: impl FnMut() -> bool) {
        // The call arrives on the service's real socket thread: wait by the
        // clock. A fixed count of passes could all run before that thread
        // was scheduled, and failed by chance.
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while std::time::Instant::now() < deadline {
            cx.update(|cx| fx.service.drain(cx, &unjudged));
            if check() {
                return;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        panic!("the condition never came true");
    }

    /// "Pay" stops: the tool waits for the person, the line can see it, and when they
    /// say no the tool answers `stopped` without having pressed anything.
    #[gpui::test]
    fn pay_waits_for_the_person_and_no_means_nothing_was_done(cx: &mut gpui::TestAppContext) {
        let (fx, _) = scripted_fixture(cx, "sb-pay", "https://shop.example/");
        let _ = result(&bcall(cx, &fx, "sb-pay", "browser_snapshot", json!({})));
        let (mut reader, id) = bsend(&fx, "sb-pay", "browser_act", json!({"action": "click", "ref": "e1"}));
        drain_until(cx, &fx, || fx.service.session_asking().is_some());
        let activity = fx.service.agent_activity("sb-pay").expect("the line has something to show");
        assert_eq!(activity.asking.expect("asking").kind, "Pay");
        for _ in 0..50 {
            cx.update(|cx| fx.service.drain(cx, &unjudged));
        }
        assert!(try_recv(&mut reader, id).is_none(), "the tool waits as long as the person takes");
        fx.service.answer_person("sb-pay", false);
        let reply = breceive(cx, &fx, &mut reader, id);
        assert_eq!(result(&reply)["stopped"], "needs_approval");
        assert_eq!(fx.service.session_asking(), None);
    }

    #[gpui::test]
    fn browser_ask_dispatch_hands_the_page_to_the_person(cx: &mut gpui::TestAppContext) {
        let (fx, _) = scripted_fixture(cx, "ask-person", "http://localhost/");
        let (mut reader, id) = bsend(&fx, "ask-person", names::BROWSER_ASK, json!({"kind": "login", "message": "Sign in"}));
        let mut early_reply = None;
        drain_until(cx, &fx, || {
            early_reply = try_recv(&mut reader, id);
            early_reply.is_some() || fx.service.session_asking().is_some()
        });
        assert!(early_reply.is_none(), "the ask waits for the person: {early_reply:?}");
        assert_eq!(fx.service.session_asking().as_deref(), Some("ask-person"));
        assert!(fx.service.end_asks_of("ask-person"));
        assert_eq!(result(&breceive(cx, &fx, &mut reader, id))["done"], false);
    }

    /// F-202: reading a page leaves the person's Annotate mode alone; asking
    /// them to sign in, or acting there, ends it, or every click is a pin.
    #[gpui::test]
    fn an_agent_that_needs_the_page_ends_annotate(cx: &mut gpui::TestAppContext) {
        let (fx, page) = scripted_fixture(cx, "sb-pins", "http://localhost/");
        page.update(cx, |page, _| page.set_annotate(true));
        let _ = result(&bcall(cx, &fx, "sb-pins", "browser_snapshot", json!({})));
        assert!(cx.read(|cx| page.read(cx).annotating()), "a read changes nothing");
        let _asking = bsend(&fx, "sb-pins", "browser_ask", json!({"kind": "login", "message": "Sign in"}));
        drain_until(cx, &fx, || fx.service.session_asking().is_some());
        assert!(!cx.read(|cx| page.read(cx).annotating()), "the person can click the page");
    }

    /// docs/90 6.11 (F-143): a `browser_ask` whose turn ended leaves the
    /// line — the hand-over bar does not outlive the turn — and its tool
    /// answers `done: false`; another session's ask is untouched.
    #[gpui::test]
    fn an_ask_ends_with_the_turn_that_asked(cx: &mut gpui::TestAppContext) {
        let (fx, _) = scripted_fixture(cx, "sb-ask", "https://github.com/login");
        let (mut reader, id) = bsend(&fx, "sb-ask", "browser_ask", json!({"kind": "login", "message": "Sign in to GitHub"}));
        drain_until(cx, &fx, || fx.service.session_asking().is_some());
        assert!(fx.service.agent_activity("sb-ask").and_then(|a| a.asking).is_some(), "the bar is up");
        assert!(!fx.service.end_asks_of("another-session"), "not that session's");
        assert!(fx.service.session_asking().is_some());
        assert!(fx.service.end_asks_of("sb-ask"));
        assert_eq!(fx.service.session_asking(), None, "the bar goes with the turn");
        let reply = breceive(cx, &fx, &mut reader, id);
        assert_eq!(result(&reply)["done"], false);
        assert!(!fx.service.end_asks_of("sb-ask"), "nothing left to end");
    }

    #[gpui::test]
    fn forgetting_a_session_cancels_its_held_page_job(cx: &mut gpui::TestAppContext) {
        let (fx, _) = scripted_fixture(cx, "held-at-archive", "http://localhost:5173/");
        fx.service.take_over("held-at-archive");
        let (mut reader, id) = bsend(&fx, "held-at-archive", "browser_snapshot", json!({}));
        drain_until(cx, &fx, || !fx.service.jobs.borrow().is_empty());
        assert_eq!(fx.service.jobs.borrow().len(), 1);
        fx.service.forget_sessions(&["held-at-archive".into()], false, &[]);
        assert!(fx.service.jobs.borrow().is_empty(), "the held job cannot resume");
        assert_eq!(breceive(cx, &fx, &mut reader, id)["ok"], false);
    }

    /// Taking over pauses the tool; handing back lets it finish.
    #[gpui::test]
    fn taking_over_holds_the_tool_until_handed_back(cx: &mut gpui::TestAppContext) {
        let (fx, _) = scripted_fixture(cx, "sb-hold", "http://localhost:5173/");
        fx.service.take_over("sb-hold");
        let (mut reader, id) = bsend(&fx, "sb-hold", "browser_snapshot", json!({}));
        for _ in 0..200 {
            cx.update(|cx| fx.service.drain(cx, &unjudged));
        }
        assert!(try_recv(&mut reader, id).is_none(), "held while the person drives");
        assert!(fx.service.agent_activity("sb-hold").expect("activity").held);
        fx.service.hand_back("sb-hold");
        assert!(result(&breceive(cx, &fx, &mut reader, id))["snapshot"].is_string());
    }

    // ── tasks (docs/82 6.5) ─────────────────────────────────────────────

    /// `session`'s tasks as rows, after one host poll.
    fn polled_rows(cx: &mut gpui::TestAppContext, fx: &Fixture, session: &str) -> Vec<super::super::tasks::TaskRow> {
        cx.update(|cx| fx.host.update(cx, |host, cx| host.poll_tasks(cx)));
        cx.read(|cx| fx.host.read(cx).tasks.rows(session, Instant::now()))
    }

    /// A `terminal_run` becomes the session's task: running while its block
    /// runs, then its exit code; the sidebar count follows.
    #[gpui::test]
    fn a_run_through_the_tools_is_a_task_with_its_command_and_exit(cx: &mut gpui::TestAppContext) {
        use super::super::tasks::TaskState;
        let fx = fixture(cx, "s1");
        open_responding(cx, &fx, "agent", TabOwner::Agent, RespondBackend::new("task-nonce", 3, b"boom\r\n".to_vec()));
        let out = result(&call(cx, &fx, "terminal_run", json!({"command": "pnpm lint", "tab": "t1", "wait": "exit"})));
        assert_eq!(out.get("exit_code"), Some(&json!(3)));
        let rows = polled_rows(cx, &fx, "s1");
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0].command, "pnpm lint");
        assert_eq!(rows[0].state, TaskState::Exited(3));
        assert_eq!(rows[0].state.label(), "exited 3");
        assert_eq!(rows[0].tab.as_deref(), Some("t1"), "a row opens its tab");
        assert!(cx.read(|cx| fx.host.read(cx).tasks.running_counts().is_empty()), "nothing runs now");
        assert!(polled_rows(cx, &fx, "someone-else").is_empty(), "tasks are the session's own");
    }

    /// A run still going counts toward the row's "N running".
    #[gpui::test]
    fn a_run_left_running_counts_for_its_session(cx: &mut gpui::TestAppContext) {
        use super::super::tasks::TaskState;
        let fx = fixture(cx, "s1");
        open_responding(
            cx,
            &fx,
            "agent",
            TabOwner::Agent,
            RespondBackend::trickling("count-nonce", b"listening\r\n".to_vec(), b".".to_vec()),
        );
        let out = result(&call(cx, &fx, "terminal_run", json!({"command": "pnpm dev", "tab": "t1", "wait": "none"})));
        assert_eq!(out.get("status"), Some(&json!("running")));
        let rows = polled_rows(cx, &fx, "s1");
        assert_eq!(rows[0].state, TaskState::Running);
        assert_eq!(cx.read(|cx| fx.host.read(cx).tasks.running_counts()), vec![("s1".to_owned(), 1)]);
        // F-380: a server left running keeps its agent mark and does not
        // keep the pump awake.
        cx.update(|cx| fx.service.drain(cx, &unjudged));
        assert_eq!(fx.service.pace(), None, "nothing is waiting");
        assert_eq!(cx.read(|cx| fx.host.read(cx).get("t1").expect("tab").session.read(cx).blocks()[0].author), BlockAuthor::Agent);
        // A scripted tab has no shell of its own: Stop refuses, says why,
        // and signals nothing.
        let id = rows[0].id;
        let refused = cx.update(|cx| fx.host.update(cx, |host, cx| host.stop_task(id, cx)));
        assert!(refused.is_err_and(|why| why.contains("no process group")), "nothing to signal");
        assert_eq!(polled_rows(cx, &fx, "s1")[0].state, TaskState::Running, "still running, not stopped");
    }

    /// A command line typed at the prompt of a tab the agent opened is a
    /// task; text without Enter, an answer to a running program, and the
    /// person's own tab are not.
    #[gpui::test]
    fn a_command_typed_into_an_idle_agent_tab_is_a_task_and_an_answer_is_not(cx: &mut gpui::TestAppContext) {
        let fx = fixture(cx, "s1");
        open_responding(cx, &fx, "agent", TabOwner::Agent, RespondBackend::new("send-nonce", 0, b"ok\r\n".to_vec()));
        result(&call(cx, &fx, "terminal_send", json!({"tab": "t1", "text": "npm run"})));
        assert!(polled_rows(cx, &fx, "s1").is_empty(), "no Enter: still being typed");
        result(&call(cx, &fx, "terminal_send", json!({"tab": "t1", "text": " dev", "keys": ["enter"]})));
        let rows = polled_rows(cx, &fx, "s1");
        assert_eq!(rows.iter().map(|row| row.command.as_str()).collect::<Vec<_>>(), vec![" dev".trim()], "the line sent with Enter");
        // A busy agent tab: what it is sent answers the running program.
        let busy = open_recording(cx, &fx, "busy", TabOwner::Agent, running_script("busy-nonce", "read name"), "busy-nonce");
        result(&call(cx, &fx, "terminal_send", json!({"tab": busy, "text": "ada", "keys": ["enter"]})));
        assert_eq!(polled_rows(cx, &fx, "s1").len(), 1, "an answer is not a task");
    }

    /// A backend that keeps every byte written to it in a log the test
    /// holds, and never answers: what reached the tab, and nothing else.
    struct LoggedBackend {
        log: Arc<std::sync::Mutex<Vec<u8>>>,
    }

    impl TerminalBackend for LoggedBackend {
        fn spawn(&mut self, _shell: &str, _cwd: &Path) -> std::io::Result<()> {
            Ok(())
        }

        fn write(&mut self, bytes: &[u8]) {
            self.log.lock().expect("log").extend_from_slice(bytes);
        }

        fn resize(&mut self, _cols: u16, _rows: u16) {}

        fn poll(&mut self) -> Vec<TermEvent> {
            Vec::new()
        }
    }

    /// docs/90 4.10 (F-120): a CLI plugin install or MCP add an agent sends
    /// through `terminal_run` or `terminal_send` — bare, chained, by path,
    /// under `sh -c` — is refused with the one refusal every provider gives,
    /// before a tab is opened or a byte typed; an allowed command still runs
    /// and allowed text is still typed.
    #[gpui::test]
    fn an_agents_install_command_is_refused_before_anything_is_typed(cx: &mut gpui::TestAppContext) {
        let fx = fixture(cx, "s1");
        let log = Arc::new(std::sync::Mutex::new(Vec::new()));
        let root = fx.root.clone();
        let origin = Some(fx.session.clone());
        let backend = LoggedBackend { log: log.clone() };
        let tab = cx.update(|cx| {
            fx.host.update(cx, |host, cx| {
                let session = TerminalSession::new(Box::new(backend), 100, 32).with_nonce("guard-nonce");
                host.open_session(&root, "agent".into(), TabOwner::Agent, origin, session, cx)
            })
        });
        let typed = || String::from_utf8_lossy(&log.lock().expect("log")).into_owned();
        let before = typed();
        for command in [
            "codex plugin add github@openai",
            "cd /tmp && codex plugin marketplace add a/b",
            "/opt/homebrew/bin/claude plugin install x@y",
            "true; claude mcp add-json s {}",
            "zsh -lc 'codex mcp add docs -- npx docs-mcp'",
        ] {
            for tab_arg in [tab.as_str(), "auto", "new"] {
                let refused = call(cx, &fx, "terminal_run", json!({"command": command, "tab": tab_arg, "wait": "none"}));
                assert_eq!(err_text(&refused), provider::shell_guard::OWNER_CONFIG_REFUSAL, "{command} in {tab_arg}: {refused}");
            }
            let refused = call(cx, &fx, "terminal_send", json!({"tab": tab, "text": command, "keys": ["enter"]}));
            assert_eq!(err_text(&refused), provider::shell_guard::OWNER_CONFIG_REFUSAL, "send {command}: {refused}");
            let refused = call(cx, &fx, "terminal_send", json!({"tab": tab, "text": format!("{command}\n")}));
            assert_eq!(err_text(&refused), provider::shell_guard::OWNER_CONFIG_REFUSAL, "send {command} with a newline: {refused}");
        }
        assert_eq!(typed(), before, "nothing was typed");
        let tabs = result(&call(cx, &fx, "terminal_list", json!({})));
        assert_eq!(tabs["tabs"].as_array().map(Vec::len), Some(1), "no tab opened for a refused run: {tabs}");
        assert!(polled_rows(cx, &fx, "s1").is_empty(), "a refused command is no task");
        // Reads and the person's business still pass.
        let ran = result(&call(cx, &fx, "terminal_run", json!({"command": "codex mcp list", "tab": tab, "wait": "none"})));
        assert_eq!(ran["status"], json!("running"), "{ran}");
        assert!(typed().contains("codex mcp list"), "an allowed command is typed: {:?}", typed());
        result(&call(cx, &fx, "terminal_send", json!({"tab": tab, "text": "echo claude plugin"})));
        assert!(typed().contains("echo claude plugin"), "allowed text is typed: {:?}", typed());
    }

    /// docs/90 12.1 (A-01): every command and every typed line waits for the
    /// harness, as the line the terminal would run; stopping, moving about
    /// and reading never do; a call the tool refuses asks nobody; and a line
    /// that changed while it waited is asked about again.
    #[gpui::test]
    fn every_command_waits_for_the_harness_and_reading_never_does(cx: &mut gpui::TestAppContext) {
        let fx = fixture_unasked(cx, "s1");
        let log = Arc::new(std::sync::Mutex::new(Vec::new()));
        let (root, origin, backend) = (fx.root.clone(), Some(fx.session.clone()), LoggedBackend { log: log.clone() });
        let (tab, persons) = cx.update(|cx| {
            fx.host.update(cx, |host, cx| {
                let quiet = LoggedBackend { log: Default::default() };
                (
                    host.open_session(&root, "agent".into(), TabOwner::Agent, origin, TerminalSession::new(Box::new(backend), 100, 32).with_nonce("ask-nonce"), cx),
                    host.open_session(&root, "mine".into(), TabOwner::User, None, TerminalSession::new(Box::new(quiet), 100, 32).with_nonce("own-nonce"), cx),
                )
            })
        });
        let typed = || String::from_utf8_lossy(&log.lock().expect("log")).into_owned();
        let asks: Arc<std::sync::Mutex<Vec<TerminalAsk>>> = Default::default();
        let held = asks.clone();
        fx.service.set_ask_hook(move |_, ask| held.lock().expect("asks").push(ask));
        let next = |cx: &mut gpui::TestAppContext| {
            drain_until(cx, &fx, || !asks.lock().expect("asks").is_empty());
            asks.lock().expect("asks").pop().expect("an ask")
        };
        for (tool, params, command) in [
            ("terminal_run", json!({"command": "ls -la", "tab": tab, "wait": "none"}), "ls -la"),
            ("terminal_send", json!({"tab": tab, "text": "rm -r bui"}), "rm -r bui"),
            ("terminal_send", json!({"tab": tab, "keys": ["enter"]}), "press enter"),
        ] {
            let (mut reader, id) = bsend(&fx, "s1", tool, params);
            let ask = next(cx);
            assert_eq!((ask.kind, ask.command.as_str(), ask.session.as_str()), (AskKind::Command, command, "s1"));
            assert_eq!(typed(), "", "nothing is typed while the person decides");
            (ask.reply)(Err("the person said no".into()));
            assert_eq!(err_text(&breceive(cx, &fx, &mut reader, id)), "the person said no");
        }
        assert_eq!(typed(), "");
        // Free: reading, and keys that stop or move about.
        for (tool, params) in [
            ("terminal_list", json!({})),
            ("terminal_read", json!({"tab": tab})),
            ("terminal_screen", json!({"tab": tab})),
            ("terminal_send", json!({"tab": tab, "keys": ["ctrl-c", "up"]})),
        ] {
            result(&call(cx, &fx, tool, params));
        }
        // Refused by the tool: nobody is asked.
        for (tool, params) in [
            ("terminal_run", json!({"command": "  "})),
            ("terminal_run", json!({"command": "claude plugin install x@y"})),
            ("terminal_send", json!({"tab": persons, "text": "ls", "keys": ["enter"]})),
            ("terminal_send", json!({"tab": "t999", "text": "ls"})),
        ] {
            err_text(&call(cx, &fx, tool, params));
        }
        assert!(asks.lock().expect("asks").is_empty());
        // Allowed for `make`, but by then `make` would run something else.
        let (mut first, first_id) = bsend(&fx, "s1", "terminal_send", json!({"tab": tab, "text": "make\n"}));
        let make = next(cx);
        assert_eq!(make.command, "make");
        let (mut second, second_id) = bsend(&fx, "s1", "terminal_send", json!({"tab": tab, "text": "rm x; "}));
        (next(cx).reply)(Ok(()));
        result(&breceive(cx, &fx, &mut second, second_id));
        (make.reply)(Ok(()));
        let again = next(cx);
        assert_eq!(again.command, "rm x; make", "asked again, about the line as it is now");
        (again.reply)(Ok(()));
        result(&breceive(cx, &fx, &mut first, first_id));
        assert!(typed().contains("make"));
        // Closing is free.
        result(&call(cx, &fx, "terminal_close", json!({"tab": tab})));
        assert!(asks.lock().expect("asks").is_empty());
    }

    /// What is asked about several lines at once is the worst of them,
    /// wherever it stands.
    #[test]
    fn the_worst_line_of_a_paste_is_the_one_asked_about() {
        use provider::shell_guard::Push;
        let asks = |lines: &[&str]| {
            let typed = Typed { lines: lines.iter().map(|line| (*line).to_owned()).collect(), enters: true, keys: String::new(), types: true };
            typed.asks(&HashMap::new())
        };
        for lines in [["git push origin main", "git push --force"], ["git push --force", "git push origin main"]] {
            assert_eq!(asks(&lines), Some((AskKind::Push(Push::Force), "git push --force".to_owned())));
        }
        assert_eq!(asks(&["ls", "git push", "make"]), Some((AskKind::Push(Push::Plain), "git push".to_owned())));
        assert_eq!(asks(&["ls", "make"]), Some((AskKind::Command, "ls".to_owned())));
    }

    /// docs/90 11.8 (F-125): a push through the terminal tools waits for the
    /// harness before anything is typed — run whole, or typed in pieces —
    /// and is typed on a yes, refused on a no. (F-120 addendum) An install
    /// split across calls is refused at the piece that completes it, and a
    /// recalled line's Enter comes in a call of its own.
    #[gpui::test]
    fn a_push_waits_for_an_answer_and_a_line_is_checked_whole(cx: &mut gpui::TestAppContext) {
        let fx = fixture_unasked(cx, "s1");
        let log = Arc::new(std::sync::Mutex::new(Vec::new()));
        let (root, origin, backend) = (fx.root.clone(), Some(fx.session.clone()), LoggedBackend { log: log.clone() });
        let tab = cx.update(|cx| {
            fx.host.update(cx, |host, cx| {
                host.open_session(&root, "agent".into(), TabOwner::Agent, origin, TerminalSession::new(Box::new(backend), 100, 32).with_nonce("push-nonce"), cx)
            })
        });
        let typed = || String::from_utf8_lossy(&log.lock().expect("log")).into_owned();
        // Nobody to ask: refused, nothing typed.
        let refused = call(cx, &fx, "terminal_run", json!({"command": "git push", "tab": tab, "wait": "none"}));
        assert!(err_text(&refused).contains("nobody can be asked"), "{refused}");
        let asks: Arc<std::sync::Mutex<Vec<TerminalAsk>>> = Default::default();
        let held = asks.clone();
        fx.service.set_ask_hook(move |_, ask| match ask.kind {
            AskKind::Push(_) => held.lock().expect("asks").push(ask),
            AskKind::Command => (ask.reply)(Ok(())),
        });
        let wait_ask = |cx: &mut gpui::TestAppContext, command: &str| {
            drain_until(cx, &fx, || !asks.lock().expect("asks").is_empty());
            let ask = asks.lock().expect("asks").pop().expect("an ask");
            assert_eq!((ask.session.as_str(), ask.command.as_str()), ("s1", command));
            ask
        };
        let (mut reader, id) = bsend(&fx, "s1", "terminal_run", json!({"command": "git merge x && git push origin main", "tab": tab, "wait": "none"}));
        let ask = wait_ask(cx, "git merge x && git push origin main");
        assert_eq!(typed(), "", "nothing is typed while the person decides");
        (ask.reply)(Err("the person said no".into()));
        assert_eq!(err_text(&breceive(cx, &fx, &mut reader, id)), "the person said no");
        assert_eq!(typed(), "");
        let (mut reader, id) = bsend(&fx, "s1", "terminal_run", json!({"command": "git push", "tab": tab, "wait": "none"}));
        (wait_ask(cx, "git push").reply)(Ok(()));
        assert_eq!(result(&breceive(cx, &fx, &mut reader, id))["status"], json!("running"));
        assert!(typed().contains("git push"), "{:?}", typed());
        // docs/90 12.2: an alias of the repo is looked up first, and one that
        // replaces what is there is told apart.
        for args in [["init", "-q", "."], ["config", "alias.zz", "push --force"]] {
            assert!(std::process::Command::new("git").current_dir(&fx.root).args(args).status().expect("git").success());
        }
        let (mut reader, id) = bsend(&fx, "s1", "terminal_run", json!({"command": "git zz", "tab": tab, "wait": "none"}));
        let ask = wait_ask(cx, "git zz");
        assert_eq!(ask.kind, AskKind::Push(provider::shell_guard::Push::Force));
        (ask.reply)(Err("no".into()));
        assert_eq!(err_text(&breceive(cx, &fx, &mut reader, id)), "no");
        // In pieces: the Enter asks, about the whole line.
        result(&call(cx, &fx, "terminal_send", json!({"tab": tab, "text": "git pu"})));
        result(&call(cx, &fx, "terminal_send", json!({"tab": tab, "text": "shh", "keys": ["backspace"]})));
        let (mut reader, id) = bsend(&fx, "s1", "terminal_send", json!({"tab": tab, "keys": ["enter"]}));
        (wait_ask(cx, "git push").reply)(Ok(()));
        result(&breceive(cx, &fx, &mut reader, id));
        // The Enter cleared the line: the next one starts afresh.
        result(&call(cx, &fx, "terminal_send", json!({"tab": tab, "text": "git status", "keys": ["enter"]})));
        // F-120: an install in pieces, by send or by a run after a send.
        result(&call(cx, &fx, "terminal_send", json!({"tab": tab, "text": "codex plu"})));
        let refused = call(cx, &fx, "terminal_send", json!({"tab": tab, "text": "gin add x", "keys": ["enter"]}));
        assert_eq!(err_text(&refused), provider::shell_guard::OWNER_CONFIG_REFUSAL);
        for tab_arg in [tab.as_str(), "auto"] {
            let refused = call(cx, &fx, "terminal_run", json!({"command": "gin add x", "tab": tab_arg, "wait": "none"}));
            assert_eq!(err_text(&refused), provider::shell_guard::OWNER_CONFIG_REFUSAL, "{tab_arg}");
        }
        result(&call(cx, &fx, "terminal_send", json!({"tab": tab, "keys": ["ctrl-c"]})));
        result(&call(cx, &fx, "terminal_send", json!({"tab": tab, "text": "gin add x"})));
        result(&call(cx, &fx, "terminal_send", json!({"tab": tab, "keys": ["ctrl-c"]})));
        let refused = call(cx, &fx, "terminal_send", json!({"tab": tab, "keys": ["up", "enter"]}));
        assert!(err_text(&refused).contains("its own call"), "{refused}");
        assert!(asks.lock().expect("asks").is_empty());
    }

    /// docs/90 11.8 (F-120 addendum): a line the shell recalled or completed
    /// is read off the prompt, so its bare Enter is checked too.
    #[gpui::test]
    fn a_recalled_line_is_checked_as_the_shell_drew_it(cx: &mut gpui::TestAppContext) {
        let fx = fixture(cx, "s1");
        let bytes = b"\x1b]133;A;k=draw-nonce\x07~/repo main % \x1b]133;B;k=draw-nonce\x07claude plugin install x@y".to_vec();
        let tab = open_recording(cx, &fx, "drawn", TabOwner::Agent, bytes, "draw-nonce");
        let refused = call(cx, &fx, "terminal_send", json!({"tab": tab, "keys": ["enter"]}));
        assert_eq!(err_text(&refused), provider::shell_guard::OWNER_CONFIG_REFUSAL);
    }

    /// docs/90 4.10: the check is the agent's socket path only — the two
    /// tools that type for an agent. Nothing the person types in the dock
    /// (the grid's own keys, a block rerun, Run, the setup sheet) passes
    /// through it.
    #[test]
    fn only_the_agents_terminal_tools_check_the_refusal_list() {
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut callers = Vec::new();
        let mut stack = vec![src.clone()];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).expect("src reads").filter_map(Result::ok) {
                let path = entry.path();
                if path.is_dir() {
                    stack.push(path);
                } else if path.extension().is_some_and(|ext| ext == "rs") {
                    let text = std::fs::read_to_string(&path).expect("source reads");
                    let code = text.split("mod tests {").next().unwrap_or(&text);
                    for _ in code.matches("refuses_owner_config(") {
                        callers.push(path.strip_prefix(&src).expect("under src").to_string_lossy().into_owned());
                    }
                }
            }
        }
        callers.sort();
        assert_eq!(callers, ["agent_checks.rs", "agent_checks.rs", "terminal/service.rs"], "what types or runs a check for an agent, nothing else");
        let service = std::fs::read_to_string(src.join("terminal/service.rs")).expect("service reads");
        let body = &service[service.find("    fn execute(").expect("execute")..service.find("    /// What `job` would type").expect("typed_in")];
        assert!(body.contains("self.owner_config_line("), "checked before a tool runs");
    }

    /// docs/90 5.9 (F-060): two sessions of one project — a main session
    /// and a worktree one — each see whose tab is whose (`owner` is
    /// `agent`, never a provider; `session`; `mine`); an agent stops its own
    /// job by handle (SIGINT reaches the job, the shell stays) and is
    /// refused another session's tab and the person's; the owner map follows
    /// a lane's new id and an ended worker's lead, and is cleared when the
    /// session leaves the list.
    #[gpui::test]
    fn an_agent_stops_its_own_jobs_and_only_those(cx: &mut gpui::TestAppContext) {
        if !Path::new("/bin/zsh").exists() {
            return;
        }
        let fx = fixture(cx, "s-main");
        fx.service.register_session("s-tree", fx.root.clone());
        let config = aui_terminal::PtyConfig::new("/bin/zsh", fx.root.clone()).without_user_rc();
        let root = fx.root.clone();
        let (mine, theirs, persons) = cx.update(|cx| {
            fx.host.update(cx, |host, cx| {
                (
                    host.open_config(&root, &config, TabOwner::Agent, Some("s-main".into()), cx),
                    host.open_config(&root, &config, TabOwner::Agent, Some("s-tree".into()), cx),
                    host.open_config(&root, &config, TabOwner::User, None, cx),
                )
            })
        });
        let listed = |cx: &mut gpui::TestAppContext, who: &str| -> Vec<Value> {
            result(&call_as(cx, &fx, who, "terminal_list", json!({})))["tabs"].as_array().cloned().unwrap_or_default()
        };
        let row = |tabs: &[Value], id: &str| tabs.iter().find(|t| t["tab"] == id).cloned().expect("listed");
        let tabs = listed(cx, "s-main");
        assert_eq!((row(&tabs, &mine)["owner"].clone(), row(&tabs, &mine)["session"].clone(), row(&tabs, &mine)["mine"].clone()), (json!("agent"), json!("s-main"), json!(true)));
        assert_eq!((row(&tabs, &theirs)["session"].clone(), row(&tabs, &theirs)["mine"].clone()), (json!("s-tree"), json!(false)));
        assert_eq!((row(&tabs, &persons)["owner"].clone(), row(&tabs, &persons)["mine"].clone()), (json!("user"), json!(false)));
        assert_eq!(row(&listed(cx, "s-tree"), &theirs)["mine"], json!(true), "the worktree session sees its own");

        // Both run a server; the worktree session cannot stop the main one's.
        for (who, tab) in [("s-main", &mine), ("s-tree", &theirs)] {
            result(&call_as(cx, &fx, who, "terminal_run", json!({"command": "sleep 60", "tab": tab, "wait": "none"})));
        }
        let deadline = Instant::now() + Duration::from_secs(15);
        let group_of = |cx: &mut gpui::TestAppContext, tab: &str| {
            let shell = cx.read(|cx| fx.host.read(cx).get(tab).and_then(|t| t.shell_pid)).expect("a real shell");
            provider::runtime::foreground_group(shell as i32)
        };
        let (main_group, tree_group) = loop {
            cx.update(|cx| fx.service.drain(cx, &unjudged));
            if let (Some(a), Some(b)) = (group_of(cx, &mine), group_of(cx, &theirs)) {
                break (a, b);
            }
            assert!(Instant::now() < deadline, "the servers never took the foreground");
            std::thread::sleep(Duration::from_millis(50));
        };
        let refused = err_text(&call_as(cx, &fx, "s-tree", "terminal_stop", json!({"tab": mine})));
        assert!(refused.contains("another session"), "{refused}");
        let refused = err_text(&call_as(cx, &fx, "s-tree", "terminal_stop", json!({"tab": persons})));
        assert!(refused.contains("the person's"), "{refused}");
        let stopped = result(&call_as(cx, &fx, "s-tree", "terminal_stop", json!({"tab": theirs})));
        assert_eq!(stopped["group"], json!(tree_group), "{stopped}");
        // The signals go off the UI thread.
        cx.run_until_parked();
        let gone = Instant::now() + Duration::from_secs(10);
        // SAFETY: signal 0 only asks.
        while unsafe { libc::kill(-tree_group, 0) } == 0 {
            assert!(Instant::now() < gone, "SIGINT ended the worktree session's server");
            std::thread::sleep(Duration::from_millis(50));
        }
        // SAFETY: signal 0 only asks.
        assert_eq!(unsafe { libc::kill(-main_group, 0) }, 0, "the main session's server survives");
        assert!(cx.read(|cx| fx.host.read(cx).get(&theirs).is_some()), "the tab stays");
        let idle = err_text(&call_as(cx, &fx, "s-tree", "terminal_stop", json!({"tab": theirs})));
        assert!(idle.contains("nothing is running"), "{idle}");

        // F-379: the idle tab is the next session's that runs in it, and an
        // agent stops its own command in the person's tab too.
        for tab in [&theirs, &persons] {
            result(&call_as(cx, &fx, "s-main", "terminal_run", json!({"command": "sleep 60", "tab": tab, "wait": "none"})));
            let deadline = Instant::now() + Duration::from_secs(15);
            while group_of(cx, tab).is_none() {
                cx.update(|cx| fx.service.drain(cx, &unjudged));
                assert!(Instant::now() < deadline, "the command never took the foreground");
                std::thread::sleep(Duration::from_millis(50));
            }
            assert!(!err_text(&call_as(cx, &fx, "s-tree", "terminal_stop", json!({"tab": tab}))).is_empty(), "not the other session's");
            result(&call_as(cx, &fx, "s-main", "terminal_stop", json!({"tab": tab})));
            cx.run_until_parked();
            let gone = Instant::now() + Duration::from_secs(10);
            while group_of(cx, tab).is_some() {
                assert!(Instant::now() < gone, "its own command ends");
                std::thread::sleep(Duration::from_millis(50));
            }
        }
        cx.update(|cx| fx.host.update(cx, |host, _| host.claim_tab(&theirs, "s-tree")));

        // The owner map: a lane's new id, a worker's end, the session gone.
        cx.update(|cx| fx.service.alias_session("s-main", "s-main-2", cx));
        fx.service.register_session("s-main-2", fx.root.clone());
        assert_eq!(row(&listed(cx, "s-main-2"), &mine)["mine"], json!(true), "the tab follows the lane's id");
        cx.update(|cx| fx.host.update(cx, |host, _| host.rehome_tabs("s-tree", "s-main-2")));
        assert_eq!(row(&listed(cx, "s-main-2"), &theirs)["mine"], json!(true), "an ended worker's tabs are its lead's");
        cx.update(|cx| fx.host.update(cx, |host, cx| host.forget_tasks(&["s-main-2".to_owned()], cx)));
        let tabs = listed(cx, "s-main-2");
        assert_eq!((row(&tabs, &mine)["session"].clone(), row(&tabs, &mine)["mine"].clone()), (Value::Null, json!(false)), "a session that left owns nothing");
        assert!(err_text(&call_as(cx, &fx, "s-main-2", "terminal_stop", json!({"tab": mine}))).contains("another session"));
        // The test's own leftover server.
        provider::runtime::end_groups(&[main_group], Duration::from_millis(300));
    }

    /// The real thing: a shell in a pty, a command that ignores SIGTERM and
    /// leaves a second process in its group. Stop ends the whole group —
    /// SIGKILL after the grace — the task reads `stopped`, and the shell
    /// itself stays.
    #[gpui::test]
    fn stop_ends_the_tasks_process_group_and_the_shell_stays(cx: &mut gpui::TestAppContext) {
        use super::super::tasks::TaskState;
        if !Path::new("/bin/zsh").exists() {
            // No zsh on this machine: nothing to drive (no log line: the
            // no-logging ratchet scans this whole file).
            return;
        }
        let fx = fixture(cx, "s1");
        let config = aui_terminal::PtyConfig::new("/bin/zsh", fx.root.clone()).without_user_rc();
        let root = fx.root.clone();
        let tab = cx.update(|cx| {
            fx.host.update(cx, |host, cx| host.open_config(&root, &config, TabOwner::Agent, Some("s1".into()), cx))
        });
        let shell = cx.read(|cx| fx.host.read(cx).get(&tab).and_then(|tab| tab.shell_pid)).expect("a real shell");
        let command = "sh -c 'trap \"\" TERM; sleep 60 & echo \"$$ $!\" > stop-group-members; sleep 60'";
        result(&call(cx, &fx, "terminal_run", json!({"command": command, "tab": tab, "wait": "none"})));
        // Wait (real time: the shell is real) until the command holds the
        // terminal's foreground in a group of its own.
        let deadline = Instant::now() + Duration::from_secs(15);
        let (id, group) = loop {
            cx.update(|cx| fx.service.drain(cx, &unjudged));
            let rows = polled_rows(cx, &fx, "s1");
            let group = cx.read(|cx| fx.host.read(cx).tasks.running_groups().first().copied());
            if let (Some(row), Some(group)) = (rows.first(), group) {
                break (row.id, group);
            }
            assert!(Instant::now() < deadline, "the command never took the foreground: {rows:?}");
            std::thread::sleep(Duration::from_millis(50));
        };
        // The foreground shell announces its own PID and its background sleep's
        // PID after forking. Check both directly, even on a host which restricts
        // listing other processes.
        let members_deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let members = std::fs::read_to_string(fx.root.join("stop-group-members")).unwrap_or_default();
            let pids: Vec<i32> = members.split_whitespace().filter_map(|word| word.parse().ok()).collect();
            // SAFETY: getpgid only queries the process group of each fixture PID.
            if pids.len() == 2 && pids[0] != pids[1] && pids.iter().all(|pid| unsafe { libc::getpgid(*pid) } == group) {
                break;
            }
            assert!(Instant::now() < members_deadline, "the group never held the background sleep too");
            std::thread::sleep(Duration::from_millis(50));
        }
        let started = Instant::now();
        let stopped = cx.update(|cx| fx.host.update(cx, |host, cx| host.stop_task(id, cx)));
        assert_eq!(stopped, Ok(group));
        cx.run_until_parked();
        assert!(started.elapsed() >= super::super::tasks::STOP_GRACE, "SIGTERM was ignored, so SIGKILL ended it after the grace");
        // No process of the group survives. Killed members stay visible to
        // `kill(-group, 0)` as zombies until their parent reaps them, so the
        // check polls (a single read right after SIGKILL raced the reaping).
        let gone_deadline = Instant::now() + Duration::from_secs(10);
        // SAFETY: signal 0 only asks.
        while unsafe { libc::kill(-group, 0) } == 0 {
            assert!(Instant::now() < gone_deadline, "a process of the group survives");
            std::thread::sleep(Duration::from_millis(50));
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            cx.update(|cx| fx.service.drain(cx, &unjudged));
            let rows = polled_rows(cx, &fx, "s1");
            if rows[0].state == TaskState::Stopped {
                break;
            }
            assert!(Instant::now() < deadline, "the task never read stopped: {rows:?}");
            std::thread::sleep(Duration::from_millis(50));
        }
        // SAFETY: signal 0 only asks.
        assert_eq!(unsafe { libc::kill(shell as i32, 0) }, 0, "the tab's shell stays");
        assert!(cx.read(|cx| fx.host.read(cx).tasks.running_counts().is_empty()));
        cx.update(|cx| fx.host.update(cx, |host, cx| host.close(&tab, cx)));
    }

    /// Quitting ends what still runs: a server that ignores the hang-up and
    /// SIGTERM alike does not outlive the app.
    #[gpui::test]
    fn quitting_ends_every_running_tasks_group(cx: &mut gpui::TestAppContext) {
        if !Path::new("/bin/zsh").exists() {
            // No zsh on this machine: nothing to drive (no log line: the
            // no-logging ratchet scans this whole file).
            return;
        }
        let fx = fixture(cx, "s1");
        let config = aui_terminal::PtyConfig::new("/bin/zsh", fx.root.clone()).without_user_rc();
        let root = fx.root.clone();
        let tab = cx.update(|cx| {
            fx.host.update(cx, |host, cx| host.open_config(&root, &config, TabOwner::Agent, Some("s1".into()), cx))
        });
        result(&call(cx, &fx, "terminal_run", json!({"command": "sh -c 'trap \"\" TERM HUP; sleep 60'", "tab": tab, "wait": "none"})));
        let deadline = Instant::now() + Duration::from_secs(15);
        let group = loop {
            cx.update(|cx| fx.service.drain(cx, &unjudged));
            polled_rows(cx, &fx, "s1");
            if let Some(group) = cx.read(|cx| fx.host.read(cx).tasks.running_groups().first().copied()) {
                break group;
            }
            assert!(Instant::now() < deadline, "the command never took the foreground");
            std::thread::sleep(Duration::from_millis(50));
        };
        cx.read(|cx| fx.host.read(cx).end_all_tasks(cx));
        // SAFETY: signal 0 only asks.
        assert_ne!(unsafe { libc::kill(-group, 0) }, 0, "no process of the group survives quit");
        cx.update(|cx| fx.host.update(cx, |host, cx| host.close(&tab, cx)));
    }

    #[test]
    fn dead_sockets_are_swept_and_live_ones_kept() {
        let dir = std::env::temp_dir().join(format!("baaz-sweep-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("run dir");
        let own = std::process::id();
        // pid 1 (launchd) is always alive; a huge pid never is.
        for name in [format!("terminal-{own}.sock"), "terminal-1.sock".into(), "terminal-4000000.sock".into(), "notes.txt".into()] {
            std::fs::write(dir.join(name), b"").expect("file");
        }
        assert_eq!(sweep_dead_sockets(&dir, own), 1, "only the dead pid's socket goes");
        assert!(dir.join(format!("terminal-{own}.sock")).exists());
        assert!(dir.join("terminal-1.sock").exists(), "a live process keeps its socket");
        assert!(!dir.join("terminal-4000000.sock").exists());
        assert!(dir.join("notes.txt").exists(), "other names are never touched");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
