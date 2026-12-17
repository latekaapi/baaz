//! The Mac's side of `baaz-remote/1`, whatever the Mac is: the phone's
//! hello, the list stream, one stream per subscribed session, the command
//! gate and the replies. The sessions themselves come from a [`Model`]:
//! the app's bridge reads them from its runtimes and session list, the
//! headless sim from its scripted sessions. Both run this code.
//!
//! Connections are numbered by the caller ([`ConnId`]); every call answers
//! with the messages to send and the connection each goes to.

use std::collections::{BTreeSet, HashMap};

use aui_protocol::Session;

use crate::asks::pending_asks;
use crate::changes::TurnTracker;
use crate::command::{CommandGate, MacView, Verdict};
use crate::project::TURN_CAP;
use crate::stream::{CatchUp, Stream};
use crate::wire::*;

/// A phone connection, numbered by whoever carries the frames.
pub type ConnId = u32;

/// Where the sessions come from.
pub trait Model: MacView {
    /// The Mac's name as the phone shows it.
    fn mac_name(&self) -> String;
    /// Every row the phone may see, projected.
    fn rows(&self) -> Vec<Row>;
    fn projects(&self) -> Vec<Project>;
    fn providers(&self) -> Vec<ProviderInfo>;
    /// The session's header, when the Mac has it.
    fn header(&self, sid: &str) -> Option<SessHeader>;
    /// The session's transcript, when the Mac holds it.
    fn transcript(&self, sid: &str) -> Option<&Session>;
    /// Where `transcript(sid).turns[0]` sits in the whole session: a kept
    /// session is read from its newest turns, so its older ones are not
    /// held until a phone pages back to them.
    fn first_turn(&self, _sid: &str) -> u32 {
        0
    }
    /// Whether a runtime holds the session. One that is only stored is read
    /// as it was kept: a card it left pending can no longer be answered, so
    /// it offers no asks.
    fn live(&self, _sid: &str) -> bool {
        true
    }
    /// Apply a command the gate let through.
    fn apply(&mut self, cmd: &Cmd, now: u64) -> Applied;
    /// What this Mac serves beyond the first protocol ([`FEATURES`]).
    fn features(&self) -> Vec<String> {
        Vec::new()
    }
    /// Every row the phone may browse: as [`Model::rows`], with archived
    /// ones too.
    fn browse_rows(&self) -> Vec<Row> {
        self.rows()
    }
    /// The sessions matching `query`, best first, at most `limit`. By
    /// default, those whose title holds it.
    fn search(&self, query: &str, limit: usize) -> Vec<String> {
        let query = query.to_lowercase();
        self.browse_rows().into_iter().filter(|row| row.title.to_lowercase().contains(&query)).take(limit).map(|row| row.id).collect()
    }
}

/// The projects with their counts, from every row the phone may see
/// (archived ones are not among them).
fn counted(projects: Vec<Project>, rows: &[Row]) -> Vec<Project> {
    projects
        .into_iter()
        .map(|project| {
            let mine = rows.iter().filter(|row| row.project_id.as_deref() == Some(project.id.as_str()));
            let (mut sessions, mut needs_you, mut updated) = (0u32, 0u32, 0u64);
            for row in mine {
                sessions += 1;
                needs_you += u32::from(row.state == RowState::NeedsYou);
                updated = updated.max(row.updated);
            }
            Project { sessions, needs_you, updated, ..project }
        })
        .collect()
}

/// What applying a command came to.
#[derive(Clone, Debug, PartialEq)]
pub enum Applied {
    /// The reply, and the session it changed.
    Now(Box<MacMsg>, Option<String>),
    /// Its work lands later (a session opening in the background): the
    /// model answers through [`Endpoint::complete`].
    Later,
}

struct SessStream {
    stream: Stream<Vec<SessOp>>,
    tracker: TurnTracker,
    asks: Vec<Ask>,
    /// The header as last sent: a change to it alone (a model, a mode) is
    /// news too.
    header: Option<SessHeader>,
    subscribers: BTreeSet<ConnId>,
}

