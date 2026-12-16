//! The bridge against a scripted phone, frame by frame: pairing on the
//! slot, then sealed frames both ways. No relay and no network: the test
//! plays the relay by handing the bridge its events and reading its outbox.

use baaz_core::mcp_servers::MemorySecrets;
use baaz_remote::pairing::{PairLink, PairMsg, PhonePairing, PhoneSide};
use baaz_remote::relay::RelayMsg;
use baaz_remote::seal::{Dir, FrameKeys};
use baaz_remote::wire::*;
use gpui::{AppContext as _, Entity, TestAppContext};

use super::{PairingShown, RemoteBridge};
use crate::remote::store::RemoteStore;
use crate::remote::transport::Event;

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

fn bridge(cx: &mut TestAppContext) -> (Entity<RemoteBridge>, std::path::PathBuf) {
    let (bridge, dir, _) = bridge_logging(cx);
    (bridge, dir)
}

type Lines = std::sync::Arc<std::sync::Mutex<Vec<String>>>;

/// A bridge whose lines land in the returned list.
fn bridge_logging(cx: &mut TestAppContext) -> (Entity<RemoteBridge>, std::path::PathBuf, Lines) {
    let secrets: &'static MemorySecrets = Box::leak(Box::default());
    let dir = std::env::temp_dir().join(format!("baaz-remote-bridge-{}", uuid::Uuid::new_v4()));
    let store = RemoteStore::new(secrets, &dir);
    store.set_relay(Some("wss://relay.test".into()), None).expect("kept");
    let lines: Lines = Default::default();
    let sink = lines.clone();
    let log: crate::remote::transport::LogSink = std::sync::Arc::new(move |line: &str| sink.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(line.to_owned()));
    (cx.new(|_| RemoteBridge::new(store).with_log(log)), dir, lines)
}

fn feed(cx: &mut TestAppContext, bridge: &Entity<RemoteBridge>, msg: RelayMsg) -> Vec<String> {
    bridge.update(cx, |b, cx| {
        b.on_event(Event::Frame(msg), cx);
        b.take_outbox()
    })
}

/// The `m` of the one `pair` frame in `out`.
fn pair_reply(out: &[String]) -> PairMsg {
    let frame = out.iter().map(|f| serde_json::from_str::<serde_json::Value>(f).expect("json")).find(|v| v["t"] == "pair").expect("a pair frame");
    serde_json::from_str(frame["m"].as_str().expect("m")).expect("a pairing message")
}

fn kinds(out: &[String]) -> Vec<String> {
    out.iter().map(|f| serde_json::from_str::<serde_json::Value>(f).ok().and_then(|v| v["t"].as_str().map(str::to_owned)).unwrap_or_else(|| "sealed".into())).collect()
}

/// Pair "Pixel" through the bridge's slot, both people pressing "These match".
fn pair(cx: &mut TestAppContext, bridge: &Entity<RemoteBridge>) -> PhoneSide {
    let out = bridge.update(cx, |b, cx| {
        b.start_pairing("https://app.test", cx).expect("the relay is set");
        b.take_outbox()
    });
    assert_eq!(kinds(&out), ["open_slot"]);
    let Some(PairingShown::Link { url, .. }) = bridge.read_with(cx, |b, _| b.pairing().cloned()) else { panic!("a link to show") };
    let link = PairLink::from_url(&url).expect("the QR link parses");
    let slot = link.s.clone();
    let (mut phone, p1) = PhonePairing::start(&link, "Pixel", now()).expect("fresh");
    let m = |msg: &PairMsg| serde_json::to_string(msg).expect("encodes");
    let p2 = pair_reply(&feed(cx, bridge, RelayMsg::Pair { slot: slot.clone(), m: m(&p1) }));
    let p3 = phone.receive(p2).expect("the Mac signed").expect("p3");
    assert!(feed(cx, bridge, RelayMsg::Pair { slot: slot.clone(), m: m(&p3) }).is_empty());
    let shown = bridge.read_with(cx, |b, _| b.pairing().cloned());
    assert_eq!(shown, Some(PairingShown::Compare(phone.sas().expect("emoji"))), "the Mac shows the phone's four emoji");
    let p4 = phone.confirm(true).expect("matches").expect("p4");
    assert!(feed(cx, bridge, RelayMsg::Pair { slot, m: m(&p4) }).is_empty(), "nothing kept before the Mac's own press");
    let out = bridge.update(cx, |b, cx| {
        b.confirm_pairing(true, cx);
        b.take_outbox()
    });
    assert_eq!(kinds(&out), ["pair", "set_allow", "close_slot"], "p5, the phone allowed, the slot shut");
    phone.receive(pair_reply(&out)).expect("p5 verifies");
    assert_eq!(bridge.read_with(cx, |b, _| b.pairing().cloned()), Some(PairingShown::Paired { device: "Pixel".into() }));
    phone.finished().expect("the phone keeps the pairing").clone()
}

