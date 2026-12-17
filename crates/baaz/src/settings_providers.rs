//! Settings → Providers: one card per provider from the status service
//! (design `docs/23-providers-connect.md` §4).
//!
//! The Settings page's Providers section is a `Note` plus one Enabled
//! switch per provider (`provider-enabled:<wire>` ids, flipping through
//! [`Harness::flip_provider_enabled`]). The section's page — the overview
//! plus one sub-page per provider
//! ([`SettingsPage::render_content`](crate::settings::SettingsPage::render_content))
//! — renders one [`provider_card`](aui::screens::provider_card) per
//! provider from the live statuses.
//!
//! The overview ends in a "Set up providers…" row into the first-run
//! connect screen ([`Harness::open_connect_screen`]), which also serves
//! a returning person — the rows refresh from the status cache.
//!
//! Sign-in/out never touch the owner's real accounts from automation:
//! the actions exist in the UI, but verification runs them against the
//! scripted [`AuthCommander`] below, and every binary run sets
//! `BAAZ_STATE_DIR=$(mktemp -d)`.

use aui::data::{settings_row, switch, SwitchIntent};
use aui_tokens::TextRole;
#[cfg(feature = "probe")]
#[cfg(test)]
use aui::overlay::{SettingsRow, SettingsSection};
use aui::screens::{ProviderAction, ProviderActionDef, ProviderCardData, ProviderIntent, StatusLine};
use aui_tokens::{ActiveAui, AuiStyled};
use gpui::{prelude::*, px, AnyElement, App, Context, SharedString, Window};
use aui::util::v_flex;

use crate::app::Harness;
use crate::settings::SettingsPage;
use crate::overlays::{Dialog, DialogAction};
use crate::provider_status::{Headline, ProviderStatus};
use crate::providers::ProviderId;
use crate::layout::LayoutGlobal as _;
use crate::providers::ProviderMark as _;

/// The Settings rail section id. `settings:providers` opens it.
pub(crate) const PROVIDERS_SECTION_ID: &str = "providers";

/// The card's top-row buttons (D5 B4): the text Re-check always, then the
/// state's one action — Update when too old, Sign out when Connected, Sign
/// in when signed out or unverified, Install (or "Get Muse ↗") when
/// missing. Checking, Disabled and Can't run have only the Re-check.
pub(crate) fn actions_for(status: &ProviderStatus) -> Vec<ProviderActionDef> {
    let mut actions = vec![ProviderActionDef::recheck_text()];
    let headline = status.headline();
    if headline != Headline::Checking
        && crate::connect::too_old(status).is_some()
        && status.provider.update_command().is_some()
    {
        actions.push(ProviderActionDef::update());
        return actions;
    }
    match headline {
        Headline::Connected => actions.push(ProviderActionDef::sign_out()),
        Headline::SignedOut | Headline::Unverified => actions.push(ProviderActionDef::sign_in()),
        Headline::NotInstalled if status.provider.install_command().is_none() => {
            actions.push(crate::connect::get_action(status.provider));
        }
        Headline::NotInstalled => actions.push(ProviderActionDef::install()),
        Headline::CantRun | Headline::Checking | Headline::Disabled => {}
    }
    actions
}

/// What a provider's row on the Providers overview carries at its right
/// (N-49, docs/95 3.3).
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum OverviewControl {
    /// The one way forward for a provider that cannot run yet: Sign in,
    /// Install (or "Get Muse ↗"), Update.
    Action(ProviderActionDef),
    /// The "Offer in the composer" switch, at this value: a usable
    /// provider, or one the person switched off.
    Offer(bool),
}

/// The overview control for `status`: a provider the person turned off
/// keeps its switch (off), so it can be turned back on; an enabled one that
/// needs signing in, installing or updating shows that action instead of a
/// switch reading "on" beside "Signed out"; the rest show the switch.
pub(crate) fn overview_control(status: &ProviderStatus) -> OverviewControl {
    if !status.enabled {
        return OverviewControl::Offer(false);
    }
    actions_for(status)
        .into_iter()
        .find(|def| def.style == aui::screens::ActionStyle::Primary || def.external)
        .map(OverviewControl::Action)
        .unwrap_or(OverviewControl::Offer(true))
}

/// The full card data for one status: the status line ("Connected ·
/// email · plan", an API key said with a warning dot, too old, Not
/// installed…) and the state actions. While Codex signs in from here its
/// card follows the flow like its connect row: a spinner and Cancel. Pure,
/// so tests drive every state without a window.
pub(crate) fn card_data(status: &ProviderStatus, codex: &crate::connect::CodexLogin, details_open: bool) -> ProviderCardData {
    use crate::connect::CodexLogin;
    let mut line = crate::connect::status_line(status, true);
    let mut actions = actions_for(status);
    if status.provider == ProviderId::Codex && status.headline() != Headline::Connected {
        match codex {
            CodexLogin::Waiting { .. } | CodexLogin::Device { .. } => {
                line = crate::connect::codex_waiting_line(codex);
                actions = vec![ProviderActionDef::recheck_text(), ProviderActionDef::cancel()];
            }
            CodexLogin::Completed => line = StatusLine::busy("Signed in — checking…"),
            CodexLogin::Failed { reason } => line = StatusLine::warn(reason.clone()),
            CodexLogin::Idle | CodexLogin::Cancelled => {}
        }
    }
    let mut data = ProviderCardData::new(SharedString::from(status.provider.as_str()), status.provider.icon(), line)
        .actions(actions);
    if status.provider == ProviderId::Codex {
        data = data.assist(crate::connect::codex_assist_runs(codex)).device(crate::connect::codex_device_code(codex));
    }
    data.details(crate::details::card_details(status, details_open))
}

/// What a provider card is waiting on after a press.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProviderBusy {
    /// A re-probe is running; `after_sign_out` when it follows a sign-out,
    /// so the toast it ends in can say whether the sign-out took.
    Checking {
        /// The probe follows a confirmed sign-out.
        after_sign_out: bool,
    },
    /// The sign-out command is running.
    SigningOut,
}

/// `data` while `busy`: the status line says what is running and the
/// buttons step aside, so a second press cannot start a second run.
pub(crate) fn with_busy(mut data: ProviderCardData, busy: Option<ProviderBusy>) -> ProviderCardData {
    match busy {
        None => data,
        Some(busy) => {
            data.status = StatusLine::busy(match busy {
                ProviderBusy::Checking { after_sign_out: false } => "Checking…",
                ProviderBusy::Checking { after_sign_out: true } => "Signed out — checking…",
                ProviderBusy::SigningOut => "Signing out…",
            });
            data.actions.clear();
            data
        }
    }
}

/// The toast a settled press ends in: what the person asked, and what the
/// re-probe found. `(title, body)`.
pub(crate) fn settled_toast(status: &ProviderStatus, after_sign_out: bool) -> (String, String) {
    let name = status.provider.label();
    let found = status.headline_text();
    if after_sign_out {
        if status.headline() == Headline::Connected {
            (format!("{name} still reads signed in"), found)
        } else {
            (format!("Signed out of {name}"), "Sign in again from its card.".to_owned())
        }
    } else {
        (format!("{name} checked"), found)
    }
}