/// The protocol state for every phone connection of one Mac.
pub struct Endpoint {
    epoch: u64,
    rows: HashMap<String, Row>,
    /// The projects as last sent, with their counts.
    projects: Vec<Project>,
    /// The providers as last sent, so a change goes out as a list op.
    providers: Vec<ProviderInfo>,
    list: Stream<Vec<ListOp>>,
    list_conns: BTreeSet<ConnId>,
    streams: HashMap<String, SessStream>,
    gate: CommandGate,
    /// Commands answered later, and the connection each came on.
    waiting: HashMap<String, ConnId>,
    /// Messages of a `t` this build does not know, counted and ignored.
    pub unknown: u64,
    /// Commands applied, in order (`op` name and session): what tests and
    /// the Mac's log check, with no content.
    pub applied: Vec<(String, String)>,
}

/// The `op` name, for logs and tests.
pub fn op_name(op: &Op) -> &'static str {
    match op {
        Op::Send { .. } => "send",
        Op::Decide { .. } => "decide",
        Op::Answer { .. } => "answer",
        Op::Plan { .. } => "plan",
        Op::Stop { .. } => "stop",
        Op::NewSession { .. } => "new_session",
        Op::DiffFiles { .. } => "diff_files",
        Op::DiffFile { .. } => "diff_file",
        Op::SetModel { .. } => "set_model",
        Op::SetEffort { .. } => "set_effort",
        Op::SetMode { .. } => "set_mode",
        Op::SetPlan { .. } => "set_plan",
        Op::Rename { .. } => "rename",
        Op::Archive { .. } => "archive",
        Op::Unarchive { .. } => "unarchive",
        Op::Move { .. } => "move",
        Op::Unsupported => "unsupported",
    }
}

impl Endpoint {
    /// No phone yet; `epoch` is the stream epoch (drawn at random per start).
    pub fn new(epoch: u64) -> Self {
        Self {
            epoch,
            rows: HashMap::new(),
            projects: Vec::new(),
            providers: Vec::new(),
            list: Stream::new(epoch),
            list_conns: BTreeSet::new(),
            streams: HashMap::new(),
            gate: CommandGate::default(),
            waiting: HashMap::new(),
            unknown: 0,
            applied: Vec::new(),
        }
    }

    /// The stream epoch.
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    /// The sessions some connection is subscribed to.
    pub fn subscribed(&self) -> Vec<String> {
        let mut out: Vec<String> = self.streams.iter().filter(|(_, s)| !s.subscribers.is_empty()).map(|(sid, _)| sid.clone()).collect();
        out.sort();
        out
    }

    /// Whether any connection has said hello (and so follows the list).
    pub fn has_listeners(&self) -> bool {
        !self.list_conns.is_empty()
    }

    /// A phone connection closed: it is subscribed to nothing.
    pub fn disconnect(&mut self, conn: ConnId) {
        self.list_conns.remove(&conn);
        for stream in self.streams.values_mut() {
            stream.subscribers.remove(&conn);
        }
    }

    /// Answer one message from `conn` at `now` (ms): every message the Mac
    /// sends because of it, with the connection each goes to.
    pub fn handle(&mut self, model: &mut dyn Model, conn: ConnId, msg: PhoneMsg, now: u64) -> Vec<(ConnId, MacMsg)> {
        match msg {
            PhoneMsg::Hello(hello) => self.hello(model, conn, hello, now),
            PhoneMsg::Subscribe(sub) => self.subscribe(model, conn, sub),
            PhoneMsg::Unsubscribe(unsub) => {
                if let Some(stream) = self.streams.get_mut(&unsub.sid) {
                    stream.subscribers.remove(&conn);
                }
                Vec::new()
            }
            PhoneMsg::Cmd(cmd) => self.command(model, conn, cmd, now),
            PhoneMsg::Older(older) => self.older(model, conn, older),
            PhoneMsg::Browse(browse) => vec![(conn, MacMsg::BrowsePage(browse_page(model, browse)))],
            PhoneMsg::PushSub(_) | PhoneMsg::Bye(_) => Vec::new(),
            PhoneMsg::Unknown => {
                self.unknown += 1;
                Vec::new()
            }
        }
    }

