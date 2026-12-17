//! The Mac's socket to its relay.
//!
//! # Thread model
//!
//! One thread per relay connection, as the terminal service keeps its
//! sockets off the UI thread: a blocking `tungstenite` WebSocket over
//! rustls (webpki roots), or plain `ws://` to this machine only. Two
//! crossbeam channels join it to the UI: [`Out`] in, [`Event`] out. The
//! UI-thread pump calls [`Transport::drain`]; nothing here touches gpui.
//!
//! The thread connects, answers the relay's challenge with the Mac's
//! identity, then reports [`Event::Online`] and passes every frame up.
//! When the socket fails it reports [`Event::Offline`] and tries again
//! after a backoff that doubles from 1 s to 30 s, with jitter; a
//! [`Transport::reconnect`] (the Mac woke) tries at once.
//!
//! What it logs is the lifecycle only: never a frame, a key, the
//! enrollment secret or a token.

use std::io::{ErrorKind, Read, Write};
use std::net::TcpStream;
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use baaz_remote::pairing::Identity;
use baaz_remote::relay::{auth_frame, parse, ping_frame, RelayMsg, ENROLL_HEADER};
use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, TryRecvError};
use tungstenite::client::IntoClientRequest;
use tungstenite::http::HeaderValue;
use tungstenite::{Message, WebSocket};

/// How long one read waits before the thread looks at its outbox.
const TICK: Duration = Duration::from_millis(40);
/// A `ping` this often keeps the socket (and the relay's room) alive.
const KEEPALIVE: Duration = Duration::from_secs(30);
/// Nothing at all from the relay for this long: the socket is dead.
const SILENT: Duration = Duration::from_secs(75);
/// The handshake and each step of the challenge must finish within this.
const HANDSHAKE: Duration = Duration::from_secs(10);

/// Where to connect and as whom.
#[derive(Clone)]
pub(crate) struct RelayConfig {
    /// `wss://host[:port]`, or `ws://` to this machine.
    pub url: String,
    /// The Mac's identity seed.
    pub seed: [u8; 32],
    /// The enrollment secret, sent on every connect (the relay ignores it once this Mac is claimed).
    pub enroll: Option<String>,
    /// The first and the longest wait between tries.
    pub backoff: (Duration, Duration),
}

impl std::fmt::Debug for RelayConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RelayConfig").field("url", &self.url).finish_non_exhaustive()
    }
}

impl RelayConfig {
    pub(crate) fn new(url: String, seed: [u8; 32], enroll: Option<String>) -> Self {
        Self { url, seed, enroll, backoff: (Duration::from_secs(1), Duration::from_secs(30)) }
    }
}

/// What the UI asks of the thread.
#[derive(Debug)]
pub(crate) enum Out {
    /// Send this frame (dropped while offline: the phone side retries).
    Send(String),
    /// Try now, whatever the backoff says.
    Reconnect,
}

/// What the thread tells the UI.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Event {
    /// Authenticated: the bridge uploads its allow-list now.
    Online,
    /// A frame from the relay, in order.
    Frame(RelayMsg),
    /// The socket is gone; the next try is in `retry_in`.
    Offline { why: String, retry_in: Duration },
}

/// Where the lifecycle lines go.
pub(crate) type LogSink = Arc<dyn Fn(&str) + Send + Sync>;

#[cfg(test)]
fn stderr_log() -> LogSink {
    Arc::new(|line| eprintln!("baaz: remote: {line}"))
}

/// The UI side of one relay connection. Dropping it ends the thread.
pub(crate) struct Transport {
    out: Option<Sender<Out>>,
    events: Receiver<Event>,
    thread: Option<JoinHandle<()>>,
}

impl Transport {
    /// Starts the connection thread. Fails at once on a URL it will never use.
    #[cfg(test)]
    pub(crate) fn start(config: RelayConfig) -> Result<Self, String> {
        Self::start_logging(config, stderr_log())
    }

    pub(crate) fn start_logging(config: RelayConfig, log: LogSink) -> Result<Self, String> {
        target(&config.url)?;
        let (out_tx, out_rx) = crossbeam_channel::unbounded();
        let (ev_tx, ev_rx) = crossbeam_channel::unbounded();
        let thread = std::thread::Builder::new()
            .name("baaz-remote-relay".into())
            .spawn(move || run(&config, &out_rx, &ev_tx, &log))
            .map_err(|e| format!("cannot start the relay thread: {e}"))?;
        Ok(Self { out: Some(out_tx), events: ev_rx, thread: Some(thread) })
    }

    /// Queues a frame for the relay.
    pub(crate) fn send(&self, frame: String) {
        if let Some(out) = &self.out {
            let _ = out.send(Out::Send(frame));
        }
    }

    /// Tries to connect now (after a wake).
    pub(crate) fn reconnect(&self) {
        if let Some(out) = &self.out {
            let _ = out.send(Out::Reconnect);
        }
    }