/// The providers a composer menu may list: the enabled ones, in the one
/// provider order. A disabled provider disappears from the composer's
/// provider menu and from the new-session provider choice.
pub(crate) fn visible_provider_ids(statuses: &[ProviderStatus]) -> Vec<ProviderId> {
    ProviderId::all().into_iter().filter(|id| statuses.iter().any(|s| s.provider == *id && s.enabled)).collect()
}

/// The live-service version of [`visible_provider_ids`].
pub(crate) fn live_visible_provider_ids() -> Vec<ProviderId> {
    visible_provider_ids(&crate::provider_status::live_statuses())
}

/// The provider new sessions start on when the person has not picked one
/// (or picked one that is now off or missing): the first Connected, then the
/// first installed, then the first enabled, in the one provider order. No provider
/// is the default for being Muse (docs/50 P1).
pub(crate) fn default_new_provider(statuses: &[ProviderStatus]) -> Option<ProviderId> {
    choose_default_provider(statuses, acp_default_state().as_ref())
}

fn acp_default_state() -> Option<provider::registry::ConfiguredAgentState> {
    crate::runtime::acp_agents()?.default_agent().map(|(_, state)| state)
}

fn choose_default_provider(
    statuses: &[ProviderStatus],
    acp: Option<&provider::registry::ConfiguredAgentState>,
) -> Option<ProviderId> {
    use crate::provider_status::{Headline, Installed};
    use provider::registry::ConfiguredAgentAuth;
    let acp = acp.filter(|state| !state.command_missing);
    let enabled: Vec<&ProviderStatus> = ProviderId::registered()
        .filter(|id| *id != ProviderId::Acp || acp.is_some())
        .filter_map(|id| statuses.iter().find(|s| s.provider == id && s.enabled))
        .collect();
    enabled.iter().find(|s| {
        if s.provider == ProviderId::Acp {
            acp.is_some_and(|state| state.auth == ConfiguredAgentAuth::Ready)
        } else {
            s.headline() == Headline::Connected
        }
    }).or_else(|| {
        enabled.iter().find(|s| matches!(s.installed, Installed::Yes { .. }))
    }).or_else(|| {
        enabled.iter().find(|s| s.provider != ProviderId::Acp)
    }).map(|s| s.provider)
}

/// Whether `id` can start a session now: on, and not found missing.
pub(crate) fn usable_provider(statuses: &[ProviderStatus], id: ProviderId) -> bool {
    use crate::provider_status::Installed;
    use provider::registry::ConfiguredAgentAuth;
    if id == ProviderId::Acp {
        return acp_default_state().is_some_and(|state| {
            !state.command_missing && statuses.iter().any(|s| s.provider == id && s.enabled
                && (state.auth == ConfiguredAgentAuth::Ready || matches!(s.installed, Installed::Yes { .. })))
        });
    }
    statuses.iter().any(|s| s.provider == id && s.enabled && s.installed != Installed::No)
}

/// [`default_new_provider`] over the live statuses; the first provider in
/// the one order when nothing is enabled at all.
pub(crate) fn live_default_new_provider() -> ProviderId {
    default_new_provider(&crate::provider_status::live_statuses()).unwrap_or_else(ProviderId::first)
}

/// The quiet banner an opened session on a disabled provider shows
/// instead of starting a child.
pub(crate) fn disabled_banner(id: ProviderId) -> String {
    format!("{} is disabled in Settings — Enable", id.label())
}

/// Where the card's Docs button goes.
pub(crate) fn docs_url(id: ProviderId) -> &'static str {
    id.docs_url()
}

// ------------------------------------------------------------ sign out

/// What confirming sign-out says: the title names the provider, the
/// detail names the real command — a CLI sign-out signs the CLI out on
/// this Mac, not just Baaz out of it.
pub(crate) fn signout_confirm(id: ProviderId) -> (String, String) {
    (format!("Sign out of {}?", id.label()), id.descriptor().sign_out_note.to_owned())
}

/// The sign-out surface behind [`run_sign_out`]: scripted in tests, real
/// processes and RPC in production. Never run against the owner's real
/// accounts except through the UI's own confirm.
pub trait AuthCommander: Send + Sync {
    /// Run `program` with `args` (Claude's `auth logout`).
    fn run_shell(&self, program: &str, args: &[&str]) -> Result<String, String>;
    /// Codex `account/logout` over a short-lived app-server.
    fn codex_logout(&self, program: &str) -> Result<(), String>;
    /// Muse's logout path (`account/logout` on the existing connection).
    fn muse_logout(&self);
}

/// What [`run_sign_out`] will do, for tests to assert before it runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SignOutStep {
    /// A real subprocess: `claude auth logout`.
    Shell {
        /// The binary.
        program: String,
        /// Its argv.
        args: Vec<String>,
    },
    /// Codex `account/logout` against this binary.
    CodexLogout {
        /// The resolved `codex` binary.
        program: String,
    },
    /// Muse's `account/logout` on the existing connection.
    MuseLogout,
}

/// The steps signing `id` out takes (exactly one).
pub(crate) fn signout_steps(
    id: ProviderId,
    resolved: Option<std::path::PathBuf>,
) -> Vec<SignOutStep> {
    // The binary the probe resolved, not the bare name: a Dock launch's
    // PATH holds neither `~/.local/bin` nor an nvm install (docs/65 §1).
    let program = |name: &str| {
        resolved
            .as_ref()
            .map(|program| program.to_string_lossy().into_owned())
            .unwrap_or_else(|| name.into())
    };
    // Over its own connection; over its own child's wire; else the
    // CLI's sign-out command.
    let binary = id.descriptor().binaries.first().copied().unwrap_or_default();
    if id.has(provider::ProviderTrait::AccountOnConnection) {
        vec![SignOutStep::MuseLogout]
    } else if id.has(provider::ProviderTrait::DeviceCodeSignIn) {
        vec![SignOutStep::CodexLogout { program: program(binary) }]
    } else {
        let args = id.descriptor().sign_out_args.unwrap_or_default();
        vec![SignOutStep::Shell { program: program(binary), args: args.iter().map(|arg| (*arg).into()).collect() }]
    }
}

/// Run the sign-out steps through `commander`. The caller confirms first
/// and re-probes after.
pub(crate) fn run_sign_out(id: ProviderId, commander: &dyn AuthCommander) -> Result<(), String> {
    for step in signout_steps(id, crate::provider_status::binary_path(id)) {
        match step {
            SignOutStep::Shell { program, args } => {
                let argv: Vec<&str> = args.iter().map(String::as_str).collect();
                commander.run_shell(&program, &argv).map(|_| ())?;
            }
            SignOutStep::CodexLogout { program } => commander.codex_logout(&program)?,
            SignOutStep::MuseLogout => commander.muse_logout(),
        }
    }
    Ok(())
}

/// The production commander: a real `claude auth logout` subprocess and
/// a real short-lived app-server `account/logout`. (Muse's logout rides
/// the existing connection, so its arm is a no-op here — the caller runs
/// it on the UI thread instead.)
pub struct LiveCommander;

