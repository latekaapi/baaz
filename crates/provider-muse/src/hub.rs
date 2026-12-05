//! One `muse serve` child, many sessions: the hub and its lanes.
//!
//! Claude Code and Codex run one child per session, so a session's
//! [`Provider`] owns its child. Muse multiplexes every session over one
//! child, so the child belongs to a [`MuseHub`] and each session gets a
//! [`MuseLane`]: a [`ProviderAdapter`] whose commands go to the shared child
//! and whose event stream carries only its own session.
//!
//! The reader thread folds every event into the hub's one [`MuseFold`] and
//! routes what it produced — deltas, the facts beside them, the taps on the
//! shoulder — to the lane bound to that session, all under one lock, so the
//! order a lane sees is the order the fold folded in. Events for a session
//! no lane is bound to yet wait (bounded) and are handed over when one
//! binds, so the events a `session/start` streams before its answer are not
//! lost. Row-level facts (a turn running or settling, a status change) also
//! go to the connection stream, which the application reads for its rows.
//!
//! What only Muse needs stays here, behind the neutral vocabulary: the
//! approval stage token is filled from the fold, an approval someone else
//! settled is resolved in the fold, a mode pick moves the sandbox profile
//! with it, a resumed session's profile is matched to its mode, transcript
//! pages fold in order with the live stream, and a dead child is respawned
//! with every followed session resumed from its cursor — paced by a
//! [`RespawnBackoff`], so a child that keeps dying reports the connection
//! down instead of crash-looping (docs/81 B PM-7).
//!
//! A replaced or hung-up child is shut down through its shared handle
//! ([`MuseClient::shutdown`] takes `&self`), outside the `link` lock: the
//! old child is always killed, and its teardown never holds the lock every
//! command takes (docs/81 B PM-5, PM-12).

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use crossbeam_channel::{unbounded, Receiver, Sender};
use crate::fold::MuseFold;
use crate::client::schema::{
    ApprovalDecideParams, ApprovalListPendingParams, ClientCapabilities, ModelListParams, ModelSelection,
    SessionForkParams, SessionResumeParams, SessionSetModelParams, ViewPageParams,
};
use crate::client::{new_command_id, MuseClient, MuseError, MuseEvent};
use provider::facts::SessionSide;
use provider::runtime::{Respawn, RespawnBackoff};
use provider::{
    Ack, CapabilitySet, Command, ConnectInfo, Handshake, PendingApproval, PendingQuestion,
    ProviderAdapter, ProviderError, ProviderEvent, ProviderId,
};

use crate::facts::FactTracker;
use crate::terminal::TerminalRelay;
use crate::translate::{self, FoldAccess};

/// How many events wait for a session no lane is bound to, across all such
/// sessions. Oldest go first: a session nobody opens has nothing to lose.
const ORPHAN_LIMIT: usize = 512;

/// The connection a hub currently rides.
#[derive(Clone)]
struct Link {
    client: Arc<MuseClient>,
    handshake: Handshake,
    user_shell: bool,
    session_mcp: bool,
    warning: Option<String>,
}

/// Where events go: the fold, the facts last sent, the bound lanes, and the
/// events waiting for a lane. One lock, so fold order is delivery order.
struct Routed {
    fold: MuseFold,
    tracker: FactTracker,
    routes: HashMap<String, Sender<ProviderEvent>>,
    orphans: VecDeque<(String, ProviderEvent)>,
    /// docs/90 2.4: approvals the host answered from the tool table
    /// ([`crate::baaz_tools`]), by id: neither twin (`approval/request`,
    /// `approval/requested`) draws a card or taps the person. Left at the
    /// approval's `approval/resolved`. With it, the stage answered last: a
    /// shell line asks once per command in it, under one id.
    answered: HashMap<String, u32>,
}

/// What a model pick needs from the last catalog row: profile, provider,
/// display label.
type CatalogRow = (Option<String>, String, String);

struct Core {
    /// What to spawn on a reconnect; `None` for a hub built on a client the
    /// caller spawned (tests), which cannot respawn.
    program: Option<String>,
    info: Mutex<Option<ConnectInfo>>,
    link: Mutex<Option<Link>>,
    /// The client before `initialize`, for a hub built on a spawned client.
    pending: Mutex<Option<Arc<MuseClient>>>,
    routed: Mutex<Routed>,
    connection: (Sender<ProviderEvent>, Receiver<ProviderEvent>),
    terminal: Mutex<Option<TerminalRelay>>,
    /// The servers the person added in Baaz (docs/90 4.6), as the last
    /// lane open read them: every `session/start` and `session/resume`
    /// after carries them beside the bridge ([`Self::terminal_config`]).
    added_mcp: Mutex<provider::added_mcp::AddedMcp>,
    /// Bumped per child: a reader of an older child stops quietly.
    generation: AtomicU64,
    /// muse refused the terminal bridge on a resume once; later resumes go
    /// without it rather than paying the refused round trip.
    refuses_resume_bridge: AtomicBool,
    /// docs/90 10.5 (F-061): a fork's session MCP config, as `session/fork`
    /// loaded it — the bridge naming the fork command's id, which the host
    /// aliases to the minted fork id. The fork's lane resumes with exactly
    /// this, never a config naming the fork (`-32030`). Rule 10: keyed by
    /// the fork's session id, for the hub's life (a later reopen of a fork
    /// still loaded must match it too).
    fork_configs: Mutex<HashMap<String, crate::client::schema::SessionConfig>>,
    /// docs/90 10.8 (F-156): the folder a fork runs in when it is not the
    /// one `session/fork` copied from its source (a branch's own worktree):
    /// every turn names it ([`FoldAccess::turn_roots`]). Rule 10: keyed by
    /// the fork's session id, for the hub's life; each resume sets it again.
    fork_folders: Mutex<HashMap<String, String>>,
    /// Model id → (profile, provider) from the last catalog, for a model
    /// pick's selection.
    catalog: Mutex<HashMap<String, CatalogRow>>,
    /// One mode pick at a time per session: two picks interleaving could
    /// land the mode of one and the profile of the other.
    picks: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    /// The last usage reading seen (a `usage/changed`, a `usage/read`):
    /// what [`MuseLane::read_usage`] peeks at.
    usage: Mutex<Option<provider::UsageReport>>,
    /// The crash count that paces [`MuseHub::reconnect`].
    respawns: Mutex<RespawnBackoff>,
    /// One reconnect at a time: held while one runs, with how the last one
    /// ended. A call that waited on another's answers with that one's end.
    reconnecting: Mutex<Option<Result<(), ProviderError>>>,
    /// Reconnects finished, so a waiting call can tell another ran.
    reconnects: AtomicU64,
    /// Set by [`MuseHub::shutdown`]: the hub is hung up for good, and a
    /// reconnect (the app hears the hang-up as a lost connection) refuses
    /// instead of spawning a child nobody will stop.
    shut: AtomicBool,
}

impl FoldAccess for Core {
    fn with_fold(&self, f: &mut dyn FnMut(&mut MuseFold)) {
        f(&mut self.routed.lock().expect("routed mutex").fold);
    }

    fn turn_roots(&self, session_id: &str) -> Option<Vec<String>> {
        self.fork_folders.lock().expect("fork-folders mutex").get(session_id).map(|folder| vec![folder.clone()])
    }
}

/// `session/started` without the fork's provenance: the host records each
/// branch itself and draws the one row that says where it came from, with
/// the turn (docs/90 10.5, 10.8) — the fold's own marker would stand beside
/// it, once for the fork's start and once for its resume.
fn without_provenance(params: &mut serde_json::Value) {
    if let Some(session) = params.get_mut("session").and_then(serde_json::Value::as_object_mut) {
        session.insert("forkedFrom".into(), serde_json::Value::Null);
    }
}

/// `folder` when it is another folder than `held`, the one the session was
/// created in, by their real paths (the wire takes canonical ones).
fn moved_folder(folder: &str, held: Option<&str>) -> Option<String> {
    let real = |path: &str| std::fs::canonicalize(path).ok();
    let there = real(folder)?;
    (held.and_then(real).as_ref() != Some(&there)).then(|| there.to_string_lossy().into_owned())
}

/// The one `muse serve` child and the sessions riding it.
#[derive(Clone)]
pub struct MuseHub {
    core: Arc<Core>,
}

