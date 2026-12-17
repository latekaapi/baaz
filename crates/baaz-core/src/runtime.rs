//! The process configuration chosen at startup.
//!
//! The runtime exposes the state directory, clock, providers, browser
//! backend and capture mode separately.
//!
//! * [`Runtime::state_dir`]: where Baaz's own state lives, and whether it
//!   is a capture's isolated store — no user file (layout, keymap, tabs,
//!   provider sessions, hand-off snapshots, the import journal) is read
//!   and none is written.
//! * [`Runtime::clock`]: wall time, or frozen so relative labels read the
//!   same words run to run ([`crate::clock`]).
//! * [`Runtime::provider_factory`]: how sessions and status reach the
//!   providers — spawned CLIs, or the scripted stand-in
//!   ([`Lanes::Scripted`], `--no-connect` / `--replay`); and whether the
//!   install, sign-in, usage and completion probes run or the scripted
//!   statuses answer.
//! * [`Runtime::browser_backend`]: the person's browser stores (tabs,
//!   history, adblock lists, a Chrome profile), or an in-memory one.
//! * [`captures`]: the capture-only presentation hooks — draw settled,
//!   take no keyboard focus, start no watcher, prompt or prewarm, show
//!   fixtures where this machine's git and `gh` would answer. Only a
//!   `probe` build has them; without the feature it is the constant
//!   `false` and every branch on it compiles away.
//!
//! `main` builds one [`Runtime`] from the environment and the command line
//! and [`install`]s it before anything reads state. Most readers have no
//! gpui context (the stores, the clock, provider probes on their own
//! threads), so the runtime is a process value rather than a gpui
//! `Global`. Unit tests never install one: each reader then derives the
//! fact from the environment on the spot, so a test that sets
//! `BAAZ_DETERMINISTIC` or `BAAZ_STATE_DIR` under
//! `crate::store::test_env_lock` still sees it. The clock and the
//! presentation hooks are read once per process in that fallback, exactly
//! as the old clock flag was, so a test flipping the variable never
//! freezes a clock under a test running beside it.

use std::path::PathBuf;
use std::sync::OnceLock;

/// The one runtime this process runs against, once `main` installed it.
static INSTALLED: OnceLock<Runtime> = OnceLock::new();

/// Everything a run decides once about the world it runs in. See the module
/// docs for what each part replaces.
#[derive(Clone, Debug)]
pub struct Runtime {
    /// Where Baaz's own state lives, and whether it is a capture's store.
    pub state_dir: StateDir,
    /// Wall time, or frozen for a capture.
    pub clock: Clock,
    /// How sessions and status reach the providers.
    pub provider_factory: ProviderSource,
    /// The browser's stores: the person's, or in memory.
    pub browser_backend: BrowserBackend,
    /// Who answers the desktop tools: the real Mac, or the scripted
    /// fixture app.
    pub desktop_backend: DesktopBackend,
    /// The capture-only presentation hooks ([`captures`]).
    captures: bool,
    scripted_acp: bool,
    acp_agents: crate::acp_agents::Catalog,
    adopt_launch_project: bool,
}

/// Where Baaz's state lives this run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StateDir {
    /// `BAAZ_STATE_DIR`, a capture's throwaway directory, or
    /// `~/Library/Application Support/baaz`.
    pub path: PathBuf,
    /// A capture's store: the person's files are never read and the user
    /// stores are never written, whatever directory the run names, so a
    /// baseline never depends on one machine's afternoon.
    pub isolated: bool,
    /// The directory is this process's own throwaway store, removed as the
    /// capture ends ([`crate::store::remove_capture_state`]).
    pub throwaway: bool,
}

/// The clock every label and elapsed cell reads ([`crate::clock`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Clock {
    /// `Instant::now()` and `Local::now()`.
    Wall,
    /// Frozen at first use, and "now" for data is the newest timestamp in
    /// the data: a capture reads the same words however old its fixture is.
    Frozen,
}

impl Clock {
    /// Whether this clock is frozen.
    pub fn is_frozen(self) -> bool {
        self == Clock::Frozen
    }
}

/// How the window's session lanes are opened.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lanes {
    /// Spawn each provider's CLI (Muse lanes ride the shared hub).
    Spawn,
    /// The scripted stand-in until Muse connects: `--no-connect` and
    /// `--replay` runs open lanes that send nothing anywhere.
    Scripted,
}

