//! The seam: one object-safe trait every provider implements, and the
//! wrapper every caller holds.
//!
//! Blocking, not async — and that is load-bearing, not laziness. The app
//! already runs every command on its background executor and every event
//! through a forwarding thread, so an async trait would buy nothing here;
//! and `async fn` in traits is not object-safe without a helper crate this
//! crate is forbidden from adding. The app holds a [`Provider`] and chooses
//! at runtime, so every trait method here must stay callable through the
//! vtable: no generics, no `Self`-returning constructors.
//!
//! The gate lives on [`Provider`], not on the trait, and that placement is
//! the guarantee. A provided `send` on the trait would be a convention: any
//! `impl ProviderAdapter` block can define its own `fn send`, and Rust then
//! dispatches to that method without ever falling back to the trait default
//! — silently dropping the refusal for that adapter. [`Provider::send`] is
//! an inherent method on a concrete struct instead, so no adapter `impl`
//! block can shadow it, and coherence forbids adapters from adding methods
//! to `Provider` at all. There is deliberately no accessor for the inner
//! adapter, so the raw dispatch is unreachable except through the gate.

use crossbeam_channel::Receiver;

use crate::{
    Ack, CapabilitySet, Command, ProviderError, ProviderEvent, ProviderId,
};

/// Who this client is, for the provider's handshake.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConnectInfo {
    /// Lowercase client name, e.g. `"baaz"`.
    pub client_name: String,
    /// Client version string.
    pub client_version: String,
    /// Capability names the client wants, e.g. `"bulk-export"`. These are
    /// backend-defined identifiers the seam does not interpret: unknown
    /// entries are not an error — the provider grants what it knows.
    pub capabilities: Vec<String>,
}

impl ConnectInfo {
    /// A minimal handshake identity: name and version, no capabilities.
    pub fn new(client_name: &str, client_version: &str) -> Self {
        Self {
            client_name: client_name.to_owned(),
            client_version: client_version.to_owned(),
            capabilities: Vec::new(),
        }
    }
}

/// What the handshake established.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Handshake {
    /// Which agent answered.
    pub provider: ProviderId,
    /// The agent's own name for itself.
    pub agent_name: String,
    /// The agent's version string.
    pub agent_version: String,
}

/// One operating mode named by the connected agent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionMode {
    /// Stable id used to select this mode.
    pub id: String,
    /// Display name supplied by the agent.
    pub name: String,
}

/// The agent-defined modes available on one open session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionModes {
    /// The active mode, by id, when the agent reported one.
    pub current: Option<String>,
    /// The modes the adapter can select.
    pub available: Vec<SessionMode>,
}

/// One agent, behind the neutral vocabulary.
///
/// Implementors translate *into* this vocabulary: neutral [`Command`]s in,
/// neutral [`Ack`]s and [`ProviderEvent`]s out. No method name, type name,
/// field, or capability string here may carry a provider's wire spelling.
///
/// The trait exposes only the raw dispatch ([`dispatch`](Self::dispatch)):
/// it cannot refuse, and nothing about it is enforced. The enforced refusal
/// is [`Provider::send`], which every caller holds instead of a bare trait
/// object. An adapter that forgets to refuse still refuses, because its
/// dispatch runs only behind that gate.
///
/// The trait is deliberately unsealed — a future second provider implements
/// it from another crate. Sealing would narrow *who* can implement without
/// stopping an implementor from misbehaving; the wrapper narrows *what any
/// caller can reach*, which is the property that holds.
pub trait ProviderAdapter: Send + Sync {
    /// Which agent this is.
    fn id(&self) -> ProviderId;

    /// Shake hands: identify the client and learn who answered. Must be
    /// called before any command is sent; a second call is refused.
    fn connect(&mut self, client: &ConnectInfo) -> Result<Handshake, ProviderError>;

    /// What this provider can do, before the app asks. The UI reads the
    /// set to decide which buttons to offer; [`Provider::send`] reads it to
    /// refuse what is [`crate::CapabilityState::Unavailable`] before any adapter
    /// code runs.
    fn capabilities(&self) -> CapabilitySet;

    /// Read the connected session's agent-defined mode choices. These are
    /// independent of the app's fixed permission modes.
    fn session_modes(&self) -> Option<SessionModes> { None }

    /// Select a mode from [`Self::session_modes`].
    fn set_session_mode(&self, _mode: &str) -> Result<(), ProviderError> {
        Err(ProviderError::unsupported("session-mode", "this connection has no agent-defined modes"))
    }