impl MuseHub {
    fn with(program: Option<String>, pending: Option<Arc<MuseClient>>) -> Self {
        Self {
            core: Arc::new(Core {
                program,
                info: Mutex::new(None),
                link: Mutex::new(None),
                pending: Mutex::new(pending),
                routed: Mutex::new(Routed {
                    fold: MuseFold::new(),
                    tracker: FactTracker::new(),
                    routes: HashMap::new(),
                    orphans: VecDeque::new(),
                    answered: HashMap::new(),
                }),
                connection: unbounded(),
                terminal: Mutex::new(None),
                added_mcp: Mutex::new(provider::added_mcp::AddedMcp::default()),
                generation: AtomicU64::new(0),
                refuses_resume_bridge: AtomicBool::new(false),
                fork_configs: Mutex::new(HashMap::new()),
                fork_folders: Mutex::new(HashMap::new()),
                catalog: Mutex::new(HashMap::new()),
                picks: Mutex::new(HashMap::new()),
                usage: Mutex::new(None),
                respawns: Mutex::new(RespawnBackoff::default()),
                reconnecting: Mutex::new(None),
                reconnects: AtomicU64::new(0),
                shut: AtomicBool::new(false),
            }),
        }
    }

    /// A hub over a stand-in server: `program` run with `args` (after the
    /// `serve` arguments every child gets), not yet shaken hands — the
    /// first lane's connect is the handshake. For harnesses that drive a
    /// scripted server (tests); production connects with [`Self::connect`].
    pub fn spawn_stand_in(program: impl Into<std::path::PathBuf>, args: Vec<String>) -> Result<Self, ProviderError> {
        let client = MuseClient::spawn(&crate::client::MuseConfig {
            program: program.into(),
            trust_workspace: false,
            no_session_log: false,
            extra_args: args,
        })
        .map_err(|error| ProviderError::Unavailable { reason: error.to_string() })?;
        Ok(Self::from_client(client))
    }

    /// Spawn `muse serve` ([`crate::spawn`]) and shake hands. Blocking.
    pub fn connect(program: &str, info: &ConnectInfo) -> Result<Self, ProviderError> {
        let hub = Self::with(Some(program.to_owned()), None);
        hub.attach(crate::spawn(program)?, info)?;
        Ok(hub)
    }

    /// A hub over a child the caller already spawned, not yet initialized:
    /// the first lane's [`ProviderAdapter::connect`] shakes hands. Such a hub
    /// cannot respawn.
    pub fn from_client(client: MuseClient) -> Self {
        Self::with(None, Some(Arc::new(client)))
    }

    /// `initialize` over `client` and start its reader.
    fn attach(&self, client: MuseClient, info: &ConnectInfo) -> Result<Handshake, ProviderError> {
        self.attach_shared(Arc::new(client), info)
    }

    fn attach_shared(&self, client: Arc<MuseClient>, info: &ConnectInfo) -> Result<Handshake, ProviderError> {
        let (result, warning) = client
            .initialize(
                &info.client_name,
                &info.client_version,
                ClientCapabilities {
                    // `account/*` is experimental: without the opt-in every
                    // account method answers `experimentalRequired`.
                    experimental_api: Some(true),
                    opt_out_notification_methods: None,
                    requested_capabilities: (!info.capabilities.is_empty()).then(|| info.capabilities.clone()),
                    ..Default::default()
                },
            )
            .map_err(translate::transport_error)?;
        let handshake = Handshake {
            provider: ProviderId::Muse,
            agent_name: result.server_info.name.clone(),
            agent_version: result.server_info.version.clone(),
        };
        let granted = |name: &str| result.granted_capabilities.iter().any(|c| c.as_wire() == Some(name));
        let link = Link {
            client: Arc::clone(&client),
            handshake: handshake.clone(),
            user_shell: granted("userShell"),
            session_mcp: granted("sessionMcp"),
            warning: warning.map(|warning| format!("{warning:?}")),
        };
        *self.core.info.lock().expect("info mutex") = Some(info.clone());
        let replaced = self.core.link.lock().expect("link mutex").replace(link);
        // The child this one replaces is hung up outside the lock: its
        // teardown (a group kill, bounded) never holds up a command.
        if let Some(old) = replaced {
            if !Arc::ptr_eq(&old.client, &client) {
                old.client.shutdown();
            }
        }
        let generation = self.core.generation.fetch_add(1, Ordering::SeqCst) + 1;
        let core = Arc::clone(&self.core);
        let events = client.events();
        std::thread::Builder::new()
            .name("muse-hub-reader".into())
            .spawn(move || {
                while let Ok(event) = events.recv() {
                    if core.generation.load(Ordering::SeqCst) != generation {
                        return;
                    }
                    // A fold that panics ends the connection like a lost
                    // child — every lane hears it — with the poison it left
                    // cleared, so no Muse session freezes on the routed
                    // lock (docs/81 B PM-3).
                    let mut more = true;
                    if let Err(message) = provider::guard::guard_line(|| more = core.forward(event)) {
                        core.recover_from_panic();
                        let reason = provider::guard::panic_reason("Muse", &message);
                        core.broadcast(ProviderEvent::ConnectionLost { reason });
                        return;
                    }
                    if !more {
                        return;
                    }
                }
            })
            .map_err(|error| ProviderError::Unavailable { reason: format!("could not start the reader: {error}") })?;
        Ok(handshake)
    }

    /// A new lane: unbound until an open, resume or fork names its session.
    pub fn lane(&self) -> MuseLane {
        let (tx, rx) = unbounded();
        MuseLane { core: Arc::clone(&self.core), session: Mutex::new(None), tx, rx, connected: false }
    }

    /// Row-level facts for every session (a turn running or settling, a
    /// status change) and the connection's own loss and return. Competing
    /// consumers: keep one.
    pub fn connection_events(&self) -> Receiver<ProviderEvent> {
        self.core.connection.1.clone()
    }

    /// The current child, shared.
    fn transport(&self) -> Option<Arc<MuseClient>> {
        self.core.link.lock().expect("link mutex").as_ref().map(|link| Arc::clone(&link.client))
    }

    /// Who answered the handshake.
    pub fn handshake(&self) -> Option<Handshake> {
        self.core.link.lock().expect("link mutex").as_ref().map(|link| link.handshake.clone())
    }

    /// Whether `initialize` granted `userShell`.
    pub fn user_shell_granted(&self) -> bool {
        self.core.link.lock().expect("link mutex").as_ref().is_some_and(|link| link.user_shell)
    }

    /// Whether `initialize` granted `sessionMcp` (muse ≥ 1.3): the terminal
    /// relay's route.
    pub fn session_mcp_granted(&self) -> bool {
        self.core.link.lock().expect("link mutex").as_ref().is_some_and(|link| link.session_mcp)
    }

    /// The schema-fingerprint warning from `initialize`, for the log.
    pub fn schema_warning(&self) -> Option<String> {
        self.core.link.lock().expect("link mutex").as_ref().and_then(|link| link.warning.clone())
    }

    /// What the child last said on stderr, for the log after it died.
    pub fn stderr_tail(&self) -> String {
        self.transport().map(|client| client.stderr_tail()).unwrap_or_default()
    }

    /// The servers the person added in Baaz (docs/90 4.6), for the
    /// session opens and resumes after this. They ride only on the
    /// `sessionMcp` grant, like the bridge.
    pub fn set_added_mcp(&self, added: provider::added_mcp::AddedMcp) {
        *self.core.added_mcp.lock().expect("added-mcp mutex") = added;
    }

    /// Point the terminal relay at the bridge and socket. It rides only on
    /// the `sessionMcp` grant.
    pub fn set_terminal_relay(&self, bridge: std::path::PathBuf, socket: std::path::PathBuf) {
        *self.core.terminal.lock().expect("terminal mutex") = Some(TerminalRelay { bridge, socket });
    }

    /// Whether muse refused the terminal bridge on a resume this run.
    pub fn refuses_resume_bridge(&self) -> bool {
        self.core.refuses_resume_bridge.load(Ordering::Relaxed)
    }

    /// The sessions lanes are bound to.
    pub fn followed(&self) -> Vec<String> {
        self.core.routed.lock().expect("routed mutex").routes.keys().cloned().collect()
    }

