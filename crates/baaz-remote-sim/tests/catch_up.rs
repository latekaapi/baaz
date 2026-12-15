//! A phone that loses frames (spec §1.3 and plan M0): it misses deltas while
//! away and catches up by replay; it misses more than the ring holds and
//! catches up by snapshot; a delta lost in transit shows as a gap and it
//! re-subscribes; then it approves an ask. Its state always equals a fresh
//! phone's.

use baaz_remote::stream::RING_OPS;
use baaz_remote::wire::*;
use baaz_remote_sim::phone::TestPhone;
use baaz_remote_sim::{fixtures_dir, SimMac};

const NOW: u64 = 1_765_800_000_000;

/// Another phone (connection 2) sends a message into `sid`: what the Mac
/// sends because of it, to everyone.
fn send(mac: &mut SimMac, n: u64, sid: &str) -> Vec<(u32, MacMsg)> {
    let cmd = Cmd { cmd_id: format!("other-{n}"), issued_at: NOW, op: Op::Send { sid: sid.into(), text: format!("note {n}") } };
    mac.handle(2, PhoneMsg::Cmd(cmd), NOW)
}

/// What a phone that never missed anything would hold.
fn fresh_view(mac: &mut SimMac, sid: &str) -> TestPhone {
    let mut phone = TestPhone::new(99, "Fresh");
    phone.connect(mac, NOW);
    phone.subscribe(mac, sid, NOW);
    phone
}

#[test]
fn client_catches_up_then_approves() {
    let mut mac = SimMac::demo("Studio", 7, &fixtures_dir());
    let mut phone = TestPhone::new(1, "Pixel");
    phone.connect(&mut mac, NOW);
    let sid = phone.rows().values().find(|r| r.need == Some(Need::Approval)).unwrap().id.clone();
    let chat = phone.rows().values().find(|r| r.need == Some(Need::Question)).unwrap().id.clone();
    phone.subscribe(&mut mac, &chat, NOW);
    assert_eq!(phone.snapshots, 2, "list + session");

    // Away: another phone changes the session three times.
    phone.disconnect(&mut mac);
    for n in 0..3 {
        send(&mut mac, n, &chat);
    }
    phone.connect(&mut mac, NOW);
    phone.subscribe(&mut mac, &chat, NOW);
    assert_eq!(phone.snapshots, 2, "caught up by replay, no new snapshot");
    assert!(phone.replayed >= 6, "list and session deltas replayed: {}", phone.replayed);
    assert_eq!(phone.session(&chat), fresh_view(&mut mac, &chat).session(&chat));
    assert_eq!(phone.rows(), fresh_view(&mut mac, &chat).rows());

    // Away for longer than the rings hold.
    phone.disconnect(&mut mac);
    for n in 3..(RING_OPS as u64 + 10) {
        send(&mut mac, n, &chat);
    }
    phone.connect(&mut mac, NOW);
    phone.subscribe(&mut mac, &chat, NOW);
    assert_eq!(phone.snapshots, 4, "both streams fell off the rings: snapshots");
    assert_eq!(phone.gaps, 0, "the Mac sends the snapshot itself; it never replays a stream with a hole");
    assert_eq!(phone.session(&chat), fresh_view(&mut mac, &chat).session(&chat));

    // A delta lost in transit: the next one shows a gap, the phone drops the
    // stream and re-subscribes for a snapshot.
    phone.drop_next(1);
    let out = send(&mut mac, 1000, &chat);
    phone.deliver(&mut mac, out, NOW);
    let out = send(&mut mac, 1001, &chat);
    phone.deliver(&mut mac, out, NOW);
    assert!(phone.gaps >= 1, "the gap was seen");
    assert_eq!(phone.session(&chat), fresh_view(&mut mac, &chat).session(&chat));

    // And it approves the waiting ask.
    phone.subscribe(&mut mac, &sid, NOW);
    let ask = phone.asks(&sid).first().cloned().expect("an ask");
    let once = ask.options.iter().find(|o| o.answer == Answer::Once).unwrap().choice.clone();
    let reply = phone.command(&mut mac, Op::Decide { sid: sid.clone(), ask_id: ask.id, choice: once }, NOW);
    assert!(matches!(reply, Some(MacMsg::Ack(ref a)) if a.ok), "{reply:?}");
    assert!(phone.asks(&sid).is_empty());
    assert_ne!(phone.rows()[&sid].state, RowState::NeedsYou);
}