    /// The adapter's real dispatch. Raw and ungated: it runs only when
    /// [`Provider::send`] has already refused what is
    /// [`crate::CapabilityState::Unavailable`], and no caller reaches it any other
    /// way — [`Provider`] exposes no path to the bare adapter. May still
    /// refuse anything further with [`ProviderError::Unsupported`]: the gate
    /// is a floor, so partial support inside one capability (following a
    /// session but not paging it) stays a typed refusal in the adapter.
    /// (`Emulated`, `Native`, and `Unverified` all proceed through the gate:
    /// honest ignorance is attempted, never refused.)
    ///
    /// **Ordering (docs/81 B PM-10).** An ack is admission, never outcome,
    /// and it comes before or with its events: the events a command causes
    /// may reach the stream while `dispatch` is still running (the child
    /// answers and keeps talking), so whatever the adapter knows before the
    /// write and must fold them with — the words a submission was sent
    /// with, its display text — is recorded *before* the command is
    /// written, never after the ack; what only the answer carries (a
    /// server-minted turn id, a queued disposition) must still fold right
    /// when the events beat it. A
    /// [`crate::Ack::TurnAccepted`] names the turn it admits, never one the
    /// stream already carried, and that turn streams under its id or under
    /// the id one [`ProviderEvent::TurnIdentified`] gives it. The offline
    /// conformance suite (`crates/baaz/tests/conformance/`) checks this, with
    /// the rest of the seam's invariants, on every adapter's fixtures.
    fn dispatch(&self, command: Command) -> Result<Ack, ProviderError>;

    /// The event stream, in arrival order.
    ///
    /// Cloned receivers are **competing** consumers, not a broadcast: each
    /// event goes to exactly one clone. Keep exactly one consumer and fan
    /// out from there.
    fn events(&self) -> Receiver<ProviderEvent>;

    /// Hang up. Idempotent; also runs on drop.
    fn shutdown(&self);

    /// The latest usage reading this adapter has observed, if any. A
    /// read-only peek at the fold — never a wire call, never a spend —
    /// so the account menu can refresh without probing. `None` means no
    /// reading yet (the card reads "Not reported yet"), never a guess.
    /// The default sees nothing; adapters with a meter override it.
    fn read_usage(&self) -> Option<crate::UsageReport> {
        None
    }

    /// The last lines the agent's process wrote to stderr, oldest first, at
    /// most [`STDERR_TAIL_LINES`]: what a "couldn't start" view quotes when
    /// the child failed to open or died. A peek at a buffer the adapter
    /// already drains — never a wire call. The default has no child to
    /// read, so it is empty.
    fn stderr_tail(&self) -> Vec<String> {
        Vec::new()
    }
}

/// How many stderr lines [`ProviderAdapter::stderr_tail`] keeps: the
/// failure view's mono well shows at most this many.
pub use provider_runtime::STDERR_TAIL_LINES;

/// The one way to talk to a provider: an adapter behind the enforced gate.
///
/// The application holds this, never a bare `Box<dyn ProviderAdapter>`.
/// `send` is an inherent method here — not a trait method any adapter can
/// override — so every command passes the capability check before the
/// adapter's dispatch runs. The rest of the trait's surface is forwarded
/// unchanged.
pub struct Provider {
    inner: Box<dyn ProviderAdapter>,
}

impl Provider {
    /// Hold an adapter behind the gate. After this, the adapter's raw
    /// dispatch is reachable only through [`send`](Self::send).
    pub fn new(adapter: impl ProviderAdapter + 'static) -> Self {
        Self { inner: Box::new(adapter) }
    }

    /// Which agent this is.
    pub fn id(&self) -> ProviderId {
        self.inner.id()
    }

    /// Shake hands: identify the client and learn who answered. Must be
    /// called before [`send`](Self::send); a second call is refused.
    pub fn connect(&mut self, client: &ConnectInfo) -> Result<Handshake, ProviderError> {
        self.inner.connect(client)
    }

    /// What this provider can do, before the app asks.
    pub fn capabilities(&self) -> CapabilitySet {
        self.inner.capabilities()
    }

    /// The connected session's supported agent-defined mode choices.
    pub fn session_modes(&self) -> Option<SessionModes> { self.inner.session_modes() }

    /// Select a mode currently offered by the connected session.
    pub fn set_session_mode(&self, mode: &str) -> Result<(), ProviderError> {
        let Some(modes) = self.session_modes() else {
            return Err(ProviderError::unsupported("session-mode", "this connection has no agent-defined modes"));
        };
        if !modes.available.iter().any(|offered| offered.id == mode) {
            return Err(ProviderError::Rejected { reason: "the agent did not offer that mode".into() });
        }
        self.inner.set_session_mode(mode)
    }

    /// Do one thing, synchronously. Admission only: the ack says the
    /// provider took the command, and the outcome arrives as
    /// [`ProviderEvent`]s. A provider that cannot do it answers
    /// [`ProviderError::Unsupported`] — never `Ok`.
    ///
    /// The gate: the command's [`Command::required_capability`] is looked up
    /// in [`capabilities`](Self::capabilities) first, and a state that does
    /// not [`allow an attempt`](crate::CapabilityState::allows_attempt)
    /// (`Unavailable` or `Unverified`) is refused here, before
    /// [`dispatch`](ProviderAdapter::dispatch) runs. An adapter whose dispatch would have returned `Ok` still
    /// refuses, because its dispatch is unreachable except through here.
    pub fn send(&self, command: Command) -> Result<Ack, ProviderError> {
        let needed = command.required_capability();
        let state = self.inner.capabilities().state(needed).clone();
        if !state.allows_attempt() {
            let reason = state.reason().map(str::to_owned).unwrap_or_else(|| {
                format!("{} has not been verified on this provider", needed.name())
            });
            return Err(ProviderError::unsupported(command.capability(), reason));
        }
        self.inner.dispatch(command)
    }

