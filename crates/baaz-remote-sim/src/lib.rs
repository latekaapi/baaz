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
    Answer as AuiAnswer, ApprovalState, Block, DiffKind, MarkerKind, PermissionMode, PlanState, Session, ToolBody, Turn,
    TurnMeta,
};
use baaz_core::sidebar::local_started_row;
use baaz_remote::asks::pending_asks;
use baaz_remote::command::{MacView, SessionFacts};
use baaz_remote::endpoint::{Applied, Endpoint, Model};
use baaz_remote::fold::fold_recording;
use baaz_remote::rows::{project_row, with_asks};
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
            });
        }
        mac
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
        let mut entry = local_started_row(sid, sim.title.clone(), Some(PROJECT_ID.into()), Some("/demo".into()), at);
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
        let mut row = with_asks(project_row(&entry).expect("sim rows are visible"), &asks);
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
        }
    }

    fn providers() -> Vec<ProviderInfo> {
        vec![
            ProviderInfo { id: "claude-code".into(), label: "Claude Code".into(), enabled: true, caps: vec!["plan".into(), "stop".into()] },
            ProviderInfo { id: "codex".into(), label: "Codex".into(), enabled: true, caps: vec!["stop".into()] },
            ProviderInfo { id: "muse".into(), label: "Muse".into(), enabled: false, caps: vec![] },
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
            Op::NewSession { provider, prompt, model, .. } => {
                self.counter += 1;
                let n = self.counter;
                let sid = format!("sim-new-{n}");
                let mut session = Session::new(sid.clone(), aui_protocol::Provider::Claude, model.clone().unwrap_or_default(), "/demo");
                session.mode = PermissionMode::OnRequest;
                let mut sim = SimSession {
                    session,
                    title: prompt.chars().take(60).collect(),
                    provider: provider.clone(),
                    busy: false,
                    unread: false,
                    updated: now,
                };
                reply_to(&mut sim, n, prompt, now);
                // Its row goes out as a list change, from `changed`.
                self.sessions.insert(sid.clone(), sim);
                (ack(Some(serde_json::json!({ "sid": sid }))), Some(sid))
            }
            Op::DiffFiles { sid, .. } => {
                let files = edits(&self.sessions[sid].session)
                    .iter()
                    .map(|d| DiffEntry { path: d.path.clone(), kind: "modified".into(), plus: d.added, minus: d.removed })
                    .collect();
                (MacMsg::DiffFiles(DiffFiles { req: cmd.cmd_id.clone(), files }), None)
            }
            Op::DiffFile { sid, path, .. } => {
                let mut budget = DIFF_LINE_CAP;
                let hunks = edits(&self.sessions[sid].session)
                    .into_iter()
                    .filter(|d| &d.path == path)
                    .flat_map(|d| d.hunks)
                    .map(|hunk| {
                        let lines: Vec<DiffLine> = hunk
                            .lines
                            .iter()
                            .take(budget)
                            .map(|line| DiffLine {
                                k: match line.kind {
                                    DiffKind::Add => "+",
                                    DiffKind::Del => "-",
                                    DiffKind::Context => " ",
                                }
                                .into(),
                                text: line.text.clone(),
                            })
                            .collect();
                        budget -= lines.len();
                        DiffHunk { header: hunk.header.clone(), lines }
                    })
                    .filter(|hunk| !hunk.lines.is_empty())
                    .collect();
                (MacMsg::DiffFile(DiffFile { req: cmd.cmd_id.clone(), path: path.clone(), hunks }), None)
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
        self.sessions.keys().map(|sid| self.row_of(sid)).collect()
    }

    fn projects(&self) -> Vec<Project> {
        vec![Project { id: PROJECT_ID.into(), name: "demo".into(), folder: "demo".into(), ..Project::default() }]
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
        vec!["browse".into(), "older".into()]
    }
}

impl MacView for SimModel {
    fn session(&self, sid: &str) -> Option<SessionFacts> {
        let sim = self.sessions.get(sid)?;
        let caps = Self::providers().into_iter().find(|p| p.id == sim.provider).map(|p| p.caps).unwrap_or_default();
        Some(SessionFacts { caps, asks: pending_asks(&sim.session) })
    }

    fn project_folder_exists(&self, project_id: &str) -> Option<bool> {
        (project_id == PROJECT_ID).then_some(true)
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

/// Every edit diff in a session, in order.
fn edits(session: &Session) -> Vec<aui_protocol::Diff> {
    session
        .turns
        .iter()
        .flat_map(|turn| turn.blocks())
        .flat_map(|block| match block {
            Block::ToolCall { .. } => block.as_tool_call().into_iter().collect::<Vec<_>>(),
            Block::ToolGroup { calls, .. } => calls.clone(),
            _ => Vec::new(),
        })
        .filter_map(|call| match call.body {
            ToolBody::Edit { diff } => Some(diff),
            _ => None,
        })
        .collect()
}
