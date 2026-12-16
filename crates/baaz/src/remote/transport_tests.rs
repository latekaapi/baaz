//! The transport against a loopback relay on this machine: a plain
//! WebSocket server that sends a challenge, checks the answer names this
//! Mac, says `authed`, and then passes frames both ways.

use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use baaz_remote::pairing::Identity;
use baaz_remote::relay::{RelayMsg, ENROLL_HEADER};
use crossbeam_channel::{Receiver, Sender};
use tungstenite::handshake::server::{Request, Response};
use tungstenite::Message;

use super::{target, Event, RelayConfig, Transport};

const SEED: [u8; 32] = [7; 32];
const WAIT: Duration = Duration::from_secs(5);

/// One accepted Mac socket at a time; `drop_after` ends each after that many frames from the Mac.
struct Loopback {
    url: String,
    /// What the Mac sent after authenticating.
    from_mac: Receiver<String>,
    /// Frames to send the Mac.
    to_mac: Sender<String>,
    /// The enrollment header of each connection, in order.
    enrolls: Arc<Mutex<Vec<Option<String>>>>,
}

fn loopback(drop_after: Option<usize>) -> Loopback {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("ws://127.0.0.1:{}", listener.local_addr().unwrap().port());
    let (from_tx, from_mac) = crossbeam_channel::unbounded();
    let (to_mac, to_rx) = crossbeam_channel::unbounded::<String>();
    let enrolls = Arc::new(Mutex::new(Vec::new()));
    let seen = enrolls.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { return };
            let seen = seen.clone();
            #[allow(clippy::result_large_err)] // tungstenite's callback signature
            let header = move |req: &Request, resp: Response| {
                seen.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(req.headers().get(ENROLL_HEADER).map(|v| v.to_str().unwrap().to_owned()));
                Ok(resp)
            };
            let Ok(mut ws) = tungstenite::accept_hdr(stream, header) else { continue };
            ws.send(Message::text(r#"{"t":"challenge","c":"AAECAw"}"#)).unwrap();
            let auth = ws.read().unwrap().into_text().unwrap();
            let auth: serde_json::Value = serde_json::from_str(auth.as_str()).unwrap();
            assert_eq!(auth["t"], "auth");
            ws.send(Message::text(r#"{"t":"authed"}"#)).unwrap();
            ws.get_ref().set_read_timeout(Some(Duration::from_millis(20))).unwrap();
            let mut count = 0;
            loop {
                while let Ok(frame) = to_rx.try_recv() {
                    ws.send(Message::text(frame)).unwrap();
                }
                match ws.read() {
                    Ok(Message::Text(t)) => {
                        let _ = from_tx.send(t.to_string());
                        count += 1;
                        if drop_after == Some(count) {
                            let _ = ws.close(None);
                            let _ = ws.flush();
                            break;
                        }
                    }
                    Ok(_) => {}
                    Err(tungstenite::Error::Io(e)) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                    Err(_) => break,
                }
            }
        }
    });
    Loopback { url, from_mac, to_mac, enrolls }
}

fn config(url: &str) -> RelayConfig {
    let mut config = RelayConfig::new(url.to_owned(), SEED, Some("enroll-secret-value".into()));
    config.backoff = (Duration::from_millis(50), Duration::from_millis(200));
    config
}

#[test]
fn transport_authenticates_and_passes_frames_both_ways() {
    let relay = loopback(None);
    let transport = Transport::start(config(&relay.url)).unwrap();
    assert_eq!(transport.next(WAIT), Some(Event::Online));
    transport.send(r#"{"t":"ping"}"#.into());
    assert_eq!(relay.from_mac.recv_timeout(WAIT).unwrap(), r#"{"t":"ping"}"#);
    relay.to_mac.send(r#"{"t":"pong"}"#.into()).unwrap();
    assert_eq!(transport.next(WAIT), Some(Event::Frame(RelayMsg::Pong)));
    assert_eq!(relay.enrolls.lock().unwrap_or_else(std::sync::PoisonError::into_inner).as_slice(), [Some("enroll-secret-value".to_owned())]);
}

#[test]
fn transport_reconnects_after_the_relay_drops_it() {
    let relay = loopback(Some(1));
    let transport = Transport::start(config(&relay.url)).unwrap();
    assert_eq!(transport.next(WAIT), Some(Event::Online));
    transport.send("{}".into());
    let Some(Event::Offline { retry_in, .. }) = transport.next(WAIT) else { panic!("expected offline") };
    assert!(retry_in <= Duration::from_millis(60), "first retry follows the shortest backoff: {retry_in:?}");
    assert_eq!(transport.next(WAIT), Some(Event::Online));
}

#[test]
fn transport_backs_off_when_nothing_answers_and_wakes_on_reconnect() {
    // A port nothing listens on.
    let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let mut config = config(&format!("ws://127.0.0.1:{port}"));
    config.backoff = (Duration::from_millis(100), Duration::from_secs(30));
    let transport = Transport::start(config).unwrap();
    let mut waits = Vec::new();
    for _ in 0..3 {
        let Some(Event::Offline { retry_in, .. }) = transport.next(WAIT) else { panic!("expected offline") };
        waits.push(retry_in);
    }
    assert!(waits[2] > waits[0], "the backoff grows: {waits:?}");
    // A wake tries at once rather than after the (now longer) wait.
    let Some(Event::Offline { retry_in, .. }) = transport.next(WAIT) else { panic!("expected offline") };
    assert!(retry_in >= Duration::from_millis(500));
    let asked = std::time::Instant::now();
    transport.reconnect();
    assert!(matches!(transport.next(WAIT), Some(Event::Offline { .. })));
    assert!(asked.elapsed() < retry_in / 2, "the reconnect did not wait out the backoff");
}

#[test]
fn plain_ws_only_to_this_mac() {
    assert!(target("ws://relay.example.com/").is_err());
    assert!(target("http://127.0.0.1:8787").is_err());
    assert_eq!(target("ws://127.0.0.1:8787").unwrap().1, "127.0.0.1:8787");
    assert_eq!(target("ws://[::1]:8787").unwrap().1, "[::1]:8787");
    assert_eq!(target("wss://relay.example.com").unwrap(), ("relay.example.com".into(), "relay.example.com:443".into(), true));
    assert!(Transport::start(RelayConfig::new("ws://10.0.0.2:80".into(), SEED, None)).is_err());
}

#[test]
fn no_key_logged() {
    // Every line the transport logs over a connect, frames, a drop and a refusal.
    let lines = Arc::new(Mutex::new(Vec::<String>::new()));
    let sink = lines.clone();
    let log: super::LogSink = Arc::new(move |line| sink.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(line.to_owned()));
    let relay = loopback(Some(2));
    let transport = Transport::start_logging(config(&relay.url), log.clone()).unwrap();
    assert_eq!(transport.next(WAIT), Some(Event::Online));
    let secret_frame = r#"{"t":"set_allow","entries":[{"pair_id":"p","token_hash":"TOKENHASH"}],"sig":"SIGNATURE"}"#;
    transport.send(secret_frame.into());
    transport.send(secret_frame.into());
    assert!(matches!(transport.next(WAIT), Some(Event::Offline { .. })));
    assert_eq!(transport.next(WAIT), Some(Event::Online));
    drop(transport);
    // And a relay that refuses the upgrade.
    let refused = Transport::start_logging(config("ws://127.0.0.1:1"), log).unwrap();
    assert!(matches!(refused.next(WAIT), Some(Event::Offline { .. })));

    let identity = Identity::from_seed(SEED);
    let hex: String = SEED.iter().map(|b| format!("{b:02x}")).collect();
    use base64::Engine as _;
    let forbidden = [
        hex,
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(SEED),
        base64::engine::general_purpose::STANDARD.encode(SEED),
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(identity.public()),
        "enroll-secret-value".into(),
        "TOKENHASH".into(),
        "SIGNATURE".into(),
        "AAECAw".into(),
    ];
    let lines = lines.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    assert!(lines.len() >= 3, "the lifecycle was logged: {lines:?}");
    for line in lines.iter() {
        for secret in &forbidden {
            assert!(!line.contains(secret.as_str()), "{line:?} carries {secret:?}");
        }
    }
}
