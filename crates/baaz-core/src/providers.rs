//! The provider registry: the backends a new session can start on
//!.
//!
//! Each backend is an adapter crate's registration: a
//! [`ProviderDescriptor`] declaring the facts
//! (label, binaries, install and update commands, docs, version floor,
//! modes, and the traits that name what it offers beyond the seam) and a
//! [`ProviderFactory`](provider::ProviderFactory) that opens its lanes.
//! [`ProviderId`] is the app's handle on one registration; this module is
//! the one place that names the adapter crates' registrations (its
//! `REGISTRATIONS` table. The rest of the app asks the registry for its
//! traits, labels and factories. ACP is always registered and is offered
//! once the person configures at least one agent ([`ProviderId::all`]).
//!
//! Capability maps are read live from the adapter that owns the evidence
//! (its descriptor's `capabilities`): this registry never re-probes and
//! keeps no hand-copied table, so a fixture that upgrades a cell upgrades
//! the UI with it.
//!
//! # One session, one serving lane
//!
//! A session is served by exactly one lane, decided at session creation
//! from the app's `session::SessionHost`'s provider id and then never
//! changed: there is deliberately no way to switch a live session's
//! provider — the id lives in a private field on the view with no setter,
//! set once from the host at construction. A provider whose sessions share
//! one child ([`provider::ProviderTrait::SharedChild`]) hands out lanes on
//! it; the others spawn a child per lane.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use provider::{
    Capability, CapabilityState, Provider, ProviderDescriptor, ProviderError, ProviderRegistry, ProviderTrait,
    SharedChild, UnknownProvider,
};

pub use provider_acp::configured_agent_id as configured_acp_agent_id;

/// Every adapter this build registers, in the one provider order.
///
/// This table's order is the order every list of providers shows —
/// the first-run Connect rows, Settings › Providers, the "New sessions
/// start in" menus, the composer's provider menu, the account menu's usage
/// bars, Continue in…, the import offers:
/// each reads [`ProviderId::all`], and none keeps an order of its own. The
/// per-lane CLIs first (Claude Code, Codex), the shared-child provider
/// after them, a provider the person configures last.
static REGISTRATIONS: &[&provider::Registration] = &[
    &provider_claude_code::registry::REGISTRATION,
    &provider_codex::registry::REGISTRATION,
    &provider_muse::registry::REGISTRATION,
    &provider_acp::registry::REGISTRATION,
];

/// Which backend a session belongs to: the app's handle on one registry
/// entry, by its key. Fixed at session creation; a live session never
/// changes lanes.
///
/// Serialized as the descriptor's key (`muse`, `claude-code`, `codex`,
/// `acp`) for the provider-status cache ([`ProviderId::as_str`]); reading
/// one back accepts only a registered key. Every value names a
/// registration: the field is private, and the only ways to one are the
/// registry itself and the named handles below.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct ProviderId(&'static str);

/// The named registrations used by the app.
#[allow(non_upper_case_globals)]
impl ProviderId {
    /// The `provider-muse` registration.
    pub const Muse: ProviderId = ProviderId("muse");
    /// The `provider-claude-code` registration.
    pub const ClaudeCode: ProviderId = ProviderId("claude-code");
    /// The `provider-codex` registration.
    pub const Codex: ProviderId = ProviderId("codex");
    /// Configured Agent Client Protocol agents share this registration.
    pub const Acp: ProviderId = ProviderId("acp");
}

impl std::fmt::Debug for ProviderId {
    /// The key in the old enum's spelling (`ClaudeCode`), so a logged or
    /// asserted id reads as it always did.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let camel: String = self
            .0
            .split('-')
            .map(|word| {
                let mut chars = word.chars();
                chars.next().map(|first| first.to_uppercase().chain(chars).collect::<String>()).unwrap_or_default()
            })
            .collect();
        f.write_str(&camel)
    }
}

impl serde::Serialize for ProviderId {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.0)
    }
}

impl<'de> serde::Deserialize<'de> for ProviderId {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        ProviderId::parse_known(&raw).ok_or_else(|| serde::de::Error::custom(UnknownProvider(raw)))
    }
}

impl ProviderId {
    /// The declaration each handle stands for: its registration's.
    pub fn descriptor(self) -> &'static ProviderDescriptor {
        REGISTRATIONS
            .iter()
            .find(|registration| registration.descriptor.key == self.0)
            .map(|registration| registration.descriptor)
            .expect("every ProviderId names a registration")
    }

    /// Every registration, offered or not: what a stored record or a flag
    /// is read against.
    pub fn registered() -> impl Iterator<Item = ProviderId> {
        REGISTRATIONS.iter().map(|registration| ProviderId(registration.descriptor.key))
    }

    /// Every offered provider, in registration order. ACP is offered when
    /// the person's catalog has an agent or an isolated capture scripts one.
    pub fn all() -> Vec<ProviderId> {
        Self::offered(crate::runtime::acp_scripted() ||
            crate::runtime::acp_agents().is_some_and(|catalog| !catalog.is_empty()))
    }

    fn offered(acp: bool) -> Vec<ProviderId> {
        ProviderId::registered().filter(|id| *id != ProviderId::Acp || acp).collect()
    }

    /// The first provider in the one order: the fallback where one is
    /// wanted and nothing is known (never a provider for being itself —
    /// docs/50 P1).
    pub fn first() -> ProviderId {
        ProviderId::all().into_iter().next().expect("a provider is always offered")
    }

    /// Whether this provider declares `trait_`.
    pub fn has(self, trait_: ProviderTrait) -> bool {
        self.descriptor().has(trait_)
    }

    /// The first registered provider declaring `trait_`: how the app
    /// reaches "the provider with a billing tier" without naming it.
    pub fn with(trait_: ProviderTrait) -> Option<ProviderId> {
        ProviderId::all().into_iter().find(|id| id.has(trait_))
    }

    /// The provider whose sessions share one child the window keeps
    /// ([`ProviderTrait::SharedChild`]): whose account, usage and start the
    /// connection-level code follows. The first provider when none declares
    /// it.
    pub fn shared_child() -> ProviderId {
        ProviderId::with(ProviderTrait::SharedChild).unwrap_or_else(ProviderId::first)
    }

    /// The provider that keeps its own session list
    /// ([`ProviderTrait::NativeSessionList`]): the one whose listing,
    /// index facts, captures and local drafts become sidebar rows. The first
    /// provider when none declares it.
    pub fn native_lister() -> ProviderId {
        ProviderId::with(ProviderTrait::NativeSessionList).unwrap_or_else(ProviderId::first)
    }

    /// The wire id: what the session host, records and the CLI flag carry.
    pub fn as_str(self) -> &'static str {
        self.descriptor().key
    }

    /// The provider `raw` names — a registered key, or a model-vendor
    /// route a provider declares (`--provider echo`). Anything else is an
    /// error, never a fallback to some provider: a record written by a
    /// build that knows a provider this one does not stays unopened.
    pub fn resolve(raw: &str) -> Result<ProviderId, UnknownProvider> {
        ProviderId::registered()
            .find(|id| id.descriptor().answers_to(raw))
            .ok_or_else(|| UnknownProvider(raw.to_owned()))
    }

    /// Parse a stored key strictly: `None` for a key no registry entry
    /// owns (a route is not a stored key). What a stored record's provider
    /// is read with.
    pub fn parse_known(raw: &str) -> Option<ProviderId> {
        ProviderId::registered().find(|id| id.as_str() == raw)
    }

    /// The key this provider's per-project model/effort defaults live under
    /// in [`crate::projects::ProjectDefaults`]: the canonical wire id, so
    /// every spelling of one backend reads the one stored default and a
    /// pick on one lane never becomes another lane's start model.
    pub fn defaults_key(self) -> &'static str {
        self.as_str()
    }

    /// The switcher label: a human name, never the wire id.
    pub fn label(self) -> &'static str {
        self.descriptor().label
    }

    /// The composer placeholder for a session on this provider: the person
    /// is asking this provider, so the empty composer names it.
    pub fn composer_placeholder(self) -> String {
        format!("Ask {}, or type / for commands", self.label())
    }

    /// The needs-you banner headline: whoever the session runs on is the
    /// one waiting on the person.
    pub fn waiting_headline(self) -> String {
        format!("{} is waiting for you.", self.label())
    }
}

/// A recording some registered provider reads, folded with no child: the
/// provider whose own recording it is, and the fold — what `--replay`
/// opens. `None` when no registered provider reads it.
pub fn replay(recording: &str) -> Option<(ProviderId, provider::Replay)> {
    let client = crate::conn::connect_info();
    REGISTRATIONS.iter().find_map(|registration| {
        let replay = (registration.factory)(&client).replay(recording)?;
        Some((ProviderId(registration.descriptor.key), replay))
    })
}

/// What app copy calls an agent when no one provider is meant: no
/// session, a tab no session owns, a sentence about every provider
/// (no provider name in app copy except on
/// that provider's own row). Lower case, for mid-sentence use.
pub const THE_AGENT: &str = "the agent";

/// The label of the provider whose sessions share one child, for copy
/// about that connection (starting it, losing it, signing in over it):
/// its own words, read from its descriptor. "The agent" when no provider
/// shares a child.
pub fn shared_label() -> &'static str {
    Registry::shared_id().map_or("The agent", ProviderId::label)
}

/// The capability map for one registry entry, read from the adapter crate
/// that owns the evidence — never a hand-copied table. A fixture that
/// upgrades a cell there upgrades this answer with it; the human reasons
/// ride along from the source, verbatim. Read at the declared floor: Baaz
/// does not keep the connected CLI's version, so a provider whose table
/// varies by version answers at the newest floor the seam supports.
pub fn capability_state(id: ProviderId, capability: Capability) -> CapabilityState {
    (id.descriptor().capabilities)(None).state(capability).clone()
}

/// Whether a control that sends a command needing `capability` is offered
/// on `id`'s sessions: the one test every such control asks.
/// True only for `Native` and `Emulated`, exactly when the seam attempts it.
pub fn offers(id: ProviderId, capability: Capability) -> bool {
    capability_state(id, capability).allows_attempt()
}

/// What a control says when its provider cannot do it.
pub fn not_available(id: ProviderId) -> String {
    format!("Not available in {}.", id.label())
}

/// What the UI may offer for one capability on one provider: `None` means
/// offered normally; `Some` is the line a refused control shows instead
/// ([`not_available`]). The adapter's own reason stays in its table and the
/// seam's refusal, for logs — it is written for whoever maintains the
/// adapter, not for the person at the composer.
pub fn gate(id: ProviderId, capability: Capability) -> Option<String> {
    (!offers(id, capability)).then(|| not_available(id))
}