    /// Everything the thread reported since the last drain, in order.
    pub(crate) fn drain(&self) -> Vec<Event> {
        self.events.try_iter().collect()
    }

    /// Waits up to `timeout` for the next event (tests).
    #[cfg(test)]
    pub(crate) fn next(&self, timeout: Duration) -> Option<Event> {
        self.events.recv_timeout(timeout).ok()
    }
}

impl Drop for Transport {
    fn drop(&mut self) {
        // A closed outbox ends the thread at its next look (within TICK, or the
        // current connect attempt); it is not joined, so quitting never waits on the network.
        self.out.take();
        self.thread.take();
    }
}

/// The address to dial and whether it is TLS, or why the URL is refused.
fn target(url: &str) -> Result<(String, String, bool), String> {
    let (rest, tls) = if let Some(rest) = url.strip_prefix("wss://") {
        (rest, true)
    } else if let Some(rest) = url.strip_prefix("ws://") {
        (rest, false)
    } else {
        return Err("the relay address must start with wss://".into());
    };
    let authority = rest.split('/').next().unwrap_or_default();
    let default = if tls { 443 } else { 80 };
    // `[::1]:8787`, `host:443`, `host`.
    let (host, port) = match authority.rfind(':') {
        Some(at) if !authority[at..].contains(']') => (&authority[..at], authority[at + 1..].parse::<u16>().map_err(|_| "the relay address has a bad port".to_string())?),
        _ => (authority, default),
    };
    if host.is_empty() {
        return Err("the relay address has no host".into());
    }
    if !tls && !matches!(host, "127.0.0.1" | "localhost" | "[::1]") {
        return Err("plain ws:// is allowed only to this Mac; use wss://".into());
    }
    Ok((host.trim_start_matches('[').trim_end_matches(']').to_owned(), format!("{host}:{port}"), tls))
}

/// A socket, plain or TLS.
enum Stream {
    Plain(TcpStream),
    Tls(Box<rustls::StreamOwned<rustls::ClientConnection, TcpStream>>),
}

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Self::Plain(s) => s.read(buf),
            Self::Tls(s) => s.read(buf),
        }
    }
}

impl Write for Stream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            Self::Plain(s) => s.write(buf),
            Self::Tls(s) => s.write(buf),
        }
    }
    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Self::Plain(s) => s.flush(),
            Self::Tls(s) => s.flush(),
        }
    }
}

impl Stream {
    fn tcp(&self) -> &TcpStream {
        match self {
            Self::Plain(s) => s,
            Self::Tls(s) => &s.sock,
        }
    }
}

type Socket = WebSocket<Stream>;

fn tls_config() -> Arc<rustls::ClientConfig> {
    static CONFIG: std::sync::OnceLock<Arc<rustls::ClientConfig>> = std::sync::OnceLock::new();
    CONFIG
        .get_or_init(|| {
            let roots = rustls::RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
            let config = rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
                .with_safe_default_protocol_versions()
                .map(|b| b.with_root_certificates(roots).with_no_client_auth())
                .unwrap_or_else(|_| unreachable!("ring supports the default protocol versions"));
            Arc::new(config)
        })
        .clone()
}

