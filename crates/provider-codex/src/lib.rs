//! `provider-codex` — the Codex CLI implementation of the provider seam.
//!
//! Neutral [`Command`]s in, `codex app-server` JSON-RPC on a pipe, neutral
//! [`Ack`]s and [`ProviderEvent`]s out. Every wire spelling (frame shapes,
//! method names, the `data` catalog key, the `accept` decision token) lives
//! in this crate; nothing outside it names one.
//!
//! Two facts shape this adapter and differ from `provider-claude-code`:
//!
//! * The protocol is bidirectional: the server sends requests to us (notably
//!   approval requests) that the pump must answer. See [`crate::child`].
//! * Baaz cannot choose the thread id. The server mints it on `thread/start`
//!   and the session mapping stores it; [`Ack::Session`] carries the minted
//!   id, never a client-chosen one.

#![deny(missing_docs)]
#![deny(rustdoc::broken_intra_doc_links)]

pub mod account;
pub mod caps;
pub mod child;
pub mod fold;
pub mod frame;
pub mod home;
pub mod probe;
pub mod rollout;
pub mod registry;
pub mod terminal;
pub mod worktree_git;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use aui_protocol::PermissionMode;
use crossbeam_channel::{unbounded, Receiver, Sender};
use provider::{
    Ack, CapabilitySet, Command, ConnectInfo, Handshake, ModelSummary, PendingApproval,
    PendingQuestion, ProviderAdapter, ProviderError, ProviderEvent, ProviderId, SubmissionPart,
};
pub use caps::{capabilities, codex_version_supported, CODEX_VERSION_FLOOR};

/// The last `model/list` read in this process per Codex home, as each
/// model's default reasoning level: the catalog belongs to the account the
/// home signs in as, not to the session, so a resumed child reuses what an
/// earlier one read instead of waiting on the network again. Refreshed by
/// every catalog read; lives until restart.
type CatalogDefaults = HashMap<String, Option<String>>;
static CATALOG_DEFAULTS: Mutex<Option<HashMap<std::path::PathBuf, CatalogDefaults>>> = Mutex::new(None);

/// Every model id a `model/list` read in this process named, across Codex
/// homes, sorted: what the host tells an agent Codex offers when no open
/// session holds the catalog (an agent shelled out to
/// `codex --help` to find a model id). Empty until a Codex session read one.
pub fn cached_model_ids() -> Vec<String> {
    let mut ids: Vec<String> = CATALOG_DEFAULTS
        .lock()
        .ok()
        .and_then(|cached| cached.as_ref().map(|homes| homes.values().flat_map(|models| models.keys().cloned()).collect()))
        .unwrap_or_default();
    ids.sort();
    ids.dedup();
    ids
}

use child::{
    initialize_request, initialized_notification, thread_ids, thread_start_request, turn_id_from,
    thread_compact_request, thread_goal_clear_request, thread_goal_set_request, turn_interrupt_request, turn_start_request, turn_steer_request, ApprovalAnswer, ApprovalKind,
    CommandApprovalDecision, FileChangeApprovalDecision, NetworkPolicyAction, PermissionGrantScope,
    PermissionsApprovalAnswer, RunningChild,
};
use fold::CodexFold;

/// The Codex implementation: neutral commands in, one long-lived
/// `codex app-server` child per session, neutral acks and events out.
///
/// The event pump is the child's own pump routing through the shared fold
/// under a mutex, so `ReadAccount` sees the live meter. Spawning stays in
/// `OpenSession`; tests never spawn — every test runs offline against the
/// checked-in fixtures.
pub struct CodexAdapter {
    program: String,
    tx: Sender<ProviderEvent>,
    rx: Receiver<ProviderEvent>,
    fold: Arc<Mutex<CodexFold>>,
    child: Mutex<Option<Arc<RunningChild>>>,
    owner: provider::runtime::ChildOwner,
    session_id: Mutex<Option<String>>,
    thread_id: Mutex<Option<String>>,
    model: Mutex<Option<String>>,
    /// A mid-session approval-mode pick the next `turn/start` carries as
    /// its `approvalPolicy` + `sandboxPolicy` override ("for this turn and
    /// subsequent turns", per `TurnStartParams.json`). Taken by that turn;
    /// put back when the turn fails to start.
    pending_turn_mode: Mutex<Option<PermissionMode>>,
    /// docs/90 the folder the next `turn/start` moves the thread to:
    /// the one its resume named, when the one the thread recorded is gone.
    pending_turn_cwd: Mutex<Option<String>>,
    /// The approval mode the thread runs under as far as this adapter
    /// knows: what `thread/start` or `thread/resume` answered (or asked
    /// for), then each override a started turn carried. A pick equal to it
    /// queues no override (docs/88 C.6), so an unchanged turn's
    /// `turn/start` carries only `threadId`, `model` and `input`. `None`
    /// (not known) lets every pick through.
    thread_mode: Mutex<Option<PermissionMode>>,
    /// The last explicit level a started turn carried. `effort` on
    /// `turn/start` applies "for this turn and subsequent turns", so while
    /// this is set a Default turn must reset to the model's default rather
    /// than omit the key (see [`child::turn_effort`]). Cleared on every
    /// open and resume, and by a reset that lands.
    sent_effort: Arc<Mutex<Option<String>>>,
    /// Each catalog model's `defaultReasoningEffort`, resolved once per
    /// child: the level a Default turn resets to. A model the catalog does
    /// not list (an alias) maps to `None`, so a reset with no known level
    /// never refetches `model/list` on every turn. Cleared with each new
    /// child.
    model_defaults: Arc<Mutex<Option<CatalogDefaults>>>,
    /// A resume's effort lookup still running in the background (see
    /// [`Self::settle_effort_later`]): closed when it lands. A turn, or a
    /// catalog read, waits for it first, so neither acts on a half-known
    /// level nor fetches the catalog twice.
    effort_lookup: Mutex<Option<Receiver<()>>>,
    connected: Mutex<bool>,
    version: Mutex<Option<String>>,
    /// Where the terminal relay lives, set by the host before the session
    /// commands run: the bridge binary and the socket to point it at.
    /// `None` means no relay: the child spawns without the bridge (but
    /// still with the inherit-nothing disables below).
    terminal: Mutex<Option<TerminalRelay>>,
    /// Whether the session may inherit the owner's own MCP servers and
    /// plugins: the Settings › MCP "Use my own MCP servers" switch
    /// (`Layout.use_own_mcp.codex`), set by the host before the session
    /// commands run. Off means inherit-nothing (the default); on means
    /// the disables are skipped while the bridge still rides when a relay
    /// is set. Applies to sessions started after the change.
    use_own_mcp: Mutex<bool>,
    /// The servers the person added in Baaz (docs/90 4.6), set by the
    /// host before the session commands run: every spawn carries them as
    /// `-c mcp_servers.<name>={…}` ([`crate::terminal::added_overrides`])
    /// and their values as child variables ([`Self::child_env`]).
    added_mcp: Mutex<provider::added_mcp::AddedMcp>,
    /// The state dir the Baaz-owned Codex home lives under, pinned by the
    /// host after ensuring it. `None` resolves through
    /// [`provider::child_env::state_dir`] (which honours
    /// `BAAZ_STATE_DIR`) — env-only, so tests never touch the real
    /// Application Support dir unless they point there.
    state_override: Mutex<Option<std::path::PathBuf>>,
    /// The session's `OpenSession.env` (or `ResumeSession.env`): every
    /// child this lane spawns (the open or resume, and each revive) starts
    /// with it.
    session_env: Mutex<Vec<(String, String)>>,
    /// Stand-in owner `$HOME` for home upkeep (tests): the dir whose
    /// `.codex` is linked from. Production reads the real `HOME`.
    home_override: Option<std::path::PathBuf>,
    /// The current child's stderr, shared by every child this adapter
    /// spawns: what the failure view quotes (docs/71 §3).
    stderr: provider::StderrTail,
    /// A revive took the dead child out and has not yet put a live one
    /// back (its spawn or handshake failed): the session is still lost.
    revive_owed: std::sync::atomic::AtomicBool,
    /// docs/90 5.15: the extra sandbox roots a session in a linked
    /// git worktree needs to commit on its own branch
    /// ([`worktree_git::linked_worktree_git_roots`]), from the folder its
    /// `OpenSession` / `ResumeSession` named; empty elsewhere. Every spawn
    /// carries them on the argv and every `workspaceWrite` policy a turn or
    /// a settings update sends carries them too.
    git_roots: Mutex<Vec<String>>,
}

/// Where the terminal relay lives: the bridge to spawn and the socket to
/// point it at.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TerminalRelay {
    /// Absolute path of the `mcp-bridge` binary beside the running baaz
    /// binary (or inside the app bundle next to it).
    pub bridge: std::path::PathBuf,
    /// `<support_dir>/run/terminal-<pid>.sock`: what the bridge's
    /// `--socket` names.
    pub socket: std::path::PathBuf,
}

/// The token budget Codex keeps of each tool's output in the thread: about the size of Claude's 12,000-character Bash cap.
pub const TOOL_OUTPUT_TOKEN_LIMIT: u32 = 3000;

/// `-c tool_output_token_limit=3000` (accepted by `app-server`, probed
/// live 25 Nov 2026). On the argv.
pub fn tool_output_limit() -> [String; 2] {
    ["-c".to_owned(), format!("tool_output_token_limit={TOOL_OUTPUT_TOKEN_LIMIT}")]
}