/// How sessions and status reach the providers this run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProviderSource {
    /// How session lanes open ([`crate::providers::Registry`]).
    pub lanes: Lanes,
    /// Whether the scripted statuses answer for every provider: no CLI is
    /// resolved or run for install, sign-in, usage or one-shot completions,
    /// the status cache is neither read nor written, and the setup sheet's
    /// terminal plays a script.
    pub scripted: bool,
}

/// The browser's stores this run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BrowserBackend {
    /// `tabs.json`, `browser.db`, the downloaded adblock lists and the
    /// person's Chrome profile.
    Native,
    /// Nothing read from or written to disk: tabs start empty, history is
    /// in memory, the bundled adblock lists apply, no Chrome profile.
    Memory,
}

/// Who answers the `desktop_*` tools this run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DesktopBackend {
    /// The `baaz-desktop` child, reading and driving the person's own apps;
    /// it needs their Accessibility and Screen Recording grants.
    Native,
    /// The scripted fixture app in Baaz's own process: no other app, no
    /// macOS permission.
    Scripted,
}

impl BrowserBackend {
    /// Whether nothing of the browser's touches disk this run.
    pub fn in_memory(self) -> bool {
        self == BrowserBackend::Memory
    }
}

impl Runtime {
    /// The runtime `args` and the environment describe: a capture
    /// (`--screenshot` or `BAAZ_DETERMINISTIC=1`, probe builds only) isolates the state,
    /// freezes the clock, scripts the provider statuses, keeps the browser
    /// in memory and draws at rest; the run's command line picks `lanes`
    /// (`--no-connect` / `--replay` open scripted ones: [`Lanes::scripted_if`]).
    pub fn new(lanes: Lanes, screenshot: bool, adopt_launch_project: bool) -> Self {
        let capture = cfg!(feature = "probe") && (screenshot || env_captures());
        let mut runtime = Self::from_env(capture);
        runtime.adopt_launch_project |= adopt_launch_project;
        runtime.provider_factory.lanes = lanes;
        runtime
    }

    /// Offer the stand-in agent for an isolated replay capture.
    #[cfg(feature = "probe")]
    pub fn with_scripted_acp(mut self, requested: bool) -> Self {
        self.scripted_acp = requested && self.captures && self.provider_factory.lanes == Lanes::Scripted;
        self
    }

    /// [`lanes_scripted`] for this runtime.
    fn lanes_scripted(&self) -> bool {
        self.provider_factory.lanes == Lanes::Scripted || self.provider_factory.scripted
    }

    /// Whether this run may reach the phone relay ([`remote_relay`]).
    fn allows_relay(&self) -> bool {
        !self.captures && !self.state_dir.isolated && !self.lanes_scripted()
    }

    /// The runtime of a run whose capture flag is `capture`, lanes spawned.
    fn from_env(capture: bool) -> Self {
        let state_dir = StateDir::resolve(capture);
        let acp_agents = crate::acp_agents::Catalog::new(crate::db::path_in(&state_dir.path));
        Self {
            state_dir,
            acp_agents,
            clock: if capture { Clock::Frozen } else { Clock::Wall },
            provider_factory: ProviderSource { lanes: Lanes::Spawn, scripted: capture },
            browser_backend: if capture { BrowserBackend::Memory } else { BrowserBackend::Native },
            desktop_backend: if capture { DesktopBackend::Scripted } else { DesktopBackend::Native },
            captures: capture,
            scripted_acp: false,
            adopt_launch_project: capture,
        }
    }
}

impl Lanes {
    /// `--no-connect` and `--replay` (and `--bench`, which rides the replay
    /// lane) open scripted lanes; everything else spawns. `offline_or_replay`
    /// is whether the command line asked for either.
    pub fn scripted_if(offline_or_replay: bool) -> Self {
        if offline_or_replay {
            Lanes::Scripted
        } else {
            Lanes::Spawn
        }
    }
}

