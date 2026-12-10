//! Host control requests, confirmed by the child — not assumed.
//!
//! Every host→child control line (`initialize`, `set_model`,
//! `apply_flag_settings`) is tracked by its `request_id` from the send
//! until the child's `control_response` answers it. `success` confirms the
//! optimistic record; `error` — or no answer within
//! [`CONTROL_CONFIRM_TIMEOUT`] — rolls the recorded model/effort back,
//! banners the CLI's reason on the session, and (for effort) records a
//! resume relaunch so the level still lands. A reply that matches no
//! pending id changes nothing: the catalog, the model and the effort move
//! only on an id match.
//!
//! The hub owns exactly the state the pump thread needs to confirm on
//! arrival (the fold, the event sender, the pending requests, the live settings): the live pump and the tests share
//! [`ControlHub::ingest_line`], so the two paths cannot drift apart. The
//! hub never spawns — a due effort relaunch is recorded here and performed
//! by the adapter's `SubmitInput` arm, which already owns the spawn.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use aui_protocol::PermissionMode;
use crossbeam_channel::Sender;
use provider::{ControlNoticeKind, ProviderEvent};

use crate::argv::{self, argv_for_resume, SessionLaunch};
use provider::runtime::StdinWriter;
use crate::fold::{step_line, ClaudeFold};

pub(crate) fn control_request(id: &str, request: serde_json::Value) -> String {
    serde_json::json!({"type": "control_request", "request_id": id, "request": request}).to_string()
}

/// Stop the current turn with the stream-json interrupt request.
pub fn interrupt_control_request(id: &str) -> String {
    control_request(id, serde_json::json!({"subtype": "interrupt"}))
}

/// The reply restates the model catalog for `ListModels`.
pub fn initialize_control_request(id: &str) -> String {
    control_request(id, serde_json::json!({"subtype": "initialize"}))
}

/// Pick the live child's model from the next turn.
pub fn set_model_control_request(id: &str, model: &str) -> String {
    control_request(id, serde_json::json!({"subtype": "set_model", "model": model}))
}

fn flag_settings_request(id: &str, settings: serde_json::Value) -> String {
    control_request(id, serde_json::json!({"subtype": "apply_flag_settings", "settings": settings}))
}

pub(crate) fn effort_control_request(id: &str, level: Option<&str>) -> String {
    flag_settings_request(id, serde_json::json!({"effortLevel": level}))
}

/// Set the live child's effort override from the next turn.
pub fn apply_effort_control_request(id: &str, level: &str) -> String {
    effort_control_request(id, Some(level))
}

/// JSON null clears an effort set through the control channel.
pub fn reset_effort_control_request(id: &str) -> String {
    effort_control_request(id, None)
}

/// The CLI's spelling of its plan permission mode.
pub const PLAN_PERMISSION_MODE: &str = "plan";

/// Enter plan mode or return to the session's previous mode.
pub fn set_plan_mode_control_request(id: &str, on: bool, back: PermissionMode) -> String {
    let mode = if on { PLAN_PERMISSION_MODE } else { argv::claude_permission_mode(back) };
    permission_mode_request(id, mode)
}

/// Ask the live child to switch to another permission mode.
pub fn set_permission_mode_control_request(id: &str, mode: PermissionMode) -> String {
    permission_mode_request(id, argv::claude_permission_mode(mode))
}

fn permission_mode_request(id: &str, mode: &str) -> String {
    control_request(id, serde_json::json!({"subtype": "set_permission_mode", "mode": mode}))
}

/// Replace the live mode layer with the requested rules and MCP denies.
pub fn apply_mode_control_request(id: &str, wanted: PermissionMode, mcp_denies: &[String]) -> String {
    flag_settings_request(id, serde_json::json!(argv::mode_settings(wanted, mcp_denies)))
}

/// Tests: the line [`ControlHub::ingest_line`] panics on.
#[cfg(test)]
pub(crate) const TEST_PANIC_LINE: &str = "__baaz_test_panic__";

/// How long a host control request waits for the child's `control_response`
/// before the silence itself counts as a refusal. Ten seconds is generous
/// for a local child answering a flag flip, and short enough that a
/// rejected pick never poses as applied for long.
pub use provider::runtime::deadlines::CONTROL as CONTROL_CONFIRM_TIMEOUT;

/// How long a Read-only turn waits for the child to confirm the deny layer
/// on the owner's own MCP tools (the `mcp_status` answer, then the apply
/// carrying its denies) before going out. Past it the turn goes out only
/// over a layer the child already confirmed — at worst the
/// [`MCP_WILDCARD_DENY`] that rides until the first answer — and is
/// refused when there is none: failing closed, never open.
pub use provider::runtime::deadlines::MCP_LAYER as MCP_LAYER_HOLD;