/// How a person gets, updates and reads about each provider's CLI — one
/// table for the connect screen and Settings (docs/65 §3.1 #9), declared by
/// each adapter. Commands are typed into a terminal for the person to run,
/// never run by Baaz.
impl ProviderId {
    /// The vendor install command; `None` when no installer is published,
    /// so the missing row links to [`Self::docs_url`] instead.
    pub fn install_command(self) -> Option<&'static str> {
        self.descriptor().install_command
    }

    /// The CLI's own update command, offered beside a too-old advisory.
    pub fn update_command(self) -> Option<&'static str> {
        self.descriptor().update_command
    }

    /// The oldest CLI Baaz supports, as data: below it the status carries a
    /// too-old advisory (never a block).
    pub fn version_floor(self) -> &'static str {
        self.descriptor().version_floor
    }

    /// The vendor docs behind every Docs button.
    pub fn docs_url(self) -> &'static str {
        self.descriptor().docs_url
    }
}

// ------------------------------------------------- finding the CLIs

/// The binary a lane spawns: the descriptor's first; `None` for a provider
/// whose sessions share one child the window starts instead.
fn binary_name(id: ProviderId) -> Option<&'static str> {
    if id.has(ProviderTrait::SharedChild) {
        return None;
    }
    id.descriptor().binaries.first().copied()
}

/// The project memory folder every provider shares:
/// Claude Code's auto-memory folder for `workspace`'s main repo under the
/// owner's `~/.claude`, or under `redirected` when the state is redirected.
pub fn claude_memory_dir(workspace: &std::path::Path, home: &std::path::Path, redirected: Option<&std::path::Path>) -> PathBuf {
    provider_claude_code::home::memory_dir(workspace, &provider_claude_code::home::owner_config_dir(home), redirected)
}

/// Baaz's private Codex home under `state_dir` (`CODEX_HOME` for every
/// Codex child), where Codex writes its built-in skills (docs/90 4.5).
pub fn codex_home(state_dir: &std::path::Path) -> PathBuf {
    provider_codex::home::home_dir(state_dir)
}

/// The skill folders whose skills `id`'s private home links one by one, for the person at `owner_home`; none for a
/// provider with no such home.
pub fn skill_link_sources(id: ProviderId, owner_home: &std::path::Path) -> Vec<PathBuf> {
    match id {
        ProviderId::ClaudeCode => provider_claude_code::home::skill_sources(owner_home),
        ProviderId::Codex => provider_codex::home::skill_sources(owner_home),
        _ => Vec::new(),
    }
}

/// The main repository a folder belongs to: a subfolder walks up to its
/// repo, a linked worktree resolves to its main repo (the rule Claude
/// Code's memory folder follows, so every provider means the same project).
pub fn main_repo_root(folder: &std::path::Path) -> PathBuf {
    provider_claude_code::home::project_root(folder)
}

/// Whether `id` reads the project's `MEMORY.md` index by itself (Claude
/// Code's auto memory does). Every other provider gets it from Baaz with
/// the session's first message.
pub fn loads_memory_index_itself(id: ProviderId) -> bool {
    id == ProviderId::ClaudeCode
}

/// `baaz --tool-output-hook`: Claude Code's `PostToolUse` hook, stdin to stdout, before anything else in the process starts.
pub fn run_tool_output_hook(args: &[String]) {
    use std::io::Read as _;
    let mut input = String::new();
    if std::io::stdin().read_to_string(&mut input).is_err() {
        return;
    }
    // docs/90 6.5: a note Claude wrote in the session's memory
    // folder gets its log entry and index line, as memory_save's would.
    if let Some(dir) = provider_claude_code::hook::memory_dir_arg(args) {
        crate::memory::record_native_write(&dir, &input);
    }
    provider_claude_code::hook::run(args, &input);
}

/// The early mode [`run_before_command_hook`] answers.
pub const BEFORE_COMMAND_HOOK: &str = provider_claude_code::hook::PRE_HOOK_MODE;

/// `baaz --before-command-hook`: Claude Code's `PreToolUse` hook (docs/90
/// 11.8), stdin to stdout, before anything else in the process starts.
pub fn run_before_command_hook() {
    provider_claude_code::hook::run_before_command();
}

/// Whether `id`'s installed CLI compacts idle sessions itself, so Baaz's
/// automatic compaction leaves it alone: claude from
/// 2.1.290 (`idleCompaction`, which its adapter turns on).
pub fn compacts_idle_itself(id: ProviderId) -> bool {
    match id {
        ProviderId::ClaudeCode => {
            provider_claude_code::argv::compacts_idle_itself(crate::provider_status::live_version(id).as_deref())
        }
        _ => false,
    }
}

/// The executable for a provider that spawns a child per lane.
pub fn resolve_program(id: ProviderId) -> Option<PathBuf> {
    if id != ProviderId::Acp && binary_name(id).is_none() {
        return None;
    }
    installed_cli(id).map(|resolved| resolved.path)
}

/// The installation used by sessions, status, and diagnostics.
pub fn installed_cli(id: ProviderId) -> Option<provider::env_path::Resolution> {
    if id == ProviderId::Acp {
        let catalog = crate::runtime::acp_agents()?;
        let (agent, _) = catalog.default_agent()?;
        let path = catalog.resolve(&agent).ok()?;
        return Some(provider::env_path::Resolution { path, how: provider::env_path::Found::PathYouSet });
    }
    id.descriptor().resolve(crate::details::path_override(id).as_deref(), provider::env_path::cli_search())
}

/// Resolve the shared process used by the window and its tier probe. An
/// explicitly supplied stand-in or executable takes precedence.
pub fn shared_program(id: ProviderId, requested: &str) -> Result<PathBuf, ProviderError> {
    let descriptor = id.descriptor();
    let from_environment = descriptor.env_overrides.iter().any(|name| {
        std::env::var_os(name).is_some_and(|value| value == std::ffi::OsStr::new(requested))
    });
    let path = if !requested.is_empty() && !descriptor.binaries.contains(&requested) && !from_environment {
        let dirs: Vec<_> = std::env::split_paths(provider::env_path::login_path()).collect();
        provider::env_path::command_path(Path::new(requested), &dirs)
    } else {
        installed_cli(id).map(|resolved| resolved.path)
    };
    path.ok_or_else(|| ProviderError::Unavailable { reason: format!("{} was not found", id.label()) })
}

/// The window's registry: every adapter's factory as registered, and how
/// this run opens lanes through them (the runtime's
/// [`crate::runtime::ProviderSource`] made concrete for one window). Every
/// open — new, reopen, fork, a disabled provider's lane — goes through
/// one, so a scripted run takes the same open path as a real one with the
/// scripted stand-in registered in front, and tests register theirs the
/// same way.
///
/// The open itself blocks — resolving, spawning and shaking hands — so the
/// open path runs it on the background executor; an open that
/// [lands inline](Self::lands_inline) (the scripted stand-in: no child,
/// nothing that blocks) runs on the spot instead, so a scripted open lands
/// in the same update as its click.
#[derive(Clone)]
pub struct Registry {
    /// The adapters' factories. The shared-child provider's factory is also
    /// its child's slot, so it lives here for the window's life whatever
    /// opens lanes.
    providers: ProviderRegistry,
    opens: Opens,
    #[cfg(feature = "test-support")]
    test_acp_catalog: Option<crate::acp_agents::Catalog>,
    /// This window's terminal socket: what each lane's relay bridge is
    /// pointed at.
    socket: PathBuf,
    /// The shared-child factory itself, for tests that put a stand-in's hub
    /// in its slot.
    #[cfg(any(test, feature = "test-support"))]
    muse: Arc<provider_muse::registry::MuseFactory>,
}

/// What a test registers in front of the adapters: one open for every key.
type TestOpen = Arc<dyn Fn(ProviderId) -> Result<Provider, ProviderError> + Send + Sync>;

#[derive(Clone)]
enum Opens {
    /// Through each adapter's factory, off the UI thread.
    Factories,
    /// The scripted stand-in, always (a disabled provider's lane).
    StandIn,
    /// The scripted stand-in until the shared child is up, then the
    /// factories: a `--no-connect` / `--replay` window. Tests that start a
    /// shared child keep reaching the real lane path.
    StandInUntilShared,
    /// A test's registration, off the UI thread.
    Test(TestOpen),
}

