//! # baaz
//!
//! A native macOS workspace for coding agents — Claude Code, Codex and Muse
//! Code, each through its own CLI — built on the `aui` component library.
//!
//! ```bash
//! cargo run -p baaz -- --workspace ~/code/thing
//! cargo run -p baaz -- --replay fixtures/msp/transcript-approve.jsonl
//! ```
//!
//! ## `echo` is not a free provider
//!
//! On a machine that is signed in, `--provider echo` picks a *route*, not a
//! free ride. The session log proves it: `~/.local/share/muse/sessions/…/
//! session.jsonl` records `provider_id: echo` on the `command_intake` record
//! and then a metadata record naming `provider_id: meta` with a real
//! `model_id` (`muse-spark-1.3-contributor`); the session index's
//! `provider_id` follows that model record, not the intake. Turns on `echo`
//! bill reasoning tokens, carry provider response ids, and come back with
//! varied real replies. **Every turn on every provider is a real subscription
//! turn.**
//!
//! The two things that genuinely cost nothing are `--replay <capture.jsonl>`,
//! which folds a checked-in capture with no server at all, and `--no-connect`,
//! which draws the chrome without one. Starting a session and `session/
//! userShell` (the `!` path) also make no model call, which is why the whole
//! approval flow can be exercised without spending a turn — but the turn that
//! *follows* an approval does spend one.
//!
//! The window boots exactly the way `aui/examples/minimal.rs` does — the asset
//! source, then `aui::init`, then the stored density and text size, then the window — because
//! that order is the library's contract and nothing here has earned an
//! exception to it.

#![deny(missing_docs)]
#![deny(rustdoc::broken_intra_doc_links)]

/// `eprintln!` that never panics: std's panics when stderr is gone (a
/// closed pipe), and the crash hook's own print then aborted the app (the
/// 25 Nov 2026 crash in the provider status log). Shadows std's for every
/// module below.
macro_rules! eprintln {
    ($($arg:tt)*) => {{
        use std::io::Write as _;
        let _ = writeln!(std::io::stderr(), $($arg)*);
    }};
}

mod account_usage;
mod app;
mod attention;
use baaz_core::attachments;
use baaz_core::auth;
#[cfg(feature = "probe")]
mod bench;
mod billing;
mod browser;
use baaz_core::byline;
use baaz_core::checkpoints;
use baaz_core::undo;
use baaz_core::clock;
mod connect;
use baaz_core::conn;
use baaz_core::db;
mod default_browser;
mod details;
mod dialogs;
mod download_notes;
mod external_urls;
use baaz_core::files;
use baaz_core::git_ops;
use baaz_core::full_output;
mod handoff;
use baaz_core::handoff_snapshot;
use baaz_core::history;
use baaz_core::import;
mod import_ui;
mod chrome_import_ui;
mod file_panel;
mod images;
use baaz_core::index;
use baaz_core::system_open;
mod instance;
mod keymap;
mod layout;
use baaz_core::list_cache;
mod log;
mod login;
mod mascot;
mod onboarding;
mod native_lights;
mod newtab_ground;
mod open_in;
mod overlay;
mod overlay_stack;
mod overlays;
#[cfg(feature = "probe")]
mod perf_budget;
mod picker;
#[cfg(feature = "probe")]
mod perf_turn;
mod branches;
mod goals;
mod keep_awake;
mod orchestra;
mod own_session;
mod palette;
mod pane_tools;
use baaz_core::plan;
mod project_menu;
use baaz_core::projects;
mod provider_model;
use baaz_core::provider_sessions;
use baaz_core::provider_status;
use baaz_core::transcripts;
mod providers;
mod quit_signals;
mod region;
mod resize;
mod right;
mod right_changes;
mod right_files;
mod agent_checks;
mod project_run;
mod right_page;
mod right_pr;
mod right_pane;
mod right_quote;
mod right_scopes;
mod right_tasks;
mod right_track;
mod right_views;
use baaz_core::right_watch;
mod runtime {
    pub(crate) use baaz_core::runtime::*;

    pub(crate) fn fake_browser() -> bool {
        cfg!(all(test, feature = "probe")) || browser_backend().in_memory()
    }
}
use baaz_core::utility;
use baaz_core::search;
use baaz_core::sent;
mod session;
use baaz_core::sessions;
mod settings;
mod skill_folders;
mod usage_page;
mod settings_providers;
mod settings_mcp;
mod setup;
#[cfg(feature = "probe")]
mod shot;
mod sidebar;
mod sidebar_view;
mod session_list;
use baaz_core::skills;
mod skills_link;
mod skills_page;
#[cfg(feature = "probe")]
mod steps;
use baaz_core::store;
mod terminal;
use baaz_core::tier;
use baaz_core::titles;
mod tool_words;
mod transcript;
use baaz_core::usage;
mod watchdog;
// Under `tests/`, where the ratchets look for test-only code.
#[cfg(feature = "probe")]
#[cfg(test)]
#[path = "tests/support.rs"]
mod test_support;
mod wire;
use baaz_core::render_io;
// The core's logging macros, under the paths every call site already names
// (`crate::baaz_log!`, `crate::hover_trace!`).
use baaz_core::{baaz_log, hover_trace};

use std::path::PathBuf;
#[cfg(feature = "probe")]
use std::time::Duration;

use aui_tokens::ThemeKind;
use gpui::{px, size, App, AppContext as _, Bounds, TitlebarOptions, WindowBounds, WindowHandle, WindowOptions};
use gpui_kit::component::{Root, TitleBar};
use crate::layout::LayoutGlobal as _;

/// The window the spec asks for.
const WINDOW_W: f32 = 1440.0;
/// The window height, and the transcript list's overdraw: a viewport's worth
/// of rows stay measured past the visible edge, so a wheel flick never
/// outruns measured rows into zero-height territory (see `SessionView`'s
/// list construction).
pub(crate) const WINDOW_H: f32 = 900.0;
const WINDOW_MIN_W: f32 = 900.0;
const WINDOW_MIN_H: f32 = 600.0;
/// How long a `--screenshot` render waits for fonts, layout and the first
/// frames to settle.
#[cfg(feature = "probe")]
const SHOT_DELAY: Duration = Duration::from_millis(600);

/// Which login-screen state `--no-connect` boots into, for captures. Only
/// sample data is ever shown: the URL, the code and the key-shaped field
/// text are the example values.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LoginSample {
    /// No sample: the window boots as a launch would (the default).
    #[default]
    Choose,
    /// The signed-in shell with sample identity, for captures (the
    /// Projects hero). Sample data only, like the rest.
    SignedIn,
    /// The first-run Connect your providers screen, fed from the scripted
    /// statuses (`BAAZ_PROVIDER_STATUS_SCRIPT`) or all Checking when unset.
    Connect,
}

