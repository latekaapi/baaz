//! One [`ProviderStatus`] per backend, probed in the background, cached
//! on disk (design `docs/23-providers-connect.md` §2–§3).
//!
//! * Probes run in parallel off the UI thread, with timeouts (8s; the
//!   Codex app-server 12s). A missing binary is Not installed; a non-zero
//!   exit or a timeout on `--version` is Can't run (a timeout reads
//!   "Couldn't check — Re-check", never "Not installed"); an auth probe
//!   that fails while the binary runs is "Installed · sign-in not verified".
//! * Every probe writes all statuses atomically to
//!   `<state dir>/provider-status.json`; boot reads it before any probe.
//! * `BAAZ_DETERMINISTIC=1` never probes, reads or writes: statuses come
//!   from the scripted source [`scripted_statuses`] (env
//!   `BAAZ_PROVIDER_STATUS_SCRIPT`) that a test or probe sets.
//! * No screens change here: [`boot`] only logs `baaz: providers → …` so
//!   the next task can wire the UI.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use provider_codex::probe::CodexProbe;

use crate::providers::ProviderId;

/// `--version` probes may take this long; the Codex app-server handshake
/// gets [`CODEX_TIMEOUT`]. Both run off the UI thread.
pub use provider::runtime::deadlines::VERSION as VERSION_TIMEOUT;
/// How long the short-lived `codex app-server` probe may take.
pub const CODEX_TIMEOUT: Duration = Duration::from_secs(12);
/// Window-focus re-probes run at most this often per provider.
pub const FOCUS_THROTTLE: Duration = Duration::from_secs(15);

/// Which provider `program` names, for routing scripted runs.
#[cfg(any(test, feature = "test-support"))]
pub fn provider_for_program(program: &str) -> ProviderId {
    if program.contains("codex") {
        ProviderId::Codex
    } else if program.contains("claude") {
        ProviderId::ClaudeCode
    } else {
        ProviderId::shared_child()
    }
}

// ------------------------------------------------------------- the data

/// Whether the provider's CLI is on this machine.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Installed {
    /// Present, with what `--version` said and where it was found.
    Yes {
        /// The first line of `--version`, trimmed.
        version: String,
        /// The resolved binary path.
        path: String,
    },
    /// No binary on `PATH` or in the usual install locations.
    No,
    /// Not probed yet this launch (fresh boot with no cache).
    Unknown,
}

impl Installed {
    /// The present case, from a `--version` answer and a resolved path.
    pub fn yes(version: &str, path: &str) -> Self {
        Installed::Yes { version: version.into(), path: path.into() }
    }
}

/// A stored plan, read as its name: a cache written before docs/90 11.1
/// holds the wire id.
fn read_plan<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    let raw: Option<String> = serde::Deserialize::deserialize(d)?;
    Ok(raw.as_deref().map(crate::tier::plan_words))
}

/// Who holds the provider's login.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Auth {
    /// A login with what the auth probe reported.
    SignedIn {
        /// The account email, when reported.
        email: Option<String>,
        /// The human plan label, when known: never a wire id
        /// ([`crate::tier::plan_words`], also over what an older build cached).
        #[serde(default, deserialize_with = "read_plan")]
        plan: Option<String>,
        /// How it signed in (`oauth`, `chatgpt`, `apiKey`, …), when known.
        method: Option<String>,
        /// Where an API key comes from (`ANTHROPIC_API_KEY`), when known.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source: Option<String>,
    },
    /// The auth probe ran and found no login.
    SignedOut,
    /// The binary runs but the auth probe failed: installed, sign-in not
    /// verified.
    Unverified,
    /// Not asked yet, or the answer is still on its way: Checking.
    Unknown,
}

impl Auth {
    /// A login that bills by API key (`api-key`, `apiKey`, or a reported key
    /// source). Unknown authentication returns false.
    pub fn bills_by_key(&self) -> bool {
        match self {
            Auth::SignedIn { method, source, .. } => {
                source.is_some()
                    || method.as_deref().is_some_and(|method| {
                        let method = method.to_ascii_lowercase().replace(['-', '_'], "");
                        method == "apikey"
                    })
            }
            _ => false,
        }
    }

    /// How this login pays for turns, based on its reported authentication.
    /// Claude Code's `auth status` and Codex's `account/read` both
    /// land here. Anything but a sign-in is unknown.
    pub fn billing_mode(&self) -> provider::BillingMode {
        match self {
            Auth::SignedIn { method, source, plan, .. } => {
                provider::BillingMode::from_login(method.as_deref(), source.as_deref(), plan.as_deref())
            }
            _ => provider::BillingMode::Unknown,
        }
    }

    /// The account's email, when the login named one.
    pub fn email(&self) -> Option<&str> {
        match self {
            Auth::SignedIn { email, .. } => email.as_deref(),
            _ => None,
        }
    }
}

/// What the person should know beyond the headline.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Advisory {
    /// Nothing to say.
    None,
    /// The CLI runs but is older than the floor the seam supports.
    TooOld {
        /// The minimum version Baaz supports.
        need: String,
    },
    /// The binary exists but `--version` failed: non-zero exit or timeout.
    CantRun {
        /// A stderr excerpt (or a timeout note), never the whole stream.
        stderr: String,
        /// True when the failure was a timeout: the headline then reads
        /// "Couldn't check — Re-check", never "Not installed".
        timed_out: bool,
    },
}

impl Advisory {
    /// The can't-run case, from a stderr excerpt and whether it timed out.
    pub fn cant_run(stderr: &str, timed_out: bool) -> Self {
        Advisory::CantRun { stderr: stderr.into(), timed_out }
    }
}

/// One usage window in the neutral shape every provider stores.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct UsageWindow {
    /// Labelled from the window's length (`Weekly`, `Session · 5h`, …).
    pub label: String,
    /// Fraction used, 0.0–1.0.
    pub used_fraction: f64,
    /// Unix time the window resets, when known.
    pub resets_at: Option<i64>,
}

/// The per-provider usage snapshot a probe or a live session last yielded.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct UsageSnapshot {
    /// The wire id (`muse`, `claude-code`, `codex`).
    pub provider: String,
    /// The plan's name, when known (as [`Auth::SignedIn`]'s).
    #[serde(default, deserialize_with = "read_plan")]
    pub plan: Option<String>,
    /// The windows, possibly empty when nothing reported one yet.
    pub windows: Vec<UsageWindow>,
    /// Unix time the snapshot was taken.
    pub as_of: i64,
    /// From an undocumented source ([`provider::UsageReport::unofficial`]).
    /// Absent in snapshots stored before it existed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unofficial: bool,
}

impl UsageSnapshot {
    /// A lane's usage report as a snapshot, stamped with its wire time
    /// (else now).
    pub fn from_report(id: ProviderId, report: &provider::UsageReport) -> Self {
        UsageSnapshot {
            unofficial: report.unofficial,
            provider: id.as_str().into(),
            plan: report.plan.as_deref().map(crate::tier::plan_words),
            windows: report
                .windows
                .iter()
                .map(|window| UsageWindow { label: window.label.clone(), used_fraction: window.used_fraction, resets_at: window.resets_at })
                .collect(),
            as_of: report.observed_at.unwrap_or_else(|| crate::clock::unix_secs() as i64),
        }
    }
}

/// One provider's status: installed, auth, the person's switch, an
/// advisory, when it was last checked, and the latest usage snapshot.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ProviderStatus {
    /// Which backend this is.
    pub provider: ProviderId,
    /// Whether its CLI is on this machine.
    pub installed: Installed,
    /// Who holds its login.
    pub auth: Auth,
    /// The person's switch; default true. Disabled stops its probes and
    /// hides it from the composer menu (wired by a later task).
    pub enabled: bool,
    /// What the person should know beyond the headline.
    pub advisory: Advisory,
    /// Unix time of the last probe, or `None` when neither this launch
    /// nor the cache has said anything yet.
    pub checked_at: Option<i64>,
    /// The latest usage snapshot, when a probe or session yielded one.
    pub usage: Option<UsageSnapshot>,
}

impl ProviderStatus {
    /// A status that knows nothing yet: the Checking headline.
    pub fn checking(provider: ProviderId) -> Self {
        Self {
            provider,
            installed: Installed::Unknown,
            auth: Auth::Unknown,
            enabled: true,
            advisory: Advisory::None,
            checked_at: None,
            usage: None,
        }
    }

    /// Record a usage snapshot (a probe or a live session yielded one).
    pub fn set_usage(&mut self, snapshot: UsageSnapshot) {
        self.usage = Some(snapshot);
    }

    /// The headline state, first match wins: Checking (nothing probed) →
    /// Disabled → Not installed → Can't run → Signed out → Checking (the
    /// CLI answered, its sign-in has not yet) → Installed · sign-in not
    /// verified → Connected.
    pub fn headline(&self) -> Headline {
        if self.checked_at.is_none() {
            return Headline::Checking;
        }
        if !self.enabled {
            return Headline::Disabled;
        }
        if self.installed == Installed::No {
            return Headline::NotInstalled;
        }
        if matches!(self.advisory, Advisory::CantRun { .. }) {
            return Headline::CantRun;
        }
        match &self.auth {
            Auth::SignedOut => Headline::SignedOut,
            Auth::SignedIn { .. } => Headline::Connected,
            Auth::Unknown => Headline::Checking,
            Auth::Unverified => Headline::Unverified,
        }
    }

