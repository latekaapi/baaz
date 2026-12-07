//! First-run provider connect (design `docs/23-providers-connect.md` §3–§4).
//!
//! Launch is decided from stored facts only ([`decide_launch`]): a first run
//! shows the `connect_providers` screen, every other launch renders the shell
//! at once from the cached statuses — Muse's `account/read` never gates the
//! window. A cached-Connected provider that later probes Signed out gets a
//! quiet [`signed_out_banner_text`] on its composer, never a full-screen gate.
//!
//! The rows ([`build_rows`]) start at Checking and fill in as probes land: a
//! provider still probing never reads Not installed ([`headline_for`]).
//! Continue enables once any provider is Connected ([`continue_enabled`]);
//! Continue and Skip both set `onboarding_completed` ([`complete_onboarding`]).
//! On a first run they lead to the screen's second step, "Where will you
//! work?" ([`ConnectStep::Folder`], [`crate::onboarding`]); reopened from
//! Settings, they close the screen.
//!
//! Row actions: Muse Sign in opens Muse's sign-in sheet; Codex Sign in runs
//! `account/login/start` on a short-lived app-server ([`run_codex_login`]);
//! Claude Code Sign in, every Install and every Update open the setup sheet
//! ([`crate::setup`]) with the command typed, not run — the person presses
//! Enter.
//!
//! The screen is a [`Region`] entity (task 4.4): [`ConnectScreen`] owns
//! whether it stands and its footer menu, and renders the rows, the picker
//! and the assist line from the shared
//! [`ProviderStatusModel`](crate::provider_model::ProviderStatusModel) —
//! the statuses and the Codex sign-in, which it observes, so a probe that
//! lands redraws it without the root. What only the root knows (the
//! provider new sessions start in, the import offer) reaches it as
//! [`ConnectFacts`]; what reaches past it goes out as a [`ConnectEvent`].
//! The sheets over it — Muse's sign-in (the root's, with the login state),
//! the setup sheet ([`crate::setup::SetupHost`]) and the import sheet — are
//! stacked over it by the root (`Harness::compose_connect`).

use std::collections::HashMap;
use std::io::BufRead as _;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use aui::screens::{ActionStyle, ConnectRowData, DeviceCode, ProviderActionDef, ProviderHeadline as AuiHeadline, StatusLine};
use aui_icons::Provider as AuiProvider;

use crate::providers::ProviderId;
use crate::provider_status::{Auth, ProviderStatus};

/// The scrub-env lock ([`crate::skills::SCRUB_ENV_LOCK`]), where this
/// module's tests and the PTY tests in [`crate::terminal::host`] take it.
#[cfg(feature = "probe")]
#[cfg(test)]
pub(crate) use crate::skills::SCRUB_ENV_LOCK;

// ------------------------------------------------------------ launch

/// What a launch shows first: the connect screen, or the shell immediately.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LaunchDecision {
    /// Stored facts say first run: the Connect your providers screen.
    Connect,
    /// Any other launch: the shell at once, from the cached statuses.
    Shell,
}

/// The launch decision from stored facts only — never from a live probe.
/// First run (no `onboarding_completed`, no sessions, no projects) shows the
/// connect screen; a returning launch renders the shell even when the cache
/// is empty (rows then read Checking until probes land).
pub fn decide_launch(first_run: bool) -> LaunchDecision {
    if first_run { LaunchDecision::Connect } else { LaunchDecision::Shell }
}

/// Whether the connect screen's Continue is enabled: any provider Connected.
/// The component enforces this itself; this names the rule so the tests pin
/// the same gating the captures show.
#[cfg(feature = "probe")]
#[cfg(test)]
pub fn continue_enabled(statuses: &[ProviderStatus]) -> bool {
    statuses.iter().any(|status| status.headline() == crate::provider_status::Headline::Connected)
}

/// Finish first-run setup (Continue and Skip both call this): presence of
/// the flag ends [`crate::provider_status::is_first_run`]. Best-effort, and
/// never in deterministic mode — like the flag write itself.
pub fn complete_onboarding() {
    crate::provider_status::set_onboarding_completed();
}

// ------------------------------------------------------------ rows

/// The connect row's headline: the status headline, except a provider that
/// has not reported yet this launch (no probe result and no cache) always
/// reads Checking — never Not installed while a probe is pending.
pub fn headline_for(status: &ProviderStatus) -> AuiHeadline {
    use aui::screens::ProviderHeadline as H;
    if status.checked_at.is_none() {
        return H::Checking;
    }
    match status.headline() {
        crate::provider_status::Headline::Checking => H::Checking,
        crate::provider_status::Headline::Disabled => H::Disabled,
        crate::provider_status::Headline::NotInstalled => H::NotInstalled,
        crate::provider_status::Headline::CantRun => H::CantRun,
        crate::provider_status::Headline::SignedOut => H::SignedOut,
        crate::provider_status::Headline::Unverified => H::Unverified,
        crate::provider_status::Headline::Connected => H::Connected,
    }
}

/// `"<email> · <plan>"`, omitting what the probe did not say; `None` when
/// it said neither (or the login is not a signed-in one).
pub fn account_words(status: &ProviderStatus) -> Option<String> {
    let Auth::SignedIn { email, plan, .. } = &status.auth else { return None };
    let parts: Vec<&str> = [email.as_deref(), plan.as_deref()]
        .into_iter()
        .flatten()
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .collect();
    (!parts.is_empty()).then(|| parts.join(" · "))
}

pub use crate::details::api_key_login;

/// The installed CLI's version, as a row shows it beside the name: the bare
/// triplet when the `--version` line has one. `None` when it is missing,
/// not probed yet, or never answered.
pub fn version_words(status: &ProviderStatus) -> Option<String> {
    let crate::provider_status::Installed::Yes { version, .. } = &status.installed else { return None };
    match crate::provider_status::version_triplet(version) {
        Some((a, b, c)) => Some(format!("{a}.{b}.{c}")),
        None => Some(version.trim().to_owned()).filter(|version| !version.is_empty()),
    }
}

/// The installed version, when the CLI is below Baaz's floor: the status
/// line then reads "<version> is older than Baaz supports (<floor>)".
pub fn too_old(status: &ProviderStatus) -> Option<(String, String)> {
    let crate::provider_status::Advisory::TooOld { need } = &status.advisory else { return None };
    Some((version_words(status)?, need.clone()))
}

/// The status line every provider surface shows (D5 board): the tone and
/// the words, first match wins — Checking, too old, couldn't check,
/// Connected (`email · plan`; an API key says so with a warning dot),
/// Signed out, Not installed. `card` prefixes Connected lines with
/// "Connected · " (the Settings card has no ✓ beside it).
pub fn status_line(status: &ProviderStatus, card: bool) -> StatusLine {
    use AuiHeadline as H;
    let headline = headline_for(status);
    if headline == H::Checking {
        return StatusLine::busy("Checking…");
    }
    if let Some((version, need)) = too_old(status) {
        return StatusLine::warn(format!("{version} is older than Baaz supports ({need})"));
    }
    match headline {
        H::Checking => StatusLine::busy("Checking…"),
        H::Disabled => StatusLine::off("Turned off in Settings"),
        H::NotInstalled => StatusLine::off("Not installed"),
        H::CantRun => match &status.advisory {
            crate::provider_status::Advisory::CantRun { timed_out: true, .. } => {
                StatusLine::bad("Couldn’t check — the CLI timed out")
            }
            crate::provider_status::Advisory::CantRun { stderr, .. } if !stderr.trim().is_empty() => {
                StatusLine::bad(format!("Couldn’t run — {}", stderr.lines().next().unwrap_or("").trim()))
            }
            _ => StatusLine::bad("Couldn’t run"),
        },
        H::SignedOut => StatusLine::warn("Signed out"),
        H::Unverified => StatusLine::warn("Installed · sign-in not verified"),
        H::Connected => {
            if api_key_login(status) {
                return StatusLine::warn(if card {
                    "Connected · API key · billed per token"
                } else {
                    "API key · billed per token"
                });
            }
            let words = account_words(status);
            match (card, words) {
                (true, Some(words)) => StatusLine::ok(format!("Connected · {words}")),
                (false, Some(words)) => StatusLine::ok(words),
                (_, None) => StatusLine::ok("Connected"),
            }
        }
    }
}

/// One row's action: Update when too old, Install (or "Get Muse ↗") when
/// missing, Sign in when signed out or unverified, Re-check when the check
/// failed, nothing when Connected, Checking or Disabled.
pub fn primary_action(status: &ProviderStatus) -> Option<ProviderActionDef> {
    use AuiHeadline as H;
    let headline = headline_for(status);
    if headline != H::Checking && too_old(status).is_some() && status.provider.update_command().is_some() {
        return Some(ProviderActionDef::update());
    }
    match headline {
        H::Connected | H::Checking | H::Disabled => None,
        H::NotInstalled => {
            if install_command(status.provider).is_some() {
                Some(ProviderActionDef::install())
            } else {
                Some(get_action(status.provider))
            }
        }
        H::SignedOut | H::Unverified => Some(ProviderActionDef::sign_in()),
        H::CantRun => Some(ProviderActionDef::recheck()),
    }
}

fn aui_provider(id: ProviderId) -> AuiProvider {
    crate::providers::ProviderMark::icon(id)
}

/// Whether `status` counts as Connected on the connect screen: signed in,
/// and not flagged too old (that row offers Update instead).
pub fn row_connected(status: &ProviderStatus) -> bool {
    headline_for(status) == AuiHeadline::Connected && too_old(status).is_none()
}

/// The configured agent represented on Connect and in its default picker.
fn connect_agent() -> Option<(baaz_core::acp_agents::Agent, provider::registry::ConfiguredAgentState)> {
    crate::runtime::acp_agents()?.default_agent()
}

fn agent_connect_row(agent: &baaz_core::acp_agents::Agent, state: &provider::registry::ConfiguredAgentState) -> ConnectRowData {
    use provider::registry::ConfiguredAgentAuth;
    let connected = !state.command_missing && state.auth == ConfiguredAgentAuth::Ready;
    let action = if state.command_missing || connected {
        None
    } else {
        let label = match state.auth {
            ConfiguredAgentAuth::SignInNeeded { .. } => "Check again",
            _ => "Check",
        };
        Some(ProviderActionDef::new(ProviderAction::Recheck, label, ActionStyle::Secondary))
    };
    let status = crate::settings_agents::status_text(state);
    ConnectRowData {
        id: agent.id().to_owned().into(),
        provider: aui_provider(ProviderId::Acp),
        status: if connected { StatusLine::ok(status) } else { StatusLine::warn(status) },
        action,
        connected,
        version: state.version.clone().map(Into::into),
        device: None,
    }
}

#[cfg(test)]
#[test]
fn acp_connect_only_counts_a_ready_agent_as_connected() {
    use provider::registry::{ConfiguredAgentAuth, ConfiguredAgentState};
    let agent = baaz_core::acp_agents::Agent::new("Test Agent".into(), "test-agent".into(), Vec::new(), Vec::new());
    let mut state = ConfiguredAgentState::default();
    let row = agent_connect_row(&agent, &state);
    assert_eq!(row.id.as_ref(), agent.id(), "an unverified agent still has a configured row");
    assert!(!row.connected);
    assert_eq!(row.action.as_ref().map(|action| action.label.as_ref()), Some("Check"));
    state.command_missing = true;
    assert!(agent_connect_row(&agent, &state).action.is_none());
    state.command_missing = false;
    state.auth = ConfiguredAgentAuth::SignInNeeded { command: agent.program.clone() };
    let row = agent_connect_row(&agent, &state);
    assert!(!row.connected);
    assert_eq!(row.status.text.as_ref(), "Sign-in needed: run test-agent to sign in, then check again");
    assert_eq!(row.action.as_ref().map(|action| action.label.as_ref()), Some("Check again"));
    state.auth = ConfiguredAgentAuth::Ready;
    assert!(agent_connect_row(&agent, &state).connected);
    state.command_missing = true;
    assert!(!agent_connect_row(&agent, &state).connected);
}