#[derive(Clone, Copy)]
enum AcpSelection<'a> {
    First,
    /// A Claude Code lane on an account the caller chose (`None`: the
    /// default account), docs/93 4.4.
    Account(Option<&'a str>),
    Agent(&'a str),
    ExistingSession(&'a str),
}

impl Registry {
    /// The window's registry for `lanes`, around its terminal socket: each
    /// registration's factory (`REGISTRATIONS`), made here and nowhere
    /// else.
    pub fn for_window(lanes: crate::runtime::Lanes, socket: PathBuf) -> Self {
        let client = crate::conn::connect_info();
        let providers = REGISTRATIONS
            .iter()
            .fold(ProviderRegistry::new(), |providers, registration| providers.register((registration.factory)(&client)));
        // Tests reach the shared child's slot itself: the typed factory
        // replaces the registered one in place, under the same key.
        #[cfg(any(test, feature = "test-support"))]
        let muse = Arc::new(provider_muse::registry::MuseFactory::new(client));
        #[cfg(any(test, feature = "test-support"))]
        let providers = providers.register(muse.clone());
        let opens = match lanes {
            crate::runtime::Lanes::Spawn => Opens::Factories,
            crate::runtime::Lanes::Scripted => Opens::StandInUntilShared,
        };
        Self {
            providers,
            opens,
            #[cfg(feature = "test-support")]
            test_acp_catalog: None,
            socket,
            #[cfg(any(test, feature = "test-support"))]
            muse,
        }
    }

    /// The catalog used to select and track configured ACP agents.
    pub fn acp_catalog(&self) -> Option<&crate::acp_agents::Catalog> {
        #[cfg(feature = "test-support")]
        if let Some(catalog) = &self.test_acp_catalog {
            return Some(catalog);
        }
        crate::runtime::acp_agents()
    }

    /// Supply an isolated catalog for a test that opens a stand-in through the factory.
    #[cfg(feature = "test-support")]
    pub fn with_test_acp_agent(mut self, state_dir: &Path, agent: crate::acp_agents::Agent) -> Self {
        self.test_acp_catalog = Some(crate::acp_agents::Catalog::with_test_agent(crate::db::path_in(state_dir), agent));
        self
    }

    /// Transcript roots owned by this app, as declared by the adapters.
    pub fn managed_transcript_homes(&self, state_dir: &std::path::Path) -> Vec<PathBuf> {
        self.providers.iter().flat_map(|factory| factory.homes(state_dir, None)).collect()
    }

    /// A spawning window registry with `open` registered in front of every
    /// adapter: a test's stand-in.
    #[cfg(any(test, feature = "test-support"))]
    pub fn test(open: impl Fn(ProviderId) -> Result<Provider, ProviderError> + Send + Sync + 'static) -> Self {
        Self::for_window(crate::runtime::Lanes::Spawn, PathBuf::new()).with_test_open(open)
    }

    /// This registry opening the way `other` opens, its own slots kept: how
    /// a test swaps a window's opens without losing a hub it started.
    #[cfg(any(test, feature = "test-support"))]
    pub fn with_opens_of(&self, other: &Registry) -> Self {
        Self { opens: other.opens.clone(), ..self.clone() }
    }

    /// Put a started hub in the shared child's slot, up (tests drive a
    /// stand-in `muse serve`).
    #[cfg(any(test, feature = "test-support"))]
    pub fn install_test_hub(&self, hub: provider_muse::MuseHub) {
        self.muse.install(hub);
    }

    /// This registry with `open` registered in front of every adapter (a
    /// test's stand-in): the shared child's slot is kept.
    pub fn with_test_open(&self, open: impl Fn(ProviderId) -> Result<Provider, ProviderError> + Send + Sync + 'static) -> Self {
        Self { opens: Opens::Test(Arc::new(open)), ..self.clone() }
    }

    /// This registry with the scripted stand-in in front: what a disabled
    /// provider's lane opens over — readable, resumable, and sending
    /// nothing anywhere.
    pub fn stand_in(&self) -> Self {
        Self { opens: Opens::StandIn, ..self.clone() }
    }

    /// The child a shared-child provider's sessions ride, when one is
    /// registered.
    pub fn shared(&self) -> Option<&dyn SharedChild> {
        self.providers.shared_child()
    }

    /// Whether the shared child is up right now.
    pub fn shared_ready(&self) -> bool {
        self.shared().is_some_and(|shared| shared.is_ready())
    }

    /// The provider whose sessions share one child, when one is registered.
    pub fn shared_id() -> Option<ProviderId> {
        ProviderId::with(ProviderTrait::SharedChild)
    }

    /// A lane on the shared child for connection-level commands (account,
    /// usage, the session list) when it is up now, never waiting.
    pub fn control(&self) -> Result<Provider, ProviderError> {
        match self.shared() {
            Some(shared) => shared.control(),
            None => Err(ProviderError::Unavailable { reason: "no provider shares a child".into() }),
        }
    }

    /// Connect a lane for `id`. Blocking unless [`Self::lands_inline`].
    pub fn open(&self, id: ProviderId) -> Result<Provider, ProviderError> {
        self.open_with(id, AcpSelection::First)
    }

    /// Open a Claude Code lane on `account` (`None`: the default account),
    /// chosen by the caller from a composer pick or the project's pin. An
    /// account since removed is refused, never replaced by another.
    pub fn open_claude_account(&self, account: Option<&str>) -> Result<Provider, ProviderError> {
        self.open_with(ProviderId::ClaudeCode, AcpSelection::Account(account))
    }

    /// Open a specific configured ACP agent.
    pub fn open_acp_agent(&self, agent_id: &str) -> Result<Provider, ProviderError> {
        self.open_with(ProviderId::Acp, AcpSelection::Agent(agent_id))
    }

    /// Re-check external sign-in for the selected agent. Opening a session
    /// verifies agents that only report a refusal after initialization.
    /// This blocks, and the caller supplies a folder the agent may use.
    pub fn check_acp_agent_again(&self, agent_id: &str, workspace: &Path) -> Result<(), ProviderError> {
        let mut lane = self.open_acp_agent(agent_id)?;
        let result = lane.send(provider::Command::OpenSession {
            request_id: provider::new_request_id(), workspace: Some(workspace.to_string_lossy().into_owned()),
            model: None, model_provider: None, mode: None, env: Vec::new(),
        });
        lane.shutdown();
        match result? {
            provider::Ack::Session { .. } => {
                // The stand-in opens a session without the ACP adapter that records live auth.
                if crate::runtime::acp_scripted() {
                    if let Some(catalog) = self.acp_catalog() {
                        if let Some(agent) = catalog.select(Some(agent_id)) {
                            catalog.state_for(&agent).lock().unwrap_or_else(|error| error.into_inner()).auth =
                                provider::registry::ConfiguredAgentAuth::Ready;
                        }
                    }
                }
                Ok(())
            }
            _ => Err(ProviderError::Unavailable { reason: "the agent did not open a session".into() }),
        }
    }

    /// Open the lane owning a saved session. ACP never substitutes another agent.
    pub fn open_existing(&self, id: ProviderId, session_id: &str) -> Result<Provider, ProviderError> {
        self.open_with(id, AcpSelection::ExistingSession(session_id))
    }

    fn open_with(&self, id: ProviderId, acp: AcpSelection<'_>) -> Result<Provider, ProviderError> {
        if id == ProviderId::Acp && crate::runtime::acp_scripted() {
            // A named agent's session carries the agent in its id, as the
            // real lane's do (`configured_acp_agent_id` reads it back);
            // without it the draft would name no agent anywhere.
            let agent = match acp { AcpSelection::Agent(agent) => Some(agent), _ => None };
            return scripted_lane_for(agent);
        }
        match &self.opens {
            Opens::StandIn => scripted_lane(),
            Opens::StandInUntilShared if !self.shared_ready() => scripted_lane(),
            Opens::Test(open) => open(id),
            Opens::Factories | Opens::StandInUntilShared => self.open_through_factory(id, acp),
        }
    }

    /// Whether an open through this registry runs on the UI thread now: the
    /// scripted stand-in (a window's own scripted registry only while the
    /// shared child is not up). Such an open spawns nothing and never
    /// blocks.
    pub fn lands_inline(&self) -> bool {
        match &self.opens {
            Opens::Factories | Opens::Test(_) => false,
            Opens::StandIn => true,
            Opens::StandInUntilShared => !self.shared_ready(),
        }
    }

    /// Resolve, wrap, and connect one lane through `id`'s factory. `Err`
    /// when the binary is missing or the handshake fails — the caller
    /// surfaces it with the provider's name and opens nothing, never a
    /// fallback to another provider.
    fn open_through_factory(&self, id: ProviderId, acp: AcpSelection<'_>) -> Result<Provider, ProviderError> {
        let state_dir = crate::store::support_dir();
        let (program, configured_agent) = if id == ProviderId::Acp {
            let catalog = self.acp_catalog();
            let agent = select_acp(catalog, &state_dir, acp)?;
            let program = catalog.map_or_else(|| agent.resolve(), |catalog| catalog.resolve(&agent))
                .map_err(|reason| ProviderError::launch_refusal(
                provider::RefusalHint::NotInstalled, "The agent's command is missing", reason,
            ))?;
            #[cfg(any(test, feature = "test-support"))]
            if !crate::skills::is_stand_in(&program.to_string_lossy()) {
                return Err(ProviderError::Unavailable { reason: "Tests require a stand-in agent".into() });
            }
            let state = catalog.map(|catalog| catalog.state_for(&agent)).unwrap_or_default();
            let configured = provider::registry::ConfiguredAgent {
                id: agent.id().to_owned(), command: agent.program, args: agent.args, env: agent.env, state,
            };
            (Some(program), Some(configured))
        } else {
            (resolve_program(id), None)
        };
        let account = if id == ProviderId::ClaudeCode { claude_account(&state_dir, &acp)? } else { None };
        let factory = self.providers.get(id.as_str()).map_err(|error| ProviderError::Unavailable { reason: error.to_string() })?;
        // Z5: the inherit-owner-servers opt-ins, read once per session
        // open — a flip applies to sessions started after it, never live
        // ones.
        let use_own = crate::layout::read().use_own_mcp;
        let spawn = provider::SessionSpawn {
            client: crate::conn::connect_info(),
            program,
            configured_agent,
            state_dir,
            owner_home: std::env::var_os("HOME").map(PathBuf::from),
            mcp_servers: (id != ProviderId::Acp || !self.socket.as_os_str().is_empty())
                .then(|| terminal_relay(&self.socket)).into_iter().collect(),
            inherit_owner_mcp: use_own.inherits(id),
            // docs/90 4.6: the servers the person added in Baaz, read at
            // each open (an add or edit applies to sessions opened after
            // it); a worker opens through here too, so it gets its lead's
            // list. Only a provider that takes them.
            added_mcp: if id.has(provider::ProviderTrait::AddedMcp) {
                crate::mcp_servers::launch_list(&crate::store::support_dir(), crate::mcp_servers::secret_store())
            } else {
                provider::added_mcp::AddedMcp::default()
            },
            bills_by_key: crate::provider_status::live_statuses()
                .iter()
                .find(|status| status.provider == id)
                .is_some_and(|status| status.auth.bills_by_key()),
            account,
        };
        factory.open(&spawn)
    }
}

/// Prepare an added Claude account's folder like the Baaz home (docs/93
/// 4.2), before its first sign-in.
pub fn ensure_claude_account_home(owner_home: &Path, state_dir: &Path, id: &str) -> std::io::Result<PathBuf> {
    provider_claude_code::home::ensure_account_home(owner_home, state_dir, id)
}

/// A new-session choice naming a Claude account rather than an ACP agent:
/// `claude-code:<account id>`, or `claude-code:` for the default account.
pub const CLAUDE_ACCOUNT_CHOICE: &str = "claude-code:";

/// The lane a new-session choice opens on: a Claude account's choice opens
/// Claude Code, any other names a configured ACP agent.
pub fn choice_lane(choice: &str) -> ProviderId {
    if choice.starts_with(CLAUDE_ACCOUNT_CHOICE) { ProviderId::ClaudeCode } else { ProviderId::Acp }
}

/// The account a Claude choice names: `None` for the default account.
pub fn choice_account(choice: &str) -> Option<&str> {
    choice.strip_prefix(CLAUDE_ACCOUNT_CHOICE).filter(|id| !id.is_empty())
}

/// The Claude account a lane opens on (docs/93 4.4): a saved session keeps
/// the one it was made on, and one whose account was removed is refused,
/// never continued on another; a new session takes the default (`None`:
/// the default account).
fn claude_account(state: &Path, selection: &AcpSelection<'_>) -> Result<Option<String>, ProviderError> {
    let db = crate::db::path_in(state);
    if !db.exists() {
        return Ok(None);
    }
    let found = match selection {
        AcpSelection::Account(None) => return Ok(None),
        AcpSelection::Account(Some(id)) => {
            let id = (*id).to_owned();
            crate::db::read(db, move |db| {
                crate::claude_accounts::list(&db.conn).map(|all| match all.into_iter().find(|a| a.id == id) {
                    Some(account) => account_choice(crate::claude_accounts::SessionAccount::Added(account)),
                    None => account_choice(crate::claude_accounts::SessionAccount::Removed(id)),
                })
            })
        }
        AcpSelection::ExistingSession(session) => {
            let session = (*session).to_owned();
            crate::db::read(db, move |db| crate::claude_accounts::session_account(&db.conn, &session).map(account_choice))
        }
        _ => crate::db::read(db, |db| crate::claude_accounts::default_account(&db.conn).map(Ok)),
    };
    match found {
        Some(Ok(choice)) => choice,
        // An unreadable store leaves the default account, as before accounts.
        Some(Err(_)) | None => Ok(None),
    }
}

fn account_choice(account: crate::claude_accounts::SessionAccount) -> Result<Option<String>, ProviderError> {
    use crate::claude_accounts::SessionAccount;
    match account {
        SessionAccount::Default => Ok(None),
        SessionAccount::Added(account) => Ok(Some(account.id)),
        SessionAccount::Removed(_) => Err(ProviderError::launch_refusal(
            provider::RefusalHint::None,
            "This session's account was removed",
            "Its transcript stays readable. To go on, use Continue in… to carry it to another account.",
        )),
    }
}

fn select_acp(
    catalog: Option<&crate::acp_agents::Catalog>, state: &Path, selection: AcpSelection<'_>,
) -> Result<crate::acp_agents::Agent, ProviderError> {
    let existing = match selection {
        AcpSelection::ExistingSession(session) => {
            let session = session.to_owned();
            crate::db::read(crate::db::path_in(state), move |db| crate::db::sessions::acp_agent_id(&db.conn, &session))
                .transpose()
                .map_err(|error| ProviderError::Unavailable { reason: format!("Could not read the session's agent: {error}") })?
                .flatten()
        }
        _ => None,
    };
    let agent = catalog.and_then(|catalog| match selection {
        AcpSelection::First | AcpSelection::Account(_) => catalog.default_agent().map(|(agent, _)| agent),
        AcpSelection::Agent(id) => catalog.select(Some(id)),
        AcpSelection::ExistingSession(_) => existing.as_deref().and_then(|id| catalog.select(Some(id))),
    });
    agent.ok_or_else(|| match selection {
        AcpSelection::ExistingSession(_) => ProviderError::Refused(provider::Refusal {
            hint: provider::RefusalHint::HistoryMissing,
            title: "This session needs its agent to continue".into(),
            reason: "The agent for this session is no longer configured.".into(),
            severity: provider::Severity::Banner,
            session_scoped: true,
        }),
        _ => ProviderError::launch_refusal(provider::RefusalHint::NotInstalled, "Set up an agent first", "No configured agent was found."),
    })
}

/// One connected scripted stand-in. Each its own session: the first keeps
/// `s-scripted` (probe entries reopen it by that id), later ones are
/// numbered. The numbering starts again in every process, so two runs on
/// one state dir mint the same ids and the second opens onto the first's
/// records: the visual probe gives each capture attempt its own copy of an
/// entry's state dir (`attempt_state` in `scripts/uiprobe.py`).
fn scripted_lane() -> Result<Provider, ProviderError> {
    scripted_lane_for(None)
}

/// [`scripted_lane`] for a configured ACP agent: its ids read
/// `acp-<agent>.<id>`, the shape the real ACP lane mints.
fn scripted_lane_for(agent: Option<&str>) -> Result<Provider, ProviderError> {
    use provider::ProviderAdapter as _;
    static SCRIPTED_LANES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = SCRIPTED_LANES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let session_id = if n == 0 { "s-scripted".to_owned() } else { format!("s-scripted-{}", n + 1) };
    let session_id = match agent {
        Some(agent) => format!("acp-{agent}.{session_id}"),
        None => session_id,
    };
    let mut adapter = provider::scripted::ScriptedProvider::with_session_id(session_id);
    adapter.connect(&crate::conn::connect_info())?;
    Ok(Provider::new(adapter))
}

/// The terminal relay every lane gets: the bridge beside this binary,
/// pointed at the socket this window's service actually bound — threaded
/// through from the Harness, never recomputed from the support dir and pid
/// (that drifts from the bound fallback path and from test Harnesses'
/// isolated sockets).
pub fn terminal_relay(socket: &Path) -> provider::McpServer {
    provider::McpServer { command: crate::terminal_relay::bridge_path(), socket: socket.to_path_buf() }
}

// ------------------------------------------------- the supplied model lists

pub use provider_claude_code::model_menu::{
    SuppliedModel, CLAUDE_CODE_DEFAULT_LABEL, claude_code_catalog, claude_code_env_model,
    claude_code_is_haiku_model, claude_code_is_model_id, claude_code_is_subcall_report,
    claude_code_mode_limits, claude_code_model_label, claude_code_models, claude_code_named_model,
    claude_code_settings_model,
};

/// A hermetic `HOME` + `BAAZ_STATE_DIR` for tests that read the seed:
/// temp dirs, no `ANTHROPIC_MODEL`, no deterministic flag. Holding the
/// store's env lock serializes every test that points these variables
/// elsewhere (see `the_last_chosen_provider_survives_a_relaunch`), and
/// `Drop` restores everything and removes the sandbox, so a failure
/// cannot leak one test's seed into the next — or into the owner's real
/// home and store.
#[cfg(any(test, feature = "test-support"))]
pub struct TestEnvSandbox {
    _guard: std::sync::MutexGuard<'static, ()>,
    base: std::path::PathBuf,
    home: std::path::PathBuf,
    state_dir: std::path::PathBuf,
    old_home: Option<std::ffi::OsString>,
    old_state_dir: Option<std::ffi::OsString>,
    old_anthropic: Option<std::ffi::OsString>,
    old_deterministic: Option<std::ffi::OsString>,
}

#[cfg(any(test, feature = "test-support"))]
impl TestEnvSandbox {
    pub fn enter(name: &str) -> Self {
        let guard = crate::store::test_env_lock();
        let base = std::env::temp_dir().join(format!(
            "baaz-claude-seed-{}-{name}",
            std::process::id()
        ));
        let home = base.join("home");
        let state_dir = base.join("state");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&home).expect("temp home");
        std::fs::create_dir_all(&state_dir).expect("temp state dir");
        let sandbox = TestEnvSandbox {
            _guard: guard,
            base,
            home,
            state_dir,
            old_home: std::env::var_os("HOME"),
            old_state_dir: std::env::var_os("BAAZ_STATE_DIR"),
            old_anthropic: std::env::var_os("ANTHROPIC_MODEL"),
            old_deterministic: std::env::var_os("BAAZ_DETERMINISTIC"),
        };
        std::env::set_var("HOME", &sandbox.home);
        std::env::set_var("BAAZ_STATE_DIR", &sandbox.state_dir);
        std::env::remove_var("ANTHROPIC_MODEL");
        std::env::remove_var("BAAZ_DETERMINISTIC");
        sandbox
    }

    pub fn state_dir(&self) -> &std::path::Path {
        &self.state_dir
    }

    pub fn write_home_settings(&self, model: &str) {
        let dir = self.home.join(".claude");
        std::fs::create_dir_all(&dir).expect("home .claude");
        std::fs::write(dir.join("settings.json"), format!("{{\"model\": \"{model}\"}}"))
            .expect("home settings");
    }

    pub fn write_workspace_settings(
        &self,
        workspace: &std::path::Path,
        file: &str,
        model: &str,
    ) {
        let dir = workspace.join(".claude");
        std::fs::create_dir_all(&dir).expect("workspace .claude");
        std::fs::write(dir.join(file), format!("{{\"model\": \"{model}\"}}"))
            .expect("workspace settings");
    }
}

#[cfg(any(test, feature = "test-support"))]
impl Drop for TestEnvSandbox {
    fn drop(&mut self) {
        match &self.old_home {
            Some(value) => std::env::set_var("HOME", value),
            None => std::env::remove_var("HOME"),
        }
        match &self.old_state_dir {
            Some(value) => std::env::set_var("BAAZ_STATE_DIR", value),
            None => std::env::remove_var("BAAZ_STATE_DIR"),
        }
        match &self.old_anthropic {
            Some(value) => std::env::set_var("ANTHROPIC_MODEL", value),
            None => std::env::remove_var("ANTHROPIC_MODEL"),
        }
        match &self.old_deterministic {
            Some(value) => std::env::set_var("BAAZ_DETERMINISTIC", value),
            None => std::env::remove_var("BAAZ_DETERMINISTIC"),
        }
        let _ = std::fs::remove_dir_all(&self.base);
    }
}

// ------------------------------------------------- fork

/// docs/90 1.10: whether Fork and "Branch from here" are
/// offered on `provider`. 1.10 hid both on every provider while a fork made
/// a session with none of its history; docs/90 10.5 showed each again as
/// its fork passed its probe (2 Dec 2026): Claude
/// Code cuts at a turn after the last compaction, Codex forks on the
/// branch's own app-server, Muse forks with Baaz's bridge on the fork —
/// each fork's first answer quoted the history through the cut and nothing
/// after. A provider a probe has not passed stays hidden.
pub fn fork_works(provider: ProviderId) -> bool {
    matches!(provider.as_str(), "claude-code" | "codex" | "muse")
}

// ------------------------------------------------- the last-chosen provider

/// What the store remembers: the backend new sessions start on.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
struct LastProvider {
    /// The wire id (`muse`, `claude-code`, `codex`).
    #[serde(default)]
    provider: String,
}

/// The last pick's one writer ([`crate::store::JsonStore`]).
static LAST_PROVIDER: crate::store::JsonStore<LastProvider> = crate::store::JsonStore::new("provider.json");

/// The backend new sessions start on, as last chosen. `None` when nothing
/// was ever chosen or the file names no backend — the caller falls back to
/// the command line.
pub fn read_last_provider() -> Option<ProviderId> {
    let stored: LastProvider = LAST_PROVIDER.read();
    ProviderId::parse_known(&stored.provider)
}

/// Remember the backend new sessions start on, written off the caller's
/// thread. Best-effort: a store that cannot be written leaves the in-memory
/// pick, which still names every session this run starts.
pub fn write_last_provider(id: ProviderId) {
    LAST_PROVIDER.save(LastProvider { provider: id.as_str().to_owned() });
}

// ------------------------------------------------- external approvals

/// One approval from a new provider, waiting on the person. Rendered on
/// the existing approvals surface; decided through the provider lane; the
/// card changes only when the server's notification resolves it — never
/// on the press.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExternalApproval {
    /// The provider-side id (`tool_use_id` on Claude Code, `itemId` on Codex).
    pub id: String,
    /// The owning session.
    pub session_id: String,
    /// Which backend asked.
    pub provider: ProviderId,
    /// The answers it offers, in the one vocabulary, each with the
    /// adapter's own choice id — typed on the seam's request,
    /// never read off the id. Empty for an approval pulled from the
    /// pending set, whose inline card carries the choices.
    pub options: Vec<provider::ApprovalOption>,
    /// One-line human summary: the tool name, the command, the question.
    pub headline: String,
    /// The model-written `reason` sentence (Codex), or the tool input
    /// summary (Claude Code). Shown on the card; never empty.
    pub reason: String,
    /// Opaque per-stage token passed back verbatim with the decision.
    /// Codex answers a single yes/no per approval, so this is `None`
    /// there; a backend that stages requires `Some`.
    pub stage_token: Option<String>,
    /// The choice already sent and awaiting the server's notification.
    /// `Some` means the card shows "sent, waiting" and offers no second
    /// press — the card is never ahead of the server.
    pub decision_sent: Option<String>,
}