/// The auth-subprocess [`std::process::Command`] (`claude auth logout`
/// and its kin): a pure builder — no process spawned — so tests assert
/// the scrub on the built command via `get_envs`.
///
/// Sign-out changes the owner's own account, so no Baaz
/// `CLAUDE_CONFIG_DIR` is set: the child reads the owner's real
/// `~/.claude`, exactly what the sign-out clears. The inherited
/// desktop-agent env is still scrubbed per-`Command` (see
/// [`provider::child_env`]).
pub(crate) fn auth_command(program: &str, args: &[&str]) -> std::process::Command {
    let mut command = std::process::Command::new(program);
    command.args(args).env("PATH", provider::env_path::child_path_for(std::path::Path::new(program)));
    provider::child_env::scrub_command(&mut command);
    command
}

impl AuthCommander for LiveCommander {
    fn run_shell(&self, program: &str, args: &[&str]) -> Result<String, String> {
        provider::runtime::run::output(&auth_command(program, args))
            .map_err(|error| format!("could not run {program}: {error}"))
            .and_then(|output| {
                if output.status.success() {
                    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
                } else {
                    Err(format!(
                        "{program} answered {}: {}",
                        output.status,
                        String::from_utf8_lossy(&output.stderr).trim()
                    ))
                }
            })
    }

    fn codex_logout(&self, program: &str) -> Result<(), String> {
        codex_account_logout(program)
    }

    fn muse_logout(&self) {}
}

/// Codex `account/logout` over a short-lived app-server: handshake, one
/// request, hang up. Blocking; call it off the UI thread.
pub(crate) fn codex_account_logout(program: &str) -> Result<(), String> {
    use crossbeam_channel::unbounded;
    use provider_codex::child::RunningChild;
    use provider_codex::fold::CodexFold;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;
    let (events, _dropped) = unbounded();
    let child = RunningChild::spawn(
        program,
        &[],
        Arc::new(Mutex::new(CodexFold::new())),
        events,
    )
    .map_err(|error| format!("could not spawn {program} app-server: {error}"))?;
    let timeout = Duration::from_secs(12);
    let result = (|| {
        child
            .send_frame(provider_codex::child::initialize_request(
                child.next_request_id(),
                env!("CARGO_PKG_VERSION"),
            ))
            .map_err(|error| error.reason)?;
        child
            .send_notification(
                "initialized",
                provider_codex::child::initialized_notification()["params"].clone(),
            )
            .map_err(|error| format!("the session child is unreachable: {error}"))?;
        child
            .send_request_with_timeout("account/logout", serde_json::json!({}), timeout)
            .map(|_| ())
            .map_err(|error| error.reason)
    })();
    child.shutdown();
    result
}

// ------------------------------------------------------------- sign in

/// How the card's Sign in starts, per provider. Y5's flows are not on
/// this branch, so these are the spec's fallbacks: Muse reuses today's
/// login screen (which becomes its sign-in sheet), Claude prefills the
/// dock terminal with `claude auth login` (typed, not run), Codex starts
/// `account/login/start {type: chatgpt}` and opens the returned URL.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SignInPlan {
    /// Back to the login screen's method choice (Muse's sign-in sheet).
    MuseSheet,
    /// The setup sheet with `claude auth login` typed, not run.
    ClaudeSheet,
    /// Start the ChatGPT login and open this provider's auth URL.
    CodexBrowser,
}

/// The sign-in start for `id`. Pure, so tests drive it.
pub(crate) fn signin_plan(id: ProviderId) -> SignInPlan {
    if id.has(provider::ProviderTrait::AccountOnConnection) {
        SignInPlan::MuseSheet
    } else if id.has(provider::ProviderTrait::DeviceCodeSignIn) {
        SignInPlan::CodexBrowser
    } else {
        SignInPlan::ClaudeSheet
    }
}

// ------------------------------------------------------------------ UI

/// The Providers section: a note plus one Enabled switch per provider,
/// reading the live statuses. The switches flip through
/// [`Harness::flip_provider_enabled`] (`provider-enabled:<wire>` ids,
/// routed by [`parse_enabled_row`]); the cards live on the Providers
/// overview and sub-pages
/// ([`SettingsPage::render_content`](crate::settings::SettingsPage::render_content)).
#[cfg(feature = "probe")]
#[cfg(test)]
pub(crate) fn providers_section() -> SettingsSection {
    let statuses = crate::provider_status::live_statuses();
    let mut rows = vec![SettingsRow::Note {
        text: SharedString::from(
            "One card per provider — sign in or out, re-check, or switch one off. Details on the Providers page.",
        ),
    }];
    for status in &statuses {
        rows.push(SettingsRow::Switch {
            id: SharedString::from(format!("provider-enabled:{}", status.provider.as_str())),
            label: SharedString::from(format!("Offer {} in the composer", status.provider.label())),
            detail: Some(SharedString::from(status.headline_text())),
            on: status.enabled,
        });
    }
    SettingsSection {
        id: SharedString::from(PROVIDERS_SECTION_ID),
        label: SharedString::from("Providers"),
        rows,
    }
}

/// Whether row id `id` is a provider Enabled switch, and which provider
/// it names. Pure, so tests drive it without a window.
pub(crate) fn parse_enabled_row(id: &str) -> Option<ProviderId> {
    let wire = id.strip_prefix("provider-enabled:")?;
    ProviderId::parse_known(wire)
}

/// The providers whose sessions Baaz scopes down to its own tools — the
/// only ones whose Settings › MCP section carries a "Use my own MCP
/// servers" switch (Z5): each one
/// whose adapter declares the switch's line. A provider whose sessions
/// ride a shared child never spawns through a scoped argv and declares
/// none.
pub(crate) fn own_mcp_providers() -> Vec<ProviderId> {
    ProviderId::all().into_iter().filter(|id| id.descriptor().own_mcp_note.is_some()).collect()
}

/// The switch label, identical on both cards.
pub(crate) fn use_own_mcp_label() -> &'static str {
    "Use my own MCP servers"
}

/// The switch detail per provider: what off/on means, plus the
/// sessions-started-after-the-change sentence the task requires the row
/// to carry. Pure, so tests drive it without a window.
pub(crate) fn use_own_mcp_detail(id: ProviderId) -> &'static str {
    id.descriptor().own_mcp_note.unwrap_or_default()
}

/// The switch state for `id` in `layout`. A provider with no switch (see
/// [`own_mcp_providers`]) reads false.
pub(crate) fn use_own_mcp_state(layout: &crate::layout::Layout, id: ProviderId) -> bool {
    layout.use_own_mcp.inherits(id)
}

/// Settings › MCP: for each provider, what its own config
/// files name ([`provider::ProviderDescriptor::mcp_listing`], read from
/// files, never by running its CLI), or `None` for a provider with no such
/// file. A capture and a test read the adapters' recorded fixtures, never
/// the person's files. Read when the page opens, never per frame.
pub(crate) fn read_mcp_listings() -> Vec<(ProviderId, Option<provider::McpListing>)> {
    let scripted = cfg!(all(test, feature = "probe")) || crate::runtime::state_isolated();
    ProviderId::all().into_iter().map(|id| (id, id.descriptor().mcp_listing.map(|read| read(scripted)))).collect()
}