    /// The event stream, in arrival order (competing consumers — see
    /// [`ProviderAdapter::events`]).
    pub fn events(&self) -> Receiver<ProviderEvent> {
        self.inner.events()
    }

    /// The latest usage reading the adapter has observed, if any (see
    /// [`ProviderAdapter::read_usage`]). Ungated by design: it reads the
    /// fold, never the wire, so no capability is needed to ask.
    pub fn read_usage(&self) -> Option<crate::UsageReport> {
        self.inner.read_usage()
    }

    /// The child's last stderr lines (see [`ProviderAdapter::stderr_tail`]).
    /// Ungated, like [`Self::read_usage`]: a peek, never the wire.
    pub fn stderr_tail(&self) -> Vec<String> {
        self.inner.stderr_tail()
    }

    /// Hang up. Idempotent; also runs on drop.
    pub fn shutdown(&mut self) {
        self.inner.shutdown();
    }
}

/// A connected session shared by the app's background command workers.
pub struct ProviderConnection {
    provider: std::sync::Arc<Provider>,
    commands: std::sync::Mutex<std::sync::Arc<Provider>>,
    interrupt: provider_runtime::InterruptHandle<Provider, Result<Ack, ProviderError>>,
    closed: std::sync::atomic::AtomicBool,
    reap: std::sync::Once,
    #[cfg(feature = "test-support")]
    sends: std::sync::OnceLock<crossbeam_channel::Sender<&'static str>>,
}

impl ProviderConnection {
    /// Attach a connected provider and capture its interrupt path.
    pub fn new(provider: Provider) -> Self {
        let provider = std::sync::Arc::new(provider);
        let interrupt = provider_runtime::InterruptHandle::new(provider.clone(), |p, stop| {
            p.send(Command::InterruptTurn {
                request_id: stop.request_id, session_id: stop.session_id, turn: stop.turn, retract: stop.retract,
            })
        }, |p| p.inner.shutdown());
        Self {
            provider: provider.clone(),
            commands: std::sync::Mutex::new(provider), interrupt, closed: false.into(), reap: std::sync::Once::new(),
            #[cfg(feature = "test-support")]
            sends: std::sync::OnceLock::new(),
        }
    }

    /// Read a lane's capabilities without waiting behind a wire request.
    pub fn capabilities(&self) -> CapabilitySet {
        self.provider.capabilities()
    }

    /// Read the connected session's modes without waiting for a wire request.
    pub fn session_modes(&self) -> Option<SessionModes> { self.provider.session_modes() }

    /// Serialize a mode change with the connection's other commands.
    pub fn set_session_mode(&self, mode: &str) -> Result<(), ProviderError> {
        let provider = self.commands.lock().unwrap_or_else(|p| p.into_inner());
        self.check_open()?;
        provider.set_session_mode(mode)
    }

    /// Observe command entry before it can wait for the ordinary command lock.
    #[cfg(feature = "test-support")]
    pub fn observe_sends_for_test(&self, sends: crossbeam_channel::Sender<&'static str>) {
        self.sends.set(sends).expect("one observer per test connection");
    }

    /// Serialize ordinary commands. Stop only writes its protocol's interrupt.
    pub fn send(&self, command: Command) -> Result<Ack, ProviderError> {
        #[cfg(feature = "test-support")]
        if let Some(sends) = self.sends.get() {
            let _ = sends.try_send(command.capability());
        }
        if let Command::InterruptTurn { request_id, session_id, turn, retract } = command {
            self.check_open()?;
            return self.interrupt.send(provider_runtime::Interrupt { request_id, session_id, turn, retract });
        }
        let provider = self.commands.lock().unwrap_or_else(|p| p.into_inner());
        self.check_open()?;
        let result = provider.send(command);
        // A revive may have been starting a replacement child as quit began.
        if self.closed.load(std::sync::atomic::Ordering::Acquire) { provider.inner.shutdown(); }
        result
    }

    fn check_open(&self) -> Result<(), ProviderError> {
        if self.closed.load(std::sync::atomic::Ordering::Acquire) {
            Err(ProviderError::Unavailable { reason: "the provider connection has shut down".into() })
        } else { Ok(()) }
    }

    /// A loss card can omit a busy lane's stderr excerpt.
    pub fn stderr_excerpt(&self) -> Vec<String> {
        self.commands.try_lock().map(|provider| provider.stderr_tail()).unwrap_or_default()
    }

    /// Hang up the lane without taking its command lock.
    pub fn shutdown(&self) {
        self.closed.store(true, std::sync::atomic::Ordering::Release);
        self.reap.call_once(|| self.interrupt.shutdown());
    }
}

impl std::ops::Deref for ProviderConnection {
    type Target = std::sync::Mutex<std::sync::Arc<Provider>>;

    fn deref(&self) -> &Self::Target { &self.commands }
}