impl ExternalApproval {
    /// Still waiting on the person (nothing sent yet).
    pub fn is_pending(&self) -> bool {
        self.decision_sent.is_none()
    }
}

/// The pending external approvals of one session, keyed by provider-side
/// id. Pure state — no widgets, no wire — so the send-then-wait rule is
/// testable without a window:
///
/// * `mark_sent` records the sent choice and returns the parked request. It
///   never settles the card: the card changes only on `resolve`, which is
///   what the server's notification calls.
/// * a second press while one is in flight is refused (`None`): one
///   press, one command, then wait.
#[derive(Clone, Debug, Default)]
pub struct ExternalApprovalStore {
    approvals: HashMap<String, (u64, ExternalApproval)>,
    next_arrival: u64,
    /// The ones their turn's end does not withdraw (a background
    /// sub-agent's).
    outliving: std::collections::HashSet<String>,
}

impl ExternalApprovalStore {
    /// Empty, for a session with nothing waiting.
    pub fn empty() -> Self {
        Self::default()
    }

    /// Park a provider approval request on the surface.
    pub fn inject(&mut self, approval: ExternalApproval) {
        self.next_arrival += 1;
        self.approvals.insert(approval.id.clone(), (self.next_arrival, approval));
    }

    /// Look one up, for the card.
    pub fn get(&self, id: &str) -> Option<&ExternalApproval> {
        self.approvals.get(id).map(|(_, approval)| approval)
    }

