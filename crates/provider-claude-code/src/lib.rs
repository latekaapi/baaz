//! `provider-claude-code` — the Claude Code CLI implementation of the
//! provider seam.
//!
//! Neutral [`Command`]s in, `claude` argv on a pipe, neutral [`Ack`]s and
//! [`ProviderEvent`]s out. Every wire spelling (frame shapes, flags, slug
//! transform) lives in this crate; nothing outside it names one.
//!
//! Honest limits (see the report): the gate reads five recorded files. This
//! adapter has never run against a live CLI in this task — no turn was ever
//! steered or interrupted, `--fork-session` and sub-agent forwarding were
//! read off `--help`, the `<cwd-slug>` transform was observed on one
//! directory, and no Baaz UI has ever rendered one of these frames.

#![deny(missing_docs)]
#![deny(rustdoc::broken_intra_doc_links)]

pub mod account;
pub mod argv;
pub mod hook;
pub mod auth_status;
pub mod caps;
pub mod child;
pub mod controls;
pub mod fold;
pub mod frame;
pub mod history;
pub mod home;
pub mod model_menu;
pub mod registry;
pub mod terminal;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
#[cfg(test)]
use std::time::Instant;

use aui_protocol::PermissionMode;
#[cfg(test)]
use aui_protocol::Delta;
use crossbeam_channel::{unbounded, Receiver, Sender};
use provider::{
    ControlNoticeKind,
    Ack, CapabilitySet, Command, ConnectInfo, Handshake, ModelSummary, PendingApproval,
    ProviderAdapter, ProviderError, ProviderEvent, ProviderId,
};

pub use caps::{capabilities, claude_version_supported, CLAUDE_VERSION_FLOOR};

use argv::SessionLaunch;
use child::RunningChild;
use controls::{ControlHub, PendingControl, PendingControlKind, ReadOnlyLayer};
use fold::{ClaudeFold, UnknownControlRequest};
use frame::ApprovalRequest;

pub use controls::{
    CONTROL_CONFIRM_TIMEOUT, MCP_LAYER_HOLD, MCP_WILDCARD_DENY, PLAN_PERMISSION_MODE,
    apply_effort_control_request, apply_mode_control_request, initialize_control_request,
    interrupt_control_request, reset_effort_control_request, set_model_control_request,
    set_permission_mode_control_request, set_plan_mode_control_request,
};

/// One claimed answer: the request is already out of its queue, so this
/// value is the only right to answer it. Exactly one claimant can hold
/// it, which is what keeps two concurrent decisions from writing two
/// `control_response` lines for one `request_id`.
#[derive(Debug)]
enum ClaimedApproval {
    /// A `can_use_tool` request plus its minted answer line.
    Known(ApprovalRequest, String),
    /// An unknown-subtype request plus its minted answer line.
    Unknown(UnknownControlRequest, String),
}

impl ClaimedApproval {
    /// The minted `control_response` line to write to the child.
    fn line(&self) -> &str {
        match self {
            ClaimedApproval::Known(_, line) | ClaimedApproval::Unknown(_, line) => line,
        }
    }
}

/// The Claude Code implementation: neutral commands in, one long-lived
/// `claude` child per session, neutral acks and events out.
///
/// The event pump is the same decode-and-fold the fixture tests exercise
/// ([`fold::pump_reader`]), sharing the fold under a mutex so `ReadAccount`
/// sees the live meter.
pub struct ClaudeCodeAdapter {
    program: String,
    tx: Sender<ProviderEvent>,
    rx: Receiver<ProviderEvent>,
    fold: Arc<Mutex<ClaudeFold>>,
    child: Mutex<Option<Arc<RunningChild>>>,
    /// The confirmation hub: pending host control requests, matched by
    /// `request_id` when the child's answers arrive on the pump. The pump
    /// holds the same [`Arc`], so confirmation runs on arrival — never on
    /// the next dispatch.
    hub: Arc<ControlHub>,
    /// Host→child control `request_id` sequence (`baaz-ctl-…`), shared by
    /// `initialize`, `set_model` and `apply_flag_settings` alike.
    control_seq: Mutex<u64>,
    /// Every host→child control line addressed, in order, with or without
    /// a child: what tests read. Test builds only — the shipped app keeps
    /// no copy of what it sent.
    #[cfg(test)]
    sent_control: Mutex<Vec<String>>,
    workspace: Mutex<Option<PathBuf>>,
    /// The session's `OpenSession.env` (or `ResumeSession.env`): every
    /// child this lane spawns (the open or resume, and each relaunch)
    /// starts with it.
    session_env: Mutex<Vec<(String, String)>>,
    /// Retained by this lane while its branch has no saved transcript to resume.
    branch_source: Mutex<Option<provider::ForkSource>>,
    home_override: Option<PathBuf>,
    config_override: Mutex<Option<PathBuf>>,
    connected: Mutex<bool>,
    version: Mutex<Option<String>>,
    /// Where the terminal relay lives, set by the host before the session
    /// commands run: the bridge binary, the socket to point it at, and the
    /// directory (`<support_dir>/mcp`) its per-session config files land
    /// in. `None` means no relay: sessions spawn with no `--mcp-config`
    /// file (but still with `--strict-mcp-config` below).
    terminal: Mutex<Option<TerminalRelay>>,
    /// Whether the session may inherit the owner's own MCP servers and
    /// connectors: the Settings › MCP "Use my own MCP servers"
    /// switch (`Layout.use_own_mcp.claude_code`), set by the host before
    /// the session commands run. Off means `--strict-mcp-config` on every
    /// launch (the default); on means the flag is stripped while the
    /// bridge config still rides when a relay is set, and the person's own
    /// servers ride beside it ([`Self::set_owner_mcp_source`]). Applies to
    /// sessions started after the change.
    use_own_mcp: Mutex<bool>,
    /// The account bills by API key: its children ask for
    /// the one-hour prompt cache a subscription already has.
    bills_by_key: Mutex<bool>,
    /// The person's `~/.claude.json`, read (never written) at each launch
    /// while [`Self::use_own_mcp`] is on: Claude Code runs under Baaz's own
    /// `CLAUDE_CONFIG_DIR`, whose `.claude.json` is not that file, so the
    /// servers `claude mcp add` put there reach the session only as a
    /// second `--mcp-config`. `None` (tests, and any adapter
    /// the factory did not set up) reads nothing.
    owner_mcp_source: Mutex<Option<PathBuf>>,
    /// The servers the person added in Baaz (docs/90 4.6), set by the
    /// host before the session commands run. Every spawn carries them as one more `--mcp-config` file read through a private descriptor at spawn.
    /// Empty adds nothing.
    added_mcp: Mutex<provider::added_mcp::AddedMcp>,
    /// How long Stop waits for the child to close the turn after the
    /// `interrupt` control request before ending the child instead
    /// ([`INTERRUPT_GRACE`]; tests shorten it).
    interrupt_grace: std::time::Duration,
}

/// How long Stop waits for the child to close its turn after the
/// `interrupt` control request. Past it, Stop ends the child, marks the turn
/// interrupted and leaves the session to resume on the next send: Stop
/// always stops, whether or not this CLI honours the request.
pub use provider::runtime::deadlines::TURN_SETTLE as INTERRUPT_GRACE;

/// Where the terminal relay lives: the bridge to spawn and the socket to
/// point it at, plus where its per-session MCP config files land.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TerminalRelay {
    /// Absolute path of the `mcp-bridge` binary beside the running baaz
    /// binary (or inside the app bundle next to it).
    pub bridge: PathBuf,
    /// `<support_dir>/run/terminal-<pid>.sock`: what the bridge's
    /// `--socket` names.
    pub socket: PathBuf,
    /// `<support_dir>/mcp`: the directory each session's `--mcp-config`
    /// file is written into.
    pub config_dir: PathBuf,
}

impl ClaudeCodeAdapter {
    /// Hold the CLI `program` (usually `claude`). Spawning stays in
    /// [`ProviderAdapter::connect`] and the session commands; tests never
    /// spawn — every test runs offline against the checked-in fixtures.
    pub fn new(program: &str) -> Self {
        let (tx, rx) = unbounded();
        // The stream fold: live wall-clock readings for tool starts and
        // turn starts, so the transcript's live rows tick for real.
        // Stored history folds through a fresh replay fold instead
        // (see `stored_history`), keeping its filed zeros.
        let fold = Arc::new(Mutex::new({
            let mut fold = ClaudeFold::new();
            fold.set_live(true);
            fold
        }));
        let hub = Arc::new(ControlHub::new(Arc::clone(&fold), tx.clone()));
        Self {
            program: program.into(),
            tx,
            rx,
            fold,
            child: Mutex::new(None),
            hub,
            control_seq: Mutex::new(1),
            #[cfg(test)]
            sent_control: Mutex::new(Vec::new()),
            workspace: Mutex::new(None),
            session_env: Mutex::new(Vec::new()),
            branch_source: Mutex::new(None),
            home_override: None,
            config_override: Mutex::new(None),
            connected: Mutex::new(false),
            version: Mutex::new(None),
            terminal: Mutex::new(None),
            use_own_mcp: Mutex::new(false),
            bills_by_key: Mutex::new(false),
            owner_mcp_source: Mutex::new(None),
            added_mcp: Mutex::new(provider::added_mcp::AddedMcp::default()),
            interrupt_grace: INTERRUPT_GRACE,
        }
    }

    /// Point the terminal relay at the bridge, socket and config directory
    /// before the session commands run. Every open, resume, fork and
    /// effort-swap relaunch then writes its per-session MCP config and
    /// spawns with `--mcp-config <path> --strict-mcp-config` (strict
    /// unless [`Self::set_use_own_mcp`] opted the session into the
    /// owner's own servers).
    pub fn set_terminal_relay(&self, relay: TerminalRelay) {
        *self.terminal.lock().expect("terminal mutex") = Some(relay);
    }

    /// Whether the account bills by API key, as the app's last sign-in
    /// probe read it.
    pub fn set_bills_by_key(&self, bills_by_key: bool) {
        *self.bills_by_key.lock().expect("bills mutex") = bills_by_key;
    }

    /// Let the session inherit the owner's own MCP servers and
    /// connectors: the Settings › MCP "Use my own MCP servers"
    /// switch. When on, launches strip `--strict-mcp-config` (the bridge
    /// config still rides when a relay is set) and carry the person's own
    /// servers ([`Self::set_owner_mcp_source`]). Off by default.
    pub fn set_use_own_mcp(&self, use_own: bool) {
        *self.use_own_mcp.lock().expect("use-own-mcp mutex") = use_own;
    }

    /// Where the person's own servers are read from while the opt-in is
    /// on: their `~/.claude.json` (the factory passes it; read only, never
    /// written). `None` reads nothing.
    pub fn set_owner_mcp_source(&self, path: Option<PathBuf>) {
        *self.owner_mcp_source.lock().expect("owner-mcp mutex") = path;
    }

    /// The servers the person added in Baaz (docs/90 4.6): every spawn
    /// after this carries them ([`Self::with_added_mcp`]).
    pub fn set_added_mcp(&self, added: provider::added_mcp::AddedMcp) {
        *self.added_mcp.lock().expect("added-mcp mutex") = added;
    }