/// The deny rule covering every MCP tool, whatever server serves it. The
/// CLI glob-matches deny rules on the tool name (2.1.276: the deny check
/// passes `globMatching: true`, and a rule with `*` becomes the regex
/// `^mcp__.*$`), so this denies the owner's configured servers, late
/// claude.ai connectors and dynamic ones alike. It is the Read-only
/// layer's MCP deny until the child's first `mcp_status` answer names
/// which tools may stay.
pub const MCP_WILDCARD_DENY: &str = "mcp__*";

/// What a pending host control request asked for: the join needs the kind
/// (only an `initialize` reply may move the catalog) and the state to
/// restore on refusal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PendingControlKind {
    Initialize,
    SetModel { wanted: String, previous: Option<String>, previous_fold: Option<String> },
    ApplyEffort { wanted: Option<String>, previous: Option<String> },
    SetPermissionMode(PermissionMode),
    SetPlanMode(bool),
    ApplyReadOnly { mode: PermissionMode, denies: Option<Vec<String>> },
    Interrupt,
    McpStatus,
    GetUsage,
}

/// A host→child request awaiting its answer. Silence past the control deadline is a refusal.
#[derive(Clone, Debug)]
pub(crate) struct PendingControl {
    pub kind: PendingControlKind,
    pub request_id: String,
    pub sent_at: Instant,
}

impl PendingControl {
    pub(crate) fn new(kind: PendingControlKind, request_id: String) -> Self {
        Self { kind, request_id, sent_at: Instant::now() }
    }
}

/// Where the Read-only deny layer stands on the owner's own MCP tools.
///
/// Changed only under the live settings lock, and every layer line is queued (never
/// waited on) under that same lock — so the pump's refresh and a mode
/// pick's apply or clear are one step each, in one order on the wire: a
/// refresh can never land between a clear and the state saying "off".
#[derive(Debug, Default)]
pub(crate) struct McpLayer {
    /// Whether the running child holds the Read-only layer (`--settings`
    /// at launch, or applied live): only then do MCP denies go out.
    pub(crate) layer_on: bool,
    /// Whether the running child may serve the owner's own MCP servers
    /// (launched without `--strict-mcp-config`): only then does the layer
    /// need MCP denies before a turn, and only then does
    /// [`MCP_WILDCARD_DENY`] stand in for an unknown list.
    pub(crate) owner_mcp: bool,
    /// The denies the current child's last `mcp_status` answer called
    /// for, Read-only or not; `None` before any answer.
    pub(crate) known: Option<Vec<String>>,
    /// The layer apply on its way to the child: its `request_id` and the
    /// MCP denies it carries, until the child answers it.
    pub(crate) in_flight: Option<(String, Vec<String>)>,
    /// The MCP denies the child CONFIRMED on its layer (its `success`
    /// answer, or a `--settings` launch that needs none); `None` when no
    /// confirmed layer covers MCP tools.
    pub(crate) confirmed: Option<Vec<String>>,
}

impl McpLayer {
    /// The MCP denies the layer should carry now: the last answer's, or
    /// before any answer every MCP tool when the owner's servers may run.
    pub(crate) fn target(&self) -> Vec<String> {
        match &self.known {
            Some(known) => known.clone(),
            None if self.owner_mcp => vec![MCP_WILDCARD_DENY.to_owned()],
            None => Vec::new(),
        }
    }

    /// The denies the child holds or is about to: the apply in flight
    /// wins over the confirmed one.
    fn outstanding(&self) -> Option<&Vec<String>> {
        self.in_flight.as_ref().map(|(_, denies)| denies).or(self.confirmed.as_ref())
    }
}

/// The running child's mode layer: where its Read-only deny layer came
/// from, and which mode's Baaz-tool allows were applied live (docs/90 2.3).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ReadOnlyLayer {
    /// Nothing applied live (Ask's layer: the `--settings` allows alone).
    #[default]
    Off,
    /// Read-only rode `--settings` at launch: only a relaunch sheds it.
    Launched,
    /// That mode's layer applied live with `apply_flag_settings`
    /// ([`argv::mode_settings`]): the next apply replaces it.
    Live(PermissionMode),
}

impl ReadOnlyLayer {
    /// The live layer this state holds, as `apply_flag_settings` sent it
    /// (MCP denies aside); Off holds Ask's.
    pub(crate) fn applied(self) -> Option<serde_json::Value> {
        match self {
            ReadOnlyLayer::Off => Some(argv::mode_settings(PermissionMode::PromptUnmatched, &[])),
            ReadOnlyLayer::Launched => None,
            ReadOnlyLayer::Live(mode) => Some(argv::mode_settings(mode, &[])),
        }
    }
}