/// Everything the command line and the environment decide.
#[derive(Clone, Debug)]
pub struct Args {
    /// The workspace every session in this window runs in.
    pub workspace: PathBuf,
    /// Whether `--workspace` was passed explicitly, as opposed to the launch
    /// directory default. Boot adopts an explicit workspace into the projects
    /// store; a defaulted one only when a scripted run needs today's meaning.
    pub workspace_explicit: bool,
    /// `meta`, or `echo` under `BAAZ_PROVIDER=echo`.
    pub provider: String,
    /// Whether `--provider` or `BAAZ_PROVIDER` named the backend, as opposed
    /// to the default above. An explicit backend wins over the remembered
    /// pick for the run it names; a defaulted one defers to it.
    pub provider_explicit: bool,
    /// The `muse` binary to drive.
    pub program: String,
    /// `--theme light|dark`: the theme this run opens in, over the stored
    /// Settings › Appearance choice. `None` (no flag) opens in the stored
    /// choice (dark when nothing is stored, and always in a deterministic
    /// capture, which reads no store) and follows the system's appearance
    /// when that choice is System.
    pub theme: Option<ThemeKind>,
    /// `--screenshot <png>`: render, save and quit.
    pub screenshot: Option<PathBuf>,
    /// How long to wait before that capture.
    #[cfg(feature = "probe")]
    pub delay: Duration,
    /// `--session <id>`: resume this session at boot; `latest` (scripting
    /// only — a screenshot cannot know a session id in advance) picks the
    /// most recently updated one in the workspace.
    pub session: Option<String>,
    /// `--send <text>`: send one turn once a session is open. The scripting
    /// hook a screenshot needs, modelled on the gallery's `AUI_GALLERY_STEPS`.
    /// Scripting only, and it reaches `turn/start` — **it costs a real turn**
    /// on the login's tier, same as the `send:`/`steer:` steps below.
    pub send: Option<String>,
    /// `--no-connect`: render the chrome without spawning `muse serve`, which
    /// is what a screenshot of the login screen wants.
    pub offline: bool,
    /// `--replay <capture.jsonl>`: fold a wire capture and render it, with no
    /// child at all (implies `--no-connect`).
    ///
    /// Most of the phase-4 screenshots are taken this way. It costs nothing —
    /// no provider, no turn, no session — and it is reproducible to the byte,
    /// because the input is a file that is checked in. Commands issued against
    /// a replayed session are refused with a banner rather than silently
    /// dropped.
    pub replay: Option<PathBuf>,
    /// `--steps <a;b;c>`: what to do to the open session before the capture.
    ///
    /// One step per item, `;`-separated because a step's payload may contain a
    /// comma. Every screenshot is driven by these, so every screenshot is
    /// reproducible from a command line rather than from a pointer. **The
    /// whole surface is scripting only**, and the `steps` module is the one
    /// place that documents it: the verb table, which verbs the window owns
    /// and which the session does, and which of them cost a turn (only
    /// `send:` and `steer:` do, like `--send` above; every other step is
    /// free).
    pub steps: Vec<String>,
    /// `--tier subscription|payg|unknown`: skip the billing probe and pretend
    /// it said this.
    ///
    /// The probe drives the `muse` TUI in a pseudo-terminal, which takes
    /// seconds and depends on which login the machine is holding — neither of
    /// which a reproducible capture of a pay-as-you-go login can live with.
    /// It fakes nothing else: the footer row, the billing mode and `/status` all read
    /// the same [`tier::Tier`] the real probe returns.
    pub tier: Option<tier::Tier>,
    /// `--print-tier`: run the billing probe, print what it found and exit,
    /// without opening a window. Costs nothing.
    pub print_tier: bool,
    /// `--approval-mode <mode>`: the mode every session this window starts is
    /// **started** in.
    ///
    /// Not the same thing as the `setmode:` step, which changes a running
    /// session's mode: `session/start` is the only surface that declares a
    /// non-interactive run's policy, and it is what a scripted capture of an
    /// approval needs — a shell command under `promptUnmatched` raises a real,
    /// server-minted approval and makes no model call.
    pub approval_mode: Option<aui_protocol::PermissionMode>,
    /// `--login <state>`: which state `--no-connect` boots into for a
    /// capture — `choose` (the default: the window boots as a launch
    /// would), `signed-in` (the shell with sample identity), or `connect`
    /// (the first-run providers screen from scripted statuses). Honoured
    /// only without a connection; a live boot decides from stored facts
    /// (`onboarding_completed`, sessions, projects) and lets `account/read`
    /// report without gating the window.
    pub login: LoginSample,
    /// `--bench <capture.jsonl>`: stream the capture's `<--` lines through
    /// the fold on a timer while driving the transcript list, and report
    /// element, frame and fold-apply timing plus peak RSS. Free: no child,
    /// no server (implies `--no-connect`), and it implies
    /// `BAAZ_FRAME_STATS`. See `docs/02-app.md` §6.
    #[cfg(feature = "probe")]
    pub bench: Option<PathBuf>,
    /// `--bench-cadence-ms <ms>`: the delay between streamed events.
    #[cfg(feature = "probe")]
    pub bench_cadence: Duration,
    /// `--bench-scroll top|mid|tail|sweep|wheel`: how the list is driven.
    /// `wheel` dispatches real `ScrollEvent`s at the transcript centre
    /// after the stream lands (the scroll-jank instrument); the rest drive
    /// `scroll_to` while the stream lands. See `docs/02-app.md` §6.
    #[cfg(feature = "probe")]
    pub bench_scroll: bench::BenchScroll,
    /// `--bench-frames <n>`: the minimum frames to observe before stopping.
    #[cfg(feature = "probe")]
    pub bench_frames: usize,
    /// `--bench-out <file.json>`: write the numbers as one JSON object.
    #[cfg(feature = "probe")]
    pub bench_out: Option<PathBuf>,
    /// `--bench-open-turn`: stop the stream before the capture's last
    /// `turn/completed`, so the idle window is measured with a turn still
    /// running (finding `performance-13`).
    #[cfg(feature = "probe")]
    pub bench_open_turn: bool,
    /// `--bench-bare`: drive the transcript alone (`BenchRoot`) instead of
    /// the normal shell. Without it `--bench` opens the normal `Harness`
    /// root with the replayed session active, so `bench-draw` includes the
    /// sidebar, header and composer. See `docs/02-app.md` §6.
    #[cfg(feature = "probe")]
    pub bench_bare: bool,
    /// Set internally when `--bench` boots the shell: the replayed view
    /// opens in bench-replay state for the driver to stream into, rather
    /// than folding the capture at once. Not a CLI flag.
    #[cfg(feature = "probe")]
    pub bench_shell: bool,
    /// `--sidebar-fixture <json>`: a scripted session list merged into the
    /// sidebar as if the wire had listed it — `{ "sessionId",
    /// "workspaceRoot", "label", "updatedAt", "turnCount", "status" }` per
    /// row, built into [`SessionEntry`](crate::sidebar::SessionEntry)s
    /// through its `join` with a synthetic `Session`. Relative roots resolve
    /// against the launch directory. Allowed only with `--replay` or
    /// `--no-connect`: it is a capture aid, not a live-session override.
    /// Scripting only, and free.
    pub sidebar_fixture: Option<PathBuf>,
    /// `--no-project`: boot with no current project and adopt nothing, so a
    /// capture can show the "Add a project" hero. Scripting only, and free.
    pub no_project: bool,
    /// Test-only override for the terminal socket's support dir. `None` in
    /// production (the socket serves `<support_dir>/run/terminal-<pid>.sock`
    /// or its short fallback); tests set a unique short dir per Harness, and
    /// the Harness serves it under a unique fake pid, so no two Harnesses in
    /// one test process share a socket. Not a CLI flag.
    pub terminal_socket_dir: Option<PathBuf>,
}