/// The built-in Connect rows, in provider order. Codex's row follows its
/// sign-in while one runs (`codex`): a spinner and Cancel while waiting,
/// the one-time code under the row when it waits on one, the failure reason
/// when it failed. The version beside a name steps aside on a too-old row,
/// whose status line already says it.
pub fn build_rows(statuses: &[ProviderStatus], codex: &CodexLogin) -> Vec<ConnectRowData> {
    let by_id: HashMap<ProviderId, &ProviderStatus> = statuses.iter().map(|s| (s.provider, s)).collect();
    ProviderId::all()
        .into_iter()
        .filter(|id| *id != ProviderId::Acp)
        .map(|id| {
            let status = by_id
                .get(&id)
                .map(|status| (*status).clone())
                .unwrap_or_else(|| ProviderStatus::checking(id));
            let mut line = status_line(&status, false);
            let mut action = primary_action(&status);
            let connected = row_connected(&status);
            let mut device = None;
            if id == ProviderId::Codex && !connected {
                match codex {
                    CodexLogin::Waiting { .. } | CodexLogin::Device { .. } => {
                        line = codex_waiting_line(codex);
                        action = Some(ProviderActionDef::cancel());
                        device = codex_device_code(codex);
                    }
                    CodexLogin::Completed => {
                        line = StatusLine::busy("Signed in — checking…");
                        action = None;
                    }
                    CodexLogin::Failed { reason } => line = StatusLine::warn(reason.clone()),
                    CodexLogin::Idle | CodexLogin::Cancelled => {}
                }
            }
            ConnectRowData {
                id: gpui::SharedString::from(id.as_str()),
                provider: aui_provider(id),
                status: line,
                action,
                connected,
                version: too_old(&status).is_none().then(|| version_words(&status)).flatten().map(Into::into),
                device,
            }
        })
        .collect()
}

/// The words a waiting Codex sign-in shows on its own row or card.
pub fn codex_waiting_line(state: &CodexLogin) -> StatusLine {
    match state {
        CodexLogin::Device { .. } => StatusLine::busy("Waiting for the code in your browser…"),
        _ => StatusLine::busy("Finish signing in with your browser…"),
    }
}

/// The one-time code a Codex sign-in waits on, for its row or card
/// (docs/90 11.1, it was a small line under another provider).
pub fn codex_device_code(state: &CodexLogin) -> Option<DeviceCode> {
    let CodexLogin::Device { url, code } = state else { return None };
    let place = url.trim_start_matches("https://").trim_start_matches("http://").trim_end_matches('/').to_owned();
    Some(DeviceCode { place: place.into(), code: code.clone().into() })
}

/// The assist line's runs for a Codex sign-in in `state` (see
/// [`ProviderStatusModel::codex_assist`]). Pure, so tests read it without a
/// window.
pub fn codex_assist_runs(state: &CodexLogin) -> Vec<aui::screens::AssistRun> {
    use aui::screens::AssistRun as R;
    match state {
        CodexLogin::Waiting { auth_url } if !auth_url.is_empty() => vec![
            R::Text("Browser didn’t open?".into()),
            R::Link("copy-link".into(), "Copy the link".into()),
            R::Text("·".into()),
            R::Link("use-code".into(), "Use a code instead".into()),
        ],
        _ => Vec::new(),
    }
}

/// The provider new sessions start in, as the footer shows it: `current`
/// while it is Connected, else the first Connected in the one provider order;
/// `None` when nothing is Connected (the footer reads "Nothing is ready").
pub fn connect_default(statuses: &[ProviderStatus], current: ProviderId) -> Option<ProviderId> {
    let connected: Vec<ProviderId> = connected_choices(statuses);
    if connected.contains(&current) {
        return Some(current);
    }
    connected.first().copied()
}

/// The "New sessions start in" picker over `statuses`: the shown default
/// ([`connect_default`]) and the Connected choices; `None` when nothing is
/// Connected. The connect footer and Settings › Providers draw the same one.
pub fn default_picker_for(
    statuses: &[ProviderStatus],
    current: ProviderId,
    open: bool,
) -> Option<aui::screens::DefaultPicker> {
    connect_default(statuses, current).map(|shown| aui::screens::DefaultPicker {
        current: aui_provider(shown),
        choices: connected_choices(statuses).into_iter().map(aui_provider).collect(),
        open,
    })
}

/// The Connected providers, in the one provider order: what the footer
/// picker lists.
pub fn connected_choices(statuses: &[ProviderStatus]) -> Vec<ProviderId> {
    ProviderId::all()
        .into_iter()
        .filter(|id| if *id == ProviderId::Acp {
            connect_agent().is_some_and(|(agent, state)| agent_connect_row(&agent, &state).connected)
        } else {
            statuses.iter().any(|s| s.provider == *id && s.enabled && row_connected(s))
        })
        .collect()
}

/// The quiet composer banner's words when the session's provider is
/// signed out (D5 B5).
pub fn signed_out_banner_text(id: ProviderId) -> String {
    format!("{} is signed out. Sign in to send.", id.label())
}

// ------------------------------------------------------------ terminal prefill + docs

/// The vendor install command, typed into the setup sheet's terminal and
/// not run (the registry's table, [`ProviderId::install_command`]).
pub fn install_command(id: ProviderId) -> Option<&'static str> {
    id.install_command()
}

/// The vendor docs behind every row's Docs button.
pub fn docs_url(id: ProviderId) -> &'static str {
    id.docs_url()
}

/// "Get Muse": the missing row's way to the CLI when there is no command to
/// type — a link, and the row's only button (no second Docs beside it).
pub fn get_action(id: ProviderId) -> ProviderActionDef {
    ProviderActionDef::link(format!("Get {}", id.label()))
}

// ------------------------------------------------------------ Codex login

/// The Codex Sign in state machine: idle, waiting on the browser handshake,
/// then done, cancelled or failed. The row reads "Waiting for sign-in…
/// Cancel" while waiting.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum CodexLogin {
    /// No login running.
    #[default]
    Idle,
    /// `account/login/start` answered with an `authUrl` the browser holds.
    Waiting {
        /// The URL the browser opened.
        auth_url: String,
    },
    /// `account/login/completed` arrived: re-probe Codex now.
    Completed,
    /// The device-code fallback ("Use a code instead"): the person types
    /// `code` at `url` in any browser.
    Device {
        /// Where the code goes (`verificationUrl`).
        url: String,
        /// The one-time code (`userCode`).
        code: String,
    },
    /// The person pressed Cancel.
    Cancelled,
    /// The flow failed with the human reason.
    Failed {
        /// What went wrong, in the person's words.
        reason: String,
    },
}

impl CodexLogin {
    /// `account/login/completed` arrived on the app-server: done, re-probe.
    pub fn completed(&mut self) {
        *self = CodexLogin::Completed;
    }

    /// The person pressed Cancel: abandon the flow.
    pub fn cancel(&mut self) {
        *self = CodexLogin::Cancelled;
    }
}

/// The `account/login/start` request frame: `{type: "chatgpt"}` (the
/// browser flow) or `{type: "chatgptDeviceCode"}` ("Use a code instead",
/// codex-cli 0.144.6's `LoginAccountParams`).
pub fn login_start_request(id: u64, device: bool) -> serde_json::Value {
    let kind = if device { "chatgptDeviceCode" } else { "chatgpt" };
    serde_json::json!({
        "id": id,
        "method": "account/login/start",
        "params": {"type": kind},
    })
}

/// The `userCode` and `verificationUrl` in a device-code start answer
/// (`{loginId, type: "chatgptDeviceCode", userCode, verificationUrl}`).
pub fn parse_login_start_device(result: &serde_json::Value) -> Option<(String, String)> {
    let field = |name: &str| {
        result.get(name).and_then(serde_json::Value::as_str).map(str::trim).filter(|v| !v.is_empty()).map(str::to_owned)
    };
    Some((field("verificationUrl")?, field("userCode")?))
}

/// The `authUrl` in an `account/login/start` result, when it names one.
pub fn parse_login_start_auth_url(result: &serde_json::Value) -> Option<String> {
    result
        .get("authUrl")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|url| !url.is_empty())
        .map(str::to_owned)
}

/// Whether one app-server line is the `account/login/completed` push that
/// ends the flow.
pub fn is_login_completed_frame(frame: &serde_json::Value) -> bool {
    frame.get("method").and_then(serde_json::Value::as_str) == Some("account/login/completed")
}

/// How long the Codex browser handshake may take before the row fails it.
pub const CODEX_LOGIN_TIMEOUT: Duration = Duration::from_secs(600);

/// The blocking Codex login, on a background thread: handshake, send
/// `account/login/start {type: "chatgpt"}`, report the `authUrl` for the
/// browser, and end on `account/login/completed` (then the caller
/// re-probes), Cancel, a timeout, or a failure. Read-only besides the login
/// itself; never a real login in tests — drive it through [`LoginIo`].
pub trait LoginIo {
    /// Send one frame to the child.
    fn write(&mut self, frame: &serde_json::Value);
    /// Read one line from the child, or `None` at EOF. Blocking with the
    /// transport's own timeout.
    fn read_line(&mut self) -> Option<String>;
}

/// Drive the login over `io` until it ends: returns the terminal state.
/// `on_started` runs once, when the start answer lands: with the Waiting
/// state (the browser URL) or, for `device`, the Device state (the code and
/// where to type it). Pure against [`LoginIo`] — the unit tests script the
/// whole RPC here.
pub fn drive_codex_login(
    io: &mut impl LoginIo,
    state: &mut CodexLogin,
    cancel: &AtomicBool,
    deadline: Instant,
    device: bool,
    mut on_started: impl FnMut(&CodexLogin),
) -> CodexLogin {
    let mut next_id: u64 = 1;
    io.write(&serde_json::json!({
        "id": next_id, "method": "initialize",
        // codex 0.144.6 refuses an `initialize` without `clientInfo.version`
        // (-32600 "missing field `version`"), and every request after it:
        // the sign-in never started live (found D5 B3).
        "params": {"clientInfo": {"name": "baaz", "title": "Baaz", "version": env!("CARGO_PKG_VERSION")},
                   "capabilities": {"experimentalApi": true}},
    }));
    next_id += 1;
    io.write(&serde_json::json!({"method": "initialized", "params": {}}));
    let start_id = next_id;
    io.write(&login_start_request(start_id, device));
    let mut started = false;
    loop {
        if cancel.load(Ordering::SeqCst) {
            state.cancel();
            return state.clone();
        }
        if Instant::now() >= deadline {
            *state = CodexLogin::Failed { reason: "The sign-in timed out.".into() };
            return state.clone();
        }
        let Some(line) = io.read_line() else {
            // EOF: the watchdog kills the child on Cancel or the deadline
            // (that is what unblocks a read waiting on the browser), so
            // name those first; anything else is a death mid-flow.
            if cancel.load(Ordering::SeqCst) {
                state.cancel();
            } else if Instant::now() >= deadline {
                *state = CodexLogin::Failed { reason: "The sign-in timed out.".into() };
            } else {
                *state = CodexLogin::Failed { reason: "The sign-in helper exited.".into() };
            }
            return state.clone();
        };
        let Ok(frame) = serde_json::from_str::<serde_json::Value>(&line) else { continue };
        if is_login_completed_frame(&frame) {
            state.completed();
            return state.clone();
        }
        let is_start_answer =
            frame.get("id").and_then(serde_json::Value::as_u64) == Some(start_id);
        if is_start_answer && !started {
            let result = frame.get("result");
            let begun = if device {
                result.and_then(parse_login_start_device).map(|(url, code)| CodexLogin::Device { url, code })
            } else {
                result.and_then(parse_login_start_auth_url).map(|auth_url| CodexLogin::Waiting { auth_url })
            };
            match begun {
                Some(begun) => {
                    *state = begun;
                    on_started(state);
                    started = true;
                }
                None => {
                    let reason = frame
                        .get("error")
                        .and_then(|error| error.get("message"))
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("The sign-in did not start.");
                    *state = CodexLogin::Failed { reason: reason.into() };
                    return state.clone();
                }
            }
        }
    }
}