    /// The headline as the person reads it. A timeout reads
    /// "Couldn't check — Re-check", never "Not installed".
    pub fn headline_text(&self) -> String {
        match self.headline() {
            Headline::Checking => "Checking…".into(),
            Headline::Disabled => "Disabled".into(),
            Headline::NotInstalled => "Not installed".into(),
            Headline::CantRun => match &self.advisory {
                Advisory::CantRun { timed_out: true, .. } => "Couldn't check — Re-check".into(),
                _ => "Can't run".into(),
            },
            Headline::SignedOut => "Signed out".into(),
            Headline::Unverified => "Installed · sign-in not verified".into(),
            Headline::Connected => {
                let mut line = String::from("Connected");
                if let Auth::SignedIn { email, plan, .. } = &self.auth {
                    if let Some(email) = email {
                        line.push_str(&format!(" · {email}"));
                    }
                    if let Some(plan) = plan {
                        line.push_str(&format!(" · {plan}"));
                    }
                }
                line
            }
        }
    }
}

/// The headline states of [`ProviderStatus::headline`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Headline {
    /// No probe result yet this launch and no cache, or a sign-in answer
    /// still on its way.
    Checking,
    /// The person's switch is off.
    Disabled,
    /// No binary on this machine.
    NotInstalled,
    /// The binary exists but `--version` failed.
    CantRun,
    /// The auth probe ran and found no login.
    SignedOut,
    /// The binary runs but sign-in is not verified.
    Unverified,
    /// Signed in.
    Connected,
}

// ------------------------------------------------- a launch that failed

/// Why a provider could not start, typed from the status/advisory model
/// above and the open's own refusal (docs/71 §3): what the "Couldn't start"
/// view says in one sentence and which action it offers beside Retry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FailureKind {
    /// The CLI is not on this machine: Install.
    NotInstalled,
    /// The login is gone: Sign in.
    SignedOut,
    /// The CLI is older than the floor: Update.
    TooOld,
    /// It started and died (or never answered): the stderr says why.
    Crashed,
    /// The provider refused the open, with its typed hint.
    Refused(provider::RefusalHint),
    /// The folder it was to start in is gone (moved or deleted): nothing
    /// is wrong with the CLI (docs/90 5.10, F-126 addendum: a spawn's
    /// "No such file or directory" for its working folder read as a
    /// missing CLI, with Install offered).
    FolderMissing,
}

impl FailureKind {
    /// Type a failed open: the refusal's own hint first (the adapter
    /// decides it, never parsed from text), then what the latest status
    /// says about the provider, else a crash.
    pub fn classify(id: ProviderId, error: Option<&provider::ProviderError>) -> Self {
        use provider::RefusalHint as H;
        match error.map(provider::ProviderError::hint) {
            Some(H::NotInstalled) => return FailureKind::NotInstalled,
            Some(H::TooOld) => return FailureKind::TooOld,
            Some(H::SignedOut) => return FailureKind::SignedOut,
            Some(H::None) | None => {}
            Some(hint) => return FailureKind::Refused(hint),
        }
        let status = live_statuses().into_iter().find(|status| status.provider == id);
        Self::from_status(status.as_ref())
    }

    /// What a status (when there is one) says a failure is: not installed,
    /// too old, signed out — else a crash.
    pub fn from_status(status: Option<&ProviderStatus>) -> Self {
        let Some(status) = status else { return FailureKind::Crashed };
        if status.checked_at.is_some() && status.installed == Installed::No {
            return FailureKind::NotInstalled;
        }
        if matches!(status.advisory, Advisory::TooOld { .. }) {
            return FailureKind::TooOld;
        }
        if status.auth == Auth::SignedOut {
            return FailureKind::SignedOut;
        }
        FailureKind::Crashed
    }

    /// The view's one sentence for this kind, naming the provider.
    pub fn sentence(self, label: &str) -> String {
        match self {
            FailureKind::NotInstalled => format!("{label} isn't installed on this Mac."),
            FailureKind::SignedOut => format!("{label} is signed out. Sign in, then try again."),
            FailureKind::TooOld => format!("This {label} is older than Baaz supports. Update it, then try again."),
            FailureKind::Crashed => format!("{label} stopped before it could answer."),
            FailureKind::Refused(provider::RefusalHint::HeldElsewhere) => {
                format!("{label} says this session is open somewhere else.")
            }
            FailureKind::Refused(provider::RefusalHint::SessionGone) => {
                format!("{label} no longer has this session.")
            }
            FailureKind::Refused(provider::RefusalHint::RetryLater) => format!("{label} is busy. Try again in a moment."),
            FailureKind::Refused(provider::RefusalHint::HistoryMissing) => {
                format!("{label} has no saved history for this session, so it can't reopen it.")
            }
            FailureKind::Refused(_) => format!("{label} refused to start this session."),
            FailureKind::FolderMissing => format!("This session's folder was moved or deleted, so {label} can't start in it."),
        }
    }

    /// [`Self::classify`] for an open that was to run in `folder`: a folder
    /// that is gone is the story, whatever the spawn said (docs/90 5.10).
    pub fn classify_in(id: ProviderId, error: Option<&provider::ProviderError>, folder: &str) -> Self {
        if !folder.is_empty() && !std::path::Path::new(folder).is_dir() {
            return FailureKind::FolderMissing;
        }
        Self::classify(id, error)
    }

    /// The failure's own words under this kind's sentence, when they add
    /// to it ([`failure_detail`]). A missing history's sentence is the
    /// whole story: its raw line ("thread/resume errored: no rollout found
    /// for thread id …") would only repeat it with an id.
    pub fn detail(self, message: &str, sentence: &str, stderr: &[String]) -> Option<String> {
        // A missing folder's raw line ("could not spawn …: No such file or
        // directory") would only say the CLI is missing, which it is not.
        if matches!(self, FailureKind::Refused(provider::RefusalHint::HistoryMissing) | FailureKind::FolderMissing) {
            return None;
        }
        failure_detail(message, sentence, stderr)
    }

    /// The action this kind implies beside Retry, when there is one.
    pub fn action(self) -> Option<FailureAction> {
        match self {
            FailureKind::NotInstalled => Some(FailureAction::Install),
            FailureKind::SignedOut => Some(FailureAction::SignIn),
            FailureKind::TooOld => Some(FailureAction::Update),
            FailureKind::Crashed | FailureKind::Refused(_) | FailureKind::FolderMissing => None,
        }
    }
}

/// The failure's own words, when they say something the view's sentence
/// and the stderr well do not (docs/71 §3, owner 2026-10-30: "Codex
/// stopped before it could answer." over "provider unavailable: the agent
/// process exited before answering" said the same fact twice). The seam's
/// generic prefixes go; a bare "the process exited" is what the sentence
/// already says; the resume hint is what Retry already does; and words
/// the child printed itself are in the well. `None` when nothing is left.
pub fn failure_detail(message: &str, sentence: &str, stderr: &[String]) -> Option<String> {
    const PREFIXES: [&str; 2] = ["provider unavailable:", "provider refused the command:"];
    const EXITS: [&str; 2] = ["the agent process exited", provider_claude_code::child::EXITED];
    const HINTS: [&str; 1] = ["; send again to resume the session"];
    let mut text = message.trim();
    for prefix in PREFIXES {
        if let Some(rest) = text.strip_prefix(prefix) {
            text = rest.trim();
        }
    }
    for hint in HINTS {
        if let Some(rest) = text.strip_suffix(hint) {
            text = rest.trim();
        }
    }
    // "<method> errored: <what>" — the wire method that failed (an open's
    // `model/list`, `thread/start`) is the adapter's, not the person's.
    if let Some((method, rest)) = text.split_once(" errored: ") {
        if !method.contains(' ') {
            text = rest.trim();
        }
    }
    // "the agent process exited[ before answering][ (code)][: <its words>]":
    // the exit is the sentence's; only the child's words after the colon
    // can add anything.
    for exit in EXITS {
        if let Some(rest) = text.strip_prefix(exit) {
            text = rest.split_once(':').map(|(_, said)| said.trim()).unwrap_or("");
            break;
        }
    }
    let said = text.trim_end_matches('.').trim();
    if said.is_empty() || said.eq_ignore_ascii_case(sentence.trim().trim_end_matches('.')) {
        return None;
    }
    // Its words are already in the well, verbatim (the adapters name the
    // last stderr line in their reason).
    if stderr.iter().any(|line| line.contains(said)) || stderr.join(" ").contains(said) {
        return None;
    }
    Some(said.to_owned())
}

/// The typed way out a failure view offers beside Retry, each reusing the
/// D5 flow of the same name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FailureAction {
    /// The setup sheet with the install command typed.
    Install,
    /// The provider's own sign-in (Muse's sheet, Codex's row, Claude's
    /// terminal).
    SignIn,
    /// The setup sheet with the update command typed.
    Update,
}

impl FailureAction {
    /// The button's words.
    pub fn label(self) -> &'static str {
        match self {
            FailureAction::Install => "Install",
            FailureAction::SignIn => "Sign in",
            FailureAction::Update => "Update",
        }
    }
}

// ------------------------------------------------------------- the cache

/// `<state dir>/provider-status.json`: every status, written atomically
/// after each probe and read at boot before any probe.
pub fn cache_path() -> PathBuf {
    crate::store::support_dir().join("provider-status.json")
}

/// Read the cached statuses. Best-effort like every store read, and never
/// read at all under `BAAZ_DETERMINISTIC=1`.
pub fn read_cache() -> Vec<ProviderStatus> {
    if crate::runtime::providers_scripted() {
        return Vec::new();
    }
    let text = match std::fs::read_to_string(cache_path()) {
        Ok(text) => text,
        Err(_) => return Vec::new(),
    };
    serde_json::from_str(&text).unwrap_or_default()
}

