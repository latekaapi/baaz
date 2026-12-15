//! The sim on a real relay: a blocking WebSocket (tungstenite, no TLS, so
//! only `ws://` to this machine) that authenticates as this Mac, puts its
//! phones on the allow-list and keeps the socket alive. Used by
//! `remote/scripts/two-macs.sh` and the phone's end-to-end tests against
//! `wrangler dev`.

use std::io::ErrorKind;
use std::net::TcpStream;
use std::path::Path;
use std::time::Duration;

use baaz_remote::relay::{allow_frame, auth_frame, parse, ping_frame, token_hash, AllowEntry, RelayMsg, ENROLL_HEADER};
use tungstenite::client::IntoClientRequest;
use tungstenite::http::HeaderValue;
use tungstenite::{Message, WebSocket};

use crate::state::SimState;

/// The pairing id the sim allows for `--probe` (a stand-in phone, not a pairing).
pub const PROBE_PAIR: &str = "probe";
const KEEPALIVE: Duration = Duration::from_secs(30);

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

fn read(socket: &mut Socket) -> Result<RelayMsg, String> {
    loop {
        match socket.read() {
            Ok(Message::Text(text)) => return Ok(parse(text.as_str())),
            Ok(Message::Close(frame)) => {
                return Err(match frame {
                    Some(f) => format!("relay closed the socket: {} {}", u16::from(f.code), f.reason),
                    None => "relay closed the socket".into(),
                })
            }
            Ok(_) => continue,
            Err(tungstenite::Error::Io(e)) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                socket.send(Message::text("ping")).map_err(|e| format!("keepalive: {e}"))?;
            }
            Err(e) => return Err(format!("relay socket: {e}")),
        }
    }
}

fn send(socket: &mut Socket, text: String) -> Result<(), String> {
    socket.send(Message::text(text)).map_err(|e| format!("relay socket: {e}"))
}

/// Connects, authenticates and uploads the allow-list; returns the socket.
pub fn connect(state: &mut SimState, dir: &Path, opts: &RelayOptions) -> Result<Socket, String> {
    let identity = state.identity();
    let mac_id = identity.mac_id();
    let addr = local_addr(&opts.url)?;
    let stream = TcpStream::connect(&addr).map_err(|e| format!("cannot reach the relay at {addr}: {e}"))?;
    stream.set_read_timeout(Some(KEEPALIVE)).map_err(|e| e.to_string())?;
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
    let entries: Vec<AllowEntry> = opts
        .probe_token
        .iter()
        .map(|token| AllowEntry { pair_id: PROBE_PAIR.into(), token_hash: token_hash(token) })
        .collect();
    state.allow_version += 1;
    state.save(dir).map_err(|e| format!("cannot save state: {e}"))?;
    send(&mut socket, allow_frame(&identity, state.allow_version, &entries))?;
    send(&mut socket, ping_frame())?;
    match read(&mut socket)? {
        RelayMsg::Pong => Ok(socket),
        RelayMsg::RelayError { code } => Err(format!("relay refused the allow-list: {code}")),
        other => Err(format!("unexpected reply from the relay: {other:?}")),
    }
}

/// Serves until the relay closes the socket. Sealed frames and pairing are
/// not handled yet: they are read and dropped.
pub fn serve(socket: &mut Socket) -> Result<(), String> {
    loop {
        match read(socket)? {
            RelayMsg::RelayError { code } => eprintln!("baaz-remote-sim: relay error {code}"),
            _ => continue,
        }
    }
}