/// The `codex app-server` [`std::process::Command`] the login drives:
/// a pure builder — no process spawned — so tests assert the scrub on the
/// built command via `get_envs`.
///
/// The login verifies the owner's own account, so no Baaz `CODEX_HOME`
/// is set: the child reads the owner's real `~/.codex`, exactly what the
/// sign-in changes. The inherited desktop-agent env is still scrubbed
/// per-`Command` (see [`provider::child_env`]).
pub(crate) fn codex_login_command(program: &str) -> std::process::Command {
    let mut command = std::process::Command::new(program);
    command
        .arg("app-server")
        // The login-shell PATH, then the program's own directory, as every
        // lane gets (docs/90 4.9): from the Dock an npm/nvm `codex` is an
        // `env node` script whose node is not on the inherited PATH.
        .env("PATH", provider::env_path::child_path_for(std::path::Path::new(program)))
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    provider::child_env::scrub_command(&mut command);
    command
}

/// Run the real Codex login against `program`'s short-lived app-server and
/// return the terminal state. The browser flow opens `authUrl` itself; the
/// device flow (`device`) opens nothing — the person copies the code first.
/// `on_started` reports the Waiting / Device state the moment it is known,
/// so the row can offer "Copy the link" and show the code. Blocking; call it
/// off the UI thread.
pub fn run_codex_login(
    program: &str,
    cancel: &AtomicBool,
    device: bool,
    mut on_started: impl FnMut(&CodexLogin),
) -> CodexLogin {
    struct PipeIo {
        stdin: std::process::ChildStdin,
        lines: std::io::Lines<std::io::BufReader<std::process::ChildStdout>>,
    }
    impl LoginIo for PipeIo {
        fn write(&mut self, frame: &serde_json::Value) {
            use std::io::Write as _;
            if let Ok(line) = serde_json::to_string(frame) {
                let _ = writeln!(self.stdin, "{line}");
            }
        }
        fn read_line(&mut self) -> Option<String> {
            self.lines.next()?.ok()
        }
    }
    let spawned = codex_login_command(program).spawn();
    let mut child = match spawned {
        Ok(child) => child,
        Err(error) => {
            return CodexLogin::Failed { reason: format!("Could not start the sign-in: {error}") };
        }
    };
    let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
        return CodexLogin::Failed { reason: "Could not talk to the sign-in helper.".into() };
    };
    let mut io = PipeIo { stdin, lines: std::io::BufReader::new(stdout).lines() };
    let deadline = Instant::now() + CODEX_LOGIN_TIMEOUT;
    let mut state = CodexLogin::Idle;
    // The read below blocks while the person is in the browser, so it can
    // never notice Cancel or the deadline itself. A watchdog owns the child
    // and kills it on either (or once the drive finishes): the kill closes
    // stdout, the read returns EOF, and the drive names the reason.
    let child = std::sync::Mutex::new(child);
    let finished = AtomicBool::new(false);
    std::thread::scope(|scope| {
        scope.spawn(|| loop {
            if finished.load(Ordering::SeqCst)
                || cancel.load(Ordering::SeqCst)
                || Instant::now() >= deadline
            {
                if let Ok(mut child) = child.lock() {
                    let _ = child.kill();
                    let _ = child.wait();
                }
                return;
            }
            std::thread::sleep(Duration::from_millis(200));
        });
        // The browser opens once, when the start answer names its URL.
        let terminal = drive_codex_login(&mut io, &mut state, cancel, deadline, device, |begun| {
            if let CodexLogin::Waiting { auth_url } = begun {
                let _ = crate::auth::open_in_browser(auth_url);
            }
            on_started(begun);
        });
        finished.store(true, Ordering::SeqCst);
        terminal
    })
}

// ------------------------------------------------------------ app wiring

use aui::screens::{connect_providers, ConnectIntent, ProviderAction, ProviderIntent};
use gpui::{prelude::*, AnyElement, App, Context, Entity, EventEmitter, Focusable, SharedString, Window};

use crate::app::Harness;
use crate::provider_model::{ProviderModelEvent, ProviderStatusModel};
use crate::region::Region;
use crate::setup::SetupKind;

/// The statuses a boot renders from: scripted in deterministic mode (or all
/// Checking when nothing is scripted), the on-disk cache over Checking
/// defaults live. Never probes — probes only write the cache file, and the
/// stamp guard in [`ProviderStatusModel::sync`] picks their results up.
pub(crate) fn initial_connect_statuses() -> Vec<ProviderStatus> {
    let mut statuses: HashMap<ProviderId, ProviderStatus> = ProviderId::all()
        .into_iter()
        .map(|id| (id, ProviderStatus::checking(id)))
        .collect();
    if crate::runtime::providers_scripted() {
        if let Some(scripted) = crate::provider_status::scripted_statuses() {
            for status in scripted {
                statuses.insert(status.provider, status);
            }
        }
    } else {
        // The live service: seeded from the cache at boot, and the one copy
        // every probe publishes into (the file can lag it).
        for live in crate::provider_status::live_statuses() {
            statuses.insert(live.provider, live);
        }
    }
    ProviderId::all().into_iter().map(|id| statuses.remove(&id).expect("all ids seeded")).collect()
}

/// The provider-status cache's mtime, for the refresh guard. `None` when
/// the cache was never written (or in deterministic mode, where no file is
/// ever read).
pub(crate) fn status_stamp() -> StatusStamp {
    if crate::runtime::providers_scripted() {
        return (None, 0);
    }
    let mtime = std::fs::metadata(crate::provider_status::cache_path())
        .and_then(|meta| meta.modified())
        .ok();
    (mtime, crate::provider_status::status_generation())
}

/// Why the shared child's provider (Muse) was not started at launch: the
/// person has it off, or the last probe found it missing.
/// [`Harness::start_muse_once_available`] starts it when that stops being
/// true. Named from its descriptor.
pub(crate) fn shared_off() -> String {
    format!("{} is off or not installed", crate::providers::shared_label())
}

/// What [`ProviderStatusModel::sync`] compares: the cache file's mtime
/// (writes from usage readings and the Enabled switch) and the live
/// service's publish count (probe results, which also wake the window).
pub(crate) type StatusStamp = (Option<std::time::SystemTime>, u64);

/// What the connect screen needs from the root: pushed every frame
/// (`Harness::compose_connect`).
#[derive(Clone, Default)]
pub(crate) struct ConnectFacts {
    /// The provider new sessions start in (the footer's picker).
    pub new_provider: Option<ProviderId>,
    /// The P7 import offer for the assist line (first run only), which
    /// stands there while Codex is not signing in.
    pub import_assist: Vec<aui::screens::AssistRun>,
    /// The folder step's line saying where "Not now" starts the session
    /// ([`crate::onboarding::skip_line`]).
    pub skip_line: String,
}

/// Which step the screen shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ConnectStep {
    /// "Connect your providers": the rows, the picker, Continue and Skip.
    #[default]
    Providers,
    /// "Where will you work?": the first run's step after Continue.
    Folder,
}

/// What the connect screen asks of the root.
#[derive(Clone, Debug)]
pub(crate) enum ConnectEvent {
    /// Continue or Skip: first run ends and the shell comes up.
    Finish,
    /// A row's button (sign in, install, update, docs, cancel, re-check).
    ProviderAction { id: ProviderId, action: ProviderAction },
    /// The footer picker's pick.
    SetDefault(ProviderId),
    /// The import offer's Import… link.
    OpenImportSheet,
    /// The folder step's choice: choose, drop or not now.
    Folder(crate::onboarding::FolderIntent),
}

enum AgentCheck {
    Running { id: SharedString, _task: gpui::Task<()> },
    Failed { id: SharedString, error: String },
}

/// The first-run Connect your providers screen (task 4.4): a region entity
/// that owns whether it stands and its footer menu, and renders itself from
/// the shared [`ProviderStatusModel`] — rows, the footer's picker, the
/// assist line. The sheets over it (Muse's sign-in, the setup sheet, the
/// import sheet) are the root's and are stacked over it by the root.
pub(crate) struct ConnectScreen {
    /// Whether the screen owns the window (Y5). At boot it is decided from
    /// stored facts only (the shell renders immediately otherwise, and
    /// Muse's `account/read` never gates the window); afterwards only the
    /// person opens it, from Settings → Providers → "Set up providers…".
    pub(crate) open: bool,
    /// The window's overlay stack: the footer's "New sessions start in"
    /// menu is an entry on it.
    overlays: Entity<crate::overlays::Overlays>,
    /// The window's provider facts, observed: a probe that lands redraws
    /// the rows without the root.
    model: Entity<ProviderStatusModel>,
    agent_registry: crate::providers::Registry,
    agent_check: Option<AgentCheck>,
    /// What the root told the screen (see [`ConnectFacts`]).
    pub(crate) facts: ConnectFacts,
    /// Whether this standing is the first run's: then Continue and Skip
    /// lead to the folder step instead of closing the screen.
    first_run: bool,
    /// Which step shows.
    pub(crate) step: ConnectStep,
    /// The screen's focus: the region contract's; its rows' buttons take
    /// the keyboard as they are pressed.
    focus: gpui::FocusHandle,
    /// The model observation that redraws the screen.
    _observe: gpui::Subscription,
}

impl EventEmitter<ConnectEvent> for ConnectScreen {}

impl ConnectScreen {
    /// The screen, shut, over `model`.
    pub(crate) fn new(model: Entity<ProviderStatusModel>, overlays: Entity<crate::overlays::Overlays>, cx: &mut Context<Self>) -> Self {
        let observe = cx.observe(&model, |_, _, cx| cx.notify());
        ConnectScreen {
            open: false,
            overlays,
            model,
            agent_registry: crate::providers::Registry::for_window(
                crate::runtime::lanes_for(crate::runtime::Lanes::Spawn), Default::default(),
            ),
            agent_check: None,
            facts: ConnectFacts::default(),
            first_run: false,
            step: ConnectStep::Providers,
            focus: cx.focus_handle(),
            _observe: observe,
        }
    }

    /// Whether the footer's menu stands open (an entry on the overlay stack).
    pub(crate) fn menu_open(&self, cx: &gpui::App) -> bool {
        self.overlays.read(cx).stack.is_open(crate::overlay_stack::LayerKind::ConnectMenu)
    }

    /// Open or close the footer's menu; Escape pops it and redraws the
    /// screen.
    fn set_menu(&mut self, open: bool, cx: &mut Context<Self>) {
        let owner = cx.entity_id();
        self.overlays.update(cx, |o, cx| {
            if open {
                o.push(crate::overlay_stack::Entry::new(crate::overlay_stack::Layer::ConnectMenu).owner(owner), cx);
            } else {
                o.close(crate::overlay_stack::LayerKind::ConnectMenu, cx);
            }
        });
    }

