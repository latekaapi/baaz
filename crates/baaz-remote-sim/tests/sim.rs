//! The headless Mac over an in-process loopback: a phone says hello, gets the
//! list, subscribes to the session waiting on an approval, approves it, and
//! sees the card settle in its stream and the row leave "needs you".

use baaz_remote::wire::*;
use baaz_remote_sim::{fixtures_dir, ConnId, SimMac};

const NOW: u64 = 1_765_800_000_000;

/// One phone's end of an in-process connection.
struct Loopback {
    conn: ConnId,
}

impl Loopback {
    fn send(&self, mac: &mut SimMac, msg: PhoneMsg) -> Vec<MacMsg> {
        // Through the wire, as the phone would send it.
        let text = serde_json::to_string(&msg).unwrap();
        let msg: PhoneMsg = serde_json::from_str(&text).unwrap();
        mac.handle(self.conn, msg, NOW)
            .into_iter()
            .filter(|(to, _)| *to == self.conn)
            .map(|(_, m)| serde_json::from_str(&serde_json::to_string(&m).unwrap()).unwrap())
            .collect()
    }
}

fn hello() -> PhoneMsg {
    PhoneMsg::Hello(PhoneHello { proto: PROTO.into(), min: 1, max: 1, device: DeviceInfo { name: "Pixel".into() }, have: HaveList::default() })
}

#[test]
fn sim_approves_fixture_ask() {
    let mut mac = SimMac::demo("Studio", 7, &fixtures_dir());
    let phone = Loopback { conn: 1 };

    let reply = phone.send(&mut mac, hello());
    let [MacMsg::Hello(h), MacMsg::ListSnapshot(list)] = reply.as_slice() else { panic!("{reply:?}") };
    assert_eq!((h.mac.name.as_str(), h.stream_epoch), ("Studio", 7));
    let row = list.rows.iter().find(|r| r.need == Some(Need::Approval)).expect("a session waits on an approval");
    assert_eq!(row.state, RowState::NeedsYou);
    assert!(list.rows.iter().any(|r| r.need == Some(Need::Question)));
    assert!(list.rows.iter().any(|r| r.need == Some(Need::Plan)));
    let sid = row.id.clone();

    let reply = phone.send(&mut mac, PhoneMsg::Subscribe(Subscribe { sid: sid.clone(), have: None }));
    let [MacMsg::SessSnapshot(snap)] = reply.as_slice() else { panic!("{reply:?}") };
    assert!(!snap.turns.is_empty());
    let ask = snap.asks.first().expect("the snapshot carries the ask").clone();
    let once = ask.options.iter().find(|o| o.answer == Answer::Once).expect("Once offered");

    let decide = Cmd {
        cmd_id: "c-1".into(),
        issued_at: NOW,
        op: Op::Decide { sid: sid.clone(), ask_id: ask.id.clone(), choice: once.choice.clone() },
    };
    let reply = phone.send(&mut mac, PhoneMsg::Cmd(decide.clone()));
    assert!(matches!(reply.first(), Some(MacMsg::Ack(a)) if a.cmd_id == "c-1" && a.ok), "{reply:?}");
    let list_delta = reply.iter().find_map(|m| match m {
        MacMsg::ListDelta(d) => Some(d),
        _ => None,
    });
    let moved = list_delta.and_then(|d| d.ops.iter().find_map(|op| match op {
        ListOp::RowUpsert { row } if row.id == sid => Some(row.state),
        _ => None,
    }));
    assert!(matches!(moved, Some(s) if s != RowState::NeedsYou), "the row leaves needs-you: {reply:?}");
    let sess = reply.iter().find_map(|m| match m {
        MacMsg::SessDelta(d) => Some(d),
        _ => None,
    });
    let sess = sess.expect("the subscriber sees the session change");
    assert_eq!(sess.sseq, snap.sseq + 1);
    assert!(sess.ops.iter().any(|op| matches!(op, SessOp::Asks { asks } if asks.is_empty())), "the ask is gone");
    let settled = sess.ops.iter().any(|op| match op {
        SessOp::TurnUpsert { turn } => turn.blocks.iter().any(|b| matches!(b, WireBlock::Approval { id, state: CardState::Allowed, .. } if *id == ask.id)),
        _ => false,
    });
    assert!(settled, "the card settles as allowed");

    // The same command again: the first ack, not a second run.
    let again = phone.send(&mut mac, PhoneMsg::Cmd(decide));
    assert!(matches!(again.as_slice(), [MacMsg::Ack(a)] if a.cmd_id == "c-1"), "{again:?}");
    // Deciding a settled card is refused the way the Mac refuses it.
    let late = Cmd { cmd_id: "c-2".into(), issued_at: NOW, op: Op::Decide { sid, ask_id: ask.id, choice: once.choice.clone() } };
    let reply = phone.send(&mut mac, PhoneMsg::Cmd(late));
    assert!(matches!(reply.as_slice(), [MacMsg::Error(e)] if e.code == ErrorCode::AskSettled), "{reply:?}");
}

