//! The sim reaches only a relay on this machine, and its identity is its
//! state dir's: the same dir is the same Mac id, another dir another Mac.

use baaz_remote_sim::relay::local_addr;
use baaz_remote_sim::state::SimState;

#[test]
fn only_local_plain_relays() {
    assert_eq!(local_addr("ws://127.0.0.1:8787").as_deref(), Ok("127.0.0.1:8787"));
    assert_eq!(local_addr("ws://localhost:8787/").as_deref(), Ok("localhost:8787"));
    assert!(local_addr("wss://relay.example.com").is_err());
    assert!(local_addr("ws://relay.example.com:8787").is_err());
    assert!(local_addr("ws://127.0.0.1").is_err(), "the port is required");
}

#[test]
fn identity_belongs_to_the_state_dir() {
    let root = std::env::temp_dir().join(format!("baaz-sim-relay-{}", std::process::id()));
    let (a, b) = (root.join("a"), root.join("b"));
    let first = SimState::load_or_create(&a, "A").unwrap().identity().mac_id();
    assert_eq!(SimState::load_or_create(&a, "A").unwrap().identity().mac_id(), first);
    assert_ne!(SimState::load_or_create(&b, "B").unwrap().identity().mac_id(), first);
    std::fs::remove_dir_all(&root).ok();
}

/// A relay on 127.0.0.1 that is also the phone: it lets the sim in, then
/// pairs with it through the crate's phone side and speaks sealed frames.
mod fake {
    use std::net::{TcpListener, TcpStream};
    use std::time::Duration;

    use baaz_remote::pairing::{PairLink, PairMsg, PhonePairing, PhoneSide};
    use baaz_remote::relay::{bearer, token_hash};
    use baaz_remote::seal::{Dir, FrameKeys};
    use baaz_remote::wire::{DeviceInfo, HaveList, MacMsg, PhoneHello, PhoneMsg, PROTO};
    use serde_json::{json, Value};
    use tungstenite::{Message, WebSocket};

    pub type Ws = WebSocket<TcpStream>;