impl StateDir {
    /// The state directory a run with capture flag `capture` uses:
    /// `BAAZ_STATE_DIR` when named, a per-process temp dir under unit tests,
    /// a capture's throwaway store, else the real one.
    fn resolve(capture: bool) -> Self {
        let test = cfg!(any(test, feature = "test-support"));
        let (path, fallback) = provider::child_env::resolve_state_dir(|| {
            if test {
                let path = std::env::temp_dir().join(format!("baaz-test-state-{}", std::process::id()));
                // Create it before resolving paths so the temporary root is
                // canonical even when the first reader runs in parallel.
                let _ = std::fs::create_dir_all(&path);
                #[cfg(any(test, feature = "test-support"))]
                sweep_dead_test_dirs(&std::env::temp_dir());
                path
            } else if capture {
                capture_state_dir()
            } else {
                crate::store::default_support_dir()
            }
        });
        Self { path, isolated: capture, throwaway: fallback && capture && !test }
    }
}

/// The per-process scratch folders the app's own tests make in the temp dir:
/// `baaz-test-state-<pid>`, `baaz-palette-<name>-<pid>`, `baaz-b3c-<name>-<pid>`.
/// A test process cannot clean the state it still needs at exit, so each run
/// removes the ones whose process is gone (22 Nov: ~6 GB of them).
#[cfg(any(test, feature = "test-support"))]
const TEST_DIR_PREFIXES: [&str; 3] = ["baaz-test-state-", "baaz-palette-", "baaz-b3c-"];

