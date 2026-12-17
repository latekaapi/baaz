//! The sim on a real relay: a blocking WebSocket (tungstenite, no TLS, so
//! only `ws://` to this machine) that authenticates as this Mac, puts its
//! phones on the allow-list and keeps the socket alive. Used by
//! `remote/scripts/two-macs.sh` and the phone's end-to-end tests against
//! `wrangler dev`.

use std::io::ErrorKind;
use std::net::TcpStream;
use std::path::Path;
use std::time::Duration;

use std::collections::HashMap;
use std::time::Instant;

use baaz_remote::pairing::{Abort, MacPairing, PairMsg};
use baaz_remote::relay::{
    allow_frame, auth_frame, bearer, close_slot_frame, cmd_http_reply_frame, open_slot_frame, pair_frame, parse, ping_frame, token_hash, AllowEntry, RelayMsg,
    ENROLL_HEADER,
};
use baaz_remote::replay::ReplayWindow;
use baaz_remote::sas;
use baaz_remote::stream::fresh_epoch;
use baaz_remote::seal::{peek_pair, Dir, FrameKeys};
use baaz_remote::wire::{MacMsg, PhoneMsg};
use tungstenite::client::IntoClientRequest;
use tungstenite::http::HeaderValue;
use tungstenite::{Message, WebSocket};

use crate::state::{hex, SimPair, SimState};
use crate::{ConnId, SimMac};

/// One line on stdout for whoever drives the sim. A reader that went away
/// is no fault: the line is dropped rather than ending the sim.
macro_rules! say {
    ($($arg:tt)*) => {{
        use std::io::Write as _;
        let _ = writeln!(std::io::stdout(), $($arg)*);
    }};
}

/// The pairing id the sim allows for `--probe` (a stand-in phone, not a pairing).
pub const PROBE_PAIR: &str = "probe";
const KEEPALIVE: Duration = Duration::from_secs(30);
/// How often the serve loop wakes when nothing arrives.
const TICK: Duration = Duration::from_millis(250);


/// Where and how to reach the relay.
#[derive(Clone, Debug, Default)]
pub struct RelayOptions {
    /// `ws://127.0.0.1:<port>` or `ws://localhost:<port>`.
    pub url: String,
    /// The enrollment secret, for this Mac's first claim.
    pub enroll: Option<String>,
    /// A token a stand-in phone may connect with, as pairing [`PROBE_PAIR`].
    pub probe_token: Option<String>,
}

/// `host:port` of a local `ws://` relay URL, or why it is refused.
pub fn local_addr(url: &str) -> Result<String, String> {
    let rest = url.strip_prefix("ws://").ok_or("the sim speaks only ws:// to this machine")?;
    let authority = rest.split('/').next().unwrap_or_default();
    let host = authority.rsplit_once(':').map_or(authority, |(h, _)| h);
    if !matches!(host, "127.0.0.1" | "localhost" | "[::1]") {
        return Err(format!("{host} is not this machine"));
    }
    if !authority.contains(':') {
        return Err("give the relay's port".into());
    }
    Ok(authority.to_owned())
}

type Socket = WebSocket<TcpStream>;

/// With `BAAZ_SIM_TAP=<file>`, every frame the sim sends or receives is
/// appended to that file, one per line: the security tests read every
/// byte the relay handled from it.
fn tap(text: &str) {
    use std::io::Write;
    static FILE: std::sync::OnceLock<Option<std::sync::Mutex<std::fs::File>>> = std::sync::OnceLock::new();
    let file = FILE.get_or_init(|| {
        let path = std::env::var_os("BAAZ_SIM_TAP")?;
        std::fs::OpenOptions::new().create(true).append(true).open(path).ok().map(std::sync::Mutex::new)
    });
    if let Some(Ok(mut f)) = file.as_ref().map(|m| m.lock()) {
        let _ = writeln!(f, "{text}");
    }
}

/// The next frame, or `None` when nothing arrived within [`TICK`].
fn read_once(socket: &mut Socket) -> Result<Option<RelayMsg>, String> {
    loop {
        match socket.read() {
            Ok(Message::Text(text)) => {
                tap(text.as_str());
                return Ok(Some(parse(text.as_str())));
            }
            Ok(Message::Close(frame)) => {
                return Err(match frame {
                    Some(f) => format!("relay closed the socket: {} {}", u16::from(f.code), f.reason),
                    None => "relay closed the socket".into(),
                })
            }
            Ok(_) => continue,
            Err(tungstenite::Error::Io(e)) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => return Ok(None),
            Err(e) => return Err(format!("relay socket: {e}")),
        }
    }
}