    /// Respawn the child and re-attach every followed session from its
    /// cursor (`session/resume` serving only the suffix). Returns each
    /// session whose resume was refused, with the refusal, for the caller to
    /// show; the rest stream on as before. Blocking.
    ///
    /// Each call counts as a crash of the child: the first respawns at once,
    /// later ones wait longer ([`RespawnBackoff`]), and once too many fall
    /// inside the window this refuses — the caller reports the wire down,
    /// and a person's Reconnect calls [`Self::forgive_crashes`] first.
    ///
    /// One at a time: a call made while another runs (a lost connection
    /// and a person's Reconnect together) waits for it and answers with how
    /// it ended — one child, one crash counted, and its refusals reported
    /// once, by the call that ran.
    pub fn reconnect(&self) -> Result<Vec<(String, ProviderError)>, ProviderError> {
        let seen = self.core.reconnects.load(Ordering::SeqCst);
        let mut last = self.core.reconnecting.lock().unwrap_or_else(|p| p.into_inner());
        if self.core.reconnects.load(Ordering::SeqCst) != seen {
            return last.clone().unwrap_or(Ok(())).map(|()| Vec::new());
        }
        let answer = self.respawn_and_resume();
        *last = Some(answer.as_ref().map(|_| ()).map_err(Clone::clone));
        self.core.reconnects.fetch_add(1, Ordering::SeqCst);
        answer
    }

    /// [`Self::reconnect`]'s work, under its lock.
    fn respawn_and_resume(&self) -> Result<Vec<(String, ProviderError)>, ProviderError> {
        if self.core.shut.load(Ordering::SeqCst) {
            return Err(ProviderError::Unavailable { reason: "the Muse connection was shut down".into() });
        }
        let Some(program) = self.core.program.clone() else {
            return Err(ProviderError::Unavailable { reason: "this connection cannot respawn".into() });
        };
        let decision = self.core.respawns.lock().unwrap_or_else(|p| p.into_inner()).on_crash(Instant::now());
        match decision {
            Respawn::GiveUp { crashes, window } => {
                return Err(ProviderError::Unavailable {
                    reason: format!(
                        "Muse stopped {crashes} times in {} seconds; Baaz stopped restarting it",
                        window.as_secs()
                    ),
                });
            }
            Respawn::After(wait) => std::thread::sleep(wait),
        }
        let info = self.core.info.lock().expect("info mutex").clone().unwrap_or_else(|| ConnectInfo::new("baaz", "0"));
        self.attach(crate::spawn(&program)?, &info)?;
        let mut refused = Vec::new();
        for session_id in self.followed() {
            let cursor = {
                let routed = self.core.routed.lock().expect("routed mutex");
                routed.fold.side(&session_id).map(|side| side.last_cursor.clone()).filter(|cursor| !cursor.is_empty())
            };
            if let Err(error) = self.core.resume(new_command_id(), &session_id, cursor, true, None) {
                refused.push((session_id, error));
            }
        }
        self.core.broadcast(ProviderEvent::ConnectionRestored);
        Ok(refused)
    }

    /// Start the crash count afresh: a person asked to reconnect, so the
    /// next [`Self::reconnect`] respawns at once even after the hub gave up.
    pub fn forgive_crashes(&self) {
        self.core.respawns.lock().unwrap_or_else(|p| p.into_inner()).forgive();
    }

    /// Pace respawns by `backoff` instead of the default (tests use short
    /// bounds).
    pub fn set_respawn_backoff(&self, backoff: RespawnBackoff) {
        *self.core.respawns.lock().unwrap_or_else(|p| p.into_inner()) = backoff;
    }

    /// Hang up the child, for good: the quit path. Every lane hears it
    /// once, now: the reader of the child is retired first, so its own exit
    /// notice never follows. The connection stream does not: the host hung
    /// up itself, and that stream's loss is what drives a respawn. The
    /// child is killed through its shared handle even while a command still
    /// holds a clone of it — no `Arc::try_unwrap` that silently does
    /// nothing (docs/81 B PM-12) — and outside the `link` lock.
    pub fn shutdown(&self) {
        self.core.shut.store(true, Ordering::SeqCst);
        self.core.generation.fetch_add(1, Ordering::SeqCst);
        // Poison-tolerant: quit must hang the child up even after a reader
        // panicked holding a lock (docs/81 B PM-3).
        self.core.recover_from_panic();
        let link = self.core.link.lock().unwrap_or_else(|p| p.into_inner()).take();
        let pending = self.core.pending.lock().unwrap_or_else(|p| p.into_inner()).take();
        if link.is_some() {
            self.core.tell_lanes(&ProviderEvent::ConnectionLost { reason: "the agent process exited".into() });
        }
        if let Some(link) = link {
            link.client.shutdown();
        }
        if let Some(client) = pending {
            client.shutdown();
        }
    }
}

impl MuseHub {
    /// The current child, or why there is none.
    pub(crate) fn client(&self) -> Result<Arc<MuseClient>, ProviderError> {
        self.core.client()
    }

    /// Route `session_id`'s events to `tx` until the returned guard drops:
    /// a lane of the hub's own, for work no app lane follows.
    pub(crate) fn bind_private(&self, session_id: &str, tx: Sender<ProviderEvent>) -> PrivateBinding {
        self.core.bind(session_id, &tx);
        PrivateBinding { core: Arc::clone(&self.core), session_id: session_id.to_owned(), tx }
    }
}

/// A private binding ([`MuseHub::bind_private`]); unbinds on drop.
pub(crate) struct PrivateBinding {
    core: Arc<Core>,
    session_id: String,
    tx: Sender<ProviderEvent>,
}

impl Drop for PrivateBinding {
    fn drop(&mut self) {
        self.core.unbind(&self.session_id, &self.tx);
    }
}

impl Core {
    fn client(&self) -> Result<Arc<MuseClient>, ProviderError> {
        self.link
            .lock()
            .expect("link mutex")
            .as_ref()
            .map(|link| Arc::clone(&link.client))
            .ok_or_else(|| ProviderError::Unavailable { reason: "Muse is not running".into() })
    }

    /// A fold step panicked on the reader: clear the poison it may have
    /// left on every lock the core shares.
    fn recover_from_panic(&self) {
        self.info.clear_poison();
        self.link.clear_poison();
        self.pending.clear_poison();
        self.routed.clear_poison();
        self.terminal.clear_poison();
        self.catalog.clear_poison();
        self.picks.clear_poison();
        self.usage.clear_poison();
        self.respawns.clear_poison();
    }

    /// Send `event` to every lane and the connection stream.
    fn broadcast(&self, event: ProviderEvent) {
        self.tell_lanes(&event);
        let _ = self.connection.0.send(event);
    }

    /// Send `event` to every lane, but not the connection stream.
    fn tell_lanes(&self, event: &ProviderEvent) {
        let routed = self.routed.lock().expect("routed mutex");
        for tx in routed.routes.values() {
            let _ = tx.send(event.clone());
        }
    }