    fn hello(&mut self, model: &dyn Model, conn: ConnId, hello: PhoneHello, now: u64) -> Vec<(ConnId, MacMsg)> {
        if hello.proto != PROTO || negotiate(hello.min, hello.max).is_none() {
            let error = WireError { cmd_id: None, code: ErrorCode::Version, message: "Update Baaz or this app".into() };
            return vec![(conn, MacMsg::Error(error))];
        }
        // The list is brought up to date first, so the snapshot and every
        // later delta agree.
        let mut out = self.list_changed(model);
        out.push((
            conn,
            MacMsg::Hello(MacHello {
                proto: PROTO.into(),
                min: MIN_VERSION,
                max: MAX_VERSION,
                mac: MacInfo { name: model.mac_name(), baaz_version: env!("CARGO_PKG_VERSION").into() },
                stream_epoch: self.epoch,
                list_seq: self.list.head(),
                now,
                features: model.features(),
            }),
        ));
        self.list_conns.insert(conn);
        match self.list.catch_up(hello.have.list) {
            CatchUp::Snapshot => out.extend(self.list_snapshot().into_iter().map(|part| (conn, part))),
            CatchUp::Replay(changes) => out.extend(
                changes.into_iter().map(|(seq, ops)| (conn, MacMsg::ListDelta(ListDelta { stream_epoch: self.epoch, seq, ops }))),
            ),
        }
        out
    }

    /// The live list in parts, each fitting a frame.
    /// Made from what was last sent (brought up to date just before), so it
    /// agrees with every delta after it.
    fn list_snapshot(&self) -> Vec<MacMsg> {
        let mut rows: Vec<Row> = self.rows.values().cloned().collect();
        rows.sort_by(|a, b| b.updated.cmp(&a.updated).then(a.id.cmp(&b.id)));
        let (projects, providers) = (self.projects.clone(), self.providers.clone());
        let head = serde_json::to_vec(&(&projects, &providers)).map_or(0, |b| b.len());
        let groups = fit_by_size(rows, TURN_CAP.saturating_sub(head));
        let parts = groups.len() as u32;
        groups
            .into_iter()
            .enumerate()
            .map(|(i, rows)| {
                let first = i == 0;
                MacMsg::ListSnapshot(ListSnapshot {
                    stream_epoch: self.epoch,
                    seq: self.list.head(),
                    part: i as u32,
                    parts,
                    rows,
                    projects: if first { projects.clone() } else { Vec::new() },
                    providers: if first { providers.clone() } else { Vec::new() },
                })
            })
            .collect()
    }

    /// The sessions some phone is subscribed to.
    pub fn streamed(&self) -> Vec<String> {
        self.streams.iter().filter(|(_, s)| !s.subscribers.is_empty()).map(|(sid, _)| sid.clone()).collect()
    }

    fn subscribe(&mut self, model: &dyn Model, conn: ConnId, sub: Subscribe) -> Vec<(ConnId, MacMsg)> {
        if model.transcript(&sub.sid).is_none() {
            let error = WireError { cmd_id: None, code: ErrorCode::UnknownSession, message: "That session is gone".into() };
            return vec![(conn, MacMsg::Error(error))];
        }
        let epoch = self.epoch;
        let fresh = !self.streams.contains_key(&sub.sid);
        // The tracker and asks are shared by every subscriber, and the
        // newcomer's snapshot re-seeds them: what has changed is sent to the
        // others first, or they would never hear it.
        let mut out = if fresh { Vec::new() } else { self.changed(model, &sub.sid) };
        let stream = self.streams.entry(sub.sid.clone()).or_insert_with(|| SessStream {
            stream: Stream::new(epoch),
            tracker: TurnTracker::default(),
            asks: Vec::new(),
            header: None,
            subscribers: BTreeSet::new(),
        });
        stream.subscribers.insert(conn);
        let catch_up = if fresh { CatchUp::Snapshot } else { stream.stream.catch_up(sub.have.map(Have::from)) };
        match catch_up {
            CatchUp::Snapshot => out.extend(self.sess_snapshot(model, &sub.sid, sub.tail).into_iter().map(|m| (conn, m))),
            CatchUp::Replay(changes) => out.extend(
                changes.into_iter().map(|(sseq, ops)| (conn, MacMsg::SessDelta(SessDelta { sid: sub.sid.clone(), stream_epoch: epoch, sseq, ops }))),
            ),
        }
        out
    }

