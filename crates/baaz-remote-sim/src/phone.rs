//! An in-process test phone: holds what a phone holds (the list, the
//! sessions it opened, where each stream stands), follows the streams the
//! way the PWA does — a gap or a new epoch drops the stream and re-subscribes
//! — and can lose frames on purpose. The M0 test client.

use std::collections::{BTreeMap, HashMap};

use baaz_remote::stream::{Follow, Follower};
use baaz_remote::wire::*;

use crate::{ConnId, SimMac};

#[derive(Default)]
struct OpenSession {
    follower: Follower,
    turns: Vec<WireTurn>,
    asks: Vec<Ask>,
    header: SessHeader,
}

/// One test phone on one connection.
pub struct TestPhone {
    conn: ConnId,
    name: String,
    list: Follower,
    rows: BTreeMap<String, Row>,
    sessions: HashMap<String, OpenSession>,
    drop: u32,
    counter: u64,
    /// Snapshots received (list and session, first parts only).
    pub snapshots: u32,
    /// Deltas applied.
    pub replayed: u32,
    /// Gaps seen (a stream dropped and re-subscribed).
    pub gaps: u32,
}

impl TestPhone {
    /// A phone on connection `conn`.
    pub fn new(conn: ConnId, name: &str) -> Self {
        Self {
            conn,
            name: name.into(),
            list: Follower::default(),
            rows: BTreeMap::new(),
            sessions: HashMap::new(),
            drop: 0,
            counter: 0,
            snapshots: 0,
            replayed: 0,
            gaps: 0,
        }
    }

    fn hello(&self) -> PhoneMsg {
        PhoneMsg::Hello(PhoneHello {
            proto: PROTO.into(),
            min: MIN_VERSION,
            max: MAX_VERSION,
            device: DeviceInfo { name: self.name.clone(), ..DeviceInfo::default() },
            have: HaveList { list: self.list.have() },
        })
    }

    /// Say hello, holding what the phone already has.
    pub fn connect(&mut self, mac: &mut SimMac, now: u64) {
        let hello = self.hello();
        self.send(mac, hello, now);
    }

    /// The connection closed; the phone keeps its state (it is cached).
    pub fn disconnect(&mut self, mac: &mut SimMac) {
        mac.disconnect(self.conn);
    }

    /// Open a session, holding what the phone already has of it.
    pub fn subscribe(&mut self, mac: &mut SimMac, sid: &str, now: u64) {
        let have = self.sessions.get(sid).and_then(|s| s.follower.have()).map(SessHave::from);
        self.send(mac, PhoneMsg::Subscribe(Subscribe { sid: sid.into(), have, tail: None }), now);
    }

    /// Send a command; the Mac's reply to it.
    pub fn command(&mut self, mac: &mut SimMac, op: Op, now: u64) -> Option<MacMsg> {
        self.counter += 1;
        let cmd_id = format!("{}-{}", self.name, self.counter);
        let out = mac.handle(self.conn, PhoneMsg::Cmd(Cmd { cmd_id: cmd_id.clone(), issued_at: now, op }), now);
        let reply = out.iter().find_map(|(to, msg)| match msg {
            MacMsg::Ack(a) if *to == self.conn && a.cmd_id == cmd_id => Some(msg.clone()),
            MacMsg::Error(e) if *to == self.conn && e.cmd_id.as_deref() == Some(cmd_id.as_str()) => Some(msg.clone()),
            _ => None,
        });
        self.deliver(mac, out, now);
        reply
    }

    /// Lose the next `n` deltas addressed to this phone.
    pub fn drop_next(&mut self, n: u32) {
        self.drop += n;
    }

    fn send(&mut self, mac: &mut SimMac, msg: PhoneMsg, now: u64) {
        let out = mac.handle(self.conn, wire_trip(&msg), now);
        self.deliver(mac, out, now);
    }

