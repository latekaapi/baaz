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

/// A phone paired with a bridge, for tests of the window's side: it
/// seals what it says and opens what the Mac sends it.
pub(crate) struct TestPhone {
    keys: FrameKeys,
    epoch: u64,
    ctr: u64,
    /// The phone's replay window: a frame it has seen, or one too old, is dropped.
    window: std::cell::RefCell<baaz_remote::replay::ReplayWindow>,
}

impl TestPhone {
    /// Pair "Pixel" with `bridge`, whose relay must be set.
    pub(crate) fn pair(cx: &mut TestAppContext, bridge: &Entity<RemoteBridge>) -> Self {
        let side = pair(cx, bridge);
        Self { keys: FrameKeys::derive(&side.k_pair, &side.pair_id), epoch: (now() << 16) | 3, ctr: 0, window: Default::default() }
    }

    /// Say `msg`; what the Mac answered at once.
    pub(crate) fn says(&mut self, cx: &mut TestAppContext, bridge: &Entity<RemoteBridge>, msg: &PhoneMsg) -> Vec<MacMsg> {
        self.ctr += 1;
        let frame = self.keys.seal(Dir::P2m, self.epoch, self.ctr, &serde_json::to_vec(msg).expect("encodes"));
        let out = feed(cx, bridge, RelayMsg::Sealed(frame));
        self.open(&out)
    }

    /// What the Mac sent since, flushed.
    pub(crate) fn hears(&self, cx: &mut TestAppContext, bridge: &Entity<RemoteBridge>) -> Vec<MacMsg> {
        let out = bridge.update(cx, |b, cx| {
            b.flush_now(cx);
            b.take_outbox()
        });
        self.open(&out)
    }

    /// What the Mac sent already, with no flush.
    pub(crate) fn heard_now(&self, cx: &mut TestAppContext, bridge: &Entity<RemoteBridge>) -> Vec<MacMsg> {
        let out = bridge.update(cx, |b, _| b.take_outbox());
        self.open(&out)
    }

    fn open(&self, out: &[String]) -> Vec<MacMsg> {
        out.iter()
            .filter_map(|f| self.keys.open(Dir::M2p, f).ok())
            .filter(|(header, _)| header.epoch().is_some_and(|epoch| self.window.borrow_mut().accept(epoch, header.c, now()).is_ok()))
            .map(|(_, plain)| serde_json::from_slice(&plain).expect("a Mac message"))
            .collect()
    }
}