/// The name every adapter registers Baaz's own bridge under (each
/// adapter's `terminal::SERVER_NAME`).
const BAAZ_MCP_SERVER: &str = "baaz";

/// The words a listed server's state wears: what a new session does with
/// it, given the provider's switch. `None` for a provider with no switch.
pub(crate) fn mcp_entry_state(id: ProviderId, layout: &crate::layout::Layout) -> Option<&'static str> {
    own_mcp_providers().contains(&id).then(|| if use_own_mcp_state(layout, id) { "Loads" } else { "Off" })
}

/// The Settings provider pages' own rows: the MCP switch and the move
/// row read only the layout and the facts the root pushes.
impl SettingsPage {
    /// Settings › MCP: first the servers the person added in Baaz, with
    /// "Add an MCP server" and each one's Edit and Remove (docs/90 4.6,
    /// [`crate::settings_mcp`]); then one section per provider in the one
    /// provider order, titled by its own name — its "Use my own MCP
    /// servers" switch (when it has one), the built-in bridge when passed,
    /// whether its sessions get the added servers
    /// (while any are added), then each server and plugin its
    /// config files name, read-only, with whether a new session loads it.
    /// The note says which files were read and what loads that no file
    /// names. Those per-provider rows are read-only: Baaz never adds, edits
    /// or removes a server in a CLI's own files.
    pub(crate) fn settings_mcp_page(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = cx.aui().colors;
        let state_word = |key: String, word: &'static str, label: String, cx: &App| {
            gpui::div()
                .id(SharedString::from(format!("settings-mcp-state-{key}")))
                .flex_none()
                .ui(TextRole::Caption, cx)
                .text_color(p.fg_muted)
                .role(gpui::Role::Label)
                .aria_label(label)
                .child(word)
        };
        let mut page = v_flex().w_full().gap(px(crate::settings::SETTINGS_SECTION_GAP)).child(self.added_mcp_section(cx));
        let any_added = !self.mcp_added.servers.is_empty();
        for (id, listing) in self.mcp.clone() {
            if id == ProviderId::Acp {
                if let Some(catalog) = crate::runtime::acp_agents() {
                    for (agent, state) in catalog.statuses() {
                        let Some(given) = state.bridge_given else { continue };
                        let row = if given {
                            settings_row(BAAZ_MCP_SERVER)
                                .description("Baaz's terminal, browser, and pane tools.")
                                .control(state_word(format!("{}-baaz", agent.id()), "Passed", "Built-in tools passed to the agent".into(), cx))
                        } else {
                            settings_row("No servers passed")
                        };
                        page = page.child(aui::data::section(agent.name).rows(vec![row.into_any_element()]));
                    }
                }
                continue;
            }
            let mut rows = Vec::new();
            if own_mcp_providers().contains(&id) {
                rows.push(self.use_own_mcp_row(id, cx));
            }
            rows.push(
                settings_row(BAAZ_MCP_SERVER)
                    .description("Baaz's terminal and browser tools. Every session has them.")
                    .control(state_word(format!("{}-baaz", id.as_str()), "Always on", format!("baaz server, {}: always on", id.label()), cx))
                    .into_any_element(),
            );
            if any_added {
                let (word, detail) = if crate::settings_mcp::takes_added(id) {
                    ("Loads", "The servers above reach each new session.")
                } else {
                    ("Not passed", "These sessions cannot take servers added in Baaz.")
                };
                rows.push(
                    settings_row("Added in Baaz")
                        .description(detail)
                        .control(state_word(format!("{}-added", id.as_str()), word, format!("Servers added in Baaz, {}: {}", id.label(), word.to_lowercase()), cx))
                        .into_any_element(),
                );
            }
            let entry_state = mcp_entry_state(id, crate::layout::Layout::get(cx));
            let mut note = None;
            if let Some(listing) = listing {
                if listing.entries.is_empty() {
                    rows.push(
                        settings_row("None of your own")
                            .description("The files below name no servers or plugins.")
                            .into_any_element(),
                    );
                }
                for entry in &listing.entries {
                    let kind = if entry.plugin { "Plugin" } else { "Server" };
                    let mut row = settings_row(entry.name.clone()).description(kind);
                    if let Some(word) = entry_state {
                        row = row.control(state_word(
                            format!("{}-{}", id.as_str(), entry.name),
                            word,
                            format!("{kind} {}, {}: {}", entry.name, id.label(), word.to_lowercase()),
                            cx,
                        ));
                    }
                    rows.push(row.into_any_element());
                }
                let files: Vec<String> = listing.sources.iter().map(|path| crate::layout::tilde_path(path)).collect();
                note = Some(format!("Read from {}. {}", files.join(" and "), listing.unlisted));
            }
            let mut group = aui::data::section(id.label().to_string()).rows(rows);
            if let Some(note) = note {
                group = group.note(note);
            }
            page = page.child(gpui::div().debug_selector(move || format!("settings-mcp-{}", id.as_str())).child(group));
        }
        page.into_any_element()
    }

    /// Flip a "Use my own MCP servers" switch and persist it. Sessions
    /// started after the flip build their argv with (on) or without (off)
    /// Baaz's scoping; live sessions keep the argv they spawned with.
    pub(crate) fn flip_use_own_mcp(&mut self, id: ProviderId, on: bool, cx: &mut Context<Self>) {
        crate::layout::Layout::update(cx, |layout| layout.use_own_mcp.set(id, on));
    }

    /// The "Use my own MCP servers" row heading a provider's section on
    /// Settings › MCP (moved there from the provider sub-page in 8.8): the
    /// library's settings row, its switch flipping through
    /// [`Self::flip_use_own_mcp`].
    pub(crate) fn use_own_mcp_row(&self, id: ProviderId, cx: &mut Context<Self>) -> AnyElement {
        let on = use_own_mcp_state(crate::layout::Layout::get(cx), id);
        let flip = cx.listener(move |this: &mut Self, _: &SwitchIntent, _, cx| {
            this.flip_use_own_mcp(id, !on, cx);
        });
        settings_row(use_own_mcp_label())
            .description(use_own_mcp_detail(id))
            .control(
                switch(SharedString::from(format!("providers-use-own-mcp-{}", id.as_str())), on, false)
                    .accessibility_label(SharedString::from(format!("{} · {}", use_own_mcp_label(), id.label())))
                    .on_intent(move |intent, window, cx| flip(&intent, window, cx)),
            )
            .into_any_element()
    }

}

impl Harness {
    /// Flip a provider Enabled switch from either the section rows or a
    /// card. Persists through the status cache; a disabled provider
    /// stops being probed and leaves the composer menu.
    pub(crate) fn flip_provider_enabled(&mut self, id: ProviderId, on: bool, cx: &mut Context<Self>) {
        crate::provider_status::set_provider_enabled(id, on);
        // A re-enable re-probes at once so its card stops reading stale;
        // a disable needs no probe (probes skip disabled providers).
        if on {
            crate::provider_status::recheck_provider(id);
        }
        // A disabled pick is never the default for new sessions again.
        if !on && self.default_provider_id(cx) == Some(id) {
            let fallback = live_default_new_provider();
            self.provider_model.update(cx, |model, _| model.choose_new_provider(fallback));
        }
        cx.notify();
    }

