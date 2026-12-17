//! A headless Mac for the phone companion (spec §1 "Headless Mac").
//!
//! [`SimMac`] plays one Mac: it folds recorded sessions through the
//! providers' own `replay()` into sessions, serves the list stream and one
//! stream per subscribed session over the `baaz-remote/1` wire, and applies
//! the phone's commands to a scripted model — `decide` settles the card,
//! `send` adds the person's turn and a canned reply, `answer` and `plan`
//! settle their cards, `new_session` starts a session from the prompt. It
//! never starts a provider CLI and never runs a real turn.
//!
//! Connections are numbered by the caller ([`ConnId`]); [`SimMac::handle`]
//! answers one phone message with every message the Mac sends because of
//! it, to that connection and to others subscribed to what changed.

pub mod phone;
pub mod relay;
pub mod state;

use std::collections::BTreeMap;

use aui_protocol::{
    Answer as AuiAnswer, ApprovalState, Block, MarkerKind, PermissionMode, PlanState, Session, Turn,
    TurnMeta,
};
use baaz_core::sidebar::local_started_row;
use baaz_remote::asks::pending_asks;
use baaz_remote::command::{MacView, SessionFacts};
use baaz_remote::endpoint::{Applied, Endpoint, Model};
use baaz_remote::fold::fold_recording;
use baaz_remote::rows::{browse_row, with_asks};
use baaz_remote::wire::*;
use chrono::{Local, TimeZone};

pub use baaz_remote::endpoint::ConnId;

/// The project every sim session belongs to.
pub const PROJECT_ID: &str = "p-demo";

/// How a recording is cut before folding: whole, or up to its first ask so
/// the card still waits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cut {
    /// The whole recording.
    Whole,
    /// Up to and including the first `can_use_tool` request.
    BeforeFirstAsk,
}

/// The demo sessions: (session id, title, fixture under
/// `fixtures/claude-code`, cut).
pub const DEMO: &[(&str, &str, &str, Cut)] = &[
    ("sim-approval", "Ping the bridge tool", "permission.jsonl", Cut::BeforeFirstAsk),
    ("sim-question", "Pick a test framework", "ask-user-question.jsonl", Cut::Whole),
    ("sim-plan", "Plan the refactor", "synthetic-plan-approval.jsonl", Cut::Whole),
    ("sim-edit", "Fix the greeting", "edit.jsonl", Cut::Whole),
    ("sim-todo", "Work through the list", "todo.jsonl", Cut::Whole),
];

/// The fixtures folder in this checkout.
pub fn fixtures_dir() -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/claude-code")
}

/// Fold one recording, cut as asked.
pub fn fold_fixture(sid: &str, text: &str, cut: Cut) -> Option<Session> {
    let text = match cut {
        Cut::Whole => text.to_owned(),
        Cut::BeforeFirstAsk => {
            let lines: Vec<&str> = text.lines().collect();
            let at = lines.iter().position(|l| l.contains("\"control_request\"") && l.contains("can_use_tool"))?;
            lines[..=at].join("\n")
        }
    };
    fold_recording(sid, &text)
}

/// One session the sim serves.
pub struct SimSession {
    pub session: Session,
    pub title: String,
    pub provider: String,
    pub busy: bool,
    pub unread: bool,
    pub updated: u64,
    /// What the phone changed on it.
    pub extras: SimExtras,
}

/// A sim session's settings beyond its transcript: what the phone's
/// controls and manage ops change.
#[derive(Clone, Debug)]
pub struct SimExtras {
    /// The person's name for it; none shows the title.
    pub name: Option<String>,
    pub effort: Option<String>,
    pub archived: bool,
    pub project_id: String,
    /// Only kept, no lane running: no controls until a message wakes it.
    pub kept: bool,
}

impl Default for SimExtras {
    fn default() -> Self {
        Self { name: None, effort: Some("medium".into()), archived: false, project_id: PROJECT_ID.into(), kept: false }
    }
}

/// The second project: its default mode is narrower than the demo's, so a
/// phone cannot widen a session there past Ask.
pub const NOTES_ID: &str = "p-notes";
/// Turns in the demo's long session (`sim-long`).
pub const LONG_TURNS: usize = 400;
/// Quiet sessions in the demo project, past one Browse page with the rest.
pub const QUIET_SESSIONS: usize = 60;