/// Requested, launched and confirmed settings for the session's child.
#[derive(Default)]
pub(crate) struct LiveSettings {
    /// Held session id, used to scope control notices.
    pub(crate) session_id: Option<String>,
    /// The optimistic model pick. A refusal restores the previous pick.
    pub(crate) model: Option<String>,
    /// The last confirmed model, awaiting an Auto eligibility check.
    confirmed_model: Option<String>,
    /// Effective effort and the launch flag that a live reset cannot clear.
    pub(crate) effort: Option<String>,
    pub(crate) launch_effort: Option<String>,
    /// Only a child launched in Full access can switch to it live.
    pub(crate) bypass_capable: bool,
    /// Last requested mode, used before the child reports a mode.
    pub(crate) requested_mode: Option<PermissionMode>,
    /// Full access and leaving a launch's Read-only layer may owe a relaunch.
    pub(crate) mode_relaunch_due: Option<PermissionMode>,
    pub(crate) read_only_layer: ReadOnlyLayer,
    /// A refused effort or live layer may require a relaunch on submit.
    effort_relaunch_due: Option<SessionLaunch>,
    pub(crate) mcp: McpLayer,
}

impl LiveSettings {
    fn schedule_relaunch(&mut self, effort: Option<&str>) -> bool {
        let Some(session) = self.session_id.as_deref() else { return false };
        // The adapter fills in the current mode when it performs the relaunch.
        self.effort_relaunch_due = Some(argv_for_resume(session, self.model.as_deref(), None, effort));
        true
    }
}

/// The shared confirmation state: everything the pump thread needs to
/// confirm a `control_response` the moment it arrives. Held behind one
/// [`Arc`] by the adapter and cloned into each child pump. Release the
/// settings guard before taking the fold or waiting for a control write.
pub struct ControlHub {
    pub(crate) owner: provider::runtime::ChildOwner,
    /// The shared fold: outcomes queue here for confirmation.
    pub(crate) fold: Arc<Mutex<ClaudeFold>>,
    /// Where confirmations and refusal banners go.
    pub(crate) tx: Sender<ProviderEvent>,
    /// Host control requests awaiting their answer, by `request_id`.
    pub(crate) pending: Mutex<HashMap<String, PendingControl>>,
    settings: Mutex<LiveSettings>,
    /// Which child's stream is the session's: each spawn takes the next
    /// epoch, and a deliberate hang-up (relaunch, close, quit) moves past
    /// its own. Only the current child's end of stream may close turns
    /// and report a lost connection — a relaunched child's predecessor
    /// ending must never tear down the child that replaced it.
    pub(crate) child_epoch: AtomicU64,
    /// Whether the current child's stream ended on its own: the next turn
    /// resumes the session instead of writing into a dead stdin. A child
    /// that never spawned was never lost.
    pub(crate) child_lost: AtomicBool,
    /// The current child's stdin writer, shared with its
    /// [`crate::child::RunningChild`] so the pump can queue the Read-only
    /// MCP refresh the moment an `mcp_status` answer lands — before the
    /// model can reach a tool — rather than on the next dispatch. Queued,
    /// never waited on: the pump never blocks on stdin. Tagged with the
    /// child's epoch.
    pub(crate) stdin: Mutex<Option<(u64, StdinWriter)>>,
    /// `mcp_status` and MCP-refresh `apply_flag_settings` lines the hub
    /// addressed, in order (`baaz-mcp-…` ids), recorded whether or not a
    /// child took them — what tests read. Test builds only.
    #[cfg(test)]
    pub(crate) mcp_sent: Mutex<Vec<String>>,
    /// The `baaz-mcp-…` request id sequence.
    mcp_seq: AtomicU64,
    /// Signalled whenever the MCP layer may have settled (an answer, a
    /// refusal, a failed write, a lost child): what a held Read-only turn
    /// waits on.
    mcp_settled: Condvar,
    /// The current child's stderr, shared by every child this adapter
    /// spawns (see [`provider::StderrTail`]): what the failure view quotes.
    pub(crate) stderr: provider::StderrTail,
}

impl ControlHub {
    pub(crate) fn new(fold: Arc<Mutex<ClaudeFold>>, tx: Sender<ProviderEvent>) -> Self {
        Self {
            owner: Default::default(),
            fold,
            tx,
            pending: Mutex::new(HashMap::new()),
            settings: Mutex::new(LiveSettings::default()),
            child_epoch: AtomicU64::new(0),
            child_lost: AtomicBool::new(false),
            stdin: Mutex::new(None),
            #[cfg(test)]
            mcp_sent: Mutex::new(Vec::new()),
            mcp_seq: AtomicU64::new(0),
            mcp_settled: Condvar::new(),
            stderr: provider::StderrTail::new(),
        }
    }