/// What a run that passes no flag and sets no variable gets. [`parse_args`]
/// starts here and fills in what the launch directory and the environment
/// decide; a test starts here through `Args::test`.
impl Default for Args {
    fn default() -> Self {
        Args {
            workspace: PathBuf::from("."),
            workspace_explicit: false,
            provider: "meta".into(),
            provider_explicit: false,
            program: "muse".into(),
            theme: None,
            screenshot: None,
            #[cfg(feature = "probe")]
            delay: SHOT_DELAY,
            session: None,
            send: None,
            offline: false,
            replay: None,
            steps: Vec::new(),
            tier: None,
            print_tier: false,
            approval_mode: None,
            login: LoginSample::Choose,
            #[cfg(feature = "probe")]
            bench: None,
            #[cfg(feature = "probe")]
            bench_cadence: Duration::from_millis(4),
            #[cfg(feature = "probe")]
            bench_scroll: bench::BenchScroll::Sweep,
            #[cfg(feature = "probe")]
            bench_frames: 600,
            #[cfg(feature = "probe")]
            bench_out: None,
            #[cfg(feature = "probe")]
            bench_open_turn: false,
            #[cfg(feature = "probe")]
            bench_bare: false,
            #[cfg(feature = "probe")]
            bench_shell: false,
            sidebar_fixture: None,
            no_project: false,
            terminal_socket_dir: None,
        }
    }
}

#[cfg(feature = "probe")]
#[cfg(test)]
impl Args {
    /// A bootable window's arguments for a test: offline on `echo`, dark,
    /// with `dir` as its explicit workspace and a short terminal socket dir
    /// of its own, so nothing the window reads or serves escapes the test.
    /// A test that needs a variation sets that one field afterwards.
    pub(crate) fn test(dir: &std::path::Path) -> Args {
        Args {
            workspace: dir.to_path_buf(),
            workspace_explicit: true,
            provider: "echo".into(),
            theme: Some(ThemeKind::Dark),
            delay: Duration::from_millis(500),
            offline: true,
            terminal_socket_dir: Some(crate::terminal::service::test_socket_dir()),
            ..Args::default()
        }
    }
}

impl Args {
    fn scripted_project_boot(&self) -> bool {
        self.offline || self.replay.is_some() || !self.steps.is_empty()
    }
}

#[cfg(feature = "probe")]
impl Args {
    /// An offline, scripted window's arguments for the headless
    /// `--perf-turn` measurements: no provider, no project, the given
    /// workspace and a short private terminal socket dir.
    pub(crate) fn perf(workspace: PathBuf) -> Args {
        let socket = PathBuf::from(format!("/tmp/bp-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&socket);
        Args {
            workspace,
            workspace_explicit: true,
            provider: "echo".into(),
            provider_explicit: false,
            program: "muse".into(),
            theme: Some(ThemeKind::Dark),
            screenshot: None,
            delay: SHOT_DELAY,
            session: None,
            send: None,
            offline: true,
            replay: None,
            steps: Vec::new(),
            tier: None,
            print_tier: false,
            approval_mode: None,
            login: LoginSample::Choose,
            bench: None,
            bench_cadence: Duration::from_millis(4),
            bench_scroll: bench::BenchScroll::Sweep,
            bench_frames: 600,
            bench_out: None,
            bench_open_turn: false,
            bench_bare: false,
            bench_shell: false,
            sidebar_fixture: None,
            no_project: true,
            terminal_socket_dir: Some(socket),
        }
    }
}

fn parse_args() -> Args {
    let mut args = std::env::args().skip(1);
    let mut out = Args {
        workspace: std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
        // The spec caps real turns. `echo` does not dodge that cap — it is
        // routed to the real model on a signed-in machine (see the module
        // header) — but it is the cheapest route and the one scripted runs
        // take, so a run that forgot to name a provider lands here rather than
        // on `meta` with its longer, costlier answers.
        provider: std::env::var("BAAZ_PROVIDER").unwrap_or_else(|_| "meta".into()),
        program: std::env::var("BAAZ_MUSE").unwrap_or_else(|_| "muse".into()),
        // `provider_explicit` is overwritten from the parsed flag and env at
        // the end of parsing.
        ..Args::default()
    };
    // Resolve it once, here: `session/list` filters on exact path equality and
    // the metadata record carries the path the server resolved, so `/tmp/x`
    // and `/private/tmp/x` are two different workspaces to the wire.
    let canonical = |p: PathBuf| p.canonicalize().unwrap_or(p);
    let mut provider_explicit = std::env::var_os("BAAZ_PROVIDER").is_some();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--workspace" => {
                let value = args.next().unwrap_or_else(|| usage("--workspace needs a path"));
                out.workspace = PathBuf::from(shellexpand(&value));
                out.workspace_explicit = true;
            }
            "--provider" => {
                out.provider = args.next().unwrap_or_else(|| usage("--provider needs an id"));
                provider_explicit = true;
            }
            "--theme" => {
                let value = args.next().unwrap_or_default();
                out.theme = Some(ThemeKind::parse(&value).unwrap_or_else(|| usage(&format!("unknown theme `{value}`"))));
            }
            "--session" => out.session = Some(args.next().unwrap_or_else(|| usage("--session needs an id or `latest`"))),
            "--print-tier" => out.print_tier = true,
            "--approval-mode" => {
                let value = args.next().unwrap_or_default();
                out.approval_mode = Some(
                    projects::parse_mode(&value)
                        .unwrap_or_else(|| usage(&format!("unknown approval mode `{value}`"))),
                );
            }
            "-h" | "--help" => usage(""),
            other => {
                #[cfg(feature = "probe")]
                if parse_probe_flag(other, &mut args, &mut out) {
                    continue;
                }
                if PROBE_FLAGS.contains(&other) {
                    usage(&format!(
                        "`{other}` is a probe flag, and this build has no probe \
                         (build with the default features: `cargo build -p baaz`)"
                    ));
                }
                usage(&format!("unknown argument `{other}`"))
            }
        }
    }
    out.workspace = canonical(out.workspace);

    // A bench run is its own window: it streams rather than replaying, so a
    // screenshot, a step list, a send and a second capture make no sense
    // beside it. Fail loudly rather than silently ignoring them.
    #[cfg(feature = "probe")]
    if out.bench.is_some() {
        if out.screenshot.is_some() {
            usage("--bench takes no --screenshot");
        }
        if !out.steps.is_empty() || out.send.is_some() {
            usage("--bench takes no --steps or --send");
        }
        if out.replay.is_some() {
            usage("--bench takes no --replay");
        }
    }

    // The fixture is a capture aid: with a live child it would be a lie
    // about sessions the server never listed. Fail loudly rather than
    // silently showing scripted rows beside live ones.
    if out.sidebar_fixture.is_some() && out.replay.is_none() && !out.offline {
        usage("--sidebar-fixture needs --replay or --no-connect");
    }

    // Scripted runs — screenshots, `--steps`, `--send` — can burn real turns
    // by accident when the screenshot commands omit `BAAZ_PROVIDER=echo`. A
    // scripted run is therefore `echo` unless the provider was named explicitly.
    let scripted = out.screenshot.is_some()
        || !out.steps.is_empty()
        || out.send.is_some()
        || out.replay.is_some();
    if scripted && !provider_explicit && out.provider != "echo" {
        eprintln!(
            "baaz: scripted run, routing through `echo` (still a real turn if it sends one; \
             use --replay for a free run, or --provider meta to pick the model)"
        );
        out.provider = "echo".into();
    }
    // A provider no registered adapter answers to (its key or a route it
    // declares) is a mistake on the command line, never a reason to run
    // some other provider.
    if let Err(error) = crate::providers::ProviderId::resolve(&out.provider) {
        usage(&format!("--provider / BAAZ_PROVIDER: {error}"));
    }
    out.provider_explicit = provider_explicit;
    out
}