/// The modes a phone may pick on the sim (never Full access), with labels.
const SIM_MODES: [(&str, &str); 3] = [("onRequest", "Auto"), ("promptUnmatched", "Ask"), ("denyUnmatched", "Read-only")];
/// The effort levels the sim offers.
const SIM_EFFORTS: [&str; 3] = ["low", "medium", "high"];

/// The models each sim provider offers.
fn sim_models(provider: &str) -> Vec<Choice> {
    let ids: &[(&str, &str)] = match provider {
        "claude-code" => &[("sonnet", "Sonnet"), ("opus", "Opus")],
        "codex" => &[("gpt-5", "GPT-5"), ("gpt-5-mini", "GPT-5 mini")],
        _ => &[],
    };
    ids.iter().map(|(id, label)| Choice { id: (*id).into(), label: (*label).into() }).collect()
}

fn sim_modes() -> Vec<Choice> {
    SIM_MODES.iter().map(|(id, label)| Choice { id: (*id).into(), label: (*label).into() }).collect()
}

/// The sim's sessions and scripted model: what [`Endpoint`] serves.
pub struct SimModel {
    pub name: String,
    sessions: BTreeMap<String, SimSession>,
    counter: u64,
}

/// One headless Mac: its sessions, and the protocol state of its phones.
pub struct SimMac {
    pub name: String,
    model: SimModel,
    endpoint: Endpoint,
}

fn refuse(cmd: &Cmd, code: ErrorCode, message: &str) -> MacMsg {
    MacMsg::Error(WireError { cmd_id: Some(cmd.cmd_id.clone()), code, message: message.into() })
}

/// A mode by its wire id.
fn parse_mode(id: &str) -> Option<PermissionMode> {
    serde_json::from_value(serde_json::Value::String(id.into())).ok()
}

fn mode_name(mode: PermissionMode) -> String {
    serde_json::to_value(mode).ok().and_then(|v| v.as_str().map(str::to_owned)).unwrap_or_default()
}

impl SimMac {
    /// A Mac named `name` with no sessions; `epoch` is its stream epoch (a
    /// real bridge draws it at random per start).
    pub fn new(name: impl Into<String>, epoch: u64) -> Self {
        let name = name.into();
        Self { name: name.clone(), model: SimModel { name, sessions: BTreeMap::new(), counter: 0 }, endpoint: Endpoint::new(epoch) }
    }

    /// A Mac serving the [`DEMO`] sessions from `fixtures`.
    pub fn demo(name: impl Into<String>, epoch: u64, fixtures: &std::path::Path) -> Self {
        let mut mac = Self::new(name, epoch);
        for (i, (sid, title, file, cut)) in DEMO.iter().enumerate() {
            let Ok(text) = std::fs::read_to_string(fixtures.join(file)) else { continue };
            let Some(session) = fold_fixture(sid, &text, *cut) else { continue };
            let busy = !pending_asks(&session).is_empty();
            mac.add(SimSession {
                session,
                title: (*title).into(),
                provider: "claude-code".into(),
                busy,
                unread: !busy,
                updated: 1_765_800_000_000 - i as u64 * 60_000,
                extras: SimExtras::default(),
            });
        }
        mac.add_browse_demo();
        mac
    }