    /// Carry the added servers onto `launch` (docs/90 4.6): their file,
    /// `<session>-added.json` beside the bridge's (the relay's directory,
    /// else `mcp/` in Baaz's Claude home), as one more `--mcp-config` —
    /// it loads under `--strict-mcp-config` too. The named file contains references. At spawn
    /// the provider reads this launch's resolved configuration from a private
    /// descriptor, so its tool shells inherit no credential carriers.
    fn with_added_mcp(&self, mut launch: SessionLaunch) -> SessionLaunch {
        let added = self.added_mcp.lock().expect("added-mcp mutex").clone();
        if let Some((old_path, _)) = launch.added_mcp.take() {
            if let Some(at) = launch.argv.windows(2).position(|pair| pair[0] == "--mcp-config" && pair[1] == old_path) {
                launch.argv.drain(at..at + 2);
            }
        }
        if added.is_empty() {
            return launch;
        }
        let dir = match self.terminal.lock().expect("terminal mutex").as_ref() {
            Some(relay) => relay.config_dir.clone(),
            None => self.resolved_config_dir().join("mcp"),
        };
        let path = terminal::added_mcp_config_path(&dir, &launch.session_id);
        let path_text = path.to_string_lossy().into_owned();
        if !launch.argv.contains(&path_text) {
            match terminal::write_added_mcp_config(&dir, &launch.session_id, &added) {
                Ok(_) => {
                    launch.argv.push("--mcp-config".into());
                    launch.argv.push(path_text.clone());
                }
                Err(error) => {
                    eprintln!("baaz: could not pass the MCP servers added in Baaz to Claude Code: {error}");
                    return launch;
                }
            }
        }
        launch.added_mcp = Some((path_text, added));
        launch
    }

    /// Apply the opt-in to a built launch: when the switch is on, strip
    /// `--strict-mcp-config` and add the person's own servers
    /// ([`Self::with_own_mcp`]); else leave the launch as built (strict on
    /// every launch — see [`argv`]).
    fn apply_use_own_mcp(&self, launch: SessionLaunch) -> SessionLaunch {
        if *self.use_own_mcp.lock().expect("use-own-mcp mutex") {
            self.with_own_mcp(argv::without_strict_mcp(launch))
        } else {
            launch
        }
    }

    /// Add the person's own servers to an opted-in `launch` as a second
    /// `--mcp-config`: user scope plus the launch folder's
    /// local scope from their `~/.claude.json`
    /// ([`terminal::own_mcp_servers`]), written fresh beside the bridge's
    /// config (the relay's directory, else `mcp/` in Baaz's Claude home).
    /// Nothing to add — no source, an unreadable file, no servers, nowhere
    /// to write — leaves the launch as it is; a launch already carrying
    /// the file keeps it once. Best-effort: a failed write is said on
    /// stderr and the session still starts.
    fn with_own_mcp(&self, mut launch: SessionLaunch) -> SessionLaunch {
        let Some(source) = self.owner_mcp_source.lock().expect("owner-mcp mutex").clone() else {
            return launch;
        };
        let dir = match self.terminal.lock().expect("terminal mutex").as_ref() {
            Some(relay) => Some(relay.config_dir.clone()),
            None => self.config_override.lock().expect("config mutex").as_ref().map(|home| home.join("mcp")),
        };
        let Some(dir) = dir else { return launch };
        let path = terminal::own_mcp_config_path(&dir, &launch.session_id);
        let path_text = path.to_string_lossy().into_owned();
        if launch.argv.contains(&path_text) {
            return launch;
        }
        let Ok(text) = std::fs::read_to_string(&source) else { return launch };
        let workspace = launch
            .cwd
            .clone()
            .or_else(|| self.workspace.lock().expect("workspace mutex").as_ref().map(|path| path.to_string_lossy().into_owned()));
        let servers = terminal::own_mcp_servers(&text, workspace.as_deref());
        if servers.is_empty() {
            return launch;
        }
        match terminal::write_own_mcp_config(&dir, &launch.session_id, &servers) {
            Ok(path) => {
                launch.argv.push("--mcp-config".into());
                launch.argv.push(path.to_string_lossy().into_owned());
            }
            Err(error) => eprintln!("baaz: could not pass your own MCP servers to Claude Code: {error}"),
        }
        launch
    }

    /// The `--mcp-config` path for `session_id`, writing its file first —
    /// or `None` when no relay is set. A session without a relay spawns
    /// exactly today's argv.
    fn mcp_config_for(&self, session_id: &str) -> Result<Option<String>, ProviderError> {
        let Some(relay) = self.terminal.lock().expect("terminal mutex").clone() else {
            return Ok(None);
        };
        let path = terminal::write_mcp_config(&relay.config_dir, session_id, &relay.bridge, &relay.socket)
            .map_err(|error| ProviderError::Unavailable {
                reason: format!("could not write the terminal MCP config: {error}"),
            })?;
        Ok(Some(path.to_string_lossy().into_owned()))
    }

    /// The open launch for `request_id`: the caller-chosen session id plus
    /// the terminal relay's config file, when one is set — and
    /// `--strict-mcp-config` on every launch, relay or not (Z5), unless
    /// the opt-in stripped it. Pure apart from that one file write — no
    /// spawn — so tests drive this without a CLI.
    pub fn launch_for_open(
        &self,
        request_id: &str,
        workspace: Option<&str>,
        model: Option<&str>,
    ) -> Result<SessionLaunch, ProviderError> {
        let mcp = self.mcp_config_for(request_id)?;
        Ok(self.apply_use_own_mcp(argv::argv_for_open(
            request_id,
            workspace,
            model,
            mcp.as_deref(),
            None,
        )))
    }

    /// The resume launch for a stored `session_id`, with the relay's
    /// config file when one is set and strict unless opted in. No spawn —
    /// see [`Self::launch_for_open`].
    pub fn launch_for_resume(&self, session_id: &str) -> Result<SessionLaunch, ProviderError> {
        let mcp = self.mcp_config_for(session_id)?;
        Ok(self.apply_use_own_mcp(argv::argv_for_resume(session_id, None, mcp.as_deref(), None)))
    }

    /// The fork launch branching `session_id` into `request_id`, with the
    /// relay's config file (for the NEW session) when one is set and
    /// strict unless opted in. No spawn.
    pub fn launch_for_fork(
        &self,
        request_id: &str,
        session_id: &str,
    ) -> Result<SessionLaunch, ProviderError> {
        let mcp = self.mcp_config_for(request_id)?;
        Ok(self
            .apply_use_own_mcp(argv::argv_for_fork(request_id, session_id, None, mcp.as_deref(), None)))
    }

    /// Carry the relay onto an effort-swap `launch`: the swap relaunches
    /// with `--resume`, and the resumed child must see the same bridge the
    /// old one did. A launch that already carries `--mcp-config` (every
    /// relayed [`Self::launch_for_open`] one does) keeps its file — the
    /// file is written once per session, not once per swap — but still
    /// gains (or, opted in, loses) `--strict-mcp-config` and, opted in,
    /// the person's own servers' file, so a swap never silently widens or
    /// narrows what the session may see. The person's file is not the
    /// bridge's: a launch carrying only it still gains the bridge.
    fn with_mcp_config(&self, mut launch: SessionLaunch) -> Result<SessionLaunch, ProviderError> {
        let use_own = *self.use_own_mcp.lock().expect("use-own-mcp mutex");
        let has_bridge = launch.argv.windows(2).any(|pair| {
            pair[0] == "--mcp-config" && !pair[1].ends_with("-own.json") && !pair[1].ends_with(terminal::ADDED_SUFFIX)
        });
        if !has_bridge {
            if let Some(path) = self.mcp_config_for(&launch.session_id.clone())? {
                launch.argv.push("--mcp-config".into());
                launch.argv.push(path);
            }
        }
        let has_strict = launch.argv.iter().any(|arg| arg == "--strict-mcp-config");
        if use_own && has_strict {
            launch = argv::without_strict_mcp(launch);
        } else if !use_own && !has_strict {
            launch.argv.push("--strict-mcp-config".into());
        }
        if use_own {
            launch = self.with_own_mcp(launch);
        }
        Ok(launch)
    }

    /// Mint a host→child control `request_id`. One sequence for every
    /// subtype — the child joins answers by id, never by kind.
    fn next_control_id(&self) -> String {
        let mut seq = self.control_seq.lock().expect("control sequence mutex");
        let id = format!("baaz-ctl-{}", *seq);
        *seq += 1;
        id
    }

    fn write_session_line(&self, line: &str) -> Result<(), ProviderError> {
        let writer = self.hub.current_writer().ok_or_else(|| ProviderError::Unavailable {
            reason: "no session child is running".into(),
        })?;
        writer.write_line_within(line, provider::runtime::deadlines::CONTROL).map_err(|error|
            ProviderError::Unavailable { reason: format!("the session child is unreachable: {error}") })
    }

    /// Address one host→child control request: written when a child runs
    /// (recorded in test builds), and TRACKED from the send until the child's
    /// answer confirms or refuses it (see [`ControlHub`]). With no child
    /// there is nothing to deliver to, so the line is recorded but not
    /// delivered — an admission the child never saw, matching
    /// `SelectModel`'s offline-capable contract — and still tracked, so a
    /// silence past the timeout refuses loudly rather than posing as
    /// applied. A delivery failure untracks at once: no answer can arrive
    /// for a line the child never took.
    fn send_control(&self, line: &str, pending: PendingControl) -> Result<(), ProviderError> {
        let request_id = pending.request_id.clone();
        let queued = self.queue_control(line, pending, provider::runtime::deadlines::CONTROL);
        self.control_written(&request_id, queued)
    }

    fn queue_control(&self, line: &str, pending: PendingControl, limit: std::time::Duration) -> Option<provider::runtime::PendingWrite> {
        #[cfg(test)]
        self.sent_control.lock().expect("sent control mutex").push(line.to_owned());
        self.hub.track(pending);
        self.hub.current_writer().map(|writer| writer.enqueue_with_deadline(line.to_owned(), limit))
    }

    fn control_written(&self, request_id: &str, queued: Option<provider::runtime::PendingWrite>) -> Result<(), ProviderError> {
        let delivered = queued.map_or(Ok(()), |line| line.wait()).map_err(|error| ProviderError::Unavailable {
            reason: format!("the session child is unreachable: {error}"),
        });
        if delivered.is_err() {
            self.hub.untrack(request_id);
        }
        delivered
    }

    /// The `initialize` line for a freshly spawned child: the answer
    /// restates the model catalog, which the adapter keeps for `ListModels`
    /// once it confirms the reply matches this line's `request_id`.
    /// Best-effort after a spawn — a child whose stdin is already broken
    /// still opened, and `ListModels` refuses honestly until an answer
    /// lands.
    fn send_initialize(&self) {
        let request_id = self.next_control_id();
        let pending = PendingControl::new(PendingControlKind::Initialize, request_id.clone());
        let _ = self.send_control(&initialize_control_request(&request_id), pending);
        // The plan's limits before the first turn: the
        // `rate_limit_event` only comes with a turn.
        let usage_id = self.next_control_id();
        let line = controls::control_request(&usage_id, serde_json::json!({"subtype": "get_usage", "skip_behaviors": true}));
        self.fold.lock().expect("fold mutex").note_usage_asked();
        let _ = self.send_control(&line, PendingControl::new(PendingControlKind::GetUsage, usage_id));
        // The owner's MCP servers, for the Read-only layer's MCP denies.
        self.hub.query_mcp_status();
    }

    fn select_model(&self, session_id: &str, model: String) -> Result<Ack, ProviderError> {
        self.check_session(session_id)?;
        let previous = self.hub.settings().model.replace(model.clone());
        let previous_fold = {
            let mut fold = self.fold.lock().expect("fold mutex");
            let previous = fold.model().map(str::to_owned);
            fold.set_model(&model);
            previous
        };
        let id = self.next_control_id();
        let pending = PendingControl::new(PendingControlKind::SetModel {
            wanted: model.clone(),
            previous: previous.clone(),
            previous_fold: previous_fold.clone(),
        }, id.clone());
        if let Err(error) = self.send_control(&set_model_control_request(&id, &model), pending) {
            self.hub.restore_model(None, previous, previous_fold.as_deref());
            return Err(error);
        }
        // Auto is re-checked when the child confirms the switch.
        Ok(Ack::Accepted)
    }