/// Every flag that exists only for the probe (captures, scripted runs,
/// benches): a build without the `probe` feature refuses each one by name,
/// loudly, instead of running a window that ignores it.
const PROBE_FLAGS: &[&str] = &[
    "--screenshot", "--screenshot-delay", "--send", "--steps", "--tier", "--login",
    "--no-connect", "--replay", "--bench", "--bench-cadence-ms", "--bench-scroll", "--bench-frames",
    "--bench-open-turn", "--bench-bare", "--sidebar-fixture", "--no-project", "--bench-out",
    "--perf-store", "--perf-turn",
];

/// One probe flag into `out`, taking its value from `args`; `false` when
/// `flag` is not one.
#[cfg(feature = "probe")]
fn parse_probe_flag(flag: &str, args: &mut impl Iterator<Item = String>, out: &mut Args) -> bool {
    match flag {
        "--screenshot" => {
            let value = args.next().unwrap_or_else(|| usage("--screenshot needs <out.png>"));
            out.screenshot = Some(PathBuf::from(value));
        }
        "--screenshot-delay" => {
            let value = args.next().unwrap_or_default();
            let ms: u64 = value.parse().unwrap_or_else(|_| usage("--screenshot-delay needs milliseconds"));
            out.delay = Duration::from_millis(ms);
        }
        "--send" => out.send = Some(args.next().unwrap_or_else(|| usage("--send needs the prompt text"))),
        "--steps" => {
            let value = args.next().unwrap_or_else(|| usage("--steps needs `;`-separated steps"));
            out.steps = value.split(';').filter(|s| !s.is_empty()).map(str::to_owned).collect();
        }
        "--tier" => {
            let value = args.next().unwrap_or_default();
            out.tier = Some(match value.as_str() {
                "subscription" => tier::Tier::Subscription {
                    plan: "Muse Code High Usage".into(),
                    current_pct: Some(2),
                    weekly_pct: Some(2),
                    resets: vec!["Resets at 3:00 PM".into(), "Resets Monday".into()],
                    usage_unavailable: false,
                },
                "payg" => tier::Tier::PayAsYouGo,
                "unknown" => tier::Tier::Unavailable("scripted".into()),
                other => usage(&format!("--tier takes subscription|payg|unknown, not `{other}`")),
            });
        }
        "--login" => {
            let value = args.next().unwrap_or_default();
            out.login = match value.as_str() {
                "choose" => LoginSample::Choose,
                "signed-in" => LoginSample::SignedIn,
                "connect" => LoginSample::Connect,
                other => usage(&format!("--login takes choose|signed-in|connect, not `{other}`")),
            };
        }
        "--no-connect" => out.offline = true,
        "--replay" => {
            let value = args.next().unwrap_or_else(|| usage("--replay needs <capture.jsonl>"));
            out.replay = Some(PathBuf::from(shellexpand(&value)));
            out.offline = true;
        }
        "--bench" => {
            let value = args.next().unwrap_or_else(|| usage("--bench needs <capture.jsonl>"));
            out.bench = Some(PathBuf::from(shellexpand(&value)));
            out.offline = true;
        }
        "--bench-cadence-ms" => {
            let value = args.next().unwrap_or_default();
            let ms: u64 = value.parse().unwrap_or_else(|_| usage("--bench-cadence-ms needs milliseconds"));
            out.bench_cadence = Duration::from_millis(ms);
        }
        "--bench-scroll" => {
            let value = args.next().unwrap_or_default();
            out.bench_scroll = bench::BenchScroll::parse(&value)
                .unwrap_or_else(|| usage("--bench-scroll takes top|mid|tail|sweep|wheel"));
        }
        "--bench-frames" => {
            let value = args.next().unwrap_or_default();
            out.bench_frames = value.parse().unwrap_or_else(|_| usage("--bench-frames needs a frame count"));
        }
        "--bench-open-turn" => out.bench_open_turn = true,
        "--bench-bare" => out.bench_bare = true,
        "--sidebar-fixture" => {
            let value = args.next().unwrap_or_else(|| usage("--sidebar-fixture needs <fixture.json>"));
            out.sidebar_fixture = Some(PathBuf::from(shellexpand(&value)));
        }
        "--no-project" => out.no_project = true,
        "--bench-out" => {
            let value = args.next().unwrap_or_else(|| usage("--bench-out needs <file.json>"));
            out.bench_out = Some(PathBuf::from(value));
        }
        _ => return false,
    }
    true
}