    /// Fold one transport event and route what it produced. `false` once
    /// the child is gone.
    fn forward(&self, event: MuseEvent) -> bool {
        match event {
            MuseEvent::Closed(code) => {
                let reason = match code {
                    Some(code) => format!("the agent process exited ({code})"),
                    None => "the agent process exited".into(),
                };
                self.abandon_live_turns();
                self.broadcast(ProviderEvent::ConnectionLost { reason });
                false
            }
            MuseEvent::Notification { session_id: None, method, params, .. }
                if crate::usage::connection_event(&method, &params).is_some() =>
            {
                // Account and usage belong to the connection: the app's
                // sign-in and tier follow them; no session folds them.
                if let Some(event) = crate::usage::connection_event(&method, &params) {
                    if let ProviderEvent::UsageChanged { report } = &event {
                        *self.usage.lock().expect("usage mutex") = Some(report.clone());
                    }
                    let _ = self.connection.0.send(event);
                }
                true
            }
            MuseEvent::Notification { session_id, method, mut params, cursor } => {
                if method == "session/started" {
                    without_provenance(&mut params);
                }
                let client = (method == "approval/requested").then(|| self.client_now()).flatten();
                let mut routed = self.routed.lock().expect("routed mutex");
                match method.as_str() {
                    "approval/requested" if self.host_answers(&mut routed, &params, client) => return true,
                    // The next stage of one the host has: its own request follows.
                    "approval/updated" if params.get("approvalId").and_then(serde_json::Value::as_str).is_some_and(|id| routed.answered.contains_key(id)) => return true,
                    "approval/resolved" => {
                        if let Some(id) = params.get("approvalId").and_then(serde_json::Value::as_str) {
                            routed.answered.remove(id);
                        }
                    }
                    _ => {}
                }
                // A wire fault belongs to the connection, not to a session:
                // every followed session shows it.
                let targets: Vec<Option<String>> = match &session_id {
                    None if method == crate::client::PROTOCOL_ERROR => {
                        routed.routes.keys().cloned().map(Some).collect()
                    }
                    other => vec![other.clone()],
                };
                for target in targets {
                    let deltas = routed.fold.apply(MuseEvent::Notification {
                        method: method.clone(),
                        params: params.clone(),
                        cursor: cursor.clone(),
                        session_id: target.clone(),
                    });
                    // `session/started` files its id inside `session`.
                    let Some(session) = target.or_else(|| routed.fold.last_touched().map(str::to_owned)) else {
                        continue;
                    };
                    let mut out = Vec::new();
                    if !deltas.is_empty() {
                        out.push(ProviderEvent::Deltas { session_id: Some(session.clone()), deltas });
                    }
                    let Routed { fold, tracker, .. } = &mut *routed;
                    out.extend(tracker.after(fold, &session, &method, &params));
                    route(&mut routed, &self.connection.0, &session, out, true);
                }
                true
            }
            MuseEvent::ServerRequest { method, params, id } => {
                if method == "approval/request" {
                    let client = self.client_now();
                    let mut routed = self.routed.lock().expect("routed mutex");
                    if self.host_answers(&mut routed, &params, client) {
                        return true;
                    }
                }
                let tap = match crate::tap_for(&method, &params) {
                    Ok(tap) => tap,
                    Err(error) => Some(ProviderEvent::ConnectionLost { reason: error.to_string() }),
                };
                let session = params.get("sessionId").and_then(serde_json::Value::as_str).map(str::to_owned);
                let mut routed = self.routed.lock().expect("routed mutex");
                let deltas = routed.fold.apply(MuseEvent::ServerRequest { id, method, params });
                let Some(session) = session else { return true };
                let mut out = Vec::new();
                if !deltas.is_empty() {
                    out.push(ProviderEvent::Deltas { session_id: Some(session.clone()), deltas });
                }
                out.extend(tap);
                let Routed { fold, tracker, .. } = &mut *routed;
                out.extend(tracker.changed(fold, &session));
                route(&mut routed, &self.connection.0, &session, out, true);
                true
            }
        }
    }

    /// The current child, shared, taken before the routed lock.
    fn client_now(&self) -> Option<Arc<MuseClient>> {
        self.link.lock().expect("link mutex").as_ref().map(|link| Arc::clone(&link.client))
    }

    /// docs/90 2.4: answer an approval for one of Baaz's own tools from the
    /// tool table when its class settles it in the session's mode
    /// ([`crate::baaz_tools::host_decision`]); `true` when the host has it
    /// (now or at its twin), so nothing is folded or tapped. The decision
    /// goes out on its own thread: this one reads the answer.
    fn host_answers(&self, routed: &mut Routed, params: &serde_json::Value, client: Option<Arc<MuseClient>>) -> bool {
        use serde::Deserialize as _;
        let Ok(request) = crate::client::schema::ApprovalRequestParams::deserialize(params) else { return false };
        let stage = request.current_requirement_id.source_index;
        if routed.answered.get(&request.approval_id).is_some_and(|answered| *answered >= stage) {
            return true;
        }
        let Some(client) = client else { return false };
        let Some(mode) = routed.fold.known_mode(&request.session_id) else { return false };
        let Some(decision) = crate::baaz_tools::host_decision(&request, mode) else { return false };
        routed.answered.insert(request.approval_id, stage);
        let _ = std::thread::Builder::new().name("muse-host-answer".into()).spawn(move || {
            // A decision that loses a race (the turn ended, Muse resolved it
            // first) settles through `approval/resolved` like any other.
            let _ = client.approval_decide(&decision);
        });
        true
    }

    /// The child is gone (docs/71 §2, the `ConnectionLost` contract): every
    /// approval card it raised settles cancelled and every turn it was
    /// running ends `interrupted` — folded exactly like a `turn/completed`
    /// the server sent, so its open blocks settle, its footer lands and its
    /// `TurnSettled` goes out — all before the loss is reported. Nothing is
    /// left for a decision to reach, or for a view to show running.
    fn abandon_live_turns(&self) {
        let mut routed = self.routed.lock().expect("routed mutex");
        let sessions: Vec<String> = routed.fold.session_ids().map(str::to_owned).collect();
        for session in sessions {
            let running = routed.fold.running_turns(&session);
            let mut deltas = routed.fold.cancel_pending_approvals(&session);
            let mut out = Vec::new();
            let mut settled = Vec::new();
            for turn in running {
                let params = serde_json::json!({ "sessionId": session, "turnId": turn, "terminal": "interrupted" });
                deltas.extend(routed.fold.apply(MuseEvent::Notification {
                    method: "turn/completed".into(),
                    params: params.clone(),
                    cursor: None,
                    session_id: Some(session.clone()),
                }));
                settled.push(params);
            }
            if deltas.is_empty() && settled.is_empty() {
                continue;
            }
            if !deltas.is_empty() {
                out.push(ProviderEvent::Deltas { session_id: Some(session.clone()), deltas });
            }
            let Routed { fold, tracker, .. } = &mut *routed;
            for params in &settled {
                out.extend(tracker.after(fold, &session, "turn/completed", params));
            }
            route(&mut routed, &self.connection.0, &session, out, true);
        }
    }

    /// Bind `session_id` to a lane: route its events there from now on, keep
    /// it folded, hand over what waited for it, then its facts whole.
    fn bind(&self, session_id: &str, tx: &Sender<ProviderEvent>) {
        let mut routed = self.routed.lock().expect("routed mutex");
        // docs/90 1.3 (F-023, F-046): a lane that takes a session no lane
        // follows starts from an empty fold, so the history page it asks
        // for next folds whole — the fold replaces an item only for a
        // higher revision, and a copy left from an earlier lane made the
        // page yield nothing (an empty transcript, the default model).
        //
        // What a turn did while no lane followed it (a worker's last words
        // after its lane was let go) is in that page too: handed over as
        // well, it stood a second copy of the turn before its own message
        // (docs/90 F-353).
        if !routed.routes.contains_key(session_id) {
            routed.fold.close_session(session_id);
            routed.orphans.retain(|(session, event)| session != session_id || !matches!(event, ProviderEvent::Deltas { .. }));
        }
        routed.fold.pin(session_id);
        routed.routes.insert(session_id.to_owned(), tx.clone());
        let waiting: Vec<(String, ProviderEvent)> = std::mem::take(&mut routed.orphans).into_iter().collect();
        for (session, event) in waiting {
            if session == session_id {
                let _ = tx.send(event);
            } else {
                routed.orphans.push_back((session, event));
            }
        }
        let Routed { fold, tracker, .. } = &mut *routed;
        tracker.forget(session_id);
        for fact in tracker.changed(fold, session_id) {
            let _ = tx.send(fact);
        }
    }

    /// Stop routing `session_id` to `tx` (another lane may have taken it).
    /// When `tx` was its lane, its fold copy goes too (docs/90 1.3).
    fn unbind(&self, session_id: &str, tx: &Sender<ProviderEvent>) {
        let mut routed = self.routed.lock().expect("routed mutex");
        if routed.routes.get(session_id).is_some_and(|bound| bound.same_channel(tx)) {
            routed.routes.remove(session_id);
            routed.fold.unpin(session_id);
            // docs/90 1.3: the last lane went; the next one pages afresh.
            routed.fold.close_session(session_id);
            routed.tracker.forget(session_id);
        }
    }

    /// Route events produced off the reader thread (a page, a pending pull,
    /// a resolution), under the fold lock so they order with the live ones.
    fn route_produced(&self, session_id: &str, make: impl FnOnce(&mut MuseFold) -> Vec<provider::Delta>) {
        self.route_produced_then(session_id, make, || None);
    }

    /// [`Self::route_produced`], with `last` after everything it produced.
    fn route_produced_then(
        &self,
        session_id: &str,
        make: impl FnOnce(&mut MuseFold) -> Vec<provider::Delta>,
        last: impl FnOnce() -> Option<ProviderEvent>,
    ) {
        let mut routed = self.routed.lock().expect("routed mutex");
        let deltas = make(&mut routed.fold);
        let mut out = Vec::new();
        if !deltas.is_empty() {
            out.push(ProviderEvent::Deltas { session_id: Some(session_id.to_owned()), deltas });
        }
        let Routed { fold, tracker, .. } = &mut *routed;
        out.extend(tracker.changed(fold, session_id));
        out.extend(last());
        route(&mut routed, &self.connection.0, session_id, out, false);
    }