    /// A switch onto a model the catalog says has no auto mode, made while
    /// the session is in Auto, asks the child into its asking mode and says
    /// why. The CLI accepts such a `set_model` and keeps reporting `auto`
    /// (sonnet in auto → `set_model{haiku}` answered
    /// success, the next `initialize` still said `auto`, and
    /// `set_permission_mode{auto}` then failed with "auto mode unavailable
    /// for this model"), so without this the chip would claim a mode the
    /// model cannot run. The chip moves only on the mode the child reports
    /// back, as for any pick.
    ///
    /// Runs on the child's CONFIRMED switch (see
    /// [`ControlHub::take_confirmed_model`]), never on the pick: a refused
    /// `set_model` leaves the session on a model that has Auto. A pick
    /// into Auto still waiting on its relaunch (out of a launched
    /// Read-only) becomes a relaunch into Ask instead — the chip moves
    /// with it, as it moved for the pick.
    ///
    /// A mode other than Auto requested since (the host falls back to Ask
    /// on the pick itself, before the child confirms) stands: nothing more
    /// is sent and no second banner shows.
    fn leave_auto_if_unsupported(&self, model: &str) {
        let requested = self.hub.settings().requested_mode;
        if requested.is_some_and(|mode| mode != PermissionMode::OnRequest) {
            return;
        }
        let (in_auto, row) = {
            let fold = self.fold.lock().expect("fold mutex");
            (fold.permission_mode() == Some(PermissionMode::OnRequest), fold.catalog_row(model).cloned())
        };
        if !in_auto || !argv::model_lacks_auto(model, row.as_ref()) {
            return;
        }
        let text = auto_fallback_text(model, row.as_ref());
        let converted = {
            let mut settings = self.hub.settings();
            let auto_due = settings.mode_relaunch_due == Some(PermissionMode::OnRequest);
            if auto_due {
                settings.mode_relaunch_due = Some(PermissionMode::PromptUnmatched);
            }
            auto_due
        };
        if converted {
            let session_id = self.hub.settings().session_id.clone();
            let moved = self.fold.lock().expect("fold mutex").note_permission_mode(PermissionMode::PromptUnmatched);
            if let (Some(session_id), true) = (session_id, moved) {
                let _ = self.tx.send(ProviderEvent::ApprovalModeChanged {
                    session_id,
                    mode: PermissionMode::PromptUnmatched,
                });
            }
            self.hub.emit_control_notice(ControlNoticeKind::LeftAuto, text);
            return;
        }
        if self.send_set_permission_mode(PermissionMode::PromptUnmatched).is_ok() {
            self.hub.emit_control_notice(ControlNoticeKind::LeftAuto, text);
        }
    }

    /// A launch asking for Auto on a model that cannot run it (see
    /// [`argv::model_lacks_auto`]) launches in Ask instead — the mode the
    /// switch onto that model would have fallen back to live — and hands
    /// back the notice saying so, emitted once the child is noted. The
    /// effective model is the launch's `--model`, else the session's
    /// recorded pick. Every other launch is returned as built. Pure apart
    /// from recording Ask as the requested mode.
    fn launch_off_unsupported_auto(&self, launch: SessionLaunch) -> (SessionLaunch, Option<String>) {
        if launch.permission_mode != Some(PermissionMode::OnRequest) {
            return (launch, None);
        }
        let Some(model) = launch.model.clone().or_else(|| self.hub.settings().model.clone()) else {
            return (launch, None);
        };
        let text = {
            let fold = self.fold.lock().expect("fold mutex");
            let row = fold.catalog_row(&model);
            argv::model_lacks_auto(&model, row).then(|| auto_fallback_text(&model, row))
        };
        let Some(text) = text else { return (launch, None) };
        self.hub.settings().requested_mode = Some(PermissionMode::PromptUnmatched);
        (argv::with_permission_mode(launch, Some(PermissionMode::PromptUnmatched)), Some(text))
    }

    /// Set or clear a live effort override with one control request.
    fn send_effort(&self, wanted: Option<&str>, previous: Option<String>) -> Result<(), ProviderError> {
        let id = self.next_control_id();
        let line = controls::effort_control_request(&id, wanted);
        let pending = PendingControl::new(PendingControlKind::ApplyEffort {
            wanted: wanted.map(str::to_owned),
            previous,
        }, id);
        self.send_control(&line, pending)
    }

    fn select_approval_mode(&self, session_id: String, mode: PermissionMode) -> Result<Ack, ProviderError> {
        self.check_session(&session_id)?;
        let (layer, relaunch) = {
            let mut settings = self.hub.settings();
            settings.requested_mode = Some(mode);
            let layer = settings.read_only_layer;
            let relaunch = mode == PermissionMode::AllowAll && !settings.bypass_capable
                || layer == ReadOnlyLayer::Launched && mode != PermissionMode::DenyUnmatched;
            if relaunch {
                settings.mode_relaunch_due = Some(mode);
            }
            (layer, relaunch)
        };
        if relaunch {
            if self.fold.lock().expect("fold mutex").note_permission_mode(mode) {
                let _ = self.tx.send(ProviderEvent::ApprovalModeChanged { session_id, mode });
            }
            return Ok(Ack::FromNextTurn);
        }
        let wanted = ReadOnlyLayer::Live(mode);
        if layer != ReadOnlyLayer::Launched && layer.applied() != wanted.applied() {
            self.send_mode_layer(mode)?;
            self.hub.settings().read_only_layer =
                if mode == PermissionMode::PromptUnmatched { ReadOnlyLayer::Off } else { wanted };
        }
        self.hub.settings().mode_relaunch_due = None;
        self.send_set_permission_mode(mode)?;
        Ok(Ack::Accepted)
    }

    /// The `set_permission_mode` line for the live child. The chip does not
    /// move here: the child's answer and `status` frame report the mode,
    /// and a refusal banners its reason.
    fn send_set_permission_mode(&self, mode: PermissionMode) -> Result<(), ProviderError> {
        let request_id = self.next_control_id();
        let pending = PendingControl::new(PendingControlKind::SetPermissionMode(mode), request_id.clone());
        self.send_control(&set_permission_mode_control_request(&request_id, mode), pending)
    }

    /// The `set_permission_mode` line turning plan mode on (`plan`) or off
    /// (back to `back`, the mode the session was in).
    fn send_set_plan_mode(&self, on: bool, back: PermissionMode) -> Result<(), ProviderError> {
        let request_id = self.next_control_id();
        let pending = PendingControl::new(PendingControlKind::SetPlanMode(on), request_id.clone());
        self.send_control(&set_plan_mode_control_request(&request_id, on, back), pending)
    }

    /// The `apply_flag_settings` line putting `wanted`'s layer on the live
    /// child ([`argv::mode_settings`]): Read-only's deny layer, or another
    /// mode's Baaz-tool allows, which also takes a Read-only layer back
    /// off. A refusal banners and records a resume relaunch, which carries
    /// the layer exactly when the mode does.
    ///
    /// The layer state and the line move as one step in the hub
    /// ([`ControlHub::send_read_only_layer`]), so the pump's MCP refresh
    /// can never interleave between them. Going on, the owner's own acting
    /// MCP tools ride as last known — or every MCP tool
    /// ([`MCP_WILDCARD_DENY`]) before any answer — and a fresh
    /// `mcp_status` then refines them from the pump.
    fn send_mode_layer(&self, wanted: PermissionMode) -> Result<(), ProviderError> {
        let request_id = self.next_control_id();
        let on = wanted == PermissionMode::DenyUnmatched;
        let (line, reply) = self.hub.send_read_only_layer(request_id.clone(), wanted);
        #[cfg(test)]
        self.sent_control.lock().expect("sent control mutex").push(line);
        #[cfg(not(test))]
        let _ = line;
        let delivered = match reply {
            Some(reply) => reply.wait(),
            None => Ok(()),
        };
        if let Err(error) = delivered {
            self.hub.read_only_layer_unsent(&request_id, on);
            return Err(ProviderError::Unavailable { reason: format!("the session child is unreachable: {error}") });
        }
        if on {
            self.hub.query_mcp_status();
        }
        Ok(())
    }

    /// Record the mode a child was launched in: the chip shows it until the
    /// child's own report (the `initialize` answer, then each `init`)
    /// confirms or corrects it, and only a child launched in Full access
    /// may later switch into it live. A launch with no mode flag announces
    /// nothing — the child's report is the first word.
    fn note_launch_mode(&self, launch: &SessionLaunch) {
        let launched = argv::carries_read_only_settings(launch);
        let owner_mcp = !launch.argv.iter().any(|arg| arg == "--strict-mcp-config");
        self.hub.note_launched_mode(launch.permission_mode, launched, owner_mcp);
        let moved = {
            let mut fold = self.fold.lock().expect("fold mutex");
            fold.set_session_id(&launch.session_id);
            launch.permission_mode.map(|mode| (mode, fold.note_permission_mode(mode)))
        };
        if let Some((mode, true)) = moved {
            let _ = self.tx.send(ProviderEvent::ApprovalModeChanged {
                session_id: launch.session_id.clone(),
                mode,
            });
        }
    }

    /// A child launched Read-only that may serve the owner's own MCP
    /// servers gets the live layer over its `--settings` one at once,
    /// carrying every MCP tool ([`MCP_WILDCARD_DENY`]) until its first
    /// `mcp_status` answer narrows it: nothing it serves is reachable
    /// through an owner allow rule before the denies are known. Best
    /// effort — a refusal banners and owes a relaunch, and a Read-only
    /// turn is held until some MCP layer is confirmed
    /// ([`ControlHub::await_mcp_layer`]).
    ///
    /// A child launched in Auto (or Full access) gets its mode's
    /// Baaz-tool allows live at once (docs/90 2.3): they cannot ride
    /// `--settings`, which no live apply can take back when the mode later
    /// moves to Ask.
    fn cover_launched_layer(&self, launch: &SessionLaunch) {
        let (layer_on, owner_mcp) = {
            let settings = self.hub.settings();
            (settings.mcp.layer_on, settings.mcp.owner_mcp)
        };
        if layer_on && owner_mcp {
            let _ = self.send_mode_layer(PermissionMode::DenyUnmatched);
        }
        let Some(mode) = launch.permission_mode.filter(|mode| *mode != PermissionMode::DenyUnmatched) else { return };
        let held = self.hub.settings().read_only_layer;
        if held.applied() != ReadOnlyLayer::Live(mode).applied() && self.send_mode_layer(mode).is_ok() {
            self.hub.settings().read_only_layer = ReadOnlyLayer::Live(mode);
        }
    }

    /// The relaunch a Full access pick owes, when one is due: `--resume`
    /// with the recorded model and effort plus `--permission-mode
    /// bypassPermissions`. The take is the claim. Pure — no spawn.
    fn take_mode_relaunch(&self, session_id: &str) -> Option<SessionLaunch> {
        let (mode, model, effort) = {
            let mut settings = self.hub.settings();
            (settings.mode_relaunch_due.take()?, settings.model.clone(), settings.effort.clone())
        };
        Some(argv::with_permission_mode(
            self.apply_use_own_mcp(argv::argv_for_resume(
                session_id,
                model.as_deref(),
                None,
                effort.as_deref(),
            )),
            Some(mode),
        ))
    }

