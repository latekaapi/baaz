//! Pairing (spec §2.3): QR link, then p1 commit → p2 Mac ephemeral +
//! signature → p3 reveal → both show 4 emoji → p4 phone confirm → p5 sealed
//! Mac confirm with the pairing's id and relay token. Nothing is kept unless
//! both people pressed "These match" and both confirms verified; the relay,
//! which carries p1–p4, can neither pose as the Mac nor grind the emoji.

use baaz_remote::pairing::{Abort, Identity, MacPairing, PairLink, PairMsg, PhonePairing};

const NOW: u64 = 1_765_800_000_000;

fn start() -> (MacPairing, PhonePairing, PairMsg) {
    let identity = Identity::from_seed([3; 32]);
    let (mac, link) = MacPairing::open(&identity, "wss://relay.test", NOW);
    let url = link.to_url("https://app.test");
    let parsed = PairLink::from_url(&url).expect("the QR link parses");
    assert_eq!(parsed, link);
    let (phone, p1) = PhonePairing::start(&parsed, "Pixel", NOW + 1_000).expect("not expired");
    (mac, phone, p1)
}

/// Run p1–p3 honestly: both sides now show emoji.
fn to_emoji() -> (MacPairing, PhonePairing) {
    let (mut mac, mut phone, p1) = start();
    let p2 = mac.receive(p1, NOW).unwrap().expect("p2");
    let p3 = phone.receive(p2).unwrap().expect("p3");
    assert_eq!(mac.receive(p3, NOW).unwrap(), None);
    (mac, phone)
}

#[test]
fn matching_emoji_pair_both_sides() {
    let (mut mac, mut phone) = to_emoji();
    let sas = mac.sas().expect("emoji on the Mac");
    assert_eq!(Some(sas), phone.sas(), "both screens show the same 4");
    let p4 = phone.confirm(true).unwrap().expect("p4");
    assert!(mac.finished().is_none(), "the Mac's own button is not pressed yet");
    assert_eq!(mac.receive(p4, NOW).unwrap(), None);
    assert!(mac.finished().is_none(), "p4 alone persists nothing");
    let p5 = mac.confirm(true).unwrap().expect("p5 once both confirmed");
    let mac_side = mac.finished().expect("the Mac keeps the pairing now");
    phone.receive(p5).unwrap();
    let phone_side = phone.finished().expect("the phone keeps it too");
    assert_eq!(mac_side.pair_id, phone_side.pair_id);
    assert_eq!(mac_side.k_pair, phone_side.k_pair);
    assert_eq!(mac_side.relay_token, phone_side.relay_token);
    assert_eq!(mac_side.device_name, "Pixel");
    assert_eq!(phone_side.mac_id, Identity::from_seed([3; 32]).mac_id());
}

#[test]
fn wrong_emoji_persists_nothing() {
    // The Mac's person taps "They don't match".
    let (mut mac, mut phone) = to_emoji();
    let p4 = phone.confirm(true).unwrap().unwrap();
    mac.receive(p4, NOW).unwrap();
    assert_eq!(mac.confirm(false), Err(Abort::Mismatch));
    assert!(mac.finished().is_none() && phone.finished().is_none());
    // The phone's person taps "They don't match".
    let (mac, mut phone) = to_emoji();
    assert_eq!(phone.confirm(false), Err(Abort::Mismatch));
    assert!(phone.finished().is_none());
    assert!(mac.finished().is_none());
}

#[test]
fn bad_mac_sig_aborts() {
    // A relay answers p1 itself, with its own ephemeral key and a signature
    // that is not the Mac's.
    let (mut mac, mut phone, p1) = start();
    let p2 = mac.receive(p1, NOW).unwrap().unwrap();
    let PairMsg::P2 { e_pub, n, mut sig } = p2 else { panic!() };
    sig[0] ^= 1;
    assert_eq!(phone.receive(PairMsg::P2 { e_pub, n, sig }), Err(Abort::BadSignature));
    assert!(phone.sas().is_none() && phone.finished().is_none());
    // An impostor Mac with another identity signs correctly — for itself.
    let (_, mut phone, p1) = start();
    let (mut impostor, _) = MacPairing::open(&Identity::from_seed([4; 32]), "wss://relay.test", NOW);
    let p2 = impostor.receive(p1, NOW).unwrap().unwrap();
    assert_eq!(phone.receive(p2), Err(Abort::BadSignature));
}

#[test]
fn commit_mismatch_aborts() {
    // A relay swaps the phone's ephemeral key after the commit, to steer the
    // emoji: the Mac checks the reveal against the commit.
    let (mut mac, mut phone, p1) = start();
    let p2 = mac.receive(p1, NOW).unwrap().unwrap();
    let PairMsg::P3 { mut e_pub, n } = phone.receive(p2).unwrap().unwrap() else { panic!() };
    e_pub[5] ^= 0x40;
    assert_eq!(mac.receive(PairMsg::P3 { e_pub, n }, NOW), Err(Abort::CommitMismatch));
    assert!(mac.sas().is_none() && mac.finished().is_none());
}

#[test]
fn bad_phone_confirm_aborts() {
    let (mut mac, mut phone) = to_emoji();
    let PairMsg::P4 { mac: mut tag } = phone.confirm(true).unwrap().unwrap() else { panic!() };
    tag[0] ^= 1;
    assert_eq!(mac.receive(PairMsg::P4 { mac: tag }, NOW), Err(Abort::BadConfirm));
    assert_eq!(mac.confirm(true), Err(Abort::BadConfirm), "an aborted pairing stays aborted");
    assert!(mac.finished().is_none());
}

#[test]
fn expired_slot_aborts() {
    let identity = Identity::from_seed([3; 32]);
    let (mut mac, link) = MacPairing::open(&identity, "wss://relay.test", NOW);
    assert_eq!(PhonePairing::start(&link, "Pixel", link.e + 1).err(), Some(Abort::Expired));
    let (_, p1) = PhonePairing::start(&link, "Pixel", NOW).unwrap();
    assert_eq!(mac.receive(p1, link.e + 1), Err(Abort::Expired));
}