/// `-c project_doc_fallback_filenames=["CLAUDE.md"]`: Codex reads a repo's
/// CLAUDE.md when it has no AGENTS.md. Never creates a file.
pub fn claude_md_fallback() -> [String; 2] {
    ["-c".to_owned(), r#"project_doc_fallback_filenames=["CLAUDE.md"]"#.to_owned()]
}

impl CodexAdapter {
    /// Hold the CLI `program` (usually `codex`). Spawning stays in
    /// [`ProviderAdapter::connect`] and `OpenSession`; tests never spawn —
    /// every test runs offline against the checked-in fixtures.
    pub fn new(program: &str) -> Self {
        let (tx, rx) = unbounded();
        Self {
            program: program.into(),
            tx,
            rx,
            fold: Arc::new(Mutex::new(CodexFold::new())),
            child: Mutex::new(None),
            owner: Default::default(),
            session_id: Mutex::new(None),
            thread_id: Mutex::new(None),
            model: Mutex::new(None),
            pending_turn_mode: Mutex::new(None),
            pending_turn_cwd: Mutex::new(None),
            thread_mode: Mutex::new(None),
            sent_effort: Arc::new(Mutex::new(None)),
            model_defaults: Arc::new(Mutex::new(None)),
            effort_lookup: Mutex::new(None),
            connected: Mutex::new(false),
            version: Mutex::new(None),
            terminal: Mutex::new(None),
            use_own_mcp: Mutex::new(false),
            added_mcp: Mutex::new(provider::added_mcp::AddedMcp::default()),
            state_override: Mutex::new(None),
            session_env: Mutex::new(Vec::new()),
            home_override: None,
            stderr: provider::StderrTail::new(),
            revive_owed: std::sync::atomic::AtomicBool::new(false),
            git_roots: Mutex::new(Vec::new()),
        }
    }

    /// Point home upkeep at a stand-in owner `$HOME` (tests): links are
    /// read from `<home>/.codex`, and the Baaz home is still ensured
    /// under the resolved state dir — so pin a temp state dir too and
    /// the spawn touches nothing real.
    pub fn with_home(mut self, home: std::path::PathBuf) -> Self {
        self.home_override = Some(home);
        self
    }

    /// Point the terminal relay at the bridge and socket before the
    /// session commands run. Every open and resume then spawns its child
    /// with the bridge as a per-session MCP server (`-c
    /// mcp_servers.baaz.…`), process-scoped — the owner's config file is
    /// never touched.
    pub fn set_terminal_relay(&self, relay: TerminalRelay) {
        *self.terminal.lock().expect("terminal mutex") = Some(relay);
    }

    /// Let the session inherit the owner's own MCP servers and plugins:
    /// the Settings › MCP "Use my own MCP servers" switch. When on,
    /// [`Self::spawn_args_for`] skips every disable (server and plugin)
    /// while the bridge still rides when a relay is set; install
    /// suggestions stay off. Off by default.
    pub fn set_use_own_mcp(&self, use_own: bool) {
        *self.use_own_mcp.lock().expect("use-own-mcp mutex") = use_own;
    }

    /// The servers the person added in Baaz (docs/90 4.6): every spawn
    /// after this carries them.
    pub fn set_added_mcp(&self, added: provider::added_mcp::AddedMcp) {
        *self.added_mcp.lock().expect("added-mcp mutex") = added;
    }

    /// Pin the state dir the Baaz-owned Codex home lives under: the host
    /// ensures the home and pins it here, so children resolve through it
    /// even when this process's own env names another `CODEX_HOME`.
    /// Tests pin a temp dir instead of the real Application Support dir.
    pub fn set_state_dir(&self, dir: std::path::PathBuf) {
        *self.state_override.lock().expect("state mutex") = Some(dir);
    }

    /// The state dir for this adapter: the pin first, else this run's
    /// state dir (which honours `BAAZ_STATE_DIR`).
    fn resolved_state_dir(&self) -> std::path::PathBuf {
        self.state_override.lock().expect("state mutex").clone().unwrap_or_else(provider::child_env::state_dir)
    }

    /// Baaz's appended note as this build composes it: the
    /// bridge's tools are named only when the bridge rides the session.
    fn compose_note(&self) -> String {
        let bridge = self.terminal.lock().expect("terminal mutex").is_some();
        provider::note::compose(provider::note::NoteTools { bridge })
    }

    /// The note `session_id` was opened with, else this build's — stored
    /// now, so every later resume sends the same bytes.
    fn note_for(&self, session_id: &str) -> String {
        provider::note::for_session(&self.note_state_dir(), session_id, || self.compose_note())
    }

    /// Where notes are stored: the state dir. A unit test that pinned none
    /// stores them in a temp folder, never the real state dir.
    fn note_state_dir(&self) -> std::path::PathBuf {
        #[cfg(test)]
        if self.state_override.lock().expect("state mutex").is_none() {
            return std::env::temp_dir().join(format!("baaz-test-notes-{}", std::process::id()));
        }
        self.resolved_state_dir()
    }

    /// The Baaz-owned Codex home this adapter spawns children with.
    /// Env-only: creates nothing (see [`Self::prepare_home`]).
    fn resolved_home(&self) -> std::path::PathBuf {
        crate::home::home_dir(&self.resolved_state_dir())
    }

    /// The env for a child of this adapter: the session's own variables
    /// (`OpenSession.env`), then `CODEX_HOME` for the Baaz home, applied on
    /// top of the [`provider::child_env`] scrub.
    fn child_env(&self) -> Vec<(String, String)> {
        let mut env = self.session_env.lock().expect("session env mutex").clone();
        env.extend(crate::home::child_env(&self.resolved_home()));
        env.extend(self.added_mcp_env());
        env
    }

    /// The bridge's token for `session_id`'s child, when the relay rides
    /// its argv ([`crate::terminal::bridge_env`]).
    fn bridge_env(&self, session_id: &str) -> Option<(String, String)> {
        self.terminal.lock().expect("terminal mutex").is_some().then(|| crate::terminal::bridge_env(session_id))
    }

    /// A-009: Baaz's `open` first on the `PATH` of `session_id`'s child,
    /// and its `BROWSER`, with the bridge session's variables
    /// ([`provider::open_shim::child_env`]), when the relay rides the child.
    /// The script lives in the state dir (a unit test that pinned none: a
    /// temp folder, like the notes).
    fn open_env(&self, session_id: &str) -> Vec<(String, String)> {
        let Some(relay) = self.terminal.lock().expect("terminal mutex").clone() else { return Vec::new() };
        let path = provider::env_path::child_path_for(std::path::Path::new(&self.program));
        provider::open_shim::child_env(&self.note_state_dir(), &relay.bridge, &relay.socket, session_id, &path)
    }

    /// The added servers' values as the child variables
    /// [`crate::terminal::added_overrides`] names (docs/90 4.6).
    fn added_mcp_env(&self) -> Vec<(String, String)> {
        self.added_mcp.lock().expect("added-mcp mutex").child_env()
    }

    /// Build the resume environment for the source of this session.
    fn resume_env_for(&self, session_id: &str) -> Vec<(String, String)> {
        if crate::home::imported(session_id) {
            // A pin at another owner home (a fixture, docs/72) points the
            // child at that home's `.codex`; the real `HOME` needs none.
            // The session's own variables ride either way.
            let mut env = self.session_env.lock().expect("session env mutex").clone();
            env.extend(
                crate::home::import_override(session_id)
                    .map(|owner| crate::home::child_env(&crate::home::owner_home_dir(&owner)))
                    .unwrap_or_default(),
            );
            env.extend(self.added_mcp_env());
            env.extend(self.bridge_env(session_id));
            env.extend(self.open_env(session_id));
            env
        } else {
            let mut env = self.child_env();
            env.extend(self.bridge_env(session_id));
            env.extend(self.open_env(session_id));
            env
        }
    }

    /// Whether a resume of `session_id` names a home (the Baaz one, or a
    /// pinned fixture's), so the home upkeep runs first: not for one that
    /// keeps the owner's real home.
    fn resume_names_a_home(session_id: &str) -> bool {
        !crate::home::imported(session_id) || crate::home::import_override(session_id).is_some()
    }

    /// Best-effort home upkeep before a spawn: ensure the dir and its
    /// owner links, then re-check the rotating `auth.json` link. Errors
    /// are ignored — the spawn below reports an unusable home honestly,
    /// and probes (which never call this) keep reading the owner's home.
    fn prepare_home(&self) {
        let state = self.resolved_state_dir();
        let owner = match &self.home_override {
            Some(owner) => Some(owner.clone()),
            None => std::env::var_os("HOME").map(std::path::PathBuf::from),
        };
        if let Some(owner) = owner {
            let _ = crate::home::ensure_home(&owner, &state);
            let _ = crate::home::relink_auth(&owner, &state);
        }
    }

    /// The `app-server` argv fragment for `session_id`: the bridge as a
    /// per-session MCP server when a relay is set, then — unless the
    /// owner's own servers were opted into — a full-table disable for
    /// every inherited server (bundled floor plus file-configured) and
    /// every plugin off (`features.plugins=false`), so the session sees
    /// Baaz's tools and nothing else; install suggestions are off either
    /// way (`features.tool_suggest=false`). Last, either way, the servers
    /// the person added in Baaz (docs/90 4.6,
    /// [`crate::terminal::added_overrides`]), which a disable never
    /// silences. The disables ride EVERY session,
    /// relay or not: the Z5 probe (docs/19-codex.md) listed a bare
    /// `app-server` at 5 servers and 104 owner tools — a session without
    /// a relay spawns no bridge but still spawns silenced. No spawn — see
    /// [`crate::terminal::server_overrides`] — so tests drive this
    /// without spending the owner's money.
    pub fn spawn_args_for(&self, session_id: &str) -> Vec<String> {
        let relay = self.terminal.lock().expect("terminal mutex").clone();
        let use_own = *self.use_own_mcp.lock().expect("use-own-mcp mutex");
        let mut args = match relay {
            Some(relay) => {
                crate::terminal::server_overrides(&relay.bridge, &relay.socket, session_id)
            }
            None => Vec::new(),
        };
        // A repo with only CLAUDE.md: Codex reads it when no AGENTS.md is
        // there. On the
        // argv, never in the home's config.toml (a copy since docs/90 1.0).
        args.extend(claude_md_fallback());
        args.extend(tool_output_limit());
        // the skills the person switched off on the Skills
        // page, on the argv (`skills.config` turns a
        // skill off in `skills/list`).
        let off = provider::skill_switches::load(&provider::child_env::state_dir()).off_for("codex");
        if let Some(config) = provider::skill_switches::codex_config_arg(&off) {
            args.extend(["-c".to_owned(), config]);
        }
        // docs/88 C.4: Baaz cannot act on an install suggestion.
        args.extend(crate::terminal::tool_suggest_off());
        let added = self.added_mcp.lock().expect("added-mcp mutex").clone();
        let config = if crate::home::imported(session_id) {
            let env = self.session_env.lock().expect("session env mutex");
            let child_var = |name| env.iter().rev().find(|(key, _)| key == name)
                .map(|(_, value)| std::path::PathBuf::from(value))
                .or_else(|| std::env::var_os(name).map(std::path::PathBuf::from));
            crate::home::import_override(session_id).map(|owner| crate::home::owner_home_dir(&owner))
                .or_else(|| child_var("CODEX_HOME")).or_else(|| child_var("HOME").map(|home| home.join(".codex")))
                .map(|dir| dir.join("config.toml"))
        } else {
            let copy = self.resolved_home().join("config.toml");
            // Before the first preparation, a preview can only see the source.
            // Once a copy exists it is exactly what app-server will load.
            if matches!(copy.try_exists(), Ok(false)) {
                self.home_override.as_ref().map(|home| crate::home::owner_home_dir(home).join("config.toml"))
                    .or_else(crate::terminal::codex_config_path)
            } else {
                Some(copy)
            }
        };
        args.extend(crate::terminal::shell_excludes(config.as_deref()));
        if !use_own {
            // An added server of the same name replaces it below instead.
            args.extend(crate::terminal::disable_overrides(
                crate::terminal::inherited_servers()
                    .iter()
                    .map(String::as_str)
                    .filter(|name| !added.servers.iter().any(|server| server.name == *name)),
            ));
            // docs/88 C.3: one key for every plugin, config-named or
            // installed remotely (see `plugins_off`).
            args.extend(crate::terminal::plugins_off());
        }
        // docs/90 5.15: a linked worktree's git dirs, so a commit on its own
        // branch needs no ask.
        if let Some(roots) = worktree_git::writable_roots_override(&self.git_roots.lock().expect("git roots mutex")) {
            args.extend(roots);
        }
        // docs/90 4.6: the servers the person added in Baaz, last, so they
        // win over a same-named server from the person's own config.
        args.extend(crate::terminal::added_overrides(&added));
        args
    }

    /// The folder the session runs in, as its open or resume named it:
    /// what its sandbox's extra git roots are read from (docs/90 5.15).
    pub fn set_workspace(&self, workspace: Option<&str>) {
        let roots = workspace.map(|folder| worktree_git::linked_worktree_git_roots(std::path::Path::new(folder))).unwrap_or_default();
        *self.git_roots.lock().expect("git roots mutex") = roots;
    }

    fn require_child(&self) -> Result<(), ProviderError> {
        if self.child.lock().expect("child mutex").is_some() {
            Ok(())
        } else {
            Err(ProviderError::Unavailable { reason: "no session child is running".into() })
        }
    }

    fn check_session(&self, session_id: &str) -> Result<(), ProviderError> {
        match self.session_id.lock().expect("session mutex").as_deref() {
            Some(held) if held == session_id => Ok(()),
            Some(held) => Err(ProviderError::Rejected {
                reason: format!("this adapter holds session {held}, not {session_id}"),
            }),
            None => Err(ProviderError::Unavailable { reason: "no session child is running".into() }),
        }
    }

    fn unavailable(error: child::RequestError) -> ProviderError {
        ProviderError::Unavailable { reason: error.reason }
    }

    /// A failed `thread/resume`: the app-server's "no rollout found" means
    /// the thread's history is not on this machine any more — a resume can
    /// never succeed, so it is refused typed (`HistoryMissing`) for the
    /// host's plain sentence. Anything else stays `Unavailable`.
    fn resume_failure(error: child::RequestError) -> ProviderError {
        if error.reason.contains("no rollout found") {
            return ProviderError::launch_refusal(
                provider::RefusalHint::HistoryMissing,
                "Session history missing",
                error.reason,
            );
        }
        Self::unavailable(error)
    }

    /// Run the opening sequence over a fresh child: `initialize`, the
    /// `initialized` notification, `model/list` to resolve the model, then
    /// `thread/start` with that explicit model. The server mints the thread
    /// (and session) id; both are stored, never assumed.
    ///
    /// `open_id` is the `OpenSession` request id: the bridge's `--session`
    /// when a relay is set. Codex mints the thread id itself, so it cannot
    /// be known at spawn — the request id is the Baaz-minted identity the
    /// app registers with the service before the send, and the minted
    /// thread id is registered when the ack lands.
    fn open_session(
        &self,
        open_id: &str,
        workspace: Option<&str>,
        model: Option<&str>,
        mode: Option<PermissionMode>,
    ) -> Result<Ack, ProviderError> {
        if self.child.lock().expect("child mutex").is_some() {
            return Err(ProviderError::Rejected {
                reason: "this adapter already holds a session child; fork or resume instead"
                    .into(),
            });
        }
        self.prepare_home();
        let extra = self.spawn_args_for(open_id);
        let mut env = self.child_env();
        env.extend(self.bridge_env(open_id));
        env.extend(self.open_env(open_id));
        let running = self.spawn_handshaken(&extra, &env)?;
        let rows = Self::fetch_catalog(&running).map_err(Self::unavailable)?;
        self.remember_defaults(Self::defaults_of(&rows));
        // A requested model is taken as named even when the catalog does not
        // list it (aliases travel here — `gpt-6-*` runs while `model/list`
        // names no such row); only an absent request falls back to the
        // catalog default.
        let resolved = match model {
            Some(requested) => requested.to_owned(),
            None => rows
                .iter()
                .find(|row| row.is_default)
                .or_else(|| rows.first())
                .map(|row| row.id.clone())
                .ok_or_else(|| ProviderError::Unavailable {
                    reason: "model/list answered with no usable model".into(),
                })?,
        };
        let cwd = workspace.map(str::to_owned).or_else(|| {
            std::env::current_dir().ok().map(|cwd| cwd.to_string_lossy().into_owned())
        });
        let cwd = cwd.as_deref().unwrap_or(".");
        let note = self.compose_note();
        let started = running
            .send_frame(thread_start_request(running.next_request_id(), cwd, &resolved, mode, Some(&note)))
            .map_err(Self::unavailable)?;
        let (thread_id, session_id) =
            thread_ids(&started).ok_or_else(|| ProviderError::Unavailable {
                reason: "thread/start answered without thread ids".into(),
            })?;
        provider::note::store(&self.note_state_dir(), &session_id, &note);
        let held = child::reported_mode(&started).or(mode);
        *self.thread_mode.lock().expect("mode mutex") = held;
        *self.pending_turn_mode.lock().expect("mode mutex") = None;
        self.announce_mode(&session_id, held);
        *self.session_id.lock().expect("session mutex") = Some(session_id.clone());
        // The session's own thread: a native subagent's is any other (2.11b).
        self.fold.lock().expect("fold mutex").set_root_thread(&thread_id);
        *self.thread_id.lock().expect("thread mutex") = Some(thread_id);
        *self.sent_effort.lock().expect("effort mutex") = None;
        *self.model.lock().expect("model mutex") = Some(resolved.clone());
        self.fold.lock().expect("fold mutex").set_model(&resolved);
        // The gated MCP tools run in this cwd, and their elicitation
        // approvals name it — the requests themselves carry none.
        self.fold.lock().expect("fold mutex").set_workspace(cwd);
        // The lane is up: ask its own server for the rate limits before
        // handing over the child, so the usage card has a reading from
        // the first frame rather than waiting on the first push.
        self.refresh_rate_limits(&running);
        *self.child.lock().expect("child mutex") = Some(Arc::new(running));
        Ok(Ack::Session { session_id, title: None })
    }

    /// How long the lane waits for the usage read on connect. The method
    /// is read-only and normally answers at once; the bound is what keeps
    /// a hung server from holding a session open hostage.
    const RATE_LIMITS_TIMEOUT: Duration = provider::runtime::deadlines::USAGE;

    /// Ask the lane's own server for its rate limits and fold the answer
    /// into the account snapshot. Best-effort: an old server that never
    /// learned the method, or one that hangs past the timeout, simply
    /// leaves the snapshot to the `account/rateLimits/updated` pushes —
    /// a session must never fail to open for want of a meter.
    fn refresh_rate_limits(&self, running: &RunningChild) {
        // The network request runs off the session open path. ReadAccount
        // and account/rateLimits/updated expose its eventual snapshot.
        let Ok(answer) = running.request_detached("account/rateLimits/read", serde_json::json!({})) else {
            return;
        };
        let fold = Arc::clone(&self.fold);
        let _ = std::thread::Builder::new().name("codex-rate-limits".into()).spawn(move || {
            if let Ok(Ok(result)) = answer.recv_timeout(Self::RATE_LIMITS_TIMEOUT) {
                if let Ok(mut fold) = fold.lock() {
                    fold.observe_rate_limits(&result);
                }
            }
        });
    }

    fn running(&self) -> Result<Arc<RunningChild>, ProviderError> {
        self.child.lock().expect("child mutex").clone().ok_or_else(|| ProviderError::Unavailable {
            reason: "no session child is running".into(),
        })
    }

    /// Walk every `model/list` page over `running`: `includeHidden` on page
    /// one, the returned `nextCursor` riding `cursor` after, rows
    /// concatenated in provider order (see [`child::model_list_request`]
    /// and [`child::next_cursor`]). A repeated cursor ends the walk rather
    /// than looping — the server names each successor once.
    /// Every catalog row's default level, by model id.
    fn defaults_of(rows: &[child::ModelInfo]) -> HashMap<String, Option<String>> {
        rows.iter().map(|row| (row.id.clone(), row.default_effort.clone())).collect()
    }

    /// `model`'s default level, from the catalog resolved once per child
    /// (see [`Self::model_defaults`]). A fetch that fails resolves to an
    /// empty catalog — no known default, said on the chip — rather than a
    /// refetch on every turn.
    fn model_default(&self, model: &str) -> Result<Option<String>, ProviderError> {
        self.await_effort_lookup();
        if let Some(defaults) = self.model_defaults.lock().expect("defaults mutex").as_ref() {
            return Ok(defaults.get(model).cloned().flatten());
        }
        // Another session's child already read the catalog in this run:
        // `model/list` can be a multi-second network fetch when Codex's own
        // cache is cold (3.4 s measured 2026-10-18), and a resume waited on
        // it before acking.
        let home = self.resolved_home();
        if let Some(defaults) = Self::cached_catalog(&home) {
            let found = defaults.get(model).cloned().flatten();
            *self.model_defaults.lock().expect("defaults mutex") = Some(defaults);
            return Ok(found);
        }
        let rows = Self::fetch_catalog(self.running()?.as_ref()).unwrap_or_default();
        let defaults = Self::defaults_of(&rows);
        let found = defaults.get(model).cloned().flatten();
        self.remember_defaults(defaults);
        Ok(found)
    }

    /// The catalog an earlier child in this process read for `home`.
    fn cached_catalog(home: &std::path::Path) -> Option<CatalogDefaults> {
        CATALOG_DEFAULTS.lock().ok().and_then(|cached| cached.as_ref()?.get(home).cloned())
    }

    /// Wait for a resume's background effort lookup, when one is still
    /// running ([`Self::settle_effort_later`]). Bounded like any request.
    fn await_effort_lookup(&self) {
        let pending = self.effort_lookup.lock().expect("lookup mutex").take();
        if let Some(done) = pending {
            let _ = done.recv_timeout(provider::runtime::deadlines::APP_SERVER);
        }
    }

    /// Decide whether a resumed thread's standing `level` is its model's
    /// default — what the chip says and what a Default turn resets from —
    /// with `defaults` in hand.
    fn settle_effort(
        sent_effort: &Mutex<Option<String>>,
        tx: &Sender<ProviderEvent>,
        session_id: &str,
        level: String,
        default: Option<String>,
    ) {
        if default.as_deref() != Some(level.as_str()) {
            *sent_effort.lock().expect("effort mutex") = Some(level.clone());
            let _ = tx.send(ProviderEvent::EffortInForce { session_id: session_id.to_owned(), effort: Some(level) });
        }
    }

    /// [`Self::settle_effort`] once the catalog arrives, without holding
    /// the resume's ack: `model/list` can be a multi-second network fetch
    /// when Codex's cache is cold (3.4 s measured 2026-10-18). Only the
    /// first page is read here (one page in every catalog seen so far); a
    /// paged catalog is finished by the next synchronous read.
    fn settle_effort_later(&self, session_id: &str, model: &str, level: String) {
        let first = child::model_list_request(0, None);
        let answer = self.running().map(|running| running.request_detached("model/list", first["params"].clone()));
        let Ok(Ok(answer)) = answer else {
            // The child is gone or unwritable: the next read reports that.
            *self.sent_effort.lock().expect("effort mutex") = Some(level);
            return;
        };
        let (done_tx, done_rx) = crossbeam_channel::bounded::<()>(0);
        *self.effort_lookup.lock().expect("lookup mutex") = Some(done_rx);
        let (sent_effort, model_defaults, tx) =
            (Arc::clone(&self.sent_effort), Arc::clone(&self.model_defaults), self.tx.clone());
        let (home, session_id, model) = (self.resolved_home(), session_id.to_owned(), model.to_owned());
        let spawned = std::thread::Builder::new().name("codex-effort".into()).spawn(move || {
            let _done = done_tx;
            match answer.recv_timeout(provider::runtime::deadlines::APP_SERVER) {
                Ok(Ok(result)) if child::next_cursor(&result).is_none() => {
                    let defaults = Self::defaults_of(&child::model_catalog(&result));
                    let default = defaults.get(&model).cloned().flatten();
                    if let Ok(mut cached) = CATALOG_DEFAULTS.lock() {
                        cached.get_or_insert_with(HashMap::new).insert(home, defaults.clone());
                    }
                    *model_defaults.lock().expect("defaults mutex") = Some(defaults);
                    Self::settle_effort(&sent_effort, &tx, &session_id, level, default);
                }
                // A paged catalog, a failed read, or no answer: the level
                // stands as not-the-default, so the chip shows it and a
                // Default turn resets through a full catalog read.
                _ => Self::settle_effort(&sent_effort, &tx, &session_id, level, None),
            }
        });
        if spawned.is_err() {
            self.effort_lookup.lock().expect("lookup mutex").take();
        }
    }

    /// Keep a catalog read for this child and for every later child in this
    /// process ([`CATALOG_DEFAULTS`]).
    fn remember_defaults(&self, defaults: HashMap<String, Option<String>>) {
        if let Ok(mut cached) = CATALOG_DEFAULTS.lock() {
            cached.get_or_insert_with(HashMap::new).insert(self.resolved_home(), defaults.clone());
        }
        *self.model_defaults.lock().expect("defaults mutex") = Some(defaults);
    }

    /// Tell the chip the level `session_id` actually runs at.
    fn announce_effort(&self, session_id: &str, effort: Option<String>) {
        let _ = self.tx.send(ProviderEvent::EffortInForce { session_id: session_id.to_owned(), effort });
    }

    fn fetch_catalog(running: &RunningChild) -> Result<Vec<child::ModelInfo>, child::RequestError> {
        let mut rows = Vec::new();
        let mut cursor: Option<String> = None;
        let mut seen = std::collections::HashSet::new();
        loop {
            let answer = running.send_frame(child::model_list_request(
                running.next_request_id(),
                cursor.as_deref(),
            ))?;
            rows.extend(child::model_catalog(&answer));
            match child::next_cursor(&answer) {
                Some(next) if seen.insert(next.clone()) => cursor = Some(next),
                _ => break,
            }
        }
        Ok(rows)
    }

    /// Rejoin a stored thread by id: a fresh child, the handshake, then
    /// `thread/resume` — the response carries the thread (with its
    /// `turns[]` history) plus the effective model, which this folds and
    /// replays before any live delta, exactly once per resume. The
    /// replayed history and the next live turn share the fold, so the new
    /// turn appends after history with no echo suppression needed: the
    /// resumed child never re-emits a completed turn's items.
    /// `metadata_only`: the host shows the transcript from its own store, so only the completed turn IDs needed for forks are kept.
    /// `workspace`: the folder the host keeps the session in; a thread whose
    /// own folder is gone moves there with its next turn.
    fn resume_session(
        &self,
        session_id: &str,
        fork: Option<provider::ForkSource>,
        mode: Option<PermissionMode>,
        metadata_only: bool,
        workspace: Option<&str>,
    ) -> Result<Ack, ProviderError> {
        if self.child.lock().expect("child mutex").is_some() {
            return Err(ProviderError::Rejected {
                reason: "this adapter already holds a session child; fork or resume instead"
                    .into(),
            });
        }
        // The branch's own server must be the fork's sole writer.
        // A resume names its session up front, so the bridge answers for
        // the stored id directly (a branch: the request id, which the host
        // aliases to the fork's on the answer).
        // Imported sessions resume in the home containing their rollout.
        let env = self.resume_env_for(session_id);
        if Self::resume_names_a_home(session_id) {
            self.prepare_home();
        }
        let extra = self.spawn_args_for(session_id);
        let running = self.spawn_handshaken(&extra, &env)?;
        let note = self.note_for(session_id);
        let answer = match &fork {
            Some(fork) => running
                .send_frame(child::thread_fork_as_resume_request(
                    running.next_request_id(),
                    &fork.source,
                    fork.through_turn.as_deref(),
                    fork.workspace.as_deref(),
                    mode,
                    Some(&note),
                ))
                .map_err(Self::unavailable)?,
            None => running
                .send_frame(child::thread_resume_request(running.next_request_id(), session_id, mode, Some(&note)))
                .map_err(Self::resume_failure)?,
        };
        let (thread_id, resumed_session, model) =
            child::resume_ids(&answer).ok_or_else(|| ProviderError::Unavailable {
                reason: "thread/resume answered without thread ids".into(),
            })?;
        let turns = child::resume_turns(&answer);
        let deltas = {
            let mut fold = self.fold.lock().expect("fold mutex");
            fold.set_model(&model);
            // Same as an open: elicitation approvals raised after a resume
            // name the thread's cwd, never an empty "Runs in".
            if let Some(cwd) = child::resume_cwd(&answer) {
                let is_dir = |folder: &str| std::path::Path::new(folder).is_dir();
                let moved = workspace.filter(|folder| !is_dir(&cwd) && is_dir(folder));
                *self.pending_turn_cwd.lock().expect("cwd mutex") = moved.map(str::to_owned);
                fold.set_workspace(moved.unwrap_or(&cwd));
            }
            let mut deltas = fold.apply(&crate::frame::Frame::Notification(
                crate::frame::Notification::ThreadStarted {
                    thread_id: thread_id.clone(),
                    session_id: resumed_session.clone(),
                },
            ));
            if metadata_only {
                fold.remember_resume_boundaries(&thread_id, &turns);
            } else {
                deltas.extend(fold.apply_resume_turns(&thread_id, &turns));
            }
            deltas
        };
        *self.session_id.lock().expect("session mutex") = Some(resumed_session.clone());
        let held = child::reported_mode(&answer).or(mode);
        *self.thread_mode.lock().expect("mode mutex") = held;
        *self.pending_turn_mode.lock().expect("mode mutex") = None;
        self.announce_mode(&resumed_session, held);
        // The session's own thread: a native subagent's is any other (2.11b).
        self.fold.lock().expect("fold mutex").set_root_thread(&thread_id);
        *self.thread_id.lock().expect("thread mutex") = Some(thread_id);
        *self.sent_effort.lock().expect("effort mutex") = None;
        *self.model.lock().expect("model mutex") = Some(model.clone());
        *self.model_defaults.lock().expect("defaults mutex") = None;
        // A resumed lane reconnects its server: re-read the limits the
        // same way an open does, best-effort.
        self.refresh_rate_limits(&running);

        *self.child.lock().expect("child mutex") = Some(Arc::new(running));
        // The level the thread runs at, which an earlier session's pick may
        // have left above or below the model's default: it stands until a
        // turn changes it, so the chip reads it and a Default turn resets
        // from it — never a Default chip over another level.
        let in_force = child::resume_effort(&answer);
        if let Some(level) = in_force {
            match Self::cached_catalog(&self.resolved_home()) {
                Some(defaults) => {
                    let default = defaults.get(&model).cloned().flatten();
                    *self.model_defaults.lock().expect("defaults mutex") = Some(defaults);
                    Self::settle_effort(&self.sent_effort, &self.tx, &resumed_session, level, default);
                }
                None => self.settle_effort_later(&resumed_session, &model, level),
            }
        }
        if !deltas.is_empty() {
            let _ = self.tx.send(provider::ProviderEvent::Deltas {
                session_id: Some(resumed_session.clone()),
                deltas,
            });
        }
        Ok(Ack::Session { session_id: resumed_session, title: None })
    }

    /// Spawn a session child with `extra` args and `env`, draining its
    /// stderr into the adapter's ring, and shake hands: `initialize`, then
    /// the `initialized` notification.
    fn spawn_handshaken(&self, extra: &[String], env: &[(String, String)]) -> Result<RunningChild, ProviderError> {
        let running = RunningChild::start(
            Some(&self.owner),
            &self.program,
            extra,
            env,
            Arc::clone(&self.fold),
            self.tx.clone(),
            self.stderr.clone(),
        )
        .map_err(|error| match error.kind() {
            std::io::ErrorKind::NotFound => ProviderError::launch_refusal(
                provider::RefusalHint::NotInstalled,
                "Codex isn't installed",
                format!("could not spawn codex: {error}"),
            ),
            _ => ProviderError::Unavailable { reason: format!("could not spawn codex: {error}") },
        })?;
        let shaken = running
            .send_frame(initialize_request(running.next_request_id(), env!("CARGO_PKG_VERSION")))
            .map_err(Self::unavailable)
            .and_then(|_| {
                running
                    .send_notification("initialized", initialized_notification()["params"].clone())
                    .map_err(|error| ProviderError::Unavailable {
                        reason: format!("the session child is unreachable: {error}"),
                    })
            });
        if let Err(error) = shaken {
            // The child died on its first breath: let its stderr land, so
            // the failure view quotes what it said.
            let _ = self.stderr.settled(provider::runtime::deadlines::STDERR);
            return Err(error);
        }
        Ok(running)
    }

    /// Whether the held child died under the session (its stdout ended on
    /// its own): the next send, or a `FollowSession`, revives it.
    fn child_lost(&self) -> bool {
        match self.child.lock().expect("child mutex").as_ref() {
            Some(running) => running.is_lost(),
            None => self.revive_owed.load(std::sync::atomic::Ordering::SeqCst),
        }
    }

    /// Bring a lost child back (docs/71 §2): a fresh `codex app-server`,
    /// the handshake, and `thread/resume` of the held thread — the path a
    /// reopen takes, minus the history replay (the view already holds the
    /// transcript, and folding it twice would echo every turn). Then the
    /// connection is restored. `Ok(false)` when nothing was lost.
    fn revive(&self, session_id: &str) -> Result<bool, ProviderError> {
        self.check_session(session_id)?;
        if !self.child_lost() {
            return Ok(false);
        }
        // The dead child goes first: its pump already settled what it
        // asked, and its retirement keeps a late end of stream quiet.
        if let Some(dead) = self.child.lock().expect("child mutex").take() {
            dead.shutdown();
        }
        self.revive_owed.store(true, std::sync::atomic::Ordering::SeqCst);
        let env = self.resume_env_for(session_id);
        if Self::resume_names_a_home(session_id) {
            self.prepare_home();
        }
        let extra = self.spawn_args_for(session_id);
        let running = self.spawn_handshaken(&extra, &env)?;
        let mode = self.fold.lock().expect("fold mutex").permission_mode();
        let note = self.note_for(session_id);
        let answer = running
            .send_frame(child::thread_resume_request(running.next_request_id(), session_id, mode, Some(&note)))
            .map_err(Self::resume_failure)?;
        let (thread_id, _, _) = child::resume_ids(&answer).ok_or_else(|| ProviderError::Unavailable {
            reason: "thread/resume answered without thread ids".into(),
        })?;
        // The session's own thread: a native subagent's is any other (2.11b).
        self.fold.lock().expect("fold mutex").set_root_thread(&thread_id);
        *self.thread_id.lock().expect("thread mutex") = Some(thread_id);
        // A new child knows no catalog yet: a Default reset reads it again.
        *self.model_defaults.lock().expect("defaults mutex") = None;
        self.refresh_rate_limits(&running);
        *self.child.lock().expect("child mutex") = Some(Arc::new(running));
        self.revive_owed.store(false, std::sync::atomic::Ordering::SeqCst);
        let _ = self.tx.send(ProviderEvent::ConnectionRestored);
        Ok(true)
    }

    /// Announce the mode `session_id` runs under, when it moved: what the
    /// server's answer reports, else what the open asked for. Neither
    /// known announces nothing — the chip is never told a guess.
    fn announce_mode(&self, session_id: &str, mode: Option<PermissionMode>) {
        let Some(mode) = mode else { return };
        if self.fold.lock().expect("fold mutex").note_permission_mode(mode) {
            let _ = self.tx.send(ProviderEvent::ApprovalModeChanged {
                session_id: session_id.to_owned(),
                mode,
            });
        }
    }

    /// Put the pending mode pick on the thread now
    /// (`thread/settings/update`), for a turn Codex starts by itself. The
    /// pick stays pending, so the next `turn/start` still carries it;
    /// nothing pending sends nothing.
    fn remode_thread(&self, thread_id: &str) -> Result<(), ProviderError> {
        let Some(mode) = *self.pending_turn_mode.lock().expect("mode mutex") else { return Ok(()) };
        let roots = self.git_roots.lock().expect("git roots mutex").clone();
        let running = self.running()?;
        let mut frame = child::thread_settings_update_request(running.next_request_id(), thread_id, mode);
        worktree_git::with_writable_roots(&mut frame, &roots);
        running.send_frame(frame).map_err(Self::unavailable)?;
        *self.thread_mode.lock().expect("mode mutex") = Some(mode);
        Ok(())
    }

    fn thread_and_model(&self) -> Result<(String, String), ProviderError> {
        let thread = self.thread_id.lock().expect("thread mutex").clone();
        let model = self.model.lock().expect("model mutex").clone();
        match (thread, model) {
            (Some(thread), Some(model)) => Ok((thread, model)),
            _ => Err(ProviderError::Unavailable { reason: "no session child is running".into() }),
        }
    }

    /// A message's parts as Codex takes them: one text, then its images as
    /// data URLs.
    fn split_parts(parts: &[SubmissionPart]) -> (String, Vec<String>) {
        let (mut text, mut images) = (String::new(), Vec::new());
        for part in parts {
            match part {
                SubmissionPart::Text(chunk) => SubmissionPart::join(&mut text, chunk),
                SubmissionPart::Image { base64_data, media_type, .. } => {
                    images.push(format!("data:{media_type};base64,{base64_data}"));
                }
            }
        }
        (text, images)
    }

    /// Answer the questions a turn asked (`request_user_input_async`): the
    /// answer is the person's next message, steered into that turn (probed
    /// live 3 Dec 2026, codex-cli 0.172.0) or, when it ended on them, sent
    /// as the next one.
    fn answer_ask(&self, session_id: &str, question: &str, answers: &[(String, String)]) -> Result<Ack, ProviderError> {
        self.check_session(session_id)?;
        let (thread_id, _) = self.thread_and_model()?;
        let message = self.fold.lock().expect("fold mutex").answer_message(question, answers);
        let Some((turn, words)) = message else {
            return Err(ProviderError::Rejected { reason: format!("no question is waiting on {question}") });
        };
        // Recorded before it leaves: the echo may beat this thread.
        let deltas = self.fold.lock().expect("fold mutex").answered_asks(answers, &words);
        let Some(turn) = turn else {
            let _ = self.tx.send(ProviderEvent::Deltas { session_id: Some(session_id.to_owned()), deltas });
            return self.submit_text(session_id, &words, &[], None, None);
        };
        let running = self.running()?;
        let frame = turn_steer_request(running.next_request_id(), &thread_id, &turn, &words);
        running.send_frame(frame).map_err(Self::unavailable)?;
        let _ = self.tx.send(ProviderEvent::Deltas { session_id: Some(session_id.to_owned()), deltas });
        Ok(Ack::Accepted)
    }

    fn submit_text(
        &self,
        session_id: &str,
        text: &str,
        images: &[String],
        effort: Option<&str>,
        display_text: Option<&str>,
    ) -> Result<Ack, ProviderError> {
        self.check_session(session_id)?;
        // The child died under the session: this turn resumes the thread
        // on a fresh one rather than failing against a dead pipe.
        self.revive(session_id)?;
        let (thread_id, model) = self.thread_and_model()?;
        // A turn sent before a resume's effort lookup landed reads the
        // level it settles, never a half-known one.
        self.await_effort_lookup();
        let sticky = self.sent_effort.lock().expect("effort mutex").clone();
        let picked = effort.filter(|level| !level.is_empty());
        // A reset, or a pick the thread may already hold at its model's
        // default, reads the catalog — once per child.
        let model_default = if (picked.is_none() && sticky.is_some()) || (picked.is_some() && sticky.is_none()) {
            self.model_default(&model)?
        } else {
            None
        };
        let wire_effort = child::turn_effort(picked, sticky.as_deref(), model_default.as_deref());
        let mode = self.pending_turn_mode.lock().expect("mode mutex").take();
        // The bubble's words are recorded before the request leaves: the server may echo the user message before this thread
        // reads its answer, and the echo folds with what is recorded then.
        // Keyed by the full text here; by the turn once the answer names it.
        if let Some(display) = display_text {
            self.fold.lock().expect("fold mutex").record_display_text(None, text, display);
        }
        let roots = self.git_roots.lock().expect("git roots mutex").clone();
        let cwd = self.pending_turn_cwd.lock().expect("cwd mutex").clone();
        let turn = self.running().and_then(|running| {
            let mut frame = turn_start_request(
                running.next_request_id(),
                &thread_id,
                &model,
                text,
                wire_effort.as_deref(),
                mode,
            );
            if let Some(cwd) = &cwd {
                frame["params"]["cwd"] = serde_json::json!(cwd);
            }
            worktree_git::with_writable_roots(&mut frame, &roots);
            child::with_images(&mut frame, images);
            running.send_frame(frame).map_err(Self::unavailable)
        });
        // The override never reached a started turn — the write failed,
        // the server answered with an error, or its answer named no turn:
        // the next one carries it instead, unless a newer pick replaced it.
        let keep_mode = || {
            let mut pending = self.pending_turn_mode.lock().expect("mode mutex");
            if pending.is_none() {
                *pending = mode;
            }
        };
        let turn = match turn {
            Ok(turn) => turn,
            Err(error) => {
                keep_mode();
                return Err(error);
            }
        };
        let Some(turn_id) = turn_id_from(&turn) else {
            keep_mode();
            return Err(ProviderError::Unavailable { reason: "turn/start answered without a turn id".into() });
        };
        // The thread keeps the folder it was moved to.
        *self.pending_turn_cwd.lock().expect("cwd mutex") = None;
        // The mode override this turn carried is the thread's now.
        if mode.is_some() {
            *self.thread_mode.lock().expect("mode mutex") = mode;
        }
        // The level now standing: a pick that was sent stands; a pick the
        // thread already held changes nothing; a reset that landed clears
        // it; a reset with no known default leaves it for the next turn.
        if wire_effort.is_some() {
            *self.sent_effort.lock().expect("effort mutex") = picked.map(str::to_owned);
        } else if let (None, Some(level)) = (picked, sticky) {
            // Default with no level to reset to: the earlier level still
            // runs, so the chip says so rather than Default.
            self.announce_effort(session_id, Some(level));
        }
        // The ack carries the submission handle; the turn's true identity is
        // the server-minted id, never derived locally. The full text goes
        // to the model; the bubble shows the display text when one rode
        // the submit, now also keyed by the turn this submit created.
        if let Some(display) = display_text {
            self.fold.lock().expect("fold mutex").record_display_text(Some(&turn_id), text, display);
        }
        Ok(Ack::TurnAccepted { turn_id, queued: false })
    }

    /// Parse a [`Command::DecideApproval`] choice against the lane the
    /// approval arrived on. Plain tokens decide the four shared outcomes;
    /// the two amendment variants travel as JSON decision objects (the same
    /// shape the wire carries); a permissions approval takes only its JSON
    /// `{permissions, scope, strictAutoReview}` answer. Anything else is
    /// refused, never misdelivered — notably `approved`, the silent refusal.
    fn decide(kind: ApprovalKind, choice: &str) -> Result<ApprovalAnswer, ProviderError> {
        match kind {
            ApprovalKind::Command => Self::decide_command(choice).map(ApprovalAnswer::Command),
            ApprovalKind::FileChange => {
                Self::decide_file_change(choice).map(ApprovalAnswer::FileChange)
            }
            ApprovalKind::Permissions => {
                Self::decide_permissions(choice).map(ApprovalAnswer::Permissions)
            }
            ApprovalKind::McpElicitation => {
                Self::decide_elicitation(choice).map(ApprovalAnswer::McpElicitation)
            }
            ApprovalKind::Unknown => Err(ProviderError::Rejected {
                reason: "this approval arrived on an unknown requestApproval lane; \
                         not answered blind"
                    .into(),
            }),
        }
    }

    /// MCP tool-call elicitations take exactly the three wire actions —
    /// `accept`, `decline` and `cancel`. There is no session-scoped
    /// answer on this lane: `McpServerElicitationRequestResponse.json`
    /// admits `{action, content?}` and nothing else, so
    /// `accept-for-session` (either spelling) is refused rather than
    /// answered as a silent one-shot — a press that promises persistence
    /// must never travel as a choice the schema cannot carry.
    fn decide_elicitation(choice: &str) -> Result<child::McpElicitationAction, ProviderError> {
        use child::McpElicitationAction as A;
        match choice {
            "accept" => Ok(A::Accept),
            "decline" => Ok(A::Decline),
            "cancel" => Ok(A::Cancel),
            _ => Err(ProviderError::Rejected {
                reason: format!(
                    "unknown MCP tool approval choice {choice:?}: offer accept, decline, \
                     or cancel — this approval answers once, the schema carries no session scope"
                ),
            }),
        }
    }

    fn decide_command(choice: &str) -> Result<CommandApprovalDecision, ProviderError> {
        match choice {
            "accept" => Ok(CommandApprovalDecision::Accept),
            "accept-for-session" => Ok(CommandApprovalDecision::AcceptForSession),
            "decline" => Ok(CommandApprovalDecision::Decline),
            "cancel" => Ok(CommandApprovalDecision::Cancel),
            _ => Self::decide_command_json(choice),
        }
    }

    /// The two amendment variants as JSON decision objects, exactly the
    /// shape `CommandExecutionRequestApprovalResponse.json` admits (a JSON
    /// string token recurses back through the plain tokens above).
    fn decide_command_json(choice: &str) -> Result<CommandApprovalDecision, ProviderError> {
        let value: serde_json::Value =
            serde_json::from_str(choice).map_err(|_| Self::bad_command_choice(choice))?;
        match &value {
            serde_json::Value::String(token) => Self::decide_command(token),
            serde_json::Value::Object(_) => {
                if let Some(amendment) = value
                    .get("acceptWithExecpolicyAmendment")
                    .and_then(|inner| inner.get("execpolicy_amendment"))
                {
                    let rules = amendment
                        .as_array()
                        .ok_or_else(|| Self::bad_command_choice(choice))?
                        .iter()
                        .map(|rule| {
                            rule.as_str().map(str::to_owned).ok_or_else(|| {
                                Self::bad_command_choice(choice)
                            })
                        })
                        .collect::<Result<Vec<_>, _>>()?;
                    return Ok(CommandApprovalDecision::AcceptWithExecpolicyAmendment {
                        execpolicy_amendment: rules,
                    });
                }
                if let Some(amendment) = value
                    .get("applyNetworkPolicyAmendment")
                    .and_then(|inner| inner.get("network_policy_amendment"))
                {
                    let host = amendment
                        .get("host")
                        .and_then(serde_json::Value::as_str)
                        .ok_or_else(|| Self::bad_command_choice(choice))?
                        .to_owned();
                    let action = amendment
                        .get("action")
                        .and_then(serde_json::Value::as_str)
                        .and_then(NetworkPolicyAction::parse)
                        .ok_or_else(|| Self::bad_command_choice(choice))?;
                    return Ok(CommandApprovalDecision::ApplyNetworkPolicyAmendment {
                        host,
                        action,
                    });
                }
                Err(Self::bad_command_choice(choice))
            }
            _ => Err(Self::bad_command_choice(choice)),
        }
    }

    fn bad_command_choice(choice: &str) -> ProviderError {
        ProviderError::Rejected {
            reason: format!(
                "unknown command approval choice {choice:?}: offer accept, accept-for-session, \
                 decline, cancel, or a JSON acceptWithExecpolicyAmendment / \
                 applyNetworkPolicyAmendment decision"
            ),
        }
    }

    /// File-change approvals take exactly the four tokens — an amendment
    /// object here is refused outright, so the pairing the types forbid at
    /// compile time is also refused at the string boundary.
    fn decide_file_change(choice: &str) -> Result<FileChangeApprovalDecision, ProviderError> {
        let token = choice
            .strip_prefix('"')
            .and_then(|rest| rest.strip_suffix('"'))
            .unwrap_or(choice);
        match token {
            "accept" => Ok(FileChangeApprovalDecision::Accept),
            "accept-for-session" => Ok(FileChangeApprovalDecision::AcceptForSession),
            "decline" => Ok(FileChangeApprovalDecision::Decline),
            "cancel" => Ok(FileChangeApprovalDecision::Cancel),
            _ => Err(ProviderError::Rejected {
                reason: format!(
                    "unknown file-change approval choice {choice:?}: offer accept, \
                     accept-for-session, decline, or cancel — amendments only pair \
                     with command execution approvals"
                ),
            }),
        }
    }

    /// Permissions approvals take only their JSON answer shape — there is
    /// no `decision` token for this lane, so plain tokens are refused.
    fn decide_permissions(choice: &str) -> Result<PermissionsApprovalAnswer, ProviderError> {
        let bad = || ProviderError::Rejected {
            reason: format!(
                "a permissions approval takes its JSON answer shape \
                 {{\"permissions\": {{...}}, \"scope\": \"turn\"|\"session\", \
                 \"strictAutoReview\": bool|null}}, not {choice:?}"
            ),
        };
        let value: serde_json::Value = serde_json::from_str(choice).map_err(|_| bad())?;
        let object = value.as_object().ok_or_else(bad)?;
        let permissions = object.get("permissions").cloned().ok_or_else(bad)?;
        let scope = match object.get("scope") {
            None | Some(serde_json::Value::Null) => PermissionGrantScope::Turn,
            Some(serde_json::Value::String(token)) => {
                PermissionGrantScope::parse(token).ok_or_else(bad)?
            }
            Some(_) => return Err(bad()),
        };
        let strict_auto_review = match object.get("strictAutoReview") {
            None | Some(serde_json::Value::Null) => None,
            Some(serde_json::Value::Bool(strict)) => Some(*strict),
            Some(_) => return Err(bad()),
        };
        Ok(PermissionsApprovalAnswer { permissions, scope, strict_auto_review })
    }
}

impl ProviderAdapter for CodexAdapter {
    fn id(&self) -> ProviderId {
        ProviderId::Codex
    }

    fn connect(&mut self, _client: &ConnectInfo) -> Result<Handshake, ProviderError> {
        if *self.connected.lock().expect("connected mutex") {
            return Err(ProviderError::Rejected { reason: "already connected".into() });
        }
        let version = provider::version::checked(&self.program, "codex", "Codex", "codex-cli", CODEX_VERSION_FLOOR)?;
        *self.connected.lock().expect("connected mutex") = true;
        *self.version.lock().expect("version mutex") = Some(version.clone());
        Ok(Handshake { provider: ProviderId::Codex, agent_name: "codex".into(), agent_version: version })
    }

    fn capabilities(&self) -> CapabilitySet {
        capabilities()
    }

    fn dispatch(&self, command: Command) -> Result<Ack, ProviderError> {
        match command {
            Command::OpenSession { request_id, workspace, model, mode, env, .. } => {
                *self.session_env.lock().expect("session env mutex") = env;
                self.set_workspace(workspace.as_deref());
                self.open_session(&request_id, workspace.as_deref(), model.as_deref(), mode)
            }
            Command::ResumeSession { session_id, fork, mode, env, metadata_only, workspace, .. } => {
                *self.session_env.lock().expect("session env mutex") = env;
                self.set_workspace(workspace.as_deref());
                self.resume_session(&session_id, fork, mode, metadata_only, workspace.as_deref())
            }
            // A fork copies the source through `lastTurnId`. Return the
            // source's checked fork parameters to the host. The branch's
            // own app-server creates and owns the new thread. The branch's
            // adapter forks on the `ResumeSession` the host sends for that
            // id ([`Self::resume_session`]), answering the fork's real id.
            Command::ForkSession { request_id, session_id, through_turn, workspace, .. } => {
                self.check_session(&session_id)?;
                let (thread_id, _) = self.thread_and_model()?;
                if let Some(turn) = &through_turn {
                    if !self.fold.lock().expect("fold mutex").has_boundary(&thread_id, turn) {
                        return Err(ProviderError::Rejected { reason: "the fork boundary is not a completed turn of this thread".into() });
                    }
                }
                let source = provider::ForkSource { source: thread_id, through_turn, workspace };
                Ok(Ack::PreparedFork { session_id: request_id, source })
            }
            Command::ListSessions { .. } => Err(ProviderError::Rejected {
                reason: "thread/list was never captured against a live server; not parsed blind"
                    .into(),
            }),
            Command::ReadSession { .. } => Err(ProviderError::Rejected {
                reason: "thread/read was never captured against a live server; not parsed blind".into(),
            }),
            // Compact now: `thread/compact/start`. Its turn holds one `contextCompaction` row; the app
            // knows the turn by that row (no title, byline, count or
            // unread). A running turn is refused: compact when it settles.
            Command::CompactSession { session_id, .. } => {
                self.check_session(&session_id)?;
                let (thread_id, _) = self.thread_and_model()?;
                if self.fold.lock().expect("fold mutex").turn_running() {
                    return Err(ProviderError::Rejected { reason: "a turn is running; compact when it finishes".into() });
                }
                let running = self.running()?;
                let frame = thread_compact_request(running.next_request_id(), &thread_id);
                running.send_frame(frame).map_err(Self::unavailable)?;
                Ok(Ack::Accepted)
            }
            // The thread's goal: set, paused or cleared; the
            // server streams `thread/goal/updated` as it works, read in the
            // fold as `ProviderEvent::GoalStatus` (docs/87 18.10).
            Command::SetGoal { session_id, objective, paused, .. } => {
                self.check_session(&session_id)?;
                let (thread_id, _) = self.thread_and_model()?;
                // An active goal makes Codex start a turn by itself, under
                // the thread's held settings — no `turn/start` carries the
                // pick still waiting (docs/90 2.11, a lane opened
                // under the draft's Ask ran its first turn in Ask with the
                // chip on Auto). So a pending pick is put on the thread
                // first, and stays pending for the `turn/start` that
                // follows. A refused update refuses the goal: its turn
                // would run in a mode the chip does not show.
                if objective.is_some() && !paused && !self.fold.lock().expect("fold mutex").turn_running() {
                    self.remode_thread(&thread_id)?;
                }
                let running = self.running()?;
                let id = running.next_request_id();
                running.send_frame(match &objective {
                    Some(objective) => thread_goal_set_request(id, &thread_id, objective, paused),
                    None => thread_goal_clear_request(id, &thread_id),
                }).map_err(Self::unavailable)?;
                Ok(Ack::Accepted)
            }
            Command::SelectModel { session_id, model, .. } => {
                self.check_session(&session_id)?;
                // Admission only: the running turn keeps its model; the next
                // turn/start carries the new one.
                *self.model.lock().expect("model mutex") = Some(model.clone());
                self.fold.lock().expect("fold mutex").set_model(&model);
                Ok(Ack::Accepted)
            }
            Command::SelectApprovalMode { session_id, mode, .. } => {
                self.check_session(&session_id)?;
                // Admission only, like a model pick: the running turn keeps
                // its policy; the next `turn/start` carries the override,
                // and the server's `thread/settings/updated` then restates
                // what it took. A pick of the mode the thread already runs
                // under queues nothing (docs/88 C.6), and drops an earlier
                // pick still waiting.
                let held = *self.thread_mode.lock().expect("mode mutex");
                let moves = held != Some(mode);
                *self.pending_turn_mode.lock().expect("mode mutex") = moves.then_some(mode);
                self.announce_mode(&session_id, Some(mode));
                Ok(if moves { Ack::FromNextTurn } else { Ack::Accepted })
            }
            Command::SetPlanMode { .. } => Err(ProviderError::unsupported(
                "set-plan-mode",
                "no request field carries the app-server's plan collaboration mode in the vendored schema",
            )),
            Command::RunShell { .. } => Err(ProviderError::Rejected {
                reason: "no out-of-turn shell surface was captured; the shell runs inside turns"
                    .into(),
            }),
            Command::SubmitInput { session_id, parts, effort, display_text, .. } => {
                let (text, images) = Self::split_parts(&parts);
                self.submit_text(&session_id, &text, &images, effort.as_deref(), display_text.as_deref())
            }
            Command::SteerInput { session_id, expected_turn, parts, .. } => {
                self.check_session(&session_id)?;
                let (text, images) = Self::split_parts(&parts);
                let (thread_id, _) = self.thread_and_model()?;
                let running = self.running()?;
                let mut frame = turn_steer_request(running.next_request_id(), &thread_id, &expected_turn, &text);
                child::with_images(&mut frame, &images);
                running.send_frame(frame).map_err(Self::unavailable)?;
                Ok(Ack::Accepted)
            }
            Command::InterruptTurn { session_id, turn, .. } => {
                self.check_session(&session_id)?;
                let (thread_id, _) = self.thread_and_model()?;
                let running = self.running()?;
                let turn_id = match turn {
                    Some(id) => Some(id),
                    None => running.starting_turn(&thread_id).map_err(Self::unavailable)?.or_else(|| {
                        let fold = self.fold.lock().ok()?;
                        if fold.turn_running() { fold.current_turn().map(str::to_owned) } else { None }
                    }),
                };
                let Some(turn_id) = turn_id else {
                    return Err(ProviderError::Rejected {
                        reason: "no running turn was ever observed; nothing to stop".into(),
                    });
                };
                running.send_frame(turn_interrupt_request(
                    running.next_request_id(),
                    &thread_id,
                    &turn_id,
                )).map_err(Self::unavailable)?;
                Ok(Ack::Accepted)
            }
            Command::ReclaimQueued { .. } => Err(ProviderError::Rejected {
                reason: "no queued-turn lane was captured on this protocol".into(),
            }),
            Command::ListModels { session } => {
                let active = session
                    .as_deref()
                    .and_then(|session| {
                        (Some(session) == self.session_id.lock().expect("session mutex").as_deref())
                            .then(|| self.model.lock().expect("model mutex").clone())
                            .flatten()
                    })
                    .unwrap_or_default();
                let rows = Self::fetch_catalog(self.running()?.as_ref())
                    .map_err(Self::unavailable)?;
                self.remember_defaults(Self::defaults_of(&rows));
                // Human labels ride `label`; the wire id stays in `id`.
                // A row without a `displayName` falls back to its id rather
                // than vanishing: an empty menu is a failure, not a state.
                // Hidden rows list only when active — the session's own
                // model stays nameable even when the catalog hides it.
                Ok(Ack::ModelCatalog {
                    models: rows
                        .into_iter()
                        .filter(|row| !row.hidden || row.id == active)
                        .map(|row| ModelSummary {
                            default_effort: None,
                            effort_notes: Vec::new(),
                            unavailable_modes: Vec::new(),
                            active: row.id == active,
                            label: row.label,
                            id: row.id,
                            efforts: row
                                .efforts
                                .into_iter()
                                .map(|level| level.id)
                                .collect(),
                            hidden: row.hidden,
                            is_default: row.is_default,
                            description: row.description,
                        })
                        .collect(),
                    provider: "openai".into(),
                })
            }
            Command::DecideApproval { session_id, approval, choice, .. } => {
                self.check_session(&session_id)?;
                // The lane the request arrived on decides which answer
                // shape is legal; the kind-tagged answer then routes to
                // the per-kind writer, which refuses a mismatched pairing.
                let running = self.running()?;
                let kind = running.approval_kind(&approval);
                let Some(kind) = kind else {
                    return Err(ProviderError::unknown_approval(&approval, "it may have resolved"));
                };
                let answer = Self::decide(kind, &choice)?;
                // Remembered before the answer goes out, so the completing
                // item — which can race the bookkeeping — settles the card
                // from what the person chose (a decline reads Denied, never
                // "Not run"), not from the error text the wire reports back.
                // Taken back if the answer never reached the child.
                self.fold.lock().expect("fold mutex").record_decision(&approval, &choice);
                // An answer that never reached the agent says so (N-03):
                // the card keeps its buttons (the decision is forgotten
                // below and the request kept), and the banner says why.
                let answered = running.answer_approval(&approval, &answer).map_err(|error| {
                    ProviderError::Refused(provider::Refusal {
                        hint: provider::RefusalHint::None,
                        title: "The agent did not receive your answer".into(),
                        reason: format!("Its process stopped reading ({error}). Open the session again to answer"),
                        severity: provider::Severity::Banner,
                        session_scoped: true,
                    })
                });
                if !matches!(answered, Ok(true)) {
                    self.fold.lock().expect("fold mutex").forget_decision(&approval);
                }
                if !answered? {
                    return Err(ProviderError::unknown_approval(&approval, "it may have resolved"));
                }
                // The answer is written: the card leaves its buttons now, not when the item ends.
                let deltas = self.fold.lock().expect("fold mutex").decided(&approval, &choice);
                if !deltas.is_empty() {
                    let _ = self.tx.send(ProviderEvent::Deltas { session_id: Some(session_id), deltas });
                }
                Ok(Ack::Accepted)
            }
            Command::ListPending { session_id } => {
                self.check_session(&session_id)?;
                let running = self.running()?;
                let (approvals, questions) = (running.pending_approvals(), running.pending_questions());
                let asked = self.fold.lock().expect("fold mutex").pending_asks();
                Ok(Ack::PendingWork {
                    approvals: approvals
                        .into_iter()
                        .map(|view| PendingApproval {
                            id: view.item_id,
                            session_id: view.thread_id,
                            headline: view.headline,
                            stage_token: None,
                        })
                        .collect(),
                    questions: questions
                        .into_iter()
                        .map(|view| PendingQuestion {
                            id: view.question_id,
                            session_id: view.thread_id,
                            headline: view.headline,
                        })
                        .chain(asked.into_iter().map(|(id, headline)| PendingQuestion { id, session_id: session_id.clone(), headline }))
                        .collect(),
                })
            }
            Command::AnswerQuestion { session_id, question, answers, .. } => {
                let answers: Vec<(String, String)> = answers
                    .into_iter()
                    .map(|answer| {
                        let card = if answer.question_id.is_empty() { question.clone() } else { answer.question_id };
                        let words = answer.free_text.or(answer.selected_label).or_else(|| answer.selected_labels.map(|labels| labels.join(", "))).unwrap_or_default();
                        (card, words)
                    })
                    .collect();
                self.answer_ask(&session_id, &question, &answers)
            }
            Command::DismissQuestion { session_id, question, .. } => self.answer_ask(&session_id, &question, &[]),
            Command::ClarifyQuestion { session_id, question, text, .. } => {
                let answers = [(question.clone(), text)];
                self.answer_ask(&session_id, &question, &answers)
            }
            Command::PageTranscript { .. } => Err(ProviderError::Rejected {
                reason: "thread/read was never captured; follow the live session instead".into(),
            }),
            // "Retry now" on a lost child: revive it here, without a turn.
            Command::FollowSession { session_id, .. } => {
                if !self.revive(&session_id)? {
                    self.require_child()?;
                }
                Ok(Ack::Accepted)
            }
            Command::ReadStoredOutput { .. } => Err(ProviderError::unsupported(
                "read-stored-output",
                "the protocol exposes no stored-output reference; follow the live session instead",
            )),
            // The reading the fold holds, the same peek `read_usage` makes.
            Command::ReadUsage => Ok(Ack::Usage { report: self.read_usage() }),
            Command::ReadAccount => {
                let label =
                    self.fold.lock().expect("fold mutex").account().label().clone();
                // `codex --version` succeeds whether or not the CLI is
                // authenticated, so `connect()` proves nothing about auth.
                // The only auth evidence this adapter ever observes is a
                // rate-limits push from the live child: the server only emits
                // one while serving an authenticated account. So `signed_in`
                // is true exactly when a push has been seen; `false` means
                // "no login observed", never "definitely logged out".
                Ok(Ack::Account {
                    signed_in: label.is_some(),
                    lane: if label.is_some() { provider::AccountLane::AccountLogin } else { provider::AccountLane::LoggedOut },
                    label,
                })
            }
            Command::BeginLogin { .. } => Err(ProviderError::unsupported(
                "begin-login",
                "Codex authenticates outside the session",
            )),
            Command::CancelLogin => Err(ProviderError::unsupported(
                "cancel-login",
                "Codex authenticates outside the session",
            )),
            Command::LogOut => Err(ProviderError::unsupported(
                "log-out",
                "Codex authenticates outside the session",
            )),
        }
    }

    fn events(&self) -> Receiver<ProviderEvent> {
        self.rx.clone()
    }

    /// The fold's latest rate-limits reading, if any. A peek only — no
    /// wire call — and `None` while the pump holds the fold, so a menu
    /// refresh never blocks on a streaming turn.
    fn read_usage(&self) -> Option<provider::UsageReport> {
        self.fold.try_lock().ok()?.account().usage_report()
    }

    fn stderr_tail(&self) -> Vec<String> {
        self.stderr.lines()
    }

    fn shutdown(&self) {
        self.owner.shutdown();
        // Poison-tolerant: the child is hung up even when a panic left the
        // lock poisoned.
        let mut child = self.child.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(running) = child.as_mut() {
            running.shutdown();
        }
        *child = None;
    }
}

impl Drop for CodexAdapter {
    fn drop(&mut self) {
        self.shutdown();
    }
}


#[cfg(test)]
mod tests;