fn hello() -> PhoneMsg {
    let device = DeviceInfo { build: "4f9a0c21b7e3d5aa".into(), ..DeviceInfo::default() };
    PhoneMsg::Hello(PhoneHello { proto: PROTO.into(), min: MIN_VERSION, max: MAX_VERSION, device, have: HaveList::default() })
}

#[gpui::test]
fn a_phone_pairs_then_its_sealed_hello_is_answered_once(cx: &mut TestAppContext) {
    let (bridge, dir) = bridge(cx);
    let side = pair(cx, &bridge);
    let keys = FrameKeys::derive(&side.k_pair, &side.pair_id);
    let epoch = (now() << 16) | 7;
    let frame = keys.seal(Dir::P2m, epoch, 1, &serde_json::to_vec(&hello()).expect("encodes"));
    let out = feed(cx, &bridge, RelayMsg::Sealed(frame.clone()));
    let answers: Vec<MacMsg> = out
        .iter()
        .map(|f| {
            let (_, plain) = keys.open(Dir::M2p, f).expect("sealed to this phone");
            serde_json::from_slice(&plain).expect("a Mac message")
        })
        .collect();
    assert!(matches!(&answers[..], [MacMsg::Hello(h), MacMsg::ListSnapshot(_)] if h.mac.name == "Studio Mac"), "{answers:?}");
    let build = bridge.read_with(cx, |b, _| b.file().pairs[0].build.clone());
    assert_eq!(build, "4f9a0c21b7e3d5aa", "the Devices page shows the phone app's build");
    // The relay replays the same frame: dropped, nothing answers.
    assert!(feed(cx, &bridge, RelayMsg::Sealed(frame)).is_empty(), "a replayed frame is dropped");
    // Sealed for another phone's id: dropped.
    let other = FrameKeys::derive(&[1; 32], &side.pair_id).seal(Dir::P2m, epoch, 2, &serde_json::to_vec(&hello()).expect("encodes"));
    assert!(feed(cx, &bridge, RelayMsg::Sealed(other)).is_empty(), "a frame under another key is dropped");
    // A notification action the relay says is from another phone: dropped.
    let action = keys.seal(Dir::P2m, epoch, 3, &serde_json::to_vec(&hello()).expect("encodes"));
    assert!(feed(cx, &bridge, RelayMsg::CmdHttp { req: "r-1".into(), pair_id: "someone-else".into(), frame: action }).is_empty(), "a misdirected action is dropped");
    // Removed: its next frame is not read, and the allow-list goes out without it.
    let out = bridge.update(cx, |b, cx| {
        b.remove_phone(&side.pair_id, cx);
        b.take_outbox()
    });
    assert_eq!(kinds(&out), ["set_allow"]);
    let after = keys.seal(Dir::P2m, epoch, 4, &serde_json::to_vec(&hello()).expect("encodes"));
    assert!(feed(cx, &bridge, RelayMsg::Sealed(after)).is_empty(), "a removed phone is not answered");
    std::fs::remove_dir_all(dir).ok();
}

#[gpui::test]
fn they_dont_match_keeps_nothing(cx: &mut TestAppContext) {
    let (bridge, dir) = bridge(cx);
    bridge.update(cx, |b, cx| b.start_pairing("https://app.test", cx).expect("set"));
    let Some(PairingShown::Link { url, .. }) = bridge.read_with(cx, |b, _| b.pairing().cloned()) else { panic!("a link") };
    let link = PairLink::from_url(&url).expect("parses");
    let (mut phone, p1) = PhonePairing::start(&link, "Pixel", now()).expect("fresh");
    let m = |msg: &PairMsg| serde_json::to_string(msg).expect("encodes");
    let p2 = pair_reply(&feed(cx, &bridge, RelayMsg::Pair { slot: link.s.clone(), m: m(&p1) }));
    let p3 = phone.receive(p2).expect("signed").expect("p3");
    feed(cx, &bridge, RelayMsg::Pair { slot: link.s.clone(), m: m(&p3) });
    let out = bridge.update(cx, |b, cx| {
        b.confirm_pairing(false, cx);
        b.take_outbox()
    });
    assert_eq!(kinds(&out), ["close_slot"]);
    assert_eq!(bridge.read_with(cx, |b, _| b.pairing().cloned()), Some(PairingShown::Failed));
    assert!(bridge.read_with(cx, |b, _| b.file().pairs.is_empty()), "nothing kept");
    std::fs::remove_dir_all(dir).ok();
}