    /// One provider intent from a card: switch, re-check, sign in/out,
    /// install, docs.
    pub(crate) fn handle_provider_intent(
        &mut self,
        intent: ProviderIntent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // An id no registered provider answers to does nothing.
        let Some(id) = ProviderId::parse_known(intent.id.as_ref()) else { return };
        match intent.action {
            ProviderAction::SetEnabled(on) => self.flip_provider_enabled(id, on, cx),
            ProviderAction::Recheck => self.recheck_with_feedback(id, false, cx),
            ProviderAction::SignIn => self.begin_provider_signin(id, window, cx),
            ProviderAction::SignOut => self.ask_provider_signout(id, cx),
            ProviderAction::Install => self.open_setup_sheet(id, crate::setup::SetupKind::Install, window, cx),
            ProviderAction::Update => self.open_setup_sheet(id, crate::setup::SetupKind::Update, window, cx),
            ProviderAction::Cancel => {
                if id == ProviderId::Codex {
                    self.provider_model.update(cx, |model, _| model.cancel_codex_login());
                }
            }
            ProviderAction::Docs => {
                cx.open_url(docs_url(id));
            }
            // Details fold on the Settings page itself
            // (`SettingsPage::provider_intent`), never here.
            ProviderAction::ToggleDetails => {}
            ProviderAction::ChangePath => self.choose_provider_path(id, cx),
            ProviderAction::ClearPath => self.set_provider_path(id, None, cx),
            ProviderAction::CopyDiagnostics => self.copy_provider_diagnostics(id, cx),
        }
    }

    /// Store `path` as the binary Baaz runs for `id` (`None`: back to the
    /// one found on PATH) and re-check the provider against it; the card
    /// the root draws redraws.
    fn set_provider_path(&mut self, id: ProviderId, path: Option<&std::path::Path>, cx: &mut Context<Self>) {
        crate::details::set_path_override(id, path);
        crate::provider_status::recheck_provider(id);
        cx.notify();
    }

    /// "Change path…": a file panel for the binary Baaz should run; the
    /// choice is stored (D5 B4) and the provider re-checked against it.
    fn choose_provider_path(&mut self, id: ProviderId, cx: &mut Context<Self>) {
        let paths = crate::file_panel::pick_paths(true, false, false, Some("Use"), cx);
        cx.spawn(async move |this, cx| {
            let Some(paths) = paths.await else { return };
            let Some(path) = paths.into_iter().next() else { return };
            let _ = this.update(cx, |this, cx| this.set_provider_path(id, Some(&path), cx));
        })
        .detach();
    }

    /// "Copy diagnostics": collected off the UI thread (it runs the CLI),
    /// then put on the clipboard with a toast saying so.
    fn copy_provider_diagnostics(&mut self, id: ProviderId, cx: &mut Context<Self>) {
        let status = crate::provider_status::live_statuses()
            .into_iter()
            .find(|status| status.provider == id)
            .unwrap_or_else(|| ProviderStatus::checking(id));
        let collect = cx.background_spawn(async move { crate::details::collect(id, &status) });
        cx.spawn(async move |this, cx| {
            let text = collect.await;
            let _ = this.update(cx, |this, cx| {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
                this.overlays.update(cx, |overlays, cx| {
                    overlays.toast(format!("{} diagnostics copied", id.label()), "Paste them where you need them.", cx);
                });
            });
        })
        .detach();
    }

    /// Raise the sign-out confirm. The detail names the real command, so
    /// the person knows this signs the CLI out on this Mac.
    pub(crate) fn ask_provider_signout(&mut self, id: ProviderId, cx: &mut Context<Self>) {
        let (title, detail) = signout_confirm(id);
        self.set_dialog(
            cx,
            Dialog {
                title,
                detail,
                kind: aui::overlay::DialogKind::Warning,
                primary: "Sign out",
                action: DialogAction::ProviderSignOut,
                archive_target: Some(id.as_str().to_owned()),
            },
        );
    }

    /// Run a confirmed sign-out, then re-probe so the card follows.
    /// Sign-outs run off the UI thread; the re-probe lands after.
    pub(crate) fn confirm_provider_signout(
        &mut self,
        id: ProviderId,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_dialog(cx);
        if id.has(provider::ProviderTrait::AccountOnConnection) {
            // Its logout path: `account/logout` on the existing
            // connection, applied like any other sign-out.
            self.logout(cx);
            crate::provider_status::refresh_muse_status();
            return;
        }
        // The CLI sign-outs run off the UI thread through the same seam
        // the tests script. The card says "Signing out…" meanwhile, then
        // re-probes; a failure is a toast, never only a log line (owner,
        // 2026-10-29: confirming Sign out looked like nothing happened).
        self.provider_model.update(cx, |model, cx| model.mark_signing_out(id, cx));
        let run = cx.background_spawn(async move { run_sign_out(id, &LiveCommander) });
        cx.spawn(async move |this, cx| {
            let result = run.await;
            let _ = this.update(cx, |this, cx| match result {
                Ok(()) => this.recheck_with_feedback(id, true, cx),
                Err(error) => {
                    eprintln!("baaz: sign out of {}: {error}", id.as_str());
                    this.provider_model.update(cx, |model, cx| model.sign_out_failed(id, error, cx));
                }
            });
        })
        .detach();
    }

    /// Re-probe `id` with the card saying so
    /// ([`ProviderStatusModel::recheck_with_feedback`](crate::provider_model::ProviderStatusModel::recheck_with_feedback)).
    pub(crate) fn recheck_with_feedback(&mut self, id: ProviderId, after_sign_out: bool, cx: &mut Context<Self>) {
        self.provider_model.update(cx, |model, cx| model.recheck_with_feedback(id, after_sign_out, cx));
    }

    /// Start a sign-in: the Muse sheet, the setup sheet with `claude auth
    /// login` typed, or the Codex browser flow.
    pub(crate) fn begin_provider_signin(
        &mut self,
        id: ProviderId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match signin_plan(id) {
            // Over the Settings page, like every other sign-in (D5 B3).
            SignInPlan::MuseSheet => {
                self.open_muse_sheet(cx);
            }
            SignInPlan::ClaudeSheet => self.open_setup_sheet(id, crate::setup::SetupKind::SignIn, window, cx),
            // The one Codex sign-in: the connect screen's, which keeps its
            // app-server alive until `account/login/completed` and runs it
            // with the login-shell PATH (docs/65 §3.1 #10).
            SignInPlan::CodexBrowser => self.provider_model.update(cx, |model, cx| model.begin_codex_signin(cx)),
        }
    }
}

#[cfg(feature = "probe")]
#[cfg(test)]
mod tests {

    fn p1_status(id: ProviderId, installed: crate::provider_status::Installed, auth: crate::provider_status::Auth) -> ProviderStatus {
        let mut status = ProviderStatus::checking(id);
        status.installed = installed;
        status.auth = auth;
        // Probed: a row never checked reads Checking, never Connected.
        status.checked_at = Some(1);
        status
    }