/// Write every status atomically. A no-op under
/// `BAAZ_DETERMINISTIC=1`: a capture never paints the owner's real
/// logins into the store.
pub fn write_cache(statuses: &[ProviderStatus]) {
    if crate::runtime::providers_scripted() {
        return;
    }
    if let Ok(text) = serde_json::to_string_pretty(statuses) {
        let _ = crate::store::write_atomic(&cache_path(), text.as_bytes());
    }
}

/// The scripted statuses a test or probe sets (env
/// `BAAZ_PROVIDER_STATUS_SCRIPT` as a JSON array of [`ProviderStatus`]):
/// the only statuses a deterministic run ever reports. `None` when unset
/// or unparseable — then every provider reads Checking.
pub fn scripted_statuses() -> Option<Vec<ProviderStatus>> {
    let script = std::env::var("BAAZ_PROVIDER_STATUS_SCRIPT").ok()?;
    serde_json::from_str(&script).ok()
}

// ------------------------------------------------------------- probing

/// What one command run produced.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RunOutcome {
    /// The binary could not be spawned (missing).
    NotFound,
    /// The command ran (or timed out waiting for it).
    Output {
        /// The exit code, or `None` when no exit was observed.
        code: Option<i32>,
        /// What it printed.
        stdout: String,
        /// What it complained about.
        stderr: String,
        /// True when the wait expired first: Can't run, never Not
        /// installed.
        timed_out: bool,
    },
}

/// Run `program` with `args` (a `--version` or `auth status` call).
pub type RunCommand = Arc<dyn Fn(&str, &[String]) -> RunOutcome + Send + Sync>;
/// Run the short-lived `codex app-server` probe against `program`.
pub type ProbeCodexServer = Arc<dyn Fn(&str, Duration) -> Result<CodexProbe, String> + Send + Sync>;

/// The injectable command surface: scripted outputs in tests, real
/// processes in production.
#[derive(Clone)]
pub struct Probes {
    /// Resolve the provider's binary, or `None` when it is not installed.
    pub resolve: Arc<dyn Fn(ProviderId) -> Option<PathBuf> + Send + Sync>,
    /// Run `program` with `args` (a `--version` or `auth status` call).
    pub run: RunCommand,
    /// Run the short-lived `codex app-server` probe against `program`.
    pub codex_server: ProbeCodexServer,
}

impl Probes {
    /// The production surface: real resolution, real processes with
    /// [`VERSION_TIMEOUT`], and the real app-server probe.
    pub fn real() -> Self {
        Self {
            resolve: Arc::new(default_resolve),
            run: Arc::new(|program, args| real_run(program, args, VERSION_TIMEOUT)),
            codex_server: Arc::new(|program, timeout| {
                provider_codex::probe::probe_app_server(program, timeout)
            }),
        }
    }

    /// A surface that never resolves: every provider reads Not installed.
    /// Tests that never probe use this.
    #[cfg(any(test, feature = "test-support"))]
    pub fn never() -> Self {
        Self {
            resolve: Arc::new(|_| None),
            run: Arc::new(|_, _| panic!("Probes::never ran a command")),
            codex_server: Arc::new(|_, _| Err("Probes::never probed app-server".into())),
        }
    }

    /// A surface that panics on any touch: deterministic-mode tests prove
    /// no probe runs by holding this.
    #[cfg(any(test, feature = "test-support"))]
    pub fn panicking() -> Self {
        Self {
            resolve: Arc::new(|_| panic!("deterministic run resolved a binary")),
            run: Arc::new(|_, _| panic!("deterministic run spawned a command")),
            codex_server: Arc::new(|_, _| panic!("deterministic run probed app-server")),
        }
    }
}

/// The production resolver: the lane binary's search for a per-lane CLI
/// ([`crate::providers::resolve_program`]), and the shared child's binary
/// for the provider whose sessions share one, which has no lane binary.
/// The shared child's search is the env override, then
/// `PATH`, then the shared login-shell `PATH` (which already ends in the
/// Dock fallbacks). A Dock launch still finds a home install the minimal
/// `PATH` never names.
fn default_resolve(id: ProviderId) -> Option<PathBuf> {
    crate::providers::installed_cli(id).map(|resolved| resolved.path)
}

/// [`default_resolve`] for "Copy diagnostics": where Baaz finds `id` now.
pub fn resolve_for_diagnostics(id: ProviderId) -> Option<PathBuf> {
    default_resolve(id)
}

/// Resolve one provider's binary the way the probes do. Used for the
/// sign-out/sign-in commands that reuse the probe's resolution.
pub fn binary_path(id: ProviderId) -> Option<PathBuf> {
    default_resolve(id)
}

/// An added Claude account's `auth status --json` (docs/93), decoded the
/// way the default account's is below: the JSON decides, not the exit code.
pub fn claude_account_status(stdout: &str) -> Option<crate::claude_accounts::AccountStatus> {
    let parsed = provider_claude_code::auth_status::parse_auth_status(stdout)?;
    Some(crate::claude_accounts::AccountStatus {
        signed_in: parsed.logged_in,
        plan: parsed.plan_label().as_deref().map(crate::tier::plan_words),
        email: parsed.email.filter(|_| parsed.logged_in),
    })
}

/// Run `program` with `args`, waiting at most `timeout`. Read-only by
/// construction: the callers only ever ask for `--version` and
/// `auth status --json`. Blocking; call it off the UI thread.
///
/// The child's `PATH` is the login-shell `PATH` with the program's own
/// directory first, so a Dock launch (minimal `PATH`) still runs a home
/// install and its `env`-shebang neighbours; the inherited desktop-agent
/// env is scrubbed (see [`provider::child_env`]). No Baaz home is set:
/// probes read the owner's home, exactly what they verify.
fn real_run(program: &str, args: &[String], timeout: Duration) -> RunOutcome {
    let mut command = provider::child_env::child_command(program);
    let result = if args == ["--version"] {
        provider::runtime::probe::version(command, timeout, |stdout| version_triplet(stdout).is_some())
    } else {
        command.args(args);
        provider::runtime::probe::run(&command, timeout)
    };
    match result {
        Ok(output) => RunOutcome::Output {
            code: output.code, stdout: output.stdout, stderr: output.stderr, timed_out: output.timed_out,
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => RunOutcome::NotFound,
        Err(error) => RunOutcome::Output { code: None, stdout: String::new(), stderr: error.to_string(), timed_out: false },
    }
}

/// What the existing muse connection says: the account state without a
/// second connection.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MuseAccount {
    /// The account email, when the connection reported one.
    pub email: Option<String>,
    /// The plan or tier label, when known.
    pub plan: Option<String>,
}

/// What the live Muse connection has said about the login, three ways: it
/// has not answered yet, it answered "no login", or it answered with one.
/// The second used to collapse into the first, so a signed-out Muse read
/// "sign-in not verified" for ever (docs/65 §1).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum MuseAuthRead {
    /// No `account/read` or `account/changed` yet (or no connection).
    #[default]
    NotRead,
    /// The connection could not say: it failed to start, or the read failed.
    Failed,
    /// The connection reported no login.
    SignedOut,
    /// The connection reported this login.
    SignedIn(MuseAccount),
}

impl From<Option<MuseAccount>> for MuseAuthRead {
    /// What the connection reported: an account, or no login.
    fn from(account: Option<MuseAccount>) -> Self {
        match account {
            Some(account) => MuseAuthRead::SignedIn(account),
            None => MuseAuthRead::SignedOut,
        }
    }
}