    /// The session's snapshot, paged so each part fits the frame cap: its
    /// newest `tail` turns (at most [`PAGE_TURNS`]), or every turn for a
    /// phone that sends no tail.
    fn sess_snapshot(&mut self, model: &dyn Model, sid: &str, tail: Option<u32>) -> Vec<MacMsg> {
        let (Some(header), Some(session)) = (model.header(sid), model.transcript(sid)) else { return Vec::new() };
        let Some(stream) = self.streams.get_mut(sid) else { return Vec::new() };
        let offset = model.first_turn(sid) as usize;
        let mut turns = stream.tracker.seed_from(session, offset);
        let drop = tail.map_or(0, |tail| turns.len().saturating_sub(tail.clamp(1, PAGE_TURNS) as usize));
        turns.drain(..drop);
        let first = offset + drop;
        stream.asks = if model.live(sid) { pending_asks(session) } else { Vec::new() };
        stream.header = Some(header.clone());
        // Part 0 also carries the asks and the header; every part carries
        // its wrapper.
        let fixed = serde_json::to_vec(&(&stream.asks, &header)).map_or(0, |b| b.len());
        let mut parts: Vec<Vec<WireTurn>> = vec![Vec::new()];
        let mut size = fixed;
        for turn in turns {
            let bytes = serde_json::to_vec(&turn).map_or(0, |b| b.len());
            if size + bytes > TURN_CAP && !parts.last().is_some_and(Vec::is_empty) {
                parts.push(Vec::new());
                size = serde_json::to_vec(&header).map_or(0, |b| b.len());
            }
            size += bytes;
            parts.last_mut().expect("one part").push(turn);
        }
        let count = parts.len() as u32;
        parts
            .into_iter()
            .enumerate()
            .map(|(i, turns)| {
                MacMsg::SessSnapshot(SessSnapshot {
                    sid: sid.into(),
                    stream_epoch: self.epoch,
                    sseq: stream.stream.head(),
                    header: header.clone(),
                    turns,
                    part: i as u32,
                    parts: count,
                    // Later parts carry the header too; the phone reads part 0's.
                    asks: if i == 0 { stream.asks.clone() } else { Vec::new() },
                    first: first as u32,
                })
            })
            .collect()
    }

    /// The turns just before `older.before`, at most [`PAGE_TURNS`], as many
    /// of the nearest as fit one frame. The phone's numbers are clamped to
    /// the session.
    fn older(&mut self, model: &dyn Model, conn: ConnId, older: Older) -> Vec<(ConnId, MacMsg)> {
        let Some(session) = model.transcript(&older.sid) else {
            let error = WireError { cmd_id: None, code: ErrorCode::UnknownSession, message: "That session is gone".into() };
            return vec![(conn, MacMsg::Error(error))];
        };
        let req: String = older.req.chars().take(64).collect();
        // Held turns are `offset..offset + len` of the whole session; the
        // page is cut from what is held (the Mac loads a kept session's
        // older turns before it asks).
        let offset = model.first_turn(&older.sid) as usize;
        let before = (older.before as usize).clamp(offset, offset + session.turns.len()) - offset;
        let from = before.saturating_sub(older.limit.clamp(1, PAGE_TURNS) as usize);
        let mut room = TURN_CAP.saturating_sub(req.len() + older.sid.len() + 128);
        let mut turns: Vec<WireTurn> = Vec::new();
        for turn in session.turns[from..before].iter().rev() {
            let wire = crate::project::project_turn(turn);
            let bytes = serde_json::to_vec(&wire).map_or(0, |b| b.len()) + 1;
            // The nearest turn always goes, even alone; it fits TURN_CAP.
            if bytes > room && !turns.is_empty() {
                break;
            }
            room = room.saturating_sub(bytes);
            turns.push(wire);
        }
        turns.reverse();
        let first = (offset + before - turns.len()) as u32;
        vec![(conn, MacMsg::SessOlder(SessOlder { req, sid: older.sid, first, turns }))]
    }