    /// The session MCP config for `session_id`, when there is a route:
    /// the terminal bridge, then the servers the person added in Baaz
    /// (docs/90 4.6, [`crate::terminal::added_servers`]). `None` when
    /// `sessionMcp` was not granted or there is nothing to carry.
    fn terminal_config(&self, session_id: &str) -> Option<crate::client::schema::SessionConfig> {
        let granted = self.link.lock().expect("link mutex").as_ref().is_some_and(|link| link.session_mcp);
        if !granted {
            return None;
        }
        let bridge = self.terminal.lock().expect("terminal mutex").as_ref().map(|relay| relay.session_config(session_id));
        let added = crate::terminal::added_servers(&self.added_mcp.lock().expect("added-mcp mutex"));
        if added.is_empty() {
            return bridge;
        }
        let mut config = bridge.unwrap_or_default();
        let servers = config.mcp_servers.get_or_insert_with(Default::default);
        for (name, server) in added {
            servers.entry(name).or_insert(server);
        }
        Some(config)
    }

    /// `session/resume` without items (history pages separately), with the
    /// terminal bridge when it rides — retried bare when muse refuses the
    /// bridge — then the sandbox profile matched to the stored mode.
    ///
    /// `folder` is where the host runs the session. A fork starts in its
    /// source's folder, whatever the host asked for (`session/fork` takes no
    /// folder), so one the host runs elsewhere — a branch in its own
    /// worktree — is moved there by its turns (docs/90 10.8).
    fn resume(&self, request_id: String, session_id: &str, cursor: Option<String>, metadata_only: bool, folder: Option<&str>) -> Result<Ack, ProviderError> {
        let client = self.client()?;
        let bare = SessionResumeParams {
            command_id: request_id,
            session_id: session_id.to_owned(),
            cursor,
            exclude_items: metadata_only.then_some(true),
            ..Default::default()
        };
        let forked = self.fork_configs.lock().expect("fork-configs mutex").get(session_id).cloned();
        let bridged = match forked.or_else(|| self.terminal_config(session_id)) {
            Some(config) if !self.refuses_resume_bridge.load(Ordering::Relaxed) => {
                SessionResumeParams { config: Some(config), ..bare.clone() }
            }
            _ => bare.clone(),
        };
        let result = match client.session_resume(&bridged) {
            Err(error) if bridged != bare && error.is_session_mcp_refused() => {
                self.refuses_resume_bridge.store(true, Ordering::Relaxed);
                client.session_resume(&bare)
            }
            // docs/90 10.5 (F-061): loaded with another config (a fork made
            // before its bridge could name it): attach bare, like the
            // refusal above, for this session only.
            Err(error) if bridged != bare && error.is_session_config_conflict() => client.session_resume(&bare),
            other => other,
        }
        .map_err(translate::transport_error)?;
        // The stored session, folded as `session/started` would carry it:
        // the header and the mode.
        self.fold_envelope(session_id, &result.session);
        if let Some(folder) = folder.filter(|_| result.session.forked_from.is_some()) {
            let mut folders = self.fork_folders.lock().expect("fork-folders mutex");
            match moved_folder(folder, result.session.workspace_root.as_deref()) {
                Some(folder) => folders.insert(session_id.to_owned(), folder),
                None => folders.remove(session_id),
            };
        }
        if let Err(text) = crate::modes::reconcile(&client, &result.session) {
            self.notice(session_id, text);
        }
        Ok(Ack::Session { session_id: result.session.session_id, title: result.session.title })
    }

    /// Fold a session object as the `session/started` that would carry it,
    /// and route what it moved.
    fn fold_envelope(&self, session_id: &str, session: &crate::client::schema::Session) {
        let Ok(envelope) = serde_json::to_value(session) else { return };
        let mut params = serde_json::json!({ "session": envelope });
        without_provenance(&mut params);
        self.route_produced(session_id, |fold| {
            fold.apply(MuseEvent::Notification {
                method: "session/started".into(),
                params,
                cursor: None,
                session_id: Some(session_id.to_owned()),
            })
        });
        // The envelope is the one word on whether a turn runs now: history
        // may hold a turn that never finished (a run cut off mid-turn), and
        // that is not work in progress. A turn the envelope names as active
        // is, whether or not its start is in what the view has seen.
        let running = matches!(session.status, crate::client::schema::SessionStatus::Running);
        if let Some(turn_id) = session.active_turn_id.clone().filter(|_| running) {
            let mut routed = self.routed.lock().expect("routed mutex");
            let event = ProviderEvent::TurnRunning { session_id: session_id.to_owned(), turn_id };
            route(&mut routed, &self.connection.0, session_id, vec![event], false);
        }
    }

    /// Put `text` on the session's banner.
    fn notice(&self, session_id: &str, text: String) {
        let mut routed = self.routed.lock().expect("routed mutex");
        route(&mut routed, &self.connection.0, session_id, vec![ProviderEvent::Notice { session_id: session_id.to_owned(), text }], false);
    }

    /// The pick lock for `session_id`.
    fn pick_lock(&self, session_id: &str) -> Arc<Mutex<()>> {
        Arc::clone(self.picks.lock().expect("picks mutex").entry(session_id.to_owned()).or_default())
    }