    pub(crate) fn settings(&self) -> std::sync::MutexGuard<'_, LiveSettings> {
        self.settings.lock().expect("live settings mutex")
    }

    /// A child is starting: its stream becomes the session's. Returns the
    /// epoch its pump reports end of stream under.
    pub(crate) fn begin_child(&self) -> u64 {
        self.child_lost.store(false, Ordering::SeqCst);
        // A new process reports its cost from zero, hook or no hook.
        self.fold.lock().expect("fold mutex").note_new_process();
        // A fresh child holds only the layer its argv gave it, and that
        // one carries no MCP denies; its servers are its own, so the last
        // child's answer no longer counts either.
        {
            let mut settings = self.settings();
            let mcp = &mut settings.mcp;
            mcp.layer_on = false;
            mcp.known = None;
            mcp.in_flight = None;
            mcp.confirmed = None;
        }
        self.child_epoch.fetch_add(1, Ordering::SeqCst) + 1
    }

    /// The child of `epoch` writes through `stdin`: hub-initiated lines
    /// (the MCP refresh) go to the same writer its turns do.
    pub(crate) fn attach_stdin(&self, epoch: u64, stdin: StdinWriter) {
        *self.stdin.lock().expect("stdin mutex") = Some((epoch, stdin));
    }

    /// The child of `epoch` is gone: drop the hub's handle on its writer.
    /// A newer child's writer is left alone.
    pub(crate) fn detach_stdin(&self, epoch: u64) {
        let mut stdin = self.stdin.lock().expect("stdin mutex");
        if stdin.as_ref().is_some_and(|(attached, _)| *attached == epoch) {
            *stdin = None;
        }
    }

    /// The current child's writer, when one is attached. A retired
    /// child's writer is never handed out.
    pub(crate) fn current_writer(&self) -> Option<StdinWriter> {
        match &*self.stdin.lock().expect("stdin mutex") {
            Some((epoch, stdin)) if *epoch == self.child_epoch.load(Ordering::SeqCst) => Some(stdin.clone()),
            _ => None,
        }
    }

    /// Record, track and queue one hub-initiated control line (never
    /// waiting on the write — this runs on the pump). Returns its
    /// `request_id` and whether it was queued: a writer that has stopped
    /// untracks it at once (no answer can come). With no child attached
    /// the line is recorded and tracked but not delivered, as the
    /// adapter's own sends are.
    fn send_hub_control(
        &self,
        request: serde_json::Value,
        kind: PendingControlKind,
    ) -> (String, bool) {
        let request_id = format!("baaz-mcp-{}", self.mcp_seq.fetch_add(1, Ordering::SeqCst));
        let line = control_request(&request_id, request);
        #[cfg(test)]
        self.mcp_sent.lock().expect("mcp sent mutex").push(line.clone());
        self.track(PendingControl::new(kind, request_id.clone()));
        let queued = match self.current_writer() {
            Some(writer) => writer.enqueue(line, Some(request_id.clone())).is_ok(),
            None => true,
        };
        if !queued {
            self.untrack(&request_id);
        }
        (request_id, queued)
    }

    /// Ask the child for its MCP servers (`mcp_status`), unless a query is
    /// already in flight. The answer refreshes the Read-only MCP denies.
    pub(crate) fn query_mcp_status(&self) {
        let in_flight = self
            .pending
            .lock()
            .expect("pending mutex")
            .values()
            .any(|pending| pending.kind == PendingControlKind::McpStatus);
        if in_flight {
            return;
        }
        self.send_hub_control(serde_json::json!({"subtype": "mcp_status"}), PendingControlKind::McpStatus);
        self.mcp_settled.notify_all();
    }

    pub(crate) fn note_launched_mode(&self, mode: Option<PermissionMode>, launched: bool, owner_mcp: bool) {
        let mut settings = self.settings();
        settings.bypass_capable = mode == Some(PermissionMode::AllowAll);
        if mode.is_some() {
            settings.requested_mode = mode;
        }
        if settings.bypass_capable {
            settings.mode_relaunch_due = None;
        }
        settings.read_only_layer = if launched { ReadOnlyLayer::Launched } else { ReadOnlyLayer::Off };
        let mcp = &mut settings.mcp;
        mcp.layer_on = launched;
        mcp.owner_mcp = owner_mcp;
        mcp.in_flight = None;
        // A launch layer carries no MCP denies. It covers only a child with no owner servers.
        mcp.confirmed = (launched && !owner_mcp).then(Vec::new);
        drop(settings);
        self.mcp_settled.notify_all();
    }

    /// Put `wanted`'s live layer on ([`crate::argv::mode_settings`]): the
    /// Read-only layer (carrying [`McpLayer::target`]), or another mode's
    /// Baaz-tool allows, which takes a Read-only layer off, as ONE step
    /// against the pump: the layer state moves and
    /// the line is queued under the live settings lock, so an `mcp_status`
    /// answer folding meanwhile either lands before (and is carried) or
    /// after (and sees the new state) — never between the write and the
    /// state change. Returns the line (for the adapter's record) and,
    /// when a child is attached, where its write result lands: the caller
    /// waits on it after this returns, never under the lock.
    pub(crate) fn send_read_only_layer(
        &self,
        request_id: String,
        wanted: PermissionMode,
    ) -> (String, Option<provider::runtime::PendingWrite>) {
        let on = wanted == PermissionMode::DenyUnmatched;
        let mut settings = self.settings();
        let mcp = &mut settings.mcp;
        let denies = if on { mcp.target() } else { Vec::new() };
        let line = crate::apply_mode_control_request(&request_id, wanted, &denies);
        let kind = PendingControlKind::ApplyReadOnly { mode: wanted, denies: on.then(|| denies.clone()) };
        self.track(PendingControl::new(kind, request_id.clone()));
        let reply = self.current_writer().map(|writer| writer.enqueue_with_deadline(line.clone(), CONTROL_CONFIRM_TIMEOUT));
        mcp.layer_on = on;
        mcp.confirmed = None;
        mcp.in_flight = on.then_some((request_id, denies));
        drop(settings);
        self.mcp_settled.notify_all();
        (line, reply)
    }

    /// The layer line `request_id` never reached the child: untrack it and
    /// put the state back to what the child still holds — no layer when
    /// it was going on, the layer when it was coming off.
    pub(crate) fn read_only_layer_unsent(&self, request_id: &str, on: bool) {
        self.untrack(request_id);
        let mut settings = self.settings();
        let mcp = &mut settings.mcp;
        if mcp.in_flight.as_ref().is_some_and(|(id, _)| id == request_id) {
            mcp.in_flight = None;
        }
        mcp.layer_on = !on;
        drop(settings);
        self.mcp_settled.notify_all();
    }

    /// An `mcp_status` answer landed: remember the denies it calls for and,
    /// while the Read-only layer is on and they differ from what the child
    /// holds or is about to, apply the layer again carrying them
    /// (`apply_flag_settings` replaces the layer's `permissions`, so the
    /// base rules ride along). Decided and queued under the live settings
    /// lock (see [`Self::send_read_only_layer`]); the denies count as held
    /// only once the child answers `success`, so a write that fails — or a
    /// refusal — leaves the next identical answer free to send again. A
    /// refusal falls back like any refused layer: banner plus a relaunch
    /// carrying it.
    fn refresh_mcp_denies(&self, servers: &[crate::argv::McpServerStatus]) {
        let denies = crate::argv::read_only_mcp_denies(servers);
        let unsent = {
            let mut settings = self.settings();
            let mcp = &mut settings.mcp;
            mcp.known = Some(denies.clone());
            if !mcp.layer_on || mcp.outstanding() == Some(&denies) {
                None
            } else {
                let (request_id, queued) = self.send_hub_control(
                    serde_json::json!({
                        "subtype": "apply_flag_settings",
                        "settings": crate::argv::read_only_settings_with(&denies),
                    }),
                    PendingControlKind::ApplyReadOnly { mode: PermissionMode::DenyUnmatched, denies: Some(denies.clone()) },
                );
                if queued {
                    mcp.in_flight = Some((request_id, denies));
                    None
                } else {
                    Some(request_id)
                }
            }
        };
        if let Some(request_id) = unsent {
            self.refuse(
                PendingControl::new(PendingControlKind::ApplyReadOnly { mode: PermissionMode::DenyUnmatched, denies: None }, request_id),
                "the child's stdin writer has stopped",
            );
        }
    }

    /// A hub-initiated line for the child of `epoch` failed to write: its
    /// request can never be answered, so refuse it now (a refused layer
    /// banners and owes a relaunch carrying it) rather than at its
    /// timeout. A retired child's failures change nothing.
    pub(crate) fn hub_write_failed(&self, epoch: u64, request_id: &str, reason: &str) {
        if self.child_epoch.load(Ordering::SeqCst) != epoch {
            return;
        }
        let pending = self.pending.lock().expect("pending mutex").remove(request_id);
        if let Some(pending) = pending {
            self.refuse(pending, &format!("could not write to the child: {reason}"));
        }
        self.mcp_settled.notify_all();
    }

    /// Hold a Read-only turn until the child confirmed the layer's MCP
    /// denies: no `mcp_status` query open, no layer apply in flight, and
    /// the confirmed denies the ones the last answer called for. Returns
    /// at once when there is nothing to hold for — the layer is off, the
    /// child serves no owner servers, or no child is attached to deliver
    /// to. Past `timeout`, a layer the child confirmed earlier (at worst
    /// [`MCP_WILDCARD_DENY`]) still lets the turn go; none refuses it,
    /// failing closed.
    pub(crate) fn await_mcp_layer(&self, timeout: Duration) -> Result<(), String> {
        let deadline = Instant::now() + timeout;
        let attached = self.current_writer().is_some();
        let mut settings = self.settings();
        loop {
            let mcp = &settings.mcp;
            if !mcp.layer_on || !mcp.owner_mcp || !attached {
                return Ok(());
            }
            if self.child_lost.load(Ordering::SeqCst) {
                return Err("the Claude Code process exited before it confirmed the Read-only rules".into());
            }
            let asking = self
                .pending
                .lock()
                .expect("pending mutex")
                .values()
                .any(|pending| pending.kind == PendingControlKind::McpStatus);
            if !asking && mcp.in_flight.is_none() && mcp.confirmed.as_ref() == Some(&mcp.target()) {
                return Ok(());
            }
            let now = Instant::now();
            if now >= deadline {
                return match mcp.confirmed {
                    Some(_) => Ok(()),
                    None => Err(format!(
                        "Claude Code has not confirmed the Read-only rules for your MCP tools within {}s; \
                         the turn was not sent",
                        timeout.as_secs()
                    )),
                };
            }
            settings = self.mcp_settled.wait_timeout(settings, deadline - now).expect("live settings mutex").0;
        }
    }

    /// A fold step panicked on the pump: clear the poison it may have left
    /// on every lock the hub shares, so the end-of-stream report and the
    /// next send's revive can still take them.
    pub(crate) fn recover_from_panic(&self) {
        self.fold.clear_poison();
        self.pending.clear_poison();
        self.settings.clear_poison();
        self.stdin.clear_poison();
        #[cfg(test)]
        self.mcp_sent.clear_poison();
    }

    /// The child of `epoch` is being hung up on purpose: its end of stream
    /// is expected, not a loss. A newer child's epoch is left alone.
    pub(crate) fn retire_child(&self, epoch: u64) {
        let _ = self.child_epoch.compare_exchange(epoch, epoch + 1, Ordering::SeqCst, Ordering::SeqCst);
    }

    /// Track one host control request from its send until its answer.
    pub(crate) fn track(&self, pending: PendingControl) {
        self.pending.lock().expect("pending mutex").insert(pending.request_id.clone(), pending);
    }

    /// Forget one tracked request: the send never reached the child, so no
    /// answer can arrive and no timeout may fire for it.
    pub(crate) fn untrack(&self, request_id: &str) {
        self.pending.lock().expect("pending mutex").remove(request_id);
    }

    /// Forget every tracked request: the child they were sent to is gone
    /// (a relaunch killed it), so no answer can arrive, and a timeout firing
    /// later would refuse against the NEW child's state — rolling back a
    /// pick it legitimately holds and bannering a stale failure.
    pub(crate) fn forget_pending(&self) {
        self.pending.lock().expect("pending mutex").clear();
        self.settings().mcp.in_flight = None;
        self.mcp_settled.notify_all();
    }

    /// Take a due effort relaunch, when a refusal recorded one. The take
    /// is the claim: at most one `SubmitInput` performs it.
    pub(crate) fn take_effort_relaunch(&self) -> Option<SessionLaunch> {
        self.settings().effort_relaunch_due.take()
    }

    /// Take the model of a confirmed `set_model`, when one landed since the
    /// last take. The take is the claim.
    pub(crate) fn take_confirmed_model(&self) -> Option<String> {
        self.settings().confirmed_model.take()
    }

    /// Fold one raw child stdout line and confirm whatever it settles: the
    /// one function the live pump and the tests share.
    pub fn ingest_line(&self, line: &str) {
        // Tests: a line that makes the fold panic while it holds the lock,
        // as a real fold bug would.
        #[cfg(test)]
        if line == crate::controls::TEST_PANIC_LINE {
            let _fold = self.fold.lock().expect("fold mutex");
            panic!("a test fold panic");
        }
        let (answers, usage_due) = {
            let mut fold = self.fold.lock().expect("fold mutex");
            step_line(&mut fold, line, &mut |event| {
                let _ = self.tx.send(event);
            });
            (fold.take_answers(), fold.take_usage_due())
        };
        for answer in answers {
            // A child that cannot be written to is gone, and its end of
            // stream says so.
            if let Some(stdin) = self.current_writer() {
                let _ = stdin.enqueue(answer, None);
            }
        }
        if usage_due {
            self.query_usage();
        }
        self.drain_confirmations();
    }

    /// Ask the child for the plan's limits (`get_usage`) after a turn that
    /// sent no `rate_limit_event` (A-057), unless an ask is already in
    /// flight. The spawn's own ask is `send_initialize`'s.
    pub(crate) fn query_usage(&self) {
        let in_flight = self
            .pending
            .lock()
            .expect("pending mutex")
            .values()
            .any(|pending| pending.kind == PendingControlKind::GetUsage);
        if in_flight {
            return;
        }
        self.fold.lock().expect("fold mutex").note_usage_asked();
        self.send_hub_control(serde_json::json!({"subtype": "get_usage", "skip_behaviors": true}), PendingControlKind::GetUsage);
    }

    /// [`Self::ingest_line`] for one line of the child of `epoch`: a
    /// retired or replaced child's late lines — a status or init frame
    /// naming its old permission mode, a stale delta — never reach the
    /// fold, exactly as its end of stream does not.
    pub fn ingest_line_of(&self, epoch: u64, line: &str) {
        if self.child_epoch.load(Ordering::SeqCst) != epoch {
            return;
        }
        self.ingest_line(line);
    }

    /// The current child's stdout ended (`epoch` is the one
    /// [`Self::begin_child`] gave it; a retired or replaced child's end is
    /// ignored): whatever turn it was running can never finish, so close it with an error card naming
    /// `reason` (see [`ClaudeFold::abandon_live_turns`]), forget every
    /// control request it will never answer, then report the lost
    /// connection. The live pump calls this once, after its last line —
    /// the same function the closed-stream tests drive.
    pub fn ingest_end_of_stream(&self, epoch: u64, reason: &str) {
        if self.child_epoch.load(Ordering::SeqCst) != epoch {
            return;
        }
        if self.child_lost.swap(true, Ordering::SeqCst) {
            return;
        }
        let (session_id, deltas) = {
            let mut fold = self.fold.lock().expect("fold mutex");
            let session_id = fold.session_id().map(str::to_owned);
            (session_id, fold.abandon_live_turns(reason))
        };
        self.forget_pending();
        if !deltas.is_empty() {
            let _ = self.tx.send(ProviderEvent::Deltas { session_id, deltas });
        }
        let _ = self.tx.send(ProviderEvent::ConnectionLost { reason: reason.to_owned() });
        self.mcp_settled.notify_all();
    }

    /// Confirm every queued answer, then refuse every request the child
    /// left unanswered past [`CONTROL_CONFIRM_TIMEOUT`]. Runs after each
    /// folded line and at each dispatch, so a refusal lands even when the
    /// child answers nothing more.
    pub fn drain_confirmations(&self) {
        let outcomes = self.fold.lock().expect("fold mutex").drain_control_outcomes();
        for outcome in outcomes {
            self.confirm_outcome(
                &outcome.request_id,
                &outcome.subtype,
                outcome.error.as_deref(),
                outcome.models,
                outcome.mcp_servers,
                outcome.usage,
            );
        }
        self.expire_timeouts();
        self.mcp_settled.notify_all();
    }

    /// Confirm one answer against its pending request: `success` finalises
    /// the optimistic record (an `initialize` reply restates the catalog),
    /// `error` rolls back and banners. A foreign id — or a subtype that is
    /// neither — changes nothing: a non-answer stays pending until its
    /// timeout, a stray never moves state.
    fn confirm_outcome(
        &self,
        request_id: &str,
        subtype: &str,
        error: Option<&str>,
        models: Vec<crate::frame::CatalogModel>,
        mcp_servers: Option<Vec<crate::argv::McpServerStatus>>,
        usage: Option<crate::account::RateLimitInfo>,
    ) {
        let Some(pending) = self.pending.lock().expect("pending mutex").remove(request_id) else {
            return;
        };
        match subtype {
            "success" => match pending.kind {
                PendingControlKind::Initialize => {
                    self.fold.lock().expect("fold mutex").set_catalog(models);
                    // The view asked for the list at attach, usually before
                    // this answer: tell it the catalog is here. Unnamed yet
                    // (the answer beat the open's return), the attach-time
                    // ask comes after and already finds it.
                    if let Some(session_id) = self.settings().session_id.clone() {
                        let _ = self.tx.send(ProviderEvent::ModelCatalogChanged { session_id });
                    }
                }
                PendingControlKind::SetModel { wanted, .. } => {
                    let mut settings = self.settings();
                    if settings.model.as_deref() == Some(wanted.as_str()) {
                        settings.confirmed_model = Some(wanted);
                    }
                }
                PendingControlKind::McpStatus => {
                    if let Some(servers) = mcp_servers {
                        self.refresh_mcp_denies(&servers);
                    }
                }
                PendingControlKind::GetUsage => {
                    if let Some(info) = usage {
                        self.fold.lock().expect("fold mutex").observe_polled_usage(info);
                    }
                }
                PendingControlKind::ApplyReadOnly { mode: PermissionMode::DenyUnmatched, denies } => {
                    // The child holds these denies now — the only moment
                    // they count as held.
                    let mut settings = self.settings();
                    let mcp = &mut settings.mcp;
                    if mcp.in_flight.as_ref().is_some_and(|(id, _)| *id == pending.request_id) {
                        mcp.in_flight = None;
                        mcp.confirmed = denies;
                    }
                }
                _ => {}
            },
            "error" => {
                self.refuse(pending, &error_reason(error));
            }
            _ => {
                // Neither confirmation nor refusal: the child said
                // something else under our id, so the request stays
                // pending and its timeout still guards it.
                self.pending
                    .lock()
                    .expect("pending mutex")
                    .insert(pending.request_id.clone(), pending);
            }
        }
    }

    /// Refuse every request unanswered past [`CONTROL_CONFIRM_TIMEOUT`]:
    /// silence is a refusal with a clear message, handled exactly like a
    /// CLI `error`.
    fn expire_timeouts(&self) {
        let now = Instant::now();
        let stale: Vec<PendingControl> = {
            let mut pending = self.pending.lock().expect("pending mutex");
            let ids: Vec<String> = pending
                .iter()
                .filter(|(_, request)| now.duration_since(request.sent_at) > CONTROL_CONFIRM_TIMEOUT)
                .map(|(id, _)| id.clone())
                .collect();
            ids.into_iter().filter_map(|id| pending.remove(&id)).collect()
        };
        for pending in stale {
            self.refuse(pending, &format!("no answer arrived within {}s", CONTROL_CONFIRM_TIMEOUT.as_secs()));
        }
    }

    /// A refused or undelivered switch restores only the pick still on record.
    pub(crate) fn restore_model(&self, wanted: Option<&str>, previous: Option<String>, previous_fold: Option<&str>) -> bool {
        {
            let mut settings = self.settings();
            if wanted.is_some_and(|wanted| settings.model.as_deref() != Some(wanted)) {
                return false;
            }
            settings.model = previous;
        }
        let mut fold = self.fold.lock().expect("fold mutex");
        match previous_fold {
            Some(model) => fold.set_model(model),
            None => fold.clear_model(),
        }
        true
    }

    /// Refuse one tracked request: roll back what its optimistic send
    /// recorded, and surface the reason. A request superseded by a newer
    /// pick (the recorded value already moved on) drops silently — the
    /// newer request owns the state and answers for itself.
    fn refuse(&self, pending: PendingControl, reason: &str) {
        match pending.kind {
            PendingControlKind::Interrupt => {
                eprintln!(
                    "[provider-claude-code] interrupt {} refused ({}); Stop ends the child instead",
                    pending.request_id, reason
                );
            }
            PendingControlKind::Initialize => {
                eprintln!(
                    "[provider-claude-code] initialize {} refused ({}); keeping the fallback catalog",
                    pending.request_id, reason
                );
            }
            PendingControlKind::GetUsage => {
                eprintln!(
                    "[provider-claude-code] get_usage {} refused ({}); the meter waits for a turn's rate_limit_event",
                    pending.request_id, reason
                );
            }
            PendingControlKind::McpStatus => {
                eprintln!(
                    "[provider-claude-code] mcp_status {} refused ({}); the next dispatch asks again",
                    pending.request_id, reason
                );
            }
            PendingControlKind::SetModel { wanted, previous, previous_fold } => {
                let actual = previous.clone().unwrap_or_else(|| "(no model recorded)".into());
                if self.restore_model(Some(&wanted), previous, previous_fold.as_deref()) {
                    self.emit_control_notice(ControlNoticeKind::ModelRejected,
                        format!("Claude Code rejected the model change to \"{wanted}\" ({reason}); still on \"{actual}\"."));
                }
            }
            PendingControlKind::SetPermissionMode(wanted) => {
                self.emit_control_notice(
                    ControlNoticeKind::ModeRejected,
                    format!(
                        "Claude Code rejected the approval mode change to \"{}\" ({reason}).",
                        wanted.label()
                    ),
                );
            }
            PendingControlKind::SetPlanMode(on) => {
                self.emit_control_notice(
                    ControlNoticeKind::ModeRejected,
                    format!(
                        "Claude Code rejected {} plan mode ({reason}).",
                        if on { "entering" } else { "leaving" }
                    ),
                );
            }
            PendingControlKind::ApplyReadOnly { mode, .. } => {
                let relaunch = {
                    let mut settings = self.settings();
                    if settings.mcp.in_flight.as_ref().is_some_and(|(id, _)| *id == pending.request_id) {
                        settings.mcp.in_flight = None;
                    }
                    let effort = settings.effort.clone();
                    settings.schedule_relaunch(effort.as_deref())
                };
                let what = if mode == PermissionMode::DenyUnmatched { "add the Read-only rules" } else { "change the rules for Baaz's tools" };
                let mut text = format!("Claude Code refused to {what} ({reason})");
                text.push_str(if relaunch { "; falling back to a resume relaunch." } else { "." });
                self.emit_control_notice(ControlNoticeKind::ModeRejected, text);
            }
            PendingControlKind::ApplyEffort { wanted, previous } => {
                let relaunch = {
                    let mut settings = self.settings();
                    if settings.effort != wanted {
                        return;
                    }
                    settings.effort = previous;
                    settings.schedule_relaunch(wanted.as_deref())
                };
                let shown = wanted.as_deref().filter(|level| !level.is_empty()).unwrap_or("Default");
                let mut text = format!("Claude Code rejected the effort change to \"{shown}\" ({reason})");
                text.push_str(if relaunch { "; falling back to a resume relaunch." } else { "; no session is held, so the level stays off." });
                self.emit_control_notice(ControlNoticeKind::EffortRejected, text);
            }
        }
    }

    /// Send a control notice on the owning session's event stream.
    pub(crate) fn emit_control_notice(&self, kind: ControlNoticeKind, text: String) {
        if let Some(session_id) = self.settings().session_id.clone() {
            let _ = self.tx.send(ProviderEvent::ControlNotice { session_id, kind, text });
        }
    }
}

/// The refusal reason to banner: the CLI's text when it named one, a plain
/// fallback when it refused bare. The fallback lives at the confirmation
/// site — the decoder reports `None`, never a guess.
fn error_reason(error: Option<&str>) -> String {
    error
        .filter(|text| !text.trim().is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| "the child refused without naming a reason".into())
}