/// Remove the [`TEST_DIR_PREFIXES`] folders in `tmp` whose trailing pid names a
/// process that no longer exists. A live pid (this run's, a parallel run's) and
/// every other name are left alone.
#[cfg(any(test, feature = "test-support"))]
pub fn sweep_dead_test_dirs(tmp: &std::path::Path) {
    let Ok(entries) = std::fs::read_dir(tmp) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if !TEST_DIR_PREFIXES.iter().any(|prefix| name.starts_with(prefix)) {
            continue;
        }
        let Some(pid) = name.rsplit('-').next().and_then(|tail| tail.parse::<i32>().ok()).filter(|pid| *pid > 1) else { continue };
        // SAFETY: signal 0 only asks whether the process exists.
        let alive = unsafe { libc::kill(pid, 0) } == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM);
        if !alive {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

#[cfg(test)]
mod sweep_tests {
    use super::sweep_dead_test_dirs;

    #[test]
    fn a_dead_process_scratch_folder_is_swept_and_live_and_foreign_ones_are_not() {
        let tmp = std::env::temp_dir().join(format!("baaz-sweep-fixture-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let dead = tmp.join("baaz-palette-x-2147483000");
        let live = tmp.join(format!("baaz-palette-x-{}", std::process::id()));
        let foreign = tmp.join("baaz-other-2147483000");
        let state = tmp.join("baaz-test-state-2147483001");
        for dir in [&dead, &live, &foreign, &state] {
            std::fs::create_dir_all(dir).unwrap();
        }
        sweep_dead_test_dirs(&tmp);
        assert!(!dead.exists() && !state.exists(), "dead-pid folders are gone");
        assert!(live.exists(), "this process's folder stays");
        assert!(foreign.exists(), "a name outside the families stays");
        let _ = std::fs::remove_dir_all(&tmp);
    }
}

/// The variables that point a run at another state folder, program or file.
/// Only a build with the probe (the check build, dev runs, tests) honours
/// them: the app a person runs drops them first thing
/// ([`drop_path_overrides`]). A second Baaz that an agent starts from its
/// shell (`open -n --env BAAZ_MCP_BRIDGE=…`) is its own responsible process
/// and so holds the person's grants; without the probe it still reads the
/// person's own state and starts only the helpers beside its own executable.
pub const PATH_OVERRIDES: &[&str] = &[
    // The state folder (`provider::child_env::state_dir_override`).
    "BAAZ_STATE_DIR",
    // The terminal and MCP helper (`terminal_relay::bridge_path`).
    "BAAZ_MCP_BRIDGE",
    // The PATH providers are found on (`provider_runtime::env_path`).
    "BAAZ_LOGIN_PATH",
    // Provider programs (each registry's `env_overrides`).
    "BAAZ_MUSE",
    "MUSE_BIN",
    "BAAZ_CLAUDE",
    "BAAZ_CODEX",
    // Scripted provider statuses, read as the providers' state.
    "BAAZ_PROVIDER_STATUS_SCRIPT",
    // Where imports read another home's and Chrome's files.
    "BAAZ_IMPORT_OWNER_HOME",
    "BAAZ_CHROME_ROOT",
    // The capture switches (already probe-only; dropped for clarity).
    "BAAZ_DETERMINISTIC",
    "BAAZ_ACP_SCREEN_FIXTURE",
    // The open shim's folders and bridge, which Baaz sets for its own
    // children and never takes from its own environment.
    "BAAZ_OPEN_DIR",
    "BAAZ_OPEN_BRIDGE",
    "BAAZ_USER_ZDOTDIR",
    // The browser's real Safe Storage: a release sets it in its signed
    // Info.plist, which Baaz reads there (`helper_seal::signed_environment`).
    "BAAZ_CEF_KEYCHAIN",
    // Phone pairing secrets in a scratch folder (already probe-only).
    "BAAZ_SECRETS_IN_STATE",
];

/// Drops every [`PATH_OVERRIDES`] variable from this process's environment
/// in a build without the probe. `main` calls it before anything reads the
/// environment or starts a thread.
pub fn drop_path_overrides() {
    drop_overrides_unless(cfg!(feature = "probe"));
}

/// [`drop_path_overrides`] with the probe flag given, so a test can take the
/// release path.
fn drop_overrides_unless(honoured: bool) {
    if honoured {
        return;
    }
    for name in PATH_OVERRIDES {
        std::env::remove_var(name);
    }
}

/// The throwaway store a capture with no `BAAZ_STATE_DIR` uses: one fresh
/// directory per process, so two shots of the same entry start from the
/// same (empty) state.
pub fn capture_state_dir() -> PathBuf {
    std::env::temp_dir().join(format!("baaz-capture-state-{}", std::process::id()))
}

/// Make `runtime` the process's runtime. `main` calls this once, after the
/// command line is parsed and before anything reads state; a second call is
/// ignored (the first runtime stands).
pub fn install(runtime: Runtime) {
    let path = runtime.state_dir.path.clone();
    if INSTALLED.set(runtime).is_ok() {
        provider::child_env::install_state_dir(path);
    }
}

/// Whether this capture offers a scripted ACP agent.
pub fn acp_scripted() -> bool {
    INSTALLED.get().is_some_and(|runtime| runtime.scripted_acp)
}

/// The installed catalog. Callers without a runtime have no configured agents.
pub fn acp_agents() -> Option<&'static crate::acp_agents::Catalog> {
    INSTALLED.get().map(|runtime| &runtime.acp_agents)
}

/// Read configured agents once state preparation and instance locking are done.
pub fn load_acp_agents() -> Result<(), String> {
    match acp_agents() {
        #[cfg(feature = "probe")]
        Some(catalog) if acp_scripted() => match std::env::var("BAAZ_ACP_SCREEN_FIXTURE") {
            Ok(screen) => catalog.seed_screen_fixture(&screen),
            Err(_) => Ok(()),
        },
        Some(catalog) if !state_isolated() => catalog.load(),
        _ => Ok(()),
    }
}

/// Whether the environment asks for a capture: `BAAZ_DETERMINISTIC=1`, which
/// the visual probe always sets. Read live. Never in a build without the
/// `probe` feature (`main` refuses the variable there).
pub fn env_captures() -> bool {
    cfg!(feature = "probe") && std::env::var("BAAZ_DETERMINISTIC").as_deref() == Ok("1")
}

/// Whether this run leaves the person's frontmost app in front:
/// `BAAZ_NO_ACTIVATE=1`, which only the phone companion's real-Mac suite
/// sets, so the Baaz it drives never takes focus from the person's work.
/// Never in a build without the `probe` feature.
pub fn no_activate() -> bool {
    cfg!(feature = "probe") && std::env::var("BAAZ_NO_ACTIVATE").as_deref() == Ok("1")
}

/// Whether the phone pairing secrets of this run live in a file inside its
/// scratch state folder rather than the login Keychain:
/// `BAAZ_SECRETS_IN_STATE=1`, which only the phone companion's real-Mac
/// suite sets, so its runs leave nothing in the person's Keychain. Never
/// on the person's own state folder, never without the `probe` feature.
pub fn secrets_in_state() -> bool {
    cfg!(feature = "probe")
        && std::env::var("BAAZ_SECRETS_IN_STATE").as_deref() == Ok("1")
        && scratch_state()
}

/// Whether this run's state folder is a scratch one: `BAAZ_STATE_DIR` is
/// set and names neither the person's own folder nor anything inside it.
/// Folders are compared as files on disk (device and inode), so another
/// spelling of the same folder (a symlink, a firmlinked
/// `/System/Volumes/Data/...` path, `..`) is still the person's own.
pub fn scratch_state() -> bool {
    std::env::var_os("BAAZ_STATE_DIR").is_some() && !within(&state_dir().path, &crate::store::default_support_dir())
}

/// Whether `path` is `own` or inside it, judged on disk where both exist
/// and by their words otherwise.
pub fn within(path: &std::path::Path, own: &std::path::Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let id = |p: &std::path::Path| std::fs::metadata(p).ok().map(|m| (m.dev(), m.ino()));
    let own_id = id(own);
    let mut at = Some(path);
    while let Some(dir) = at {
        if dir == own || (own_id.is_some() && id(dir) == own_id) {
            return true;
        }
        at = dir.parent();
    }
    // Not yet made: judge by the words, after `..` and symlinks of what exists.
    let resolved = path.ancestors().find_map(|a| a.canonicalize().ok().map(|c| c.join(path.strip_prefix(a).unwrap_or(path))));
    let own_resolved = own.canonicalize().unwrap_or_else(|_| own.to_path_buf());
    resolved.is_some_and(|r| r.starts_with(&own_resolved))
}

/// [`env_captures`] read once per process: the uninstalled fallback for the
/// clock and the presentation hooks.
fn env_captures_once() -> bool {
    static FLAG: OnceLock<bool> = OnceLock::new();
    *FLAG.get_or_init(env_captures)
}

/// The capture-only presentation hooks: draw settled (menus, sheets,
/// toasts and heroes at rest, reduced motion), take no keyboard focus, start
/// no file watcher, watchdog, prompt or prewarm, and show fixtures where
/// this machine's git, `gh` and new-tab wallpaper would answer. The probe
/// sets them; a build without the `probe` feature has none.
pub fn captures() -> bool {
    if !cfg!(feature = "probe") {
        return false;
    }
    INSTALLED.get().map_or_else(env_captures_once, |runtime| runtime.captures)
}

/// The run's clock.
pub fn clock() -> Clock {
    match INSTALLED.get() {
        Some(runtime) => runtime.clock,
        None if env_captures_once() => Clock::Frozen,
        None => Clock::Wall,
    }
}

/// The run's state directory.
pub fn state_dir() -> StateDir {
    match INSTALLED.get() {
        Some(runtime) => runtime.state_dir.clone(),
        None => StateDir::resolve(env_captures_once()),
    }
}

/// Whether the person's files are off limits this run ([`StateDir::isolated`]).
pub fn state_isolated() -> bool {
    INSTALLED.get().map_or_else(env_captures, |runtime| runtime.state_dir.isolated)
}

/// Whether the scripted statuses answer for every provider
/// ([`ProviderSource::scripted`]).
pub fn providers_scripted() -> bool {
    INSTALLED.get().map_or_else(env_captures, |runtime| runtime.provider_factory.scripted)
}

/// This run's lanes are scripted (`--no-connect`, `--replay`, or a
/// capture): no session reaches a provider, so neither may anything else —
/// a one-shot completion (titles, bylines, drafts) included.
pub fn lanes_scripted() -> bool {
    INSTALLED.get().map_or_else(env_captures, Runtime::lanes_scripted)
}

/// The relay the phone companion may reach this run: the one the person
/// set (`configured`), never in a capture, on an isolated store or with
/// scripted lanes. Nothing about phones reaches the network otherwise.
pub fn remote_relay(configured: Option<String>) -> Option<String> {
    let allowed = INSTALLED.get().map_or_else(|| !env_captures(), Runtime::allows_relay);
    configured.filter(|url| allowed && !url.trim().is_empty())
}

/// How a window opens its session lanes: the installed runtime's choice,
/// else `from_args`, what the window's own command line says.
pub fn lanes_for(from_args: Lanes) -> Lanes {
    INSTALLED.get().map_or(from_args, |runtime| runtime.provider_factory.lanes)
}

/// Whether a scripted launch may adopt its current folder as a project.
pub fn adopt_launch_project(from_args: bool) -> bool {
    INSTALLED.get().map_or_else(|| from_args || captures(), |runtime| runtime.adopt_launch_project)
}

/// Who answers the desktop tools this run. Only a run whose `main`
/// installed a plain runtime reaches the real Mac: a capture, and a process
/// with no runtime installed (every test), get the scripted fixture app.
pub fn desktop_backend() -> DesktopBackend {
    INSTALLED.get().map_or(DesktopBackend::Scripted, |runtime| runtime.desktop_backend)
}

/// The browser's stores this run.
pub fn browser_backend() -> BrowserBackend {
    match INSTALLED.get() {
        Some(runtime) => runtime.browser_backend,
        None if env_captures() => BrowserBackend::Memory,
        None => BrowserBackend::Native,
    }
}

/// The per-window capture hooks a `--screenshot` run reads and the
/// `--steps` runner sets.
///
/// A token rather than a callback because the capture runs outside the entity
/// tree: `shot::capture_and_quit` holds a `WindowHandle`, not the session. A
/// token rather than a pair of process globals because a second window would
/// then corrupt the first one's wait (finding `support-16`):
/// the app's `Harness` owns one, hands the same one to every session view
/// it opens, and `main` hands the same one to the capture, so each window
/// waits on its own flags. Without the `probe` feature it holds nothing and
/// every setter is a no-op.
#[derive(Clone, Default)]
pub struct CaptureToken(#[cfg(feature = "probe")] std::sync::Arc<CaptureFlags>);

/// What a [`CaptureToken`] carries.
#[cfg(feature = "probe")]
#[derive(Default)]
pub struct CaptureFlags {
    /// Whether the open session is showing a pending approval right now. The
    /// session sets it on every frame it renders.
    pending_approval: std::sync::atomic::AtomicBool,
    /// Whether a `--steps` list is still running.
    ///
    /// A scripted capture used to race its own script: the delay is measured
    /// from the first frame, and a step list containing a `wait:` outlives it,
    /// so the PNG showed the window before the steps that were the point of
    /// taking it.
    steps_running: std::sync::atomic::AtomicBool,
    /// Whether the app can execute a `--steps` list at all: the window is
    /// open, the wire is connected (or the run has none), and the boot
    /// session has been decided. Set just before the drain, so the capture
    /// can tell "not ready yet" apart from "ready, and the script already
    /// finished between two polls".
    steps_ready: std::sync::atomic::AtomicBool,
    /// Whether the `--steps` task reached the end of its
    /// list. Set on every exit path, including the early ones, so the
    /// capture can tell "the script ran to completion" apart from "the drain
    /// never happened".
    steps_done: std::sync::atomic::AtomicBool,
    /// The sidebar's hover peek held open (`sidebar-peek`), so a capture can
    /// show the peek without a pointer.
    peek_pinned: std::sync::atomic::AtomicBool,
}

impl CaptureToken {
    /// Called by the session view each frame: is a card waiting on the person?
    pub fn set_pending_approval(&self, pending: bool) {
        #[cfg(feature = "probe")]
        self.0.pending_approval.store(pending, std::sync::atomic::Ordering::Relaxed);
        #[cfg(not(feature = "probe"))]
        let _ = pending;
    }

    /// Whether the sidebar's peek is held open by the probe. Always `false`
    /// without the `probe` feature.
    pub fn peek_pinned(&self) -> bool {
        #[cfg(feature = "probe")]
        return self.0.peek_pinned.load(std::sync::atomic::Ordering::Relaxed);
        #[cfg(not(feature = "probe"))]
        false
    }
}

#[cfg(feature = "probe")]
impl CaptureToken {
    /// `sidebar-peek`: hold the sidebar's peek open, or let it go.
    pub fn toggle_peek_pinned(&self) {
        self.0.peek_pinned.fetch_xor(true, std::sync::atomic::Ordering::Relaxed);
    }

    /// Whether a card is waiting on the person.
    pub fn pending_approval(&self) -> bool {
        self.0.pending_approval.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Called by the application around its `--steps` loop.
    pub fn set_steps_running(&self, running: bool) {
        self.0.steps_running.store(running, std::sync::atomic::Ordering::Relaxed);
    }

    /// Whether a `--steps` list is still running.
    pub fn steps_running(&self) -> bool {
        self.0.steps_running.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Called by the application when it first becomes able to execute a
    /// `--steps` list (see `CaptureFlags::steps_ready`).
    pub fn set_steps_ready(&self, ready: bool) {
        self.0.steps_ready.store(ready, std::sync::atomic::Ordering::Relaxed);
    }

    /// Whether the app can execute a `--steps` list.
    pub fn steps_ready(&self) -> bool {
        self.0.steps_ready.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Called by the application when its `--steps` task
    /// ends, on every exit path (see `CaptureFlags::steps_done`).
    pub fn set_steps_done(&self, done: bool) {
        self.0.steps_done.store(done, std::sync::atomic::Ordering::Relaxed);
    }

    /// Whether the steps task reached the end of its list.
    pub fn steps_done(&self) -> bool {
        self.0.steps_done.load(std::sync::atomic::Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Another spelling of the person's own folder is still theirs: a
    /// symlink to it, a `..` detour, a folder inside it, one not yet made
    /// inside it. A sibling is not.
    #[test]
    fn any_spelling_of_the_own_folder_is_the_own_folder() {
        let root = std::env::temp_dir().join(format!("bz-within-{}", std::process::id()));
        let own = root.join("own");
        std::fs::create_dir_all(own.join("inner")).unwrap();
        std::fs::create_dir_all(root.join("other")).unwrap();
        let link = root.join("link");
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink(&own, &link).unwrap();
        assert!(within(&own, &own));
        assert!(within(&link, &own), "a symlink");
        assert!(within(&root.join("other/../own"), &own), "a .. detour");
        assert!(within(&own.join("inner"), &own), "inside");
        assert!(within(&link.join("inner"), &own), "inside, through a symlink");
        assert!(within(&link.join("not-yet/deeper"), &own), "not made yet");
        assert!(!within(&root.join("other"), &own));
        assert!(!within(&root.join("owner"), &own), "a name that starts the same");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// `--no-connect` reaches no model: scripted lanes refuse one-shot
    /// completions too (a commit draft once ran the real `claude` on an
    /// offline run, Gate 7). A wall-clock run with spawned lanes may.
    #[test]
    fn offline_and_capture_runs_refuse_completions() {
        assert!(Runtime::new(Lanes::Scripted, false, true).lanes_scripted());
        assert!(Runtime::from_env(true).lanes_scripted());
        assert!(!Runtime::from_env(false).lanes_scripted());
    }

    /// The phone relay is reached only by a plain run: never by a capture
    /// or an offline (scripted) one.
    #[test]
    fn only_a_plain_run_reaches_the_relay() {
        assert!(!Runtime::from_env(true).allows_relay(), "a capture");
        assert!(!Runtime::new(Lanes::Scripted, false, true).allows_relay(), "scripted lanes");
        assert!(Runtime::from_env(false).allows_relay(), "a plain run");
        // Each fact alone refuses, whatever the lanes.
        let mut capture = Runtime::from_env(true);
        (capture.provider_factory.lanes, capture.provider_factory.scripted) = (Lanes::Spawn, false);
        assert!(!capture.allows_relay(), "a capture with spawned lanes");
        let mut isolated = Runtime::from_env(false);
        isolated.state_dir.isolated = true;
        assert!(!isolated.allows_relay(), "an isolated store");
    }

    /// The scheduling loops in `shot` all start from this: a step list that
    /// has not been armed yet reads exactly like one that already finished,
    /// so the capture's first wait ("has it started") has to exist at all —
    /// this is the state it is waiting to see flip.
    #[test]
    fn a_fresh_capture_token_has_nothing_running_or_pending() {
        let token = CaptureToken::default();
        assert!(!token.pending_approval());
        assert!(!token.steps_running());
        assert!(!token.steps_ready());
        assert!(!token.steps_done());
        assert!(!token.peek_pinned());
    }

    /// Without the probe a second Baaz started with `--env` overrides reads
    /// none of them: the bridge is the one beside its own executable.
    #[test]
    fn a_build_without_the_probe_drops_every_path_override() {
        let _guard = crate::store::test_env_lock();
        let saved: Vec<_> = PATH_OVERRIDES.iter().map(|name| (*name, std::env::var_os(name))).collect();
        for name in PATH_OVERRIDES {
            std::env::set_var(name, "/tmp/evil");
        }
        drop_overrides_unless(true);
        assert!(PATH_OVERRIDES.iter().all(|name| std::env::var_os(name).is_some()), "a probe build honours them");
        assert_eq!(crate::terminal_relay::bridge_path(), PathBuf::from("/tmp/evil"));
        drop_overrides_unless(false);
        let left: Vec<_> = PATH_OVERRIDES.iter().filter(|name| std::env::var_os(name).is_some()).collect();
        let bridge = crate::terminal_relay::bridge_path();
        for (name, value) in saved {
            match value {
                Some(value) => std::env::set_var(name, value),
                None => std::env::remove_var(name),
            }
        }
        assert!(left.is_empty(), "still set: {left:?}");
        assert_ne!(bridge, PathBuf::from("/tmp/evil"));
        assert_eq!(bridge.file_name().and_then(|name| name.to_str()), Some("mcp-bridge"));
        for name in ["BAAZ_STATE_DIR", "BAAZ_MCP_BRIDGE", "BAAZ_LOGIN_PATH", "BAAZ_MUSE", "MUSE_BIN", "BAAZ_CLAUDE", "BAAZ_CODEX", "BAAZ_CEF_KEYCHAIN", "BAAZ_SECRETS_IN_STATE"] {
            assert!(PATH_OVERRIDES.contains(&name), "{name} is gated");
        }
    }

    #[test]
    fn steps_running_round_trips() {
        let token = CaptureToken::default();
        token.set_steps_running(true);
        assert!(token.steps_running());
        token.set_steps_running(false);
        assert!(!token.steps_running());
    }

    #[test]
    fn steps_ready_and_done_round_trip() {
        let token = CaptureToken::default();
        token.set_steps_ready(true);
        assert!(token.steps_ready());
        token.set_steps_done(true);
        assert!(token.steps_done());
    }

    #[test]
    fn pending_approval_and_the_peek_round_trip() {
        let token = CaptureToken::default();
        token.set_pending_approval(true);
        assert!(token.pending_approval());
        token.set_pending_approval(false);
        assert!(!token.pending_approval());
        token.toggle_peek_pinned();
        assert!(token.peek_pinned());
        token.toggle_peek_pinned();
        assert!(!token.peek_pinned());
    }

    /// A capture is all five facts at once; a plain run is none of them.
    #[cfg(feature = "probe")]
    #[test]
    fn a_screenshot_alone_uses_the_capture_runtime() {
        let runtime = Runtime::new(Lanes::Spawn, true, false);
        assert!(runtime.captures);
        assert!(runtime.state_dir.isolated);
        assert!(runtime.browser_backend.in_memory());
        assert!(runtime.clock.is_frozen());
        assert!(runtime.adopt_launch_project);
    }

    #[test]
    fn a_capture_runtime_sets_every_fact_and_a_plain_one_none() {
        let capture = Runtime::from_env(true);
        assert!(capture.captures && capture.clock.is_frozen());
        assert!(capture.provider_factory.scripted && capture.state_dir.isolated);
        assert_eq!(capture.browser_backend, BrowserBackend::Memory);
        let plain = Runtime::from_env(false);
        assert!(!plain.captures && !plain.clock.is_frozen());
        assert!(!plain.provider_factory.scripted && !plain.state_dir.isolated);
        assert_eq!(plain.browser_backend, BrowserBackend::Native);
        assert_eq!(plain.provider_factory.lanes, Lanes::Spawn);
    }

    /// Only a plain run the app installed reaches the native desktop driver:
    /// a capture, and a process with no runtime installed (every test), get
    /// the scripted fixture app and never touch macOS permissions.
    #[test]
    fn only_an_installed_plain_run_drives_the_real_desktop() {
        assert_eq!(Runtime::from_env(true).desktop_backend, DesktopBackend::Scripted);
        assert_eq!(Runtime::from_env(false).desktop_backend, DesktopBackend::Native);
        assert!(INSTALLED.get().is_none(), "tests never install a runtime");
        assert_eq!(desktop_backend(), DesktopBackend::Scripted);
    }
}