/// A phone's hello.
pub(crate) fn hello() -> PhoneMsg {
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
        l.invalidate(cx);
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
        l.invalidate(cx);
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

/// Setting a relay in a test connects nowhere: no transport, status Off.
#[gpui::test]
fn a_test_build_never_reaches_the_relay(cx: &mut TestAppContext) {
    let (bridge, dir) = bridge(cx);
    bridge.update(cx, |b, cx| b.set_relay(Some("wss://relay.test".into()), None, None, cx).expect("kept"));
    assert_eq!(bridge.read_with(cx, |b, _| b.status().clone()), super::RelayStatus::Off);
    std::fs::remove_dir_all(dir).ok();
}

/// A provisional id renamed when its session opened: the phone sees the
/// old row leave and the new one arrive.
#[cfg(feature = "probe")]
#[gpui::test]
fn alias_rekeys_stream(cx: &mut TestAppContext) {
    let state = crate::test_support::hermetic_state("remote-rekey");
    let (bridge, dir) = bridge(cx);
    let mut row = crate::sidebar::tests::entry("draft-1");
    row.label = "Fix the build".into();
    let list = cx.new(|_| crate::session_list::SessionList::new());
    list.update(cx, |l, _| l.sessions = vec![row]);
    bridge.update(cx, |b, cx| b.observe_list(list.clone(), cx));
    let mut phone = TestPhone::pair(cx, &bridge);
    let answers = phone.says(cx, &bridge, &hello());
    assert!(answers.iter().any(|m| matches!(m, MacMsg::ListSnapshot(s) if s.rows.iter().any(|r| r.id == "draft-1"))), "{answers:?}");
    // The list takes the real id before it notifies; the window re-keys the bridge.
    list.update(cx, |l, _| l.sessions[0].id = "s-real".into());
    let _ = phone.heard_now(cx, &bridge);
    bridge.update(cx, |b, cx| b.rekey("draft-1", "s-real", cx));
    // At once, not at the next flush.
    let heard: Vec<MacMsg> = phone.heard_now(cx, &bridge);
    let ops: Vec<ListOp> = heard.iter().flat_map(|m| match m {
        MacMsg::ListDelta(d) => d.ops.clone(),
        _ => Vec::new(),
    }).collect();
    assert!(ops.iter().any(|op| matches!(op, ListOp::RowRemoved { id } if id == "draft-1")), "{ops:?}");
    assert!(ops.iter().any(|op| matches!(op, ListOp::RowUpsert { row } if row.id == "s-real")), "{ops:?}");
    std::fs::remove_dir_all(dir).ok();
    crate::test_support::restore_state(state);
}

/// Settings › Devices redraws through the bridge alone, and only when what
/// it draws moved: a form edit redraws, re-reading an unchanged file does
/// not. A link past its time ends as "pairing stopped", its slot shut.
#[gpui::test]
fn the_page_redraws_once_per_change_and_a_late_link_ends(cx: &mut TestAppContext) {
    let (bridge, dir) = bridge(cx);
    let redraws = std::rc::Rc::new(std::cell::Cell::new(0));
    let seen = redraws.clone();
    let _watch = cx.update(|cx| cx.observe(&bridge, move |_, _| seen.set(seen.get() + 1)));
    bridge.update(cx, |b, cx| b.reload(cx));
    let settled = redraws.get();
    bridge.update(cx, |b, cx| b.reload(cx));
    assert_eq!(redraws.get(), settled, "nothing moved, no redraw");
    bridge.update(cx, |b, cx| b.edit_form(|form| form.remove_armed = Some("p".into()), cx));
    assert_eq!(redraws.get(), settled + 1, "the form moved");

    bridge.update(cx, |b, cx| b.start_pairing("https://app.test", cx).expect("set"));
    bridge.update(cx, |b, _| b.take_outbox());
    bridge.update(cx, |b, cx| {
        if let Some(pairing) = b.pairing.as_mut() {
            pairing.shown = PairingShown::Link { url: "https://app.test/#p=late".into(), expires: 1 };
        }
        b.publish(cx);
    });
    assert_eq!(bridge.read_with(cx, |b, _| b.pairing().cloned()), Some(PairingShown::Failed));
    assert_eq!(kinds(&bridge.update(cx, |b, _| b.take_outbox())), ["close_slot"]);
    std::fs::remove_dir_all(dir).ok();
}

/// A project added without the list redrawing (first run's folder, Add
/// project) still reaches a phone that says hello: the bridge reads the
/// projects as it answers, not only when the list notifies.
#[cfg(feature = "probe")]
#[gpui::test]
fn a_project_added_quietly_reaches_the_phone(cx: &mut TestAppContext) {
    let state = crate::test_support::hermetic_state("remote-catalog");
    let (bridge, dir) = bridge(cx);
    let list = cx.new(|_| crate::session_list::SessionList::new());
    bridge.update(cx, |b, cx| b.observe_list(list.clone(), cx));
    list.update(cx, |l, _| {
        l.projects.add(&dir);
    });
    let mut phone = TestPhone::pair(cx, &bridge);
    let answers = phone.says(cx, &bridge, &hello());
    let name = dir.file_name().expect("a name").to_string_lossy().into_owned();
    assert!(answers.iter().any(|m| matches!(m, MacMsg::ListSnapshot(s) if s.projects.iter().any(|p| p.name == name))), "{answers:?}");
    std::fs::remove_dir_all(dir).ok();
    crate::test_support::restore_state(state);
}

/// The push service says a subscription is gone (404/410): the Mac drops it
/// and pushes to it no more. Any other answer keeps it.
#[gpui::test]
fn a_gone_subscription_is_dropped(cx: &mut TestAppContext) {
    let (bridge, _dir) = bridge(cx);
    let side = baaz_remote::pairing::MacSide { pair_id: "p1".into(), k_pair: [9; 32], relay_token: vec![1; 32], device_name: "Pixel".into() };
    let sub = PushSub { endpoint: "https://push.example/x".into(), p256dh: "P".into(), auth: "A".into() };
    bridge.update(cx, |b, cx| {
        b.store().add_pair(&side, now()).expect("kept");
        b.store().set_push_sub("p1", sub).expect("kept");
        b.reload(cx);
    });
    let has_sub = |cx: &mut TestAppContext| bridge.update(cx, |b, _| b.store().push_sub("p1").is_some());
    feed(cx, &bridge, RelayMsg::PushResult { id: Some("p1".into()), status: 503, error: None });
    assert!(has_sub(cx), "a busy push service keeps the subscription");
    feed(cx, &bridge, RelayMsg::PushResult { id: Some("p1".into()), status: 410, error: None });
    assert!(!has_sub(cx), "a gone subscription is dropped");
}

/// The relay drops and comes back: the Mac's frames after it are new to
/// the phone, not replays of the ones before.
#[gpui::test]
fn after_a_relay_reconnect_the_phone_still_hears_the_mac(cx: &mut TestAppContext) {
    let (bridge, _dir) = bridge(cx);
    let mut phone = TestPhone::pair(cx, &bridge);
    assert!(!phone.says(cx, &bridge, &hello()).is_empty(), "answered before");
    bridge.update(cx, |b, cx| {
        b.on_event(Event::Offline { why: "test".into(), retry_in: std::time::Duration::ZERO }, cx);
        b.on_event(Event::Online, cx);
        b.take_outbox();
    });
    assert!(!phone.says(cx, &bridge, &hello()).is_empty(), "answered after the relay came back");
}

/// A session no runtime holds is read from the transcript store (spec
/// §1.1): the phone gets its turns, read-only, and no ask it left pending.
#[cfg(feature = "probe")]
#[gpui::test]
fn a_session_not_open_on_the_mac_is_served_from_its_kept_turns(cx: &mut TestAppContext) {
    use aui_protocol::{ApprovalScope, ApprovalState, Block, Turn, TurnMeta};
    let state = crate::test_support::hermetic_state("remote-stored");
    let (bridge, _dir) = bridge(cx);
    let mut phone = TestPhone::pair(cx, &bridge);
    phone.says(cx, &bridge, &hello());
    let entry = crate::sidebar::tests::entry("s-kept");
    let provider = entry.provider.as_str();
    let approval = Block::approval("ap1", "Bash", "rm -rf build", "Clean up", "/tmp/kept-project", vec![], ApprovalScope::ThisCommand, ApprovalState::Pending, None);
    let turns = vec![
        Turn::User { id: "u1".into(), text: "Tidy the README".into(), attachments: vec![], mentions: vec![], timestamp: Some(1) },
        Turn::Assistant { id: "a1".into(), blocks: vec![Block::text("Done."), approval], meta: TurnMeta::default(), timestamp: Some(2) },
    ];
    baaz_core::transcripts::record_settled(&state.2, provider, "native-kept", None, 0, &turns);
    let record = baaz_core::provider_sessions::ProviderSessionRecord {
        provider: provider.to_owned(),
        session_id: "native-kept".into(),
        workspace: Some("/tmp/kept-project".into()),
        created_ms: 1,
        updated_ms: 2,
        turns: 1,
        origin: None,
    };
    let list = cx.new(|_| crate::session_list::SessionList::new());
    list.update(cx, |l, _| {
        l.sessions = vec![entry];
        l.provider_sessions.insert("s-kept".into(), record);
    });
    bridge.update(cx, |b, cx| b.observe_list(list.clone(), cx));
    let heard = phone.says(cx, &bridge, &PhoneMsg::Subscribe(Subscribe { sid: "s-kept".into(), have: None, tail: None }));
    let snapshot = heard.iter().find_map(|m| if let MacMsg::SessSnapshot(s) = m { Some(s) } else { None }).expect("a snapshot, not an error");
    let ids: Vec<&str> = snapshot.turns.iter().map(|t| t.id.as_str()).collect();
    assert_eq!(ids, ["u1", "a1"]);
    assert!(snapshot.asks.is_empty(), "a kept session's pending card cannot be answered");
    assert!(!snapshot.header.busy);
    crate::test_support::restore_state(state);
}

/// The capture verbs say when they did nothing (spec §5.3): arming a
/// Remove already armed is refused.
#[cfg(feature = "probe")]
#[gpui::test]
fn a_devices_verb_that_changes_nothing_says_so(cx: &mut TestAppContext) {
    let state = crate::test_support::hermetic_state("remote-verbs");
    cx.update(|cx| {
        assert!(crate::remote::devices::step_devices("arm", cx).is_err(), "no phone to arm");
        crate::remote::devices::step_devices("phones", cx).expect("two phones");
        crate::remote::devices::step_devices("arm", cx).expect("armed");
        assert!(crate::remote::devices::step_devices("arm", cx).is_err(), "armed already");
        assert!(crate::remote::devices::step_devices("confirm", cx).is_err(), "no emoji shown");
    });
    crate::test_support::restore_state(state);
}

/// With the relay down, a pairing slot cannot open: starting one is
/// refused rather than showing a code no phone can use.
#[gpui::test]
fn pairing_waits_for_the_relay(cx: &mut TestAppContext) {
    let (bridge, _dir) = bridge(cx);
    bridge.update(cx, |b, cx| b.on_event(Event::Offline { why: "test".into(), retry_in: std::time::Duration::from_secs(1) }, cx));
    let started = bridge.update(cx, |b, cx| b.start_pairing("https://app.test", cx));
    assert!(started.is_err(), "no slot while the relay is unreachable");
    assert!(bridge.read_with(cx, |b, _| b.pairing().is_none()), "no code shown");
}

/// Words to a session no runtime holds open it in the background: the Mac
/// says the phone did it once it opened, and not at all when it did not.
#[gpui::test]
fn a_background_open_toasts_only_once_it_opened(cx: &mut TestAppContext) {
    let (bridge, _dir) = bridge(cx);
    let mut phone = TestPhone::pair(cx, &bridge);
    phone.says(cx, &bridge, &hello());
    let toasts: std::rc::Rc<std::cell::RefCell<Vec<String>>> = Default::default();
    let opens: std::rc::Rc<std::cell::RefCell<Vec<String>>> = Default::default();
    let (t, o) = (toasts.clone(), opens.clone());
    bridge.update(cx, |b, _| {
        b.set_on_action(move |action, _| t.borrow_mut().push(action.op.to_owned()));
        b.set_on_open(move |work, _| o.borrow_mut().push(work.cmd_id().to_owned()));
    });
    let list = cx.new(|_| crate::session_list::SessionList::new());
    list.update(cx, |l, _| l.sessions = vec![crate::sidebar::tests::entry("kept")]);
    bridge.update(cx, |b, cx| b.observe_list(list.clone(), cx));
    let send = |id: &str| PhoneMsg::Cmd(Cmd { cmd_id: id.into(), issued_at: now(), op: Op::Send { sid: "kept".into(), text: "Go on".into() } });
    phone.says(cx, &bridge, &send("c1"));
    assert_eq!(*opens.borrow(), ["c1"]);
    assert!(toasts.borrow().is_empty(), "nothing said before it opened");
    bridge.update(cx, |b, cx| b.landed("c1", Err(()), cx));
    assert!(toasts.borrow().is_empty(), "an open that failed is not said to have happened");
    phone.says(cx, &bridge, &send("c2"));
    bridge.update(cx, |b, cx| b.landed("c2", Ok("kept".into()), cx));
    assert_eq!(*toasts.borrow(), ["send"]);
    // Reading the diff is not an action, and a refused stop did nothing.
    let op = |id: &str, op: Op| PhoneMsg::Cmd(Cmd { cmd_id: id.into(), issued_at: now(), op });
    phone.says(cx, &bridge, &op("c3", Op::DiffFiles { sid: "kept".into(), turn_id: None }));
    let refused = phone.says(cx, &bridge, &op("c4", Op::Stop { sid: "kept".into() }));
    assert!(refused.iter().any(|m| matches!(m, MacMsg::Error(_))), "{refused:?}");
    assert_eq!(*toasts.borrow(), ["send"], "neither is said to have happened");
}

/// A phone's query finds a session by a word only its turns hold, and a
/// query written as FTS5 syntax is read as words: no error, no other row,
/// and the words in it still find theirs.
#[test]
fn a_phone_query_finds_turn_words_and_reads_syntax_as_words() {
    let row = |id: &str, label: &str, body: &str| crate::search::SessionRow {
        session_id: id.into(),
        label: label.into(),
        title: String::new(),
        first_prompt: String::new(),
        body: body.into(),
        project: String::new(),
        workspace: None,
    };
    let mut connection = crate::search::open_at(std::path::Path::new(":memory:")).expect("opens");
    crate::search::rebuild_sessions(
        &mut connection,
        &[row("s-1", "Parser work", "the cormorant flew over the build"), row("s-2", "Other", "nothing here"), row("s-3", "Third", "plain words")],
    )
    .expect("seeded");
    let ids = |query: &str| crate::search::session_ids(&connection, query, 50);
    assert_eq!(ids("cormorant"), ["s-1"], "a word only in a turn body");
    for crafted in ["\"", "cormorant\" OR \"nothing", "NEAR(cormorant nothing)", "*", "-cormorant", "^cormorant", "cormorant)", "(", "s-2:*", "label:Other"] {
        let found = ids(crafted);
        assert!(!found.contains(&"s-3".to_owned()), "{crafted:?} found {found:?}");
        if crafted.contains("cormorant") && !crafted.contains("nothing") {
            assert_eq!(found, ["s-1"], "{crafted:?}: its word still finds its session");
        }
    }
    assert!(ids("cormorant\" OR \"nothing").is_empty(), "OR is a word, so all three must match");
}

/// A 400-turn kept session is read by range: a phone asking for its tail
/// gets the newest 30 and the bridge holds 30; each older page reads only
/// its own turns from the store, never the whole transcript.
#[cfg(feature = "probe")]
#[gpui::test]
fn a_long_kept_session_is_read_a_page_at_a_time(cx: &mut TestAppContext) {
    use aui_protocol::Turn;
    let state = crate::test_support::hermetic_state("remote-range");
    let (bridge, _dir) = bridge(cx);
    let mut phone = TestPhone::pair(cx, &bridge);
    phone.says(cx, &bridge, &hello());
    let entry = crate::sidebar::tests::entry("s-long");
    let provider = entry.provider.as_str();
    let turns: Vec<Turn> = (0..400).map(|n| Turn::User { id: format!("u{n}"), text: format!("turn {n}"), attachments: vec![], mentions: vec![], timestamp: Some(n) }).collect();
    baaz_core::transcripts::record_settled(&state.2, provider, "native-long", None, 0, &turns);
    let record = baaz_core::provider_sessions::ProviderSessionRecord {
        provider: provider.to_owned(),
        session_id: "native-long".into(),
        workspace: Some("/tmp/long-project".into()),
        created_ms: 1,
        updated_ms: 2,
        turns: 200,
        origin: None,
    };
    let list = cx.new(|_| crate::session_list::SessionList::new());
    list.update(cx, |l, _| {
        l.sessions = vec![entry];
        l.provider_sessions.insert("s-long".into(), record);
    });
    bridge.update(cx, |b, cx| b.observe_list(list.clone(), cx));
    let held = |cx: &mut TestAppContext| bridge.read_with(cx, |b, _| b.stored.sessions.get("s-long").map(|k| (k.first, k.session.turns.len())));

    let heard = phone.says(cx, &bridge, &PhoneMsg::Subscribe(Subscribe { sid: "s-long".into(), have: None, tail: Some(30) }));
    let snapshot = heard.iter().find_map(|m| if let MacMsg::SessSnapshot(s) = m { Some(s) } else { None }).expect("a snapshot");
    assert_eq!((snapshot.first, snapshot.turns.len()), (370, 30));
    assert_eq!(snapshot.turns[0].id, "u370");
    assert_eq!(held(cx), Some((370, 30)), "only the tail was read");

    let heard = phone.says(cx, &bridge, &PhoneMsg::Older(Older { req: "o1".into(), sid: "s-long".into(), before: 370, limit: 30 }));
    let page = heard.iter().find_map(|m| if let MacMsg::SessOlder(p) = m { Some(p) } else { None }).expect("an older page");
    assert_eq!((page.first, page.turns.len()), (340, 30));
    assert_eq!(page.turns.last().map(|t| t.id.as_str()), Some("u369"));
    assert_eq!(held(cx), Some((340, 60)), "one more page read");
    crate::test_support::restore_state(state);
}

/// A kept session's diff is of all its turns, not only the page the phone
/// read: two edits to one path, one far back, list as one entry with their
/// lines summed, and a turn's diff is that turn's alone.
#[cfg(feature = "probe")]
#[gpui::test]
fn a_kept_session_diff_lists_each_path_once_across_all_its_turns(cx: &mut TestAppContext) {
    use aui_protocol::{Block, Diff, DiffKind, DiffLine, Hunk, ToolBody, ToolCall, ToolKind, ToolStatus, Turn, TurnMeta};
    let state = crate::test_support::hermetic_state("remote-diff");
    let (bridge, _dir) = bridge(cx);
    let mut phone = TestPhone::pair(cx, &bridge);
    phone.says(cx, &bridge, &hello());
    let entry = crate::sidebar::tests::entry("s-diff");
    let provider = entry.provider.as_str();
    let edit = |id: &str, adds: u32, dels: u32| {
        let lines = (0..adds).map(|n| DiffLine { kind: DiffKind::Add, old_no: None, new_no: Some(n), text: format!("line {n}") }).collect();
        let diff = Diff { path: "src/lib.rs".into(), hunks: vec![Hunk { header: "@@ -1 +1 @@".into(), lines }], added: adds, removed: dels };
        let call = ToolCall { id: id.into(), kind: ToolKind::Edit, verb: "Edit".into(), target: diff.path.clone(), status: ToolStatus::Success, duration_ms: None, body: ToolBody::Edit { diff }, diff_stat: None };
        Turn::Assistant { id: format!("a-{id}"), blocks: vec![Block::tool_call(call)], meta: TurnMeta::default(), timestamp: None }
    };
    let mut turns: Vec<Turn> = (0..80).map(|n| Turn::User { id: format!("u{n}"), text: format!("turn {n}"), attachments: vec![], mentions: vec![], timestamp: Some(n) }).collect();
    turns[3] = edit("early", 4, 1);
    turns[78] = edit("late", 2, 3);
    baaz_core::transcripts::record_settled(&state.2, provider, "native-diff", None, 0, &turns);
    let record = baaz_core::provider_sessions::ProviderSessionRecord {
        provider: provider.to_owned(),
        session_id: "native-diff".into(),
        workspace: Some("/tmp/diff-project".into()),
        created_ms: 1,
        updated_ms: 2,
        turns: 80,
        origin: None,
    };
    let list = cx.new(|_| crate::session_list::SessionList::new());
    list.update(cx, |l, _| {
        l.sessions = vec![entry];
        l.provider_sessions.insert("s-diff".into(), record);
    });
    bridge.update(cx, |b, cx| b.observe_list(list.clone(), cx));
    phone.says(cx, &bridge, &PhoneMsg::Subscribe(Subscribe { sid: "s-diff".into(), have: None, tail: Some(30) }));
    let op = |id: &str, op: Op| PhoneMsg::Cmd(Cmd { cmd_id: id.into(), issued_at: now(), op });

    let heard = phone.says(cx, &bridge, &op("d1", Op::DiffFiles { sid: "s-diff".into(), turn_id: None }));
    let files = heard.iter().find_map(|m| if let MacMsg::DiffFiles(d) = m { Some(d.files.clone()) } else { None }).unwrap_or_else(|| panic!("{heard:?}"));
    assert_eq!(files.iter().map(|f| (f.path.as_str(), f.plus, f.minus)).collect::<Vec<_>>(), vec![("src/lib.rs", 6, 4)]);

    let heard = phone.says(cx, &bridge, &op("d2", Op::DiffFiles { sid: "s-diff".into(), turn_id: Some("a-late".into()) }));
    let files = heard.iter().find_map(|m| if let MacMsg::DiffFiles(d) = m { Some(d.files.clone()) } else { None }).expect("a turn's files");
    assert_eq!(files.iter().map(|f| (f.plus, f.minus)).collect::<Vec<_>>(), vec![(2, 3)]);

    let heard = phone.says(cx, &bridge, &op("d3", Op::DiffFile { sid: "s-diff".into(), turn_id: None, path: "src/lib.rs".into() }));
    let hunks = heard.iter().find_map(|m| if let MacMsg::DiffFile(d) = m { Some(d.hunks.clone()) } else { None }).expect("a file's hunks");
    assert_eq!(hunks.iter().map(|h| h.lines.len()).sum::<usize>(), 6);
    crate::test_support::restore_state(state);
}

/// A Muse session Baaz kept is read from that copy while it is as fresh as
/// Muse's index (no Muse turn runs); once Muse has moved on, the row says it
/// cannot be read here and a subscribe is refused.
#[cfg(feature = "probe")]
#[gpui::test]
fn a_kept_muse_session_reads_only_while_fresh(cx: &mut TestAppContext) {
    use super::LiveModel;
    use aui_protocol::Turn;
    use baaz_remote::endpoint::Model as _;
    let state = crate::test_support::hermetic_state("remote-muse");
    let (bridge, _dir) = bridge(cx);
    let mut phone = TestPhone::pair(cx, &bridge);
    phone.says(cx, &bridge, &hello());
    let mut entry = crate::sidebar::tests::entry("m-kept");
    entry.provider = baaz_core::providers::ProviderId::native_lister();
    let turns = vec![Turn::User { id: "u0".into(), text: "Kept words".into(), attachments: vec![], mentions: vec![], timestamp: Some(1) }];
    baaz_core::transcripts::record_settled(&state.2, "muse", "m-kept", Some(77), 0, &turns);
    let stamp = |at: i64| {
        let mut index = std::collections::HashMap::new();
        index.insert("m-kept".to_owned(), baaz_core::index::IndexEntry { updated_at_us: Some(at), ..Default::default() });
        std::sync::Arc::new(index)
    };
    let list = cx.new(|_| crate::session_list::SessionList::new());
    list.update(cx, |l, _| {
        l.sessions = vec![entry];
        l.index = stamp(77);
    });
    bridge.update(cx, |b, cx| {
        b.observe_list(list.clone(), cx);
        b.flush_now(cx);
    });
    let readable = |cx: &mut TestAppContext| {
        bridge.update(cx, |b, cx| {
            let model = LiveModel::new(cx, b.list.as_ref().map(|(l, _)| l), &b.runtimes, &b.stored, &b.projects, &b.providers);
            model.browse_rows().into_iter().find(|r| r.id == "m-kept").map(|r| r.readable)
        })
    };
    assert_eq!(readable(cx), Some(true), "kept and fresh");
    let heard = phone.says(cx, &bridge, &PhoneMsg::Subscribe(Subscribe { sid: "m-kept".into(), have: None, tail: Some(30) }));
    let snapshot = heard.iter().find_map(|m| if let MacMsg::SessSnapshot(s) = m { Some(s) } else { None }).expect("read from the kept copy");
    assert_eq!(snapshot.turns.len(), 1);

    // Muse moved on (a turn in another client): the copy is stale.
    bridge.update(cx, |b, _| b.stored.sessions.clear());
    list.update(cx, |l, _| l.index = stamp(78));
    // As the list's observer does when the window says the list changed.
    bridge.update(cx, |b, cx| {
        b.list_dirty = true;
        b.flush_now(cx);
    });
    assert_eq!(readable(cx), Some(false), "stale: open it on the Mac");
    let heard = phone.says(cx, &bridge, &PhoneMsg::Subscribe(Subscribe { sid: "m-kept".into(), have: None, tail: Some(30) }));
    assert!(heard.iter().any(|m| matches!(m, MacMsg::Error(e) if e.code == ErrorCode::UnknownSession)), "{heard:?}");
    crate::test_support::restore_state(state);
}

/// Kept sessions for the hold tests: `n` sessions of `turns` turns each,
/// listed, with their provider records.
#[cfg(feature = "probe")]
fn kept_sessions(cx: &mut TestAppContext, bridge: &Entity<RemoteBridge>, state: &std::path::Path, n: usize, turns: usize, hide: &[&str]) -> Entity<crate::session_list::SessionList> {
    use aui_protocol::Turn;
    let mut entries = Vec::new();
    let mut records = Vec::new();
    for i in 0..n {
        let sid = format!("s-held-{i}");
        let mut entry = crate::sidebar::tests::entry(&sid);
        entry.hidden = hide.contains(&sid.as_str());
        let provider = entry.provider.as_str().to_owned();
        let history: Vec<Turn> = (0..turns).map(|t| Turn::User { id: format!("u{t}"), text: format!("turn {t}"), attachments: vec![], mentions: vec![], timestamp: Some(t as u64) }).collect();
        baaz_core::transcripts::record_settled(state, &provider, &format!("native-{i}"), None, 0, &history);
        records.push((sid.clone(), baaz_core::provider_sessions::ProviderSessionRecord { provider, session_id: format!("native-{i}"), workspace: Some("/tmp/held".into()), created_ms: 1, updated_ms: 2, turns: turns as u64, origin: None }));
        entries.push(entry);
    }
    let list = cx.new(|_| crate::session_list::SessionList::new());
    list.update(cx, |l, _| {
        l.sessions = entries;
        l.provider_sessions.extend(records);
    });
    bridge.update(cx, |b, cx| {
        b.observe_list(list.clone(), cx);
        b.flush_now(cx);
    });
    list
}

/// A phone reads a kept session a page at a time, and however many it
/// opens or asks a diff of, the Mac holds only a few in memory; a session
/// that leaves the list leaves nothing held.
#[cfg(feature = "probe")]
#[gpui::test]
fn the_mac_holds_a_page_of_a_few_kept_sessions_whatever_a_phone_asks(cx: &mut TestAppContext) {
    let state = crate::test_support::hermetic_state("remote-held");
    let (bridge, _dir) = bridge(cx);
    let mut phone = TestPhone::pair(cx, &bridge);
    phone.says(cx, &bridge, &hello());
    let _list = kept_sessions(cx, &bridge, &state.2, 12, 80, &[]);
    let held = |cx: &mut TestAppContext| bridge.read_with(cx, |b, _| (b.stored.sessions.len(), b.stored.sessions.values().map(|k| k.session.turns.len()).max().unwrap_or(0)));

    // No tail asked: still one page, never the whole session.
    phone.says(cx, &bridge, &PhoneMsg::Subscribe(Subscribe { sid: "s-held-0".into(), have: None, tail: None }));
    assert_eq!(held(cx), (1, baaz_remote::wire::PAGE_TURNS as usize));

    let op = |id: String, sid: String| PhoneMsg::Cmd(Cmd { cmd_id: id, issued_at: now(), op: Op::DiffFiles { sid, turn_id: None } });
    for i in 0..12 {
        phone.says(cx, &bridge, &op(format!("d{i}"), format!("s-held-{i}")));
    }
    let (count, _) = held(cx);
    assert!(count <= super::KEPT_HELD, "{count} kept sessions held");
    // The one asked last is still held whole for its diff.
    assert!(bridge.read_with(cx, |b, _| b.stored.sessions.get("s-held-11").is_some_and(|k| k.first == 0 && k.session.turns.len() == 80)));
    // An evicted one reads again on its next Older.
    let heard = phone.says(cx, &bridge, &PhoneMsg::Older(Older { req: "o1".into(), sid: "s-held-0".into(), before: 50, limit: 10 }));
    let page = heard.iter().find_map(|m| if let MacMsg::SessOlder(p) = m { Some(p.clone()) } else { None }).unwrap_or_else(|| panic!("{heard:?}"));
    assert_eq!((page.first, page.turns.len()), (40, 10));

    bridge.update(cx, |b, _| b.forget("s-held-11"));
    assert!(bridge.read_with(cx, |b, _| !b.stored.sessions.contains_key("s-held-11")), "a forgotten session leaves nothing held");
    crate::test_support::restore_state(state);
}

/// A session the person cannot browse to (hidden, a side session) is not
/// read to a phone, kept or live, however its id was learnt.
#[cfg(feature = "probe")]
#[gpui::test]
fn a_hidden_session_is_never_read_to_a_phone(cx: &mut TestAppContext) {
    let state = crate::test_support::hermetic_state("remote-hidden");
    let (bridge, _dir) = bridge(cx);
    let mut phone = TestPhone::pair(cx, &bridge);
    phone.says(cx, &bridge, &hello());
    let _list = kept_sessions(cx, &bridge, &state.2, 2, 10, &["s-held-1"]);
    let gone = |heard: &[MacMsg]| heard.iter().any(|m| matches!(m, MacMsg::Error(e) if e.code == ErrorCode::UnknownSession));
    let heard = phone.says(cx, &bridge, &PhoneMsg::Subscribe(Subscribe { sid: "s-held-1".into(), have: None, tail: Some(30) }));
    assert!(gone(&heard), "{heard:?}");
    let heard = phone.says(cx, &bridge, &PhoneMsg::Older(Older { req: "o".into(), sid: "s-held-1".into(), before: 10, limit: 5 }));
    assert!(gone(&heard), "{heard:?}");
    let heard = phone.says(cx, &bridge, &PhoneMsg::Cmd(Cmd { cmd_id: "d".into(), issued_at: now(), op: Op::DiffFiles { sid: "s-held-1".into(), turn_id: None } }));
    assert!(!heard.iter().any(|m| matches!(m, MacMsg::DiffFiles(_))), "{heard:?}");
    assert!(bridge.read_with(cx, |b, _| !b.stored.sessions.contains_key("s-held-1")), "nothing of it is read");
    // The visible one still reads.
    let heard = phone.says(cx, &bridge, &PhoneMsg::Subscribe(Subscribe { sid: "s-held-0".into(), have: None, tail: Some(30) }));
    assert!(!gone(&heard), "{heard:?}");
    crate::test_support::restore_state(state);
}

/// When a live session's menus change (its model list arrives from the
/// agent, or its model or mode is changed on the Mac), the phones hear it:
/// the list (whose providers carry that model list, for a new session) and
/// the session's header (its settings line) are sent again.
#[cfg(feature = "probe")]
#[gpui::test]
fn a_live_sessions_menu_change_reaches_the_phone(cx: &mut TestAppContext) {
    use crate::session::RuntimeEvent;
    let state = crate::test_support::hermetic_state("remote-menus");
    let (bridge, _dir) = bridge(cx);
    let vc = cx.add_empty_window();
    let (view, _tx) = crate::test_support::open_lane_view(vc, "s-menus");
    let runtime = vc.update(|_, cx| view.read(cx).runtime().clone());
    vc.update(|_, cx| bridge.update(cx, |b, cx| b.sync_runtimes(std::slice::from_ref(&runtime), cx)));
    // Let the lane settle, then send everything: nothing is pending.
    vc.run_until_parked();
    vc.update(|_, cx| bridge.update(cx, |b, cx| b.flush_now(cx)));
    vc.run_until_parked();
    let pending = |vc: &mut gpui::VisualTestContext| vc.update(|_, cx| bridge.read_with(cx, |b, _| (b.list_dirty, b.dirty.contains("s-menus"))));
    assert_eq!(pending(vc), (false, false), "nothing pending after a flush");
    vc.update(|_, cx| runtime.update(cx, |_, cx| cx.emit(RuntimeEvent::MenusStale)));
    assert_eq!(pending(vc), (true, true), "the list and the session's header go to the phones again");
    crate::test_support::restore_state(state);
}