fn usage(err: &str) -> ! {
    if !err.is_empty() {
        eprintln!("error: {err}\n");
    }
    #[cfg(not(feature = "probe"))]
    eprintln!(
        "usage: baaz [--workspace <path>] [--provider <id>] [--theme light|dark]\n\
         \x20              [--session <id>|latest] [--print-tier] [--approval-mode <mode>]\n\n\
         This build has no probe: the capture and scripting flags (--steps,\n\
         \x20              --screenshot, --replay, --bench, ...) need the default features."
    );
    #[cfg(feature = "probe")]
    eprintln!(
        "usage: baaz [--workspace <path>] [--provider <id>] [--theme light|dark]\n\
         \x20              [--session <id>|latest] [--send <text>] [--steps <a;b;c>]\n\
         \x20              [--screenshot <out.png>] [--screenshot-delay <ms>] [--no-connect]\n\
         \x20              [--replay <capture.jsonl>] [--tier subscription|payg|unknown]\n\
         \x20              [--print-tier] [--approval-mode <mode>]\n\
         \x20              [--login choose|signed-in|connect]\n\
         \x20              [--bench <capture.jsonl>] [--bench-cadence-ms <ms>] [--bench-scroll top|mid|tail|sweep|wheel]\n\
         \x20              [--bench-frames <n>] [--bench-open-turn] [--bench-bare] [--bench-out <file.json>]\n\n\
         environment: BAAZ_PROVIDER=echo routes through echo (NOT free: on a signed-in\n\
         \x20              machine it reaches the real model); BAAZ_MUSE names the binary.\n\
         \x20              --replay and --no-connect are the only runs that cost nothing.\n\n\
         --send and --steps are scripting-only surfaces (see the `Args`\n\
         \x20              doc comments in main.rs for the full step tables). --send and the\n\
         \x20              `send:`/`steer:` steps cost a real turn; every other step is free."
    );
    std::process::exit(if err.is_empty() { 0 } else { 2 });
}

#[cfg(feature = "probe")]
/// `--bench`: boot the bench window — one replayed session, streamed on a
/// timer — and drive it. The boot order is the library's contract, exactly as
/// in [`main`]: assets, `aui::init`, density and text size, keys, menus, then the
/// window. Free: no child is ever spawned and no server is ever dialled.
fn run_bench(args: Args) {
    // Frame stats before the first frame: the flag is read once, so forcing
    // it after boot would miss the run.
    session::enable_frame_stats_for_bench();
    let theme = args.theme;
    let opts = bench::BenchOptions {
        capture: args.bench.clone().unwrap_or_else(|| usage("--bench needs <capture.jsonl>")),
        cadence: args.bench_cadence,
        scroll: args.bench_scroll,
        frames: args.bench_frames,
        out: args.bench_out.clone(),
        open_turn: args.bench_open_turn,
    };
    let command = std::env::args().collect::<Vec<_>>().join(" ");
    let (workspace, provider) = (
        args.workspace.to_string_lossy().into_owned(),
        args.provider.clone(),
    );
    // The shell branch rebuilds these into the `Harness` boot below.
    let (bench_bare, shell_args) = (args.bench_bare, args.clone());
    gpui_kit::application().with_assets(crate::mascot::BaazAssets).run(move |cx| {
        aui::init(theme.unwrap_or_default(), cx);
        crate::providers::name_marks();
        // The window preferences, read once into their gpui global.
        crate::layout::Layout::init(cx);
        crate::settings::boot_type(cx);
        // Same reduced-motion hold as the shell boot: a deterministic bench
        // measures stable numbers.
        if crate::runtime::captures() {
            cx.set_reduce_motion(true);
        }
        app::bind_keys(cx);
        app::set_menus(cx);

        let bounds = Bounds::new(gpui::point(px(0.0), px(0.0)), size(px(WINDOW_W), px(WINDOW_H)));
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(WINDOW_MIN_W), px(WINDOW_H))),
            titlebar: Some(TitlebarOptions {
                title: Some("Baaz".into()),
                // The sidebar header reserves the native lights' footprint;
                // this centres them in the header row at every density.
                traffic_light_position: Some(aui::shell::traffic_light_position(cx)),
                ..TitleBar::window_options().titlebar.unwrap_or_default()
            }),
            ..TitleBar::window_options()
        };
        // The window and the seed the driver streams into: the transcript
        // alone behind `--bench-bare`, else the normal shell with its
        // replayed session active — the same boot shape as `--replay`, but
        // the view opens in bench-replay state for the driver to stream
        // into, so `bench-draw` covers the whole shell.
        let (handle, seed) = if bench_bare {
            let stashed: std::rc::Rc<std::cell::RefCell<Option<gpui::Entity<bench::BenchRoot>>>> =
                std::rc::Rc::new(std::cell::RefCell::new(None));
            let capture_stash = stashed.clone();
            let handle = cx
                .open_window(options, |window, cx| {
                    let view = cx.new(|cx| bench::BenchRoot::new(workspace.clone(), provider.clone(), window, cx));
                    capture_stash.borrow_mut().replace(view.clone());
                    cx.new(|cx| Root::new(view, window, cx))
                })
                .expect("open the bench window");
            let Some(root) = stashed.borrow().clone() else {
                eprintln!("bench: the window closed before the run started");
                return;
            };
            (handle, bench::BenchSeed::Bare(root))
        } else {
            let mut shell_args = shell_args;
            // A bench run is its own mode: it streams rather than replaying,
            // so the capture rides the replay lane (the signed-in shell, no
            // child) while `bench_shell` holds the fold for the driver.
            shell_args.bench = None;
            shell_args.replay = Some(opts.capture.clone());
            shell_args.bench_shell = true;
            let stashed: std::rc::Rc<std::cell::RefCell<Option<gpui::Entity<app::Harness>>>> =
                std::rc::Rc::new(std::cell::RefCell::new(None));
            let capture_stash = stashed.clone();
            let capture = crate::runtime::CaptureToken::default();
            let handle = cx
                .open_window(options, move |window, cx| {
                    let view = cx.new(|cx| app::Harness::new(shell_args.clone(), capture.clone(), window, cx));
                    capture_stash.borrow_mut().replace(view.clone());
                    cx.new(|cx| Root::new(view, window, cx))
                })
                .expect("open the bench window");
            let Some(baaz) = stashed.borrow().clone() else {
                eprintln!("bench: the window closed before the run started");
                return;
            };
            (handle, bench::BenchSeed::Shell(baaz))
        };
        handle
            .update(cx, |_, window, cx| {
                window.on_window_should_close(cx, |_, _| {
                    // T1: the close path never sleeps on the main thread —
                    // signal only, no probe wait.
                    crate::tier::cleanup_probes_for_close();
                    true
                });
            })
            .ok();
        cx.on_app_quit(|_| async {
            crate::tier::cleanup_probes();
            crate::browser::cleanup_screenshots();
            crate::store::remove_capture_state();
        })
        .detach();
        bench::run(handle, seed, opts, command, cx);
    });
}