    fn dispatch(&self, lane: &MuseLane, command: Command) -> Result<Ack, ProviderError> {
        match command {
            Command::OpenSession { request_id, workspace, model, model_provider, mode, env: _ } => {
                // The session's id is minted here, from the request id
                // (`session/start` takes an exact identity), and the lane
                // binds before the start: nothing the start streams before
                // its answer is lost.
                let session_id = request_id.clone();
                lane.bind(&session_id);
                let client = self.client()?;
                let started = client
                    .session_start(&crate::client::schema::SessionStartParams {
                        // No mode, no pick: the host default stands.
                        permission_profile: mode.map(|mode| crate::fold::permission_profile(mode).to_owned()),
                        approval_mode: mode.map(crate::modes::wire_mode),
                        command_id: request_id,
                        config: self.terminal_config(&session_id),
                        model_id: model,
                        provider_id: model_provider,
                        session_id: Some(session_id.clone()),
                        workspace_root: workspace,
                        workspace_roots: None,
                    })
                    .map_err(translate::transport_error)?;
                // The answer carries the session `session/started` would: the
                // only report of a mode set at start (no `approvalModeChanged`
                // follows one).
                // The id is ours: an answer under another one is a session
                // this lane never asked for, and nothing keyed by the minted
                // id could follow it.
                if started.session.session_id != session_id {
                    return Err(ProviderError::Rejected {
                        reason: format!(
                            "the session started under another id ({}) than the one asked for ({session_id})",
                            started.session.session_id
                        ),
                    });
                }
                self.fold_envelope(&session_id, &started.session);
                Ok(Ack::Session { session_id, title: started.session.title })
            }
            // Muse histories always page in (`PageTranscript`), so a resume
            // only attaches: the answer's items would go unread.
            Command::ResumeSession { request_id, session_id, cursor, workspace, .. } => {
                lane.bind(&session_id);
                self.resume(request_id, &session_id, cursor, true, workspace.as_deref())
            }
            Command::ForkSession { request_id, session_id, through_turn, mode, .. } => {
                let client = self.client()?;
                // docs/90 10.5 (F-061): the bridge rides the fork itself — a
                // fork loaded bare refuses it on the resume after (-32030).
                // Muse mints the fork's id, so the bridge names this command's
                // id and the host aliases it to the fork's on the answer.
                let config = self.terminal_config(&request_id);
                let params = SessionForkParams {
                    command_id: request_id,
                    cut_point: through_turn.map(|last_turn_id| crate::client::schema::ForkCutPoint { last_turn_id }),
                    // The fork's history pages in once its lane resumes it,
                    // like every Muse attach: the answer's items go unread.
                    exclude_items: Some(true),
                    session_id: session_id.clone(),
                    config: config.clone(),
                };
                let forked = client.session_fork(&params).map_err(translate::transport_error)?;
                if let Some(config) = config {
                    self.fork_configs.lock().expect("fork-configs mutex").insert(forked.session.session_id.clone(), config);
                }
                // The fork keeps the parent's mode when it came back in
                // another: its profile follows the pick.
                if let (Some(mode), Some(held)) = (mode, crate::modes::session_mode(&forked.session)) {
                    if held != mode {
                        if let Err(error) = crate::modes::pick(&client, None, &forked.session.session_id, held, mode) {
                            self.notice(&session_id, error.to_string());
                        }
                    }
                }
                Ok(Ack::Session { session_id: forked.session.session_id, title: forked.session.title })
            }
            Command::SelectApprovalMode { request_id, session_id, mode } => {
                let lock = self.pick_lock(&session_id);
                let _one_at_a_time = lock.lock().expect("pick mutex");
                let from = self
                    .routed
                    .lock()
                    .expect("routed mutex")
                    .fold
                    .session(&session_id)
                    .map(|session| session.mode)
                    .unwrap_or(aui_protocol::PermissionMode::OnRequest);
                crate::modes::pick(&*self.client()?, Some(&request_id), &session_id, from, mode)?;
                Ok(Ack::Accepted)
            }
            Command::ListModels { session } => {
                let client = self.client()?;
                let result = client
                    .model_list(&ModelListParams { session_id: session })
                    .map_err(translate::transport_error)?;
                let mut catalog = self.catalog.lock().expect("catalog mutex");
                for row in &result.models {
                    catalog.insert(
                        row.model_id.clone(),
                        (row.profile_id.clone(), row.provider_id.clone(), row.display_label.clone()),
                    );
                }
                Ok(Ack::ModelCatalog { models: translate::model_summaries(&result.models), provider: result.provider_id })
            }
            Command::SelectModel { request_id, session_id, model, model_provider } => {
                let row = self.catalog.lock().expect("catalog mutex").get(&model).cloned();
                self.client()?
                    .session_set_model(&SessionSetModelParams {
                        command_id: request_id,
                        model: ModelSelection {
                            display_label: row.as_ref().map(|(_, _, label)| label.clone()),
                            model_id: model,
                            profile_id: row.as_ref().and_then(|(profile, _, _)| profile.clone()),
                            provider_id: model_provider.or(row.map(|(_, provider, _)| provider)),
                        },
                        session_id,
                    })
                    .map_err(translate::transport_error)?;
                Ok(Ack::Accepted)
            }
            Command::DecideApproval { request_id, session_id, approval, choice, stage_token, feedback } => {
                // The stage token is the fold's to know: a decision sent
                // without one takes the approval's current stage.
                let requirement = match stage_token.as_deref().and_then(crate::fold::parse_stage_token) {
                    Some(requirement) => Some(requirement),
                    None => self
                        .routed
                        .lock()
                        .expect("routed mutex")
                        .fold
                        .side(&session_id)
                        .and_then(|side| side.pending_approvals.get(&approval))
                        .map(|request| request.current_requirement_id.clone()),
                };
                let Some(requirement_id) = requirement else {
                    return Err(ProviderError::unknown_approval(&approval, "nothing pending under that id"));
                };
                let decided = self.client()?.approval_decide(&ApprovalDecideParams {
                    approval_id: approval.clone(),
                    choice_id: choice,
                    command_id: request_id,
                    feedback,
                    requirement_id,
                    session_id: session_id.clone(),
                });
                match decided {
                    Ok(_) => Ok(Ack::Accepted),
                    Err(error) => {
                        self.settle_lost_decision(&session_id, &approval, &error);
                        Err(translate::transport_error(error))
                    }
                }
            }
            Command::ListPending { session_id } => {
                let client = self.client()?;
                let pending = client
                    .approval_list_pending(&ApprovalListPendingParams { session_id: session_id.clone() })
                    .map_err(translate::transport_error)?;
                // The server never re-issues a request it already sent, so a
                // client that was away pulls; the fold dedupes what it saw.
                self.route_produced(&session_id, |fold| {
                    let mut deltas = Vec::new();
                    let mut refold = |method: &str, value: serde_json::Value| {
                        deltas.extend(fold.apply(MuseEvent::Notification {
                            method: method.to_owned(),
                            cursor: value.get("viewCursor").and_then(|v| v.as_str()).map(str::to_owned),
                            params: value,
                            session_id: Some(session_id.clone()),
                        }));
                    };
                    for approval in &pending.approvals {
                        if let Ok(value) = serde_json::to_value(approval) {
                            refold("approval/requested", value);
                        }
                    }
                    for request in &pending.user_inputs {
                        if let Ok(value) = serde_json::to_value(request) {
                            refold("userInput/requested", value);
                        }
                    }
                    deltas
                });
                Ok(Ack::PendingWork {
                    approvals: pending
                        .approvals
                        .iter()
                        .map(|approval| PendingApproval {
                            id: approval.approval_id.clone(),
                            session_id: approval.session_id.clone(),
                            headline: crate::approval_headline(approval),
                            stage_token: Some(crate::fold::stage_token(&approval.current_requirement_id)),
                        })
                        .collect(),
                    questions: pending
                        .user_inputs
                        .iter()
                        .map(|prompt| PendingQuestion {
                            id: prompt.user_input_id.clone(),
                            session_id: prompt.session_id.clone(),
                            headline: crate::question_headline(prompt),
                        })
                        .collect(),
                })
            }
            Command::PageTranscript { session_id, after, limit, backward } => {
                let page = self
                    .client()?
                    .view_page(&ViewPageParams {
                        anchor: None,
                        cursor: after,
                        direction: translate::page_direction(backward),
                        limit,
                        session_id: session_id.clone(),
                    })
                    .map_err(translate::transport_error)?;
                // The page's deltas travel the lane in fold order with the
                // live stream; the ack only says where the next page starts
                // (none once a page comes back empty).
                let next_cursor = if page.events.is_empty() { None } else { page.next_cursor.clone() };
                let failed = std::cell::RefCell::new(None);
                self.route_produced_then(
                    &session_id,
                    |fold| match translate::fold_page(fold, page) {
                        Ok((deltas, _)) => deltas,
                        Err(error) => {
                            *failed.borrow_mut() = Some(error);
                            Vec::new()
                        }
                    },
                    // After the page's deltas, in the same stream: what the
                    // caller pages on, so it never reads a page as drawn
                    // before it is.
                    || {
                        failed.borrow().is_none().then(|| ProviderEvent::TranscriptPaged {
                            session_id: session_id.clone(),
                            next_cursor: next_cursor.clone(),
                        })
                    },
                );
                let failed = failed.into_inner();
                if let Some(error) = failed {
                    return Err(error);
                }
                Ok(Ack::TranscriptPage { deltas: Vec::new(), next_cursor })
            }
            // The whole stored output, when no length is asked for: paged
            // in, decoded, capped at [`crate::output::FULL_OUTPUT_CAP`]; the
            // ack's `complete` is false when the cap cut it.
            Command::ReadStoredOutput { session_id, item, output, offset: 0, length: None } => {
                let (content, complete) = crate::output::read_whole(&*self.client()?, &session_id, &item, &output)?;
                Ok(Ack::StoredOutput { content, complete })
            }
            Command::ReadUsage => {
                let ack = translate::dispatch(&*self.client()?, self, Command::ReadUsage, None)?;
                if let Ack::Usage { report: Some(report) } = &ack {
                    *self.usage.lock().expect("usage mutex") = Some(report.clone());
                }
                Ok(ack)
            }
            other => {
                let session = command_session(&other);
                let client = self.client()?;
                let ack = translate::dispatch(&client, self, other, None)?;
                // A submission may have queued, a steer recorded its words:
                // the facts beside the transcript moved.
                if let Some(session) = session {
                    let mut routed = self.routed.lock().expect("routed mutex");
                    let Routed { fold, tracker, .. } = &mut *routed;
                    let facts = tracker.changed(fold, &session);
                    route(&mut routed, &self.connection.0, &session, facts, false);
                }
                Ok(ack)
            }
        }
    }

    /// An `approval/decide` that lost: someone else settled it (the error
    /// carries the winning resolution) or the server forgot it. Either way
    /// the card on screen is a lie and no `approval/resolved` will follow,
    /// so the fold settles it here.
    fn settle_lost_decision(&self, session_id: &str, approval: &str, error: &MuseError) {
        use crate::client::schema::ErrorKind;
        let resolution = match error.kind() {
            Some(ErrorKind::ApprovalAlreadyResolved) => match error {
                MuseError::Rpc(rpc) => rpc.data.as_ref().and_then(|data| data.resolution.clone()),
                _ => None,
            },
            Some(ErrorKind::ApprovalNotFound) => None,
            _ => return,
        };
        self.route_produced(session_id, |fold| fold.resolve_approval(session_id, approval, resolution));
    }
}

