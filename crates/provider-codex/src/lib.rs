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
/// session holds the catalog (owner 2026-11-28: an agent shelled out to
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
    /// docs/90 F-321: the folder the next `turn/start` moves the thread to:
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
    /// docs/90 5.15 (F-133): the extra sandbox roots a session in a linked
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

/// The token budget Codex keeps of each tool's output in the thread
/// (docs/85 10.6): about the size of Claude's 12,000-character Bash cap.
pub const TOOL_OUTPUT_TOKEN_LIMIT: u32 = 3000;

/// `-c tool_output_token_limit=3000` (accepted by `app-server`, probed
/// live 25 Nov 2026, docs/85-evidence/10.6). On the argv (rule 26).
pub fn tool_output_limit() -> [String; 2] {
    ["-c".to_owned(), format!("tool_output_token_limit={TOOL_OUTPUT_TOKEN_LIMIT}")]
}

/// `-c project_doc_fallback_filenames=["CLAUDE.md"]`: Codex reads a repo's
/// CLAUDE.md when it has no AGENTS.md (docs/85 10.2). Never creates a file.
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

    /// Baaz's appended note as this build composes it (docs/85 10.5): the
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
            env
        } else {
            let mut env = self.child_env();
            env.extend(self.bridge_env(session_id));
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
        // there (probed live 25 Nov 2026, docs/85-evidence/10.2). On the
        // argv, never in the home's config.toml (rule 26; a copy since docs/90 1.0).
        args.extend(claude_md_fallback());
        args.extend(tool_output_limit());
        // docs/85 16.2: the skills the person switched off on the Skills
        // page, on the argv (rule 26; probed: `skills.config` turns a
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
        // Detached: the read is a network round trip to the account
        // service (2.3–6.3 s measured 2026-10-18, against 166 ms for the
        // whole `thread/resume`), and the open/resume ack used to wait for
        // it, so a reopened Codex session painted nothing for seconds. The
        // snapshot is pulled on demand (`ReadAccount`), like the live
        // `account/rateLimits/updated` pushes, so landing late is fine.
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
    /// `metadata_only`: the host shows the transcript from its own store
    /// (docs/85 11.1), so only the completed turn IDs needed for forks are kept.
    /// `workspace`: the folder the host keeps the session in; a thread whose
    /// own folder is gone moves there with its next turn (docs/90 F-321).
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
        // The bubble's words are recorded before the request leaves (docs/81
        // B PM-10): the server may echo the user message before this thread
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
            // `thread/fork {threadId, lastTurnId}` (docs/85 16.3, probed
            // live: the fork holds the turns through `lastTurnId`, the
            // source keeps all of its). The fork opens as its own session.
            // docs/90 10.5 (F-061): the fork is made by the branch's own
            // app-server, not this one (whose fork stayed its writer, so the
            // branch's lane could never resume it): the source is checked
            // and its fork parameters returned to the host. The branch's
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
            // Compact now: `thread/compact/start` (probed live, docs/85
            // 10.4). Its turn holds one `contextCompaction` row; the app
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
            // The thread's goal (docs/85 15.1): set, paused or cleared; the
            // server streams `thread/goal/updated` as it works, read in the
            // fold as `ProviderEvent::GoalStatus` (docs/87 18.10).
            Command::SetGoal { session_id, objective, paused, .. } => {
                self.check_session(&session_id)?;
                let (thread_id, _) = self.thread_and_model()?;
                // An active goal makes Codex start a turn by itself, under
                // the thread's held settings — no `turn/start` carries the
                // pick still waiting (docs/90 2.11, F-109: a lane opened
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
                let answered = running.answer_approval(&approval, &answer).map_err(|error| ProviderError::Unavailable {
                    reason: format!("the session child is unreachable: {error}"),
                });
                if !matches!(answered, Ok(true)) {
                    self.fold.lock().expect("fold mutex").forget_decision(&approval);
                }
                if !answered? {
                    return Err(ProviderError::unknown_approval(&approval, "it may have resolved"));
                }
                // The answer is written: the card leaves its buttons now
                // (docs/90 2.11, F-110), not when the item ends.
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
        // lock poisoned (docs/81 B PM-3).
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
mod tests {
    use super::*;

    /// docs/90 4.6: the servers the person added ride as one full-table
    /// `-c mcp_servers.<name>={…}` each, last; every value only as a child
    /// variable the table names (`env_vars`, `env_http_headers`), never on
    /// the argv. The stdio server's shell line hands the fixture server
    /// (no network) its value under its own name: run here exactly as Codex
    /// would run it, from the table's own command and args.
    /// F-162: an attached file and the typed words are two paragraphs.
    #[test]
    fn an_attached_files_text_never_runs_into_the_typed_words() {
        let text = |t: &str| SubmissionPart::Text(t.into());
        let (joined, _) = CodexAdapter::split_parts(&[text("--- file: a.txt ---\nlast line"), text("fix this")]);
        assert_eq!(joined, "--- file: a.txt ---\nlast line\n\nfix this");
        let image = SubmissionPart::Image { base64_data: "QUJD".into(), media_type: "image/png".into(), size: None };
        let (words, images) = CodexAdapter::split_parts(&[text("fix this"), image]);
        assert_eq!(words, "fix this");
        assert_eq!(images, ["data:image/png;base64,QUJD"]);
    }

    #[test]
    fn shell_exclusions_survive_a_missing_owner_config() {
        let root = std::env::temp_dir().join(format!("codex-retained-policy-{}", std::process::id()));
        let owner = root.join("owner");
        let adapter = CodexAdapter::new("stand-in").with_home(owner.clone());
        adapter.set_state_dir(root.join("state"));
        let config = crate::home::owner_home_dir(&owner).join("config.toml");
        std::fs::create_dir_all(config.parent().unwrap()).unwrap();
        std::fs::write(&config, "[shell_environment_policy]\nexclude = ['PAYROLL_*']\n").unwrap();
        adapter.prepare_home();
        std::fs::remove_file(config).unwrap();
        adapter.prepare_home();
        let args = adapter.spawn_args_for("retained");
        let policy = args.iter().find(|arg| arg.starts_with("shell_environment_policy.exclude=")).unwrap();
        assert!(policy.contains("PAYROLL_*"), "{policy}");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn shell_tools_exclude_mcp_credentials() {
        use provider::added_mcp::{server, AddedMcp, StoredTransport};
        let owner = std::env::temp_dir().join(format!("codex-shell-policy-{}", std::process::id()));
        let config = owner.join(".codex");
        std::fs::create_dir_all(&config).unwrap();
        std::fs::write(config.join("config.toml"), "[shell_environment_policy]\nexclude = ['OWNER_*']\n").unwrap();
        let adapter = CodexAdapter::new("codex-must-never-spawn").with_home(owner.clone());
        adapter.set_state_dir(owner.join("state"));
        adapter.prepare_home();
        adapter.set_terminal_relay(TerminalRelay { bridge: "/bridge".into(), socket: "/socket".into() });
        adapter.set_added_mcp(AddedMcp { servers: vec![
            server(3, "echo", StoredTransport::Stdio { command: "echo", args: &[] }, vec![("A".into(), "one".into()), ("B".into(), "two".into())]),
            server(5, "web", StoredTransport::Http { url: "https://example.test" }, vec![("Authorization".into(), "three".into())]),
        ] });
        let args = adapter.spawn_args_for("shell-policy");
        let policy = args.windows(2).filter(|pair| pair[0] == "-c")
            .find_map(|pair| pair[1].strip_prefix("shell_environment_policy.exclude=")).expect("shell exclude policy");
        let patterns: Vec<String> = serde_json::from_str(policy).expect("quoted glob list");
        assert!(patterns.iter().any(|p| p == "OWNER_*"));
        std::fs::remove_dir_all(owner).unwrap();
        for (name, _) in adapter.resume_env_for("shell-policy") {
            if name == provider::bridge_token::ENV || name.starts_with(provider::added_mcp::VAR_PREFIX) {
                assert!(patterns.iter().any(|p| p == &name || p.strip_suffix('*').is_some_and(|prefix| name.starts_with(prefix))), "missing {name}");
            }
        }
    }

    #[test]
    fn added_servers_ride_as_overrides_and_their_values_only_as_child_variables() {
        use provider::added_mcp::{server, AddedMcp, StoredTransport};
        let root = std::env::temp_dir().join(format!("codex-added-mcp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("root");
        let echo = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/mcp/echo_server.py");
        let dump = root.join("dump.ndjson");
        let echo_args = vec![echo.to_string_lossy().into_owned(), dump.to_string_lossy().into_owned()];
        let plain_args = vec!["-y".to_owned(), "pkg".to_owned()];
        let added = AddedMcp {
            servers: vec![
                server(0, "echo", StoredTransport::Stdio { command: "python3", args: &echo_args }, vec![("PROBE_TOKEN".into(), "codex-stdio-s3cret".into())]),
                server(1, "plain", StoredTransport::Stdio { command: "npx", args: &plain_args }, vec![]),
                server(2, "web", StoredTransport::Http { url: "https://mcp.example.test/v1" }, vec![("Authorization".into(), "Bearer codex-http-s3cret".into())]),
            ],
        };
        let adapter = CodexAdapter::new("codex-must-never-spawn");
        adapter.set_added_mcp(added);
        let script = r#"export PROBE_TOKEN="$BAAZ_MCP_0_E0"; exec "$0" "$@""#;
        for use_own in [false, true] {
            adapter.set_use_own_mcp(use_own);
            let args = adapter.spawn_args_for("s-1");
            assert!(!args.iter().any(|arg| arg.contains("s3cret")), "no value on the argv: {args:?}");
            let tables: Vec<&String> = args.iter().filter(|arg| arg.starts_with("mcp_servers.echo=") || arg.starts_with("mcp_servers.plain=") || arg.starts_with("mcp_servers.web=")).collect();
            assert_eq!(
                tables,
                [
                    &format!(
                        "mcp_servers.echo={{command=\"/bin/sh\",args=[\"-c\",{},\"python3\",{},{}],env_vars=[\"BAAZ_MCP_0_E0\"]}}",
                        crate::terminal::toml_string(script),
                        crate::terminal::toml_string(&echo_args[0]),
                        crate::terminal::toml_string(&echo_args[1])
                    ),
                    &"mcp_servers.plain={command=\"npx\",args=[\"-y\",\"pkg\"]}".to_owned(),
                    &"mcp_servers.web={url=\"https://mcp.example.test/v1\",env_http_headers={\"Authorization\"=\"BAAZ_MCP_2_H0\"}}".to_owned(),
                ],
                "use_own={use_own}"
            );
            assert_eq!(args.iter().rev().take(6).filter(|arg| arg.starts_with("mcp_servers.")).count(), 3, "the added tables come last: {args:?}");
        }
        let env = adapter.child_env();
        assert!(env.contains(&("BAAZ_MCP_0_E0".to_owned(), "codex-stdio-s3cret".to_owned())), "{env:?}");
        assert!(env.contains(&("BAAZ_MCP_2_H0".to_owned(), "Bearer codex-http-s3cret".to_owned())), "{env:?}");
        // The shell line, run as the table says, with only the child's
        // variable set: the server sees the value under its own name.
        let status = std::process::Command::new("/bin/sh")
            .args(["-c", script, "python3"])
            .args(&echo_args)
            .env("BAAZ_MCP_0_E0", "codex-stdio-s3cret")
            .stdin(std::process::Stdio::null())
            .status()
            .expect("sh runs");
        assert!(status.success());
        let seen = std::fs::read_to_string(&dump).expect("the fixture wrote its dump");
        assert!(seen.contains(r#""PROBE_TOKEN": "codex-stdio-s3cret""#), "{seen}");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// docs/90 11.8 (F-123): every child whose argv names the bridge has its
    /// session's token in its environment — an open's, a resume's, an imported
    /// resume's — and on no argv; without the relay there is none.
    #[test]
    fn the_bridge_token_reaches_the_child_by_environment_only() {
        let adapter = CodexAdapter::new("codex-must-never-spawn");
        adapter.set_state_dir(std::path::PathBuf::from("/tmp/baaz-state"));
        assert!(!adapter.resume_env_for("s-tok").iter().any(|(var, _)| var == "BAAZ_BRIDGE_TOKEN"), "no relay, no token");
        adapter.set_terminal_relay(TerminalRelay { bridge: "/b/mcp-bridge".into(), socket: "/s.sock".into() });
        let token = provider::bridge_token::token_for("s-tok");
        assert!(adapter.resume_env_for("s-tok").contains(&("BAAZ_BRIDGE_TOKEN".to_owned(), token.clone())));
        assert_eq!(adapter.bridge_env("s-tok"), Some(("BAAZ_BRIDGE_TOKEN".to_owned(), token.clone())), "what an open adds");
        let args = adapter.spawn_args_for("s-tok");
        assert!(!args.iter().any(|arg| arg.contains(&token)), "{args:?}");
        assert!(args.contains(&"mcp_servers.baaz.env_vars=[\"BAAZ_BRIDGE_TOKEN\"]".to_owned()), "{args:?}");
    }

    /// docs/85 10.2: every Codex child gets the CLAUDE.md fallback exactly
    /// once, on the argv (rule 26), bridge or not.
    #[test]
    fn every_child_reads_claude_md_when_a_repo_has_no_agents_md() {
        let adapter = CodexAdapter::new("codex-must-never-spawn");
        for use_own in [false, true] {
            adapter.set_use_own_mcp(use_own);
            let args = adapter.spawn_args_for("s-1");
            assert_eq!(args.iter().filter(|arg| *arg == r#"project_doc_fallback_filenames=["CLAUDE.md"]"#).count(), 1, "{args:?}");
        }
    }

    /// docs/88 C.3/C.4: with the person's own servers off, one key turns
    /// every plugin off — including one installed remotely that
    /// `config.toml` never names (the fixture home below) — and no
    /// per-plugin key is needed; with them on, plugins stay. Install
    /// suggestions are off either way.
    #[test]
    fn plugins_go_off_by_one_key_and_suggestions_always() {
        let dir = std::env::temp_dir().join(format!("codex-plugins-off-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let owner = dir.join("owner").join(".codex");
        // A remotely installed plugin: on disk under plugins/cache, absent
        // from config.toml.
        std::fs::create_dir_all(owner.join("plugins/cache/openai-curated-remote/remote-only/1.0/skills/x")).expect("plugin dir");
        std::fs::write(owner.join("config.toml"), "[plugins.\"pdf@openai-primary-runtime\"]\nenabled = true\n").expect("config");
        let adapter = CodexAdapter::new(NO_CLI).with_home(dir.join("owner"));
        adapter.set_state_dir(dir.join("state"));
        adapter.set_use_own_mcp(false);
        let off = adapter.spawn_args_for("s-1");
        assert_eq!(off.iter().filter(|arg| *arg == "features.plugins=false").count(), 1, "{off:?}");
        assert!(!off.iter().any(|arg| arg.starts_with("plugins.")), "no per-plugin key: {off:?}");
        assert_eq!(off.iter().filter(|arg| *arg == "features.tool_suggest=false").count(), 1, "{off:?}");
        adapter.set_use_own_mcp(true);
        let own = adapter.spawn_args_for("s-1");
        assert!(!own.iter().any(|arg| arg.contains("features.plugins")), "own servers keep plugins: {own:?}");
        assert!(!own.iter().any(|arg| arg.starts_with("mcp_servers.")), "nor disable servers: {own:?}");
        assert_eq!(own.iter().filter(|arg| *arg == "features.tool_suggest=false").count(), 1, "{own:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// docs/85 10.5: Baaz's note rides `thread/start` and every
    /// `thread/resume` as the same bytes — the stored ones, even after this
    /// build's wording changed — and a compaction sends nothing (Codex keeps
    /// developer instructions through one: probed live 25 Nov 2026).
    #[test]
    fn the_note_rides_start_and_resume_byte_identical() {
        let dir = std::env::temp_dir().join(format!("codex-note-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let adapter = CodexAdapter::new("codex-must-never-spawn");
        adapter.set_state_dir(dir.clone());
        let note = adapter.compose_note();
        let start = child::thread_start_request(1, "/w", "m", None, Some(&note));
        provider::note::store(&dir, "thread-9", &note);
        let resume = child::thread_resume_request(2, "thread-9", None, Some(&adapter.note_for("thread-9")));
        assert_eq!(start["params"]["developerInstructions"], serde_json::json!(note));
        assert_eq!(resume["params"]["developerInstructions"], start["params"]["developerInstructions"], "byte-identical on resume");
        // A later build's wording never reaches a session opened before it.
        let stored = provider::note::stored_path(&dir, "thread-9").expect("a path");
        std::fs::write(&stored, "the wording it opened with").expect("write");
        assert_eq!(adapter.note_for("thread-9"), "the wording it opened with");
        let compact = child::thread_compact_request(3, "thread-9");
        assert!(compact["params"].get("developerInstructions").is_none(), "a compaction re-sends nothing");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The program an adapter that must never spawn is built with: a path
    /// that cannot exist, so a regression that starts a child fails to
    /// spawn instead of reaching the installed CLI (the no-real-CLI
    /// ratchet, `provider/tests/no_real_cli.rs`).
    const NO_CLI: &str = "/nonexistent/baaz-test/codex";
    use crate::frame::decode_line;

    fn rate_push() -> &'static str {
        r#"{"method":"account/rateLimits/updated","params":{"rateLimits":{"limitId":"codex","limitName":null,"primary":{"usedPercent":19,"windowDurationMins":10080,"resetsAt":1790588038},"secondary":null,"credits":{"hasCredits":false,"unlimited":false,"balance":"0"},"individualLimit":null,"planType":"prolite","rateLimitReachedType":null}}}"#
    }

    #[test]
    fn read_account_is_false_until_a_push_is_seen() {
        // Fresh adapter: no push observed, so no login claimed. A hardcoded
        // `true` fails this test. No process is spawned.
        let adapter = CodexAdapter::new(NO_CLI);
        let ack = adapter.dispatch(Command::ReadAccount).expect("account reads");
        assert!(
            matches!(ack, Ack::Account { signed_in: false, label: None, .. }),
            "no push seen, no login claimed: {ack:?}"
        );
    }

    /// A scripted `codex app-server`: answers `--version`, the handshake,
    /// one catalog page, `thread/start`, and the rate-limits read, logging
    /// every client→server method it saw. Written to a temp dir so the
    /// test spawns a real child over a real pipe — scripted RPC, no
    /// network, no owner credential.
    fn scripted_server() -> (std::path::PathBuf, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "baaz-codex-fake-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|elapsed| elapsed.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let log = dir.join("methods.log");
        let script = dir.join("fake-codex");
        let body = r#"#!/usr/bin/env python3
import json, os, sys
if len(sys.argv) > 1 and sys.argv[1] == "--version":
    print("codex-cli 0.200.0")
    sys.exit(0)
log = os.environ["FAKE_CODEX_LOG"]
with open(log + ".env", "w") as out:
    out.write("|".join(os.environ.get(name, "") for name in
                       ("BAAZ_WORKTREE_PATH", "BAAZ_PROJECT_ROOT", "BAAZ_PORT", "BAAZ_PORT_COUNT")))
seen = []
def result_for(method):
    if method == "model/list":
        return {"data": [{"id": "gpt-test", "displayName": "GPT Test", "isDefault": True}],
                "nextCursor": None}
    if method == "thread/start":
        return {"thread": {"id": "thread-1", "sessionId": "sess-1"}}
    if method == "thread/resume":
        return {"thread": {"id": "thread-1", "sessionId": "sess-1", "turns": [
            {"id": "stored-turn", "status": "completed", "items": [
                {"type": "agentMessage", "id": "stored-message", "text": "already displayed"}]},
            {"id": "active-turn", "status": "inProgress", "items": []}]},
                "model": "gpt-test"}
    if method == "thread/fork":
        return {"thread": {"id": "fork-thread", "sessionId": "fork-sess", "cwd": "/w", "turns": []},
                "model": "gpt-test"}
    if method == "account/rateLimits/read":
        return {"planType": "prolite",
                "primary": {"usedPercent": 85, "windowDurationMins": 10080,
                            "resetsAt": 1790588038},
                "secondary": None}
    return {}
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    try:
        frame = json.loads(line)
    except ValueError:
        continue
    method = frame.get("method")
    if method:
        seen.append(method)
    if "id" in frame and method:
        sys.stdout.write(json.dumps({"id": frame["id"], "result": result_for(method)}) + "\n")
        sys.stdout.flush()
with open(log, "w") as handle:
    handle.write("\n".join(seen))
"#;
        std::fs::write(&script, body).expect("fake server writes");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mut perms = std::fs::metadata(&script).expect("fake metadata").permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&script, perms).expect("fake executable");
        }
        (script, log)
    }

    /// The source adapter validates the branch and returns its arguments.
    /// Its own app-server never forks (a fork made there stays its writer,
    /// and the branch's lane could never resume it) — and the branch's
    /// adapter forks on its own app-server as the first thing it does,
    /// answering the fork's real session. Scripted server only (rule 4).
    #[test]
    fn a_branch_is_forked_by_its_own_app_server() {
        let _guard = FAKE_SERVER_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let (script, source_log) = scripted_server();
        let scratch = script.parent().expect("temp dir").join("homes");
        let owner_home = scratch.join("owner-home");
        std::fs::create_dir_all(owner_home.join(".codex")).expect("temp owner home");
        let adapter = |log: &std::path::Path| {
            std::env::set_var("FAKE_CODEX_LOG", log);
            let mut adapter = CodexAdapter::new(&script.to_string_lossy()).with_home(owner_home.clone());
            adapter.set_state_dir(scratch.join("state"));
            adapter.connect(&ConnectInfo::new("baaz", "0.0.0")).expect("fake connects");
            adapter
        };
        let source = adapter(&source_log);
        source
            .dispatch(Command::OpenSession { request_id: "r-open".into(), workspace: None, model: Some("gpt-test".into()), model_provider: None, mode: None, env: Vec::new() })
            .expect("the source opens");
        let boundary = |turn: &str| Command::ForkSession {
            request_id: "other-branch".into(), session_id: "sess-1".into(),
            through_turn: Some(turn.into()), metadata_only: false, mode: None, workspace: None,
        };
        assert!(source.dispatch(boundary("turn-1")).is_err(), "an empty source accepted a foreign turn");
        source.fold.lock().unwrap().apply_resume_turns("thread-1", &[serde_json::json!({
            "id":"turn-1", "status":"completed", "items":[]
        })]);
        assert!(source.dispatch(boundary("other")).is_err(), "history accepted a missing turn");
        let ack = source
            .dispatch(Command::ForkSession {
                request_id: "branch-req".into(),
                session_id: "sess-1".into(),
                through_turn: Some("turn-1".into()),
                metadata_only: false,
                mode: None,
                workspace: Some("/wt/branch".into()),
            })
            .expect("the branch is prepared");
        // The source returns the client id. The branch server assigns the real id.
        let (id, fork) = ack.into_fork().expect("prepared branch");
        assert_eq!(id, "branch-req");
        assert_eq!(fork.as_ref().unwrap().through_turn.as_deref(), Some("turn-1"));

        let branch_log = source_log.with_file_name("branch-methods.log");
        let branch = adapter(&branch_log);
        let ack = branch
            .dispatch(Command::ResumeSession { fork, request_id: "r-2".into(), session_id: "branch-req".into(), cursor: None, metadata_only: false, mode: None, workspace: None, env: Vec::new() })
            .expect("the branch forks on its own app-server");
        assert!(matches!(&ack, Ack::Session { session_id, .. } if session_id == "fork-sess"), "the fork's real session: {ack:?}");
        // Only `thread/fork` answers the fork's session ("fork-sess").
        source.shutdown();
        branch.shutdown();

        let resumed_log = source_log.with_file_name("resumed-methods.log");
        let resumed = adapter(&resumed_log);
        let events = resumed.events();
        let ack = resumed.dispatch(Command::ResumeSession {
            fork: None, request_id: "reopen".into(), session_id: "sess-1".into(),
            cursor: None, metadata_only: true, mode: None, workspace: None, env: Vec::new(),
        }).expect("the cached transcript reopens");
        assert!(matches!(ack, Ack::Session { session_id, .. } if session_id == "sess-1"));
        assert!(!events.try_iter().any(|event| matches!(event, ProviderEvent::Deltas { deltas, .. }
            if deltas.iter().any(|delta| matches!(delta, aui_protocol::Delta::TurnFinished { turn_id, .. } if turn_id == "stored-turn")))),
            "metadata-only resume replayed the transcript");
        assert!(resumed.dispatch(boundary("stored-turn")).is_ok(), "metadata-only resume lost a valid fork boundary");
        assert!(resumed.dispatch(boundary("active-turn")).is_err(), "an in-progress turn is not a fork boundary");
        resumed.shutdown();
    }

    /// A scripted `codex app-server` for the effort tests: a catalog whose
    /// one model (`gpt-test`) defaults to `medium`, a `thread/resume` whose
    /// answer reports `FAKE_CODEX_RESUME_EFFORT` on `FAKE_CODEX_MODEL`,
    /// and `turn/start`. Every client frame is logged as it arrives.
    fn scripted_effort_server() -> (std::path::PathBuf, std::path::PathBuf) {
        let (dir, _) = seed_executable("effort", "unused", "");
        let log = dir.join("frames.log");
        let body = r#"#!/usr/bin/env python3
import json, os, sys, threading
if len(sys.argv) > 1 and sys.argv[1] == "--version":
    print("codex-cli 0.200.0")
    sys.exit(0)
log = open(os.environ["FAKE_CODEX_LOG"], "a", buffering=1)
if os.environ.get("FAKE_CODEX_ENV_LOG"):
    with open(os.environ["FAKE_CODEX_ENV_LOG"], "w") as seen:
        seen.write(json.dumps({"codexHome": os.environ.get("CODEX_HOME"), "cwd": os.getcwd(),
                               "port": os.environ.get("BAAZ_PORT")}))
out = threading.Lock()
def write(answer):
    with out:
        sys.stdout.write(json.dumps(answer) + "\n")
        sys.stdout.flush()
rate_delay = float(os.environ.get("FAKE_CODEX_RATE_DELAY") or 0)
models_delay = float(os.environ.get("FAKE_CODEX_MODELS_DELAY") or 0)
def result_for(method):
    if method == "model/list":
        return {"data": [{"id": "gpt-test", "displayName": "GPT Test", "isDefault": True,
                          "defaultReasoningEffort": "medium"}], "nextCursor": None}
    if method == "thread/resume":
        return {"thread": {"id": "thread-1", "sessionId": "sess-1", "turns": [],
                           "cwd": os.environ.get("FAKE_CODEX_RESUME_CWD") or ""},
                "model": os.environ["FAKE_CODEX_MODEL"],
                "reasoningEffort": os.environ["FAKE_CODEX_RESUME_EFFORT"]}
    if method == "turn/start":
        return {"turn": {"id": "turn-%d" % frame["id"]}}
    if method == "thread/start":
        params = frame.get("params") or {}
        return {"thread": {"id": "thread-1", "sessionId": "sess-1"},
                "approvalPolicy": params.get("approvalPolicy"), "sandbox": params.get("sandbox")}
    return {}
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    try:
        frame = json.loads(line)
    except ValueError:
        continue
    log.write(line + "\n")
    method = frame.get("method")
    if "id" in frame and method:
        answer = {"id": frame["id"], "result": result_for(method)}
        if method == "thread/resume" and os.environ.get("FAKE_CODEX_RESUME_ERROR"):
            answer = {"id": frame["id"], "error": {"code": -32600, "message": os.environ["FAKE_CODEX_RESUME_ERROR"]}}
        # The account read is a network round trip in the real server; a
        # delay here answers it late without holding up later requests.
        delay = rate_delay if method == "account/rateLimits/read" else (
            models_delay if method == "model/list" else 0)
        if delay:
            # A daemon: the fake exits with its stdin, never on a pending answer.
            timer = threading.Timer(delay, write, args=(answer,))
            timer.daemon = True
            timer.start()
        else:
            write(answer)
        # FAKE_CODEX_ASK_ON_TURN: the turn asks to run a command and never
        # ends it (a code-mode run waiting on a sibling), docs/90 2.11.
        if method == "turn/start" and os.environ.get("FAKE_CODEX_ASK_ON_TURN"):
            turn = answer["result"]["turn"]["id"]
            write({"method": "turn/started", "params": {"threadId": "thread-1",
                   "turn": {"id": turn, "status": "inProgress", "items": []}}})
            write({"id": 900, "method": "item/commandExecution/requestApproval",
                   "params": {"threadId": "thread-1", "turnId": turn, "itemId": "exec-1",
                              "command": "cat notes.md", "cwd": "/w",
                              "availableDecisions": ["accept", "cancel"]}})
            if os.environ.get("FAKE_CODEX_ASK_ON_TURN") == "withdraw":
                write({"method": "serverRequest/resolved", "params": {"threadId": "thread-1", "requestId": 900}})
        # FAKE_CODEX_CUT_OFF: the turn says a few words and is stopped.
        if method == "turn/start" and os.environ.get("FAKE_CODEX_CUT_OFF"):
            turn = answer["result"]["turn"]["id"]
            write({"method": "turn/started", "params": {"threadId": "thread-1",
                   "turn": {"id": turn, "status": "inProgress", "items": []}}})
            for words in ("one two ", "three"):
                write({"method": "item/agentMessage/delta", "params": {"threadId": "thread-1", "turnId": turn,
                       "itemId": "msg-1", "delta": words}})
            write({"method": "turn/completed", "params": {"threadId": "thread-1",
                   "turn": {"id": turn, "status": "interrupted", "items": []}}})
"#;
        let script = seed_executable_in(&dir, "fake-codex", body);
        (script, log)
    }

    /// Resume against [`scripted_effort_server`], then two Default turns:
    /// the frames the fake saw, and the levels the chip was told.
    fn resume_then_default_turns(model: &str, resume_effort: &str) -> (Vec<serde_json::Value>, Vec<Option<String>>) {
        let (frames, told, _) = resume_then_default_turns_timed(model, resume_effort, None);
        (frames, told)
    }

    /// A resume whose rollout is gone ("no rollout found for thread id …",
    /// the real app-server's words) is refused typed `HistoryMissing`, so
    /// the host says the history is not on this Mac any more instead of
    /// "Codex stopped before it could answer" (QA 2026-10-30).
    #[test]
    fn a_resume_with_no_rollout_is_refused_as_missing_history() {
        let _guard = FAKE_SERVER_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        std::env::remove_var("FAKE_CODEX_MODELS_DELAY");
        let (script, log) = scripted_effort_server();
        std::env::set_var("FAKE_CODEX_LOG", &log);
        std::env::set_var("FAKE_CODEX_MODEL", "gpt-test");
        std::env::set_var("FAKE_CODEX_RESUME_EFFORT", "medium");
        std::env::set_var("FAKE_CODEX_RESUME_ERROR", "no rollout found for thread id 01a1490e-a2b6-7b03-b824-2647504326ee");
        let scratch = script.parent().expect("temp dir").join("homes");
        let owner_home = scratch.join("owner-home");
        std::fs::create_dir_all(owner_home.join(".codex")).expect("temp owner home");
        let mut adapter = CodexAdapter::new(&script.to_string_lossy()).with_home(owner_home);
        adapter.set_state_dir(scratch.join("state"));
        adapter.connect(&ConnectInfo::new("baaz", "0.0.0")).expect("fake connects");
        let error = adapter
            .dispatch(Command::ResumeSession {
                fork: None,
                request_id: "r-resume".into(),
                session_id: "01a1490e-a2b6-7b03-b824-2647504326ee".into(),
                cursor: None,
                metadata_only: false,
                mode: None,
                workspace: None,
                env: Vec::new(),
            })
            .expect_err("a resume with no rollout is refused");
        std::env::remove_var("FAKE_CODEX_RESUME_ERROR");
        assert_eq!(error.hint(), provider::RefusalHint::HistoryMissing, "typed: {error:?}");
        adapter.shutdown();
    }

    /// docs/90 F-257: a Stop mid-reply hands the words it cut off back to the
    /// thread as the assistant's, so "continue from where you stopped" can.
    #[test]
    fn a_stopped_reply_is_given_back_to_the_thread() {
        let _guard = FAKE_SERVER_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        std::env::remove_var("FAKE_CODEX_MODELS_DELAY");
        let (script, log) = scripted_effort_server();
        std::env::set_var("FAKE_CODEX_LOG", &log);
        std::env::set_var("FAKE_CODEX_CUT_OFF", "1");
        let scratch = script.parent().expect("temp dir").join("homes");
        let owner_home = scratch.join("owner-home");
        std::fs::create_dir_all(owner_home.join(".codex")).expect("temp owner home");
        let mut adapter = CodexAdapter::new(&script.to_string_lossy()).with_home(owner_home);
        adapter.set_state_dir(scratch.join("state"));
        adapter.connect(&ConnectInfo::new("baaz", "0.0.0")).expect("fake connects");
        adapter
            .dispatch(Command::OpenSession {
                request_id: "r-open".into(),
                workspace: Some(scratch.to_string_lossy().into_owned()),
                model: Some("gpt-test".into()),
                model_provider: None,
                mode: None,
                env: Vec::new(),
            })
            .expect("opens");
        adapter
            .dispatch(Command::SubmitInput {
                request_id: "r-turn".into(),
                session_id: "sess-1".into(),
                parts: vec![SubmissionPart::Text("count in words".into())],
                effort: None,
                display_text: None,
            })
            .expect("the turn starts");
        std::env::remove_var("FAKE_CODEX_CUT_OFF");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        let given = loop {
            let seen = std::fs::read_to_string(&log).unwrap_or_default();
            let frames: Vec<serde_json::Value> = seen.lines().filter_map(|line| serde_json::from_str(line).ok()).collect();
            if let Some(frame) = method_frames(&frames, "thread/inject_items").first() {
                break (*frame).clone();
            }
            assert!(std::time::Instant::now() < deadline, "the words never came back: {seen}");
            std::thread::sleep(std::time::Duration::from_millis(50));
        };
        assert_eq!(given["params"]["threadId"], "thread-1");
        assert_eq!(
            given["params"]["items"],
            serde_json::json!([{"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "one two three"}]}])
        );
        adapter.shutdown();
    }

    /// docs/90 2.11 (F-109): a Codex lane opened under the draft's Ask, then
    /// Auto picked, then a message that sets a goal. `thread/goal/set` makes
    /// Codex start a turn by itself under the thread's held settings (probed,
    /// `docs/90-evidence/2.11/`), so the pick must reach the thread before
    /// the goal — and the `turn/start` still carries it.
    #[test]
    fn a_goal_set_after_a_mode_pick_starts_its_turn_in_the_picked_mode() {
        let _guard = FAKE_SERVER_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        std::env::remove_var("FAKE_CODEX_MODELS_DELAY");
        let (script, log) = scripted_effort_server();
        std::env::set_var("FAKE_CODEX_LOG", &log);
        let scratch = script.parent().expect("temp dir").join("homes");
        let owner_home = scratch.join("owner-home");
        std::fs::create_dir_all(owner_home.join(".codex")).expect("temp owner home");
        let mut adapter = CodexAdapter::new(&script.to_string_lossy()).with_home(owner_home);
        adapter.set_state_dir(scratch.join("state"));
        adapter.connect(&ConnectInfo::new("baaz", "0.0.0")).expect("fake connects");
        adapter
            .dispatch(Command::OpenSession {
                request_id: "r-open".into(),
                workspace: Some(scratch.to_string_lossy().into_owned()),
                model: Some("gpt-test".into()),
                model_provider: None,
                mode: Some(PermissionMode::PromptUnmatched),
                env: Vec::new(),
            })
            .expect("opens under Ask");
        adapter
            .dispatch(Command::SelectApprovalMode {
                request_id: "r-mode".into(),
                session_id: "sess-1".into(),
                mode: PermissionMode::OnRequest,
            })
            .expect("Auto picked");
        adapter
            .dispatch(Command::SetGoal {
                request_id: "r-goal".into(),
                session_id: "sess-1".into(),
                objective: Some("every page has tests".into()),
                paused: false,
            })
            .expect("the goal is set");
        adapter
            .dispatch(Command::SubmitInput {
                request_id: "r-turn".into(),
                session_id: "sess-1".into(),
                parts: vec![SubmissionPart::Text("keep going until every page has tests".into())],
                display_text: None,
                effort: None,
            })
            .expect("the turn starts");
        drop(adapter);
        let frames: Vec<serde_json::Value> = std::fs::read_to_string(&log)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect();
        let method = |frame: &serde_json::Value| frame["method"].as_str().unwrap_or_default().to_owned();
        let goal_at = frames.iter().position(|frame| method(frame) == "thread/goal/set").expect("a goal was sent");
        let policy_before_goal = frames[..goal_at]
            .iter()
            .rev()
            .find_map(|frame| frame["params"]["approvalPolicy"].as_str().map(|policy| (method(frame), policy.to_owned())));
        assert_eq!(
            policy_before_goal.as_ref().map(|(_, policy)| policy.as_str()),
            Some("on-request"),
            "the goal's own turn starts under Auto, not the Ask the lane opened with: {policy_before_goal:?}"
        );
        let turn = frames.iter().find(|frame| method(frame) == "turn/start").expect("a turn/start");
        assert_eq!(turn["params"]["approvalPolicy"], "on-request", "the first turn/start carries the chip's mode");
    }

    /// docs/90 2.11 (F-110): a pressed "This session" that reached Codex
    /// takes the card's buttons at once — the adapter emits the Approving
    /// face as it answers — though the command's item has not ended.
    #[test]
    fn a_press_that_reaches_codex_settles_the_card_before_the_item_ends() {
        let _guard = FAKE_SERVER_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        std::env::remove_var("FAKE_CODEX_MODELS_DELAY");
        let (script, log) = scripted_effort_server();
        std::env::set_var("FAKE_CODEX_LOG", &log);
        std::env::set_var("FAKE_CODEX_ASK_ON_TURN", "1");
        let scratch = script.parent().expect("temp dir").join("homes");
        let owner_home = scratch.join("owner-home");
        std::fs::create_dir_all(owner_home.join(".codex")).expect("temp owner home");
        let mut adapter = CodexAdapter::new(&script.to_string_lossy()).with_home(owner_home);
        adapter.set_state_dir(scratch.join("state"));
        adapter.connect(&ConnectInfo::new("baaz", "0.0.0")).expect("fake connects");
        let opened = adapter.dispatch(Command::OpenSession {
            request_id: "r-open".into(),
            workspace: Some(scratch.to_string_lossy().into_owned()),
            model: Some("gpt-test".into()),
            model_provider: None,
            mode: Some(PermissionMode::PromptUnmatched),
            env: Vec::new(),
        });
        let submitted = adapter.dispatch(Command::SubmitInput {
            request_id: "r-turn".into(),
            session_id: "sess-1".into(),
            parts: vec![SubmissionPart::Text("look around".into())],
            display_text: None,
            effort: None,
        });
        std::env::remove_var("FAKE_CODEX_ASK_ON_TURN");
        opened.expect("opens");
        submitted.expect("the turn starts");
        let events = adapter.events();
        let state_of = |event: &ProviderEvent| match event {
            ProviderEvent::Deltas { deltas, .. } => deltas.iter().find_map(|delta| match delta {
                aui_protocol::Delta::BlockAdded { block: aui_protocol::Block::Approval { state, .. }, .. }
                | aui_protocol::Delta::BlockUpdated { block: aui_protocol::Block::Approval { state, .. }, .. } => Some(state.clone()),
                _ => None,
            }),
            _ => None,
        };
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        // The card goes up first, then the ask is parked answerable (and
        // tapped): wait for both, as a person's press does.
        let (mut carded, mut parked) = (false, false);
        while !(carded && parked) && std::time::Instant::now() < deadline {
            if let Ok(event) = events.recv_timeout(Duration::from_millis(100)) {
                carded |= state_of(&event) == Some(aui_protocol::ApprovalState::Pending);
                parked |= matches!(event, ProviderEvent::ApprovalRequested { .. });
            }
        }
        assert!(carded && parked, "the ask was carded and parked");
        adapter
            .dispatch(Command::DecideApproval {
                request_id: "r-decide".into(),
                session_id: "sess-1".into(),
                approval: "exec-1".into(),
                choice: "accept-for-session".into(),
                stage_token: None,
                feedback: None,
            })
            .expect("the press reaches Codex");
        let after: Vec<_> = events.try_iter().filter_map(|event| state_of(&event)).collect();
        assert_eq!(after, [aui_protocol::ApprovalState::Approving], "the press took the buttons at once");
        drop(adapter);
    }

    /// docs/90 2.11b: an ask Codex settled itself (live: a stopped
    /// subagent's) is not answerable any more — a late press is told so,
    /// never written to a request Codex no longer holds ("could not find
    /// callback for Integer(3)"), and its card already reads withdrawn.
    #[test]
    fn a_press_on_an_ask_codex_withdrew_is_refused_not_lost() {
        let _guard = FAKE_SERVER_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        std::env::remove_var("FAKE_CODEX_MODELS_DELAY");
        let (script, log) = scripted_effort_server();
        std::env::set_var("FAKE_CODEX_LOG", &log);
        std::env::set_var("FAKE_CODEX_ASK_ON_TURN", "withdraw");
        let scratch = script.parent().expect("temp dir").join("homes");
        let owner_home = scratch.join("owner-home");
        std::fs::create_dir_all(owner_home.join(".codex")).expect("temp owner home");
        let mut adapter = CodexAdapter::new(&script.to_string_lossy()).with_home(owner_home);
        adapter.set_state_dir(scratch.join("state"));
        adapter.connect(&ConnectInfo::new("baaz", "0.0.0")).expect("fake connects");
        let opened = adapter.dispatch(Command::OpenSession {
            request_id: "r-open".into(),
            workspace: Some(scratch.to_string_lossy().into_owned()),
            model: Some("gpt-test".into()),
            model_provider: None,
            mode: Some(PermissionMode::PromptUnmatched),
            env: Vec::new(),
        });
        let submitted = adapter.dispatch(Command::SubmitInput {
            request_id: "r-turn".into(),
            session_id: "sess-1".into(),
            parts: vec![SubmissionPart::Text("look around".into())],
            display_text: None,
            effort: None,
        });
        std::env::remove_var("FAKE_CODEX_ASK_ON_TURN");
        opened.expect("opens");
        submitted.expect("the turn starts");
        let events = adapter.events();
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let mut withdrawn = false;
        while !withdrawn && std::time::Instant::now() < deadline {
            if let Ok(ProviderEvent::Deltas { deltas, .. }) = events.recv_timeout(Duration::from_millis(100)) {
                withdrawn |= deltas.iter().any(|delta| matches!(delta,
                    aui_protocol::Delta::BlockUpdated { block: aui_protocol::Block::Approval { state: aui_protocol::ApprovalState::Cancelled { .. }, .. }, .. }));
            }
        }
        assert!(withdrawn, "the card reads withdrawn");
        let press = adapter.dispatch(Command::DecideApproval {
            request_id: "r-decide".into(),
            session_id: "sess-1".into(),
            approval: "exec-1".into(),
            choice: "accept".into(),
            stage_token: None,
            feedback: None,
        });
        assert!(press.as_ref().is_err_and(|error| error.is_unknown_approval()), "a late press is refused as gone: {press:?}");
        drop(adapter);
    }

    /// docs/90 F-321: a thread whose own folder is gone (its worktree landed
    /// and was removed) moves to the folder the host keeps the session in
    /// with its next turn, once; one whose folder is there never moves.
    #[test]
    fn a_thread_whose_folder_is_gone_moves_with_its_next_turn() {
        let _guard = FAKE_SERVER_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        std::env::remove_var("FAKE_CODEX_MODELS_DELAY");
        for gone in [true, false] {
            let (script, log) = scripted_effort_server();
            let scratch = script.parent().expect("temp dir").join("homes");
            let (project, recorded) = (scratch.join("project"), scratch.join("worktree"));
            std::fs::create_dir_all(&project).expect("project");
            if !gone {
                std::fs::create_dir_all(&recorded).expect("worktree");
            }
            std::env::set_var("FAKE_CODEX_LOG", &log);
            std::env::set_var("FAKE_CODEX_MODEL", "gpt-test");
            std::env::set_var("FAKE_CODEX_RESUME_EFFORT", "medium");
            std::env::set_var("FAKE_CODEX_RESUME_CWD", &recorded);
            let owner_home = scratch.join("owner-home");
            std::fs::create_dir_all(owner_home.join(".codex")).expect("temp owner home");
            let mut adapter = CodexAdapter::new(&script.to_string_lossy()).with_home(owner_home);
            adapter.set_state_dir(scratch.join("state"));
            adapter.connect(&ConnectInfo::new("baaz", "0.0.0")).expect("fake connects");
            adapter
                .dispatch(Command::ResumeSession {
                    fork: None,
                    request_id: "r-resume".into(),
                    session_id: "sess-1".into(),
                    cursor: None,
                    metadata_only: false,
                    mode: None,
                    workspace: Some(project.to_string_lossy().into_owned()),
                    env: Vec::new(),
                })
                .expect("resumes");
            for turn in ["t-1", "t-2"] {
                adapter
                    .dispatch(Command::SubmitInput {
                        request_id: turn.into(),
                        session_id: "sess-1".into(),
                        parts: vec![SubmissionPart::Text("hi".into())],
                        display_text: None,
                        effort: None,
                    })
                    .expect("turn starts");
            }
            drop(adapter);
            std::env::remove_var("FAKE_CODEX_RESUME_CWD");
            let frames: Vec<serde_json::Value> =
                std::fs::read_to_string(&log).unwrap_or_default().lines().filter_map(|line| serde_json::from_str(line).ok()).collect();
            let cwds: Vec<_> = method_frames(&frames, "turn/start").iter().map(|frame| frame["params"]["cwd"].as_str().map(str::to_owned)).collect();
            let moved = gone.then(|| project.to_string_lossy().into_owned());
            assert_eq!(cwds, [moved, None], "gone: {gone}");
        }
    }

    /// [`resume_then_default_turns`] plus how long the resume's ack took.
    fn resume_then_default_turns_timed(
        model: &str,
        resume_effort: &str,
        models_delay: Option<&str>,
    ) -> (Vec<serde_json::Value>, Vec<Option<String>>, Duration) {
        let _guard = FAKE_SERVER_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        // Under the lock: the env is the process's, and every fake reads it.
        match models_delay {
            Some(delay) => std::env::set_var("FAKE_CODEX_MODELS_DELAY", delay),
            None => std::env::remove_var("FAKE_CODEX_MODELS_DELAY"),
        }
        let (script, log) = scripted_effort_server();
        std::env::set_var("FAKE_CODEX_LOG", &log);
        std::env::set_var("FAKE_CODEX_MODEL", model);
        std::env::set_var("FAKE_CODEX_RESUME_EFFORT", resume_effort);
        let scratch = script.parent().expect("temp dir").join("homes");
        let owner_home = scratch.join("owner-home");
        std::fs::create_dir_all(owner_home.join(".codex")).expect("temp owner home");
        let mut adapter = CodexAdapter::new(&script.to_string_lossy()).with_home(owner_home);
        adapter.set_state_dir(scratch.join("state"));
        adapter.connect(&ConnectInfo::new("baaz", "0.0.0")).expect("fake connects");
        let at = std::time::Instant::now();
        adapter
            .dispatch(Command::ResumeSession {
                fork: None,
                request_id: "r-resume".into(),
                session_id: "sess-1".into(),
                cursor: None,
                metadata_only: false,
                mode: None,
                workspace: None,
                env: Vec::new(),
            })
            .expect("resumes");
        let resumed_in = at.elapsed();
        for turn in ["t-1", "t-2"] {
            adapter
                .dispatch(Command::SubmitInput {
                    request_id: turn.into(),
                    session_id: "sess-1".into(),
                    parts: vec![SubmissionPart::Text("hi".into())],
                    display_text: None,
                    effort: None,
                })
                .expect("turn starts");
        }
        let events = adapter.events();
        let mut told = Vec::new();
        while let Ok(event) = events.try_recv() {
            if let ProviderEvent::EffortInForce { effort, .. } = event {
                told.push(effort);
            }
        }
        drop(adapter);
        let frames = std::fs::read_to_string(&log)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect();
        std::env::remove_var("FAKE_CODEX_MODELS_DELAY");
        (frames, told, resumed_in)
    }

    fn method_frames<'a>(frames: &'a [serde_json::Value], method: &str) -> Vec<&'a serde_json::Value> {
        frames.iter().filter(|frame| frame["method"] == method).collect()
    }

    /// docs/88 C.6: a turn re-sends neither a mode nor an effort the
    /// thread already holds. The resume answers `OnRequest` at the model's
    /// default (`medium`); a pick of that mode and that level leaves both
    /// turns' `turn/start` with only `threadId`, `model` and `input`. A real
    /// change rides once, and the turn after it is bare again.
    #[test]
    fn an_unchanged_turn_carries_only_thread_model_and_input() {
        let _guard = FAKE_SERVER_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        std::env::remove_var("FAKE_CODEX_MODELS_DELAY");
        let (script, log) = scripted_effort_server();
        std::env::set_var("FAKE_CODEX_LOG", &log);
        std::env::set_var("FAKE_CODEX_MODEL", "gpt-test");
        std::env::set_var("FAKE_CODEX_RESUME_EFFORT", "medium");
        let scratch = script.parent().expect("temp dir").join("homes");
        let owner_home = scratch.join("owner-home");
        std::fs::create_dir_all(owner_home.join(".codex")).expect("temp owner home");
        let mut adapter = CodexAdapter::new(&script.to_string_lossy()).with_home(owner_home);
        adapter.set_state_dir(scratch.join("state"));
        adapter.connect(&ConnectInfo::new("baaz", "0.0.0")).expect("fake connects");
        adapter
            .dispatch(Command::ResumeSession {
                fork: None,
                request_id: "r-resume".into(),
                session_id: "sess-1".into(),
                cursor: None,
                metadata_only: false,
                mode: Some(PermissionMode::OnRequest),
                workspace: None,
                env: Vec::new(),
            })
            .expect("resumes");
        let pick = |mode| {
            adapter
                .dispatch(Command::SelectApprovalMode { request_id: "m".into(), session_id: "sess-1".into(), mode })
                .expect("mode admitted");
        };
        let turn = |id: &str, effort: &str| {
            adapter
                .dispatch(Command::SubmitInput {
                    request_id: id.into(),
                    session_id: "sess-1".into(),
                    parts: vec![SubmissionPart::Text("hi".into())],
                    display_text: None,
                    effort: Some(effort.into()),
                })
                .expect("turn starts");
        };
        pick(PermissionMode::OnRequest);
        turn("t-1", "medium");
        turn("t-2", "medium");
        pick(PermissionMode::AllowAll);
        turn("t-3", "high");
        turn("t-4", "high");
        drop(adapter);
        let frames: Vec<serde_json::Value> = std::fs::read_to_string(&log)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect();
        let turns = method_frames(&frames, "turn/start");
        assert_eq!(turns.len(), 4);
        let keys = |frame: &serde_json::Value| {
            let mut keys: Vec<String> = frame["params"].as_object().expect("params").keys().cloned().collect();
            keys.sort();
            keys
        };
        let bare = vec!["input".to_owned(), "model".to_owned(), "threadId".to_owned()];
        assert_eq!(keys(turns[0]), bare, "a pick the thread holds is not re-sent: {}", turns[0]);
        assert_eq!(keys(turns[1]), bare, "{}", turns[1]);
        assert_eq!(turns[2]["params"]["effort"], "high", "a change rides: {}", turns[2]);
        assert_eq!(turns[2]["params"]["approvalPolicy"], "never", "{}", turns[2]);
        assert_eq!(keys(turns[3]), bare, "the turn after a change is bare again: {}", turns[3]);
    }

    /// A resumed thread still at an earlier session's level reads that
    /// level on the chip, and a Default turn resets it to the model's
    /// default — once; the catalog is read once.
    #[test]
    fn a_resumed_thread_at_another_level_shows_it_and_resets_on_default() {
        let (frames, told) = resume_then_default_turns("gpt-test", "high");
        assert_eq!(told, vec![Some("high".to_owned())], "the chip reads the standing level");
        let turns = method_frames(&frames, "turn/start");
        assert_eq!(turns.len(), 2);
        assert_eq!(turns[0]["params"]["effort"], "medium", "Default resets to the model's default");
        assert!(turns[1]["params"].get("effort").is_none(), "nothing stands after the reset");
        assert_eq!(method_frames(&frames, "model/list").len(), 1, "resolved once");
    }

    /// A model the catalog does not list (an alias) has no level to reset
    /// to: the catalog is still read once, never per turn, and the chip
    /// reads the level actually in force instead of Default.
    #[test]
    fn an_alias_with_no_default_shows_the_level_in_force_and_never_refetches() {
        let (frames, told) = resume_then_default_turns("gpt-alias", "high");
        assert_eq!(told, vec![Some("high".to_owned()); 3], "on resume, then each Default turn");
        let turns = method_frames(&frames, "turn/start");
        assert!(turns.iter().all(|turn| turn["params"].get("effort").is_none()), "never a guessed level");
        assert_eq!(method_frames(&frames, "model/list").len(), 1, "resolved once, not per turn");
    }

    /// A cold `model/list` (3.4 s measured 2026-10-18) never holds a
    /// resume's ack; a Default turn sent at once waits for the lookup, so
    /// the chip and the reset are exactly what a synchronous read gave.
    #[test]
    fn a_slow_catalog_never_holds_the_resume_and_the_reset_still_lands() {
        let (frames, told, resumed_in) = resume_then_default_turns_timed("gpt-test", "high", Some("2"));
        assert!(resumed_in < Duration::from_millis(1_500), "the ack waited {resumed_in:?} on a 2 s catalog");
        assert_eq!(told, vec![Some("high".to_owned())], "the chip reads the standing level");
        let turns = method_frames(&frames, "turn/start");
        assert_eq!(turns[0]["params"]["effort"], "medium", "Default resets to the model's default");
        assert!(turns[1]["params"].get("effort").is_none(), "nothing stands after the reset");
        assert_eq!(method_frames(&frames, "model/list").len(), 1, "resolved once");
    }

    /// A resume acks on `thread/resume`, never on the account read after
    /// it: that read is a network round trip (2.3–6.3 s measured
    /// 2026-10-18) and a reopened session painted nothing until it landed.
    #[test]
    fn a_resume_never_waits_for_the_account_read() {
        let _guard = FAKE_SERVER_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let (script, log) = scripted_effort_server();
        std::env::set_var("FAKE_CODEX_LOG", &log);
        std::env::set_var("FAKE_CODEX_MODEL", "gpt-test");
        std::env::set_var("FAKE_CODEX_RESUME_EFFORT", "medium");
        std::env::set_var("FAKE_CODEX_RATE_DELAY", "3");
        let scratch = script.parent().expect("temp dir").join("homes");
        let owner_home = scratch.join("owner-home");
        std::fs::create_dir_all(owner_home.join(".codex")).expect("temp owner home");
        let mut adapter = CodexAdapter::new(&script.to_string_lossy()).with_home(owner_home);
        adapter.set_state_dir(scratch.join("state"));
        adapter.connect(&ConnectInfo::new("baaz", "0.0.0")).expect("fake connects");
        let at = std::time::Instant::now();
        let ack = adapter.dispatch(Command::ResumeSession {
            fork: None,
            request_id: "r-resume".into(),
            session_id: "sess-1".into(),
            cursor: None,
            metadata_only: false,
            mode: None,
            workspace: None,
            env: Vec::new(),
        });
        let took = at.elapsed();
        std::env::remove_var("FAKE_CODEX_RATE_DELAY");
        assert!(matches!(ack, Ok(Ack::Session { .. })), "resumed: {ack:?}");
        assert!(took < Duration::from_millis(2_000), "the ack waited {took:?} for a 3 s account read");
        // The read goes out after the ack, off the dispatch path: wait for
        // its frame in the fake's log rather than racing it (under a loaded
        // workspace run the assert used to land first).
        let reads = || {
            let frames: Vec<serde_json::Value> = std::fs::read_to_string(&log)
                .unwrap_or_default()
                .lines()
                .filter_map(|line| serde_json::from_str(line).ok())
                .collect();
            method_frames(&frames, "account/rateLimits/read").len()
        };
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while reads() == 0 && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(reads(), 1, "the read was still sent");
        drop(adapter);
    }

    /// A resumed thread at its model's default needs nothing said.
    #[test]
    fn a_resumed_thread_at_the_default_level_says_nothing() {
        let (frames, told) = resume_then_default_turns("gpt-test", "medium");
        assert!(told.is_empty(), "{told:?}");
        assert!(method_frames(&frames, "turn/start").iter().all(|turn| turn["params"].get("effort").is_none()));
    }

    /// The fake finds its method log through one process-global variable,
    /// so the connect test holds this while its child is alive — two
    /// fakes at once would cross their logs.
    static FAKE_SERVER_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Seed an executable fake binary in a fresh temp dir.
    fn seed_executable(tag: &str, name: &str, body: &str) -> (std::path::PathBuf, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "baaz-codex-shebang-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|elapsed| elapsed.as_nanos())
                .unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        (dir.clone(), seed_executable_in(&dir, name, body))
    }

    /// Seed an executable fake binary in `dir`.
    fn seed_executable_in(
        dir: &std::path::Path,
        name: &str,
        body: &str,
    ) -> std::path::PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, body).expect("fake writes");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mut perms = std::fs::metadata(&path).expect("fake metadata").permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&path, perms).expect("fake executable");
        }
        path
    }

    #[test]
    fn version_probe_succeeds_through_an_env_shebang() {
        // A `codex` whose shebang is `#!/usr/bin/env fakenode`, with the
        // `fakenode` next to it printing a floor-clearing version: the
        // Dock case, where the process `PATH` names almost nothing.
        let (dir, _) = seed_executable("ok", "fakenode", "#!/bin/sh\necho 'codex-cli 0.150.0'\n");
        let codex = seed_executable_in(&dir, "codex", "#!/usr/bin/env fakenode\n# fake codex\n");
        // With a Dock-like `PATH` on the spawn itself the shebang cannot
        // resolve: this proves the fixture needs the child's repaired
        // `PATH`, set on the spawn's own env, never the test process's.
        let bare = std::process::Command::new(&codex)
            .arg("--version")
            .env("PATH", "/usr/bin:/bin")
            .output()
            .expect("bare spawn runs");
        assert!(!bare.status.success(), "without PATH repair the shebang fails");
        // The adapter repairs the child's `PATH` itself, so its probe
        // succeeds with the process environment untouched.
        let mut adapter = CodexAdapter::new(&codex.to_string_lossy());
        let handshake =
            adapter.connect(&ConnectInfo::new("baaz", "0.0.0")).expect("repaired PATH probes");
        assert!(handshake.agent_version.contains("0.150.0"), "version: {handshake:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_failed_version_is_never_below_the_floor() {
        // The Dock failure verbatim: exit 127, `env: node` on stderr, empty
        // stdout. The old code compared that stderr against the floor and
        // refused with "… is below the floor …".
        let (dir, codex) = seed_executable(
            "fail",
            "codex",
            "#!/bin/sh\necho 'env: node: No such file or directory' >&2\nexit 127\n",
        );
        let mut adapter = CodexAdapter::new(&codex.to_string_lossy());
        let error = adapter.connect(&ConnectInfo::new("baaz", "0.0.0")).expect_err("127 fails");
        match error {
            ProviderError::Unavailable { reason } => {
                assert!(reason.contains("--version failed"), "honest failure: {reason}");
                assert!(reason.contains("env: node: No such file or directory"), "stderr kept: {reason}");
                assert!(!reason.contains("below the floor"), "never a floor refusal: {reason}");
            }
            other => panic!("a spawn failure is unavailable, got {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_unparseable_version_is_never_below_the_floor() {
        // Exit 0 but no version on stdout: nothing to compare against the
        // floor, so the probe says what it could not read.
        let (dir, codex) =
            seed_executable("garbage", "codex", "#!/bin/sh\necho 'not a version'\nexit 0\n");
        let mut adapter = CodexAdapter::new(&codex.to_string_lossy());
        let error = adapter.connect(&ConnectInfo::new("baaz", "0.0.0")).expect_err("garbage fails");
        match error {
            ProviderError::Unavailable { reason } => {
                assert!(reason.contains("could not read codex version"), "honest failure: {reason}");
                assert!(!reason.contains("below the floor"), "never a floor refusal: {reason}");
            }
            other => panic!("an unreadable version is unavailable, got {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn open_session_reads_rate_limits_on_connect() {
        // Against the scripted server above: opening a lane sends
        // `account/rateLimits/read` and folds the answer, so the usage
        // card has a reading before the first push. Without the
        // connect-time read the method never appears in the log and the
        // report stays `None`.
        let _guard = FAKE_SERVER_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let (script, log) = scripted_server();
        std::env::set_var("FAKE_CODEX_LOG", &log);
        // The open below spawns for real (scripted RPC) and upkeeps the
        // Baaz home first: pin both the owner home and the state dir at
        // temp dirs, so the spawn touches nothing real.
        let scratch = script.parent().expect("fake lives in a temp dir").join("homes");
        let owner_home = scratch.join("owner-home");
        let state_dir = scratch.join("state");
        std::fs::create_dir_all(owner_home.join(".codex")).expect("temp owner home");
        let mut adapter =
            CodexAdapter::new(&script.to_string_lossy()).with_home(owner_home.clone());
        adapter.set_state_dir(state_dir.clone());
        adapter
            .connect(&ConnectInfo::new("baaz", "0.0.0"))
            .expect("fake version clears the floor");
        let ack = adapter
            .dispatch(Command::OpenSession {
                request_id: "r-open".into(),
                workspace: None,
                model: Some("gpt-test".into()),
                model_provider: None,
                mode: None,
                // docs/82 6.1: a worktree session's variables.
                env: vec![
                    ("BAAZ_WORKTREE_PATH".to_owned(), "/w/s-1".to_owned()),
                    ("BAAZ_PROJECT_ROOT".to_owned(), "/p".to_owned()),
                    ("BAAZ_PORT".to_owned(), "41010".to_owned()),
                    ("BAAZ_PORT_COUNT".to_owned(), "10".to_owned()),
                ],
            })
            .expect("fake handshake opens");
        assert!(matches!(ack, Ack::Session { .. }), "opened: {ack:?}");
        let mut env_seen = log.clone().into_os_string();
        env_seen.push(".env");
        assert_eq!(
            std::fs::read_to_string(&env_seen).expect("the child recorded its env"),
            "/w/s-1|/p|41010|10",
            "the session's variables reach its child"
        );
        // The spawn upkept the Baaz home under the pinned temp state
        // dir — and the child env names it, never the owner's home.
        assert_eq!(adapter.resolved_home(), state_dir.join("codex-home"));
        assert!(state_dir.join("codex-home").is_dir(), "the spawn ensures the Baaz home");
        assert_eq!(
            adapter.child_env().last(),
            Some(&(
                "CODEX_HOME".to_owned(),
                state_dir.join("codex-home").to_string_lossy().into_owned()
            )),
            "the child writes to the Baaz home"
        );
        // The folded answer behind `read_usage`: plan plus a weekly
        // window at 85% — the shape the account menu's card renders, not
        // a label string.
        // The read is detached from the open (it is a network round trip
        // the ack must not wait for), so it lands shortly after.
        let mut report = adapter.read_usage();
        for _ in 0..200 {
            if report.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
            report = adapter.read_usage();
        }
        let report = report.expect("a reading was folded");
        assert_eq!(report.plan.as_deref(), Some("prolite"));
        assert_eq!(report.windows.len(), 1);
        assert_eq!(report.windows[0].label, "Weekly");
        assert!((report.windows[0].used_fraction - 0.85).abs() < 1e-9);
        assert_eq!(report.windows[0].resets_at, Some(1790588038));
        // The report above can only come from the answer to
        // `account/rateLimits/read` (the scripted server pushes no limits
        // unprompted), so the connect-time read is proven by the fold.
        drop(adapter);
        let _ = log;
    }

    #[test]
    fn a_pinned_state_dir_redirects_the_codex_home() {
        // No spawn, no filesystem: the pin only redirects resolution.
        let adapter = CodexAdapter::new("codex-must-never-spawn");
        adapter.set_state_dir(std::path::PathBuf::from("/tmp/baaz-state"));
        assert_eq!(
            adapter.resolved_home(),
            std::path::PathBuf::from("/tmp/baaz-state/codex-home")
        );
        assert_eq!(
            adapter.child_env(),
            vec![("CODEX_HOME".to_owned(), "/tmp/baaz-state/codex-home".to_owned())],
            "the child writes to the Baaz home, nothing else"
        );
    }

    /// THE 2026-10-30 IMPORT REOPEN, Codex's side: an imported thread
    /// pinned on its owner home (docs/72) starts its app-server — a real
    /// spawn, of the fake — with `CODEX_HOME` = that home's `.codex`, and
    /// `thread/resume` names the thread alone: no `cwd` override, so the
    /// thread runs in the folder its rollout records (probed:
    /// `fixtures/codex/resume.jsonl` answers the stored cwd).
    #[test]
    fn an_imported_resume_spawns_under_the_owner_codex_home() {
        let _guard = FAKE_SERVER_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        std::env::remove_var("FAKE_CODEX_MODELS_DELAY");
        std::env::remove_var("FAKE_CODEX_RESUME_ERROR");
        let (script, log) = scripted_effort_server();
        let seen = log.with_file_name("env.json");
        std::env::set_var("FAKE_CODEX_LOG", &log);
        std::env::set_var("FAKE_CODEX_ENV_LOG", &seen);
        std::env::set_var("FAKE_CODEX_MODEL", "gpt-test");
        std::env::set_var("FAKE_CODEX_RESUME_EFFORT", "medium");
        let scratch = script.parent().expect("temp dir").join("homes");
        let fixture = scratch.join("fixture-owner");
        std::fs::create_dir_all(fixture.join(".codex")).expect("fixture owner home");
        let id = format!("imported-thread-{}", std::process::id());
        let mut adapter = CodexAdapter::new(&script.to_string_lossy()).with_home(scratch.join("owner-home"));
        adapter.set_state_dir(scratch.join("state"));
        adapter.connect(&ConnectInfo::new("baaz", "0.0.0")).expect("fake connects");
        crate::home::set_import_home(&id, Some(&fixture));
        let ack = adapter.dispatch(Command::ResumeSession {
            fork: None,
            request_id: "r-resume".into(),
            session_id: id.clone(),
            cursor: None,
            metadata_only: false,
            mode: None,
            workspace: None,
            // docs/82 6.2: a worktree session's variables survive a restart.
            env: vec![("BAAZ_PORT".to_owned(), "41030".to_owned())],
        });
        crate::home::set_import_home(&id, None);
        std::env::remove_var("FAKE_CODEX_ENV_LOG");
        drop(adapter);
        assert!(matches!(ack, Ok(Ack::Session { .. })), "resumed: {ack:?}");
        let env: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&seen).expect("the fake recorded its env")).expect("json");
        assert_eq!(
            env["codexHome"].as_str(),
            Some(fixture.join(".codex").to_string_lossy().as_ref()),
            "the app-server reads the owner home's rollouts"
        );
        assert_eq!(env["port"].as_str(), Some("41030"), "and gets the session's variables");
        let frames: Vec<serde_json::Value> = std::fs::read_to_string(&log)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect();
        let resumed = method_frames(&frames, "thread/resume");
        assert_eq!(resumed.len(), 1);
        assert_eq!(resumed[0]["params"]["threadId"].as_str(), Some(id.as_str()));
        assert!(resumed[0]["params"].get("cwd").is_none(), "the thread keeps its own folder: {}", resumed[0]);
    }

    #[test]
    fn an_owner_import_withholds_codex_home_for_that_thread_only() {
        let id = format!(
            "thread-env-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|elapsed| elapsed.as_nanos())
                .unwrap_or(0)
        );
        let adapter = CodexAdapter::new("codex-must-never-spawn");
        adapter.set_state_dir(std::path::PathBuf::from("/tmp/baaz-state"));
        // No pin: the Baaz home override rides.
        assert_eq!(
            adapter.resume_env_for("some-other-thread"),
            vec![("CODEX_HOME".to_owned(), "/tmp/baaz-state/codex-home".to_owned())],
            "the child writes to the Baaz home"
        );
        // Pinned: no override — the child keeps the owner's real home.
        crate::home::set_import_home(&id, Some(std::path::Path::new(&std::env::var_os("HOME").unwrap())));
        assert!(
            adapter.resume_env_for(&id).is_empty(),
            "an imported child carries no CODEX_HOME"
        );
        assert!(
            !adapter.resume_env_for("some-other-thread").is_empty(),
            "the pin never leaks across sessions"
        );
        // Pinned at another owner home (an imported thread from a fixture,
        // docs/72): the child reads that home's `.codex`.
        crate::home::set_import_home(&id, Some(std::path::Path::new("/tmp/baaz-import-fixture-owner")));
        assert_eq!(
            adapter.resume_env_for(&id),
            vec![("CODEX_HOME".to_owned(), "/tmp/baaz-import-fixture-owner/.codex".to_owned())],
        );
        crate::home::set_import_home(&id, None);
        assert!(
            !adapter.resume_env_for(&id).is_empty(),
            "a cleared pin resumes Baaz-homed"
        );
    }

    #[test]
    fn read_account_is_true_after_a_push() {
        // A rate-limits push from the live child is authenticated traffic
        // observed first-hand: signed in, with the meter label.
        let adapter = CodexAdapter::new(NO_CLI);
        let frame = decode_line(rate_push()).expect("push decodes");
        adapter.fold.lock().expect("fold mutex").apply(&frame);
        let ack = adapter.dispatch(Command::ReadAccount).expect("account reads");
        match ack {
            Ack::Account { signed_in: true, label: Some(label), .. } => {
                assert!(label.contains("19%"), "live meter label: {label}");
            }
            other => panic!("expected signed-in account with a label, got {other:?}"),
        }
    }

    #[test]
    fn session_commands_without_a_child_are_unavailable_not_ok() {
        // No spawn: without a child every session command refuses, so no
        // test can accidentally spend the owner's money.
        let adapter = CodexAdapter::new(NO_CLI);
        let ack = adapter.dispatch(Command::SubmitInput {
            request_id: "r".into(),
            session_id: "s".into(),
            parts: vec![SubmissionPart::Text("hi".into())],
            display_text: None,
            effort: None,
        });
        assert!(
            matches!(ack, Err(ProviderError::Unavailable { .. })),
            "no child, no admission: {ack:?}"
        );
        let ack = adapter.dispatch(Command::DecideApproval {
            request_id: "r".into(),
            session_id: "s".into(),
            approval: "exec-0".into(),
            choice: "accept".into(),
            stage_token: None,
            feedback: None,
        });
        assert!(
            matches!(ack, Err(ProviderError::Unavailable { .. })),
            "no child, no decision: {ack:?}"
        );
    }

    #[test]
    fn unknown_approval_choices_are_rejected() {
        // The `approved` trap at the dispatch edge: only the typed tokens
        // decide; anything else is refused, never misdelivered.
        use ApprovalKind as K;
        for kind in [K::Command, K::FileChange] {
            assert!(CodexAdapter::decide(kind, "accept").is_ok());
            assert!(CodexAdapter::decide(kind, "accept-for-session").is_ok());
            assert!(CodexAdapter::decide(kind, "decline").is_ok());
            assert!(CodexAdapter::decide(kind, "cancel").is_ok());
            assert!(
                CodexAdapter::decide(kind, "approved").is_err(),
                "`approved` is the silent refusal"
            );
            assert!(CodexAdapter::decide(kind, "yes").is_err());
        }
        // Amendments pair with command execution only: the file-change
        // lane refuses the JSON the command lane accepts.
        let amendment = r#"{"acceptWithExecpolicyAmendment":{"execpolicy_amendment":["/bin/zsh"]}}"#;
        assert!(CodexAdapter::decide(K::Command, amendment).is_ok());
        assert!(CodexAdapter::decide(K::FileChange, amendment).is_err());
        let network = r#"{"applyNetworkPolicyAmendment":{"network_policy_amendment":{"host":"example.com","action":"allow"}}}"#;
        assert!(CodexAdapter::decide(K::Command, network).is_ok());
        assert!(CodexAdapter::decide(K::FileChange, network).is_err());
        // Permissions take only their JSON answer shape: plain tokens —
        // even `accept` — are refused on this lane.
        assert!(CodexAdapter::decide(K::Permissions, "accept").is_err());
        assert!(CodexAdapter::decide(K::Permissions, "decline").is_err());
        let grant = r#"{"permissions":{"network":{"enabled":true}},"scope":"session"}"#;
        assert!(CodexAdapter::decide(K::Permissions, grant).is_ok());
        assert!(CodexAdapter::decide(K::Permissions, r#"{"scope":"turn"}"#).is_err());
        // An unknown lane is never answered blind.
        assert!(CodexAdapter::decide(K::Unknown, "accept").is_err());
    }

    #[test]
    fn elicitation_choices_decide_their_wire_actions() {
        // The three answers the elicitation lane takes ride `DecideApproval`
        // verbatim to the `{action, content?}` shape; anything else —
        // notably `accept-for-session` in either spelling — is refused,
        // never answered as a silent one-shot the schema cannot carry.
        use ApprovalKind as K;
        use child::{ApprovalAnswer, McpElicitationAction as A};
        assert_eq!(
            CodexAdapter::decide(K::McpElicitation, "accept"),
            Ok(ApprovalAnswer::McpElicitation(A::Accept))
        );
        assert_eq!(
            CodexAdapter::decide(K::McpElicitation, "decline"),
            Ok(ApprovalAnswer::McpElicitation(A::Decline))
        );
        assert_eq!(
            CodexAdapter::decide(K::McpElicitation, "cancel"),
            Ok(ApprovalAnswer::McpElicitation(A::Cancel))
        );
        for refused in ["accept-for-session", "acceptForSession", "approved", ""] {
            assert!(
                CodexAdapter::decide(K::McpElicitation, refused).is_err(),
                "{refused:?} must not decide an elicitation"
            );
        }
    }

    #[test]
    fn no_test_spawns_a_child() {
        // Pin the hard rule structurally: every dispatch above refused before
        // any spawn, and this adapter holds no child after them.
        let adapter = CodexAdapter::new(NO_CLI);
        assert!(adapter.child.lock().expect("child mutex").is_none());
    }

    /// A mid-session pick is admitted, shown, and carried by the next
    /// `turn/start` as its override — never refused as unsupported.
    #[test]
    fn a_mode_pick_is_admitted_for_the_next_turn() {
        let adapter = CodexAdapter::new(NO_CLI);
        *adapter.session_id.lock().expect("session mutex") = Some("s".into());
        let pick = || {
            adapter
                .dispatch(Command::SelectApprovalMode {
                    request_id: "r".into(),
                    session_id: "s".into(),
                    mode: PermissionMode::DenyUnmatched,
                })
                .expect("a pick lands")
        };
        assert_eq!(pick(), Ack::FromNextTurn, "and the answer says so (docs/90 11.5)");
        assert_eq!(
            *adapter.pending_turn_mode.lock().expect("mode mutex"),
            Some(PermissionMode::DenyUnmatched)
        );
        let events: Vec<_> = adapter.events().try_iter().collect();
        assert_eq!(
            events,
            vec![ProviderEvent::ApprovalModeChanged {
                session_id: "s".into(),
                mode: PermissionMode::DenyUnmatched,
            }]
        );
        // No child: the turn cannot start, so the override waits for the
        // next one rather than being lost.
        let ack = adapter.dispatch(Command::SubmitInput {
            request_id: "r".into(),
            session_id: "s".into(),
            parts: vec![SubmissionPart::Text("hi".into())],
            display_text: None,
            effort: None,
        });
        assert!(ack.is_err());
        assert_eq!(
            *adapter.pending_turn_mode.lock().expect("mode mutex"),
            Some(PermissionMode::DenyUnmatched),
            "kept for the next turn"
        );
        // The mode the thread already runs in waits for nothing.
        *adapter.thread_mode.lock().expect("mode mutex") = Some(PermissionMode::DenyUnmatched);
        assert_eq!(pick(), Ack::Accepted);
    }
}