    /// Stand the screen up over the shell (Settings' "Set up
    /// providers…"): Continue closes it again. The root re-reads the
    /// statuses and redraws.
    pub(crate) fn show(&mut self) {
        if matches!(self.agent_check, Some(AgentCheck::Failed { .. })) {
            self.agent_check = None;
        }
        self.open = true;
        self.first_run = false;
        self.step = ConnectStep::Providers;
    }

    /// Stand the screen up for a first run: Continue (or Skip) leads to
    /// the folder step.
    pub(crate) fn show_first_run(&mut self) {
        self.show();
        self.first_run = true;
    }

    /// After Continue or Skip: the folder step on a first run (`true`),
    /// else nothing (`false`, the root closes the screen).
    pub(crate) fn advance_to_folder_step(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.first_run || self.step == ConnectStep::Folder {
            return false;
        }
        // The root redraws the screen (it composes it uncached).
        self.step = ConnectStep::Folder;
        self.set_menu(false, cx);
        true
    }

    /// Leave it: Continue/Skip. The menu never outlives the screen.
    pub(crate) fn dismiss(&mut self, cx: &mut Context<Self>) {
        self.open = false;
        self.set_menu(false, cx);
    }

    #[cfg(feature = "probe")]
    /// Open the footer's menu (the `connect-menu` step verb). `false` while
    /// the screen is shut.
    pub(crate) fn open_menu(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.open {
            return false;
        }
        self.set_menu(true, cx);
        true
    }

    fn agent_row(
        &self,
        agent: &baaz_core::acp_agents::Agent,
        state: &provider::registry::ConfiguredAgentState,
    ) -> ConnectRowData {
        let mut row = agent_connect_row(agent, state);
        match &self.agent_check {
            Some(AgentCheck::Running { id, .. }) if id == &row.id => {
                row.status = StatusLine::busy("Checking…");
                row.connected = false;
                row.action = None;
            }
            Some(AgentCheck::Failed { id, error }) if id == &row.id && !row.connected => {
                row.status = StatusLine::bad(error.clone());
                if let Some(action) = &mut row.action {
                    action.label = "Check again".into();
                }
            }
            _ => {}
        }
        row
    }

    fn rows(&self, cx: &App) -> (Vec<ConnectRowData>, Option<String>) {
        let model = self.model.read(cx);
        let mut rows = build_rows(&model.statuses, &model.codex_login);
        let agent_name = self.agent_registry.acp_catalog().and_then(|catalog| catalog.default_agent()).map(|(agent, state)| {
            rows.push(self.agent_row(&agent, &state));
            agent.name
        });
        (rows, agent_name)
    }

    fn set_agent_check(&mut self, check: Option<AgentCheck>, cx: &mut Context<Self>) {
        self.agent_check = check;
        cx.notify();
    }

    fn check_agent(&mut self, id: SharedString, cx: &mut Context<Self>) {
        if matches!(self.agent_check, Some(AgentCheck::Running { .. })) {
            return;
        }
        let registry = self.agent_registry.clone();
        let check_id = id.clone();
        let check = cx.background_spawn(async move {
            registry.check_acp_agent_again(&check_id, &std::env::temp_dir())
        });
        let task_id = id.clone();
        let task = cx.spawn(async move |this, cx| {
            let error = check.await.err().filter(|error| error.hint() != provider::RefusalHint::SignedOut);
            let _ = this.update(cx, |this, cx| {
                let failed = error.map(|error| AgentCheck::Failed { id: task_id, error: error.to_string() });
                this.set_agent_check(failed, cx);
                crate::provider_status::recheck_provider(ProviderId::Acp);
            });
        });
        self.set_agent_check(Some(AgentCheck::Running { id, _task: task }), cx);
    }

    /// The screen owns the footer menu and the agent check. The model
    /// handles Codex assist links and the root handles the other actions.
    fn intent(&mut self, intent: ConnectIntent, cx: &mut Context<Self>) {
        match intent {
            ConnectIntent::Continue | ConnectIntent::Skip => cx.emit(ConnectEvent::Finish),
            ConnectIntent::Provider(ProviderIntent { id, action }) => {
                self.set_menu(false, cx);
                let agent_check = action == ProviderAction::Recheck
                    && self.agent_registry.acp_catalog().and_then(|catalog| catalog.default_agent()).is_some_and(|(agent, state)| {
                        agent.id() == id.as_ref() && self.agent_row(&agent, &state).action.is_some()
                    });
                if agent_check {
                    self.check_agent(id, cx);
                } else if let Ok(id) = ProviderId::resolve(&id) {
                    cx.emit(ConnectEvent::ProviderAction { id, action });
                }
            }
            ConnectIntent::ToggleDefaultMenu => {
                let open = !self.menu_open(cx);
                self.set_menu(open, cx);
            }
            ConnectIntent::CloseDefaultMenu => {
                self.set_menu(false, cx);
            }
            ConnectIntent::SetDefault(provider) => {
                self.set_menu(false, cx);
                if let Some(id) = crate::providers::provider_from_icon(provider) {
                    cx.emit(ConnectEvent::SetDefault(id));
                }
            }
            ConnectIntent::Assist(key) if key.as_ref() == crate::import_ui::IMPORT_ASSIST_KEY => {
                cx.emit(ConnectEvent::OpenImportSheet);
            }
            ConnectIntent::Assist(key) => self.model.update(cx, |model, cx| model.codex_assist_link(&key, cx)),
        }
    }
}

impl Focusable for ConnectScreen {
    /// The screen's own handle (it keeps no field to type in).
    fn focus_handle(&self, _cx: &App) -> gpui::FocusHandle {
        self.focus.clone()
    }
}

impl Region for ConnectScreen {
    /// The step's own heading.
    fn title(&self, _cx: &App) -> SharedString {
        match self.step {
            ConnectStep::Providers => "Connect your providers".into(),
            ConnectStep::Folder => "Where will you work?".into(),
        }
    }

    /// Nothing: the screen owns the whole window and draws its own footer.
    fn actions(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> Option<AnyElement> {
        None
    }

    /// While up: it owns the window, so no Browse page shows under it.
    fn covers_page(&self, _cx: &App) -> bool {
        self.open
    }
}

impl Render for ConnectScreen {
    /// The first-run Connect your providers screen (D5 B1): rows from the
    /// status service (Checking until probes land) in the board's order, the
    /// footer's default picker over the Connected providers, Continue
    /// (enabled once any provider is Connected) and Skip. On a first run,
    /// the folder step after them ([`crate::onboarding::folder_step`]).
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.step == ConnectStep::Folder {
            let weak = cx.entity().downgrade();
            return crate::onboarding::folder_step(
                self.facts.skip_line.clone(),
                move |intent, _window, cx| {
                    let _ = weak.update(cx, |_, cx| cx.emit(ConnectEvent::Folder(intent)));
                },
                cx,
            );
        }
        let model = self.model.read(cx);
        let (rows, agent_name) = self.rows(cx);
        // With no pick, the first in the one order stands (as at boot).
        let current = self.facts.new_provider.unwrap_or_else(ProviderId::first);
        let picker = default_picker_for(&model.statuses, current, self.menu_open(cx));
        // Codex's sign-in owns the line while it runs; otherwise the P7
        // offer may stand there (first run only).
        let codex = model.codex_assist();
        let assist = if codex.is_empty() { self.facts.import_assist.clone() } else { codex };
        let weak = cx.entity().downgrade();
        let mark = crate::mascot::connect_mascot(window, cx);
        let screen = connect_providers("connect", rows)
            .mark(mark)
            .default_picker(picker)
            .assist(assist)
            .on_intent(move |intent, _window, cx| {
                let _ = weak.update(cx, |this, cx| this.intent(intent, cx));
            });
        if let Some(name) = agent_name {
            crate::providers::with_agent_name(name, || gpui::RenderOnce::render(screen, window, cx).into_any_element())
        } else {
            screen.into_any_element()
        }
    }
}

// ── the root's side ─────────────────────────────────────────────────────

impl Harness {
    /// Whether the connect screen owns the window.
    pub(crate) fn connect_open(&self, cx: &App) -> bool {
        self.connect_screen.read(cx).open
    }

    /// What the connect screen needs from the root now (see [`ConnectFacts`]).
    pub(crate) fn connect_facts(&self, cx: &App) -> ConnectFacts {
        let current = self.current_project(cx).map(|project| project.name.clone());
        // A capture keeps its default workspace in its own state dir, a
        // temp path that changes per run: it names the folder a person's
        // run uses, so the shot is the same every time.
        let default_workspace = if crate::runtime::captures() {
            "~/baaz-sessions".to_owned()
        } else {
            crate::layout::tilde_path(&crate::projects::default_workspace())
        };
        ConnectFacts {
            new_provider: self.default_provider_id(cx),
            import_assist: self.import_connect_assist(cx),
            skip_line: crate::onboarding::skip_line(current.as_deref(), &default_workspace),
        }
    }

    /// The connect screen for this frame — facts pushed, then its view
    /// (uncached: the facts arrive during this render) — with the sheets
    /// the root owns stacked over it: Muse's sign-in, the setup sheet, the
    /// import sheet.
    pub(crate) fn compose_connect(&mut self, cx: &mut Context<Self>) -> AnyElement {
        use gpui::prelude::*;
        let facts = self.connect_facts(cx);
        self.connect_screen.update(cx, |screen, _| screen.facts = facts);
        let mut stack = gpui::div().size_full().relative().child(self.connect_screen.clone());
        stack = stack.children(self.compose_muse_sheet(cx));
        stack = stack.children(self.compose_setup_sheet(cx));
        stack = stack.children(self.render_import_sheet(cx));
        stack.into_any_element()
    }