    /// Sessions to browse and page through: a 400-turn session in notes,
    /// an archived one, and enough quiet sessions in demo that its project
    /// screen pages (more than one Browse page of 50).
    fn add_browse_demo(&mut self) {
        let base = 1_765_700_000_000u64;
        let quiet = |sid: String, title: String, turns: Vec<Turn>, updated: u64, extras: SimExtras| {
            let mut session = Session::new(sid, aui_protocol::Provider::Codex, "gpt-5", "/demo");
            session.turns = turns;
            SimSession { session, title, provider: "codex".into(), busy: false, unread: false, updated, extras }
        };
        let said = |id: String, user: bool, text: String| {
            if user {
                Turn::User { id, text, attachments: vec![], mentions: vec![], timestamp: None }
            } else {
                Turn::Assistant { id, blocks: vec![Block::Text { text, streaming: false }], meta: aui_protocol::TurnMeta::default(), timestamp: None }
            }
        };
        let long = (0..LONG_TURNS).map(|n| said(format!("long-{n}"), n % 2 == 0, format!("Turn {n} of the long session"))).collect();
        self.add(quiet("sim-long".into(), "Read the whole history".into(), long, base, SimExtras { project_id: NOTES_ID.into(), ..SimExtras::default() }));
        let old = vec![said("old-0".into(), true, "Tidy the old branch".into())];
        self.add(quiet("sim-old".into(), "Tidy the old branch".into(), old, base - 1, SimExtras { archived: true, ..SimExtras::default() }));
        for n in 0..QUIET_SESSIONS {
            let turns = vec![said(format!("q{n}-0"), true, format!("Quiet task {n}"))];
            self.add(quiet(format!("sim-quiet-{n:02}"), format!("Quiet task {n}"), turns, base - 10_000 - n as u64 * 60_000, SimExtras { kept: true, ..SimExtras::default() }));
        }
    }

    /// Serve one more session.
    pub fn add(&mut self, session: SimSession) {
        self.model.sessions.insert(session.session.id.clone(), session);
    }

    /// The stream epoch.
    pub fn epoch(&self) -> u64 {
        self.endpoint.epoch()
    }

    /// A served session.
    pub fn session(&self, sid: &str) -> Option<&SimSession> {
        self.model.sessions.get(sid)
    }

    /// The session ids served, sorted.
    pub fn session_ids(&self) -> Vec<String> {
        self.model.sessions.keys().cloned().collect()
    }

    /// Commands applied, in order (`op` name and session).
    pub fn applied(&self) -> &[(String, String)] {
        &self.endpoint.applied
    }

    /// A phone connection closed: it is subscribed to nothing.
    pub fn disconnect(&mut self, conn: ConnId) {
        self.endpoint.disconnect(conn);
    }

    /// Answer one message from `conn` at `now` (ms): every message the Mac
    /// sends because of it, with the connection each goes to.
    pub fn handle(&mut self, conn: ConnId, msg: PhoneMsg, now: u64) -> Vec<(ConnId, MacMsg)> {
        self.endpoint.handle(&mut self.model, conn, msg, now)
    }

    /// After `sid` changed outside a command: its row and its stream.
    pub fn changed(&mut self, sid: &str) -> Vec<(ConnId, MacMsg)> {
        self.endpoint.changed(&self.model, sid)
    }
}

impl SimModel {
    fn row_of(&self, sid: &str) -> Row {
        let sim = &self.sessions[sid];
        let at = Local.timestamp_millis_opt(sim.updated as i64).single().unwrap_or_else(Local::now);
        let title = sim.extras.name.clone().unwrap_or_else(|| sim.title.clone());
        let mut entry = local_started_row(sid, title, Some(sim.extras.project_id.clone()), Some("/demo".into()), at);
        entry.archived = sim.extras.archived;
        entry.running = sim.busy;
        entry.unread = sim.unread;
        let asks = pending_asks(&sim.session);
        match asks.first() {
            Some(ask) if ask.kind == AskKind::Approval => entry.approval_command = Some(ask.detail.clone()),
            Some(ask) if ask.kind == AskKind::Question => entry.pending_question = Some(ask.detail.clone()),
            _ => {}
        }
        entry.last_ask = sim.session.turns.iter().rev().find_map(|t| match t {
            Turn::User { text, .. } => Some(text.clone()),
            _ => None,
        });
        let mut row = with_asks(browse_row(&entry).expect("sim rows are never hidden"), &asks);
        row.provider = sim.provider.clone();
        row
    }

    fn header_of(&self, sid: &str) -> SessHeader {
        let sim = &self.sessions[sid];
        SessHeader {
            title: sim.title.clone(),
            provider: sim.provider.clone(),
            model: sim.session.model.clone(),
            mode: mode_name(sim.session.mode),
            plan: sim.session.plan,
            cwd_name: "demo".into(),
            branch: sim.session.branch.clone(),
            busy: sim.busy,
            controls: (!sim.extras.kept).then(|| Box::new(self.controls_of(sid))),
        }
    }