/// Deliver `events` for `session`: to its lane when one is bound, else
/// into the bounded waiting room. Row-level facts from
/// the live stream also go to the connection stream.
fn route(routed: &mut Routed, connection: &Sender<ProviderEvent>, session: &str, events: Vec<ProviderEvent>, live: bool) {
    for event in events {
        if live
            && matches!(
                event,
                ProviderEvent::TurnRunning { .. } | ProviderEvent::TurnSettled { .. } | ProviderEvent::StatusChanged { .. }
            )
        {
            let _ = connection.send(event.clone());
        }
        match routed.routes.get(session) {
            Some(tx) => {
                let _ = tx.send(event);
            }
            None => {
                if routed.orphans.len() >= ORPHAN_LIMIT {
                    routed.orphans.pop_front();
                }
                routed.orphans.push_back((session.to_owned(), event));
            }
        }
    }
}

/// The session a command acts on, when it names one.
fn command_session(command: &Command) -> Option<String> {
    match command {
        Command::SubmitInput { session_id, .. }
        | Command::SteerInput { session_id, .. }
        | Command::InterruptTurn { session_id, .. }
        | Command::ReclaimQueued { session_id, .. }
        | Command::CompactSession { session_id, .. }
        | Command::RunShell { session_id, .. } => Some(session_id.clone()),
        _ => None,
    }
}

/// One session riding a [`MuseHub`]: commands go to the shared child, and
/// the event stream carries only this session once it is bound.
pub struct MuseLane {
    core: Arc<Core>,
    session: Mutex<Option<String>>,
    tx: Sender<ProviderEvent>,
    rx: Receiver<ProviderEvent>,
    connected: bool,
}

impl MuseLane {
    fn bind(&self, session_id: &str) {
        let mut bound = self.session.lock().expect("session mutex");
        if bound.as_deref() == Some(session_id) {
            return;
        }
        if let Some(previous) = bound.replace(session_id.to_owned()) {
            self.core.unbind(&previous, &self.tx);
        }
        drop(bound);
        self.core.bind(session_id, &self.tx);
    }

    /// The session this lane follows, once an open, resume or fork bound it.
    pub fn session(&self) -> Option<String> {
        self.session.lock().expect("session mutex").clone()
    }

    /// The hub this lane rides.
    pub fn hub(&self) -> MuseHub {
        MuseHub { core: Arc::clone(&self.core) }
    }
}

impl ProviderAdapter for MuseLane {
    fn id(&self) -> ProviderId {
        ProviderId::Muse
    }

    /// The hub already shook hands; a lane only reports who answered. On a
    /// hub built over a client the caller spawned, the first lane's connect
    /// is the handshake.
    fn connect(&mut self, client: &ConnectInfo) -> Result<Handshake, ProviderError> {
        if self.connected {
            return Err(ProviderError::Rejected { reason: "already connected".into() });
        }
        let pending = self.core.pending.lock().expect("pending mutex").take();
        let handshake = match pending {
            Some(transport) => MuseHub { core: Arc::clone(&self.core) }.attach_shared(transport, client)?,
            None => MuseHub { core: Arc::clone(&self.core) }
                .handshake()
                .ok_or_else(|| ProviderError::Unavailable { reason: "Muse is not running".into() })?,
        };
        self.connected = true;
        Ok(handshake)
    }

    fn capabilities(&self) -> CapabilitySet {
        let link = self.core.link.lock().expect("link mutex").clone();
        let version = link.as_ref().map(|link| link.handshake.agent_version.clone());
        crate::caps::capabilities_for_link(
            version.as_deref().unwrap_or(crate::caps::MUSE_VERSION_FLOOR),
            link.as_ref().map(|link| link.user_shell),
        )
    }

    fn dispatch(&self, command: Command) -> Result<Ack, ProviderError> {
        self.core.dispatch(self, command)
    }

    fn events(&self) -> Receiver<ProviderEvent> {
        self.rx.clone()
    }

    /// Stop following: the session is unbound and may be evicted. The
    /// shared child stays — other sessions ride it.
    fn shutdown(&mut self) {
        if let Some(session) = self.session.lock().expect("session mutex").take() {
            self.core.unbind(&session, &self.tx);
        }
    }

    fn read_usage(&self) -> Option<provider::UsageReport> {
        self.core.usage.lock().expect("usage mutex").clone()
    }

    /// The shared child's last stderr lines (`muse serve`'s, for every
    /// lane on the hub).
    fn stderr_tail(&self) -> Vec<String> {
        let tail = self.hub().stderr_tail();
        let lines: Vec<String> = tail.lines().filter(|line| !line.trim().is_empty()).map(str::to_owned).collect();
        let start = lines.len().saturating_sub(provider::STDERR_TAIL_LINES);
        lines[start..].to_vec()
    }
}

impl Drop for MuseLane {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// The side state a test reads: what the hub would send a newly bound lane.
#[doc(hidden)]
pub fn side_of(hub: &MuseHub, session_id: &str) -> Option<SessionSide> {
    let routed = hub.core.routed.lock().expect("routed mutex");
    routed.fold.side(session_id).map(crate::fold::neutral_side)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// docs/90 2.4 (a): an approval for a Baaz tool the session's mode
    /// allows is decided by the host — `allow_once` goes out, and neither
    /// twin draws a card or taps the lane — while an act in Ask still
    /// reaches the person as a card and a tap.
    #[test]
    fn a_baaz_tool_the_mode_allows_is_answered_without_a_card() {
        let records = std::env::temp_dir().join(format!("provider-muse-host-answer-{}.jsonl", std::process::id()));
        let _ = std::fs::remove_file(&records);
        let puppet = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/model_list_puppet.py");
        let client = MuseClient::spawn(&crate::client::MuseConfig {
            program: puppet,
            trust_workspace: false,
            no_session_log: false,
            extra_args: vec!["--record".into(), records.to_string_lossy().into_owned()],
        })
        .expect("the puppet spawns — is python3 on PATH?");
        let hub = MuseHub::from_client(client);
        let mut lane = hub.lane();
        lane.connect(&ConnectInfo::new("baaz", "0.1.0")).expect("handshake");
        lane.bind("s-h");
        let notify = |method: &str, params: serde_json::Value| {
            hub.core.forward(MuseEvent::Notification { method: method.into(), params, cursor: None, session_id: Some("s-h".into()) });
        };
        let request = |id: &str, tool: &str, args: serde_json::Value| {
            serde_json::json!({
                "approvalId": id, "sessionId": "s-h", "itemId": id, "taskId": "t", "turnId": "u-1", "toolCallId": format!("c_{id}"),
                "toolName": tool, "rawArgs": args.to_string(), "judgeEscalated": false, "protectedWrite": false, "viewCursor": "v",
                "subject": {"kind": "toolAction"},
                "sourceRange": {"stream": {"kind": "session", "id": "s-h"}, "first": {"id": "r", "sequence": 1}, "last": {"id": "r", "sequence": 1}},
                "currentRequirementId": {"approvalId": id, "sourceIndex": 0},
                "availableChoices": [
                    {"choiceId": "allow_once", "label": "Allow once", "decision": "approved", "scope": "once"},
                    {"choiceId": "abort", "label": "Reject", "decision": "abort", "scope": "once", "acceptsFeedback": true}
                ]
            })
        };
        notify("session/approvalModeChanged", serde_json::json!({"mode": "promptUnmatched"}));
        while lane.rx.try_recv().is_ok() {}
        // A report through tool_search: the host's.
        let report = request("a-report", "mcp__baaz__tool_search", serde_json::json!({"call": "report", "arguments": {"result": "done"}}));
        hub.core.forward(MuseEvent::ServerRequest { id: serde_json::json!(90), method: "approval/request".into(), params: report.clone() });
        notify("approval/requested", report);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let decided = loop {
            let text = std::fs::read_to_string(&records).unwrap_or_default();
            if let Some(decide) = text.lines().filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok()).find(|r| r["method"] == "approval/decide") {
                break decide;
            }
            assert!(std::time::Instant::now() < deadline, "the host decided: {text}");
            std::thread::sleep(std::time::Duration::from_millis(20));
        };
        assert_eq!((decided["params"]["approvalId"].as_str(), decided["params"]["choiceId"].as_str()), (Some("a-report"), Some("allow_once")));
        let heard: Vec<ProviderEvent> = lane.rx.try_iter().collect();
        assert!(heard.is_empty(), "no card and no tap for the host's answer: {heard:?}");
        // An act in Ask: the person's card and tap.
        let act = request("a-act", "mcp__baaz__tool_run", serde_json::json!({"call": "terminal_send"}));
        hub.core.forward(MuseEvent::ServerRequest { id: serde_json::json!(91), method: "approval/request".into(), params: act });
        let heard: Vec<ProviderEvent> = lane.rx.try_iter().collect();
        assert!(heard.iter().any(|event| matches!(event, ProviderEvent::ApprovalRequested { approval_id, .. } if approval_id == "a-act")), "{heard:?}");
        assert!(heard.iter().any(|event| matches!(event, ProviderEvent::Deltas { .. })), "the card is drawn: {heard:?}");
        // docs/90 12.1: in Auto what Muse's judge escalated is the person's
        // too, an act or not.
        notify("session/approvalModeChanged", serde_json::json!({"mode": "onRequest"}));
        while lane.rx.try_recv().is_ok() {}
        for (id, tool, call) in [("a-judged", "mcp__baaz__tool_run", "terminal_run"), ("a-judged-read", "mcp__baaz__tool_search", "session_read")] {
            let mut escalated = request(id, tool, serde_json::json!({"call": call}));
            escalated["judgeEscalated"] = serde_json::json!(true);
            hub.core.forward(MuseEvent::ServerRequest { id: serde_json::json!(id), method: "approval/request".into(), params: escalated });
            let heard: Vec<ProviderEvent> = lane.rx.try_iter().collect();
            assert!(heard.iter().any(|event| matches!(event, ProviderEvent::ApprovalRequested { approval_id, .. } if approval_id == id)), "{id}: {heard:?}");
        }
        notify("approval/resolved", serde_json::json!({"approvalId": "a-report"}));
        assert!(!hub.core.routed.lock().expect("routed").answered.contains_key("a-report"), "a resolved answer is let go");
        hub.shutdown();
        let _ = std::fs::remove_file(&records);
    }