    /// One event from the connect screen, mapped to the root's own method.
    pub(crate) fn on_connect_event(
        &mut self,
        _screen: &Entity<ConnectScreen>,
        event: &ConnectEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            ConnectEvent::Finish => self.finish_connect(cx),
            ConnectEvent::ProviderAction { id, action } => self.connect_provider_action(*id, *action, window, cx),
            ConnectEvent::SetDefault(id) => {
                let id = *id;
                self.provider_model.update(cx, |model, _| model.choose_new_provider(id));
            }
            ConnectEvent::OpenImportSheet => self.open_import_sheet(cx),
            ConnectEvent::Folder(intent) => self.on_folder_intent(intent.clone(), window, cx),
        }
        cx.notify();
    }

    /// The Muse sign-in sheet over the shell (the account menu's Sign in,
    /// Settings, the provider banner). `None` unless the sheet is up outside
    /// the connect screen, which stacks its own.
    pub(crate) fn render_muse_sheet(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.connect_open(cx) {
            return None;
        }
        self.compose_muse_sheet(cx)
    }

    /// Muse's sign-in sheet for this frame (it draws the login flow it
    /// holds), or `None` when it is down.
    fn compose_muse_sheet(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let view = self.overlays.read(cx).stack.view_as::<crate::login::MuseSheetView>(crate::overlay_stack::LayerKind::MuseSheet)?;
        Some(view.into_any_element())
    }

    /// Close Muse's sign-in sheet (✕, Escape): a flow it started is
    /// cancelled with it, so nothing keeps polling behind a closed sheet.
    pub(crate) fn close_muse_sheet(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.close_muse_sheet_now(cx);
    }

    /// [`Self::close_muse_sheet`] without a window: what the stack's pop runs.
    pub(crate) fn close_muse_sheet_now(&mut self, cx: &mut Context<Self>) {
        if self.login.read(cx).flow_running() {
            self.cancel_login_flow(cx);
        }
        self.close_muse_sheet_entry(cx);
    }


    /// Take Muse's sign-in sheet off the overlay stack, nothing else.
    pub(crate) fn close_muse_sheet_entry(&mut self, cx: &mut Context<Self>) {
        self.overlays.update(cx, |o, cx| {
            o.close(crate::overlay_stack::LayerKind::MuseSheet, cx);
        });
    }

    /// Raise Muse's sign-in sheet from its first step, over whatever is on
    /// screen. Every Muse "Sign in" comes here: the Settings card and the
    /// "Signed out of Muse" dialog used to reset the login and drop the open
    /// session without ever raising the sheet, so nothing appeared
    /// (docs/65 §1). The open session stays; it waits on the sign-in.
    pub(crate) fn open_muse_sheet(&mut self, cx: &mut Context<Self>) {
        self.login_back_to_choose(cx);
        let login = self.login.clone();
        let view = cx.new(|cx| crate::login::MuseSheetView::new(login, cx));
        // Its buttons run on the main window (the field focuses there).
        let asked = cx.subscribe(&view, |this: &mut Self, _, event: &crate::login::MuseSheetEvent, cx| {
            let event = *event;
            this.run_on_main(cx, move |this, window, cx| this.on_muse_sheet_event(event, window, cx));
        });
        // Dismissing it (✕, Escape) closes it as `close_muse_sheet` does:
        // the flow it started is cancelled with it.
        let entry = crate::overlay_stack::Entry::new(crate::overlay_stack::Layer::MuseSheet)
            .on_close(|_, baaz, cx| baaz.close_muse_sheet_now(cx))
            .keep(asked);
        self.push_overlay_view(entry, &view, cx);
    }

    /// Continue or Skip: both set `onboarding_completed`, so the next
    /// launch opens the shell. On a first run the screen moves on to the
    /// folder step ([`crate::onboarding`]), which opens the shell itself;
    /// reopened from Settings, the screen closes here.
    pub(crate) fn finish_connect(&mut self, cx: &mut Context<Self>) {
        complete_onboarding();
        self.close_muse_sheet_entry(cx);
        let folder_step = self.connect_screen.update(cx, |screen, cx| screen.advance_to_folder_step(cx));
        if !folder_step {
            self.connect_screen.update(cx, |screen, cx| screen.dismiss(cx));
        }
        // New sessions start where the footer said: the stored pick while it
        // is Connected, else the first Connected in the one provider order.
        let statuses = crate::provider_status::live_statuses();
        let current = self.default_provider_id(cx);
        if let Some(id) = current.and_then(|current| connect_default(&statuses, current)) {
            if Some(id) != current {
                self.provider_model.update(cx, |model, _| model.choose_new_provider(id));
            }
        } else if !current.is_some_and(|current| crate::settings_providers::usable_provider(&statuses, current)) {
            let id = crate::settings_providers::live_default_new_provider();
            self.provider_model.update(cx, |model, _| model.choose_new_provider(id));
        }
        if folder_step {
            // The screen stands for its second step; links from other apps
            // keep waiting behind it.
            return;
        }
        // Links from other apps that waited behind the screen open now.
        self.drain_external_soon(cx);
        // The shell is up: a session it restored warms its Browser pane.
        self.maybe_idle_prewarm(cx);
    }

    /// Reopen the connect screen over the shell (Settings → Providers →
    /// "Set up providers…"). Works for a returning person too: the rows
    /// start from the status cache at once, and the provider model keeps
    /// them fresh while the screen is up. The screen owns the whole window
    /// while it is up; the Settings page underneath keeps its section, so
    /// closing the screen lands back on it.
    pub(crate) fn open_connect_screen(&mut self, cx: &mut Context<Self>) {
        self.close_muse_sheet_entry(cx);
        self.provider_model.update(cx, |model, cx| model.reload(cx));
        self.connect_screen.update(cx, |screen, _| screen.show());
        cx.notify();
    }

    #[cfg(feature = "probe")]
    /// `connect-continue`: the connect screen's Continue, as its button
    /// does — on a first run, on to the folder step. An `Err` when the
    /// screen is down, already on its folder step, or Continue is shut (no
    /// provider Connected).
    pub(crate) fn step_connect_continue(&mut self, cx: &mut Context<Self>) -> crate::steps::StepResult {
        let screen = self.connect_screen.read(cx);
        if !screen.open {
            return Err("the connect screen is not up".to_owned());
        }
        if screen.step != ConnectStep::Providers {
            return Err("the connect screen is past its providers".to_owned());
        }
        if !screen.rows(cx).0.iter().any(|row| row.connected) {
            return Err("Continue is shut: no provider is Connected".to_owned());
        }
        self.finish_connect(cx);
        Ok(())
    }

    #[cfg(feature = "probe")]
    /// `first-run-folder:<path>` / `first-run-skip`: the folder step's drop
    /// of `path` / its "Not now", as the step does. An `Err`
    /// when the step is not showing, or the path is no folder.
    pub(crate) fn step_first_run_folder(
        &mut self,
        folder: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> crate::steps::StepResult {
        let screen = self.connect_screen.read(cx);
        if !screen.open || screen.step != ConnectStep::Folder {
            return Err("the first run's folder step is not showing".to_owned());
        }
        let intent = match folder {
            Some(path) => {
                let path = std::path::PathBuf::from(path.trim());
                if !path.is_dir() {
                    return Err(format!("{} is no folder", path.display()));
                }
                crate::onboarding::FolderIntent::Drop(path)
            }
            None => crate::onboarding::FolderIntent::Skip,
        };
        self.on_folder_intent(intent, window, cx);
        Ok(())
    }

    #[cfg(feature = "probe")]
    /// `connect-menu`: open the "New sessions start in" menu on whichever
    /// screen draws it — the connect footer, else Settings › Providers. An
    /// `Err` when neither is up: the menu would open nowhere.
    pub(crate) fn step_connect_menu(&mut self, cx: &mut Context<Self>) -> crate::steps::StepResult {
        if self.connect_screen.update(cx, |screen, cx| screen.open_menu(cx)) {
            return Ok(());
        }
        if self.settings_page.update(cx, |page, cx| page.open_default_menu(cx)) {
            return Ok(());
        }
        Err("neither the connect screen nor the Settings page is up".to_owned())
    }

    /// One row action, wherever its button sits (a connect row, the setup
    /// sheet's chain, the composer banner, a failed launch's card).
    pub(crate) fn connect_provider_action(
        &mut self,
        id: ProviderId,
        action: ProviderAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            ProviderAction::SignIn => {
                if id.has(provider::ProviderTrait::AccountOnConnection) {
                    self.open_muse_sheet(cx);
                } else if id.has(provider::ProviderTrait::DeviceCodeSignIn) {
                    self.provider_model.update(cx, |model, cx| model.begin_codex_signin(cx));
                } else {
                    self.open_setup_sheet(id, SetupKind::SignIn, window, cx);
                }
            }
            ProviderAction::Install => self.open_setup_sheet(id, SetupKind::Install, window, cx),
            ProviderAction::Docs => {
                let _ = crate::auth::open_in_browser(docs_url(id));
            }
            ProviderAction::Update => self.open_setup_sheet(id, SetupKind::Update, window, cx),
            ProviderAction::Cancel => {
                if id == ProviderId::Codex {
                    self.provider_model.update(cx, |model, _| model.cancel_codex_login());
                }
            }
            ProviderAction::Recheck => crate::provider_status::reprobe_provider(id),
            // Connect rows offer no sign-out, switch or Details.
            ProviderAction::SignOut
            | ProviderAction::SetEnabled(_)
            | ProviderAction::ToggleDetails
            | ProviderAction::ChangePath
            | ProviderAction::ClearPath
            | ProviderAction::CopyDiagnostics => {}
        }
    }

    /// Follow the status cache ([`ProviderStatusModel::sync`]): on every
    /// settle of the window (`Harness::settle`) and every probe the service
    /// publishes. What follows a visible
    /// change on the root's side lands in [`Self::on_provider_model_event`].
    pub(crate) fn sync_provider_state(&mut self, cx: &mut Context<Self>) {
        self.provider_model.update(cx, |model, cx| model.sync(cx));
    }

    /// The statuses changed visibly: a parked Muse starts once it is
    /// available, and the window redraws (the sidebar's footer and the
    /// banners read the model, whose default provider has followed the
    /// probes already — `ProviderStatusModel::sync`).
    pub(crate) fn on_provider_model_event(
        &mut self,
        _model: Entity<ProviderStatusModel>,
        event: &ProviderModelEvent,
        cx: &mut Context<Self>,
    ) {
        match event {
            ProviderModelEvent::Changed => self.start_muse_once_available(cx),
            ProviderModelEvent::BillingChanged => {}
        }
        cx.notify();
    }

    /// The statuses as the window shows them (the model's copy).
    pub(crate) fn provider_statuses<'a>(&self, cx: &'a App) -> &'a [ProviderStatus] {
        &self.provider_model.read(cx).statuses
    }

    /// Muse was parked at launch as off or not installed, and a probe now
    /// finds it on and installed (installed since, or switched on in
    /// Settings): start it now. Before, its sign-in said "Muse is not
    /// running" until the next launch (docs/65 §1). A Muse that failed to
    /// start for any other reason keeps its own dialog and retry.
    fn start_muse_once_available(&mut self, cx: &mut Context<Self>) {
        if self.args.offline || self.args.replay.is_some() {
            return;
        }
        let parked = matches!(self.hub.read(cx).state(), Some(provider::SharedChildState::Down(reason)) if reason == shared_off());
        if parked
            && crate::provider_status::muse_wanted()
            && crate::provider_status::muse_known_installed()
        {
            self.connect(cx);
        }
    }

    /// The quiet banner above the composer when the open session's provider
    /// is signed out (D5 B5): a warning dot, "<Provider> is signed out. Sign
    /// in to send.", Sign in. On the composer's measure, inside the band the
    /// transcript ends above. `None` anywhere else.
    pub(crate) fn render_provider_banner(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        use gpui::prelude::*;
        let id = self.active.as_ref().map(|view| view.read(cx).rt(cx).provider_kind())?;
        let text = self.provider_model.read(cx).banners.get(&id)?.clone();
        let weak = cx.entity().downgrade();
        Some(
            gpui::div()
                .w_full()
                .px(gpui::px(crate::session::TRANSCRIPT_PAD_X))
                .pb(gpui::px(10.0))
                .child(
                    gpui::div().w_full().max_w(gpui::px(crate::session::TRANSCRIPT_MEASURE)).mx_auto().child(
                        aui::screens::signed_out_banner("provider-signed-out", text).on_action(move |window, cx| {
                            let _ = weak.update(cx, |this, cx| this.banner_sign_in(id, window, cx));
                        }),
                    ),
                )
                .into_any_element(),
        )
    }

    /// The provider banner's Sign in: Muse opens the sheet, Codex starts
    /// (or cancels) its flow, Claude types its sign-in into the terminal.
    pub(crate) fn banner_sign_in(&mut self, id: ProviderId, window: &mut Window, cx: &mut Context<Self>) {
        // The person is acting on it: from here the status decides when the
        // banner goes (the next probe that reads Connected).
        self.provider_model.update(cx, |model, _| model.release_typed_signed_out(id));
        let action = ProviderAction::SignIn;
        if id.has(provider::ProviderTrait::AccountOnConnection) {
            self.open_muse_sheet(cx);
        } else {
            self.connect_provider_action(id, action, window, cx);
        }
    }
}