    /// Every sim session is live: its controls are its provider's catalog.
    fn controls_of(&self, sid: &str) -> Controls {
        let sim = &self.sessions[sid];
        let mut models = sim_models(&sim.provider);
        if !sim.session.model.is_empty() && !models.iter().any(|m| m.id == sim.session.model) {
            models.push(Choice { id: sim.session.model.clone(), label: sim.session.model.clone() });
        }
        Controls {
            models,
            model: Some(sim.session.model.clone()).filter(|m| !m.is_empty()),
            efforts: SIM_EFFORTS.iter().map(|e| (*e).into()).collect(),
            effort: sim.extras.effort.clone(),
            modes: sim_modes(),
            mode: Some(mode_name(sim.session.mode)),
            plan: (sim.provider == "claude-code").then_some(sim.session.plan),
        }
    }

    fn providers() -> Vec<ProviderInfo> {
        vec![
            ProviderInfo { id: "claude-code".into(), label: "Claude Code".into(), enabled: true, caps: vec!["plan".into(), "stop".into(), "models".into()], models: sim_models("claude-code"), efforts: SIM_EFFORTS.iter().map(|e| (*e).into()).collect(), modes: sim_modes() },
            ProviderInfo { id: "codex".into(), label: "Codex".into(), enabled: true, caps: vec!["stop".into(), "models".into()], models: sim_models("codex"), efforts: SIM_EFFORTS.iter().map(|e| (*e).into()).collect(), modes: sim_modes() },
            ProviderInfo { id: "muse".into(), label: "Muse".into(), enabled: false, caps: vec![], ..ProviderInfo::default() },
        ]
    }