/// A session that comes to need the person goes to a subscribed phone as
/// an encrypted push (none on the first look after launch, none to a
/// muted phone); the relay's frame carries no title.
#[cfg(feature = "probe")]
#[gpui::test]
fn a_session_that_comes_to_need_you_is_pushed_to_the_phone(cx: &mut TestAppContext) {
    use base64::Engine as _;
    use ring::agreement::{EphemeralPrivateKey, ECDH_P256};
    let state = crate::test_support::hermetic_state("remote-push");
    let (bridge, dir) = bridge(cx);
    let key = EphemeralPrivateKey::generate(&ECDH_P256, &ring::rand::SystemRandom::new()).expect("a key");
    let p256dh = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(key.compute_public_key().expect("public").as_ref());
    let sub = PushSub { endpoint: "https://push.example/x".into(), p256dh, auth: base64::engine::general_purpose::URL_SAFE_NO_PAD.encode([5u8; 16]) };
    let side = baaz_remote::pairing::MacSide { pair_id: "p1".into(), k_pair: [9; 32], relay_token: vec![1; 32], device_name: "Pixel".into() };
    bridge.update(cx, |b, cx| {
        b.store().add_pair(&side, now()).expect("kept");
        b.store().set_push_sub("p1", sub).expect("kept");
        b.reload(cx);
    });
    let mut row = crate::sidebar::tests::entry("s-1");
    row.label = "Fix the build".into();
    row.running = true;
    let list = cx.new(|_| crate::session_list::SessionList::new());
    list.update(cx, |l, _| l.sessions = vec![row]);
    let pushes = |cx: &mut TestAppContext| -> Vec<String> {
        bridge.update(cx, |b, cx| {
            b.flush_now(cx);
            b.take_outbox()
        })
        .into_iter()
        .filter(|f| f.contains("\"t\":\"push\""))
        .collect()
    };
    bridge.update(cx, |b, cx| b.observe_list(list.clone(), cx));
    assert!(pushes(cx).is_empty(), "the first look only learns");
    list.update(cx, |l, cx| {
        l.sessions[0].attention = vec![provider::facts::Attention::ApprovalPending];
        cx.notify();
    });
    let sent = pushes(cx);
    assert_eq!(sent.len(), 1, "one push to the one phone");
    assert!(!sent[0].contains("Fix the build"), "the relay never reads the title");
    // Muted, the next move goes nowhere.
    bridge.update(cx, |b, cx| {
        b.store().set_muted("p1", true).expect("kept");
        b.reload(cx);
    });
    list.update(cx, |l, cx| {
        l.sessions[0].attention = Vec::new();
        l.sessions[0].running = false;
        l.sessions[0].last_error = Some("boom".into());
        cx.notify();
    });
    assert!(pushes(cx).is_empty(), "a muted phone gets nothing");
    std::fs::remove_dir_all(dir).ok();
    crate::test_support::restore_state(state);
}

/// Spec §7.2 item 8 on the real bridge: through a pairing, a phone's
/// hello, a command that runs on a session and the phone's goodbye, the
/// bridge's lines name ops and pairing ids only — no key, token, push
/// secret, frame or word of the session.
#[cfg(feature = "probe")]
#[gpui::test]
fn no_key_token_or_content_reaches_the_log(cx: &mut TestAppContext) {
    use base64::Engine as _;
    let state = crate::test_support::hermetic_state("remote-log");
    let (bridge, dir, lines) = bridge_logging(cx);
    let side = pair(cx, &bridge);
    let keys = FrameKeys::derive(&side.k_pair, &side.pair_id);
    let epoch = (now() << 16) | 9;
    let mut ctr = 0;
    let mut send = |cx: &mut TestAppContext, msg: PhoneMsg| {
        ctr += 1;
        feed(cx, &bridge, RelayMsg::Sealed(keys.seal(Dir::P2m, epoch, ctr, &serde_json::to_vec(&msg).expect("encodes"))))
    };
    let frames = send(cx, hello());
    let push = PushSub { endpoint: "https://push.example/secret-path".into(), p256dh: "BPushKeyMaterialThatMustStayOut".into(), auth: "AuthSecretStaysOut".into() };
    send(cx, PhoneMsg::PushSub(push.clone()));
    // A live session, and the phone sends it words.
    let vc = cx.add_empty_window();
    let (view, _tx) = crate::test_support::open_lane_view(vc, "s-1");
    let runtime = vc.update(|_, cx| view.read(cx).runtime().clone());
    vc.update(|_, cx| bridge.update(cx, |b, cx| b.sync_runtimes(std::slice::from_ref(&runtime), cx)));
    let words = "deploy the private branch now";
    let cmd = Cmd { cmd_id: "c-1".into(), issued_at: now(), op: Op::Send { sid: "s-1".into(), text: words.into() } };
    let acked = send(vc, PhoneMsg::Cmd(cmd));
    assert!(!acked.is_empty(), "the command is answered");
    send(vc, PhoneMsg::Bye(Bye::default()));
    let lines = lines.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    assert!(lines.iter().any(|l| l == &format!("send from {}", side.pair_id)), "the op is logged: {lines:?}");
    let k_pair_hex: String = side.k_pair.iter().map(|b| format!("{b:02x}")).collect();
    let secrets = [
        k_pair_hex,
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(&side.relay_token),
        base64::engine::general_purpose::STANDARD.encode(&side.relay_token),
        push.p256dh.clone(),
        push.auth.clone(),
        push.endpoint.clone(),
        words.to_owned(),
        frames[0].clone(),
    ];
    for line in &lines {
        for secret in &secrets {
            assert!(!line.contains(secret.as_str()), "a log line carries a secret or content: {line:?}");
        }
    }
    std::fs::remove_dir_all(dir).ok();
    crate::test_support::restore_state(state);
}