/// `~` at the start of a path, the one expansion a shell would have done.
fn shellexpand(path: &str) -> String {
    std::env::var_os("HOME")
        .and_then(|home| crate::layout::expand_tilde(path, std::path::Path::new(&home)))
        .map_or_else(|| path.to_owned(), |path| path.to_string_lossy().into_owned())
}

/// Open the shell window: the one function that builds it, shared by the boot
/// below and by `on_reopen`.
///
/// Closing the window hides the app instead of removing the window — the
/// window and the `muse serve` child survive, so Cmd-Tab and the Dock bring
/// the same session back. Quitting still goes through the app-quit hook, and
/// `--screenshot` runs quit themselves through [`shot::capture_and_quit`].
fn open_shell_window(args: &Args, keymap_warnings: Vec<String>, cx: &mut App) -> (WindowHandle<Root>, crate::runtime::CaptureToken) {
    let bounds = match args.screenshot {
        // A capture renders at the display's top-left, away from the
        // pointer, so no hover state leaks into the PNG.
        Some(_) => Bounds::new(gpui::point(px(0.0), px(0.0)), size(px(WINDOW_W), px(WINDOW_H))),
        None => {
            // `BAAZ_WINDOW_SIZE=<w>x<h>`: a check run at another size (the
            // driving bar in a narrow window, R3). Unset: the usual window.
            let (w, h) = std::env::var("BAAZ_WINDOW_SIZE")
                .ok()
                .and_then(|v| v.split_once('x').and_then(|(w, h)| Some((w.parse::<f32>().ok()?, h.parse::<f32>().ok()?))))
                .unwrap_or((WINDOW_W, WINDOW_H));
            Bounds::centered(None, size(px(w.max(WINDOW_MIN_W)), px(h.max(WINDOW_MIN_H))), cx)
        }
    };
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        window_min_size: Some(size(px(WINDOW_MIN_W), px(WINDOW_MIN_H))),
        titlebar: Some(TitlebarOptions {
            title: Some("Baaz".into()),
            // The sidebar header reserves the native lights' footprint;
            // this centres them in the header row at every density.
            traffic_light_position: Some(aui::shell::traffic_light_position(cx)),
            ..TitleBar::window_options().titlebar.unwrap_or_default()
        }),
        ..TitleBar::window_options()
    };
    // One token per window: the capture's waits are this window's, not the
    // process's (finding `support-16`).
    let capture = crate::runtime::CaptureToken::default();
    let handle = cx
        .open_window(options, {
            let capture = capture.clone();
            let args = args.clone();
            move |window, cx| {
                let view = cx.new(|cx| app::Harness::new(args.clone(), capture.clone(), window, cx));
                view.read(cx).overlays.clone().update(cx, |overlays, cx| overlays.keymap_warnings(keymap_warnings, cx));
                // The Chromium key router installs here, where the window is
                // created — before any page can take the keyboard — not
                // where `cef_backend` first builds a page. The install is
                // once per process; repeat windows are no-ops.
                #[cfg(feature = "cef")]
                view.update(cx, |this, cx| this.install_cef_key_router(window, cx));
                cx.new(|cx| Root::new(view, window, cx))
            }
        })
        .expect("open Baaz window");
    // Closing the window — or quitting the app — with a tier probe still
    // driving the `muse` TUI would orphan it, the way quitting
    // mid-screenshot once did: the child is its own session leader, so
    // the `Pty` drop that would SIGKILL it never runs. The red dot hides the
    // app instead of removing the window. T1: nothing in the close path may
    // sleep on the main thread, so the close hook only signals the live
    // probes and never waits — the app keeps running, and the probe thread
    // reaps its own child. Only the app-quit hook below keeps a bounded
    // wait. macOS does not quit when the last window closes, and the Dock
    // icon and Cmd-Tab re-activate the hidden window (or `on_reopen`
    // rebuilds it above).
    handle
        .update(cx, |_, window, cx| {
            window.on_window_should_close(cx, |_, cx| {
                crate::tier::cleanup_probes_for_close();
                // B7fix2: the red dot hides the app rather than quitting,
                // but up to 750 ms of debounced pane state still lands
                // first — the hidden window must come back to its pane.
                for any in cx.windows() {
                    let _ = any
                        .downcast::<Root>()
                        .and_then(|handle| {
                            handle
                                .update(cx, |root, _, cx| {
                                    root.view()
                                        .clone()
                                        .downcast::<crate::app::Harness>()
                                        .map(|harness| {
                                            harness.update(cx, |this, _| this.flush_stores())
                                        })
                                        .unwrap_or(())
                                })
                                .ok()
                        });
                }
                cx.hide();
                false
            });
        })
        .ok();
    (handle, capture)
}

fn prepare_state(dir: &std::path::Path) -> Option<PathBuf> {
    baaz_core::state::prepare(dir).unwrap_or_else(|e| {
        eprintln!("Cannot prepare state at {}: {e}", dir.display());
        std::process::exit(1);
    })
}