    /// The `--resume` relaunch a turn needs when this adapter holds
    /// `session_id` but its child is gone — its stream ended on its own
    /// (the lane may have hung it up since), or it exited — carrying the
    /// recorded model and effort (the mode rides along in
    /// [`Self::relaunch`]). `None` when the child is alive, was never
    /// spawned, or the session is not this adapter's.
    fn revive_launch(&self, session_id: &str) -> Option<SessionLaunch> {
        self.check_session(session_id).ok()?;
        let lost = self.hub.child_lost.load(std::sync::atomic::Ordering::SeqCst);
        let exited = self.child.lock().expect("child mutex").as_mut().is_some_and(|running| running.has_exited());
        if !lost && !exited {
            return None;
        }
        let (model, effort) = {
            let settings = self.hub.settings();
            (settings.model.clone(), settings.effort.clone())
        };
        Some(self.apply_use_own_mcp(argv::argv_for_resume(
            session_id,
            model.as_deref(),
            None,
            effort.as_deref(),
        )))
    }

    /// Bring a lost child back (docs/71 §2): `--resume` the session and
    /// say the connection is restored, so the lane's banner stands down.
    /// `Ok(false)` when nothing was lost.
    fn revive(&self, session_id: &str) -> Result<bool, ProviderError> {
        let Some(launch) = self.revive_launch(session_id) else { return Ok(false) };
        self.relaunch(&launch)?;
        let _ = self.tx.send(ProviderEvent::ConnectionRestored);
        Ok(true)
    }

    /// Fold one raw child stdout line and confirm whatever it settles: the
    /// same [`ControlHub::ingest_line`] the live pump runs per line, so a
    /// scripted frame in tests settles exactly what the live child would.
    /// Public so scripted-frame tests drive confirmation without a child.
    pub fn ingest_child_line(&self, line: &str) {
        self.hub.ingest_line(line);
    }

    /// Control lines addressed so far, in order (see [`Self::send_control`]).
    #[cfg(test)]
    fn sent_control_lines(&self) -> Vec<String> {
        self.sent_control.lock().expect("sent control mutex").clone()
    }

    /// Spawn `launch` under its session's home ([`Self::spawn_config_for`]):
    /// an imported child at the real `HOME` keeps it (no override, the scrub
    /// still applies); every other child names its config dir.
    fn spawn_child(&self, launch: &SessionLaunch) -> std::io::Result<RunningChild> {
        let session_env = self.session_env.lock().expect("session env mutex").clone();
        let with_env;
        let launch = if session_env.is_empty() || !launch.env.is_empty() {
            launch
        } else {
            with_env = SessionLaunch { env: session_env, ..launch.clone() };
            &with_env
        };
        let config = self.spawn_config_for(&launch.session_id);
        self.prepare_home(crate::home::imported(&launch.session_id));
        match config {
            None => {
                let path = provider::env_path::child_path_for(std::path::Path::new(&self.program));
                let launch = self.with_open_shim(self.with_added_mcp(launch.clone()), &path);
                RunningChild::spawn_in_owner_home(&self.program, &launch, &self.hub)
            }
            Some(config) => RunningChild::spawn(&self.program, &self.with_session_settings(launch.clone()), &self.hub, &config),
        }
    }

    /// What every Baaz-homed child carries beyond its launch, added at
    /// spawn: on `--settings` (merged into the launch's one layer,
    /// [`argv::with_settings`]) `autoMemoryDirectory`, the project memory
    /// the terminal's `claude` shares ([`crate::home::memory_dir`]; skipped without a known folder);
    /// `idleCompaction` on a claude that has it; the
    /// output-trimming `PostToolUse` hook, Baaz's own binary (12.2,
    /// [`hook`]); the refusal of CLI plugin and MCP installs (docs/90 1.0,
    /// [`argv::owner_config_guard_settings`]) and the ask before a push
    /// (docs/90 11.8, [`hook::before_command`]); a `SessionStart` hook that
    /// puts the login PATH order back after the user's hooks (docs/90 4.9,
    /// [`argv::shell_env_settings`]); Claude's own cross-session inbox set
    /// to refuse (docs/90 6.2, [`argv::inbound_refuse_settings`]); the owner's plugin folder
    /// as the CLI's read-only plugin seed (docs/90 4.1,
    /// [`crate::home::plugin_seed_env`]); and
    /// `--append-system-prompt` with the session's stored note ([`Self::note_for`]).
    fn with_session_settings(&self, launch: SessionLaunch) -> SessionLaunch {
        let launch = self.with_added_mcp(launch);
        let known = self.workspace.lock().expect("workspace mutex").clone();
        let cwd = launch.cwd.as_ref().map(PathBuf::from).or(known);
        let reads_agents_md = self.reads_agents_md();
        let mut extra = serde_json::Map::new();
        let memory = cwd.as_ref().map(|cwd| {
            let redirected = provider::child_env::state_dir_override();
            crate::home::memory_dir(cwd, &self.owner_config_dir(), redirected.as_deref())
        });
        if let Some(memory) = &memory {
            extra.insert("autoMemoryDirectory".into(), serde_json::Value::String(memory.to_string_lossy().into_owned()));
        }
        if reads_agents_md {
            extra.extend(argv::agents_md_settings());
        }
        // a claude that compacts idle sessions itself does
        // it on the 1 h cache; Baaz runs no timer of its own for it.
        let version = self.version.lock().expect("version mutex").clone();
        if argv::compacts_idle_itself(version.as_deref()) {
            extra.extend(argv::idle_compaction_settings());
        }
        // Baaz's own binary is the PostToolUse hook that trims
        // long Bash output (and, from 2.1.317, stubs a repeated read); with
        // the memory folder it also turns a Write or Edit there into a
        // memory event (docs/90 6.5).
        if let Ok(exe) = std::env::current_exe() {
            argv::merge_settings(&mut extra, hook::hook_settings(&exe, hook::wants_read_stub(version.as_deref()), memory.as_deref()));
            // docs/90 11.8: and the PreToolUse hook, which refuses an
            // install with the reason and puts a push to the person.
            argv::merge_settings(&mut extra, hook::before_command_settings(&exe));
        }
        // docs/90 1.0: no agent here installs a CLI plugin or MCP server
        // into the person's own Claude Code or Codex config.
        argv::merge_settings(&mut extra, argv::owner_config_guard_settings());
        // docs/90 4.9: the owner's SessionStart hooks run, then Baaz's puts
        // the login PATH order (every provider's) back in front.
        // A-009: and, with the bridge, Baaz's `open` before all of it.
        let path = provider::env_path::child_path_for(std::path::Path::new(&self.program));
        let launch = self.with_open_shim(launch, &path);
        let path = match self.terminal.lock().expect("terminal mutex").is_some() {
            true => provider::open_shim::path_first(&self.note_state_dir(), &path),
            false => path,
        };
        let names = launch.env.iter().map(|(key, _)| key.as_str()).chain(
            launch.added_mcp.iter().flat_map(|(_, added)| added.values().map(|v| v.var.as_str()))
        );
        argv::merge_settings(&mut extra, argv::shell_env_settings(&path, names));
        // docs/90 2.3: Baaz's reads and consent tools run with no card in
        // every mode (Read-only's deny still wins for the consent ones);
        // the mode-bound allows ride the live layer instead.
        argv::merge_settings(&mut extra, argv::bridge_allow_settings());
        // docs/90 6.2: one drawn route between sessions — Baaz's.
        extra.extend(argv::inbound_refuse_settings());
        extra.extend(argv::token_settings());
        // the skills the person switched off on the Skills
        // page, as Claude's own `skillOverrides` on the settings layer
        // (never in the home's settings.json, a copy since docs/90 1.0).
        let off = provider::skill_switches::load(&provider::child_env::state_dir()).off_for("claude-code");
        if !off.is_empty() {
            let overrides: serde_json::Map<String, serde_json::Value> = off.into_iter().map(|name| (name, serde_json::Value::String("off".into()))).collect();
            extra.insert("skillOverrides".into(), serde_json::Value::Object(overrides));
        }
        let mut launch = argv::with_settings(launch, extra);
        // the repo's `.agents/skills`, which claude does not
        // read itself (probed 26 Nov 2026), as links in a folder it is
        // handed with `--add-dir`. A name the home's skills already hold
        // stays theirs.
        if let Some(cwd) = &cwd {
            let taken = self.owner_config_dir().parent().map(crate::home::skill_sources).unwrap_or_default();
            if let Ok(Some(dir)) = crate::home::repo_skills_dir(&provider::child_env::state_dir(), cwd, &taken) {
                launch = argv::with_add_dir(launch, &dir);
            }
        }
        let mut launch = argv::with_token_flags(launch);
        // docs/90 4.1: the owner's plugins load read-only from their own
        // folder (the CLI's plugin seed); the home's `plugins/` is Baaz's.
        if let Some((key, value)) = crate::home::plugin_seed_env(&self.resolved_config_dir(), &self.owner_config_dir()) {
            launch.env.retain(|(name, _)| *name != key);
            launch.env.push((key, value));
        }
        if *self.bills_by_key.lock().expect("bills mutex") {
            launch.env.retain(|(key, _)| key != argv::PROMPT_CACHE_TTL_ENV);
            launch.env.push((argv::PROMPT_CACHE_TTL_ENV.to_owned(), "1h".to_owned()));
        }
        let note = self.note_for(&launch.session_id, cwd.as_deref().filter(|_| !reads_agents_md));
        argv::with_appended_note(launch, &note)
    }

    /// A-009: with the bridge, `launch`'s child starts with Baaz's `open`
    /// first on its `PATH` (`path`, the login order) and as `BROWSER`, and
    /// the shim's variables for its session
    /// ([`provider::open_shim::child_env`]); each replaces an earlier value,
    /// so building twice adds nothing. The script lives beside the notes.
    fn with_open_shim(&self, mut launch: SessionLaunch, path: &std::ffi::OsStr) -> SessionLaunch {
        let Some(relay) = self.terminal.lock().expect("terminal mutex").clone() else { return launch };
        for (key, value) in provider::open_shim::child_env(&self.note_state_dir(), &relay.bridge, &relay.socket, &launch.session_id, path) {
            launch.env.retain(|(name, _)| *name != key);
            launch.env.push((key, value));
        }
        launch
    }

    /// Whether this CLI reads AGENTS.md itself, given the plugin setting
    /// ([`argv::agents_md_settings`]): from 2.1.277 (not
    /// verifiable on 2.1.276, so unit-tested only — "not verified live").
    /// An unknown version reads as no.
    fn reads_agents_md(&self) -> bool {
        self.version
            .lock()
            .expect("version mutex")
            .as_deref()
            .is_some_and(|version| provider::version::compare_versions(version, argv::AGENTS_MD_VERSION) != std::cmp::Ordering::Less)
    }

    /// Baaz's appended note as this build composes it: the
    /// bridge's tools are named only when the bridge rides the session.
    fn compose_note(&self, agents_md_from: Option<&std::path::Path>) -> String {
        let bridge = self.terminal.lock().expect("terminal mutex").is_some();
        let note = provider::note::compose(provider::note::NoteTools { bridge });
        match agents_md_from.and_then(crate::home::agents_md_only) {
            Some(agents) => format!("{note}\n\n{}", argv::agents_md_section(&agents)),
            None => note,
        }
    }

    /// The note `session_id` was opened with — stored beside the Baaz home
    /// (`<state>/notes/`) — else this build's, stored now: every resume,
    /// fork and relaunch of the session sends the same bytes.
    /// `agents_md_from`: the session's folder when this CLI does not read
    /// AGENTS.md itself — a repo with AGENTS.md and no CLAUDE.md then has it
    /// in the note, read once at open.
    fn note_for(&self, session_id: &str, agents_md_from: Option<&std::path::Path>) -> String {
        provider::note::for_session(&self.note_state_dir(), session_id, || self.compose_note(agents_md_from))
    }