/// The thread: connect, serve, back off, until the UI drops its side.
fn run(config: &RelayConfig, out: &Receiver<Out>, events: &Sender<Event>, log: &LogSink) {
    let identity = Identity::from_seed(config.seed);
    let mut wait = config.backoff.0;
    loop {
        let why = match connect(config, &identity) {
            Ok(mut socket) => {
                log("connected");
                wait = config.backoff.0;
                if events.send(Event::Online).is_err() {
                    return;
                }
                match serve(&mut socket, out, events) {
                    Served::Closed => {
                        let _ = socket.close(None);
                        return;
                    }
                    Served::Lost(why) => why,
                }
            }
            Err(why) => why,
        };
        let retry_in = jitter(wait);
        log(&format!("offline ({why}); next try in {} ms", retry_in.as_millis()));
        if events.send(Event::Offline { why, retry_in }).is_err() {
            return;
        }
        // Wait out the backoff, but wake for a reconnect or a closed outbox.
        let deadline = Instant::now() + retry_in;
        loop {
            match out.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(Out::Reconnect) => break,
                Ok(Out::Send(_)) => continue,
                Err(RecvTimeoutError::Timeout) => break,
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
        wait = (wait * 2).min(config.backoff.1);
    }
}

/// `wait` ± 20 %, so many Macs never retry in step.
fn jitter(wait: Duration) -> Duration {
    let spread = wait.as_millis() as u64 / 5;
    if spread == 0 {
        return wait;
    }
    let offset = (uuid::Uuid::new_v4().as_u128() as u64) % (2 * spread + 1);
    Duration::from_millis(wait.as_millis() as u64 - spread + offset)
}

fn connect(config: &RelayConfig, identity: &Identity) -> Result<Socket, String> {
    let (host, addr, tls) = target(&config.url)?;
    let tcp = TcpStream::connect(&addr).map_err(|e| format!("cannot reach the relay: {}", e.kind()))?;
    tcp.set_read_timeout(Some(HANDSHAKE)).map_err(|e| e.to_string())?;
    tcp.set_nodelay(true).map_err(|e| e.to_string())?;
    let stream = if tls {
        let name = rustls::pki_types::ServerName::try_from(host).map_err(|_| "the relay's host is not a valid name".to_string())?;
        let conn = rustls::ClientConnection::new(tls_config(), name).map_err(|e| format!("tls: {e}"))?;
        Stream::Tls(Box::new(rustls::StreamOwned::new(conn, tcp)))
    } else {
        Stream::Plain(tcp)
    };
    let url = format!("{}/v1/m/{}/mac", config.url.trim_end_matches('/'), identity.mac_id());
    let mut request = url.as_str().into_client_request().map_err(|e| format!("relay address: {e}"))?;
    if let Some(enroll) = &config.enroll {
        let value = HeaderValue::from_str(enroll).map_err(|_| "the enrollment secret is not a header value".to_string())?;
        request.headers_mut().insert(ENROLL_HEADER, value);
    }
    let (mut socket, _) = tungstenite::client(request, stream).map_err(|e| match e {
        tungstenite::HandshakeError::Failure(tungstenite::Error::Http(r)) => format!("relay refused this Mac ({})", r.status().as_u16()),
        tungstenite::HandshakeError::Failure(e) => format!("relay handshake: {}", short(&e)),
        tungstenite::HandshakeError::Interrupted(_) => "relay handshake timed out".into(),
    })?;
    let RelayMsg::Challenge { c } = read_frame(&mut socket)? else {
        return Err("relay did not send a challenge".into());
    };
    let auth = auth_frame(identity, &c).ok_or("relay sent a malformed challenge")?;
    socket.send(Message::text(auth)).map_err(|e| format!("relay socket: {}", short(&e)))?;
    if read_frame(&mut socket)? != RelayMsg::Authed {
        return Err("relay did not accept this Mac".into());
    }
    socket.get_ref().tcp().set_read_timeout(Some(TICK)).map_err(|e| e.to_string())?;
    Ok(socket)
}

/// The kind of a socket error, without anything it carried.
fn short(e: &tungstenite::Error) -> String {
    match e {
        tungstenite::Error::Io(io) => format!("{}", io.kind()),
        tungstenite::Error::Tls(_) => "tls".into(),
        tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed => "closed".into(),
        tungstenite::Error::Protocol(_) => "protocol".into(),
        _ => "error".into(),
    }
}

/// One frame during the handshake, within [`HANDSHAKE`].
fn read_frame(socket: &mut Socket) -> Result<RelayMsg, String> {
    loop {
        match socket.read() {
            Ok(Message::Text(text)) => return Ok(parse(text.as_str())),
            Ok(Message::Close(_)) => return Err("relay closed the socket".into()),
            Ok(_) => continue,
            Err(tungstenite::Error::Io(e)) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                return Err("the relay did not answer".into())
            }
            Err(e) => return Err(format!("relay socket: {}", short(&e))),
        }
    }
}

enum Served {
    /// The UI dropped its side.
    Closed,
    /// The socket failed.
    Lost(String),
}

fn serve(socket: &mut Socket, out: &Receiver<Out>, events: &Sender<Event>) -> Served {
    let mut last_heard = Instant::now();
    let mut last_ping = Instant::now();
    loop {
        // Everything queued goes out first.
        loop {
            match out.try_recv() {
                Ok(Out::Send(frame)) => {
                    if let Err(e) = socket.send(Message::text(frame)) {
                        return Served::Lost(format!("relay socket: {}", short(&e)));
                    }
                }
                Ok(Out::Reconnect) => {}
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return Served::Closed,
            }
        }
        if last_ping.elapsed() >= KEEPALIVE {
            if let Err(e) = socket.send(Message::text(ping_frame())) {
                return Served::Lost(format!("keepalive: {}", short(&e)));
            }
            last_ping = Instant::now();
        }
        if last_heard.elapsed() >= SILENT {
            return Served::Lost("the relay went silent".into());
        }
        match socket.read() {
            Ok(Message::Text(text)) => {
                last_heard = Instant::now();
                if events.send(Event::Frame(parse(text.as_str()))).is_err() {
                    return Served::Closed;
                }
            }
            Ok(Message::Close(frame)) => {
                return Served::Lost(match frame {
                    Some(f) => format!("relay closed the socket ({})", u16::from(f.code)),
                    None => "relay closed the socket".into(),
                })
            }
            Ok(_) => last_heard = Instant::now(),
            Err(tungstenite::Error::Io(e)) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
            Err(e) => return Served::Lost(format!("relay socket: {}", short(&e))),
        }
    }
}

#[cfg(test)]
#[path = "transport_tests.rs"]
mod tests;