fn main() {
    // docs/85 12.2: Claude Code's PostToolUse hook runs as this binary,
    // once per tool call: answer and leave before anything else starts.
    {
        let args: Vec<String> = std::env::args().skip(1).collect();
        if args.first().map(String::as_str) == Some("--tool-output-hook") {
            baaz_core::providers::run_tool_output_hook(&args[1..]);
            return;
        }
        // docs/90 11.8: and its PreToolUse hook, before a command that may
        // push or install.
        if args.first().map(String::as_str) == Some(baaz_core::providers::BEFORE_COMMAND_HOOK) {
            baaz_core::providers::run_before_command_hook();
            return;
        }
    }
    crate::log::boot_init();
    crate::log::boot_mark("process-start");
    // `--perf-store <dir>`: the per-turn store budgets (docs/51 step M),
    // headless and offline; prints one JSON line and exits.
    {
        let mut argv = std::env::args().skip(1);
        match argv.next().as_deref() {
            #[cfg(feature = "probe")]
            Some("--perf-store") => {
                let dir =
                    argv.next().map(PathBuf::from).unwrap_or_else(|| std::env::temp_dir().join("baaz-perf-store"));
                if let Some(archive) = prepare_state(&dir) {
                    eprintln!("kept previous state in {}", archive.display());
                }
                perf_budget::run(&dir);
                return;
            }
            // `--perf-turn`: the per-turn UI-thread budgets (docs/51 §10),
            // headless on gpui's test platform; one JSON line, then exit.
            #[cfg(feature = "probe")]
            Some("--perf-turn") => {
                perf_turn::run();
                return;
            }
            // `--sweep-clones`: one clone sweep with no grace, for check scripts'
            // exit traps (docs/74 §1). Prints what it did.
            Some("--sweep-clones") => {
                println!("{:?}", browser::clone_sweep::sweep_own(std::time::Duration::ZERO));
                return;
            }
            // `--import-dry-run`: the P7 scan and plan over the owner's
            // homes (or `BAAZ_IMPORT_OWNER_HOME`), read-only — nothing is
            // written, not even Baaz's state dir. One JSON object on stdout.
            Some("--import-dry-run") => {
                import::print_dry_run();
                return;
            }
            _ => {}
        }
    }
    // A capture's environment in a build with no probe: refuse it, loudly,
    // rather than run the person's app against a capture's expectations.
    #[cfg(not(feature = "probe"))]
    if std::env::var_os("BAAZ_DETERMINISTIC").is_some_and(|value| value == "1") {
        usage("BAAZ_DETERMINISTIC=1 is a probe run, and this build has no probe");
    }
    let args = parse_args();
    // The runtime this process runs against (state dir, clock, provider
    // source, browser backend, capture hooks), decided once before anything
    // reads state.
    crate::runtime::install(crate::runtime::Runtime::new(
        crate::runtime::Lanes::scripted_if(args.offline || args.replay.is_some()),
        args.screenshot.is_some(),
        args.scripted_project_boot(),
    ));
    let archive = prepare_state(&crate::store::support_dir());
    // Every `baaz_log!` line also lands in `<state dir>/logs/baaz.log`: a
    // Finder launch has no stderr anyone reads (the 2026-10-31 hang left
    // nothing behind).
    crate::log::init_file_log(&crate::store::support_dir());
    if let Some(archive) = archive {
        crate::baaz_log!("kept previous state in {}", archive.display());
    }
    crate::log::init_forward();
    // A panic leaves a report in `<state>/crashes/` (docs/82 9.5); nothing
    // is ever sent.
    baaz_core::crash::install_panic_hook(crate::store::support_dir());
    // One Baaz per state directory (docs/81 B D-4): a second launch on the
    // same directory brings the first forward and leaves, before it reads or
    // writes any store. `--print-tier` and `--bench` write no store and are
    // meant to run beside a live window, so they skip the lock.
    let _instance = {
        let argv: Vec<String> = std::env::args().collect();
        let side_tool = argv.iter().any(|arg| arg == "--print-tier" || arg == "--bench");
        if side_tool {
            None
        } else {
            match crate::instance::acquire(&crate::store::support_dir()) {
                Ok(crate::instance::Acquire::Owned(lock)) => {
                    // The pid ledger (docs/81 B PM-2): every provider child
                    // from here on is recorded in `<state>/run/`, and what a
                    // Baaz that died left there is ended — only children
                    // proven its own (pid and start time), only of an owner
                    // that is gone. Before any child spawns; the sweep runs
                    // on its own thread.
                    provider::runtime::ledger::launch(&crate::store::support_dir().join("run"), |swept| match swept {
                        Ok(swept) if swept.ended.is_empty() => {}
                        Ok(swept) => crate::baaz_log!("ended {} child(ren) a previous Baaz left running: {:?}", swept.ended.len(), swept.ended),
                        Err(error) => crate::baaz_log!("the pid ledger sweep failed: {error}"),
                    });
                    Some(lock)
                }
                Ok(crate::instance::Acquire::HeldBy(pid)) => {
                    let shown = pid.is_some_and(crate::instance::bring_forward);
                    crate::baaz_log!(
                        "another Baaz (pid {}) already uses {}; {}",
                        pid.map(|pid| pid.to_string()).unwrap_or_else(|| "unknown".into()),
                        crate::store::support_dir().display(),
                        if shown { "brought it forward" } else { "could not bring it forward" }
                    );
                    return;
                }
                Err(error) => {
                    crate::baaz_log!("instance lock failed ({error}); running without it");
                    None
                }
            }
        }
    };
    // The Chromium page engine, when the bundle carries it (docs/25 §2):
    // mapped before anything else allocates in earnest, initialised lazily on
    // the first page. Without it the browser pane stays on WKWebView.
    #[cfg(feature = "cef")]
    if aui_cef::preload() {
        let dir = crate::store::support_dir().join("Browser");
        aui_cef::configure(aui_cef::Config {
            cache_dir: dir.join("Chromium"),
            // Ad-hoc signed builds re-prompt for the keychain item on every
            // re-sign; a signed release sets BAAZ_CEF_KEYCHAIN.
            mock_keychain: std::env::var_os("BAAZ_CEF_KEYCHAIN").is_none(),
            log_file: Some(dir.join("cef.log")),
        });
        // What clearing the sessions' sign-ins left behind, before Chromium
        // starts (docs/90 12.7).
        std::thread::spawn(|| baaz_browser_core::signins::sweep_sessions(&baaz_browser_core::signins::root()));
        // B2a-H6: downloads land in the Settings → Browser folder
        // (`~/Downloads` until the person chooses one).
        aui_cef::CefBackend::set_download_dir(crate::layout::browser_download_dir(&crate::layout::read()));
        crate::log::boot_mark("cef-loaded");
        // Clones left by runs that died (docs/74 §1). Only a bundle that
        // carries Chromium can make one.
        crate::browser::clone_sweep::sweep_in_background();
    }
    crate::store::sweep_dead_capture_states();
    // The provider status service (Y4): read the cache, log the statuses,
    // and probe every backend in the background — never gating the window.
    crate::provider_status::boot();
    // The billing probe with no window: it drives the `muse` TUI in a pty,
    // prints the plan and leaves. Nothing here needs gpui.
    if args.print_tier {
        tier::print_and_exit(&args.program);
    }
    // The bench is its own window (one replayed session, streamed): it never
    // reaches the shell below.
    #[cfg(feature = "probe")]
    if args.bench.is_some() {
        run_bench(args);
        return;
    }
    let theme = args.theme;
    #[cfg(feature = "probe")]
    let (screenshot, delay) = (args.screenshot.clone(), args.delay);
    // A `shell:` step raises a real approval over a live wire, which does not
    // land inside a fixed delay (finding F9).
    #[cfg(feature = "probe")]
    let waits = shot::CaptureWaits {
        steps: !args.steps.is_empty(),
        approval: args.steps.iter().any(|step| step.starts_with("shell:")),
        // A replay runs no agent process: no child for the quit to orphan,
        // and no frame that will ever end its turn.
        turns: args.replay.is_none(),
    };
    // 1. The asset source first: the harness's mascot PNGs, then `aui-icons`
    // over gpui-kit's set (see `crate::mascot`).
    let app = gpui_kit::application().with_assets(crate::mascot::BaazAssets);
    // The Dock icon and Cmd-Tab after every window is gone: re-activate
    // the surviving window, or rebuild it through the same function if it
    // was removed some other way. `--screenshot` runs and `--bench` quit
    // themselves and never reach here.
    let reopen_args = args.clone();
    app.on_reopen(move |cx| {
        if cx.windows().is_empty() {
            let _ = open_shell_window(&reopen_args, Vec::new(), cx);
        } else {
            cx.activate(true);
        }
    });
    // Links from other apps (B2a-H7): the callback owns no window, so
    // it parks the URLs and kicks a foreground drain — the shell also
    // drains them on its next frame into person tabs (or waits for
    // sign-in first). Never changes the default.
    app.on_open_urls(|urls| {
        crate::external_urls::enqueue_external_urls(urls);
        crate::external_urls::kick_external_drain();
    });
    app.run(move |cx| {
        crate::log::boot_mark("app-running");
        // 1b. The window preferences (`layout.json`), read once into their
        // gpui global: the theme, the type scale and the window all read it.
        crate::layout::Layout::init(cx);
        // 2. One call does gpui_kit::init, the fonts, the themes and the keymap.
        aui::init(crate::settings::boot_theme(theme, cx), cx);
        cx.set_global(aui_webview::AddressResolver(crate::browser::toolbar::typed_url));
        // 2b. Every provider mark carries its provider's own label.
        crate::providers::name_marks();
        crate::settings::boot_type(cx);
        crate::log::boot_mark("aui-init-done");
        // A deterministic capture holds the platform's reduced-motion switch:
        // every motion primitive (loops, tweens, presence, springs, the
        // streaming caret) resolves to its resting state, so spinners and
        // shimmers with no `at_rest` of their own still paint one frame.
        if crate::runtime::captures() {
            cx.set_reduce_motion(true);
        }
        // 4. The app's own keys, then the native menu bar: macOS reads each
        // menu item's shortcut from the keymap, so the menus come second.
        let keymap_warnings = app::bind_keys(cx);
        app::set_menus(cx);

        crate::log::boot_mark("window-open-requested");
        let (handle, capture) = open_shell_window(&args, keymap_warnings, cx);
        // The `on_open_urls` kick above schedules its drain on the
        // foreground executor, which needs the running app.
        crate::external_urls::note_shell_app(cx.to_async());
        crate::log::boot_mark("window-shown");
        // The stall watchdog (writes to `logs/` when the UI thread goes
        // quiet past 500 ms). Not for deterministic captures: their shots
        // never need it and a capture's own startup would only add noise.
        if !crate::runtime::captures() {
            crate::watchdog::start(crate::store::support_dir().join("logs"), cx);
        }
        // The frame that actually reached the screen, not the request for it.
        if let Some(window) = cx.windows().first() {
            let _ = window.update(cx, |_, window, _| {
                window.on_next_frame(|_, _| crate::log::boot_mark("first-frame"));
            });
        }
        // Chromium starts outside any gpui update, so the first browser page
        // finds it ready (B1a, live): at once when the restored layout shows
        // a page, otherwise a second after the window is up — its ~180 ms
        // main-thread init (spike S1) then never sits between launch and the
        // first frames (perf audit 2026-10-16).
        #[cfg(feature = "cef")]
        {
            let restored = crate::layout::Layout::get(cx);
            let page_on_screen = restored.mode == crate::layout::Mode::Browse
                || (restored.right_open && crate::layout::right_kind(restored) == crate::layout::RightKind::Browser);
            if page_on_screen {
                aui_cef::warm_up_soon();
            } else {
                cx.spawn(async move |cx| {
                    cx.background_executor().timer(std::time::Duration::from_secs(1)).await;
                    aui_cef::warm_up_soon();
                })
                .detach();
            }
        }
        crate::quit_signals::watch(cx);
        cx.on_app_quit(|cx| {
            // B7fix2: a quit that bypasses the menu's `QuitApp` (the Dock,
            // a signal-driven quit) still lands pending pane state first.
            for any in cx.windows() {
                let _ = any
                    .downcast::<Root>()
                    .and_then(|handle| {
                        handle
                            .update(cx, |root, _, cx| {
                                root.view()
                                    .clone()
                                    .downcast::<crate::app::Harness>()
                                    .map(|harness| {
                                        harness.update(cx, |this, cx| {
                                            // A quit that bypasses
                                            // `QuitApp` (a Quit AppleEvent,
                                            // the Dock, the terminal-quit
                                            // dialog's `cx.quit()`) must
                                            // hang up every provider child
                                            // too: the process exits without
                                            // dropping the views, and an
                                            // orphaned `claude` ran its turn
                                            // on for 9 minutes with every
                                            // permission ask failing on its
                                            // closed stdin (2026-10-15).
                                            // A goal's time and tokens, before
                                            // its turn is cut (docs/90 11.8).
                                            this.save_goals_at_quit(cx);
                                            this.keep_drafts_at_quit(cx);
                                            this.shutdown_provider_views(cx);
                                            // R4: the Peek's page belongs to no
                                            // tab; close it while Chromium still
                                            // runs (a quit with a Peek open
                                            // SIGSEGV'd in shutdown, 11 Nov).
                                            this.browser.update(cx, |browser, cx| browser.close_peek(cx));
                                            this.flush_stores();
                                            this.browser.update(cx, |browser, cx| browser.flush_at_quit(cx));
                                            crate::layout::Layout::save(cx);
                                            // The JSON stores write off the UI thread: land them.
                                            baaz_core::store::flush_all();
                                            // Closed terminal tabs finish shutting their shells down.
                                            crate::terminal::host::finish_closing();
                                            // The process exits without
                                            // dropping the window, so the
                                            // tool socket is removed here.
                                            this.terminal_service.shut_down();
                                            // A clean quit: the database's
                                            // open marker goes (docs/85 11.4).
                                            baaz_core::db::mark_clean_exit();
                                        })
                                    })
                                    .unwrap_or(())
                            })
                            .ok()
                    });
            }
            // Pages close and Chromium shuts down before the process goes.
            #[cfg(feature = "cef")]
            let closed = aui_cef::shutdown(std::time::Duration::from_secs(3));
            crate::tier::cleanup_probes();
            crate::browser::cleanup_screenshots();
            crate::store::remove_capture_state();
            // Pages that would not close: everything is saved, and returning
            // into Chromium's own teardown crashes (docs/90 F-276).
            #[cfg(feature = "cef")]
            if !closed {
                // SAFETY: ends the process, running nothing more.
                unsafe { libc::_exit(0) };
            }
            async {}
        })
        .detach();
        #[cfg(feature = "probe")]
        if let Some(path) = screenshot {
            shot::capture_and_quit(handle, path, delay, waits, capture, cx);
            return;
        }
        #[cfg(not(feature = "probe"))]
        let _ = (handle, capture);
        cx.activate(true);
    });
}