    /// The unanswered requests, in the order the session received them.
    pub fn pending(&self) -> Vec<&ExternalApproval> {
        let mut pending: Vec<_> = self.approvals.values().filter(|(_, approval)| approval.is_pending()).collect();
        pending.sort_unstable_by_key(|(arrival, _)| *arrival);
        pending.into_iter().map(|(_, approval)| approval).collect()
    }

    /// The arrival of the request currently parked under this id. A new
    /// stage can reuse an id before the previous decision finishes.
    pub fn arrival(&self, id: &str) -> Option<u64> {
        self.approvals.get(id).map(|(arrival, _)| *arrival)
    }

    /// Mark a parked request as sent until the provider resolves it.
    /// A missing request or a second press on the same one claims nothing.
    pub fn mark_sent(&mut self, id: &str, choice: &str) -> Option<&ExternalApproval> {
        let (_, approval) = self.approvals.get_mut(id)?;
        if !approval.is_pending() {
            return None;
        }
        approval.decision_sent = Some(choice.to_owned());
        Some(approval)
    }

    /// Settle the card from the server's notification. Returns whether
    /// anything was waiting under that id.
    pub fn resolve(&mut self, id: &str) -> bool {
        self.outliving.remove(id);
        self.approvals.remove(id).is_some()
    }

    /// Every id parked here, pressed or not, in id order.
    pub fn ids(&self) -> Vec<String> {
        let mut ids: Vec<String> = self.approvals.keys().cloned().collect();
        ids.sort();
        ids
    }

    /// Forget every card: the child that asked is gone, so nothing can
    /// settle them and no press could be delivered.
    pub fn clear(&mut self) {
        self.approvals.clear();
        self.outliving.clear();
    }

    /// The provider said `id` waits on past the end of its turn.
    pub fn note_outlives_turn(&mut self, id: &str) {
        if self.approvals.contains_key(id) {
            self.outliving.insert(id.to_owned());
        }
    }

    /// The child is gone: what it asked goes with it, and what waits on
    /// past a turn and is `kept` (Baaz's own) stays for the person.
    pub fn clear_except(&mut self, kept: impl Fn(&str) -> bool) {
        let outliving = &self.outliving;
        self.approvals.retain(|id, _| outliving.contains(id) && kept(id));
        let approvals = &self.approvals;
        self.outliving.retain(|id| approvals.contains_key(id));
    }

    /// The ids that end with the turn that raised them.
    pub fn ids_of_turn(&self) -> Vec<String> {
        self.ids().into_iter().filter(|id| !self.outliving.contains(id)).collect()
    }

    /// Re-park a card whose decision never landed (the lane refused it):
    /// clear the in-flight mark so the press can be tried again. The card
    /// never settled — settling is the server's job alone.
    pub fn repark(&mut self, id: &str) {
        if let Some((_, approval)) = self.approvals.get_mut(id) {
            approval.decision_sent = None;
        }
    }

    /// Whether anything the server has not resolved yet is on the card —
    /// a press sent and still waiting counts, because the card has not
    /// moved. Read by the screenshot capture's pending-approval answer.
    pub fn has_pending(&self) -> bool {
        !self.approvals.is_empty()
    }
}

/// What a session on `id` reads once, when it opens, that the person can
/// change while its draft waits: the servers added in Baaz, the "Use my own
/// MCP servers" switch and the skill switches. Two unlike marks mean a draft
/// opened under the first would miss the change.
pub fn launch_mark(id: ProviderId) -> u64 {
    use std::hash::{Hash as _, Hasher as _};
    let state = crate::store::support_dir();
    let stamp = |file: &str| {
        let path = state.join(file);
        (std::fs::read(&path).ok(), std::fs::metadata(&path).and_then(|meta| meta.modified()).ok())
    };
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    crate::layout::read().use_own_mcp.inherits(id).hash(&mut hasher);
    if id.has(provider::ProviderTrait::AddedMcp) {
        // A value changed in the Keychain alone still rewrites the file.
        stamp(crate::mcp_servers::FILE).hash(&mut hasher);
    }
    stamp(provider::skill_switches::FILE).hash(&mut hasher);
    hasher.finish()
}