    /// Apply a checked command to the scripted model: the reply, and the
    /// session it changed.
    fn apply_cmd(&mut self, cmd: &Cmd, now: u64) -> (MacMsg, Option<String>) {
        let ack = |result: Option<serde_json::Value>| MacMsg::Ack(Ack { cmd_id: cmd.cmd_id.clone(), ok: true, result });
        match &cmd.op {
            Op::Decide { sid, ask_id, choice } => {
                let answer = self.sessions.get(sid).and_then(|s| {
                    pending_asks(&s.session).into_iter().find(|a| &a.id == ask_id).and_then(|a| {
                        a.options.into_iter().find(|o| &o.choice == choice).map(|o| o.answer)
                    })
                });
                let sim = self.sessions.get_mut(sid).expect("checked");
                for block in blocks_mut(&mut sim.session) {
                    if let Block::Approval { id, state, .. } = block {
                        if id == ask_id {
                            *state = match answer {
                                Some(Answer::Deny) | None => ApprovalState::Denied,
                                Some(Answer::Once) => ApprovalState::AllowedOnce { exit_code: 0, duration_ms: 12 },
                                Some(_) => ApprovalState::AllowedForSession { exit_code: 0, duration_ms: 12 },
                            };
                        }
                    }
                }
                settle(sim, now);
                (ack(None), Some(sid.clone()))
            }
            Op::Answer { sid, ask_id, selected } => {
                let sim = self.sessions.get_mut(sid).expect("checked");
                for block in blocks_mut(&mut sim.session) {
                    if let Block::Question { id, answer, .. } = block {
                        if id == ask_id {
                            *answer = Some(AuiAnswer { selected: selected.clone(), other: None });
                        }
                    }
                }
                settle(sim, now);
                (ack(None), Some(sid.clone()))
            }
            Op::Plan { sid, ask_id, action } => {
                let sim = self.sessions.get_mut(sid).expect("checked");
                for block in blocks_mut(&mut sim.session) {
                    if let Block::Plan { id, state, .. } = block {
                        if id == ask_id {
                            *state = match action {
                                PlanAction::Accept => PlanState::Accepted,
                                // The gate refuses an unknown action.
                                PlanAction::Reject | PlanAction::Unknown => PlanState::Rejected,
                            };
                        }
                    }
                }
                settle(sim, now);
                (ack(None), Some(sid.clone()))
            }
            Op::Send { sid, text } => {
                self.counter += 1;
                let n = self.counter;
                let sim = self.sessions.get_mut(sid).expect("checked");
                // A message wakes a kept session, as on the Mac.
                sim.extras.kept = false;
                reply_to(sim, n, text, now);
                (ack(None), Some(sid.clone()))
            }
            Op::Stop { sid } => {
                let sim = self.sessions.get_mut(sid).expect("checked");
                if let Some(Turn::Assistant { blocks, .. }) = sim.session.turns.last_mut() {
                    blocks.push(Block::Marker { kind: MarkerKind::TurnCancelled, text: String::new() });
                }
                settle(sim, now);
                (ack(None), Some(sid.clone()))
            }
            Op::NewSession { project_id, provider, prompt, model, effort, mode } => {
                self.counter += 1;
                let n = self.counter;
                let sid = format!("sim-new-{n}");
                let mut session = Session::new(sid.clone(), aui_protocol::Provider::Claude, model.clone().unwrap_or_default(), "/demo");
                // No pick: the project's phone default, as the Mac starts it.
                let cap = if project_id == NOTES_ID { PermissionMode::PromptUnmatched } else { PermissionMode::OnRequest };
                session.mode = mode.as_deref().and_then(parse_mode).unwrap_or(cap);
                let mut sim = SimSession {
                    session,
                    title: prompt.chars().take(60).collect(),
                    provider: provider.clone(),
                    busy: false,
                    unread: false,
                    updated: now,
                    extras: SimExtras { effort: effort.clone().or(Some("medium".into())), project_id: project_id.clone(), ..SimExtras::default() },
                };
                reply_to(&mut sim, n, prompt, now);
                // Its row goes out as a list change, from `changed`.
                self.sessions.insert(sid.clone(), sim);
                (ack(Some(serde_json::json!({ "sid": sid }))), Some(sid))
            }
            // Answered by the endpoint from the turns, before it applies.
            Op::DiffFiles { .. } | Op::DiffFile { .. } => (refuse(cmd, ErrorCode::Unsupported, "Diffs are read, not applied"), None),
            Op::SetModel { sid, model } => {
                self.sessions.get_mut(sid).expect("checked").session.model = model.clone();
                (ack(None), Some(sid.clone()))
            }
            Op::SetEffort { sid, effort } => {
                self.sessions.get_mut(sid).expect("checked").extras.effort = Some(effort.clone());
                (ack(None), Some(sid.clone()))
            }
            Op::SetMode { sid, mode } => {
                let sim = self.sessions.get_mut(sid).expect("checked");
                sim.session.mode = parse_mode(mode).unwrap_or(sim.session.mode);
                (ack(None), Some(sid.clone()))
            }
            Op::SetPlan { sid, on } => {
                self.sessions.get_mut(sid).expect("checked").session.plan = *on;
                (ack(None), Some(sid.clone()))
            }
            Op::Rename { sid, name } => {
                let name = name.trim();
                self.sessions.get_mut(sid).expect("checked").extras.name = (!name.is_empty()).then(|| name.to_owned());
                (ack(None), Some(sid.clone()))
            }
            Op::Archive { sid } | Op::Unarchive { sid } => {
                let sim = self.sessions.get_mut(sid).expect("checked");
                let archive = matches!(cmd.op, Op::Archive { .. });
                if sim.busy && archive {
                    return (refuse(cmd, ErrorCode::MacBusy, "It is working: stop it first"), None);
                }
                sim.extras.archived = archive;
                (ack(None), Some(sid.clone()))
            }
            Op::Move { sid, project_id } => {
                if project_id != PROJECT_ID && project_id != NOTES_ID {
                    return (refuse(cmd, ErrorCode::BadRequest, "Unknown project"), None);
                }
                self.sessions.get_mut(sid).expect("checked").extras.project_id = project_id.clone();
                (ack(None), Some(sid.clone()))
            }
            Op::Unsupported => (MacMsg::Error(WireError { cmd_id: Some(cmd.cmd_id.clone()), code: ErrorCode::Unsupported, message: String::new() }), None),
        }
    }

}

impl Model for SimModel {
    fn mac_name(&self) -> String {
        self.name.clone()
    }