    #[test]
    fn an_empty_acp_catalog_cannot_win_the_default_picker_from_a_stale_status() {
        use crate::provider_status::{Auth, Installed};
        let stale = p1_status(ProviderId::Acp, Installed::yes("1.0", "/bin/stand-in"), Auth::Unverified);
        let built_ins = ProviderId::all().into_iter().filter(|id| *id != ProviderId::Acp).map(|id| {
            p1_status(id, Installed::No, Auth::Unknown)
        });
        let statuses: Vec<_> = built_ins.chain([stale.clone()]).collect();
        assert_ne!(default_new_provider(&statuses), Some(ProviderId::Acp));
        assert_eq!(default_new_provider(std::slice::from_ref(&stale)), None);
        assert!(!usable_provider(&[stale], ProviderId::Acp), "a stale status cannot make an absent agent usable");
    }

    #[test]
    fn an_available_acp_agent_can_become_the_default_after_its_probe() {
        use crate::provider_status::{Auth, Installed};
        use provider::registry::ConfiguredAgentState;
        let available = ConfiguredAgentState::default();
        let missing = ConfiguredAgentState { command_missing: true, ..Default::default() };
        let mut status = p1_status(ProviderId::Acp, Installed::No, Auth::Unknown);
        assert_eq!(choose_default_provider(std::slice::from_ref(&status), Some(&available)), None);
        status.installed = Installed::yes("", "/bin/test-agent");
        assert_eq!(choose_default_provider(std::slice::from_ref(&status), Some(&available)), Some(ProviderId::Acp));
        assert_eq!(choose_default_provider(std::slice::from_ref(&status), Some(&missing)), None);
        assert_eq!(choose_default_provider(&[status], None), None);
    }

    /// docs/50 P1: new sessions start on what can run, never on Muse for
    /// being Muse — the first Connected, then the first installed.
    #[test]
    fn the_default_provider_is_the_first_that_can_run() {
        use crate::provider_status::{Auth, Installed};
        let signed_in = || Auth::SignedIn { email: Some("a@b".into()), plan: None, method: None, source: None };
        let yes = || Installed::yes("1.0", "/bin/x");
        // Claude connected, Muse missing: Claude.
        let statuses = [
            p1_status(ProviderId::Muse, Installed::No, Auth::Unknown),
            p1_status(ProviderId::ClaudeCode, yes(), signed_in()),
            p1_status(ProviderId::Codex, Installed::No, Auth::Unknown),
        ];
        assert_eq!(default_new_provider(&statuses), Some(ProviderId::ClaudeCode));
        assert!(!usable_provider(&statuses, ProviderId::Muse), "a missing Muse is not usable");
        // Nothing connected, Codex installed: Codex, not Muse first in line.
        let statuses = [
            p1_status(ProviderId::Muse, Installed::Unknown, Auth::Unknown),
            p1_status(ProviderId::ClaudeCode, Installed::No, Auth::Unknown),
            p1_status(ProviderId::Codex, yes(), Auth::SignedOut),
        ];
        assert_eq!(default_new_provider(&statuses), Some(ProviderId::Codex));
        // Muse connected: Muse, on the same rule as any other.
        let statuses = [
            p1_status(ProviderId::Muse, yes(), signed_in()),
            p1_status(ProviderId::ClaudeCode, yes(), Auth::SignedOut),
        ];
        assert_eq!(default_new_provider(&statuses), Some(ProviderId::Muse));
        // Every one connected: the first in the one provider order (the
        // per-lane CLIs first), never Muse (Gate 4).
        let statuses = [
            p1_status(ProviderId::Muse, yes(), signed_in()),
            p1_status(ProviderId::ClaudeCode, yes(), signed_in()),
            p1_status(ProviderId::Codex, yes(), signed_in()),
        ];
        assert_eq!(default_new_provider(&statuses), Some(ProviderId::ClaudeCode));
        // Nothing known yet (a first launch's Checking rows): the first in the one order.
        let statuses: Vec<ProviderStatus> = ProviderId::all().into_iter().map(ProviderStatus::checking).collect();
        assert_eq!(default_new_provider(&statuses), Some(ProviderId::first()));
        // A disabled provider is never the default.
        let mut off = p1_status(ProviderId::ClaudeCode, yes(), signed_in());
        off.enabled = false;
        assert_eq!(default_new_provider(&[off]), None);
    }
    use super::*;

    /// Settings › MCP (8.8): a test reads the adapters' fixtures, never the
    /// person's files; the providers with a config file list what it names
    /// (never `baaz`), the others list nothing of their own; a listed
    /// server reads "Off" until its provider's switch is on.
    #[test]
    fn the_mcp_page_lists_each_providers_own_files_and_follows_the_switch() {
        let listings = read_mcp_listings();
        assert_eq!(listings.iter().map(|(id, _)| *id).collect::<Vec<_>>(), ProviderId::all(), "every provider, in the one order");
        for (id, listing) in &listings {
            match listing {
                Some(listing) => {
                    assert!(own_mcp_providers().contains(id), "{id:?} lists servers it has a switch for");
                    assert!(!listing.entries.is_empty(), "{id:?}: the fixture names servers");
                    assert!(listing.entries.iter().all(|e| e.name != BAAZ_MCP_SERVER), "Baaz's own server is its own row");
                    assert!(!listing.unlisted.is_empty(), "{id:?} says what it cannot list");
                }
                None => assert!(!own_mcp_providers().contains(id), "{id:?} has a switch but no listing"),
            }
        }
        let mut layout = crate::layout::Layout::default();
        for id in own_mcp_providers() {
            assert_eq!(mcp_entry_state(id, &layout), Some("Off"));
            layout.use_own_mcp.set(id, true);
            assert_eq!(mcp_entry_state(id, &layout), Some("Loads"));
        }
        for id in ProviderId::all().into_iter().filter(|id| !own_mcp_providers().contains(id)) {
            assert_eq!(mcp_entry_state(id, &layout), None, "no switch, no state word");
        }
    }
    use crate::provider_status::{Advisory, Auth, Installed, ProviderStatus};

    fn status(
        provider: ProviderId,
        installed: Installed,
        auth: Auth,
        enabled: bool,
    ) -> ProviderStatus {
        ProviderStatus {
            provider,
            installed,
            auth,
            enabled,
            advisory: Advisory::None,
            checked_at: Some(1),
            usage: None,
        }
    }

    fn connected() -> ProviderStatus {
        status(
            ProviderId::Codex,
            Installed::yes("0.144.6", "/bin/codex"),
            Auth::SignedIn {
                email: Some("ada@example.com".into()),
                plan: Some("pro".into()),
                method: Some("chatgpt".into()),
                source: None,
            },
            true,
        )
    }

    fn labels(data: &aui::screens::ProviderCardData) -> Vec<String> {
        data.actions.iter().map(|def| def.label.to_string()).collect()
    }

    const IDLE: crate::connect::CodexLogin = crate::connect::CodexLogin::Idle;