    fn command(&mut self, model: &mut dyn Model, conn: ConnId, cmd: Cmd, now: u64) -> Vec<(ConnId, MacMsg)> {
        match self.gate.check(&cmd, now, &*model) {
            Verdict::Refuse(error) => return vec![(conn, MacMsg::Error(error))],
            Verdict::Replay(reply) => return vec![(conn, *reply)],
            Verdict::Run => {}
        }
        self.applied.push((op_name(&cmd.op).into(), cmd.op.sid().unwrap_or_default().into()));
        // Reading a diff changes nothing: answered here, from the turns, the
        // same on every Mac.
        let read = match &cmd.op {
            Op::DiffFiles { sid, turn_id } => model.transcript(sid).map(|s| MacMsg::DiffFiles(DiffFiles { req: cmd.cmd_id.clone(), files: crate::diffs::files(s, turn_id.as_deref()) })),
            Op::DiffFile { sid, turn_id, path } => {
                model.transcript(sid).map(|s| MacMsg::DiffFile(DiffFile { req: cmd.cmd_id.clone(), path: path.clone(), hunks: crate::diffs::file(s, turn_id.as_deref(), path) }))
            }
            _ => None,
        };
        if let Some(reply) = read {
            return self.answer(model, conn, &cmd.cmd_id, reply, None);
        }
        match model.apply(&cmd, now) {
            Applied::Now(reply, touched) => self.answer(model, conn, &cmd.cmd_id, *reply, touched),
            Applied::Later => {
                self.waiting.insert(cmd.cmd_id, conn);
                Vec::new()
            }
        }
    }

    /// The reply to a command [`Applied::Later`], once its work landed:
    /// to the connection it came on, once, and remembered for repeats.
    pub fn complete(&mut self, model: &dyn Model, cmd_id: &str, reply: MacMsg, touched: Option<String>) -> Vec<(ConnId, MacMsg)> {
        let Some(conn) = self.waiting.remove(cmd_id) else { return Vec::new() };
        self.answer(model, conn, cmd_id, reply, touched)
    }

    fn answer(&mut self, model: &dyn Model, conn: ConnId, cmd_id: &str, reply: MacMsg, touched: Option<String>) -> Vec<(ConnId, MacMsg)> {
        self.gate.record(cmd_id, reply.clone());
        let mut out = vec![(conn, reply)];
        if let Some(sid) = touched {
            out.extend(self.changed(model, &sid));
        }
        out
    }

    /// Every row against the last ones sent: an upsert for each new or
    /// changed row, a removal for each gone, one seq for all of them.
    pub fn list_changed(&mut self, model: &dyn Model) -> Vec<(ConnId, MacMsg)> {
        let all = model.rows();
        let projects = counted(model.projects(), &all);
        let now: HashMap<String, Row> = live_window(all).into_iter().map(|r| (r.id.clone(), r)).collect();
        let mut ops: Vec<ListOp> = Vec::new();
        if projects != self.projects {
            ops.push(ListOp::Projects { projects: projects.clone() });
            self.projects = projects;
        }
        let providers = bounded(model.providers());
        if providers != self.providers {
            ops.push(ListOp::Providers { providers: providers.clone() });
            self.providers = providers;
        }
        let mut gone: Vec<&String> = self.rows.keys().filter(|id| !now.contains_key(*id)).collect();
        gone.sort();
        ops.extend(gone.into_iter().map(|id| ListOp::RowRemoved { id: id.clone() }));
        let mut changed: Vec<&Row> = now.values().filter(|row| self.rows.get(&row.id) != Some(row)).collect();
        changed.sort_by(|a, b| a.id.cmp(&b.id));
        ops.extend(changed.into_iter().map(|row| ListOp::RowUpsert { row: row.clone() }));
        self.rows = now;
        self.push_list(ops)
    }

    /// Each group of ops that fits a frame gets its own seq.
    fn push_list(&mut self, ops: Vec<ListOp>) -> Vec<(ConnId, MacMsg)> {
        let mut out = Vec::new();
        for ops in fit_by_size(ops, TURN_CAP) {
            if ops.is_empty() {
                continue;
            }
            let seq = self.list.push(ops.clone());
            out.extend(self.list_conns.iter().map(|conn| (*conn, MacMsg::ListDelta(ListDelta { stream_epoch: self.epoch, seq, ops: ops.clone() }))));
        }
        out
    }