/// The first `max` characters of `text`: a stderr excerpt, never the
/// whole stream.
fn excerpt(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

/// The version from `--version` output: its first non-empty line,
/// trimmed to 80 characters.
fn parse_version(stdout: &str) -> String {
    let first = stdout.lines().map(str::trim).find(|line| !line.is_empty()).unwrap_or("");
    excerpt(first, 80)
}

/// The first `x.y.z` in a `--version` line: `2.1.276 (Claude Code)`,
/// `codex-cli 0.144.6`, `Muse Code 1.4.11 (1.4.11-R6667.1)`. `None` when
/// there is none — an unreadable version is never called too old.
pub fn version_triplet(text: &str) -> Option<(u64, u64, u64)> {
    text.split(|c: char| !(c.is_ascii_digit() || c == '.'))
        .filter_map(|word| {
            let mut parts = word.split('.').filter(|part| !part.is_empty());
            let major = parts.next()?.parse().ok()?;
            let minor = parts.next()?.parse().ok()?;
            let patch = parts.next()?.parse().ok()?;
            Some((major, minor, patch))
        })
        .next()
}

/// The too-old advisory for a version line, against the registry's floor
/// ([`ProviderId::version_floor`]). Advisory only: it never blocks a turn.
fn floor_advisory(id: ProviderId, version_line: &str) -> Advisory {
    let floor = id.version_floor();
    match (version_triplet(version_line), version_triplet(floor)) {
        (Some(have), Some(need)) if have < need => Advisory::TooOld { need: floor.into() },
        _ => Advisory::None,
    }
}

/// The status service: the three statuses, when each was last probed,
/// and the injectable command surface behind every probe.
pub struct Service {
    statuses: HashMap<ProviderId, ProviderStatus>,
    last_probe: HashMap<ProviderId, Instant>,
    probes: Probes,
    muse_auth: MuseAuthRead,
    /// The last Muse read carried no numbers while a good snapshot stands:
    /// the rows keep the old numbers and their age, with an "unavailable
    /// now" note beside them, instead of wiping to an empty snapshot.
    muse_unavailable_now: bool,
    /// Whether a probe result writes the cache. A scratch service (one
    /// background probe) never does: it holds only the provider it probes,
    /// and writing its whole map raced newer results (docs/65 §1 case d).
    persist: bool,
}

impl Service {
    /// A service holding Checking statuses and the given command surface.
    pub fn with_probes(probes: Probes) -> Self {
        let statuses = ProviderId::all()
            .into_iter()
            .map(|id| (id, ProviderStatus::checking(id)))
            .collect();
        Self {
            statuses,
            last_probe: HashMap::new(),
            probes,
            muse_auth: MuseAuthRead::NotRead,
            muse_unavailable_now: false,
            persist: true,
        }
    }

    /// A service for one background probe: it starts from what the live
    /// service holds and never writes the cache — the live service, which
    /// the result is published into, does.
    fn scratch(probes: Probes) -> Self {
        Self { persist: false, ..Self::with_probes(probes) }
    }

    /// Whether the last Muse read found no numbers while a good snapshot
    /// stands: the rows keep the old numbers with an "unavailable now"
    /// note beside them.
    pub fn muse_unavailable_now(&self) -> bool {
        self.muse_unavailable_now
    }

    /// Feed the service the existing muse connection's account state. No
    /// second connection is ever opened: the Muse auth probe is this.
    pub fn set_muse_auth(&mut self, account: impl Into<MuseAuthRead>) {
        self.muse_auth = account.into();
    }

    /// This provider's status.
    pub fn status(&self, id: ProviderId) -> ProviderStatus {
        self.statuses.get(&id).cloned().unwrap_or_else(|| ProviderStatus::checking(id))
    }

    /// Replace one status (tests and the cache loader).
    pub fn put(&mut self, status: ProviderStatus) {
        self.statuses.insert(status.provider, status);
    }

    /// Overlay the on-disk cache (tests: production seeds the live service
    /// from [`boot_statuses`]). Boot reads it before any probe, so the
    /// window can render from what the last run learned. Never reads
    /// under `BAAZ_DETERMINISTIC=1`.
    #[cfg(any(test, feature = "test-support"))]
    pub fn load_cache(&mut self) {
        for cached in read_cache() {
            self.statuses.insert(cached.provider, cached);
        }
    }

    /// Write every status atomically (a no-op in deterministic mode).
    pub fn save_cache(&self) {
        let statuses: Vec<ProviderStatus> =
            ProviderId::all().iter().map(|id| self.status(*id)).collect();
        write_cache(&statuses);
    }

    /// Flip the person's Enabled switch and persist it: the cache carries
    /// `enabled`, so the next launch remembers. Probing keeps the flag —
    /// a re-probe never re-enables a disabled provider.
    pub fn set_enabled(&mut self, id: ProviderId, on: bool) {
        let mut status = self.status(id);
        status.enabled = on;
        self.statuses.insert(id, status);
        self.save_cache();
    }

    /// Probe one provider now, whatever the throttle says, and write the
    /// cache after. In deterministic mode this only applies the scripted
    /// source — no binary is resolved, no command runs.
    pub fn probe_one(&mut self, id: ProviderId) {
        if crate::runtime::providers_scripted() {
            self.apply_scripted();
            return;
        }
        let enabled = self.status(id).enabled;
        let mut status = probe_provider(id, &self.probes, self.muse_auth.clone());
        // A re-probe never re-enables: the switch is the person's, not
        // the probe's.
        status.enabled = enabled;
        self.install_probed(status);
    }

    /// Install a fresh probe result. A probe that read no usage keeps the
    /// reading already held (restored from the cache at boot, or recorded
    /// from a live turn): a Claude Code status probe never reads usage, so
    /// replacing wholesale wiped the saved reading at every launch and
    /// wrote the wipe back to disk.
    fn install_probed(&mut self, mut status: ProviderStatus) {
        let id = status.provider;
        if status.usage.is_none() {
            status.usage = self.statuses.get(&id).and_then(|old| old.usage.clone());
        }
        // A probe that never asked who is signed in (Muse before its
        // connection answers) keeps the last answer instead of flashing
        // "sign-in not verified" over a login that has not changed — the
        // cached status renders until the connection speaks.
        if status.auth == Auth::Unknown && matches!(status.installed, Installed::Yes { .. }) {
            if let Some(old) = self.statuses.get(&id) {
                if matches!(old.auth, Auth::SignedIn { .. } | Auth::SignedOut) {
                    status.auth = old.auth.clone();
                }
            }
        }
        self.statuses.insert(id, status);
        self.last_probe.insert(id, Instant::now());
        if self.persist {
            self.save_cache();
        }
    }

    /// The person's Re-check: probe one provider now.
    pub fn recheck(&mut self, id: ProviderId) {
        self.probe_one(id);
    }

    /// Probe every enabled provider in parallel, off this thread's
    /// caller: one thread per provider, each writing the cache as its
    /// probe lands. Disabled providers keep their cached status and are
    /// not probed. In deterministic mode this only applies the scripted
    /// source.
    #[cfg(any(test, feature = "test-support"))]
    pub fn probe_all(&mut self) {
        if crate::runtime::providers_scripted() {
            self.apply_scripted();
            return;
        }
        let probes = self.probes.clone();
        let muse_auth = self.muse_auth.clone();
        let ids: Vec<ProviderId> = ProviderId::all()
            .into_iter()
            .filter(|id| self.status(*id).enabled)
            .collect();
        let mut handles = Vec::new();
        for id in ids {
            let probes = probes.clone();
            let muse_auth = muse_auth.clone();
            handles.push((id, std::thread::spawn(move || probe_provider(id, &probes, muse_auth))));
        }
        // A probe reads a CLI's output; one that panics on it leaves that
        // provider's status as it was, not the whole refresh (docs/95 1.6).
        for (id, handle) in handles {
            match handle.join() {
                Ok(status) => self.install_probed(status),
                Err(_) => crate::baaz_log!("provider status: the {id:?} probe panicked; its status is unchanged"),
            }
        }
    }

    /// Apply the scripted source, leaving every unscripted provider
    /// Checking.
    fn apply_scripted(&mut self) {
        let Some(scripted) = scripted_statuses() else { return };
        for status in scripted {
            self.statuses.insert(status.provider, status);
        }
    }

    /// Mark `id` probed at `now` (tests drive the clock).
    pub fn mark_probed(&mut self, id: ProviderId, now: Instant) {
        self.last_probe.insert(id, now);
    }

    /// The tracked providers whose last probe is at least
    /// [`FOCUS_THROTTLE`] before `now`: what a regained window focus
    /// re-probes. Untracked providers (never probed this launch) are not
    /// due — the launch probe already covers them.
    pub fn due_for_refresh(&self, now: Instant) -> Vec<ProviderId> {
        ProviderId::all()
            .into_iter()
            .filter(|id| match self.last_probe.get(id) {
                Some(at) => now.duration_since(*at) >= FOCUS_THROTTLE,
                None => false,
            })
            .collect()
    }

    /// A regained window focus at `now`: mark the due providers fresh and
    /// hand them back for re-probing (at most every 15s per provider).
    pub fn note_focus_regained(&mut self, now: Instant) -> Vec<ProviderId> {
        let due = self.due_for_refresh(now);
        for id in &due {
            self.last_probe.insert(*id, now);
        }
        due
    }

    /// Store a usage snapshot a probe or a live session yielded. True when
    /// the stored reading changed: an identical snapshot is kept as-is, so
    /// the caller can skip its cache write.
    pub fn record_usage(&mut self, snapshot: UsageSnapshot) -> bool {
        let Ok(id) = ProviderId::resolve(&snapshot.provider) else {
            return false;
        };
        let Some(status) = self.statuses.get_mut(&id) else {
            return false;
        };
        if status.usage.as_ref() == Some(&snapshot) {
            return false;
        }
        status.set_usage(snapshot);
        true
    }

    /// Store a live lane's structured usage reading (see
    /// [`provider::UsageReport`]): what `read_usage` on an open Codex or
    /// Claude Code session last observed. The report's labels already
    /// name each window from its length, so they ride through verbatim.
    ///
    /// The reading persists with its wire-arrival time
    /// ([`provider::UsageReport::observed_at`]), never the persisting
    /// turn's: an hours-old reading re-seen at the next turn keeps its age.
    /// True when the stored reading changed — an unchanged reading (same
    /// values and observation time) is kept as-is, so the caller skips its
    /// cache write instead of re-stamping the age or writing every turn.
    pub fn record_lane_usage(&mut self, id: ProviderId, report: &provider::UsageReport) -> bool {
        let observed_at = report.observed_at;
        let candidate = UsageSnapshot::from_report(id, report);
        let Some(status) = self.statuses.get_mut(&id) else {
            return false;
        };
        if let Some(held) = status.usage.as_ref() {
            if held.plan == candidate.plan && held.windows == candidate.windows {
                // Same values: without a new observation time there is
                // nothing to persist; with one the age moves to it.
                match observed_at {
                    None => return false,
                    Some(at) if held.as_of == at => return false,
                    _ => {}
                }
            }
        }
        status.set_usage(candidate);
        true
    }

    /// Store Muse's usage in the neutral shape: what its tier probe
    /// reports today. The weekly fraction is the Weekly window; the plan
    /// is the tier's own label. The reading persists with its wire-read
    /// time (`observed_at`), never the persisting moment's.
    ///
    /// An empty read (no fraction) never replaces a good snapshot: the
    /// last numbers and their age stand, flagged through
    /// [`Self::muse_unavailable_now`] so the row reads "unavailable now"
    /// beside them. True when the stored reading changed, so the caller
    /// skips its cache write for an unchanged or a kept reading.
    pub fn record_muse_usage(
        &mut self,
        plan: Option<String>,
        used_fraction: Option<f64>,
        resets_at: Option<i64>,
        observed_at: Option<i64>,
    ) -> bool {
        let Some(used) = used_fraction else {
            // No numbers: keep the last good snapshot and its age, and say
            // so — but only when there is one to keep. With nothing held
            // the empty snapshot lands as before (the row reads its
            // no-reading reason), which still counts as a change.
            if self
                .statuses
                .get(&ProviderId::shared_child())
                .and_then(|status| status.usage.as_ref())
                .is_some_and(|held| !held.windows.is_empty())
            {
                self.muse_unavailable_now = true;
                return false;
            }
            return self.record_usage(UsageSnapshot { unofficial: false,
                provider: ProviderId::shared_child().as_str().into(),
                plan,
                windows: Vec::new(),
                as_of: observed_at.unwrap_or_else(|| crate::clock::unix_secs() as i64),
            });
        };
        self.muse_unavailable_now = false;
        let candidate = UsageSnapshot { unofficial: false,
            provider: ProviderId::shared_child().as_str().into(),
            plan,
            windows: vec![UsageWindow {
                label: "Weekly".into(),
                used_fraction: used.clamp(0.0, 1.0),
                resets_at,
            }],
            as_of: observed_at.unwrap_or_else(|| crate::clock::unix_secs() as i64),
        };
        let Some(status) = self.statuses.get_mut(&ProviderId::shared_child()) else {
            return false;
        };
        if let Some(held) = status.usage.as_ref() {
            if held.plan == candidate.plan && held.windows == candidate.windows {
                match observed_at {
                    None => return false,
                    Some(at) if held.as_of == at => return false,
                    _ => {}
                }
            }
        }
        status.set_usage(candidate);
        true
    }
}

/// Probe one provider to a status: resolve, `--version`, then the auth
/// lane. Pure against [`Probes`] — tests drive it with scripted outputs.
fn probe_provider(
    id: ProviderId,
    probes: &Probes,
    muse_auth: MuseAuthRead,
) -> ProviderStatus {
    let mut status = ProviderStatus::checking(id);
    let Some(program) = (probes.resolve)(id) else {
        status.installed = Installed::No;
        status.auth = Auth::Unknown;
        status.checked_at = Some(crate::clock::unix_secs() as i64);
        return status;
    };
    let program = program.to_string_lossy().into_owned();
    // Configured agents expose their version over ACP when a lane connects.
    if id == ProviderId::Acp {
        status.installed = Installed::yes("", &program);
        status.auth = Auth::Unverified;
        status.checked_at = Some(crate::clock::unix_secs() as i64);
        return status;
    }
    let version = (probes.run)(&program, &["--version".into()]);
    match version {
        RunOutcome::NotFound => {
            // The binary vanished between resolve and spawn: not installed.
            status.installed = Installed::No;
            status.auth = Auth::Unknown;
            status.checked_at = Some(crate::clock::unix_secs() as i64);
            return status;
        }
        RunOutcome::Output { code, stdout, stderr, timed_out } => {
            if timed_out {
                status.installed =
                    Installed::yes("", &program);
                status.advisory = Advisory::cant_run(
                    &format!("timed out after {}s", VERSION_TIMEOUT.as_secs()),
                    true,
                );
            } else if code != Some(0) {
                status.installed = Installed::yes("", &program);
                let detail = if stderr.trim().is_empty() { &stdout } else { &stderr };
                status.advisory = Advisory::cant_run(&excerpt(detail.trim(), 500), false);
            } else {
                let version = parse_version(&stdout);
                status.advisory = floor_advisory(id, &version);
                status.installed = Installed::yes(&version, &program);
            }
        }
    }
    if !matches!(status.installed, Installed::Yes { .. }) {
        status.checked_at = Some(crate::clock::unix_secs() as i64);
        return status;
    }
    if matches!(status.advisory, Advisory::CantRun { .. }) {
        // The binary does not run: no auth lane to ask.
        status.auth = Auth::Unknown;
        status.checked_at = Some(crate::clock::unix_secs() as i64);
        return status;
    }
    match id {
        id if id.has(provider::ProviderTrait::SharedChild) => {
            status.auth = match muse_auth {
                MuseAuthRead::SignedIn(account) => Auth::SignedIn {
                    email: account.email,
                    plan: account.plan,
                    method: Some("account".into()),
                    source: None,
                },
                MuseAuthRead::SignedOut => Auth::SignedOut,
                // Not asked yet: the install keeps the last answer it held.
                MuseAuthRead::NotRead => Auth::Unknown,
                MuseAuthRead::Failed => Auth::Unverified,
            };
        }
        ProviderId::ClaudeCode => {
            let auth = (probes.run)(
                &program,
                &["auth".into(), "status".into(), "--json".into()],
            );
            status.auth = match auth {
                // A signed-out `claude auth status --json` exits 1 with
                // `{"loggedIn": false}` on stdout (claude 2.1.276, verified
                // with an empty CLAUDE_CONFIG_DIR): the JSON decides, not
                // the exit code — else a signed-out CLI read "sign-in not
                // verified" (found live, D5 B1).
                RunOutcome::Output { code: Some(_), stdout, timed_out: false, .. }
                    if provider_claude_code::auth_status::parse_auth_status(&stdout).is_some() =>
                {
                    match provider_claude_code::auth_status::parse_auth_status(&stdout) {
                        Some(parsed) if parsed.logged_in => Auth::SignedIn {
                            plan: parsed.plan_label().as_deref().map(crate::tier::plan_words),
                            email: parsed.email,
                            method: parsed.auth_method,
                            source: parsed.api_key_source,
                        },
                        _ => Auth::SignedOut,
                    }
                }
                // The binary runs but the auth probe failed: installed,
                // sign-in not verified — never Signed out, never Can't run.
                _ => Auth::Unverified,
            };
        }
        ProviderId::Codex => {
            match (probes.codex_server)(&program, CODEX_TIMEOUT) {
                Ok(probe) => {
                    status.auth = if probe.account.signed_in {
                        Auth::SignedIn {
                            email: probe.account.email,
                            plan: probe.plan.or(probe.account.plan).as_deref().map(crate::tier::plan_words),
                            method: probe.account.method,
                            source: None,
                        }
                    } else {
                        Auth::SignedOut
                    };
                    status.set_usage(UsageSnapshot { unofficial: false,
                        provider: id.as_str().into(),
                        plan: status_plan(&status.auth),
                        windows: probe
                            .windows
                            .into_iter()
                            .map(|window| UsageWindow {
                                label: window.label,
                                used_fraction: window.used_fraction,
                                resets_at: window.resets_at,
                            })
                            .collect(),
                        as_of: crate::clock::unix_secs() as i64,
                    });
                }
                // The binary runs but the app-server probe failed:
                // installed, sign-in not verified.
                Err(_) => {
                    status.auth = Auth::Unverified;
                }
            }
        }
        // An ACP agent handles its own sign-in. Without a probe, the
        // status reports an installation with unverified sign-in.
        _ => status.auth = Auth::Unverified,
    }
    status.checked_at = Some(crate::clock::unix_secs() as i64);
    status
}

/// The plan on a just-probed auth, for the usage snapshot beside it.
fn status_plan(auth: &Auth) -> Option<String> {
    match auth {
        Auth::SignedIn { plan, .. } => plan.clone(),
        _ => None,
    }
}

// ------------------------------------------------------------- first run

/// The `onboarding_completed` flag: presence in the state dir means the
/// person finished first-run setup (settable by the later task's screen).
pub fn onboarding_completed_path() -> PathBuf {
    crate::store::support_dir().join("onboarding_completed")
}

/// Set the first-run flag. Best-effort, and never in deterministic mode.
/// Settable by the later first-run screen; nothing sets it yet.
pub fn set_onboarding_completed() {
    if crate::runtime::providers_scripted() {
        return;
    }
    let _ = std::fs::create_dir_all(crate::store::support_dir());
    let _ = std::fs::write(onboarding_completed_path(), b"");
}

/// Whether this is a first run, from stored facts only — never from a
/// live probe: the flag is unset and no sessions or projects exist.
pub fn is_first_run() -> bool {
    if onboarding_completed_path().exists() {
        return false;
    }
    if !crate::sessions::read().is_empty() {
        return false;
    }
    if !crate::projects::read().projects.is_empty() {
        return false;
    }
    true
}

/// [`is_first_run`] as boot read it, before the window adopts the launch
/// directory as a project — which made every launch from a project dir skip
/// onboarding (docs/65 §1).
static FIRST_RUN_AT_BOOT: OnceLock<bool> = OnceLock::new();

/// Whether this launch is a first run: the fact boot recorded, or (when
/// boot did not run, as in tests) the stored facts now.
pub fn first_run_at_boot() -> bool {
    FIRST_RUN_AT_BOOT.get().copied().unwrap_or_else(is_first_run)
}

// ------------------------------------------------------------- boot

/// One `provider=headline` cell of the startup log.
fn log_cell(id: ProviderId, status: &ProviderStatus) -> String {
    format!("{}={}", id.as_str(), status.headline_text())
}

/// Log the computed statuses: `baaz: providers → …`.
fn log_statuses(statuses: &HashMap<ProviderId, ProviderStatus>) {
    let cells: Vec<String> = ProviderId::all()
        .into_iter()
        .map(|id| {
            let status =
                statuses.get(&id).cloned().unwrap_or_else(|| ProviderStatus::checking(id));
            log_cell(id, &status)
        })
        .collect();
    eprintln!("baaz: providers → {}", cells.join("; "));
}

/// Read cache (or script) into Checking defaults: what boot renders from
/// before any probe lands.
fn boot_statuses() -> HashMap<ProviderId, ProviderStatus> {
    let mut statuses: HashMap<ProviderId, ProviderStatus> = ProviderId::all()
        .into_iter()
        .map(|id| (id, ProviderStatus::checking(id)))
        .collect();
    if crate::runtime::providers_scripted() {
        if let Some(scripted) = scripted_statuses() {
            for status in scripted {
                statuses.insert(status.provider, status);
            }
        }
        return statuses;
    }
    for mut cached in read_cache() {
        // The last launch's check failed; this launch's is about to run:
        // still checking, not "not verified" (docs/90 11.1).
        if cached.auth == Auth::Unverified {
            cached.auth = Auth::Unknown;
        }
        statuses.insert(cached.provider, cached);
    }
    statuses
}

/// A hermetic `BAAZ_STATE_DIR` for tests: a temp dir, the env lock held
/// so no two tests point the store elsewhere at once, and everything
/// restored on drop. Mirrors the keymap tests' sandbox.
#[cfg(any(test, feature = "test-support"))]
pub struct TestSandbox {
    _guard: std::sync::MutexGuard<'static, ()>,
    dir: PathBuf,
    old_state_dir: Option<std::ffi::OsString>,
    old_deterministic: Option<std::ffi::OsString>,
    old_script: Option<std::ffi::OsString>,
}

#[cfg(any(test, feature = "test-support"))]
impl TestSandbox {
    /// Hold the store env lock and point `BAAZ_STATE_DIR` at a fresh temp
    /// dir, with `BAAZ_DETERMINISTIC` and `BAAZ_PROVIDER_STATUS_SCRIPT`
    /// cleared.
    pub fn hold() -> Self {
        let guard = crate::store::test_env_lock();
        let dir = std::env::temp_dir().join(format!(
            "baaz-provider-status-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|elapsed| elapsed.as_nanos())
                .unwrap_or(0)
        ));
        let old_state_dir = std::env::var_os("BAAZ_STATE_DIR");
        let old_deterministic = std::env::var_os("BAAZ_DETERMINISTIC");
        let old_script = std::env::var_os("BAAZ_PROVIDER_STATUS_SCRIPT");
        std::env::set_var("BAAZ_STATE_DIR", &dir);
        std::env::remove_var("BAAZ_DETERMINISTIC");
        std::env::remove_var("BAAZ_PROVIDER_STATUS_SCRIPT");
        Self { _guard: guard, dir, old_state_dir, old_deterministic, old_script }
    }

    /// The temp state dir this sandbox points at.
    pub fn state_dir(&self) -> &std::path::Path {
        &self.dir
    }

    /// Turn deterministic mode on or off.
    pub fn set_deterministic(&self, on: bool) {
        if on {
            std::env::set_var("BAAZ_DETERMINISTIC", "1");
        } else {
            std::env::remove_var("BAAZ_DETERMINISTIC");
        }
    }

    /// Set an env var for the sandbox's lifetime.
    pub fn set_var(&self, key: &str, value: &str) {
        std::env::set_var(key, value);
    }
}

#[cfg(any(test, feature = "test-support"))]
impl Drop for TestSandbox {
    fn drop(&mut self) {
        match &self.old_state_dir {
            Some(value) => std::env::set_var("BAAZ_STATE_DIR", value),
            None => std::env::remove_var("BAAZ_STATE_DIR"),
        }
        match &self.old_deterministic {
            Some(value) => std::env::set_var("BAAZ_DETERMINISTIC", value),
            None => std::env::remove_var("BAAZ_DETERMINISTIC"),
        }
        match &self.old_script {
            Some(value) => std::env::set_var("BAAZ_PROVIDER_STATUS_SCRIPT", value),
            None => std::env::remove_var("BAAZ_PROVIDER_STATUS_SCRIPT"),
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

// ------------------------------------------------------------- live wiring

/// What the live muse connection last reported, without ever opening a
/// second one: `None` until `account/read` or `account/changed` speaks.
/// Background refreshes seed their Muse probe from this, so a normal
/// launch reports Muse Connected once the connection signs in.
static MUSE_LIVE: OnceLock<Mutex<MuseAuthRead>> = OnceLock::new();

/// How often the account menu refreshes its usage cards: lane peeks are
/// cheap but not free, and the probes behind a re-check are not cheap at
/// all.
pub const USAGE_REFRESH_THROTTLE: Duration = Duration::from_secs(60);
/// How long a "Refreshing…" row waits for its read before settling on its
/// own: a hung probe or a completion that never runs (a panic on the
/// background path, a dropped entity) must never stick the row forever.
pub const USAGE_REFRESH_GUARD: Duration = Duration::from_secs(20);

/// The window-activation edge plus the service behind it: the same
/// service boot probes, so focus refreshes reuse its per-provider
/// throttle instead of keeping a second clock.
struct LiveService {
    /// Whether the window was active on the last frame.
    was_active: bool,
    /// The statuses boot probed, refreshed on focus regain.
    service: Service,
    /// When the account menu last refreshed each provider's usage card:
    /// the 60 s throttle is per provider, so one provider's fresh read
    /// never spends another's.
    last_usage_refresh: HashMap<ProviderId, Instant>,
    /// The providers with an asynchronous usage read in flight (the Muse
    /// wire re-read, the Codex probe): their menu rows read "Refreshing…"
    /// until the read lands.
    usage_refreshing: HashSet<ProviderId>,
    /// Lanes whose `try_lock` peek failed while a turn finished: the
    /// reading is still in the lane's fold, and the next TurnFinished or
    /// menu open persists it.
    usage_pending: HashSet<ProviderId>,
    /// The providers with a status probe running: a second refresh for one
    /// of them waits for it (one probe per provider at a time — overlapping
    /// Codex probes each spawned an app-server).
    in_flight: HashSet<ProviderId>,
    /// Refreshes asked for while that provider's probe ran: one re-run each
    /// after it lands, so a sign-in finished mid-probe is still read.
    rerun: HashSet<ProviderId>,
    /// The window's wake channels: one message per published status.
    wakers: Vec<futures::channel::mpsc::UnboundedSender<()>>,
}

impl LiveService {
    /// Release the slot only when no queued refresh still owns it.
    fn finish_probe(&mut self, id: ProviderId) -> bool {
        let again = self.rerun.remove(&id);
        if !again {
            self.in_flight.remove(&id);
        }
        again
    }
}

/// Bumped on every published probe result: what the window compares to
/// know the statuses moved, without reading the cache file.
static STATUS_GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

static LIVE: OnceLock<Mutex<LiveService>> = OnceLock::new();

fn muse_live() -> MutexGuard<'static, MuseAuthRead> {
    MUSE_LIVE
        .get_or_init(|| Mutex::new(MuseAuthRead::NotRead))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn live_service() -> MutexGuard<'static, LiveService> {
    LIVE.get_or_init(|| {
        Mutex::new(LiveService {
            was_active: false,
            service: seeded_live_service(),
            last_usage_refresh: HashMap::new(),
            usage_refreshing: HashSet::new(),
            usage_pending: HashSet::new(),
            in_flight: HashSet::new(),
            rerun: HashSet::new(),
            wakers: Vec::new(),
        })
    })
    .lock()
    .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Write statuses to the cache off the caller's thread: the TurnFinished
/// hook and the menu-open refresh both run on the UI thread, and the file
/// write never blocks them. Best-effort like every store write.
fn save_cache_in_background(statuses: Vec<ProviderStatus>) {
    // Writes may be queued faster than they land: each carries a
    // generation, and under one lock only the newest generation writes, so
    // an older snapshot can never overwrite a newer one.
    static GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    static WRITER: std::sync::Mutex<u64> = std::sync::Mutex::new(0);
    let generation = GENERATION.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
    std::thread::spawn(move || {
        let mut written = WRITER.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if generation > *written && generation == GENERATION.load(std::sync::atomic::Ordering::SeqCst) {
            write_cache(&statuses);
            *written = generation;
        }
    });
}

/// Every status the live service holds, for an off-thread cache write.
fn all_statuses(service: &Service) -> Vec<ProviderStatus> {
    ProviderId::all().iter().map(|id| service.status(*id)).collect()
}

/// Seed the live service with `statuses`: what boot renders from before
/// any probe lands — the on-disk cache, or the scripted source in
/// deterministic mode.
fn seed_live(statuses: &HashMap<ProviderId, ProviderStatus>) {
    let mut live = live_service();
    for (id, status) in statuses {
        live.service.put(status.clone());
        if status.checked_at.is_some() {
            live.service.mark_probed(*id, Instant::now());
        }
    }
}

/// Every provider's status as the live service last knew it, in registry
/// order: what boot seeded and the probes and lane refreshes have updated
/// since. The Settings → Providers page renders all of them; the account
/// menu renders one usage row per enabled provider.
pub fn live_statuses() -> Vec<ProviderStatus> {
    let live = live_service();
    ProviderId::all().iter().map(|id| live.service.status(*id)).collect()
}

/// One provider's installed `--version` line, when the last probe found it.
pub fn live_version(id: ProviderId) -> Option<String> {
    match live_service().service.status(id).installed {
        Installed::Yes { version, .. } => Some(version),
        _ => None,
    }
}

/// The provider authentication status used to determine billing.
pub fn live_auth(id: ProviderId) -> Auth {
    live_service().service.status(id).auth
}

/// Whether the account menu's usage refresh is due: at most every
/// [`USAGE_REFRESH_THROTTLE`] per provider. Marks the refresh when due,
/// so the caller that goes ahead owns exactly one refresh per window.
#[cfg(any(test, feature = "test-support"))]
pub fn note_usage_refresh() -> bool {
    !note_usage_refresh_for(&ProviderId::all()).is_empty()
}

/// The subset of `ids` whose account-menu usage refresh is due: each at
/// most every [`USAGE_REFRESH_THROTTLE`], on its own clock — one
/// provider's fresh read never spends another's. Due providers are
/// marked, so the caller that goes ahead owns each one.
pub fn note_usage_refresh_for(ids: &[ProviderId]) -> Vec<ProviderId> {
    let mut live = live_service();
    let now = Instant::now();
    let due = usage_refresh_due(&live.last_usage_refresh, ids, now);
    for id in &due {
        live.last_usage_refresh.insert(*id, now);
    }
    due
}

/// The pure arm of [`note_usage_refresh_for`]: which of `ids` last
/// refreshed at least [`USAGE_REFRESH_THROTTLE`] before `now` (never
/// refreshed counts as due). Pure so tests drive the clocks without
/// touching the live service.
pub fn usage_refresh_due(
    last: &HashMap<ProviderId, Instant>,
    ids: &[ProviderId],
    now: Instant,
) -> Vec<ProviderId> {
    ids.iter()
        .filter(|id| {
            last.get(id).is_none_or(|at| now.duration_since(*at) >= USAGE_REFRESH_THROTTLE)
        })
        .copied()
        .collect()
}

/// Every enabled provider the account menu can read without a model
/// turn: connected lanes peek live, Muse answers the free wire read,
/// and Codex answers its read-only probe. Disabled providers are
/// omitted, and so are providers that are not connected (and are not
/// Muse): with no lane and no login there is nothing to read.
pub fn usage_refresh_targets(statuses: &[ProviderStatus]) -> Vec<ProviderId> {
    ProviderId::all()
        .into_iter()
        .filter(|id| {
            let Some(status) = statuses.iter().find(|status| status.provider == *id) else {
                return false;
            };
            if !status.enabled {
                return false;
            }
            status.headline() == Headline::Connected || id.has(provider::ProviderTrait::SharedChild)
        })
        .collect()
}

/// Mark `ids` as asynchronously refreshing: their menu rows read
/// "Refreshing…" until their read lands and clears them. A guard clears
/// them after [`USAGE_REFRESH_GUARD`] even when the completion never runs
/// (a hung probe, a panic on the background path), so the row always
/// settles.
pub fn mark_usage_refreshing(ids: &[ProviderId]) {
    {
        let mut live = live_service();
        live.usage_refreshing.extend(ids.iter().copied());
    }
    clear_usage_refreshing_after(ids, USAGE_REFRESH_GUARD);
}

/// Clear `ids` from the refreshing set after `delay`, whatever their reads
/// did: the guard behind [`mark_usage_refreshing`]. A landed read clears
/// sooner through [`clear_usage_refreshing`); this only bounds the wait.
pub fn clear_usage_refreshing_after(ids: &[ProviderId], delay: Duration) {
    let ids = ids.to_vec();
    std::thread::spawn(move || {
        std::thread::sleep(delay);
        clear_usage_refreshing(&ids);
    });
}

/// Clear `ids` from the refreshing set: their menu rows read the landed
/// result (or what was there before) on the next render.
pub fn clear_usage_refreshing(ids: &[ProviderId]) {
    let mut live = live_service();
    for id in ids {
        live.usage_refreshing.remove(id);
    }
}

/// The providers with an asynchronous usage read in flight: what the
/// menu rows check before rendering their readings.
pub fn usage_refreshing() -> Vec<ProviderId> {
    live_service().usage_refreshing.iter().copied().collect()
}

/// Mark a lane's usage as still to persist: its `try_lock` peek failed
/// while a turn finished, so the reading stays in the lane's fold until
/// the next TurnFinished or menu open retries it. A successful persist
/// through [`record_observed_usage`] or [`record_refreshed_usage`] clears
/// it.
pub fn mark_usage_pending(id: ProviderId) {
    live_service().usage_pending.insert(id);
}

/// The lanes with a reading still to persist (see [`mark_usage_pending`]).
#[cfg(any(test, feature = "test-support"))]
pub fn usage_pending() -> Vec<ProviderId> {
    live_service().usage_pending.iter().copied().collect()
}

/// Whether the last Muse read found no numbers while a good snapshot
/// stands (see [`Service::muse_unavailable_now`]).
pub fn muse_unavailable_now() -> bool {
    live_service().service.muse_unavailable_now()
}

/// Note a Muse read that carried no numbers: when a good snapshot stands
/// it is kept with its age and the rows read "unavailable now" beside it.
pub fn note_muse_unavailable_now() {
    let mut live = live_service();
    if live
        .service
        .status(ProviderId::shared_child())
        .usage
        .as_ref()
        .is_some_and(|held| !held.windows.is_empty())
    {
        live.service.muse_unavailable_now = true;
    }
}

/// Persist one lane's usage reading the moment it arrives (a finished
/// turn): the single store the rows render from, written to the cache,
/// so the reading survives the view closing and restarts, and the menu
/// shows it with its true age. An unchanged reading changes nothing and
/// writes nothing; the file write runs off the UI thread.
pub fn record_observed_usage(id: ProviderId, report: &provider::UsageReport) {
    let statuses = {
        let mut live = live_service();
        live.usage_pending.remove(&id);
        if !live.service.record_lane_usage(id, report) {
            return;
        }
        all_statuses(&live.service)
    };
    save_cache_in_background(statuses);
}

/// Persist the Muse snapshot beside a tier answer: the weekly fraction
/// under the tier's own label, so the menu shows the newest reading
/// with its true age rather than the last menu-open peek. The reading
/// carries its wire-read time (`observed_at`); an empty read keeps the
/// last good numbers and their age (see
/// [`Service::record_muse_usage`]). Unchanged readings write nothing; the
/// file write runs off the UI thread.
pub fn record_muse_snapshot_at(
    plan: Option<String>,
    used_fraction: Option<f64>,
    observed_at: Option<i64>,
) {
    if used_fraction.is_none() {
        note_muse_unavailable_now();
    }
    let statuses = {
        let mut live = live_service();
        if !live.service.record_muse_usage(plan, used_fraction, None, observed_at) {
            return;
        }
        all_statuses(&live.service)
    };
    save_cache_in_background(statuses);
}


/// Persist a background probe's usage reading (today the Codex
/// app-server probe's): only the usage is taken, never the probe's
/// headline or switch — those stay the live service's own. An unchanged
/// reading writes nothing; the file write runs off the UI thread.
pub fn record_probed_snapshot(snapshot: UsageSnapshot) {
    let statuses = {
        let mut live = live_service();
        if !live.service.record_usage(snapshot) {
            return;
        }
        all_statuses(&live.service)
    };
    save_cache_in_background(statuses);
}

/// Store lane and Muse readings the account menu just refreshed: one
/// snapshot per provider, in the single store the rows render from. The
/// store is written to the cache, so a Claude Code reading survives
/// restarts: boot reloads it and the row shows its age. Unchanged
/// readings write nothing; the file write runs off the UI thread.
pub fn record_refreshed_usage(
    lanes: &[(ProviderId, provider::UsageReport)],
    muse: Option<(Option<String>, Option<f64>, Option<i64>)>,
) {
    let statuses = {
        let mut live = live_service();
        let mut changed = false;
        for (id, report) in lanes {
            if live.service.record_lane_usage(*id, report) {
                changed = true;
            }
            live.usage_pending.remove(id);
        }
        if let Some((plan, used_fraction, observed_at)) = muse {
            if used_fraction.is_none()
                && live
                    .service
                    .status(ProviderId::shared_child())
                    .usage
                    .as_ref()
                    .is_some_and(|held| !held.windows.is_empty())
            {
                live.service.muse_unavailable_now = true;
            } else if live.service.record_muse_usage(plan, used_fraction, None, observed_at) {
                changed = true;
            }
        }
        if !changed {
            return;
        }
        all_statuses(&live.service)
    };
    save_cache_in_background(statuses);
}

/// Remember the existing muse connection's account state: the Muse auth
/// probe. Read-only — it never opens a second connection.
pub fn note_muse_account(account: Option<MuseAccount>) {
    *muse_live() = account.into();
}

/// The muse connection could not say who is signed in (it did not start,
/// or the read failed): the row stops checking and offers its way in.
pub fn note_muse_account_unread() {
    *muse_live() = MuseAuthRead::Failed;
    refresh_muse_status();
}

/// The live connection's account, for seeding a refresh's Muse probe.
fn live_muse_auth() -> MuseAuthRead {
    muse_live().clone()
}

/// Seed a fresh live service from what boot renders from (cache, or the
/// scripted source in deterministic mode), so reads before the first
/// probe lands still answer.
fn seeded_live_service() -> Service {
    let mut service = Service::with_probes(Probes::real());
    service.set_muse_auth(live_muse_auth());
    for (_, status) in boot_statuses() {
        service.put(status);
    }
    service
}

/// Whether the person's Enabled switch is on for `id`.
pub fn provider_enabled(id: ProviderId) -> bool {
    live_service().service.status(id).enabled
}

/// Whether Baaz should start Muse at all: the person has it enabled and the
/// last probe did not find it missing. A Claude- or Codex-only machine never
/// spawns `muse serve` and never sees Muse's errors (docs/50 P1).
pub fn muse_wanted() -> bool {
    let status = live_service().service.status(ProviderId::shared_child());
    status.enabled && status.installed != Installed::No
}

/// Whether the last probe found Muse installed: its failure to start is then
/// a real fault worth a dialog, not the ordinary absence of an unused app.
pub fn muse_known_installed() -> bool {
    matches!(live_service().service.status(ProviderId::shared_child()).installed, Installed::Yes { .. })
}

/// Flip the person's Enabled switch and persist it through the cache.
pub fn set_provider_enabled(id: ProviderId, on: bool) {
    live_service().service.set_enabled(id, on);
}

/// Re-probe one provider in the background (the card's Re-check), and
/// re-log the line when it lands. Read-only probes only.
pub fn recheck_provider(id: ProviderId) {
    if crate::runtime::providers_scripted() {
        live_service().service.recheck(id);
        return;
    }
    refresh_in_background(vec![id]);
}

/// Re-probe `ids` off this thread, publish into the live service, and
/// re-log the line. Read-only probes only — never a login, logout or
/// other auth-changing call.
fn refresh_in_background(ids: Vec<ProviderId>) {
    refresh_with(ids, Probes::real());
}

/// [`refresh_in_background`] with the probe surface injected (tests). One
/// thread per provider, so a slow Codex app-server never holds up Claude's
/// answer; a provider already being probed is queued for one re-run.
fn refresh_with(ids: Vec<ProviderId>, probes: Probes) {
    let start: Vec<ProviderId> = {
        let mut live = live_service();
        ids.into_iter()
            .filter(|id| {
                if live.in_flight.contains(id) {
                    live.rerun.insert(*id);
                    false
                } else {
                    live.in_flight.insert(*id);
                    true
                }
            })
            .collect()
    };
    for id in start {
        let probes = probes.clone();
        std::thread::spawn(move || probe_and_publish(id, probes));
    }
}

/// Releases the reservation if the probe exits before the normal publish path.
struct ProbeReservation {
    id: ProviderId,
    active: bool,
}

impl Drop for ProbeReservation {
    fn drop(&mut self) {
        if self.active {
            let mut live = live_service();
            live.rerun.remove(&self.id);
            live.in_flight.remove(&self.id);
        }
    }
}

/// Probe one provider from what the live service holds, publish only that
/// provider back, write the cache from the live service, wake the window,
/// and run the re-run a refresh asked for meanwhile.
fn probe_and_publish(id: ProviderId, probes: Probes) {
    let mut reservation = ProbeReservation { id, active: true };
    loop {
        let held = live_service().service.status(id);
        let mut scratch = Service::scratch(probes.clone());
        scratch.set_muse_auth(live_muse_auth());
        scratch.put(held);
        scratch.recheck(id);
        let mut probed = scratch.status(id);
        let (again, statuses) = {
            let mut live = live_service();
            let current = live.service.status(id);
            // The switch is the person's: a flip during the probe stands.
            probed.enabled = current.enabled;
            // A usage reading recorded while the probe ran is newer than the
            // one the probe started from.
            if let (Some(now), Some(then)) = (&current.usage, &probed.usage) {
                if now.as_of > then.as_of {
                    probed.usage = Some(now.clone());
                }
            } else if probed.usage.is_none() {
                probed.usage = current.usage.clone();
            }
            live.service.put(probed);
            live.service.mark_probed(id, Instant::now());
            let again = live.finish_probe(id);
            reservation.active = again;
            publish(&mut live);
            let statuses: HashMap<ProviderId, ProviderStatus> =
                ProviderId::all().into_iter().map(|each| (each, live.service.status(each))).collect();
            (again, statuses)
        };
        log_statuses(&statuses);
        if !again {
            break;
        }
    }
}

/// A probe result landed in the live service: persist every status from
/// it (the one copy that is never stale), bump the generation and wake the
/// window. Called with the live lock held.
fn publish(live: &mut LiveService) {
    save_cache_in_background(all_statuses(&live.service));
    STATUS_GENERATION.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    live.wakers.retain(|waker| waker.unbounded_send(()).is_ok());
}

/// Whether a probe of `id` is running now (a Re-check waits on this).
pub fn probing(id: ProviderId) -> bool {
    live_service().in_flight.contains(&id)
}

/// How many probe results have been published this process: the window
/// re-reads the statuses when it moves.
pub fn status_generation() -> u64 {
    STATUS_GENERATION.load(std::sync::atomic::Ordering::SeqCst)
}

/// A channel that receives one message per published probe result, so the
/// window updates the moment a probe lands — nothing renders at rest
/// (P0), and waiting for a frame left finished probes unseen.
pub fn status_wake() -> futures::channel::mpsc::UnboundedReceiver<()> {
    let (sender, receiver) = futures::channel::mpsc::unbounded();
    live_service().wakers.push(sender);
    receiver
}

/// How often a setup watch re-probes, and for how long at most.
pub const SETUP_WATCH_EVERY: Duration = Duration::from_secs(3);
/// See [`SETUP_WATCH_EVERY`]: an install or a browser sign-in left open
/// longer than this is re-read on the next focus instead.
pub const SETUP_WATCH_FOR: Duration = Duration::from_secs(600);

/// Re-probe `id` every [`SETUP_WATCH_EVERY`] until its headline moves off
/// what it read when the watch began (an install landed, a sign-in
/// finished), for at most [`SETUP_WATCH_FOR`]. Called when Baaz types an
/// install or sign-in command for the person: nothing else would notice the
/// command finishing, and an exit code is never trusted as success —
/// only a re-probe is (docs/65 §3.1 #6). One watch per provider; a second
/// call while one runs extends nothing and starts nothing.
pub fn watch_setup(id: ProviderId) {
    if crate::runtime::providers_scripted() {
        return;
    }
    watch_setup_with(id, SETUP_WATCH_EVERY, SETUP_WATCH_FOR, Probes::real());
}

fn setup_watches() -> MutexGuard<'static, HashSet<ProviderId>> {
    static WATCHES: OnceLock<Mutex<HashSet<ProviderId>>> = OnceLock::new();
    WATCHES
        .get_or_init(|| Mutex::new(HashSet::new()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn watch_setup_with(id: ProviderId, every: Duration, limit: Duration, probes: Probes) {
    if !setup_watches().insert(id) {
        return;
    }
    // What the sheet waits on: the headline (installed, signed in) or the
    // advisory (an update clears "too old" and leaves the headline alone).
    let seen = |status: ProviderStatus| (status.headline(), status.advisory);
    let began = seen(live_service().service.status(id));
    std::thread::spawn(move || {
        let deadline = Instant::now() + limit;
        while Instant::now() < deadline {
            std::thread::sleep(every);
            refresh_with(vec![id], probes.clone());
            // Let the probe this tick asked for land before judging it.
            while live_service().in_flight.contains(&id) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(50));
            }
            if seen(live_service().service.status(id)) != began {
                break;
            }
        }
        setup_watches().remove(&id);
    });
}

/// Whether a setup watch is running for `id` (tests).
#[cfg(test)]
fn setup_watched(id: ProviderId) -> bool {
    setup_watches().contains(&id)
}

/// [`status_wake`] for the window. A window built inside a gpui test gets a
/// channel that is already closed: the test scheduler refuses a wake from
/// another test's probe thread ("Your test is not deterministic"), and those
/// tests drive `sync_provider_state` themselves.
pub fn window_status_wake() -> futures::channel::mpsc::UnboundedReceiver<()> {
    if cfg!(any(test, feature = "test-support")) {
        return futures::channel::mpsc::unbounded().1;
    }
    status_wake()
}

/// Whether any provider's status probe is still running (tests wait on it).
#[cfg(test)]
fn probes_in_flight() -> bool {
    !live_service().in_flight.is_empty()
}

/// The live muse connection spoke (`account/read` or `account/changed`):
/// re-probe Muse now that [`note_muse_account`] holds what it said, so
/// the logged line follows sign-in and sign-out. A no-op in
/// deterministic mode.
pub fn refresh_muse_status() {
    if crate::runtime::providers_scripted() {
        return;
    }
    refresh_in_background(vec![ProviderId::shared_child()]);
}

/// Re-probe one provider now, off this thread (the connect screen's
/// Re-check, and the re-probe after a sign-in). A no-op in deterministic
/// mode: captures never probe.
pub fn reprobe_provider(id: crate::providers::ProviderId) {
    if crate::runtime::providers_scripted() {
        return;
    }
    refresh_in_background(vec![id]);
}

/// A window-activation edge, called from the window's activation observer
/// (and once when the window is built) with `window.is_window_active()`: a
/// regained focus re-probes what is due (at most every [`FOCUS_THROTTLE`]
/// per provider) off this thread and re-logs the line. A repeated state does
/// nothing; deterministic runs do nothing at all.
pub fn note_window_active(active: bool) {
    if crate::runtime::providers_scripted() {
        return;
    }
    let due = {
        let mut live = live_service();
        let regained = active && !live.was_active;
        live.was_active = active;
        if !regained {
            return;
        }
        let due = live.service.note_focus_regained(Instant::now());
        due.into_iter().filter(|id| live.service.status(*id).enabled).collect::<Vec<_>>()
    };
    if due.is_empty() {
        return;
    }
    refresh_in_background(due);
}

/// Boot the status service: read the cache before any probe, log
/// `baaz: providers → …` (plus the stored-facts first-run line), and
/// probe all providers in parallel off the UI thread (each probe
/// re-logs the line as it lands). Deterministic runs report the
/// scripted source and never probe, read or write.
pub fn boot() {
    let seeded = boot_statuses();
    log_statuses(&seeded);
    // The menu renders from the live service from its first frame: seed
    // it with the cache (or the script, deterministically) before any
    // probe lands, so the cards never wait on a background thread.
    seed_live(&seeded);
    // The first-run fact is stored facts only, never a live probe — log
    // it here so the next task can wire the screen; nothing shown changes.
    let first_run = is_first_run();
    let _ = FIRST_RUN_AT_BOOT.set(first_run);
    eprintln!("baaz: first_run={first_run}");
    if crate::runtime::providers_scripted() {
        return;
    }
    // Every enabled provider, each on its own thread, through the one
    // single-flight path: a refresh asked for before these land waits.
    let enabled: Vec<ProviderId> = {
        let live = live_service();
        ProviderId::all().into_iter().filter(|id| live.service.status(*id).enabled).collect()
    };
    refresh_in_background(enabled);
}

#[cfg(test)]
mod tests;