/// The model ids a Codex `model/list` read in this run named
/// ([`provider_codex::cached_model_ids`]): what `agents_available` offers an
/// agent when no open Codex session holds the catalog.
pub fn codex_cached_model_ids() -> Vec<String> {
    provider_codex::cached_model_ids()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_claude_account_choice_opens_claude_code_on_that_account() {
        assert_eq!(choice_lane("claude-code:acc-1"), ProviderId::ClaudeCode);
        assert_eq!(choice_lane("claude-code:"), ProviderId::ClaudeCode);
        assert_eq!(choice_lane("review-agent"), ProviderId::Acp);
        assert_eq!(choice_account("claude-code:acc-1"), Some("acc-1"));
        assert_eq!(choice_account("claude-code:"), None, "the default account");
    }

    /// docs/93 4.4: a new session takes the default account, a saved one
    /// keeps its own, and one on a removed account is refused rather than
    /// continued on another.
    #[test]
    fn a_claude_lane_opens_on_its_sessions_account() {
        let state = std::env::temp_dir().join(format!("baaz-claude-account-{}", uuid::Uuid::new_v4()));
        let path = crate::db::path_in(&state);
        assert_eq!(claude_account(&state, &AcpSelection::First).ok(), Some(None), "no store: the default account");
        let work = crate::db::call(path.clone(), |db| {
            crate::db::sessions::ensure_session(&db.conn, "claude-code", "kept", crate::db::sessions::ORIGIN_BAAZ).unwrap();
            crate::db::sessions::ensure_session(&db.conn, "claude-code", "plain", crate::db::sessions::ORIGIN_BAAZ).unwrap();
            let work = crate::claude_accounts::add(&db.conn, "Work", 1).unwrap();
            crate::claude_accounts::bind_session(&db.conn, "kept", Some(&work.id)).unwrap();
            work
        }).unwrap();
        assert_eq!(claude_account(&state, &AcpSelection::First).ok(), Some(None));
        assert_eq!(claude_account(&state, &AcpSelection::ExistingSession("plain")).ok(), Some(None));
        assert_eq!(claude_account(&state, &AcpSelection::ExistingSession("kept")).ok(), Some(Some(work.id.clone())));
        let id = work.id.clone();
        crate::db::call(path.clone(), move |db| crate::claude_accounts::set_default(&db.conn, Some(&id)).unwrap()).unwrap();
        assert_eq!(claude_account(&state, &AcpSelection::First).ok(), Some(Some(work.id.clone())), "the default for new sessions");
        let id = work.id.clone();
        crate::db::call(path, move |db| crate::claude_accounts::remove(&db.conn, &id).unwrap()).unwrap();
        let refused = claude_account(&state, &AcpSelection::ExistingSession("kept")).unwrap_err();
        assert!(format!("{refused:?}").contains("account was removed"), "{refused:?}");
        assert_eq!(claude_account(&state, &AcpSelection::First).ok(), Some(None));
        assert_eq!(claude_account(&state, &AcpSelection::Account(None)).ok(), Some(None), "the default, picked");
        assert!(claude_account(&state, &AcpSelection::Account(Some(&work.id))).is_err(), "a removed pick is refused");
        let _ = std::fs::remove_dir_all(&state);
    }

    #[test]
    fn removed_acp_agent_leaves_its_session_readable_and_needing_that_agent() {
        let state = std::env::temp_dir().join(format!("baaz-acp-removed-{}", uuid::Uuid::new_v4()));
        let path = crate::db::path_in(&state);
        let catalog = crate::acp_agents::Catalog::new(path.clone());
        let listed = |name: &str| crate::acp_agents::Agent::new(name.into(), "/test/agent".into(), Vec::new(), Vec::new());
        let owner = listed("Original");
        let owner_id = owner.id().to_owned();
        let session = format!("acp-{owner_id}.c2Vzc2lvbg");
        catalog.edit(move |agents| agents.extend([owner, listed("Replacement")])).wait().unwrap().unwrap();
        let stored_id = session.clone();
        crate::db::call(path.clone(), move |db| {
            crate::db::sessions::ensure_session(&db.conn, "acp", &stored_id, crate::db::sessions::ORIGIN_BAAZ).unwrap();
        }).unwrap();
        let turn = crate::transcripts::synthetic_turn(1);
        crate::transcripts::record_settled(&state, "acp", &session, None, 0, std::slice::from_ref(&turn));

        catalog.edit(|agents| agents.swap(0, 1)).wait().unwrap().unwrap();
        let selected = select_acp(Some(&catalog), &state, AcpSelection::ExistingSession(&session)).ok().unwrap();
        assert_eq!(selected.id(), owner_id, "reorder may not change the owner");

        catalog.edit(|agents| { agents.pop(); }).wait().unwrap().unwrap();
        crate::db::close(path.clone());
        let reopened = crate::acp_agents::Catalog::new(path.clone());
        reopened.load().unwrap();
        assert_eq!(reopened.list().into_iter().map(|agent| agent.name).collect::<Vec<_>>(), ["Replacement"]);
        let refusal = select_acp(Some(&reopened), &state, AcpSelection::ExistingSession(&session)).err().unwrap();
        assert_eq!(refusal.hint(), provider::RefusalHint::HistoryMissing);
        assert_eq!(refusal.title(), "This session needs its agent to continue");
        let kept = crate::transcripts::kept_acp(&state, &session).unwrap();
        assert_eq!(kept, [turn]);
        let still_stored = crate::db::read(path.clone(), move |db| crate::db::sessions::acp_agent_id(&db.conn, &session).unwrap()).flatten();
        assert_eq!(still_stored.as_deref(), Some(owner_id.as_str()));
        crate::db::close(path);
        let _ = std::fs::remove_dir_all(state);
    }

    /// A capture's ACP draft opened for a named agent must say which agent
    /// it is: the hero and the composer read the agent back from the
    /// session id (the `acp-new-hero` capture said "Ask ACP agent" because
    /// the stand-in minted `s-scripted`). Unnamed opens keep the plain id.
    #[test]
    fn a_scripted_acp_lane_for_an_agent_mints_that_agents_ids() {
        use provider::Command;
        let open = |lane: &mut Provider| match lane
            .send(Command::OpenSession {
                request_id: provider::new_request_id(), workspace: None, model: None,
                model_provider: None, mode: None, env: Vec::new(),
            })
            .expect("the stand-in opens")
        {
            provider::Ack::Session { session_id, .. } => session_id,
            other => panic!("an open answers with a session, got {other:?}"),
        };
        let mut named = scripted_lane_for(Some("review-agent")).expect("a stand-in connects");
        let id = open(&mut named);
        assert_eq!(configured_acp_agent_id(&id), Some("review-agent"), "{id}");
        named.shutdown();
        let mut plain = scripted_lane_for(None).expect("a stand-in connects");
        let id = open(&mut plain);
        assert_eq!(configured_acp_agent_id(&id), None, "{id}");
        plain.shutdown();
    }

    #[cfg(feature = "probe")]
    #[test]
    fn the_registry_keeps_the_selected_agent_in_a_scripted_acp_session_id() {
        const CHILD: &str = "BAAZ_TEST_SCRIPTED_ACP_REGISTRY";
        if std::env::var_os(CHILD).is_none() {
            // The runtime can be installed only once, and the scripted
            // lane counter must start where it does in a capture.
            let state = std::env::temp_dir().join(format!("baaz-test-acp-registry-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir(&state).unwrap();
            let output = std::process::Command::new(std::env::current_exe().expect("test binary"))
                .args(["--exact", "providers::tests::the_registry_keeps_the_selected_agent_in_a_scripted_acp_session_id", "--nocapture"])
                .env(CHILD, "1")
                .env("BAAZ_STATE_DIR", &state)
                .env_remove("BAAZ_ACP_SCREEN_FIXTURE")
                .output()
                .expect("isolated registry test");
            std::fs::remove_dir_all(state).unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(output.status.success() && stdout.contains("1 passed"), "{stdout}\n{stderr}");
            return;
        }

        use crate::runtime::{self, Lanes, Runtime};
        runtime::install(Runtime::new(Lanes::Scripted, true, false).with_scripted_acp(true));
        let registry = Registry::for_window(Lanes::Scripted, PathBuf::new());
        let mut lane = registry.open_acp_agent("review-agent").expect("scripted ACP lane");
        let ack = lane.send(provider::Command::OpenSession {
            request_id: provider::new_request_id(), workspace: None, model: None,
            model_provider: None, mode: None, env: Vec::new(),
        }).expect("scripted ACP session");
        lane.shutdown();
        let provider::Ack::Session { session_id, .. } = ack else {
            panic!("the scripted open must return a session, got {ack:?}");
        };
        assert_eq!(session_id, "acp-review-agent.s-scripted");
    }

    /// The offline lanes run the scripted stand-in under every provider's
    /// descriptor: each composer control the descriptor
    /// offers — every approval mode it declares, its own Plan toggle, the
    /// model picker — must land there, never come back "Not available"
    /// (the `composer-plan` capture bannered Claude Code's Plan). Each
    /// switch lands the way a live one does: on the stand-in's own event.
    #[test]
    fn the_stand_in_takes_every_composer_control_a_descriptor_offers() {
        use provider::{Command, PlanMode, ProviderEvent};
        let session = "s-controls";
        for id in ProviderId::registered() {
            let lane = scripted_lane().expect("a stand-in connects");
            let events = lane.events();
            let key = id.as_str();
            for mode in id.descriptor().modes {
                let sent = lane.send(Command::SelectApprovalMode { request_id: "r".into(), session_id: session.into(), mode: mode.id });
                assert!(sent.is_ok(), "{key}: the {} mode is refused: {sent:?}", mode.label);
                let echoed = events.try_recv().expect("the switch reports itself");
                assert!(matches!(echoed, ProviderEvent::ApprovalModeChanged { mode: m, .. } if m == mode.id), "{key}: drew {echoed:?}");
            }
            if id.descriptor().plan == PlanMode::Native {
                for on in [true, false] {
                    let sent = lane.send(Command::SetPlanMode { request_id: "r".into(), session_id: session.into(), on });
                    assert!(sent.is_ok(), "{key}: Plan {on} is refused: {sent:?}");
                    let echoed = events.try_recv().expect("the plan switch reports itself");
                    assert!(matches!(echoed, ProviderEvent::PlanModeChanged { on: o, .. } if o == on), "{key}: drew {echoed:?}");
                }
            }
            if offers(id, Capability::SessionConfig) {
                let sent = lane.send(Command::SelectModel { request_id: "r".into(), session_id: session.into(), model: "m".into(), model_provider: None });
                assert!(sent.is_ok(), "{key}: a model pick is refused: {sent:?}");
            }
        }
    }

    /// What a descriptor offers and the stand-in still refuses, each with
    /// why no offline capture meets the refusal. A capability a descriptor
    /// starts offering lands here or in the stand-in, by decision — never
    /// as a "Not available" banner found in a capture.
    const STAND_IN_REFUSES: &[(Capability, &str)] = &[
        (Capability::ForkSession, "a fork opens a second session; no capture forks a stand-in lane"),
        (Capability::CompactSession, "no capture sends /compact"),
        (Capability::SteerTurn, "a stand-in turn ends as it starts, so there is nothing to steer"),
        (Capability::TurnControl, "a stand-in turn ends as it starts, so there is nothing to stop"),
        (Capability::ModelCatalog, "the pull is quiet: its refusal is the menu's reason row, never a banner"),
        (Capability::Approvals, "the stand-in raises no approval, so no card answers one"),
        (Capability::Questions, "the stand-in asks no question, so no card answers one"),
        (Capability::Account, "captures read the account from the status script, not the lane"),
        (Capability::ClientTools, "no command needs it"),
        (Capability::ReasoningTraces, "no command needs it"),
    ];

    #[test]
    fn the_stand_in_refuses_only_what_no_capture_meets() {
        let lane = scripted_lane().expect("a stand-in connects");
        let held = lane.capabilities();
        for id in ProviderId::registered() {
            for capability in Capability::all() {
                if offers(id, capability) && !held.state(capability).allows_attempt() {
                    assert!(
                        STAND_IN_REFUSES.iter().any(|(refused, _)| *refused == capability),
                        "{} offers {} and the stand-in refuses it: take it in the stand-in, or say here why no capture meets it",
                        id.as_str(),
                        capability.name()
                    );
                }
            }
        }
        // The composer's own controls are never on the list.
        assert!(STAND_IN_REFUSES.iter().all(|(refused, _)| *refused != Capability::SessionConfig));
    }

    /// A mode's detail line claims no more than its backend enforces:
    /// Read-only names the owner's own MCP tools where they still run, and
    /// Muse's Ask the project files it edits unasked.
    #[test]
    fn a_modes_detail_never_claims_more_than_the_provider_enforces() {
        use aui_protocol::PermissionMode;
        let line = |id: ProviderId, mode: PermissionMode| id.descriptor().mode(mode).expect("declared").description;
        let read_only = PermissionMode::DenyUnmatched;
        assert_eq!(line(ProviderId::ClaudeCode, read_only), "Reads only; everything else is refused.");
        assert!(line(ProviderId::Codex, read_only).contains("MCP tools your Codex config auto-approves still run"));
        assert!(line(ProviderId::Muse, read_only).contains("MCP tools you always allowed in Muse still run"));
        let ask = PermissionMode::PromptUnmatched;
        assert!(line(ProviderId::Muse, ask).contains("Files in the project are edited without asking"));
        for id in [ProviderId::ClaudeCode, ProviderId::Codex] {
            assert_eq!(line(id, ask), "Asks before each edit and command.");
        }
    }

    /// W4: the UI table is the adapter table — for every provider.
    /// A fixture that upgrades a cell in any adapter crate fails here
    /// until the UI reads it, which it does by construction now: there is
    /// no hand-copied table left to drift.
    #[test]
    fn the_registry_table_equals_the_adapter_tables() {
        for capability in provider::Capability::all() {
            assert_eq!(
                capability_state(ProviderId::ClaudeCode, capability),
                *provider_claude_code::caps::capabilities().state(capability),
                "claude-code {:?} drifted from its adapter",
                capability
            );
            assert_eq!(
                capability_state(ProviderId::Codex, capability),
                *provider_codex::caps::capabilities().state(capability),
                "codex {:?} drifted from its adapter",
                capability
            );
            assert_eq!(
                capability_state(ProviderId::Muse, capability),
                *provider_muse::capabilities_for_version(provider_muse::MUSE_MCP_VERSION_FLOOR).state(capability),
                "muse {:?} drifted from its adapter",
                capability
            );
        }
    }

    #[test]
    fn three_entries_in_the_registry() {
        assert_eq!(ProviderId::all().len(), 3);
        let ids: Vec<&str> = ProviderId::all().iter().map(|p| p.as_str()).collect();
        assert_eq!(ids, vec!["claude-code", "codex", "muse"], "the registered provider order");
    }

    /// The terminal relay carries the threaded socket through: whatever the
    /// Harness's service actually bound (a fallback or an isolated test
    /// socket) is what every lane's bridge is pointed at — never a
    /// recompute.
    #[test]
    fn terminal_relays_carry_the_threaded_socket() {
        let socket = PathBuf::from("/tmp/bh-1-2/run/terminal-1000000.sock");
        assert_eq!(terminal_relay(&socket).socket, socket);
    }

    #[test]
    fn labels_are_human_names_not_wire_ids() {
        for id in ProviderId::all() {
            assert!(!id.label().contains('-') || id == ProviderId::ClaudeCode);
            assert_ne!(id.label(), id.as_str());
        }
    }

    /// W8, defect 6: the chip humanises full Claude Code model ids the
    /// alias menu never lists — `claude-opus-5[1m]` reads `Opus 5 · 1M`,
    /// never the raw id — while aliases keep the menu's own labels and
    /// unknown ids pass through unmangled.
    #[test]
    fn claude_code_chip_names_full_model_ids() {
        assert_eq!(claude_code_model_label("claude-opus-5[1m]"), "Opus 5 · 1M");
        assert_eq!(claude_code_model_label("claude-opus-5"), "Opus 5");
        assert_eq!(claude_code_model_label("claude-sonnet-4-5"), "Sonnet 4.5");
        assert_eq!(claude_code_model_label("claude-haiku-4-5"), "Haiku 4.5");
        // Dated ids drop the build stamp and join the version with dots;
        // fable is a known family; the 1M context suffix is kept.
        assert_eq!(claude_code_model_label("claude-haiku-4-5-20251001"), "Haiku 4.5");
        assert_eq!(claude_code_model_label("claude-fable-5-1[1m]"), "Fable 5.1 · 1M");
        assert_eq!(claude_code_model_label("fable"), "Fable");
        assert_eq!(claude_code_model_label("opus"), "Opus");
        assert_eq!(claude_code_model_label("sonnet"), "Sonnet");
        assert_eq!(claude_code_model_label("haiku"), "Haiku");
        assert_eq!(claude_code_model_label("future-model-9"), "future-model-9");
        assert_eq!(claude_code_model_label("claude-unknownthing"), "claude-unknownthing");
    }

    /// Q2b: only a Haiku report against a non-Haiku pick is a sub-call.
    /// A Sonnet fallback (or /model switch) under a picked Opus is the
    /// session's own; a Haiku pick's Haiku report is its own; unknown ids
    /// are never sub-calls; placeholders never report at all.
    #[test]
    fn only_a_haiku_report_against_a_non_haiku_pick_is_a_subcall() {
        assert!(claude_code_is_subcall_report("claude-haiku-4-5-20251001", Some("opus")));
        assert!(!claude_code_is_subcall_report("claude-sonnet-4-5-20250822", Some("opus")));
        assert!(!claude_code_is_subcall_report("claude-opus-4-1-20250822", Some("opus")));
        assert!(!claude_code_is_subcall_report("future-model-9", Some("opus")));
        assert!(!claude_code_is_subcall_report("claude-haiku-4-5-20251001", Some("haiku")));
        assert!(!claude_code_is_subcall_report(
            "claude-haiku-4-5-20251001",
            Some("claude-haiku-4-5-20251001")
        ));
        assert!(!claude_code_is_subcall_report("claude-haiku-4-5-20251001", None));
        assert!(!claude_code_is_subcall_report("claude-haiku-4-5-20251001", Some("")));
        assert!(!claude_code_is_subcall_report("<synthetic>", Some("opus")));
        assert!(!claude_code_is_subcall_report("", Some("opus")));
    }

    #[test]
    fn claude_code_named_model_prefers_env_over_everything() {
        let sandbox = TestEnvSandbox::enter("env");
        sandbox.write_home_settings("haiku");
        std::env::set_var("ANTHROPIC_MODEL", "opus");
        assert_eq!(claude_code_named_model(None).as_deref(), Some("opus"));
        // Whitespace-only env is unset — there is no empty-named model —
        // so the next rung answers instead.
        std::env::set_var("ANTHROPIC_MODEL", "   ");
        assert_eq!(claude_code_named_model(None).as_deref(), Some("haiku"));
    }

    #[test]
    fn claude_code_named_model_reads_settings_with_workspace_precedence() {
        let sandbox = TestEnvSandbox::enter("settings");
        // Nothing anywhere: nothing is named, the CLI's default runs.
        assert_eq!(claude_code_named_model(None), None);
        // The global file seeds the chip.
        sandbox.write_home_settings("opus");
        assert_eq!(claude_code_named_model(None).as_deref(), Some("opus"));
        // The workspace file overrides the global one, and the local
        // file overrides both — the CLI's own precedence.
        let workspace = sandbox.state_dir().join("work");
        std::fs::create_dir_all(&workspace).expect("workspace");
        sandbox.write_workspace_settings(&workspace, "settings.json", "haiku");
        assert_eq!(claude_code_named_model(Some(&workspace)).as_deref(), Some("haiku"));
        // A session elsewhere still reads the global seed.
        assert_eq!(claude_code_named_model(None).as_deref(), Some("opus"));
        sandbox.write_workspace_settings(&workspace, "settings.local.json", "sonnet");
        assert_eq!(claude_code_named_model(Some(&workspace)).as_deref(), Some("sonnet"));
    }

    /// an id no registered provider answers to is an
    /// error, never Muse — a record or flag naming a provider this build
    /// does not know opens nothing. Keys and declared routes resolve.
    #[test]
    fn an_unknown_id_is_an_error_never_a_fallback() {
        for raw in ["", "gemini", "Muse", "claude", "ACP"] {
            assert_eq!(ProviderId::resolve(raw), Err(provider::UnknownProvider(raw.to_owned())), "{raw:?}");
            assert_eq!(ProviderId::parse_known(raw), None, "{raw:?}");
        }
        assert_eq!(ProviderId::resolve("echo"), Ok(ProviderId::Muse), "a route the descriptor declares");
        assert_eq!(ProviderId::parse_known("echo"), None, "a route is not a stored key");
        for id in ProviderId::registered() {
            assert_eq!(ProviderId::resolve(id.as_str()), Ok(id));
            assert_eq!(ProviderId::parse_known(id.as_str()), Some(id));
        }
    }

    /// ACP is registered by one line and offered only once the
    /// person configures an agent; a stored key still reads back, and the
    /// handle prints and serialises as the old enum did.
    #[test]
    fn a_configured_provider_is_registered_but_offered_only_once_configured() {
        let keys: Vec<&str> = ProviderId::registered().map(ProviderId::as_str).collect();
        assert_eq!(keys, vec!["claude-code", "codex", "muse", "acp"], "the one provider order");
        let acp = ProviderId::parse_known("acp").expect("registered");
        assert!(!ProviderId::all().contains(&acp), "no agent configured under test: not offered");
        assert!(ProviderId::offered(true).contains(&acp), "a configured agent makes ACP available");
        assert_eq!(resolve_program(acp), None, "nothing configured, nothing to run");
        assert_eq!(format!("{:?}", ProviderId::ClaudeCode), "ClaudeCode");
        assert_eq!(format!("{acp:?}"), "Acp");
        assert_eq!(serde_json::to_string(&ProviderId::Codex).expect("serialises"), r#""codex""#);
        assert_eq!(serde_json::from_str::<ProviderId>(r#""acp""#).ok(), Some(acp));
        assert!(serde_json::from_str::<ProviderId>(r#""gemini""#).is_err(), "an unknown key never reads as some provider");
    }

    #[test]
    fn a_configured_program_is_a_path_as_written_or_a_name_on_the_path() {
        let dir = std::env::temp_dir().join(format!("baaz-configured-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let agent = dir.join("my-agent");
        std::fs::write(&agent, "#!/bin/sh\n").expect("agent");
        assert_eq!(provider::env_path::command_path(&agent, &[]), Some(agent.clone()), "a path as written");
        assert_eq!(provider::env_path::command_path(Path::new("my-agent"), std::slice::from_ref(&dir)), Some(agent.clone()), "a name on the path");
        assert_eq!(provider::env_path::command_path(Path::new("my-agent"), &[]), None);
        assert_eq!(provider::env_path::command_path(Path::new("/nonexistent/baaz-test/agent"), &[]), None, "a path that is not there is not installed");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Every fact the app shows about a provider is its adapter's
    /// declaration, and every behaviour difference is a declared trait:
    /// the registry holds no table of its own.
    #[test]
    fn the_registry_reads_each_adapters_declaration() {
        for id in ProviderId::all() {
            let declared = id.descriptor();
            assert_eq!(id.as_str(), declared.key);
            assert_eq!(id.label(), declared.label);
            assert_eq!(id.install_command(), declared.install_command);
            assert_eq!(id.update_command(), declared.update_command);
            assert_eq!(id.docs_url(), declared.docs_url);
            assert_eq!(id.version_floor(), declared.version_floor);
        }
        // One shared-child provider, and it is the one the window starts.
        let shared: Vec<ProviderId> =
            ProviderId::all().into_iter().filter(|id| id.has(ProviderTrait::SharedChild)).collect();
        assert_eq!(shared.len(), 1);
        assert_eq!(Registry::shared_id(), shared.first().copied());
        // A per-lane CLI spawns a binary; the shared child never does here.
        for id in ProviderId::all() {
            assert_eq!(binary_name(id).is_none(), id.has(ProviderTrait::SharedChild), "{id:?}");
        }
    }

    #[test]
    fn the_last_chosen_provider_survives_a_relaunch() {
        // Serialized against every other test that points the store at a
        // temp dir: two tests pointing it at two dirs at once would read
        // each other's state.
        let guard = crate::store::test_env_lock();
        let dir = std::env::temp_dir().join(format!("baaz-provider-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let old = std::env::var_os("BAAZ_STATE_DIR");
        std::env::set_var("BAAZ_STATE_DIR", &dir);
        // Nothing chosen yet: no pick, so the boot falls back to the
        // command line rather than inventing one.
        assert_eq!(read_last_provider(), None);
        // Each pick lands before the next, so the file's backup is the one
        // before (a quick pair would coalesce into one write).
        write_last_provider(ProviderId::Codex);
        assert_eq!(read_last_provider(), Some(ProviderId::Codex));
        LAST_PROVIDER.flush();
        write_last_provider(ProviderId::Muse);
        assert_eq!(read_last_provider(), Some(ProviderId::Muse));
        LAST_PROVIDER.flush();
        // A file this build cannot parse is set aside and the last good
        // copy read instead (the store rule): the pick before.
        std::fs::write(dir.join("provider.json"), b"not json").expect("seed bad json");
        assert_eq!(read_last_provider(), Some(ProviderId::Codex));
        // With no good copy either, it is no pick at all.
        std::fs::write(dir.join("provider.json"), b"not json").expect("seed bad json");
        let _ = std::fs::remove_file(dir.join("provider.json.bak"));
        assert_eq!(read_last_provider(), None);
        match old {
            Some(value) => std::env::set_var("BAAZ_STATE_DIR", value),
            None => std::env::remove_var("BAAZ_STATE_DIR"),
        }
        drop(guard);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_same_screen_differs_between_providers() {
        // SteerTurn: Emulated on Claude Code (sent as its own turn), Native
        // on Codex — both offered. The point-of-use gates read this table.
        assert!(gate(ProviderId::ClaudeCode, Capability::SteerTurn).is_none());
        assert!(gate(ProviderId::Codex, Capability::SteerTurn).is_none());
        assert!(gate(ProviderId::Codex, Capability::TurnControl).is_none());
        // SessionShell: refused by the Codex adapter — never averaged into one.
        assert_eq!(gate(ProviderId::Codex, Capability::SessionShell).as_deref(), Some("Not available in Codex."));
        // Questions: both ask and both take an answer.
        assert!(gate(ProviderId::ClaudeCode, Capability::Questions).is_none());
        assert!(gate(ProviderId::Codex, Capability::Questions).is_none());
    }

    /// one capability truth. A control is offered only where
    /// the seam would attempt its command, and the table matches what each
    /// adapter actually does (F D1): no offered control is refused.
    #[test]
    fn offered_controls_match_what_each_adapter_does() {
        use Capability as C;
        let offered = |id, c| offers(id, c);
        // Claude Code: compact-now (`/compact`), no
        // out-of-turn shell; fork, steer (as its own turn), images, questions.
        assert!(offered(ProviderId::ClaudeCode, C::CompactSession));
        assert!(!offered(ProviderId::ClaudeCode, C::SessionShell));
        assert!(offered(ProviderId::ClaudeCode, C::ForkSession));
        assert!(offered(ProviderId::ClaudeCode, C::SteerTurn));
        assert!(offered(ProviderId::ClaudeCode, C::ImageInput));
        // Codex: the adapter refuses the out-of-turn shell; questions,
        // compact (`thread/compact/start`), fork
        // (`thread/fork`), steer and stop are native.
        assert!(offered(ProviderId::Codex, C::CompactSession));
        assert!(offered(ProviderId::Codex, C::ForkSession));
        assert!(!offered(ProviderId::Codex, C::SessionShell));
        assert!(offered(ProviderId::Codex, C::Questions));
        assert!(offered(ProviderId::Codex, C::SteerTurn));
        assert!(offered(ProviderId::Codex, C::ImageInput));
        assert!(offered(ProviderId::Codex, C::TurnControl));
        // Muse: everything command-backed but the never-cleanly-run shell.
        for c in [C::ForkSession, C::CompactSession, C::SteerTurn, C::TurnControl, C::ImageInput, C::Questions] {
            assert!(offered(ProviderId::Muse, c), "{c:?} on Muse");
        }
        assert!(!offered(ProviderId::Muse, C::SessionShell));
        // The words a refused control shows name the provider, nothing else.
        assert_eq!(gate(ProviderId::Codex, C::SessionShell).as_deref(), Some("Not available in Codex."));
    }

    fn sample() -> ExternalApproval {
        ExternalApproval {
            id: "appr-1".into(),
            session_id: "s-1".into(),
            provider: ProviderId::Codex,
            options: provider::ApprovalOption::of_choices(&provider_codex::fold::codex_choices(true)),
            headline: "Allow creating /tmp/probe.txt?".into(),
            reason: "Allow creating /tmp/probe.txt containing HELLO as requested?".into(),
            stage_token: None,
            decision_sent: None,
        }
    }

    #[test]
    fn pending_approvals_follow_arrival_order() {
        let mut store = ExternalApprovalStore::empty();
        for id in ["appr-9", "appr-10"] {
            store.inject(ExternalApproval { id: id.into(), ..sample() });
        }
        let pending: Vec<_> = store.pending().iter().map(|a| a.id.as_str()).collect();
        assert_eq!(pending, ["appr-9", "appr-10"]);
    }

    #[test]
    fn the_card_is_never_ahead_of_the_server() {
        let mut store = ExternalApprovalStore::empty();
        store.inject(sample());
        assert!(store.has_pending());
        // The press sends exactly one decision and the card stays pending.
        let sent = store.mark_sent("appr-1", "decline").expect("sent");
        assert_eq!(sent.decision_sent.as_deref(), Some("decline"));
        assert!(store.has_pending(), "a sent decision still waits on the server");
        // A repeat press sends nothing twice.
        assert!(store.mark_sent("appr-1", "accept").is_none());
        // Only the server's notification settles the card.
        assert!(store.resolve("appr-1"));
        assert!(!store.has_pending());
    }

    /// Plan 101 F3: a child that goes takes what it asked with it; a card
    /// of Baaz's own that no turn waits on stays for the person.
    #[test]
    fn a_lost_child_keeps_only_baazs_own_waiting_cards() {
        let mut store = ExternalApprovalStore::empty();
        for id in ["own-1", "own-2", "theirs"] {
            store.inject(ExternalApproval { id: id.into(), ..sample() });
        }
        store.note_outlives_turn("own-1");
        store.note_outlives_turn("theirs");
        store.clear_except(|id| id.starts_with("own-"));
        assert_eq!(store.ids(), ["own-1"], "own-2 was a call the lost turn held; theirs was the child's");
        assert!(store.ids_of_turn().is_empty());
    }

    /// docs/90 a background sub-agent's ask is not among the ones its
    /// turn's end withdraws; the mark goes with the ask.
    #[test]
    fn a_background_ask_is_not_of_the_turn() {
        let mut store = ExternalApprovalStore::empty();
        store.note_outlives_turn("appr-1");
        store.inject(sample());
        assert_eq!(store.ids_of_turn(), ["appr-1"], "a mark before the ask is no mark");
        store.note_outlives_turn("appr-1");
        assert!(store.ids_of_turn().is_empty() && store.has_pending());
        store.resolve("appr-1");
        store.inject(sample());
        assert_eq!(store.ids_of_turn(), ["appr-1"]);
    }

    /// Seed `dir` with a fake binary and resolve against it alone: no
    /// real `PATH` or `HOME` is read.
    fn seeded_binary(dir: &std::path::Path, name: &str) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, b"fake").expect("seed a fake binary");
        path
    }

    fn lane_path(id: ProviderId, chosen: Option<&Path>, dirs: &[PathBuf], fallbacks: &[PathBuf]) -> Option<PathBuf> {
        provider::env_path::locate(binary_name(id)?, chosen.map(|p| (p, provider::env_path::Found::PathYouSet)), dirs, fallbacks)
            .map(|resolved| resolved.path)
    }

    /// No `PATH` entries and no fallbacks: nothing outside the dirs the
    /// test names can answer, on any machine this runs on.
    fn empty_search() -> (Vec<PathBuf>, Vec<PathBuf>) {
        (Vec::new(), Vec::new())
    }

    #[test]
    fn muse_has_no_binary_to_resolve() {
        let (paths, fallbacks) = empty_search();
        assert_eq!(lane_path(ProviderId::Muse, None, &paths, &fallbacks), None);
    }

    #[test]
    fn path_lookup_finds_the_binary() {
        let dir = std::env::temp_dir().join(format!("baaz-resolve-path-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        let claude = seeded_binary(&dir, "claude");
        let (_, fallbacks) = empty_search();
        assert_eq!(
            lane_path(ProviderId::ClaudeCode, None, std::slice::from_ref(&dir), &fallbacks),
            Some(claude)
        );
        // `codex` was never seeded, so only `claude` resolves here — and
        // the empty fallback list keeps the real install locations out of
        // the answer on any machine this runs on.
        assert_eq!(
            lane_path(ProviderId::Codex, None, std::slice::from_ref(&dir), &fallbacks),
            None
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_env_override_wins_over_path() {
        let path_dir = std::env::temp_dir().join(format!("baaz-resolve-env-path-{}", std::process::id()));
        let env_dir = std::env::temp_dir().join(format!("baaz-resolve-env-over-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path_dir);
        let _ = std::fs::remove_dir_all(&env_dir);
        std::fs::create_dir_all(&path_dir).expect("temp dir");
        std::fs::create_dir_all(&env_dir).expect("temp dir");
        seeded_binary(&path_dir, "codex");
        let preferred = seeded_binary(&env_dir, "codex");
        let (_, fallbacks) = empty_search();
        // A directory override names the binary inside it.
        assert_eq!(
            lane_path(
                ProviderId::Codex,
                Some(&env_dir),
                std::slice::from_ref(&path_dir),
                &fallbacks
            ),
            Some(preferred)
        );
        // A missing override is a miss, not a fallthrough to PATH: an
        // explicit but wrong path must not silently resolve elsewhere.
        let missing = env_dir.join("no-such-dir");
        assert_eq!(
            lane_path(ProviderId::Codex, Some(&missing), &[], &fallbacks),
            None
        );
        let _ = std::fs::remove_dir_all(&path_dir);
        let _ = std::fs::remove_dir_all(&env_dir);
    }

    #[test]
    fn dock_fallbacks_cover_a_minimal_path() {
        let home = std::env::temp_dir().join(format!("baaz-resolve-home-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        let local_bin = home.join(".local/bin");
        std::fs::create_dir_all(&local_bin).expect("temp dir");
        let claude = seeded_binary(&local_bin, "claude");
        let claude_local = home.join(".claude/local");
        std::fs::create_dir_all(&claude_local).expect("temp dir");
        seeded_binary(&claude_local, "claude");
        // No PATH entries at all, as from the Dock: the fallbacks still
        // find it, `~/.local/bin` ahead of `~/.claude/local`.
        assert_eq!(
            lane_path(ProviderId::ClaudeCode, None, &[], &provider::env_path::fallback_dirs(&home)),
            Some(claude)
        );
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn every_request_shape_reaches_the_store() {
        let mut store = ExternalApprovalStore::empty();
        for i in 0..3 {
            let mut approval = sample();
            approval.id = format!("appr-{i}");
            store.inject(approval);
        }
        assert_eq!(store.pending().len(), 3);
    }
}