#[test]
fn sim_scripts_send_answer_plan_and_new_session() {
    let mut mac = SimMac::demo("Studio", 7, &fixtures_dir());
    let phone = Loopback { conn: 1 };
    let reply = phone.send(&mut mac, hello());
    let MacMsg::ListSnapshot(list) = &reply[1] else { panic!() };
    let rows = list.rows.clone();
    let q = rows.iter().find(|r| r.need == Some(Need::Question)).unwrap().id.clone();
    let p = rows.iter().find(|r| r.need == Some(Need::Plan)).unwrap().id.clone();
    let snap_ask = |mac: &mut SimMac, sid: &str| {
        let r = phone.send(mac, PhoneMsg::Subscribe(Subscribe { sid: sid.into(), have: None }));
        let MacMsg::SessSnapshot(s) = &r[0] else { panic!("{r:?}") };
        s.asks[0].id.clone()
    };
    let q_ask = snap_ask(&mut mac, &q);
    let p_ask = snap_ask(&mut mac, &p);
    let cmd = |id: &str, op: Op| PhoneMsg::Cmd(Cmd { cmd_id: id.into(), issued_at: NOW, op });
    let ok = |r: &[MacMsg]| matches!(r.first(), Some(MacMsg::Ack(a)) if a.ok);

    assert!(ok(&phone.send(&mut mac, cmd("1", Op::Answer { sid: q.clone(), ask_id: q_ask, selected: vec![0] }))));
    assert!(ok(&phone.send(&mut mac, cmd("2", Op::Plan { sid: p.clone(), ask_id: p_ask, action: PlanAction::Accept }))));
    let sent = phone.send(&mut mac, cmd("3", Op::Send { sid: q.clone(), text: "Thanks".into() }));
    assert!(ok(&sent));
    assert!(sent.iter().any(|m| matches!(m, MacMsg::SessDelta(d) if d.ops.iter().any(|op| matches!(op, SessOp::TurnUpsert { turn } if turn.role == Role::User)))));

    let before = mac.session_ids().len();
    let new = phone.send(&mut mac, cmd("4", Op::NewSession { project_id: "p-demo".into(), provider: "codex".into(), model: None, prompt: "Run ls and stop".into() }));
    let Some(MacMsg::Ack(ack)) = new.first() else { panic!("{new:?}") };
    let sid = ack.result.as_ref().and_then(|r| r["sid"].as_str()).expect("the new session's id").to_owned();
    assert_eq!(mac.session_ids().len(), before + 1);
    assert!(new.iter().any(|m| matches!(m, MacMsg::ListDelta(d) if d.ops.iter().any(|op| matches!(op, ListOp::RowUpsert { row } if row.id == sid && row.provider == "codex")))));
}

#[test]
fn state_dirs_are_separate_macs() {
    use baaz_remote_sim::state::SimState;
    let root = std::env::temp_dir().join(format!("baaz-remote-sim-state-{}", std::process::id()));
    let (a, b) = (root.join("a"), root.join("b"));
    let first = SimState::load_or_create(&a, "Studio").unwrap();
    let other = SimState::load_or_create(&b, "Laptop").unwrap();
    assert_ne!(first, other);
    // A second start on the same dir is the same Mac, whatever name is passed.
    assert_eq!(SimState::load_or_create(&a, "Renamed").unwrap(), first);
    std::fs::remove_dir_all(root).ok();
}