    /// After `sid` changed: its list row (to every hello'd connection) and
    /// its session stream (to its subscribers). Looks at the turns near the
    /// tail and those holding a pending card.
    pub fn changed(&mut self, model: &dyn Model, sid: &str) -> Vec<(ConnId, MacMsg)> {
        self.changed_with(model, sid, false)
    }

    /// As [`Endpoint::changed`]; `full` looks at every turn (spec §1.2: the
    /// full pass, at most every 5 s), so a change to an old turn is sent too.
    pub fn changed_with(&mut self, model: &dyn Model, sid: &str, full: bool) -> Vec<(ConnId, MacMsg)> {
        let mut out = self.list_changed(model);
        let epoch = self.epoch;
        let Some(stream) = self.streams.get_mut(sid) else { return out };
        let (Some(header), Some(session)) = (model.header(sid), model.transcript(sid)) else { return out };
        let mut ops = stream.tracker.tick_from(session, model.first_turn(sid) as usize, full);
        let asks = if model.live(sid) { pending_asks(session) } else { Vec::new() };
        if asks != stream.asks {
            stream.asks = asks.clone();
            ops.push(SessOp::Asks { asks });
        }
        if ops.is_empty() && stream.header.as_ref() == Some(&header) {
            return out;
        }
        stream.header = Some(header.clone());
        ops.push(SessOp::Header(header));
        // Each delta fits one frame: a turn is at most TURN_CAP, so ops are
        // grouped until the next would overflow, each group its own sseq.
        for group in fit_ops(ops) {
            let sseq = stream.stream.push(group.clone());
            for conn in &stream.subscribers {
                out.push((*conn, MacMsg::SessDelta(SessDelta { sid: sid.into(), stream_epoch: epoch, sseq, ops: group.clone() })));
            }
        }
        out
    }

    /// The session is gone (forgotten, archived away): its row leaves the
    /// list and its stream is dropped.
    pub fn forget(&mut self, sid: &str) -> Vec<(ConnId, MacMsg)> {
        self.streams.remove(sid);
        if self.rows.remove(sid).is_none() {
            return Vec::new();
        }
        self.push_list(vec![ListOp::RowRemoved { id: sid.into() }])
    }

    /// A provisional session id was renamed when it opened: the phone sees
    /// the old row leave and the new one arrive, and subscribes again.
    pub fn rekey(&mut self, model: &dyn Model, old: &str) -> Vec<(ConnId, MacMsg)> {
        self.streams.remove(old);
        self.list_changed(model)
    }
}

/// How many matches a query looks through before its scope is applied.
const SEARCH_POOL: usize = 200;

/// One page of rows for a browse: in scope, after its cursor, at most
/// [`BROWSE_LIMIT`], and only as many as fit one frame. Nothing the phone
/// sends is trusted: the limit is clamped and the query cut to
/// [`QUERY_CAP`] characters.
fn browse_page(model: &dyn Model, browse: Browse) -> BrowsePage {
    let limit = browse.limit.clamp(1, BROWSE_LIMIT) as usize;
    // The request id is echoed back, so it is kept short.
    let req: String = browse.req.chars().take(64).collect();
    let in_scope = |row: &Row| {
        browse.archived == row.archived && browse.project_id.as_ref().is_none_or(|p| row.project_id.as_ref() == Some(p))
    };
    let query: Option<String> =
        browse.query.as_deref().map(|q| q.chars().take(QUERY_CAP).collect::<String>().trim().to_string()).filter(|q| !q.is_empty());
    let all: HashMap<String, Row> = model.browse_rows().into_iter().filter(in_scope).map(|row| (row.id.clone(), row)).collect();
    let (rows, more) = match &query {
        // A query is answered in one page, best match first.
        Some(query) => {
            let mut seen = BTreeSet::new();
            let rows: Vec<Row> =
                model.search(query, SEARCH_POOL).into_iter().filter(|id| seen.insert(id.clone())).filter_map(|id| all.get(&id).cloned()).take(limit).collect();
            (rows, false)
        }
        None => {
            let mut rows: Vec<Row> = all.values().cloned().collect();
            rows.sort_by(|a, b| b.updated.cmp(&a.updated).then(a.id.cmp(&b.id)));
            if let Some(after) = &browse.after {
                rows.retain(|row| row.updated < after.updated || (row.updated == after.updated && row.id > after.id));
            }
            let more = rows.len() > limit;
            rows.truncate(limit);
            (rows, more)
        }
    };
    let total = Some(if query.is_some() { rows.len() } else { all.len() } as u32);
    let held = rows.len();
    let room = TURN_CAP.saturating_sub(req.len() + 128);
    let rows = fit_by_size(rows, room).into_iter().next().unwrap_or_default();
    let trimmed = rows.len() < held;
    let next = (query.is_none() && (more || trimmed)).then(|| rows.last().map(|row| Cursor { updated: row.updated, id: row.id.clone() })).flatten();
    BrowsePage { req, rows, next, total }
}