    /// Where notes are stored: beside the Baaz home. A unit test that
    /// pinned no home stores them in a temp folder, never the real state
    /// dir (one did, 25 Nov 2026).
    fn note_state_dir(&self) -> PathBuf {
        #[cfg(test)]
        if self.config_override.lock().expect("config mutex").is_none() && self.home_override.is_none() {
            return std::env::temp_dir().join(format!("baaz-test-notes-{}", std::process::id()));
        }
        let home = self.resolved_config_dir();
        home.parent().map(PathBuf::from).unwrap_or(home)
    }

    /// Start the fork [`Command::ForkSession`] prepared for `branch`: the
    /// source resumed with `--fork-session` under the branch's id, cut at
    /// `cut` when the branch names a turn, in `here` (its own worktree), or
    /// in the source's folder when the host names none. The branch has no transcript of its own until its first turn, so the
    /// view is shown the source's history through the cut.
    fn start_branch(
        &self,
        branch: &str,
        source: &str,
        cut: Option<&str>,
        mode: Option<PermissionMode>,
        metadata_only: bool,
        here: Option<String>,
    ) -> Result<Ack, ProviderError> {
        let path = self.stored_anywhere(source);
        let mut launch = self.launch_for_fork(branch, source)?;
        if let Some(cut) = cut {
            launch = argv::with_resume_at(launch, cut);
        }
        if here.is_some() {
            launch.cwd = here;
        } else if launch.cwd.is_none() {
            launch.cwd = path.as_deref().and_then(history::transcript_cwd).filter(|cwd| std::path::Path::new(cwd).is_dir());
        }
        let ack = self.spawn_launch(&argv::with_permission_mode(launch, mode))?;
        if metadata_only {
            return Ok(ack);
        }
        let Some(text) = path.and_then(|path| std::fs::read_to_string(path).ok()) else { return Ok(ack) };
        let kept = match cut {
            Some(cut) => {
                let needle = format!("\"uuid\":\"{cut}\"");
                let mut kept = String::new();
                for line in text.lines() {
                    kept.push_str(line);
                    kept.push('\n');
                    if line.replace(' ', "").contains(&needle) {
                        break;
                    }
                }
                kept
            }
            None => text,
        };
        let (deltas, model) = self.fold_stored_text(&kept);
        if let Some(model) = model {
            self.hub.settings().model = Some(model.clone());
            self.fold.lock().expect("fold mutex").set_model(&model);
        }
        if !deltas.is_empty() {
            let _ = self.tx.send(provider::ProviderEvent::Deltas { session_id: Some(branch.to_owned()), deltas });
        }
        Ok(ack)
    }

    /// A resume launch run in its session's own folder: the cwd the
    /// launch states, else the workspace this adapter knows, else the cwd
    /// the stored transcript records (what P7 import read into the
    /// record's workspace). A folder that no longer exists is dropped —
    /// the child inherits the host's cwd as before (Claude Code still
    /// finds the transcript by id) rather than failing the spawn as a
    /// missing program.
    fn with_resume_cwd(&self, launch: SessionLaunch) -> SessionLaunch {
        if launch.cwd.is_some() {
            return launch;
        }
        let known = self.workspace.lock().expect("workspace mutex").as_ref().map(|path| path.to_string_lossy().into_owned());
        let cwd = known.or_else(|| self.stored_anywhere(&launch.session_id).and_then(|path| history::transcript_cwd(&path)));
        match cwd {
            Some(cwd) if std::path::Path::new(&cwd).is_dir() => SessionLaunch { cwd: Some(cwd), ..launch },
            Some(cwd) => {
                if crate::child::trace_enabled() {
                    eprintln!("baaz: claude resume: folder {cwd} is gone; resuming from the host's cwd");
                }
                launch
            }
            None => launch,
        }
    }

    fn initialize_child(&self, launch: &SessionLaunch, fallback: Option<String>) {
        // The child's report must land after the launch's mode.
        self.note_launch_mode(launch);
        self.cover_launched_layer(launch);
        self.send_initialize();
        self.hub.settings().session_id = Some(launch.session_id.clone());
        if let Some(text) = fallback {
            self.hub.emit_control_notice(ControlNoticeKind::LeftAuto, text);
        }
        let mut settings = self.hub.settings();
        // Remember the requested spelling, including aliases the child never reports.
        if let Some(model) = &launch.model {
            settings.model = Some(model.clone());
        }
        settings.effort = launch.effort.clone();
        settings.launch_effort = launch.effort.clone();
    }

    fn spawn_launch(&self, launch: &SessionLaunch) -> Result<Ack, ProviderError> {
        let (launch, fallback) = self.launch_off_unsupported_auto(launch.clone());
        let launch = &launch;
        let mut child = self.child.lock().expect("child mutex");
        if child.is_some() {
            return Err(ProviderError::Rejected {
                reason: "this adapter already holds a session child; fork or resume instead"
                    .into(),
            });
        }
        let running = self.spawn_child(launch).map_err(|error| match error.kind() {
            std::io::ErrorKind::NotFound => ProviderError::launch_refusal(
                provider::RefusalHint::NotInstalled,
                "Claude Code isn't installed",
                format!("could not spawn claude: {error}"),
            ),
            _ => ProviderError::Unavailable { reason: format!("could not spawn claude: {error}") },
        })?;
        *child = Some(Arc::new(running));
        // Publish the child before sending its first control frame.
        drop(child);
        self.initialize_child(launch, fallback);
        // Remember the session's own workspace cwd for stored-history
        // lookup. Only a stated cwd counts: resume/fork launches carry
        // none, and an unknown cwd stays unknown (honest unavailable)
        // rather than guessed.
        if let Some(cwd) = &launch.cwd {
            *self.workspace.lock().expect("workspace mutex") = Some(PathBuf::from(cwd));
        }
        Ok(Ack::Session { session_id: launch.session_id.clone(), title: None })
    }

    fn require_child(&self) -> Result<(), ProviderError> {
        if self.child.lock().expect("child mutex").is_some() {
            Ok(())
        } else {
            Err(ProviderError::Unavailable { reason: "no session child is running".into() })
        }
    }