/// The next frame, waiting up to 10 s.
fn read(socket: &mut Socket) -> Result<RelayMsg, String> {
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(10) {
        if let Some(msg) = read_once(socket)? {
            return Ok(msg);
        }
    }
    Err("the relay did not answer within 10 s".into())
}

fn send(socket: &mut Socket, text: String) -> Result<(), String> {
    tap(&text);
    socket.send(Message::text(text)).map_err(|e| format!("relay socket: {e}"))
}

/// An authenticated socket, with what the relay sent before the allow-list
/// was applied (phone frames held while this Mac was away).
pub struct Connected {
    pub socket: Socket,
    pub backlog: Vec<RelayMsg>,
}

/// Connects, authenticates and uploads the allow-list.
pub fn connect(state: &mut SimState, dir: &Path, opts: &RelayOptions) -> Result<Connected, String> {
    let identity = state.identity();
    let mac_id = identity.mac_id();
    let addr = local_addr(&opts.url)?;
    let stream = TcpStream::connect(&addr).map_err(|e| format!("cannot reach the relay at {addr}: {e}"))?;
    stream.set_read_timeout(Some(TICK)).map_err(|e| e.to_string())?;
    let url = format!("{}/v1/m/{mac_id}/mac", opts.url.trim_end_matches('/'));
    let mut request = url.as_str().into_client_request().map_err(|e| format!("relay url: {e}"))?;
    if let Some(enroll) = &opts.enroll {
        let value = HeaderValue::from_str(enroll).map_err(|_| "the enrollment secret is not a header value".to_string())?;
        request.headers_mut().insert(ENROLL_HEADER, value);
    }
    let (mut socket, _) = tungstenite::client(request, stream).map_err(|e| format!("relay handshake: {e}"))?;
    let RelayMsg::Challenge { c } = read(&mut socket)? else {
        return Err("relay did not send a challenge".into());
    };
    let auth = auth_frame(&identity, &c).ok_or("relay sent a malformed challenge")?;
    send(&mut socket, auth)?;
    if read(&mut socket)? != RelayMsg::Authed {
        return Err("relay did not accept this Mac".into());
    }
    upload_allow(&mut socket, state, dir, opts)?;
    send(&mut socket, ping_frame())?;
    let mut backlog = Vec::new();
    loop {
        match read(&mut socket)? {
            RelayMsg::Pong => return Ok(Connected { socket, backlog }),
            RelayMsg::RelayError { code } => return Err(format!("relay refused the allow-list: {code}")),
            other => backlog.push(other),
        }
    }
}

/// Puts every paired phone (and the stand-in phone) on the relay's allow-list.
fn upload_allow(socket: &mut Socket, state: &mut SimState, dir: &Path, opts: &RelayOptions) -> Result<(), String> {
    let mut entries: Vec<AllowEntry> = opts
        .probe_token
        .iter()
        .map(|token| AllowEntry { pair_id: PROBE_PAIR.into(), token_hash: token_hash(token) })
        .collect();
    entries.extend(state.pairs.iter().map(|p| AllowEntry { pair_id: p.pair_id.clone(), token_hash: p.token_hash.clone() }));
    state.allow_version += 1;
    state.save(dir).map_err(|e| format!("cannot save state: {e}"))?;
    send(socket, allow_frame(&state.identity(), state.allow_version, &entries))
}

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// What the Mac's owner answers when the sim shows the four emoji.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PairAnswer {
    /// They match.
    Match,
    /// They don't match.
    Mismatch,
}

/// A pairing the sim offers: the link's origin and the owner's answer.
#[derive(Clone, Debug)]
pub struct PairOffer {
    /// The phone app's origin the link points at.
    pub origin: String,
    pub answer: PairAnswer,
    /// Offer another pairing after each one ends (the demo Mac: any phone may pair).
    pub again: bool,
}

struct Offer {
    machine: MacPairing,
    slot: String,
    answered: bool,
}