    fn rows(&self) -> Vec<Row> {
        self.sessions.iter().filter(|(_, s)| !s.extras.archived).map(|(sid, _)| self.row_of(sid)).collect()
    }

    fn browse_rows(&self) -> Vec<Row> {
        self.sessions.keys().map(|sid| self.row_of(sid)).collect()
    }

    fn projects(&self) -> Vec<Project> {
        // Counted as the real Mac counts: shown sessions, those needing the
        // person, and the latest activity.
        let rows = self.rows();
        [(PROJECT_ID, "demo"), (NOTES_ID, "notes")]
            .into_iter()
            .map(|(id, name)| {
                let mine: Vec<&Row> = rows.iter().filter(|r| r.project_id.as_deref() == Some(id)).collect();
                Project {
                    id: id.into(),
                    name: name.into(),
                    folder: name.into(),
                    sessions: mine.len() as u32,
                    needs_you: mine.iter().filter(|r| r.state == RowState::NeedsYou).count() as u32,
                    updated: mine.iter().map(|r| r.updated).max().unwrap_or_default(),
                }
            })
            .collect()
    }

    fn providers(&self) -> Vec<ProviderInfo> {
        Self::providers()
    }

    fn header(&self, sid: &str) -> Option<SessHeader> {
        self.sessions.contains_key(sid).then(|| self.header_of(sid))
    }

    fn transcript(&self, sid: &str) -> Option<&Session> {
        self.sessions.get(sid).map(|s| &s.session)
    }

    fn apply(&mut self, cmd: &Cmd, now: u64) -> Applied {
        let (reply, touched) = self.apply_cmd(cmd, now);
        Applied::Now(Box::new(reply), touched)
    }

    fn features(&self) -> Vec<String> {
        vec!["browse".into(), "older".into(), "controls".into(), "manage".into()]
    }
}

impl MacView for SimModel {
    fn session(&self, sid: &str) -> Option<SessionFacts> {
        let sim = self.sessions.get(sid)?;
        let caps = Self::providers().into_iter().find(|p| p.id == sim.provider).map(|p| p.caps).unwrap_or_default();
        let mode_cap = self.start_mode(&sim.extras.project_id, &sim.provider);
        let controls = (!sim.extras.kept).then(|| self.controls_of(sid));
        Some(SessionFacts { caps, asks: pending_asks(&sim.session), controls, mode_cap })
    }

    fn project_folder_exists(&self, project_id: &str) -> Option<bool> {
        (project_id == PROJECT_ID || project_id == NOTES_ID).then_some(true)
    }

    fn start_mode(&self, project_id: &str, _provider: &str) -> Option<String> {
        Some(if project_id == NOTES_ID { "promptUnmatched" } else { "onRequest" }.into())
    }

    fn provider(&self, id: &str) -> Option<ProviderInfo> {
        Self::providers().into_iter().find(|p| p.id == id)
    }
}

fn blocks_mut(session: &mut Session) -> impl Iterator<Item = &mut Block> {
    session.turns.iter_mut().flat_map(|turn| match turn {
        Turn::Assistant { blocks, .. } => blocks.iter_mut(),
        Turn::User { .. } => [].iter_mut(),
    })
}

/// The scripted model after a card settles: the turn finishes.
fn settle(sim: &mut SimSession, now: u64) {
    sim.busy = !pending_asks(&sim.session).is_empty();
    sim.unread = true;
    sim.updated = now;
    for block in blocks_mut(&mut sim.session) {
        if let Block::Text { streaming, .. } = block {
            *streaming = false;
        }
    }
}

/// The scripted model's answer to the person: their turn, and a canned reply.
fn reply_to(sim: &mut SimSession, n: u64, text: &str, now: u64) {
    sim.session.turns.push(Turn::User { id: format!("u-sim-{n}"), text: text.into(), attachments: vec![], mentions: vec![], timestamp: Some(now) });
    sim.session.turns.push(Turn::Assistant {
        id: format!("a-sim-{n}"),
        blocks: vec![Block::text(format!("Done: {text}"))],
        meta: TurnMeta::default(),
        timestamp: Some(now),
    });
    sim.busy = false;
    sim.unread = true;
    sim.updated = now;
}