    /// Stop the running turn: the `interrupt` control request first, then
    /// — if the turn is still open after [`Self::interrupt_grace`] — end the
    /// child and settle the turn interrupted. Blocks for at most the grace;
    /// commands are dispatched off the UI thread.
    fn stop_turn(&self, session_id: &str, turn: Option<&str>) -> Result<Ack, ProviderError> {
        self.check_session(session_id)?;
        let request_id = self.next_control_id();
        let (epoch, sequence, queued) = {
            let mut fold = self.fold.lock().expect("fold mutex");
            let Some(sequence) = fold.request_stop(turn) else { return Ok(Ack::Accepted) };
            let epoch = self.hub.child_epoch.load(std::sync::atomic::Ordering::SeqCst);
            let queued = self.queue_control(&interrupt_control_request(&request_id),
                PendingControl::new(PendingControlKind::Interrupt, request_id.clone()),
                provider::runtime::deadlines::INTERRUPT_WRITE);
            (epoch, sequence, queued)
        };
        let sent = self.control_written(&request_id, queued);
        if sent.is_ok() {
            let deadline = std::time::Instant::now() + self.interrupt_grace;
            while std::time::Instant::now() < deadline {
                self.hub.drain_confirmations();
                if !self.fold.lock().expect("fold mutex").stopping_at(sequence) {
                    self.hub.untrack(&request_id);
                    return Ok(Ack::Accepted);
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        }
        self.hub.untrack(&request_id);
        self.end_child_interrupted(epoch, sequence);
        Ok(Ack::Accepted)
    }

    /// Stop's fallback: hang the child up on purpose (its end of stream is
    /// not a loss), close the open turns as interrupted with no error card,
    /// and leave the session to `--resume` on the next send.
    fn end_child_interrupted(&self, epoch: u64, sequence: u64) {
        use std::sync::atomic::Ordering;
        let mut slot = self.child.lock().expect("child mutex");
        let (session_id, deltas, stopped) = {
            let mut fold = self.fold.lock().expect("fold mutex");
            if self.hub.child_epoch.load(Ordering::SeqCst) != epoch || !fold.stopping_at(sequence) { return; }
            // Claim this fallback while the result that settles its target is
            // excluded. A queued submit can then only revive on a new child.
            self.hub.retire_child(epoch);
            self.hub.child_lost.store(true, Ordering::SeqCst);
            let session_id = fold.session_id().map(str::to_owned);
            let (deltas, stopped) = fold.interrupt_live_turns();
            (session_id, deltas, stopped)
        };
        if let Some(running) = slot.take() { running.shutdown(); }
        self.hub.forget_pending();
        if !deltas.is_empty() {
            let _ = self.tx.send(ProviderEvent::Deltas { session_id: session_id.clone(), deltas });
        }
        if let Some(session_id) = session_id {
            for turn_id in stopped {
                let _ = self.tx.send(ProviderEvent::TurnSettled {
                    session_id: session_id.clone(),
                    turn_id,
                    outcome: provider::facts::TurnOutcome::Interrupted,
                });
            }
        }
    }

    /// Tests: shorten Stop's wait for the child to close the turn.
    #[cfg(test)]
    pub(crate) fn set_interrupt_grace(&mut self, grace: std::time::Duration) {
        self.interrupt_grace = grace;
    }

    fn check_session(&self, session_id: &str) -> Result<(), ProviderError> {
        match self.hub.settings().session_id.as_deref() {
            Some(held) if held == session_id => Ok(()),
            Some(held) => Err(ProviderError::Rejected {
                reason: format!("this adapter holds session {held}, not {session_id}"),
            }),
            None => Err(ProviderError::Unavailable { reason: "no session child is running".into() }),
        }
    }

    /// Claim `session_id` without spawning: the offline stand-in for the
    /// `spawn_launch` claim, so tests can drive session-scoped commands
    /// (notably `SelectModel`) against a folded fixture transcript. Never
    /// spawns — the program name in tests does not exist on purpose.
    #[cfg(test)]
    fn attach_session_for_tests(&self, session_id: &str) {
        self.hub.settings().session_id = Some(session_id.to_owned());
    }

    /// Answer one pending `can_use_tool` — or unknown-subtype — request
    /// with an explicit human decision. The pending lookup comes first: an
    /// unknown approval id is rejected even with no child running, and no
    /// path here invents an allow — without a live child the decision
    /// cannot be delivered, so the request goes back on its queue rather
    /// than being answered.
    fn decide_approval(
        &self,
        session_id: &str,
        approval: &str,
        choice: &str,
        feedback: Option<&str>,
    ) -> Result<Ack, ProviderError> {
        if !self.has_pending(approval) {
            return Err(ProviderError::unknown_approval(approval, "no pending request carries that id"));
        }
        self.check_session(session_id)?;
        // Take-then-send: the removal is what claims the right to answer,
        // so two concurrent decisions for one id cannot both pass the
        // "is it pending" check — the loser finds nothing and fails
        // cleanly instead of writing a second `control_response`.
        let claimed = self.claim_approval(approval, choice, feedback)?;
        let delivered = self.write_session_line(claimed.line());
        match delivered {
            Ok(()) => {
                let deltas = self.fold.lock().expect("fold mutex").pressed(approval, choice);
                if !deltas.is_empty() {
                    let _ = self.tx.send(ProviderEvent::Deltas { session_id: Some(session_id.to_owned()), deltas });
                }
                Ok(Ack::Accepted)
            }
            Err(error) => {
                // Undeliverable, so unanswered: put the claim back rather
                // than dropping a decision the child never saw.
                let mut fold = self.fold.lock().expect("fold mutex");
                match claimed {
                    ClaimedApproval::Known(request, _) => fold.requeue_approval(request),
                    ClaimedApproval::Unknown(request, _) => fold.requeue_unknown(request),
                }
                Err(error)
            }
        }
    }

    /// Answer or decline one `AskUserQuestion` card: settle the card at once,
    /// and send the call's `control_response` when it is complete. Nothing is
    /// claimed twice: the fold removes the call as it builds the line.
    fn settle_ask(
        &self,
        session_id: &str,
        question: &str,
        act: impl FnOnce(&mut ClaudeFold) -> Option<fold::AskStep>,
    ) -> Result<Ack, ProviderError> {
        self.check_session(session_id)?;
        let step = {
            let mut fold = self.fold.lock().expect("fold mutex");
            act(&mut fold).ok_or_else(|| ProviderError::Rejected {
                reason: format!("no question is waiting on {question}"),
            })?
        };
        if let Some(line) = step.line.as_deref() {
            self.write_session_line(line)?;
        }
        if !step.deltas.is_empty() {
            let _ = self.tx.send(ProviderEvent::Deltas { session_id: Some(session_id.to_owned()), deltas: step.deltas });
        }
        Ok(Ack::Accepted)
    }

    /// Whether any queue holds `approval`: known or unknown-subtype.
    fn has_pending(&self, approval: &str) -> bool {
        let fold = self.fold.lock().expect("fold mutex");
        fold.pending_approvals().iter().any(|queued| queued.request_id == approval)
            || fold.pending_unknown().iter().any(|queued| queued.request_id == approval)
    }

    /// Claim the single right to answer `approval` and mint its
    /// `control_response` line, in one lock hold: the removal is the
    /// claim. A second caller finds nothing pending and gets a clean
    /// rejection. Unknown ids and unknown choices are rejected without
    /// consuming any claim, so a typo never eats the request.
    fn claim_approval(
        &self,
        approval: &str,
        choice: &str,
        feedback: Option<&str>,
    ) -> Result<ClaimedApproval, ProviderError> {
        let mut fold = self.fold.lock().expect("fold mutex");
        let known = fold.pending_approvals().iter().any(|queued| queued.request_id == approval);
        let unknown = fold.pending_unknown().iter().any(|queued| queued.request_id == approval);
        if !known && !unknown {
            return Err(ProviderError::unknown_approval(approval, "no pending request carries that id"));
        }
        // "This session" is offered on a push's card only, and refused for
        // anything else by `fold::decide_approval` before the claim.
        let for_session = choice == fold::ALLOW_FOR_SESSION
            && fold.pending_approvals().iter().any(|queued| queued.request_id == approval && fold::is_push(queued));
        if choice != "allow" && choice != "deny" && !for_session {
            return Err(ProviderError::Rejected {
                reason: format!(
                    "unknown approval choice {choice:?} for {approval}: offer \"allow\" or \"deny\""
                ),
            });
        }
        if known {
            let request = fold.take_approval(approval).expect("presence checked above");
            if choice == "deny" {
                fold.note_denied(approval, feedback);
            }
            if for_session {
                fold.note_allowed_for_session(approval);
            }
            let line = fold::decide_approval(&request, choice, feedback)?;
            Ok(ClaimedApproval::Known(request, line))
        } else {
            let request = fold.take_unknown(approval).expect("presence checked above");
            let line = fold::decide_unknown_approval(&request, choice, feedback)?;
            Ok(ClaimedApproval::Unknown(request, line))
        }
    }

    /// The relaunch a `SubmitInput` needs when its effort clears back to
    /// Default while a level is in effect: `--resume <session-id>` without
    /// `--effort`, carrying the recorded `--model` along. Raising a level
    /// rides `apply_flag_settings` instead (see the `SubmitInput` arm), so
    /// only the clearing direction builds a launch here. `None` means the
    /// running child already flies this level and the turn goes straight
    /// to stdin. Pure — no spawn — so tests drive this without a CLI.
    ///
    /// The fold (and its transcript) outlives the swap: it lives on the
    /// adapter, not the child. And a resumed child does not replay history,
    /// so nothing already folded is emitted twice.
    fn resume_launch_for_effort(
        &self,
        session_id: &str,
        effort: Option<&str>,
    ) -> Option<SessionLaunch> {
        let wanted = effort.filter(|effort| !effort.is_empty()).map(str::to_owned);
        let model = {
            let settings = self.hub.settings();
            if settings.effort == wanted {
                return None;
            }
            settings.model.clone()
        };
        Some(self.apply_use_own_mcp(argv::argv_for_resume(
            session_id,
            model.as_deref(),
            None,
            wanted.as_deref(),
        )))
    }

    fn apply_turn_effort(&self, session_id: &str, effort: Option<String>) -> Result<(), ProviderError> {
        let wanted = effort.filter(|effort| !effort.is_empty());
        let (recorded, launched) = {
            let settings = self.hub.settings();
            (settings.effort.clone(), settings.launch_effort.is_some())
        };
        if wanted == recorded {
            return Ok(());
        }
        self.check_session(session_id)?;
        if wanted.is_none() && launched {
            if let Some(launch) = self.resume_launch_for_effort(session_id, None) {
                self.relaunch(&launch)?;
            }
        } else {
            self.send_effort(wanted.as_deref(), recorded)?;
            self.hub.settings().effort = wanted;
        }
        Ok(())
    }

    /// Every relaunch is the same session: one built without a mode flag
    /// (an effort swap, a revive, a refused-layer fallback) keeps the mode
    /// the child was in rather than dropping back to the CLI's default —
    /// and with Read-only, its deny layer on `--settings`. Pure — no spawn.
    ///
    /// The child's report wins; before any report, the mode Baaz last
    /// asked for — never no mode, which would launch a Read-only session
    /// without its deny layer.
    fn with_session_mode(&self, launch: SessionLaunch) -> SessionLaunch {
        match launch.permission_mode {
            Some(_) => launch,
            None => {
                let reported = self.fold.lock().expect("fold mutex").permission_mode();
                let mode = reported.or(self.hub.settings().requested_mode);
                argv::with_permission_mode(launch, mode)
            }
        }
    }

    /// A child that reports Read-only (`dontAsk`) without the deny layer —
    /// the owner's own `defaultMode` put it there, not Baaz — gets the
    /// layer live before anything else reaches it: `dontAsk` alone still
    /// runs whatever an owner allow rule admits, and the chip must not
    /// read Read-only over that. Runs at each dispatch, so before any turn
    /// goes out; a refused layer banners and owes a relaunch carrying it.
    fn ensure_read_only_layer(&self) {
        let read_only = self.fold.lock().expect("fold mutex").permission_mode() == Some(PermissionMode::DenyUnmatched);
        if !read_only {
            return;
        }
        let mut settings = self.hub.settings();
        let held = settings.read_only_layer;
        if matches!(held, ReadOnlyLayer::Launched | ReadOnlyLayer::Live(PermissionMode::DenyUnmatched)) {
            drop(settings);
            // The owner's MCP servers may have connected (or changed) since
            // the last answer: ask again before the turn goes out.
            self.hub.query_mcp_status();
            return;
        }
        settings.read_only_layer = ReadOnlyLayer::Live(PermissionMode::DenyUnmatched);
        drop(settings);
        if self.send_mode_layer(PermissionMode::DenyUnmatched).is_err() {
            self.hub.settings().read_only_layer = held;
        }
    }

    /// Swap the running child for `launch`: hang up the old one first, then
    /// spawn. The old child's pump ends with its stdout; its folded
    /// transcript stays on the adapter. The relay rides along: an
    /// effort-swap relaunch is still the same session, so the resumed child
    /// sees the same bridge the old one did.
    /// What [`Self::relaunch`] spawns for `launch`: the bridge config and
    /// the session's mode applied, Auto left for Ask on a model without it
    /// (with the notice to show), and a `--resume` of a session the CLI
    /// never stored — no turn reached it yet — opened fresh under its own
    /// id instead ([`argv::as_fresh_open`]: `--resume` exits "No
    /// conversation found"). Both run in the session's workspace. Pure
    /// apart from the bridge config file — no spawn.
    fn relaunch_launch(&self, launch: &SessionLaunch) -> Result<(SessionLaunch, Option<String>), ProviderError> {
        let launch = self.with_session_mode(self.with_mcp_config(launch.clone())?);
        let (launch, fallback) = self.launch_off_unsupported_auto(launch);
        let workspace =
            self.workspace.lock().expect("workspace mutex").as_ref().map(|path| path.to_string_lossy().into_owned());
        let launch = if self.find_stored(&launch.session_id).is_none() {
            // docs/90 10.5: a branch that has saved nothing yet (no
            // turn reached it, or its first one failed) starts as the fork
            // again — opened fresh it was a new, empty conversation under the
            // branch's name, its history on screen only decoration.
            match self.branch_source.lock().expect("branch source mutex").as_ref() {
                Some(fork) => argv::as_fork_again(launch, &fork.source, fork.through_turn.as_deref(), workspace.as_deref()),
                None => argv::as_fresh_open(launch, workspace.as_deref()),
            }
        } else {
            SessionLaunch { cwd: launch.cwd.clone().or(workspace), ..launch }
        };
        Ok((launch, fallback))
    }

    fn relaunch(&self, launch: &SessionLaunch) -> Result<(), ProviderError> {
        if let Some(running) = self.child.lock().expect("child mutex").as_mut() {
            running.shutdown();
        }
        *self.child.lock().expect("child mutex") = None;
        // Requests the old child never answered die with it (Y1b review).
        self.hub.forget_pending();
        // So do the lines it never answered: its end of stream is
        // epoch-gated (a replaced child's never reaches the fold), so
        // nothing else clears them, and a stale one would pair the new
        // child's next turn with an old ack. And so do its asks: an answer
        // under its request id must never reach the new child.
        let (session_id, dropped) = {
            let mut fold = self.fold.lock().expect("fold mutex");
            fold.forget_submissions();
            (fold.session_id().map(str::to_owned), fold.drop_pending_asks())
        };
        if !dropped.is_empty() {
            let _ = self.tx.send(ProviderEvent::Deltas { session_id, deltas: dropped });
        }
        let (launch, fallback) = self.relaunch_launch(launch)?;
        // An effort change relaunches the session in its original home.
        let running = self.spawn_child(&launch).map_err(|error| {
            ProviderError::Unavailable { reason: format!("could not respawn claude: {error}") }
        })?;
        *self.child.lock().expect("child mutex") = Some(Arc::new(running));
        self.initialize_child(&launch, fallback);
        if let Some(cwd) = &launch.cwd {
            *self.workspace.lock().expect("workspace mutex") = Some(PathBuf::from(cwd));
        }
        Ok(())
    }

    /// Split neutral submission parts into the turn's text plus its image
    /// parts: text joins in order, a blank line between two parts, images
    /// ride as base64 `source` blocks, as in `fixtures/claude-code/image.jsonl`.
    fn split_parts(parts: &[provider::SubmissionPart]) -> (String, Vec<argv::ImageInput>) {
        let mut text = String::new();
        let mut images = Vec::new();
        for part in parts {
            match part {
                provider::SubmissionPart::Text(chunk) => provider::SubmissionPart::join(&mut text, chunk),
                provider::SubmissionPart::Image { base64_data, media_type, .. } => {
                    images.push(argv::ImageInput {
                        base64_data: base64_data.clone(),
                        media_type: media_type.clone(),
                    });
                }
            }
        }
        (text, images)
    }

    fn submit_parts(
        &self,
        session_id: &str,
        text: &str,
        images: &[argv::ImageInput],
        turn_id: String,
        display_text: Option<&str>,
        last_idle_stop: u64,
    ) -> Result<Ack, ProviderError> {
        self.check_session(session_id)?;
        // The line's own uuid, which the CLI's echo repeats: the turn that
        // opens after that echo is this submission's.
        let uuid = argv::line_uuid();
        let line = argv::user_content_line(text, images, Some(&uuid));
        // The bubble goes up now, not on the echo: a child that dies
        // before echoing still leaves what was sent on screen. Noted
        // before the line goes out: the pump may fold the turn's first
        // message before this thread locks the fold again.
        let (drew_bubble, queued) = {
            let mut fold = self.fold.lock().expect("fold mutex");
            if fold.last_idle_stop() != last_idle_stop {
                return Err(ProviderError::Rejected { reason: "The prompt was stopped before it was sent.".into() });
            }
            let writer = self.hub.current_writer().ok_or_else(|| ProviderError::Unavailable {
                reason: "no session child is running".into(),
            })?;
            // The display text follows the full text echoed by the child.
            if let Some(display) = display_text {
                fold.record_display_text(text, display);
            }
            let shown: Vec<frame::UserImage> = images
                .iter()
                .map(|image| frame::UserImage { media_type: image.media_type.clone(), data_len: image.base64_data.len() })
                .collect();
            let bubble = fold.submitted_user_turn(&uuid, text, &shown);
            fold.note_submission_line(&turn_id, &uuid);
            let drew_bubble = !bubble.is_empty();
            if drew_bubble {
                let _ = self.tx.send(ProviderEvent::Deltas { session_id: Some(session_id.to_owned()), deltas: bubble });
            }
            let queued = writer.enqueue_with_deadline(line, provider::runtime::deadlines::CONTROL);
            (drew_bubble, queued)
        };
        if let Err(error) = queued.wait() {
            let error = ProviderError::Unavailable { reason: format!("the session child is unreachable: {error}") };
            let retracted = {
                let mut fold = self.fold.lock().expect("fold mutex");
                fold.forget_submission(&turn_id);
                if drew_bubble { fold.retract_submitted_user_turn(&uuid) } else { Vec::new() }
            };
            if !retracted.is_empty() {
                let _ = self.tx.send(ProviderEvent::Deltas { session_id: Some(session_id.to_owned()), deltas: retracted });
            }
            return Err(error);
        }
        // The ack carries the submission handle: the CLI names the turn
        // only when its first message streams, and the fold announces
        // that id as `TurnIdentified` against this one.
        Ok(Ack::TurnAccepted { turn_id, queued: false })
    }

}

/// The notice that `model` left Auto for Ask: its catalog name when a row
/// names it, else "Haiku" for the family [`argv::model_lacks_auto`] knows
/// without a row, else the id as given.
fn auto_fallback_text(model: &str, row: Option<&frame::CatalogModel>) -> String {
    let name = match row {
        Some(row) => row.display_name.clone(),
        None if frame::normalize_model_id(model).starts_with("haiku") => "Haiku".to_owned(),
        None => model.to_owned(),
    };
    format!("Auto is not available for {name}; Claude Code will ask before acting.")
}

impl ProviderAdapter for ClaudeCodeAdapter {
    fn id(&self) -> ProviderId {
        aui_protocol::Provider::Claude
    }

    fn connect(&mut self, _client: &ConnectInfo) -> Result<Handshake, ProviderError> {
        if *self.connected.lock().expect("connected mutex") {
            return Err(ProviderError::Rejected { reason: "already connected".into() });
        }
        let version = provider::version::checked(&self.program, "claude", "Claude Code", "", CLAUDE_VERSION_FLOOR)?;
        *self.connected.lock().expect("connected mutex") = true;
        *self.version.lock().expect("version mutex") = Some(version.clone());
        Ok(Handshake {
            provider: aui_protocol::Provider::Claude,
            agent_name: "claude-code".into(),
            agent_version: version,
        })
    }

    fn capabilities(&self) -> CapabilitySet {
        capabilities()
    }

    fn dispatch(&self, command: Command) -> Result<Ack, ProviderError> {
        let last_idle_stop = matches!(command, Command::SubmitInput { .. })
            .then(|| self.fold.lock().expect("fold mutex").last_idle_stop());
        if !matches!(command, Command::InterruptTurn { .. }) {
            // Settle whatever the pump folded since the last command: a refusal
            // the child already answered must roll back before this command
            // reads the record — never one command later.
            self.hub.drain_confirmations();
            // A model switch the child confirmed since: Auto follows the model
            // it actually runs, before this command reads the mode. A mode pick
            // is the person's answer already — it supersedes the fallback, so
            // no stale banner lands beside the mode they just chose.
            if let Some(model) = self.hub.take_confirmed_model() {
                if !matches!(command, Command::SelectApprovalMode { .. }) {
                    self.leave_auto_if_unsupported(&model);
                }
            }
            self.ensure_read_only_layer();
        }
        match command {
            Command::OpenSession { request_id, workspace, model, mode, env, .. } => {
                *self.session_env.lock().expect("session env mutex") = env;
                let launch =
                    self.launch_for_open(&request_id, workspace.as_deref(), model.as_deref())?;
                self.spawn_launch(&argv::with_permission_mode(launch, mode))
            }
            Command::ResumeSession { session_id, fork, mode, env, metadata_only, workspace, .. } => {
                // The resumed lane's children carry the session's variables
                // as an opened one's do.
                *self.session_env.lock().expect("session env mutex") = env;
                // The folder the host keeps the session in, over the one its
                // transcript began in: a branch's own
                // worktree, the project folder after a landing. The CLI finds
                // a session by its id from any folder and goes on in the
                // same file (probed 4 Dec 2026, 2.1.276).
                let here = workspace.filter(|folder| std::path::Path::new(folder).is_dir());
                // No transcript anywhere under the config dir: `--resume`
                // can only die on it ("No conversation found"), which read
                // as a lost child and promised to "pick up where it left
                // off" over an empty view. Refused typed
                // instead, before any spawn.
                if let Some(fork) = fork {
                    let folder = here.or_else(|| fork.workspace.clone().filter(|path| std::path::Path::new(path).is_dir()));
                    let ack = self.start_branch(&session_id, &fork.source, fork.through_turn.as_deref(), mode, metadata_only, folder)?;
                    *self.branch_source.lock().expect("branch source mutex") = Some(fork);
                    return Ok(ack);
                }
                if !self.transcript_exists_anywhere(&session_id) {
                    return Err(ProviderError::launch_refusal(
                        provider::RefusalHint::HistoryMissing,
                        "Session history missing",
                        format!("no stored transcript for session {session_id} on this Mac"),
                    ));
                }
                let launch = argv::with_permission_mode(self.launch_for_resume(&session_id)?, mode);
                let launch = self.with_resume_cwd(SessionLaunch { cwd: here.or(launch.cwd.clone()), ..launch });
                let ack = self.spawn_launch(&launch)?;
                // Best-effort resume seeding (see `seed_history_echoes`):
                // history already shown must not bubble again off the
                // resumed child's stream.
                self.seed_history_echoes(&session_id);
                // The resumed child replays no transcript on stdout, so
                // the lane shows the stored file instead: folded here and
                // emitted before any live delta, exactly once per resume
                // (the emission below is the only history source — the
                // child never repeats it). No file, no history: the lane
                // opens empty and the next turn still appends.
                // `metadata_only`: the host shows the transcript from its
                // own store — nothing is folded or sent.
                if metadata_only {
                    return Ok(ack);
                }
                if let Ok((deltas, model)) = self.stored_history(&session_id) {
                    if let Some(model) = model {
                        self.hub.settings().model = Some(model.clone());
                        self.fold.lock().expect("fold mutex").set_model(&model);
                    }
                    if !deltas.is_empty() {
                        let _ = self.tx.send(provider::ProviderEvent::Deltas {
                            session_id: Some(session_id.clone()),
                            deltas,
                        });
                    }
                }
                Ok(ack)
            }
            Command::ForkSession { request_id, session_id, through_turn, workspace, .. } => {
                // One child per adapter: the source's adapter already runs
                // the source, so the branch starts in the NEW session's
                // adapter, which the host opens with `ResumeSession` on the
                // id acked here (found live 26 Nov 2026: forking in place
                // was refused as "already holds a session child"). Here the
                // source is checked and its resolved boundary returned to the host.
                if !self.transcript_exists_anywhere(&session_id) {
                    return Err(ProviderError::Unavailable {
                        reason: format!("no stored transcript for session {session_id}, so there is nothing to fork"),
                    });
                }
                // a branch through a turn is cut at that
                // turn's last transcript row. A turn the transcript does
                // not hold is refused, never forked whole.
                let cut = match through_turn {
                    Some(turn) => {
                        let transcript = self.stored_anywhere(&session_id).and_then(|path| std::fs::read_to_string(path).ok());
                        let Some(cut) = transcript.as_deref().and_then(|text| history::cut_uuid_for_turn(text, &turn)) else {
                            return Err(ProviderError::Unavailable {
                                reason: format!("the turn {turn} is not in session {session_id}'s transcript, so there is nothing to branch from"),
                            });
                        };
                        // docs/90 10.5: the CLI cannot resume at a row the
                        // last compaction folded away (probed live): refused
                        // here, never a branch that fails on its first turn.
                        if transcript.as_deref().is_some_and(|text| history::cut_before_last_compaction(text, &cut)) {
                            return Err(ProviderError::Rejected {
                                reason: "That turn came before the conversation was compacted, so a branch cannot start there. Pick a later turn.".into(),
                            });
                        }
                        Some(cut)
                    }
                    None => None,
                };
                let source = provider::ForkSource { source: session_id, through_turn: cut, workspace };
                Ok(Ack::PreparedFork { session_id: request_id, source })
            }
            // The app sends these over Muse's shared child only: a Claude
            // Code session is never listed or read through its lane.
            Command::ListSessions { .. } => Err(ProviderError::Rejected {
                reason: "sessions are not listed through the Claude Code lane".into(),
            }),
            Command::ReadSession { .. } => Err(ProviderError::Rejected {
                reason: "sessions are not read through the Claude Code lane".into(),
            }),
            // `/compact` sent as a user message compacts the session and
            // answers with a `compact_boundary` (probed live 24 and 25 Nov
            // 2026). It runs as a turn of its own —
            // never the person's: its echo does not bubble, and the app
            // knows the turn by its lone "Context compacted" row (no
            // title, byline, count or unread from it). A turn in flight
            // is refused: the line would queue behind it as a prompt.
            Command::CompactSession { session_id, focus, .. } => {
                self.check_session(&session_id)?;
                self.revive(&session_id)?;
                if self.fold.lock().expect("fold mutex").turn_open() {
                    return Err(ProviderError::Rejected { reason: "a turn is running; compact when it finishes".into() });
                }
                let uuid = argv::line_uuid();
                let line = argv::user_content_line(&argv::compact_text(focus.as_deref()), &[], Some(&uuid));
                let opened = self.fold.lock().expect("fold mutex").begin_compaction(&uuid);
                if !opened.is_empty() {
                    let _ = self.tx.send(ProviderEvent::Deltas { session_id: Some(session_id.clone()), deltas: opened });
                }
                self.write_session_line(&line)?;
                Ok(Ack::Accepted)
            }
            Command::SelectModel { session_id, model, .. } => self.select_model(&session_id, model),
            Command::SelectApprovalMode { session_id, mode, .. } => self.select_approval_mode(session_id, mode),
            // Its own `plan` permission mode, live over the control
            // channel. Off returns to the mode the chip
            // reads: plan folds to no neutral mode, so the fold still holds
            // the mode the session was in. The child's `status` frame then
            // reports the move, and the pump says so with
            // `PlanModeChanged`.
            // Claude Code takes its goal as its own `/goal` message
            // (`ProviderTrait::GoalSlashCommand`): the app sends the words.
            Command::SetGoal { .. } => Err(ProviderError::unsupported(
                "set-goal",
                "Claude Code takes a goal as its own `/goal` message, sent as a turn",
            )),
            Command::SetPlanMode { session_id, on, .. } => {
                self.check_session(&session_id)?;
                let back = self.fold.lock().expect("fold mutex").permission_mode().unwrap_or_default();
                self.send_set_plan_mode(on, back)?;
                Ok(Ack::Accepted)
            }
            Command::RunShell { .. } => Err(ProviderError::unsupported(
                "run-shell",
                "no out-of-turn shell surface was probed over stream-json stdin; the Bash tool \
                 runs inside turns",
            )),
            Command::SubmitInput { request_id, session_id, parts, effort, display_text, .. } => {
                // A refused settings change can owe a relaunch. Settle it before the turn.
                if let Some(launch) = self.hub.take_effort_relaunch() {
                    self.check_session(&session_id)?;
                    self.relaunch(&launch)?;
                }
                // The child is gone (it exited, or the lane hung up on a
                // lost connection): the session lives on in its transcript,
                // so this turn resumes it rather than failing against a
                // dead stdin.
                self.revive(&session_id)?;
                // A mode pick the old child could not take live (Full
                // access, or out of a launched Read-only): relaunch into it
                // before the turn goes out.
                if let Some(launch) = self.take_mode_relaunch(&session_id) {
                    self.check_session(&session_id)?;
                    self.relaunch(&launch)?;
                }
                self.apply_turn_effort(&session_id, effort)?;
                // Read-only with the owner's own MCP servers: the turn waits
                // for the child to confirm the layer's MCP denies (this
                // dispatch's `mcp_status` answer and the apply carrying
                // it), failing closed (see `ControlHub::await_mcp_layer`).
                // The CLI emits no frame when a server's tool list changes
                // mid-turn (2.1.276 has none on stream-json), so a tool a
                // server adds during a turn is covered from the next one.
                self.hub
                    .await_mcp_layer(MCP_LAYER_HOLD)
                    .map_err(|reason| ProviderError::Unavailable { reason })?;
                let (text, images) = Self::split_parts(&parts);
                self.submit_parts(&session_id, &text, &images, request_id, display_text.as_deref(),
                    last_idle_stop.expect("submit sequence"))
            }
            // Steer by writing a second stdin frame during the turn.
            Command::SteerInput { request_id, session_id, parts, .. } => {
                let _ = request_id;
                let (text, images) = Self::split_parts(&parts);
                self.check_session(&session_id)?;
                // The CLI answered a mid-turn line with a turn and a
                // `result` of its own; 2.1.276
                // holds it to the next tool result, echoes it as a plain
                // `user` line under this uuid (`isReplay`, no `isMeta`)
                // and folds it into the running turn — one `result`
                //. Noted as a steer under its own
                // uuid, so either shape closes the steer and never a queued
                // submission.
                let uuid = argv::line_uuid();
                let line = argv::user_content_line(&text, &images, Some(&uuid));
                self.fold.lock().expect("fold mutex").note_steer(&uuid);
                let sent = self.write_session_line(&line);
                if let Err(error) = sent {
                    self.fold.lock().expect("fold mutex").forget_line(&uuid);
                    return Err(error);
                }
                Ok(Ack::Accepted)
            }
            // TurnControl is Emulated: ask the child to
            // interrupt, and if the turn has not closed within the grace,
            // end the child and mark the turn interrupted — Stop always
            // stops.
            Command::InterruptTurn { session_id, turn, .. } => {
                self.stop_turn(&session_id, turn.as_deref())
            }
            Command::ReclaimQueued { .. } => Err(ProviderError::Rejected {
                reason: "no queued-turn lane was probed over stream-json stdin".into(),
            }),
            Command::ListModels { session } => {
                // The catalog the child's `initialize` answer restated (see
                // `send_initialize`): `value` is the id, `displayName` the
                // label, the description plus the resolved full id the
                // detail line, each row's own `supportedEffortLevels` the
                // effort list. Empty until the first answer lands — then
                // this refuses honestly and the lane falls back to Baaz's
                // supplied alias list, rather than serving that fallback as
                // the child's own.
                let rows =
                    self.fold.lock().expect("fold mutex").catalog_models().to_vec();
                if rows.is_empty() {
                    return Err(ProviderError::Unavailable {
                        reason: "no initialize answer has landed yet; the catalog is unknown"
                            .into(),
                    });
                }
                let active = session
                    .as_deref()
                    .and_then(|session| {
                        let settings = self.hub.settings();
                        (Some(session) == settings.session_id.as_deref())
                            .then(|| settings.model.clone())
                            .flatten()
                    })
                    .unwrap_or_default();
                Ok(Ack::ModelCatalog {
                    models: rows
                        .into_iter()
                        .map(|row| ModelSummary {
                            default_effort: None,
                            effort_notes: Vec::new(),
                            active: row.value == active,
                            label: row.display_name.clone(),
                            id: row.value.clone(),
                            efforts: row.efforts.clone(),
                            unavailable_modes: row.unavailable_modes(),
                            hidden: false,
                            is_default: row.value == "default",
                            description: match (&row.description, &row.resolved_model) {
                                (Some(description), Some(resolved))
                                    if resolved != &row.value =>
                                {
                                    Some(format!("{description} ({resolved})"))
                                }
                                (Some(description), _) => Some(description.clone()),
                                (None, Some(resolved)) if resolved != &row.value => {
                                    Some(resolved.clone())
                                }
                                (None, _) => None,
                            },
                        })
                        .collect(),
                    provider: "anthropic".into(),
                })
            }
            // The control channel answers here: a pending `can_use_tool`
            // — or unknown-subtype — request is decided with one of its
            // card's own choices (`"allow"`/`"deny"`), written to the
            // child as a `control_response`. Unseen ids and unknown
            // choices are rejected; nothing is ever auto-allowed.
            Command::DecideApproval { session_id, approval, choice, feedback, .. } => {
                self.decide_approval(&session_id, &approval, &choice, feedback.as_deref())
            }
            Command::ListPending { session_id } => {
                self.require_child()?;
                self.check_session(&session_id)?;
                let fold = self.fold.lock().expect("fold mutex");
                Ok(Ack::PendingWork {
                    approvals: fold
                        .pending_approvals()
                        .iter()
                        .map(|request| PendingApproval {
                            id: request.request_id.clone(),
                            session_id: session_id.clone(),
                            headline: frame::approval_headline(request),
                            stage_token: None,
                        })
                        .collect(),
                    questions: fold
                        .pending_asks()
                        .into_iter()
                        .map(|(id, headline)| provider::PendingQuestion { id, session_id: session_id.clone(), headline })
                        .collect(),
                })
            }
            Command::AnswerQuestion { session_id, question, answers, .. } => {
                // Each question is a card of its own here; an answer names
                // the card it is for, and several come together.
                let mut replies = Vec::new();
                for answer in answers {
                    let card = if answer.question_id.is_empty() { question.clone() } else { answer.question_id };
                    let reply = match (answer.selected_labels, answer.selected_label, answer.free_text) {
                        (Some(labels), _, _) if !labels.is_empty() => fold::AskReply::Picked(labels),
                        (_, Some(label), _) => fold::AskReply::Picked(vec![label]),
                        (_, _, Some(text)) if !text.trim().is_empty() => fold::AskReply::Text(text),
                        _ => return Err(ProviderError::Rejected { reason: format!("an empty answer for {card}") }),
                    };
                    replies.push((card, reply));
                }
                if replies.is_empty() {
                    return Err(ProviderError::Rejected { reason: format!("no answer given for {question}") });
                }
                for (card, reply) in replies {
                    self.settle_ask(&session_id, &card, |fold| fold.answer_ask(&card, reply))?;
                }
                Ok(Ack::Accepted)
            }
            Command::DismissQuestion { session_id, question, reason, .. } => {
                let message = reason.unwrap_or_else(|| String::from("The user chose not to answer."));
                self.settle_ask(&session_id, &question, |fold| fold.dismiss_ask(&question, &message))
            }
            Command::ClarifyQuestion { session_id, question, text, .. } => {
                self.settle_ask(&session_id, &question, |fold| fold.answer_ask(&question, fold::AskReply::Text(text)))
            }
            Command::PageTranscript { .. } => Err(ProviderError::Rejected {
                reason: "the stored transcript is replayed by a resume, not paged".into(),
            }),
            // "Retry now" on a lost child: resume it here, without a
            // turn. A live child needs nothing.
            Command::FollowSession { session_id, .. } => {
                if !self.revive(&session_id)? {
                    self.require_child()?;
                }
                Ok(Ack::Accepted)
            }
            Command::ReadStoredOutput { .. } => Err(ProviderError::unsupported(
                "read-stored-output",
                "the CLI exposes no stored-output reference; page the stored transcript instead",
            )),
            // The reading the fold holds, the same peek `read_usage` makes.
            Command::ReadUsage => Ok(Ack::Usage { report: self.read_usage() }),
            Command::ReadAccount => {
                let fold = self.fold.lock().expect("fold mutex");
                let label = fold.account().label();
                // `claude --version` succeeds whether or not the CLI is
                // authenticated, so `connect()` proves nothing about auth,
                // and this crate has no `auth status` probe — nothing here
                // runs the CLI beyond spawn/version. The only auth evidence
                // this adapter ever observes is a rate-limit meter reading
                // from the live child: the CLI only emits one while making
                // authenticated API calls. So `signed_in` is true exactly
                // when a reading has been seen (label present); `false`
                // means "no login observed", never "definitely logged out".
                // A fresh or logged-out CLI reads false — fail closed, never
                // claim a login nobody checked.
                Ok(Ack::Account {
                    signed_in: label.is_some(),
                    lane: if label.is_some() { provider::AccountLane::AccountLogin } else { provider::AccountLane::LoggedOut },
                    label,
                })
            }
            Command::BeginLogin { .. } => Err(ProviderError::unsupported(
                "begin-login",
                "Claude Code authenticates outside the session; use `claude auth`",
            )),
            Command::CancelLogin => Err(ProviderError::unsupported(
                "cancel-login",
                "Claude Code authenticates outside the session; use `claude auth`",
            )),
            Command::LogOut => Err(ProviderError::unsupported(
                "log-out",
                "Claude Code authenticates outside the session; use `claude auth`",
            )),
        }
    }

    fn events(&self) -> Receiver<ProviderEvent> {
        self.rx.clone()
    }

    /// The fold's latest `rate_limit_event`, if any. A peek only — no
    /// wire call — and `None` while the pump holds the fold, so a menu
    /// refresh never blocks on a streaming turn.
    fn read_usage(&self) -> Option<provider::UsageReport> {
        self.fold.try_lock().ok()?.account().usage_report()
    }

    fn stderr_tail(&self) -> Vec<String> {
        self.hub.stderr.lines()
    }

    fn shutdown(&self) {
        self.hub.owner.shutdown();
        // Poison-tolerant: the child is hung up even when a panic left the
        // lock poisoned.
        let mut child = self.child.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(running) = child.as_mut() {
            running.shutdown();
        }
        *child = None;
    }
}

impl Drop for ClaudeCodeAdapter {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests;