    #[test]
    fn connected_card_names_email_plan_and_signs_out() {
        let data = card_data(&connected(), &IDLE, false);
        assert_eq!(data.status, StatusLine::ok("Connected · ada@example.com · pro"));
        assert_eq!(labels(&data), vec!["Re-check", "Sign out"]);
        assert_eq!(data.actions[0].style, aui::screens::ActionStyle::Text, "the card's Re-check is a text button");
    }

    /// A press with no visible answer read as broken (owner, 2026-10-29):
    /// while busy the card names what runs and offers no second press.
    #[test]
    fn a_busy_card_says_what_runs_and_offers_no_buttons() {
        let checking = with_busy(card_data(&connected(), &IDLE, false), Some(ProviderBusy::Checking { after_sign_out: false }));
        assert_eq!(checking.status, StatusLine::busy("Checking…"));
        assert!(checking.actions.is_empty());
        let out = with_busy(card_data(&connected(), &IDLE, false), Some(ProviderBusy::SigningOut));
        assert_eq!(out.status, StatusLine::busy("Signing out…"));
        assert_eq!(with_busy(card_data(&connected(), &IDLE, false), None), card_data(&connected(), &IDLE, false));
    }

    #[test]
    fn a_settled_press_names_what_the_probe_found() {
        assert_eq!(settled_toast(&connected(), false).0, "Codex checked");
        assert_eq!(settled_toast(&connected(), true).0, "Codex still reads signed in");
        let out = status(ProviderId::Codex, Installed::yes("0.153.2", "/bin/codex"), Auth::SignedOut, true);
        assert_eq!(settled_toast(&out, true).0, "Signed out of Codex");
    }

    /// N-49: a switch reading "on" beside "Signed out" or "Not installed"
    /// said two things at once. Such a row offers its one way forward; the
    /// switch, which offers the provider in the composer, comes once it is
    /// usable — and stays for a provider the person switched off.
    #[test]
    fn the_overview_offers_the_way_forward_before_the_switch() {
        let label = |c: OverviewControl| match c {
            OverviewControl::Action(def) => format!("action {}", def.label),
            OverviewControl::Offer(on) => format!("offer {on}"),
        };
        assert_eq!(label(overview_control(&connected())), "offer true");
        let out = status(ProviderId::ClaudeCode, Installed::yes("2.1.276", "/bin/claude"), Auth::SignedOut, true);
        assert_eq!(label(overview_control(&out)), "action Sign in");
        let missing = status(ProviderId::Codex, Installed::No, Auth::Unknown, true);
        assert_eq!(label(overview_control(&missing)), "action Install");
        let off = status(ProviderId::ClaudeCode, Installed::yes("2.1.276", "/bin/claude"), Auth::SignedOut, false);
        assert_eq!(label(overview_control(&off)), "offer false", "switched off: the switch turns it back on");
    }

    #[test]
    fn signed_out_card_signs_in() {
        let data = card_data(
            &status(ProviderId::ClaudeCode, Installed::yes("2.1.276", "/bin/claude"), Auth::SignedOut, true),
            &IDLE,
            false,
        );
        assert_eq!(data.status, StatusLine::warn("Signed out"));
        assert_eq!(labels(&data), vec!["Re-check", "Sign in"]);
    }

    #[test]
    fn an_api_key_login_says_it_bills_per_token() {
        let data = card_data(
            &status(
                ProviderId::ClaudeCode,
                Installed::yes("2.1.276", "/bin/claude"),
                Auth::SignedIn { email: None, plan: None, method: Some("api_key".into()), source: None },
                true,
            ),
            &IDLE,
            false,
        );
        assert_eq!(data.status, StatusLine::warn("Connected · API key · billed per token"));
    }

    #[test]
    fn a_too_old_card_offers_update() {
        let mut old = connected();
        old.installed = Installed::yes("codex-cli 0.120.0", "/bin/codex");
        old.advisory = Advisory::TooOld { need: "0.144.6".into() };
        let data = card_data(&old, &IDLE, false);
        assert_eq!(data.status, StatusLine::warn("0.120.0 is older than Baaz supports (0.144.6)"));
        assert_eq!(labels(&data), vec!["Re-check", "Update"]);
    }

    #[test]
    fn a_codex_card_follows_its_sign_in() {
        let signed_out = status(ProviderId::Codex, Installed::yes("0.144.6", "/bin/codex"), Auth::SignedOut, true);
        let waiting = crate::connect::CodexLogin::Waiting { auth_url: "https://auth".into() };
        let data = card_data(&signed_out, &waiting, false);
        assert_eq!(data.status.tone, aui::screens::StatusTone::Busy);
        assert_eq!(labels(&data), vec!["Re-check", "Cancel"]);
    }

    #[test]
    fn missing_card_installs() {
        let data = card_data(&status(ProviderId::Codex, Installed::No, Auth::Unknown, true), &IDLE, false);
        assert_eq!(data.status, StatusLine::off("Not installed"));
        assert_eq!(labels(&data), vec!["Re-check", "Install"]);
        // Muse has no command to type: its missing card is the one link.
        let muse = card_data(&status(ProviderId::Muse, Installed::No, Auth::Unknown, true), &IDLE, false);
        assert_eq!(labels(&muse), vec!["Re-check", "Get Muse"]);
        assert!(muse.actions[1].external);
    }

    #[test]
    fn cant_run_card_rechecks() {
        let mut cant = status(ProviderId::Codex, Installed::yes("", "/bin/codex"), Auth::Unknown, true);
        cant.advisory = Advisory::cant_run("boom", false);
        let data = card_data(&cant, &IDLE, false);
        assert_eq!(data.status, StatusLine::bad("Couldn’t run — boom"));
        assert_eq!(labels(&data), vec!["Re-check"]);
    }

    #[test]
    fn enabled_row_ids_round_trip() {
        assert_eq!(parse_enabled_row("provider-enabled:codex"), Some(ProviderId::Codex));
        assert_eq!(parse_enabled_row("provider-enabled:claude-code"), Some(ProviderId::ClaudeCode));
        assert_eq!(parse_enabled_row("provider-enabled:muse"), Some(ProviderId::Muse));
        assert_eq!(parse_enabled_row("provider-enabled:nope"), None);
        assert_eq!(parse_enabled_row("auto_title"), None);
    }

    #[test]
    fn visible_ids_skip_disabled() {
        let mut statuses =
            vec![connected(), status(ProviderId::Muse, Installed::No, Auth::Unknown, true)];
        statuses.push(status(
            ProviderId::ClaudeCode,
            Installed::yes("2.1.276", "/bin/claude"),
            Auth::SignedOut,
            false,
        ));
        assert_eq!(
            visible_provider_ids(&statuses),
            vec![ProviderId::Codex, ProviderId::Muse]
        );
    }

    #[test]
    fn signout_confirms_name_the_real_command() {
        let (title, detail) = signout_confirm(ProviderId::ClaudeCode);
        assert!(title.contains("Claude Code"));
        assert!(detail.contains("claude auth logout"));
        assert!(detail.contains("not just in Baaz"));
        let (_, detail) = signout_confirm(ProviderId::Codex);
        assert!(detail.contains("account/logout"));
        let (_, detail) = signout_confirm(ProviderId::Muse);
        assert!(detail.contains("account/logout"));
    }