/// One paired phone as the sim serves it.
struct Phone {
    keys: FrameKeys,
    conn: ConnId,
    window: ReplayWindow,
    ctr: u64,
}

/// The sim Mac on the relay: its phones, its pairing offer, its sessions.
pub struct Served<'a> {
    pub state: &'a mut SimState,
    pub dir: &'a Path,
    pub opts: &'a RelayOptions,
    pub mac: &'a mut SimMac,
    /// Offer one pairing as soon as the Mac is online.
    pub offer: Option<PairOffer>,
}

/// Serves until the relay closes the socket: pairing on the open slot,
/// then sealed frames from paired phones, answered by the sim Mac. Prints
/// `pair <link>`, `sas <the four emoji>`, `paired <pair_id>` and
/// `pair_failed <why>` as they happen, and `hello <pair_id> build <hash>`
/// for each phone's hello.
pub fn serve(connected: Connected, served: Served<'_>) -> Result<(), String> {
    let Connected { mut socket, backlog } = connected;
    let socket = &mut socket;
    let mut backlog = backlog.into_iter();
    let Served { state, dir, opts, mac, offer } = served;
    // The sender epoch (spec §2.4): unix ms ‖ 16 random bits.
    let epoch = (now() << 16) | (fresh_epoch() & 0xffff);
    let mut phones: HashMap<String, Phone> = HashMap::new();
    let mut next_conn: ConnId = 1;
    let mut pending: Option<Offer> = None;
    let answer = offer.as_ref().map(|o| o.answer);
    let mut offered = false;
    let mut last_ping = Instant::now();
    loop {
        // The first offer, and with `again` a fresh one after each pairing ends.
        if let Some(offer) = offer.as_ref().filter(|o| pending.is_none() && (!offered || o.again)) {
            let (machine, link) = MacPairing::open(&state.identity(), &opts.url, now());
            let machine = machine.with_name(&state.name);
            send(socket, open_slot_frame(&link.s, &link.t, link.e))?;
            say!("pair {}", link.to_url(&offer.origin));
            pending = Some(Offer { machine, slot: link.s.clone(), answered: false });
            offered = true;
        }
        if last_ping.elapsed() >= KEEPALIVE {
            socket.send(Message::text("ping")).map_err(|e| format!("keepalive: {e}"))?;
            last_ping = Instant::now();
        }
        let next = match backlog.next() {
            Some(msg) => Some(msg),
            None => read_once(socket)?,
        };
        let Some(msg) = next else { continue };
        match msg {
            RelayMsg::Pair { slot, m } => {
                let Some(offer) = pending.as_mut().filter(|o| o.slot == slot) else { continue };
                let reply = match serde_json::from_str::<PairMsg>(&m) {
                    Ok(msg) => offer.machine.receive(msg, now()),
                    Err(_) => Err(Abort::OutOfOrder),
                };
                let mut out = match reply {
                    Ok(reply) => reply.into_iter().collect::<Vec<_>>(),
                    Err(why) => {
                        fail_pairing(socket, &mut pending, why)?;
                        continue;
                    }
                };
                if let (Some(sas), false) = (offer.machine.sas(), offer.answered) {
                    say!("sas {}", sas::emoji(sas).join(" "));
                    offer.answered = true;
                    match offer.machine.confirm(answer == Some(PairAnswer::Match)) {
                        Ok(reply) => out.extend(reply),
                        Err(why) => {
                            fail_pairing(socket, &mut pending, why)?;
                            continue;
                        }
                    }
                }
                for reply in out {
                    let text = serde_json::to_string(&reply).map_err(|e| e.to_string())?;
                    send(socket, pair_frame(&slot, &text))?;
                }
                if let Some(side) = pending.as_ref().and_then(|o| o.machine.finished()).cloned() {
                    state.pairs.push(SimPair {
                        pair_id: side.pair_id.clone(),
                        k_pair: hex(&side.k_pair),
                        token_hash: token_hash(&bearer(&side.relay_token)),
                        device_name: side.device_name.clone(),
                        window: ReplayWindow::default(),
                    });
                    upload_allow(socket, state, dir, opts)?;
                    send(socket, close_slot_frame())?;
                    pending = None;
                    say!("paired {}", side.pair_id);
                }
            }
            RelayMsg::PairClosed { slot } => {
                if pending.as_ref().is_some_and(|o| o.slot == slot) {
                    fail_pairing(socket, &mut pending, Abort::OutOfOrder)?;
                }
            }
            RelayMsg::Sealed(frame) => {
                let Some((conn, msg)) = from_phone(&mut phones, &mut next_conn, state, dir, &frame) else { continue };
                if let PhoneMsg::Hello(hello) = &msg {
                    // What a Mac's Devices page shows for this phone.
                    say!("hello {} build {}", peek_pair(&frame).unwrap_or_default(), hello.device.build);
                }
                for (to, reply) in mac.handle(conn, msg, now()) {
                    let Some(target) = phones.values_mut().find(|p| p.conn == to) else { continue };
                    send(socket, target.seal(epoch, &reply)?)?;
                }
            }
            RelayMsg::CmdHttp { req, pair_id, frame } => {
                // A notification action: the reply to it goes back on the HTTP request.
                // A frame from another phone than the request names is dropped.
                if peek_pair(&frame).as_deref() != Some(pair_id.as_str()) {
                    continue;
                }
                let Some((_, msg)) = from_phone(&mut phones, &mut next_conn, state, dir, &frame) else { continue };
                let mut answered = false;
                for (to, reply) in mac.handle(HTTP_CONN, msg, now()) {
                    if to == HTTP_CONN {
                        let Some(phone) = phones.get_mut(&pair_id) else { continue };
                        if !answered {
                            send(socket, cmd_http_reply_frame(&req, &phone.seal(epoch, &reply)?))?;
                            answered = true;
                        }
                        continue;
                    }
                    let Some(target) = phones.values_mut().find(|p| p.conn == to) else { continue };
                    send(socket, target.seal(epoch, &reply)?)?;
                }
            }
            RelayMsg::RelayError { code } => eprintln!("baaz-remote-sim: relay error {code}"),
            _ => continue,
        }
    }
}