/// How many idle rows the live list keeps, newest first; the rest are
/// browsed for (spec M5 §4.2).
pub const IDLE_ROWS: usize = 50;

/// The rows a phone's live list holds: every row that is not idle (the
/// Inbox), and the newest idle ones.
fn live_window(rows: Vec<Row>) -> Vec<Row> {
    let (mut idle, mut live): (Vec<Row>, Vec<Row>) = rows.into_iter().partition(|row| row.state == RowState::Idle);
    idle.sort_by(|a, b| b.updated.cmp(&a.updated).then(a.id.cmp(&b.id)));
    idle.truncate(IDLE_ROWS);
    live.extend(idle);
    live
}

/// Items grouped in order so each group's JSON stays within `cap` bytes
/// (one item bigger than `cap` goes alone).
fn fit_by_size<T: serde::Serialize>(items: Vec<T>, cap: usize) -> Vec<Vec<T>> {
    let mut groups: Vec<Vec<T>> = vec![Vec::new()];
    let mut size = 0;
    for item in items {
        let bytes = serde_json::to_vec(&item).map_or(0, |b| b.len()) + 1;
        if size + bytes > cap && !groups.last().is_some_and(Vec::is_empty) {
            groups.push(Vec::new());
            size = 0;
        }
        size += bytes;
        groups.last_mut().expect("one group").push(item);
    }
    groups
}

/// Group session ops so each group's delta fits [`TURN_CAP`].
fn fit_ops(ops: Vec<SessOp>) -> Vec<Vec<SessOp>> {
    let mut groups: Vec<Vec<SessOp>> = vec![Vec::new()];
    let mut size = 0;
    for op in ops {
        let bytes = serde_json::to_vec(&op).map_or(0, |b| b.len());
        if size + bytes > TURN_CAP && !groups.last().is_some_and(Vec::is_empty) {
            groups.push(Vec::new());
            size = 0;
        }
        size += bytes;
        groups.last_mut().expect("one group").push(op);
    }
    groups
}

/// The most models, efforts or modes a phone is offered per provider, and
/// the most providers: what a provider lists is its own and unbounded.
const OFFER_CAP: usize = 64;
const PROVIDERS_CAP: usize = 16;

/// The providers as a phone is offered them: the first of each list, in
/// order, so the whole offer fits one frame; a choice whose id is too long
/// to send back is left out, and each label clipped.
fn bounded(providers: Vec<ProviderInfo>) -> Vec<ProviderInfo> {
    let clip = |s: String| if s.chars().count() > NAME_CAP { s.chars().take(NAME_CAP).collect() } else { s };
    let choices = |list: Vec<Choice>| -> Vec<Choice> {
        list.into_iter()
            .filter(|c| c.id.chars().count() <= NAME_CAP)
            .take(OFFER_CAP)
            .map(|c| Choice { id: c.id, label: clip(c.label) })
            .collect()
    };
    providers
        .into_iter()
        .filter(|p| p.id.chars().count() <= NAME_CAP)
        .take(PROVIDERS_CAP)
        .map(|p| ProviderInfo {
            label: clip(p.label),
            caps: p.caps.into_iter().filter(|c| c.chars().count() <= NAME_CAP).take(OFFER_CAP).collect(),
            models: choices(p.models),
            efforts: p.efforts.into_iter().filter(|e| e.chars().count() <= NAME_CAP).take(OFFER_CAP).collect(),
            modes: choices(p.modes),
            ..p
        })
        .collect()
}