    pub fn listen() -> (TcpListener, String) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("ws://{}", listener.local_addr().unwrap());
        (listener, url)
    }

    pub fn next(ws: &mut Ws) -> Value {
        loop {
            match ws.read().expect("the sim stays connected") {
                Message::Text(t) if t.as_str() == "ping" => continue,
                Message::Text(t) => return serde_json::from_str(t.as_str()).unwrap(),
                _ => continue,
            }
        }
    }

    /// Accepts the sim and lets it in; returns the socket after its first allow-list.
    pub fn admit(listener: &TcpListener) -> (Ws, Value) {
        admit_with(listener, None)
    }

    /// As [`admit`], with a frame the relay hands over before its pong
    /// (one a phone sent while the Mac was away).
    pub fn admit_with(listener: &TcpListener, held: Option<String>) -> (Ws, Value) {
        let (stream, _) = listener.accept().unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let mut ws = tungstenite::accept(stream).unwrap();
        ws.send(Message::text(json!({ "t": "challenge", "c": "AQIDBAUGBwgJCgsMDQ4PEBESExQVFhcYGRobHB0eHyA" }).to_string())).unwrap();
        assert_eq!(next(&mut ws)["t"], "auth");
        ws.send(Message::text(r#"{"t":"authed"}"#)).unwrap();
        let allow = next(&mut ws);
        assert_eq!(allow["t"], "set_allow");
        assert_eq!(next(&mut ws)["t"], "ping");
        if let Some(frame) = held {
            ws.send(Message::text(frame)).unwrap();
        }
        ws.send(Message::text(r#"{"t":"pong"}"#)).unwrap();
        (ws, allow)
    }

    fn to_mac(ws: &mut Ws, slot: &str, msg: &PairMsg) {
        let m = serde_json::to_string(msg).unwrap();
        ws.send(Message::text(json!({ "t": "pair", "slot": slot, "m": m }).to_string())).unwrap();
    }

    /// The Mac's next pairing message on the slot, skipping control frames.
    fn from_mac(ws: &mut Ws) -> Option<PairMsg> {
        loop {
            let v = next(ws);
            match v["t"].as_str() {
                Some("pair") => return serde_json::from_str(v["m"].as_str().unwrap()).ok(),
                Some("close_slot") => return None,
                _ => continue,
            }
        }
    }

    /// Runs the phone's half of pairing from the link the sim printed.
    pub fn pair_with(ws: &mut Ws, link: &PairLink, phone_matches: bool) -> Result<(PhoneSide, Value), &'static str> {
        let now = link.e - 1000;
        let (mut phone, p1) = PhonePairing::start(link, "Test phone", now).unwrap();
        to_mac(ws, &link.s, &p1);
        let p2 = from_mac(ws).ok_or("closed before p2")?;
        let p3 = phone.receive(p2).unwrap().unwrap();
        to_mac(ws, &link.s, &p3);
        let p4 = phone.confirm(phone_matches).map_err(|_| "phone said no")?.unwrap();
        to_mac(ws, &link.s, &p4);
        let p5 = from_mac(ws).ok_or("the Mac said no")?;
        phone.receive(p5).unwrap();
        let side = phone.finished().unwrap().clone();
        let allow = next(ws);
        assert_eq!(allow["t"], "set_allow");
        assert_eq!(next(ws)["t"], "close_slot");
        Ok((side, allow))
    }

    /// A sender epoch for now (unix ms ‖ 16 bits).
    pub fn epoch_now() -> u64 {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64;
        (now << 16) | 7
    }

    pub fn hello_frame(side: &PhoneSide, epoch: u64, ctr: u64) -> String {
        let keys = FrameKeys::derive(&side.k_pair, &side.pair_id);
        let msg = PhoneMsg::Hello(PhoneHello {
            proto: PROTO.into(),
            min: 1,
            max: 1,
            device: DeviceInfo { name: "Test phone".into() },
            have: HaveList::default(),
        });
        keys.seal(Dir::P2m, epoch, ctr, &serde_json::to_vec(&msg).unwrap())
    }

    pub fn hello(ws: &mut Ws, side: &PhoneSide, epoch: u64, ctr: u64) -> Vec<MacMsg> {
        ws.send(Message::text(hello_frame(side, epoch, ctr))).unwrap();
        replies(ws, side)
    }

    /// The sim's next two answers, opened with the phone's keys.
    pub fn replies(ws: &mut Ws, side: &PhoneSide) -> Vec<MacMsg> {
        let keys = FrameKeys::derive(&side.k_pair, &side.pair_id);
        let mut out = Vec::new();
        loop {
            let v = next(ws);
            if v["t"] == "pong" {
                return out;
            }
            let frame = v.to_string();
            let (_, plain) = keys.open(Dir::M2p, &frame).expect("sealed for this phone");
            out.push(serde_json::from_slice(&plain).unwrap());
            if out.len() == 2 {
                return out;
            }
        }
    }

    pub fn token_of(side: &PhoneSide) -> String {
        token_hash(&bearer(&side.relay_token))
    }
}

fn sim(url: &str, dir: &std::path::Path, answer: &str) -> std::process::Child {
    std::process::Command::new(env!("CARGO_BIN_EXE_baaz-remote-sim"))
        .args(["--state", dir.to_str().unwrap(), "--name", "Test Mac", "--relay", url, "--pair", "https://phone.test", "--pair-answer", answer])
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap()
}

fn first_link(child: &mut std::process::Child) -> (baaz_remote::pairing::PairLink, std::io::Lines<std::io::BufReader<std::process::ChildStdout>>) {
    use std::io::BufRead;
    let mut lines = std::io::BufReader::new(child.stdout.take().unwrap()).lines();
    loop {
        let line = lines.next().unwrap().unwrap();
        if let Some(url) = line.strip_prefix("pair ") {
            assert!(url.starts_with("https://phone.test/pair#v1."));
            return (baaz_remote::pairing::PairLink::from_url(url).unwrap(), lines);
        }
    }
}

#[test]
fn sim_pairs_over_the_relay_then_answers_sealed_frames() {
    let dir = std::env::temp_dir().join(format!("baaz-sim-pair-{}", std::process::id()));
    let (listener, url) = fake::listen();
    let mut child = sim(&url, &dir, "match");
    let (mut ws, _) = fake::admit(&listener);
    // The slot opens before the link is printed.
    assert_eq!(fake::next(&mut ws)["t"], "open_slot");
    let (link, mut lines) = first_link(&mut child);
    let (side, allow) = fake::pair_with(&mut ws, &link, true).expect("pairing completes");
    assert_eq!(side.mac_name, "Test Mac");
    let entries = allow["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["pair_id"], side.pair_id.as_str());
    assert_eq!(entries[0]["token_hash"], fake::token_of(&side).as_str());
    let said: Vec<String> = lines.by_ref().take(2).map(Result::unwrap).collect();
    assert!(said[0].starts_with("sas ") && said[0].split(' ').count() == 5, "{said:?}");
    assert_eq!(said[1], format!("paired {}", side.pair_id));

    let epoch = fake::epoch_now();
    let replies = fake::hello(&mut ws, &side, epoch, 1);
    assert!(matches!(replies[0], baaz_remote::wire::MacMsg::Hello(_)), "{:?}", replies[0]);
    assert!(matches!(replies[1], baaz_remote::wire::MacMsg::ListSnapshot(_)));
    // The same frame again is a replay: dropped, so nothing answers it.
    ws.get_ref().set_read_timeout(Some(std::time::Duration::from_millis(800))).unwrap();
    let again = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| fake::hello(&mut ws, &side, epoch, 1)));
    assert!(again.is_err(), "a replayed hello was answered");
    child.kill().ok();
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn sim_mismatch_keeps_nothing() {
    let dir = std::env::temp_dir().join(format!("baaz-sim-mismatch-{}", std::process::id()));
    let (listener, url) = fake::listen();
    let mut child = sim(&url, &dir, "mismatch");
    let (mut ws, _) = fake::admit(&listener);
    assert_eq!(fake::next(&mut ws)["t"], "open_slot");
    let (link, mut lines) = first_link(&mut child);
    assert_eq!(fake::pair_with(&mut ws, &link, true).err(), Some("the Mac said no"));
    let said: Vec<String> = lines.by_ref().take(2).map(Result::unwrap).collect();
    assert_eq!(said[1], "pair_failed mismatch");
    child.kill().ok();
    let kept = SimState::load_or_create(&dir, "Test Mac").unwrap();
    assert!(kept.pairs.is_empty());
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn sim_answers_frames_held_while_it_was_away() {
    let dir = std::env::temp_dir().join(format!("baaz-sim-held-{}", std::process::id()));
    let (listener, url) = fake::listen();
    let mut child = sim(&url, &dir, "match");
    let (mut ws, _) = fake::admit(&listener);
    assert_eq!(fake::next(&mut ws)["t"], "open_slot");
    let (link, _lines) = first_link(&mut child);
    let (side, _) = fake::pair_with(&mut ws, &link, true).expect("pairing completes");
    child.kill().ok();
    child.wait().ok();
    drop(ws);

    // The phone said hello while the Mac slept; the relay hands it over first thing.
    let mut back = std::process::Command::new(env!("CARGO_BIN_EXE_baaz-remote-sim"))
        .args(["--state", dir.to_str().unwrap(), "--relay", &url])
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let held = fake::hello_frame(&side, fake::epoch_now(), 1);
    let (mut ws, allow) = fake::admit_with(&listener, Some(held));
    assert_eq!(allow["entries"][0]["pair_id"], side.pair_id.as_str());
    let replies = fake::replies(&mut ws, &side);
    assert!(matches!(replies[0], baaz_remote::wire::MacMsg::Hello(_)));
    back.kill().ok();
    back.wait().ok();
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn sim_answers_a_notification_action_on_its_http_request() {
    use baaz_remote::seal::{Dir, FrameKeys};
    use tungstenite::Message;
    let dir = std::env::temp_dir().join(format!("baaz-sim-cmd-http-{}", std::process::id()));
    let (listener, url) = fake::listen();
    let mut child = sim(&url, &dir, "match");
    let (mut ws, _) = fake::admit(&listener);
    assert_eq!(fake::next(&mut ws)["t"], "open_slot");
    let (link, _lines) = first_link(&mut child);
    let (side, _) = fake::pair_with(&mut ws, &link, true).expect("pairing completes");
    let keys = FrameKeys::derive(&side.k_pair, &side.pair_id);
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64;
    let cmd = serde_json::json!({ "t": "cmd", "cmd_id": "c-1", "issued_at": now, "op": "stop", "sid": "sim-edit" });
    let frame = keys.seal(Dir::P2m, fake::epoch_now(), 1, cmd.to_string().as_bytes());
    let ask = serde_json::json!({ "t": "cmd_http", "req": "r-1", "pair_id": side.pair_id, "frame": frame });
    ws.send(Message::text(ask.to_string())).unwrap();
    let reply = loop {
        let v = fake::next(&mut ws);
        if v["t"] == "cmd_http_reply" {
            break v;
        }
    };
    assert_eq!(reply["req"], "r-1");
    let (_, plain) = keys.open(Dir::M2p, reply["frame"].as_str().unwrap()).expect("sealed for this phone");
    let ack: serde_json::Value = serde_json::from_slice(&plain).unwrap();
    assert_eq!(ack["t"], "ack");
    assert_eq!(ack["cmd_id"], "c-1");
    child.kill().ok();
    child.wait().ok();
    std::fs::remove_dir_all(&dir).ok();
}

/// base64url without padding, for rewriting frames by hand.
mod b64 {
    const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

    pub fn encode(bytes: &[u8]) -> String {
        let mut out = String::new();
        for chunk in bytes.chunks(3) {
            let n = chunk.iter().enumerate().fold(0u32, |n, (i, b)| n | (u32::from(*b) << (16 - 8 * i)));
            for i in 0..=chunk.len() {
                out.push(ABC[((n >> (18 - 6 * i)) & 63) as usize] as char);
            }
        }
        out
    }

    pub fn decode(text: &str) -> Vec<u8> {
        let vals: Vec<u32> = text.bytes().map(|c| ABC.iter().position(|a| *a == c).unwrap() as u32).collect();
        let mut out = Vec::new();
        for chunk in vals.chunks(4) {
            let n = chunk.iter().enumerate().fold(0u32, |n, (i, v)| n | (v << (18 - 6 * i)));
            for i in 0..chunk.len() - 1 {
                out.push((n >> (16 - 8 * i)) as u8);
            }
        }
        out
    }
}

/// Pairs one more phone with the sim Mac in `dir` and leaves that sim running.
fn pair_another(dir: &std::path::Path) -> (std::process::Child, fake::Ws, baaz_remote::pairing::PhoneSide) {
    let (listener, url) = fake::listen();
    let mut child = sim(&url, dir, "match");
    let (mut ws, _) = fake::admit(&listener);
    assert_eq!(fake::next(&mut ws)["t"], "open_slot");
    let (link, _lines) = first_link(&mut child);
    let (side, _) = fake::pair_with(&mut ws, &link, true).expect("pairing completes");
    (child, ws, side)
}

/// The answers (sealed frames opened with `side`'s keys, and cmd_http
/// replies) the sim sends within `quiet` of the last one, by kind.
fn answers(ws: &mut fake::Ws, side: &baaz_remote::pairing::PhoneSide, quiet: std::time::Duration) -> Vec<String> {
    use baaz_remote::seal::{Dir, FrameKeys};
    use tungstenite::Message;
    let keys = FrameKeys::derive(&side.k_pair, &side.pair_id);
    ws.get_mut().set_read_timeout(Some(quiet)).unwrap();
    let mut out = Vec::new();
    while let Ok(msg) = ws.read() {
        let Message::Text(t) = msg else { continue };
        let v: serde_json::Value = serde_json::from_str(t.as_str()).unwrap_or_default();
        if v["t"] == "cmd_http_reply" {
            out.push("cmd_http_reply".into());
        } else if v.get("s").is_some() {
            let kind = keys.open(Dir::M2p, t.as_str()).ok().and_then(|(_, plain)| {
                serde_json::from_slice::<serde_json::Value>(&plain).ok().and_then(|m| m["t"].as_str().map(str::to_owned))
            });
            out.push(kind.unwrap_or_else(|| "sealed for another phone".into()));
        }
    }
    out
}

#[test]
fn tampered_frames_dropped() {
    use tungstenite::Message;
    let dir = std::env::temp_dir().join(format!("baaz-sim-tamper-{}", std::process::id()));
    // Two phones: A paired first, then B on the same Mac.
    let (mut first, _, a) = pair_another(&dir);
    first.kill().ok();
    first.wait().ok();
    let (mut child, mut ws, b) = pair_another(&dir);
    let epoch = fake::epoch_now();
    let mut ctr = 0;
    let mut next = || {
        ctr += 1;
        ctr
    };

    // Any bit flipped in the header, the nonce or the ciphertext: dropped.
    let mut sent = 0;
    let parts = |frame: &str| -> Vec<Vec<u8>> {
        let v: serde_json::Value = serde_json::from_str(frame).unwrap();
        v["s"].as_str().unwrap().split('.').map(b64::decode).collect()
    };
    let join = |p: &[Vec<u8>]| serde_json::json!({ "s": p.iter().map(|x| b64::encode(x)).collect::<Vec<_>>().join(".") }).to_string();
    for part in 0..3 {
        let len = parts(&fake::hello_frame(&a, epoch, 1))[part].len();
        for byte in 0..len {
            // Every bit of the header and nonce; one bit a byte of the ciphertext.
            let bits: Vec<u8> = if part < 2 { (0..8).collect() } else { vec![(byte % 8) as u8] };
            for bit in bits {
                let mut p = parts(&fake::hello_frame(&a, epoch, next()));
                p[part][byte] ^= 1 << bit;
                ws.send(Message::text(join(&p))).unwrap();
                sent += 1;
            }
        }
    }
    assert!(sent > 500, "{sent} tampered frames");
    // A frame naming another phone (B) while sealed with A's key: dropped.
    let mut p = parts(&fake::hello_frame(&a, epoch, next()));
    let header = String::from_utf8(p[0].clone()).unwrap().replace(&a.pair_id, &b.pair_id);
    p[0] = header.into_bytes();
    ws.send(Message::text(join(&p))).unwrap();
    // A relay handing B's frame over as if from A: dropped, no answer for either.
    let b_frame = fake::hello_frame(&b, fake::epoch_now(), 1);
    let ask = serde_json::json!({ "t": "cmd_http", "req": "r-x", "pair_id": a.pair_id, "frame": b_frame });
    ws.send(Message::text(ask.to_string())).unwrap();
    // Then one good frame: its hello and list are the only answers.
    ws.send(Message::text(fake::hello_frame(&a, epoch, next()))).unwrap();
    let got = answers(&mut ws, &a, std::time::Duration::from_millis(1500));
    assert_eq!(got.iter().filter(|k| *k == "hello").count(), 1, "only the good frame is answered: {got:?}");
    assert!(!got.iter().any(|k| k == "cmd_http_reply" || k == "sealed for another phone"), "{got:?}");
    child.kill().ok();
    child.wait().ok();
    std::fs::remove_dir_all(&dir).ok();
}

/// The demo Mac pairs any phone, answers every command with canned
/// replies, offers the next pairing, and never starts a provider: every
/// CLI it could reach on PATH is a stub that would leave a mark.
#[test]
fn demo_mode_never_runs_a_turn() {
    use baaz_remote::seal::{Dir, FrameKeys};
    use std::io::BufRead;
    use std::os::unix::fs::PermissionsExt;
    use tungstenite::Message;
    let root = std::env::temp_dir().join(format!("baaz-sim-demo-{}", std::process::id()));
    let (dir, bin, mark) = (root.join("state"), root.join("bin"), root.join("ran"));
    std::fs::create_dir_all(&bin).unwrap();
    for cli in ["claude", "codex", "muse", "agy", "gemini", "node", "npx", "sh", "bash", "zsh"] {
        let path = bin.join(cli);
        std::fs::write(&path, format!("#!/bin/sh\necho {cli} >> '{}'\n", mark.display())).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let (listener, url) = fake::listen();
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_baaz-remote-sim"))
        .args(["--demo", "--state", dir.to_str().unwrap(), "--relay", &url, "--pair", "https://phone.test"])
        .env("PATH", &bin)
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let (mut ws, _) = fake::admit(&listener);
    assert_eq!(fake::next(&mut ws)["t"], "open_slot");
    let (link, mut lines) = first_link(&mut child);
    let (side, _) = fake::pair_with(&mut ws, &link, true).expect("the demo Mac takes the emoji as matching");
    assert_eq!(side.mac_name, "Demo Mac");
    // The next phone may pair at once.
    assert_eq!(fake::next(&mut ws)["t"], "open_slot");
    assert!(lines.by_ref().map_while(Result::ok).any(|l| l.starts_with("pair https://phone.test/pair#v1.")), "a second link");

    let keys = FrameKeys::derive(&side.k_pair, &side.pair_id);
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64;
    let epoch = fake::epoch_now();
    let commands = [
        serde_json::json!({ "t": "cmd", "cmd_id": "c-1", "issued_at": now, "op": "send", "sid": "sim-edit", "text": "run the tests" }),
        serde_json::json!({ "t": "cmd", "cmd_id": "c-2", "issued_at": now, "op": "new_session", "project_id": "p-demo", "provider": "codex", "prompt": "list the files" }),
        serde_json::json!({ "t": "cmd", "cmd_id": "c-3", "issued_at": now, "op": "stop", "sid": "sim-todo" }),
    ];
    let mut acks = Vec::new();
    for (ctr, cmd) in commands.iter().enumerate() {
        ws.send(Message::text(keys.seal(Dir::P2m, epoch, ctr as u64 + 1, cmd.to_string().as_bytes()))).unwrap();
    }
    ws.get_mut().set_read_timeout(Some(std::time::Duration::from_secs(3))).unwrap();
    while let Ok(msg) = ws.read() {
        let Message::Text(t) = msg else { continue };
        let Ok((_, plain)) = keys.open(Dir::M2p, t.as_str()) else { continue };
        let v: serde_json::Value = serde_json::from_slice(&plain).unwrap();
        if v["t"] == "ack" {
            acks.push((v["cmd_id"].as_str().unwrap().to_owned(), v["ok"].as_bool().unwrap()));
        }
        if acks.len() == commands.len() {
            break;
        }
    }
    child.kill().ok();
    child.wait().ok();
    assert_eq!(acks, [("c-1".into(), true), ("c-2".into(), true), ("c-3".into(), true)]);
    assert!(!mark.exists(), "a CLI ran: {:?}", std::fs::read_to_string(&mark));
    std::fs::remove_dir_all(&root).ok();
}