#[cfg(feature = "probe")]
#[cfg(test)]
mod tests {
    use crate::test_support::*;

    /// Cancel reaches a login blocked on a silent helper (the person is in
    /// the browser): the watchdog kills the child, the read unblocks, the
    /// row reads Cancelled — and no helper process outlives it.
    #[test]
    fn cancel_kills_a_login_blocked_on_a_silent_helper() {
        use std::sync::Arc;
        let dir = std::env::temp_dir().join(format!("baaz-codex-login-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let script = dir.join("codex");
        std::fs::write(&script, "#!/bin/sh\nexec sleep 30\n").expect("script");
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            flag.store(true, Ordering::SeqCst);
        });
        let started = Instant::now();
        let terminal = run_codex_login(&script.to_string_lossy(), &cancel, false, |_| {});
        assert_eq!(terminal, CodexLogin::Cancelled);
        assert!(started.elapsed() < Duration::from_secs(5), "cancel took {:?}", started.elapsed());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The login's `app-server` carries the scrub and keeps the owner's
    /// home: `CLAUDECODE` (scrubbed under either entrypoint flag) is an
    /// explicit removal on the built command, while no Baaz `CODEX_HOME`
    /// (or `CLAUDE_CONFIG_DIR`) is set — the sign-in reads and writes the
    /// owner's real `~/.codex`.
    #[test]
    fn the_login_command_is_scrubbed_and_keeps_the_owner_home() {
        let _lock = super::SCRUB_ENV_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let previous = std::env::var_os("CLAUDECODE");
        std::env::set_var("CLAUDECODE", "1");
        let command = codex_login_command("codex");
        if let Some(previous) = previous {
            std::env::set_var("CLAUDECODE", previous);
        } else {
            std::env::remove_var("CLAUDECODE");
        }
        let envs: Vec<_> = command.get_envs().collect();
        assert!(
            envs.iter().any(|(name, value)| *name == "CLAUDECODE" && value.is_none()),
            "the login removes the desktop inheritance: {envs:?}"
        );
        assert!(
            !envs.iter().any(|(name, _)| *name == "CODEX_HOME" || *name == "CLAUDE_CONFIG_DIR"),
            "one account per provider — the owner's home stands: {envs:?}"
        );
    }
    use super::*;
    use crate::provider_status::{Advisory, Headline, Installed};
    use std::collections::VecDeque;

    /// A scripted [`LoginIo`]: the RPC the tests assert on, line by line.
    struct ScriptedIo {
        written: Vec<serde_json::Value>,
        lines: VecDeque<String>,
    }

    impl ScriptedIo {
        fn new(lines: Vec<&str>) -> Self {
            Self { written: Vec::new(), lines: lines.into_iter().map(str::to_owned).collect() }
        }
    }

    impl LoginIo for ScriptedIo {
        fn write(&mut self, frame: &serde_json::Value) {
            self.written.push(frame.clone());
        }
        fn read_line(&mut self) -> Option<String> {
            self.lines.pop_front()
        }
    }

    fn connected(id: ProviderId) -> ProviderStatus {
        ProviderStatus {
            provider: id,
            installed: Installed::yes("1.0", "/bin/x"),
            auth: Auth::SignedIn { email: Some("a@x.com".into()), plan: None, method: None, source: None },
            enabled: true,
            advisory: Advisory::None,
            checked_at: Some(1),
            usage: None,
        }
    }

    fn signed_out(id: ProviderId) -> ProviderStatus {
        ProviderStatus {
            provider: id,
            installed: Installed::yes("1.0", "/bin/x"),
            auth: Auth::SignedOut,
            enabled: true,
            advisory: Advisory::None,
            checked_at: Some(1),
            usage: None,
        }
    }

    #[test]
    fn a_first_run_shows_connect_and_a_returning_launch_shows_the_shell() {
        assert_eq!(decide_launch(true), LaunchDecision::Connect);
        assert_eq!(decide_launch(false), LaunchDecision::Shell);
    }

    #[test]
    fn a_returning_launch_without_any_cache_still_shows_the_shell() {
        // No cache row at all: the shell renders Checking rows, never a gate.
        let rows = build_rows(&[], &CodexLogin::Idle);
        assert_eq!(rows.len(), 3);
        assert!(rows.iter().all(|row| row.status == StatusLine::busy("Checking…")));
        assert_eq!(decide_launch(false), LaunchDecision::Shell);
    }

    #[test]
    fn configured_agent_can_be_the_only_connected_row() {
        use provider::registry::{ConfiguredAgentAuth, ConfiguredAgentState};

        let agent = baaz_core::acp_agents::Agent::new("Example Agent".into(), "example-agent".into(), Vec::new(), Vec::new());
        let mut state = ConfiguredAgentState { auth: ConfiguredAgentAuth::Ready, ..Default::default() };
        let row = agent_connect_row(&agent, &state);
        assert!(row.connected);
        assert_eq!(row.id.as_ref(), agent.id());

        state.auth = ConfiguredAgentAuth::SignInNeeded { command: agent.program.clone() };
        assert!(!agent_connect_row(&agent, &state).connected);
        state.auth = ConfiguredAgentAuth::Ready;
        state.command_missing = true;
        assert!(!agent_connect_row(&agent, &state).connected);
    }

    #[test]
    fn continue_needs_one_connected_provider() {
        use ProviderId as P;
        assert!(!continue_enabled(&[]));
        assert!(!continue_enabled(&[signed_out(P::Muse), signed_out(P::Codex)]));
        assert!(continue_enabled(&[signed_out(P::Muse), connected(P::Codex)]));
    }

    #[test]
    fn skip_and_continue_both_end_first_run() {
        let sandbox = crate::provider_status::TestSandbox::hold();
        assert!(crate::provider_status::is_first_run());
        complete_onboarding();
        assert!(!crate::provider_status::is_first_run());
        assert!(crate::provider_status::onboarding_completed_path().exists());
        let _ = sandbox.state_dir();
    }

    #[test]
    fn a_pending_provider_never_reads_not_installed() {
        let mut status = ProviderStatus::checking(ProviderId::ClaudeCode);
        status.checked_at = None;
        assert_eq!(
            headline_for(&status),
            aui::screens::ProviderHeadline::Checking
        );
        let cached = ProviderStatus {
            provider: ProviderId::Codex,
            installed: Installed::No,
            auth: Auth::Unknown,
            enabled: true,
            advisory: Advisory::None,
            checked_at: Some(1),
            usage: None,
        };
        assert_eq!(
            headline_for(&cached),
            aui::screens::ProviderHeadline::NotInstalled
        );
    }

    #[test]
    fn rows_follow_the_boards_order_words_and_one_action() {
        use ProviderId as P;
        let rows = build_rows(&[connected(P::Muse), signed_out(P::Codex)], &CodexLogin::Idle);
        let ids: Vec<&str> = rows.iter().map(|row| row.id.as_ref()).collect();
        assert_eq!(ids, vec!["claude-code", "codex", "muse"], "Claude Code, Codex, Muse");
        let muse = rows.iter().find(|row| row.id == "muse").expect("muse row");
        assert!(muse.status.text.contains("a@x.com"), "{:?}", muse.status);
        assert!(!muse.status.text.starts_with("Connected"), "the ✓ says Connected; the line says who");
        assert!(muse.connected && muse.action.is_none(), "Connected shows ✓, no button");
        let codex = rows.iter().find(|row| row.id == "codex").expect("codex row");
        assert_eq!(codex.status, StatusLine::warn("Signed out"));
        assert!(codex.action.as_ref().is_some_and(|def| *def == ProviderActionDef::sign_in()));
    }

    #[test]
    fn too_old_and_timeouts_read_as_the_board_says() {
        let mut old = connected(ProviderId::ClaudeCode);
        old.installed = Installed::yes("2.0.9 (Claude Code)", "/bin/claude");
        old.advisory = Advisory::TooOld { need: "2.1.276".into() };
        let rows = build_rows(&[old], &CodexLogin::Idle);
        let claude = &rows[0];
        assert_eq!(claude.status, StatusLine::warn("2.0.9 is older than Baaz supports (2.1.276)"));
        assert_eq!(claude.action, Some(ProviderActionDef::update()));
        assert!(!claude.connected, "too old offers Update, not ✓");
        let mut slow = connected(ProviderId::Muse);
        slow.auth = Auth::Unknown;
        slow.advisory = Advisory::cant_run("timed out after 5s", true);
        let rows = build_rows(&[slow], &CodexLogin::Idle);
        let muse = rows.iter().find(|row| row.id == "muse").expect("muse row");
        assert_eq!(muse.status, StatusLine::bad("Couldn’t check — the CLI timed out"));
        assert_eq!(muse.action, Some(ProviderActionDef::recheck()));
    }

    #[test]
    fn the_settings_picker_is_the_footers_connected_only() {
        use ProviderId as P;
        let statuses = vec![signed_out(P::Muse), connected(P::ClaudeCode), connected(P::Codex)];
        let picker = default_picker_for(&statuses, P::Codex, true).expect("something is Connected");
        assert_eq!(picker.current, AuiProvider::Codex, "the stored Connected pick shows");
        assert_eq!(picker.choices, vec![AuiProvider::Claude, AuiProvider::Codex], "Connected only, row order");
        assert!(picker.open);
        let picker = default_picker_for(&statuses, P::Muse, false).expect("something is Connected");
        assert_eq!(picker.current, AuiProvider::Claude, "a signed-out pick shows the first Connected");
        assert!(default_picker_for(&[signed_out(P::Muse)], P::Muse, false).is_none(), "nothing ready");
    }

    #[test]
    fn the_footer_defaults_to_the_first_connected_in_row_order() {
        use ProviderId as P;
        // docs/65 §1 case (c): Muse installed but signed out, only Claude
        // Code signed in — new sessions start in Claude Code.
        let statuses = vec![signed_out(P::Muse), connected(P::ClaudeCode), connected(P::Codex)];
        assert_eq!(connect_default(&statuses, P::Muse), Some(P::ClaudeCode));
        assert_eq!(connect_default(&statuses, P::Codex), Some(P::Codex), "a Connected pick stays");
        assert_eq!(connected_choices(&statuses), vec![P::ClaudeCode, P::Codex], "Connected only, row order");
        assert_eq!(connect_default(&[signed_out(P::Muse)], P::Muse), None, "nothing ready");
        let mut off = connected(P::Codex);
        off.enabled = false;
        assert_eq!(connect_default(&[signed_out(P::Muse), off], P::Muse), None, "a disabled provider is no default");
    }

    #[test]
    fn a_codex_row_follows_its_sign_in() {
        let waiting = CodexLogin::Waiting { auth_url: "https://example.invalid/auth".into() };
        let rows = build_rows(&[signed_out(ProviderId::Codex)], &waiting);
        let codex = rows.iter().find(|row| row.id == "codex").expect("codex row");
        assert_eq!(codex.status, StatusLine::busy("Finish signing in with your browser…"));
        assert_eq!(codex.action, Some(ProviderActionDef::cancel()));
        let failed = CodexLogin::Failed { reason: "no browser".into() };
        let rows = build_rows(&[signed_out(ProviderId::Codex)], &failed);
        let codex = rows.iter().find(|row| row.id == "codex").expect("codex row");
        assert_eq!(codex.status, StatusLine::warn("no browser"));
        assert_eq!(codex.action, Some(ProviderActionDef::sign_in()), "try again");
    }

    #[test]
    fn the_codex_login_runs_start_waiting_completed_then_reprobes() {
        let mut io = ScriptedIo::new(vec![
            r#"{"id":2,"result":{"authUrl":"https://example.invalid/auth"}}"#,
            r#"{"method":"account/login/completed","params":{}}"#,
        ]);
        let cancel = AtomicBool::new(false);
        let mut state = CodexLogin::Idle;
        let terminal =
            drive_codex_login(&mut io, &mut state, &cancel, Instant::now() + Duration::from_secs(60), false, |_| {});
        assert_eq!(terminal, CodexLogin::Completed);
        assert_eq!(state, CodexLogin::Completed, "completed is terminal");
        // The start request went out as chatgpt on the short-lived server.
        assert!(io.written.iter().any(|frame| frame.get("method").and_then(
            serde_json::Value::as_str
        ) == Some("account/login/start")));
        let waiting_seen = CodexLogin::Waiting { auth_url: "https://example.invalid/auth".into() };
        assert_ne!(terminal, waiting_seen, "the run ends Completed, not Waiting");
    }

    /// "Use a code instead": the start asks for `chatgptDeviceCode` and the
    /// answer's code and page reach the row before the person finishes.
    #[test]
    fn the_device_code_flow_reports_the_code_then_completes() {
        let mut io = ScriptedIo::new(vec![
            r#"{"id":2,"result":{"type":"chatgptDeviceCode","loginId":"l1","userCode":"K7QX-9P2M","verificationUrl":"https://auth.openai.com/codex/device"}}"#,
            r#"{"method":"account/login/completed","params":{"success":true}}"#,
        ]);
        let cancel = AtomicBool::new(false);
        let mut state = CodexLogin::Idle;
        let mut seen = Vec::new();
        let terminal = drive_codex_login(&mut io, &mut state, &cancel, Instant::now() + Duration::from_secs(60), true, |begun| {
            seen.push(begun.clone())
        });
        assert_eq!(terminal, CodexLogin::Completed);
        assert_eq!(
            seen,
            vec![CodexLogin::Device { url: "https://auth.openai.com/codex/device".into(), code: "K7QX-9P2M".into() }]
        );
        let start = io
            .written
            .iter()
            .find(|frame| frame.get("method").and_then(serde_json::Value::as_str) == Some("account/login/start"))
            .expect("a start frame");
        assert_eq!(start["params"]["type"], "chatgptDeviceCode");
        let init = io.written.first().expect("initialize first");
        assert!(init["params"]["clientInfo"]["version"].is_string(), "codex 0.144.6 requires clientInfo.version");
    }

    #[test]
    fn the_assist_line_offers_the_link_then_the_code() {
        use aui::screens::AssistRun as R;
        assert!(codex_assist_runs(&CodexLogin::Idle).is_empty());
        assert!(codex_assist_runs(&CodexLogin::Waiting { auth_url: String::new() }).is_empty(), "no link yet");
        let waiting = codex_assist_runs(&CodexLogin::Waiting { auth_url: "https://auth".into() });
        assert!(waiting.contains(&R::Link("copy-link".into(), "Copy the link".into())));
        assert!(waiting.contains(&R::Link("use-code".into(), "Use a code instead".into())));
    }

    /// The one-time code stands on Codex's own row and card, with the words
    /// for it, never in the line under the last row.
    #[test]
    fn the_device_code_stands_on_the_codex_row() {
        let device = CodexLogin::Device { url: "https://auth.openai.com/codex/device".into(), code: "K7QX-9P2M".into() };
        assert!(codex_assist_runs(&device).is_empty(), "not in the assist line");
        let want = Some(DeviceCode { place: "auth.openai.com/codex/device".into(), code: "K7QX-9P2M".into() });
        let rows = build_rows(&[signed_out(ProviderId::Codex)], &device);
        for row in &rows {
            assert_eq!(row.device, if row.id == "codex" { want.clone() } else { None }, "{}", row.id);
        }
        let codex = rows.iter().find(|row| row.id == "codex").expect("codex row");
        assert_eq!(codex.status, StatusLine::busy("Waiting for the code in your browser…"));
        let card = crate::settings_providers::card_data(&signed_out(ProviderId::Codex), &device, false);
        assert_eq!((card.device, card.status), (want, codex.status.clone()));
        // The browser flow waits on no code.
        let waiting = CodexLogin::Waiting { auth_url: "https://auth".into() };
        assert!(build_rows(&[signed_out(ProviderId::Codex)], &waiting).iter().all(|row| row.device.is_none()));
    }

    /// Every installed row shows its CLI's version; a too-old row says it in
    /// the status line instead, and a missing CLI has none.
    #[test]
    fn rows_show_the_cli_version() {
        let mut claude = connected(ProviderId::ClaudeCode);
        claude.installed = Installed::yes("2.1.276 (Claude Code)", "/bin/claude");
        let mut codex = signed_out(ProviderId::Codex);
        codex.installed = Installed::yes("codex-cli 0.172.0", "/bin/codex");
        let mut muse = signed_out(ProviderId::Muse);
        muse.installed = Installed::No;
        let version = |rows: &[ConnectRowData], n: usize| rows[n].version.as_ref().map(|v| v.to_string());
        let rows = build_rows(&[claude.clone(), codex, muse], &CodexLogin::Idle);
        assert_eq!(version(&rows, 0).as_deref(), Some("2.1.276"));
        assert_eq!(version(&rows, 1).as_deref(), Some("0.172.0"));
        assert_eq!(version(&rows, 2), None);
        claude.advisory = Advisory::TooOld { need: "9.0.0".into() };
        assert_eq!(version(&build_rows(&[claude], &CodexLogin::Idle), 0), None);
    }

    /// Installed, and nobody has answered who is signed in yet: Checking,
    /// with no button to press (it flashed "not verified" + Sign in).
    #[test]
    fn a_pending_sign_in_reads_checking_with_no_button() {
        let mut muse = connected(ProviderId::Muse);
        muse.auth = Auth::Unknown;
        let rows = build_rows(&[muse.clone()], &CodexLogin::Idle);
        let row = rows.iter().find(|row| row.id == "muse").expect("muse row");
        assert_eq!((&row.status, &row.action, row.connected), (&StatusLine::busy("Checking…"), &None, false));
        muse.auth = Auth::Unverified;
        let rows = build_rows(&[muse], &CodexLogin::Idle);
        let row = rows.iter().find(|row| row.id == "muse").expect("muse row");
        assert_eq!(row.action, Some(ProviderActionDef::sign_in()), "an answer that failed keeps its way in");
    }

    #[test]
    fn cancel_ends_a_waiting_codex_login() {
        let mut state = CodexLogin::Waiting { auth_url: "https://example.invalid/auth".into() };
        state.cancel();
        assert_eq!(state, CodexLogin::Cancelled);
    }

    #[test]
    fn a_cancelled_codex_login_never_completes() {
        let mut io = ScriptedIo::new(vec![]);
        let cancel = AtomicBool::new(true);
        let mut state = CodexLogin::Idle;
        let terminal =
            drive_codex_login(&mut io, &mut state, &cancel, Instant::now() + Duration::from_secs(60), false, |_| {});
        assert_eq!(terminal, CodexLogin::Cancelled);
    }

    #[test]
    fn a_failed_start_fails_the_row_with_the_servers_reason() {
        let mut io = ScriptedIo::new(vec![
            r#"{"id":2,"error":{"code":-32603,"message":"no browser"}}"#,
        ]);
        let cancel = AtomicBool::new(false);
        let mut state = CodexLogin::Idle;
        let terminal =
            drive_codex_login(&mut io, &mut state, &cancel, Instant::now() + Duration::from_secs(60), false, |_| {});
        assert!(matches!(terminal, CodexLogin::Failed { .. }));
    }

    #[test]
    fn claude_sign_in_types_but_never_runs_and_installs_are_exact() {
        assert_eq!(
            install_command(ProviderId::ClaudeCode),
            Some("curl -fsSL https://claude.ai/install.sh | bash")
        );
        assert_eq!(install_command(ProviderId::Codex), Some("curl -fsSL https://chatgpt.com/codex/install.sh | sh"));
        assert_eq!(ProviderId::Codex.update_command(), Some("codex update"));
        assert_eq!(install_command(ProviderId::Muse), None);
        for id in ProviderId::all() {
            assert!(!docs_url(id).is_empty(), "{id:?} names its docs");
        }
    }

    #[test]
    fn a_missing_muse_offers_one_get_link_and_never_a_command() {
        // docs/65 S1: Settings once typed `curl … www.muse.dev/install.sh | bash`;
        // muse.dev is another product (it redirects to sonatype.com). Muse has
        // no install command anywhere, and its missing row is one link.
        assert_eq!(ProviderId::Muse.install_command(), None);
        for id in ProviderId::all() {
            assert!(!id.docs_url().contains("muse.dev"), "{id:?} must not link muse.dev");
        }
        assert_eq!(ProviderId::Muse.docs_url(), "https://dev.meta.ai/lp/muse-code");
        let mut status = ProviderStatus::checking(ProviderId::Muse);
        status.installed = crate::provider_status::Installed::No;
        status.checked_at = Some(1);
        let rows = build_rows(&[status.clone()], &CodexLogin::Idle);
        let muse = rows.iter().find(|row| row.id.as_ref() == "muse").expect("muse row");
        let action = muse.action.as_ref().expect("a way in");
        assert_eq!(action.label.as_ref(), "Get Muse");
        assert!(action.external, "Get Muse ↗ leaves the app");
        assert_eq!(action.style, aui::screens::ActionStyle::Secondary);
        let actions = crate::settings_providers::actions_for(&status);
        assert_eq!(
            actions.iter().map(|a| a.label.as_ref()).collect::<Vec<_>>(),
            vec!["Re-check", "Get Muse"],
            "Settings shows the one link, no Install"
        );
        // The other two install, with no Docs beside it (the board).
        let mut claude = ProviderStatus::checking(ProviderId::ClaudeCode);
        claude.installed = crate::provider_status::Installed::No;
        claude.checked_at = Some(1);
        let rows = build_rows(&[claude], &CodexLogin::Idle);
        let row = rows.iter().find(|row| row.id.as_ref() == "claude-code").expect("claude row");
        assert_eq!(row.action, Some(ProviderActionDef::install()));
    }

    #[test]
    fn the_signed_out_banner_names_the_provider_and_its_way_back() {
        assert_eq!(
            signed_out_banner_text(ProviderId::Codex),
            "Codex is signed out. Sign in to send."
        );
    }

    #[gpui::test]
    fn acp_connect_check_uses_the_agent_id_and_enables_continue(cx: &mut gpui::TestAppContext) {
        use gpui::AppContext as _;
        use std::os::unix::fs::PermissionsExt as _;
        let held = hermetic_scripted(None);
        let dir = &held.4;
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../provider-acp/tests/fixtures");
        let plan = fixture.join("files.jsonl");
        let program = dir.join("agent");
        let state = dir.join("agent-state");
        std::fs::create_dir(&state).unwrap();
        std::fs::copy(fixture.join("acp_agent.py"), &program).unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        let agent = baaz_core::acp_agents::Agent::new(
            "Test Agent".into(), program.to_string_lossy().into_owned(), vec![
                "--state".into(), state.to_string_lossy().into_owned(),
                "--plan".into(), format!("{}#die", plan.display()),
                "--plan".into(), plan.to_string_lossy().into_owned(),
            ], Vec::new(),
        );
        let id: SharedString = agent.id().to_owned().into();
        let registry = crate::providers::Registry::for_window(crate::runtime::Lanes::Spawn, Default::default())
            .with_test_acp_agent(dir, agent);
        let vc = cx.add_empty_window();
        let screen = vc.update(|_, cx| {
            let overlays = cx.new(|_| crate::overlays::Overlays::default());
            let model = cx.new(|_| ProviderStatusModel::new(overlays.clone(), None));
            cx.new(|cx| {
                let mut screen = ConnectScreen::new(model, overlays, cx);
                screen.agent_registry = registry.clone();
                screen
            })
        });
        let rows = |vc: &mut gpui::VisualTestContext| vc.update(|_, cx| screen.read(cx).rows(cx).0);
        let check = |vc: &mut gpui::VisualTestContext, id| {
            vc.update(|_, cx| screen.update(cx, |screen, cx| {
                screen.intent(ConnectIntent::Provider(ProviderIntent { id, action: ProviderAction::Recheck }), cx);
            }));
        };
        let before = rows(vc);
        check(vc, "unknown-agent".into());
        vc.run_until_parked();
        let ignored = rows(vc);
        check(vc, id.clone());
        let busy = rows(vc);
        vc.run_until_parked();
        let failed = rows(vc);
        check(vc, id.clone());
        vc.run_until_parked();
        let ready = rows(vc);
        restore_scripted(held);

        assert!(before.iter().all(|row| !row.connected));
        assert_eq!(before, ignored, "an unknown agent ID must not run the check");
        let row = busy.last().unwrap();
        assert_eq!(row.id, id);
        assert_eq!(row.status, StatusLine::busy("Checking…"));
        assert!(row.action.is_none());
        assert!(failed.iter().all(|row| !row.connected));
        let row = failed.last().unwrap();
        assert!(row.status.text.contains("the agent did not shake hands"), "{}", row.status.text);
        assert_eq!(row.action.as_ref().map(|action| action.label.as_ref()), Some("Check again"));
        assert_eq!(ready.iter().filter(|row| row.connected).map(|row| &row.id).collect::<Vec<_>>(), [&id],
            "the verified ACP row alone must enable Continue");
    }

    /// The mixed script behind the connect captures: Muse Connected, Claude
    /// signed out, Codex missing.
    fn mixed_script() -> String {
        serde_json::json!([
            {"provider": "muse",
             "installed": {"Yes": {"version": "1.4.0", "path": "/usr/local/bin/muse"}},
             "auth": {"SignedIn": {"email": "ada@example.com", "plan": "Pro", "method": "account"}},
             "enabled": true, "advisory": "None", "checked_at": 1790000000, "usage": null},
            {"provider": "claude-code",
             "installed": {"Yes": {"version": "2.1.276", "path": "/opt/homebrew/bin/claude"}},
             "auth": "SignedOut",
             "enabled": true, "advisory": "None", "checked_at": 1790000000, "usage": null},
            {"provider": "codex", "installed": "No", "auth": "Unknown",
             "enabled": true, "advisory": "None", "checked_at": 1790000000, "usage": null},
        ])
        .to_string()
    }

    /// Task 4.4: the connect screen is its own region entity over the
    /// shared provider model. Its footer menu (an entry on the overlay
    /// stack, which notifies — plan 4.9b) and a Codex sign-in moving on the
    /// model (which the screen observes) land on the screen; the root is
    /// never notified. Draws once
    /// first, so the screen stands as a capture shows it.
    #[gpui::test]
    fn the_connect_screen_follows_its_menu_and_the_model_without_notifying_the_root(cx: &mut gpui::TestAppContext) {
        use gpui::AppContext as _;
        use std::cell::Cell;
        use std::rc::Rc;
        let script = mixed_script();
        let held = hermetic_scripted(Some(&script));
        let dir = held.4.clone();
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let baaz = vc.update(|window, cx| {
            cx.new(|cx| {
                crate::app::Harness::new(
                    crate::Args { login: crate::LoginSample::Connect, ..crate::Args::test(&dir) },
                    crate::runtime::CaptureToken::default(),
                    window,
                    cx,
                )
            })
        });
        vc.draw(
            gpui::point(gpui::px(0.), gpui::px(0.)),
            gpui::size(gpui::px(1440.), gpui::px(900.)),
            |_, _| baaz.clone().into_any_element(),
        );
        vc.run_until_parked();
        let (screen, model) = vc.update(|_, cx| (baaz.read(cx).connect_screen.clone(), baaz.read(cx).provider_model.clone()));
        let overlays = vc.update(|_, cx| baaz.read(cx).overlays.clone());
        let (screen_notes, root_notes, stack_notes) =
            (Rc::new(Cell::new(0usize)), Rc::new(Cell::new(0usize)), Rc::new(Cell::new(0usize)));
        let _watch = vc.update(|_, cx| {
            let (s, r, o) = (screen_notes.clone(), root_notes.clone(), stack_notes.clone());
            (
                cx.observe(&screen, move |_, _| s.set(s.get() + 1)),
                cx.observe(&baaz, move |_, _| r.set(r.get() + 1)),
                cx.observe(&overlays, move |_, _| o.set(o.get() + 1)),
            )
        });
        vc.update(|_, cx| screen.update(cx, |screen, cx| screen.intent(ConnectIntent::ToggleDefaultMenu, cx)));
        let moved = vc.update(|_, cx| model.update(cx, |model, cx| model.step_codex_login("device", cx)));
        assert!(moved.is_ok(), "{moved:?}");
        vc.run_until_parked();
        vc.update(|_, cx| {
            let shown = screen.read(cx);
            assert!(shown.menu_open(cx), "the footer menu opened on the screen");
            assert!(baaz.read(cx).connect_open(cx), "the screen still owns the window");
            assert!(crate::region::Region::covers_page(shown, cx), "an open screen covers Browse's page");
            assert!(
                matches!(model.read(cx).codex_login, CodexLogin::Device { .. }),
                "the sign-in moved on the model"
            );
        });
        // Plan 4.9b: the menu is an entry on the overlay stack, whose own
        // notify redraws the screen (composed uncached in the root's frame);
        // the model's change reaches the screen through its observer.
        assert!(stack_notes.get() >= 1, "the stack is notified for the menu: {}", stack_notes.get());
        assert!(screen_notes.get() >= 1, "the screen is notified for the model: {}", screen_notes.get());
        assert_eq!(root_notes.get(), 0, "the root is not notified for the screen's own state");
        restore_scripted(held);
    }

    /// The `--login connect` capture boots into the connect screen with the
    /// scripted mixed rows, Continue gated open, and leaving (Continue or
    /// Skip) ends first run. Draws once, so a render panic fails here.
    #[gpui::test]
    fn the_connect_sample_boots_into_the_connect_screen(cx: &mut gpui::TestAppContext) {
        use gpui::AppContext as _;
        let script = mixed_script();
        let held = hermetic_scripted(Some(&script));
        let dir = held.4.clone();
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let baaz = vc.update(|window, cx| {
            cx.new(|cx| {
                crate::app::Harness::new(
                    crate::Args { login: crate::LoginSample::Connect, ..crate::Args::test(&dir) },
                    crate::runtime::CaptureToken::default(),
                    window,
                    cx,
                )
            })
        });
        vc.update(|_, cx| {
            let harness = baaz.read(cx);
            assert!(harness.connect_open(cx), "the connect sample boots into the screen");
            assert_eq!(harness.provider_statuses(cx).len(), 3);
            assert!(
                crate::connect::continue_enabled(harness.provider_statuses(cx)),
                "Muse Connected gates Continue open"
            );
        });
        vc.draw(
            gpui::point(gpui::px(0.), gpui::px(0.)),
            gpui::size(gpui::px(1440.), gpui::px(900.)),
            |_, _| baaz.clone().into_any_element(),
        );
        // Leaving ends first run — but the flag never writes in
        // deterministic mode, so drop the hermeticity first.
        std::env::remove_var("BAAZ_DETERMINISTIC");
        vc.update(|_, cx| {
            baaz.update(cx, |harness, cx| {
                harness.finish_connect(cx);
                // A first run moves on to "Where will you work?"; the folder step opens the shell.
                assert!(harness.connect_open(cx), "the screen stands for its folder step");
                assert_eq!(harness.connect_screen.read(cx).step, ConnectStep::Folder);
            })
        });
        assert!(
            !crate::provider_status::is_first_run(),
            "Continue/Skip sets onboarding_completed"
        );
        restore_scripted(held);
    }

    /// No script, no rows reported: every row reads Checking, Continue is
    /// gated shut, and the screen still draws.
    #[gpui::test]
    fn the_connect_screen_without_a_script_reads_checking(cx: &mut gpui::TestAppContext) {
        use gpui::AppContext as _;
        let held = hermetic_scripted(None);
        let dir = held.4.clone();
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let baaz = vc.update(|window, cx| {
            cx.new(|cx| {
                crate::app::Harness::new(
                    crate::Args { login: crate::LoginSample::Connect, ..crate::Args::test(&dir) },
                    crate::runtime::CaptureToken::default(),
                    window,
                    cx,
                )
            })
        });
        vc.update(|_, cx| {
            let harness = baaz.read(cx);
            assert!(harness.connect_open(cx));
            assert!(!crate::connect::continue_enabled(harness.provider_statuses(cx)));
        });
        vc.draw(
            gpui::point(gpui::px(0.), gpui::px(0.)),
            gpui::size(gpui::px(1440.), gpui::px(900.)),
            |_, _| baaz.clone().into_any_element(),
        );
        restore_scripted(held);
    }

    /// The returning launch: cached statuses and no first run opens the
    /// shell, never the connect screen and never the sign-in screen.
    #[gpui::test]
    fn a_returning_launch_lands_in_the_shell(cx: &mut gpui::TestAppContext) {
        use gpui::AppContext as _;
        let script = mixed_script();
        let held = hermetic_scripted(Some(&script));
        let dir = held.4.clone();
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let baaz = vc.update(|window, cx| {
            cx.new(|cx| {
                crate::app::Harness::new(
                    crate::Args { login: crate::LoginSample::SignedIn, ..crate::Args::test(&dir) },
                    crate::runtime::CaptureToken::default(),
                    window,
                    cx,
                )
            })
        });
        vc.update(|_, cx| {
            assert!(
                !baaz.read(cx).connect_open(cx),
                "a returning launch never shows the connect screen"
            );
        });
        vc.draw(
            gpui::point(gpui::px(0.), gpui::px(0.)),
            gpui::size(gpui::px(1440.), gpui::px(900.)),
            |_, _| baaz.clone().into_any_element(),
        );
        restore_scripted(held);
    }

    #[test]
    fn headline_mapping_covers_every_state() {
        use aui::screens::ProviderHeadline as H;
        use ProviderId as P;
        // Pending (never reported this launch) always reads Checking.
        assert_eq!(headline_for(&ProviderStatus::checking(P::Muse)), H::Checking);
        // Every reported state maps onto its own headline.
        let mut disabled = connected(P::Muse);
        disabled.enabled = false;
        assert_eq!(headline_for(&disabled), H::Disabled);
        let mut missing = connected(P::ClaudeCode);
        missing.installed = Installed::No;
        assert_eq!(headline_for(&missing), H::NotInstalled);
        let mut cant = connected(P::Codex);
        cant.advisory = Advisory::cant_run("boom", false);
        assert_eq!(headline_for(&cant), H::CantRun);
        assert_eq!(headline_for(&signed_out(P::Codex)), H::SignedOut);
        let mut unverified = connected(P::ClaudeCode);
        unverified.auth = Auth::Unverified;
        assert_eq!(headline_for(&unverified), H::Unverified);
        assert_eq!(headline_for(&connected(P::Muse)), H::Connected);
        let _ = Headline::Checking;
    }
}