    /// docs/90 1.3 (F-023, F-046): a Muse session whose lane went — a
    /// switch away, an archive — and comes back on a new lane folds its
    /// history again in full: the same history items yield the same deltas
    /// the second time, and the session's model is drawn again, where the
    /// old fold copy deduped them to nothing.
    #[test]
    fn a_rebound_session_folds_its_history_again() {
        let puppet = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/model_list_puppet.py");
        let client = MuseClient::spawn(&crate::client::MuseConfig { program: puppet, trust_workspace: false, no_session_log: false, extra_args: Vec::new() })
            .expect("the puppet spawns — is python3 on PATH?");
        let hub = MuseHub::from_client(client);
        let history = |core: &Core| -> Vec<provider::Delta> {
            let mut routed = core.routed.lock().expect("routed mutex");
            let mut deltas = routed.fold.apply(MuseEvent::Notification {
                method: "session/started".into(),
                params: serde_json::json!({"session": {"sessionId": "s-m", "title": "Ferry", "status": "idle", "turnCount": 1, "model": "muse-pro-2", "createdAt": "2026-11-30T00:00:00Z", "updatedAt": "2026-11-30T00:00:00Z", "path": ""}}),
                cursor: None,
                session_id: Some("s-m".into()),
            });
            deltas.extend(routed.fold.apply(MuseEvent::Notification {
                method: "item/completed".into(),
                params: serde_json::json!({"item": {"itemId": "i-1", "turnId": "t-1", "kind": "toolCall", "status": "completed", "revision": 1, "tool": "shell", "commandText": "ls"}}),
                cursor: None,
                session_id: Some("s-m".into()),
            }));
            deltas
        };
        let first = hub.lane();
        first.bind("s-m");
        let drawn = history(&hub.core);
        assert!(!drawn.is_empty(), "the first lane draws the history");
        drop(first);
        assert!(hub.core.routed.lock().expect("routed").fold.session("s-m").is_none(), "the last lane's going drops the fold copy");
        let second = hub.lane();
        second.bind("s-m");
        let again = history(&hub.core);
        assert_eq!(again.len(), drawn.len(), "the second lane draws the same history: {again:?}");
        // A lane taking over a session another lane still follows keeps the
        // live copy (nothing is refolded under a running view).
        let third = hub.lane();
        third.bind("s-m");
        assert!(hub.core.routed.lock().expect("routed").fold.session("s-m").is_some(), "a takeover keeps the fold");
        drop((second, third));
        hub.shutdown();
    }

    /// docs/90 F-353: a worker's lane is let go when it reports, while its
    /// turn still runs. What the turn did after that is in the history the
    /// next lane pages in, so it is not handed over as well: the chat drew
    /// the whole turn twice, once before the message that began it.
    #[test]
    fn a_turn_that_ran_on_with_no_lane_is_drawn_once() {
        let puppet = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/model_list_puppet.py");
        let client = MuseClient::spawn(&crate::client::MuseConfig { program: puppet, trust_workspace: false, no_session_log: false, extra_args: Vec::new() })
            .expect("the puppet spawns — is python3 on PATH?");
        let hub = MuseHub::from_client(client);
        let words = |core: &Core| {
            core.route_produced("s-m", |fold| {
                let mut deltas = fold.apply(MuseEvent::Notification {
                    method: "session/started".into(),
                    params: serde_json::json!({"session": {"sessionId": "s-m", "title": "Prices", "status": "idle", "turnCount": 1, "createdAt": "2026-12-04T00:00:00Z", "updatedAt": "2026-12-04T00:00:00Z", "path": ""}}),
                    cursor: None,
                    session_id: Some("s-m".into()),
                });
                deltas.extend(fold.apply(MuseEvent::Notification {
                    method: "item/completed".into(),
                    params: serde_json::json!({"item": {"itemId": "i-1", "turnId": "t-1", "kind": "agentMessage", "status": "completed", "revision": 1, "text": "Reported."}}),
                    cursor: None,
                    session_id: Some("s-m".into()),
                }));
                deltas
            })
        };
        let begun = |lane: &MuseLane| {
            let mut begun = 0;
            while let Ok(event) = lane.events().try_recv() {
                let ProviderEvent::Deltas { deltas, .. } = event else { continue };
                begun += deltas.iter().filter(|delta| matches!(delta, provider::Delta::TurnStarted { .. })).count();
            }
            begun
        };
        let worker = hub.lane();
        worker.bind("s-m");
        drop(worker);
        words(&hub.core);
        assert!(hub.core.routed.lock().expect("routed").orphans.iter().any(|(session, _)| session == "s-m"), "the last words wait");
        let opened = hub.lane();
        opened.bind("s-m");
        assert_eq!(begun(&opened), 0, "what ran on with no lane is the page's to draw");
        words(&hub.core);
        assert_eq!(begun(&opened), 1, "the page draws the turn, once");
        drop(opened);
        hub.shutdown();
    }

    /// THE QUIT KILL (docs/81 B PM-12). A command still holds the client
    /// (a clone of the link's `Arc`) when the hub hangs up: the child is
    /// killed anyway — `Arc::try_unwrap` used to fail silently here and
    /// leave it running — and the hub never respawns after.
    #[test]
    fn shutdown_kills_the_child_while_a_command_still_holds_it() {
        let puppet = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/model_list_puppet.py");
        let client = MuseClient::spawn(&crate::client::MuseConfig {
            program: puppet,
            trust_workspace: false,
            no_session_log: false,
            extra_args: Vec::new(),
        })
        .expect("the puppet spawns — is python3 on PATH?");
        let child = provider::runtime::Identity::of(client.pid() as i32).expect("the puppet runs");
        let hub = MuseHub::from_client(client);
        let mut lane = hub.lane();
        lane.connect(&ConnectInfo::new("baaz", "0.1.0")).expect("handshake");
        let held = hub.client().expect("the link");
        hub.shutdown();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while child.is_alive() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(!child.is_alive(), "the child went although a command held the client");
        assert!(hub.reconnect().is_err(), "a hung-up hub never respawns");
        drop(held);
    }
}