    struct Recording {
        shells: std::sync::Mutex<Vec<(String, Vec<String>)>>,
        codex: std::sync::Mutex<Vec<String>>,
        muse: std::sync::Mutex<u32>,
    }

    impl AuthCommander for Recording {
        fn run_shell(&self, program: &str, args: &[&str]) -> Result<String, String> {
            self.shells.lock().unwrap().push((
                program.to_owned(),
                args.iter().map(|arg| (*arg).to_owned()).collect(),
            ));
            Ok(String::new())
        }

        fn codex_logout(&self, program: &str) -> Result<(), String> {
            self.codex.lock().unwrap().push(program.to_owned());
            Ok(())
        }

        fn muse_logout(&self) {
            *self.muse.lock().unwrap() += 1;
        }
    }

    /// The sign-out shell carries the scrub and keeps the owner's home:
    /// `CLAUDECODE` is an explicit removal on the built command, while no
    /// Baaz `CLAUDE_CONFIG_DIR` is set — `claude auth logout` signs the
    /// owner's real account out, not a Baaz shadow. (Codex's logout rides
    /// `RunningChild::spawn`, scrubbed in `provider-codex`.)
    #[test]
    fn the_signout_shell_is_scrubbed_and_keeps_the_owner_home() {
        let _lock = crate::connect::SCRUB_ENV_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let previous = std::env::var_os("CLAUDECODE");
        std::env::set_var("CLAUDECODE", "1");
        let command = auth_command("claude", &["auth", "logout"]);
        if let Some(previous) = previous {
            std::env::set_var("CLAUDECODE", previous);
        } else {
            std::env::remove_var("CLAUDECODE");
        }
        let envs: Vec<_> = command.get_envs().collect();
        assert!(
            envs.iter().any(|(name, value)| *name == "CLAUDECODE" && value.is_none()),
            "sign-out removes the desktop inheritance: {envs:?}"
        );
        assert!(
            !envs.iter().any(|(name, _)| *name == "CLAUDE_CONFIG_DIR" || *name == "CODEX_HOME"),
            "one account per provider — the owner's home stands: {envs:?}"
        );
    }

    #[test]
    fn auth_children_carry_the_login_path() {
        // From the Dock the inherited PATH lacks ~/.local/bin and nvm: the
        // sign-out and the Codex sign-in run with the login-shell PATH and
        // the program's own directory (docs/65 §3.1 #10), which comes after
        // the login order since docs/90 4.9.
        for command in [
            auth_command("/opt/tools/claude", &["auth", "logout"]),
            crate::connect::codex_login_command("/opt/tools/codex"),
        ] {
            let path = command
                .get_envs()
                .find(|(name, _)| *name == "PATH")
                .and_then(|(_, value)| value)
                .map(|value| value.to_string_lossy().into_owned())
                .expect("PATH is set");
            assert!(path.starts_with(&*provider::env_path::login_path().to_string_lossy()), "the login order first: {path}");
            assert!(path.split(':').any(|dir| dir == "/opt/tools"), "the program's own dir is on it: {path}");
        }
    }

    #[test]
    fn signout_runs_the_right_command() {
        let commander = Recording {
            shells: std::sync::Mutex::new(Vec::new()),
            codex: std::sync::Mutex::new(Vec::new()),
            muse: std::sync::Mutex::new(0),
        };
        run_sign_out(ProviderId::ClaudeCode, &commander).unwrap();
        {
            let shells = commander.shells.lock().unwrap();
            assert_eq!(shells.len(), 1);
            assert!(shells[0].0.ends_with("claude"), "the claude binary: {:?}", shells[0].0);
            assert_eq!(shells[0].1, vec!["auth".to_owned(), "logout".to_owned()]);
        }
        // The resolved binary, never the bare name a Dock PATH can't find;
        // the bare name only when nothing resolved.
        assert_eq!(
            signout_steps(ProviderId::ClaudeCode, Some("/Users/a/.local/bin/claude".into())),
            vec![SignOutStep::Shell {
                program: "/Users/a/.local/bin/claude".into(),
                args: vec!["auth".into(), "logout".into()],
            }]
        );
        assert_eq!(
            signout_steps(ProviderId::ClaudeCode, None),
            vec![SignOutStep::Shell { program: "claude".into(), args: vec!["auth".into(), "logout".into()] }]
        );
        assert!(commander.codex.lock().unwrap().is_empty());
        run_sign_out(ProviderId::Codex, &commander).unwrap();
        assert_eq!(commander.codex.lock().unwrap().len(), 1);
        run_sign_out(ProviderId::Muse, &commander).unwrap();
        assert_eq!(*commander.muse.lock().unwrap(), 1);
    }

    #[test]
    fn signin_plans_match_the_spec_fallbacks() {
        assert_eq!(signin_plan(ProviderId::Muse), SignInPlan::MuseSheet);
        assert_eq!(
            signin_plan(ProviderId::ClaudeCode),
            SignInPlan::ClaudeSheet
        );
        assert_eq!(signin_plan(ProviderId::Codex), SignInPlan::CodexBrowser);
    }

    #[test]
    fn disabled_banner_names_the_provider() {
        assert_eq!(
            disabled_banner(ProviderId::ClaudeCode),
            "Claude Code is disabled in Settings — Enable"
        );
    }

    #[test]
    fn the_own_mcp_switch_belongs_to_both_scoped_providers_only() {
        // Z5: Claude Code and Codex cards gain the row; Muse never does.
        assert_eq!(own_mcp_providers(), vec![ProviderId::ClaudeCode, ProviderId::Codex]);
        assert_eq!(use_own_mcp_label(), "Use my own MCP servers");
        // The detail names the off/on contract per provider plus the
        // sessions-started-after-the-change sentence.
        for (id, owned) in [
            (ProviderId::Codex, "~/.codex/config.toml servers and plugins load too"),
            (ProviderId::ClaudeCode, "your Claude Code MCP servers and connectors load too"),
        ] {
            let detail = use_own_mcp_detail(id);
            assert!(
                detail.contains("Off: sessions see Baaz's tools and the servers added above, nothing else."),
                "{id:?}: off names the default"
            );
            assert!(detail.contains(owned), "{id:?}: on names the owner's servers");
            assert!(
                detail.contains("Applies to sessions started after this change."),
                "{id:?}: the row says when it applies"
            );
        }
        // State reads the layout; Muse reads false with no switch.
        let mut layout = crate::layout::Layout::default();
        assert!(!use_own_mcp_state(&layout, ProviderId::Codex));
        assert!(!use_own_mcp_state(&layout, ProviderId::ClaudeCode));
        assert!(!use_own_mcp_state(&layout, ProviderId::Muse));
        layout.use_own_mcp.codex = true;
        layout.use_own_mcp.claude_code = true;
        assert!(use_own_mcp_state(&layout, ProviderId::Codex));
        assert!(use_own_mcp_state(&layout, ProviderId::ClaudeCode));
        assert!(!use_own_mcp_state(&layout, ProviderId::Muse));
    }
}