impl Phone {
    /// The next frame to this phone.
    fn seal(&mut self, epoch: u64, msg: &MacMsg) -> Result<String, String> {
        self.ctr += 1;
        let body = serde_json::to_vec(msg).map_err(|e| e.to_string())?;
        Ok(self.keys.seal(Dir::M2p, epoch, self.ctr, &body))
    }
}

/// The connection id the Mac answers a notification action on.
const HTTP_CONN: ConnId = ConnId::MAX;

/// Opens a frame from a paired phone: its connection and message, or
/// `None` for a forged, misdirected, replayed or unreadable frame (dropped).
///
/// The replay window is kept in the state file and written before the
/// frame is used, as the Mac keeps it in `remote.json`: a restart cannot be
/// replayed into.
fn from_phone(
    phones: &mut HashMap<String, Phone>,
    next_conn: &mut ConnId,
    state: &mut SimState,
    dir: &Path,
    frame: &str,
) -> Option<(ConnId, PhoneMsg)> {
    let pair_id = peek_pair(frame)?;
    if !phones.contains_key(&pair_id) {
        let pair = state.pairs.iter().find(|p| p.pair_id == pair_id)?;
        let key = pair.key()?;
        let window = pair.window.clone();
        phones.insert(pair_id.clone(), Phone { keys: FrameKeys::derive(&key, &pair_id), conn: *next_conn, window, ctr: 0 });
        *next_conn += 1;
    }
    let phone = phones.get_mut(&pair_id)?;
    let (header, plain) = phone.keys.open(Dir::P2m, frame).ok()?;
    let mut window = phone.window.clone();
    window.accept(header.epoch()?, header.c, now()).ok()?;
    let kept = state.pairs.iter_mut().find(|p| p.pair_id == pair_id)?;
    kept.window = window.clone();
    // Unwritten means unused: a frame the next run could take again is dropped.
    state.save(dir).ok()?;
    phone.window = window;
    let msg = serde_json::from_slice::<PhoneMsg>(&plain).ok()?;
    Some((phone.conn, msg))
}

/// Ends the pairing in progress: nothing is kept, and the slot closes.
fn fail_pairing(socket: &mut Socket, pending: &mut Option<Offer>, why: Abort) -> Result<(), String> {
    if pending.take().is_some() {
        say!("pair_failed {}", format!("{why:?}").to_lowercase());
        send(socket, close_slot_frame())?;
    }
    Ok(())
}