    /// Receive what the Mac sent: the messages addressed to this phone, and
    /// whatever the phone sends back (re-subscribes) in turn.
    pub fn deliver(&mut self, mac: &mut SimMac, out: Vec<(ConnId, MacMsg)>, now: u64) {
        for (to, msg) in out {
            if to != self.conn {
                continue;
            }
            if self.drop > 0 && matches!(msg, MacMsg::ListDelta(_) | MacMsg::SessDelta(_)) {
                self.drop -= 1;
                continue;
            }
            for back in self.receive(wire_trip(&msg)) {
                self.send(mac, back, now);
            }
        }
    }

    fn receive(&mut self, msg: MacMsg) -> Vec<PhoneMsg> {
        match msg {
            MacMsg::ListSnapshot(list) => {
                // Part 0 starts the list over; later parts add to it.
                if list.part == 0 {
                    self.snapshots += 1;
                    self.rows.clear();
                }
                self.rows.extend(list.rows.into_iter().map(|r| (r.id.clone(), r)));
                self.list.reset(list.stream_epoch, list.seq);
            }
            MacMsg::ListDelta(delta) => match self.list.accept(delta.stream_epoch, delta.seq) {
                Follow::Apply => {
                    self.replayed += 1;
                    for op in delta.ops {
                        match op {
                            ListOp::RowUpsert { row } => {
                                self.rows.insert(row.id.clone(), row);
                            }
                            ListOp::RowRemoved { id } => {
                                self.rows.remove(&id);
                            }
                            ListOp::Projects { .. } | ListOp::Providers { .. } | ListOp::Unknown => {}
                        }
                    }
                }
                Follow::Ignore => {}
                Follow::Resubscribe => {
                    self.gaps += 1;
                    self.rows.clear();
                    return vec![self.hello()];
                }
            },
            MacMsg::SessSnapshot(snap) => {
                let open = self.sessions.entry(snap.sid.clone()).or_default();
                if snap.part == 0 {
                    self.snapshots += 1;
                    open.turns.clear();
                    open.asks = snap.asks;
                    open.header = snap.header;
                }
                open.turns.extend(snap.turns);
                open.follower.reset(snap.stream_epoch, snap.sseq);
            }
            MacMsg::SessDelta(delta) => {
                let open = self.sessions.entry(delta.sid.clone()).or_default();
                match open.follower.accept(delta.stream_epoch, delta.sseq) {
                    Follow::Apply => {
                        self.replayed += 1;
                        for op in delta.ops {
                            match op {
                                SessOp::TurnUpsert { turn, .. } => match open.turns.iter_mut().find(|t| t.id == turn.id) {
                                    Some(held) => *held = turn,
                                    None => open.turns.push(turn),
                                },
                                SessOp::TurnRemoved { id } => open.turns.retain(|t| t.id != id),
                                SessOp::Header(header) => open.header = header,
                                SessOp::Asks { asks } => open.asks = asks,
                                SessOp::Unknown => {}
                            }
                        }
                    }
                    Follow::Ignore => {}
                    Follow::Resubscribe => {
                        self.gaps += 1;
                        self.sessions.remove(&delta.sid);
                        return vec![PhoneMsg::Subscribe(Subscribe { sid: delta.sid, have: None, tail: None })];
                    }
                }
            }
            _ => {}
        }
        Vec::new()
    }

    /// The list as the phone holds it.
    pub fn rows(&self) -> &BTreeMap<String, Row> {
        &self.rows
    }

    /// A session as the phone holds it: its turns and asks.
    pub fn session(&self, sid: &str) -> Option<(Vec<WireTurn>, Vec<Ask>, SessHeader)> {
        self.sessions.get(sid).map(|s| (s.turns.clone(), s.asks.clone(), s.header.clone()))
    }

    /// A session's asks as the phone holds them.
    pub fn asks(&self, sid: &str) -> Vec<Ask> {
        self.sessions.get(sid).map(|s| s.asks.clone()).unwrap_or_default()
    }
}

/// Through JSON and back, as a real frame would carry it.
fn wire_trip<T: serde::Serialize + serde::de::DeserializeOwned>(msg: &T) -> T {
    serde_json::from_str(&serde_json::to_string(msg).expect("encodes")).expect("decodes")
}
